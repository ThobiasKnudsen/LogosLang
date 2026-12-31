// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a field's default may be, `size := pub u64 0` and `x := pub i32 g()`: code each new value
//! runs for its own field (›A value of several fields is filled one field at a time‹ [[R105]]),
//! wherever the value is made, so none that needs the call or the function its line stands in; and
//! what it does there, for the code that makes the value to answer for.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::binding::Binding;
use super::drop_model::{teardown_of_type, Teardown};
use super::place::{words_of, Layout};
use super::read::{self, read_kind, Dispatch, Read};
use super::start::{self, Starts};
use super::{
    array, carried, declare, drop_model, fn_mod, for_mod, gate, meta, mint, pointer, scope, slots,
    this, union, waiting,
};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Hands, Unfit};
use crate::Core;

/// One thing a default does that a function doing it itself is checked for where it is written.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Use {
    /// It calls this, a function or a place that holds one, with these.
    Call(DyadPtr, Hands),
    /// It hands this where what is there is called.
    Handed(DyadPtr),
    /// It makes a value or a place that this ends.
    Makes(Teardown),
    /// It ends a value of this type, held in this place or reached from it, by this field where that
    /// is known.
    Ends(DyadPtr, DyadPtr, Option<DyadPtr>),
    /// It runs a line for what the line does, not for its value.
    Line,
    /// It does what is known only when it runs.
    Unseen,
}

impl Use {
    /// The functions, and the places that hold one, it calls or hands on.
    ///
    /// # Safety
    /// It must hold reduced dyads from the store.
    pub(crate) unsafe fn functions(self, types: &Core) -> Vec<DyadPtr> {
        match self {
            Use::Call(callee, _) => vec![callee],
            Use::Handed(value) => drop_model::functions_in(types, value),
            _ => Vec::new(),
        }
    }
}

/// What a default does in the code that runs it.
#[derive(Debug, Default)]
pub(crate) struct Outside {
    /// The names it reads, writes or points at, each once, those of the defaults it runs too.
    pub names: Vec<DyadPtr>,
    /// Each other thing its own code does.
    pub uses: Vec<Use>,
    /// What the defaults it runs do, of those that do more than read names, each once.
    pub parts: Vec<Rc<Outside>>,
    /// The names a line or a loop in it declares, which no code outside it meets.
    pub own: HashSet<DyadPtr>,
    /// Whether a line that waits for the run may run while it does.
    pub may_wait: bool,
    /// The function that does its `uses` and `parts`, as far as it was read off them
    /// ([`crate::parse::Parser::joined`]).
    pub joined: Cell<Option<DyadPtr>>,
}

impl Outside {
    fn of(
        mut names: Vec<DyadPtr>,
        uses: Vec<Use>,
        mut parts: Vec<Rc<Outside>>,
        own: HashSet<DyadPtr>,
    ) -> Outside {
        if !parts.is_empty() {
            let mut seen: HashSet<DyadPtr> = names.iter().chain(&own).copied().collect();
            for part in &parts {
                count_steps(part.names.len());
                names.extend(part.names.iter().filter(|&&name| seen.insert(name)));
            }
            parts.retain(|part| !part.only_reads());
        }
        let may_wait = uses.iter().any(|used| !matches!(used, Use::Line))
            || parts.iter().any(|part| part.may_wait);
        Outside { names, uses, parts, own, may_wait, joined: Cell::new(None) }
    }

    /// Whether it does nothing but read, write or point at names.
    pub(crate) fn only_reads(&self) -> bool {
        self.uses.is_empty() && self.parts.is_empty()
    }

    /// What all of `parts` do together.
    pub(crate) fn of_all(parts: impl Iterator<Item = Rc<Outside>>) -> Rc<Outside> {
        let mut each = Each::default();
        let mut parts: Vec<Rc<Outside>> = parts.filter(|part| each.is_new(part)).collect();
        if parts.len() == 1 {
            return parts.remove(0);
        }
        Rc::new(Outside::of(Vec::new(), Vec::new(), parts, HashSet::new()))
    }
}

/// The answers met so far that do anything: values of one type share one, which is noted once
/// (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
struct Each(HashSet<*const Outside>);

impl Each {
    /// Whether `part`, which its asker keeps, does anything and was not met before.
    fn is_new(&mut self, part: &Rc<Outside>) -> bool {
        !(part.names.is_empty() && part.only_reads()) && self.0.insert(Rc::as_ptr(part))
    }
}

/// Whether `name` is written in the text the run starts with, so no program ends or writes it.
///
/// # Safety
/// `name` must be a binding dyad from the store.
unsafe fn is_of_start(types: &Core, name: DyadPtr) -> bool {
    let home = Binding::read(Binding::origin_of(name)).scope;
    !home.is_null() && scope::section_of(home).is_none_or(|s| carried::is_section(types, s))
}

/// Whether `f` is a function that does nothing outside a default that declares `own`, kept in
/// `inside`. One that calls a function still being read, which may yet do more, reads that one's
/// name, declared outside.
///
/// # Safety
/// `f` must be a dyad from the store.
unsafe fn stays_inside(
    types: &Core,
    own: &HashSet<DyadPtr>,
    inside: &mut HashMap<DyadPtr, bool>,
    f: DyadPtr,
) -> bool {
    *inside.entry(f).or_insert_with(|| {
        if !crate::parse::only_reads(types, f) {
            return false;
        }
        let read = crate::parse::fn_outer(f);
        count_steps(read.len());
        // SAFETY: a function lists binding dyads from the store.
        read.iter().all(|name| own.contains(name) || unsafe { is_of_start(types, *name) })
    })
}

#[cfg(test)]
thread_local! {
    /// How many nodes of defaults this thread asked what they do, how many of the things found it
    /// noted, and how many names it looked at for that.
    pub(crate) static DEFAULT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn count_steps(_steps: usize) {
    #[cfg(test)]
    DEFAULT_STEPS.with(|n| n.set(n.get() + _steps));
}

/// A thing a default does, or what a default of a value it makes does.
enum Found {
    /// It reads, writes or points at this name.
    Name(DyadPtr),
    Used(Use),
    Made(Rc<Outside>),
}

struct Asked<'a> {
    starts: &'a Starts,
    types: &'a Core,
    /// Each node asked (›Reading a program takes time in step with its size; no walk runs once per
    /// path‹ [[R170]]).
    seen: HashSet<DyadPtr>,
    known: drop_model::Known,
    found: Vec<Found>,
    /// The answers in `found`.
    made: Each,
    /// Each name a line or a loop in it declares.
    own: HashSet<DyadPtr>,
}

/// The first thing in `value` that keeps it from being a default, or what it does in the code that
/// runs it where nothing does.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn outside(
    starts: &Starts,
    types: &Core,
    value: DyadPtr,
) -> Result<Outside, Unfit> {
    let Asked { found, own, .. } = Asked::of(starts, types, value)?;
    let (mut names, mut uses, mut parts) = (Vec::new(), Vec::new(), Vec::new());
    let mut inside = HashMap::new();
    for found in found {
        match found {
            Found::Name(name) if own.contains(&name) => {}
            Found::Name(name) => names.push(name),
            Found::Used(used) => {
                let called = used.functions(types);
                let mut inside = |&f: &DyadPtr| stays_inside(types, &own, &mut inside, f);
                if called.is_empty() || !called.iter().all(&mut inside) {
                    uses.push(used);
                }
            }
            Found::Made(made) => parts.push(made),
        }
    }
    Ok(Outside::of(names, uses, parts, own))
}

/// Whether `value` gives the same whenever it runs, and does nothing else.
///
/// # Safety
/// As [`outside`].
pub(crate) unsafe fn gives_same(starts: &Starts, types: &Core, value: DyadPtr) -> bool {
    let nothing = |asked: Asked| {
        asked.found.iter().all(|found| match found {
            Found::Name(name) => asked.own.contains(name),
            Found::Used(_) | Found::Made(_) => false,
        })
    };
    Asked::of(starts, types, value).is_ok_and(nothing)
}

impl<'a> Asked<'a> {
    /// # Errors
    /// The first thing in `value` that keeps it from being a default.
    ///
    /// # Safety
    /// As [`outside`].
    unsafe fn of(starts: &'a Starts, types: &'a Core, value: DyadPtr) -> Result<Self, Unfit> {
        let mut asked = Asked {
            starts,
            types,
            seen: HashSet::new(),
            known: drop_model::Known::default(),
            found: Vec::new(),
            made: Each::default(),
            own: HashSet::new(),
        };
        asked.ask(value)?;
        Ok(asked)
    }

    fn note(&mut self, used: Use) {
        self.found.push(Found::Used(used));
    }

    /// The defaults that do `outside` run here.
    fn note_made(&mut self, outside: Rc<Outside>) {
        if self.made.is_new(&outside) {
            self.found.push(Found::Made(outside));
        }
    }

    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    unsafe fn ask(&mut self, node: DyadPtr) -> Result<(), Unfit> {
        let types = self.types;
        if node.is_null() {
            return Ok(());
        }
        let node = scope::whole_line(types, node);
        if meta::is_function(node) || !self.seen.insert(node) {
            return Ok(());
        }
        count_steps(1);
        let ty = dyad::ty(node);
        if ty == types.binding_ {
            return self.ask_name(node);
        }
        if ty == types.try_.try_ || ty == types.return_ {
            return Err(Unfit::Leaves);
        }
        if ty == types.scope {
            return self.ask_scope(node);
        }
        if ty == types.waiting.line {
            // What its text calls is known only once it is parsed, where it runs.
            self.note(Use::Unseen);
            let line = &*waiting::line_parts(node).1;
            for &used in line.uses() {
                self.note(Use::Handed(used));
                self.ask(used)?;
            }
            return Ok(());
        }
        if ty == types.square_brackets {
            return self.ask_each(scope::exprs_of(node).unwrap_or(&[]));
        }
        if ty == types.array_ {
            return self.ask_each(array::items(node));
        }
        if super::is_type_value(types, node) {
            return Ok(());
        }
        if let Some((into, _)) = this::field_step(types, node) {
            return self.ask(into);
        }
        if ty == types.deref_ {
            return self.ask(pointer::deref_parts(node).0);
        }
        if ty == types.held_type.held_type {
            self.note(Use::Unseen);
        } else if ty == types.for_ {
            self.own.insert(for_mod::counter_of(node));
        } else if ty == types.declare_ {
            self.own.insert(declare::binding_of(node));
        } else if let Some((place, ended)) = drop_model::memory_ended(types, node) {
            if teardown_of_type(types, gate::under(ended)) != Teardown::Nothing {
                self.note(Use::Ends(place, ended, this::field_written(types, node)));
            }
            if mint::origin(ty) == types.assign {
                self.ask_written(place, *(dyad::value(node) as *const DyadPtr).add(1));
            }
        } else if let Some(t) = start::started(types, node) {
            self.note_made(start::of_type(self.starts, types, t).outside());
        }
        if let Some(union) = union::selected_in(types, node) {
            self.note(Use::Ends(union, read::output_type(types, union), None));
        }
        self.ask_made(drop_model::made_end_once(types, node, &self.known));
        if let Some(slot) = slots::run_by(types, node) {
            self.note(Use::Call(slot, Hands::Unknown));
        }
        let Some((layout, mut words)) = words_of(types, node) else { return Ok(()) };
        if meta::is_record_type(ty) && !this::is_plain(ty) {
            self.note_made(start::held_outside(self.starts, types, node));
            start::held_in(node).for_each(|(at, _)| words[at] = std::ptr::null_mut());
        }
        if layout == Layout::Call {
            self.ask(ty)?;
            self.note(Use::Call(ty, Hands::Call(node)));
            for (_, function) in fn_mod::handed(types, ty, &words) {
                self.note(Use::Handed(function));
            }
        } else if let Read::Executable(Dispatch::Call(f)) = read_kind(types, node) {
            self.note(Use::Call(f, Hands::Unknown));
        }
        self.ask_each(&words)
    }

    /// # Safety
    /// As [`Self::ask`], of each of `nodes`.
    unsafe fn ask_each(&mut self, nodes: &[DyadPtr]) -> Result<(), Unfit> {
        // SAFETY: the caller's.
        nodes.iter().try_for_each(|&node| unsafe { self.ask(node) })
    }

    /// # Safety
    /// `node` must be a scope node from the store.
    unsafe fn ask_scope(&mut self, node: DyadPtr) -> Result<(), Unfit> {
        let lines: Vec<DyadPtr> = scope::lines_run(node).collect();
        if lines.len() > 1 {
            self.note(Use::Line);
        }
        // A name declared by its type makes no value, and ends with the scope too.
        for &item in scope::exit_items(node) {
            let held = drop_model::exit_item_of(item).what;
            if dyad::ty(held) == self.types.binding_ {
                let ty = self.types.type_of(held);
                self.ask_made(teardown_of_type(self.types, ty));
            }
        }
        self.ask_each(&lines)
    }

    fn ask_made(&mut self, teardown: Teardown) {
        if teardown != Teardown::Nothing {
            self.note(Use::Makes(teardown));
        }
    }

    /// `value` is written into `place`: a call through a place of the default's own that holds a
    /// function runs what was written there.
    ///
    /// # Safety
    /// `place` and `value` must be reduced dyads from the store.
    unsafe fn ask_written(&mut self, place: DyadPtr, value: DyadPtr) {
        let own = self.own.contains(&place);
        if own && fn_mod::place_signature(self.types, place).is_some() {
            self.note(Use::Handed(value));
        }
    }

    /// A name with a place, or whose value may change, is read where the default runs; any other
    /// stands for what it names.
    ///
    /// # Safety
    /// `name` must be a binding dyad from the store.
    unsafe fn ask_name(&mut self, name: DyadPtr) -> Result<(), Unfit> {
        let types = self.types;
        if !types.is_storage(name) && !crate::parse::can_change(types, name) {
            return self.ask(types.through(name));
        }
        if let Some((Frame::Call(_), _)) = types.frame_of(name) {
            return Err(Unfit::OfCall(Binding::spelling(name)));
        }
        self.found.push(Found::Name(name));
        Ok(())
    }
}
