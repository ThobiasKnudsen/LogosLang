// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a field's default may be, `size := pub u64 0` and `x := pub i32 g()`: code each new value
//! runs for its own field (›A value of several fields is filled one field at a time‹ [[R105]]),
//! wherever the value is made, so none that needs the call or the function its line stands in; and
//! what it does there, for the code that makes the value to answer for.

use std::collections::{HashMap, HashSet};
use std::iter::once;
use std::rc::Rc;

use super::binding::Binding;
use super::drop_model::{teardown_of_type, Teardown};
use super::place::{words_of, Layout};
use super::ran::stands_ran;
use super::read::{self, holders_handed, read_kind, Dispatch, LastStep, Read};
use super::start::{self, Starts};
use super::{
    array, by_copy, carried, declare, drop_model, fn_mod, for_mod, gate, meta, mint, pointer,
    scope, slots, this, union, waiting,
};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{null_terminated, Hands, Unfit};
use crate::Core;

/// One thing a default does that a function doing it itself is checked for where it is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Use {
    /// It reads, writes or points at this name.
    Name(DyadPtr),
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

/// What a default does in the code that runs it.
#[derive(Debug, Default)]
pub(crate) struct Outside {
    /// Each thing once.
    uses: Vec<(Use, Rc<Like>)>,
    /// Of the names a line or a loop in it declares, each that a function it calls or hands on is
    /// held in or reads: no code outside it meets another.
    pub own: HashSet<DyadPtr>,
}

impl Outside {
    pub(crate) fn uses(&self) -> impl Iterator<Item = Use> + '_ {
        self.uses.iter().map(|&(used, _)| used)
    }

    /// Whether a line that waits for the run may run while it does.
    pub(crate) fn may_wait(&self) -> bool {
        self.uses().any(|used| !matches!(used, Use::Name(_) | Use::Line))
    }

    /// What all of `parts` do together.
    pub(crate) fn of_all(parts: impl Iterator<Item = Rc<Outside>>) -> Rc<Outside> {
        let mut each = Each::default();
        let mut parts: Vec<Rc<Outside>> = parts.filter(|part| each.is_new(part)).collect();
        if parts.len() == 1 {
            return parts.remove(0);
        }
        let mut noted = Noted::default();
        for part in &parts {
            noted.note_all(part);
        }
        Rc::new(noted.outside)
    }
}

/// The answers met so far that do anything: values of one type share one, which is noted once
/// (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
struct Each(HashSet<*const Outside>);

impl Each {
    /// Whether `part`, which its asker keeps, does anything and was not met before.
    fn is_new(&mut self, part: &Rc<Outside>) -> bool {
        !part.uses.is_empty() && self.0.insert(Rc::as_ptr(part))
    }
}

/// What is noted of an [`Outside`] so far.
#[derive(Default)]
struct Noted {
    seen: HashSet<Rc<Like>>,
    /// Each function whose names are in [`Outside::own`].
    met: HashSet<DyadPtr>,
    outside: Outside,
}

impl Noted {
    fn note(&mut self, used: Use, like: Rc<Like>) {
        count_steps(1);
        if self.seen.insert(like.clone()) {
            self.outside.uses.push((used, like));
        }
    }

    fn note_all(&mut self, part: &Outside) {
        count_steps(part.own.len());
        self.outside.own.extend(&part.own);
        for (used, like) in &part.uses {
            self.note(*used, like.clone());
        }
    }

    /// Keeps those of the names `own` that code which calls `f` meets.
    ///
    /// # Safety
    /// `f` must be a dyad from the store.
    unsafe fn keep_met(&mut self, own: &HashSet<DyadPtr>, f: DyadPtr) {
        if self.met.insert(f) {
            let met = once(&f).chain(names_read(f)).filter(|&name| own.contains(name));
            self.outside.own.extend(met);
        }
    }
}

/// The names outside `f` that its body reads, where it is a function.
///
/// # Safety
/// `f` must be a dyad from the store.
unsafe fn names_read<'a>(f: DyadPtr) -> &'a [DyadPtr] {
    let read = if meta::is_function(f) { crate::parse::fn_outer(f) } else { &[] };
    count_steps(1 + read.len());
    read
}

/// Whether `name` is written in the text the run starts with, so no program ends or writes it.
///
/// # Safety
/// `name` must be a binding dyad from the store.
unsafe fn is_of_start(types: &Core, name: DyadPtr) -> bool {
    let home = Binding::read(Binding::origin_of(name)).scope;
    !home.is_null() && scope::section_of(home).is_none_or(|s| carried::is_section(types, s))
}

/// Code of a default, whose lines and loops declare the names `own`.
struct Within<'a> {
    starts: &'a Starts,
    types: &'a Core,
    own: &'a HashSet<DyadPtr>,
    /// [`Self::stays_inside`]'s answers.
    inside: HashMap<DyadPtr, bool>,
}

impl Within<'_> {
    /// Whether `f` is a function that does nothing outside the default. One that calls a function
    /// still being read, which may yet do more, reads that one's name, declared outside.
    ///
    /// # Safety
    /// `f` must be a dyad from the store.
    unsafe fn stays_inside(&mut self, f: DyadPtr) -> bool {
        let (types, own) = (self.types, self.own);
        // SAFETY: a function lists binding dyads from the store.
        let inside = |&name: &DyadPtr| unsafe { own.contains(&name) || is_of_start(types, name) };
        *self.inside.entry(f).or_insert_with(|| {
            crate::parse::only_reads(types, f) && names_read(f).iter().all(inside)
        })
    }

    /// # Safety
    /// `used` must hold reduced dyads from the store.
    unsafe fn like(&self, used: Use) -> Like {
        let types = self.types;
        match used {
            Use::Ends(place, ty, field) => {
                let place = self.place_like(place);
                (Use::Ends(std::ptr::null_mut(), ty, field), vec![Some(place)])
            }
            Use::Call(callee, Hands::Call(call)) => {
                // One is made of `at` for each `a[k] = …`, and does what `at` does.
                let callee = match crate::parse::is_finder(callee) {
                    true => crate::parse::found_by(callee),
                    false => callee,
                };
                let args = null_terminated(dyad::value(call) as *const DyadPtr).iter();
                let handed = args.map(|&arg| {
                    let ty = gate::under(read::output_type(types, arg));
                    let place = by_copy::shares(types, ty).then(|| self.place_like(arg))?;
                    // A callee asks which name holds it, and no more.
                    Some(match place {
                        PlaceLike::In(name, _) => PlaceLike::In(name, None),
                        place => place,
                    })
                });
                (Use::Call(callee, Hands::Nothing), handed.collect())
            }
            used => (used, Vec::new()),
        }
    }

    /// # Safety
    /// `node` must be a reduced dyad from the store.
    unsafe fn place_like(&self, node: DyadPtr) -> PlaceLike {
        let types = self.types;
        let held = holders_handed(&mut self.starts.ends.borrow_mut(), types, node, &HashMap::new());
        if let ([name], false) = (&held.roots[..], held.forks) {
            if self.own.contains(name) {
                return PlaceLike::Own;
            }
            if !name.is_null() {
                return PlaceLike::In(*name, held.last);
            }
        }
        let (mut at, mut path) = (node, Vec::new());
        loop {
            if let Some((into, field)) = this::field_step(types, at).filter(|(_, f)| !f.is_null()) {
                path.push(field);
                at = into;
            } else if dyad::ty(at) == types.deref_ {
                path.push(types.deref_);
                at = pointer::deref_parts(at).0;
            } else if let Some(place) = by_copy::handed_where_it_lies(types, at) {
                at = place;
            } else {
                break;
            }
        }
        // A node the pass read for a place gives what lies there, and runs nothing.
        let runs = matches!(read_kind(types, at), Read::Executable(_)) && !stands_ran(types, at);
        if runs && held.roots.is_empty() && !held.forks {
            return PlaceLike::Own;
        }
        path.push(at);
        PlaceLike::By(path)
    }
}

/// A use without the nodes written for it, and for each place it ends or hands on, where a callee
/// may end what that owns, what tells that place apart: two alike do the same.
type Like = (Use, Vec<Option<PlaceLike>>);

#[derive(Debug, PartialEq, Eq, Hash)]
enum PlaceLike {
    /// In a name the default declares or a value it makes, which nothing outside it reaches.
    Own,
    /// In what this name holds, by this last step where it is known.
    In(DyadPtr, Option<LastStep>),
    /// By these fields and pointers, the last first, from a node.
    By(Vec<DyadPtr>),
}

#[cfg(test)]
thread_local! {
    /// How many nodes of defaults this thread asked what they do, and how many times it noted a
    /// thing they do, with the others or where a value is made or read, or looked at a name that
    /// such a thing may meet.
    pub(crate) static DEFAULT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn count_steps(_steps: usize) {
    #[cfg(test)]
    DEFAULT_STEPS.with(|n| n.set(n.get() + _steps));
}

/// A thing a default does, or what a default of a value it makes does.
enum Found {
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
    let mut within = Within { starts, types, own: &own, inside: HashMap::new() };
    let mut noted = Noted::default();
    for found in &found {
        match found {
            Found::Used(Use::Name(name)) if own.contains(name) => {}
            &Found::Used(used) => {
                let called = match used {
                    Use::Call(callee, _) => vec![callee],
                    Use::Handed(value) => drop_model::functions_in(types, value),
                    _ => Vec::new(),
                };
                if called.is_empty() || !called.iter().all(|&f| within.stays_inside(f)) {
                    noted.note(used, Rc::new(within.like(used)));
                    called.into_iter().for_each(|f| noted.keep_met(&own, f));
                }
            }
            Found::Made(made) => noted.note_all(made),
        }
    }
    Ok(noted.outside)
}

/// Whether `value` gives the same whenever it runs, and does nothing else.
///
/// # Safety
/// As [`outside`].
pub(crate) unsafe fn gives_same(starts: &Starts, types: &Core, value: DyadPtr) -> bool {
    let nothing = |asked: Asked| {
        asked.found.iter().all(|found| match found {
            Found::Used(Use::Name(name)) => asked.own.contains(name),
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
            self.note_made(start::of_type(self.starts, types, t).outside(self.starts, types));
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
        self.note(Use::Name(name));
        Ok(())
    }
}
