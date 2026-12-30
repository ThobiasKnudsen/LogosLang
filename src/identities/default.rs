// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a field's default may be, `size := pub u64 0` and `x := pub i32 g()`: code each new value
//! runs for its own field (›A value of several fields is filled one field at a time‹ [[R105]]),
//! wherever the value is made, so none that needs the call or the function its line stands in; and
//! what it does there, for the code that makes the value to answer for.

use std::collections::HashSet;

use super::binding::Binding;
use super::drop_model::Teardown;
use super::place::{words_of, Layout};
use super::read::{self, read_kind, Dispatch, Read};
use super::start::{self, Starts};
use super::{
    array, declare, drop_model, fn_mod, for_mod, meta, mint, pointer, scope, slots, this, union,
    waiting,
};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Hands, Unfit};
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
#[derive(Debug, Clone, Default)]
pub(crate) struct Outside {
    /// Each thing once, with the call or the line that waits whose run does it, or null.
    pub uses: Vec<(Use, DyadPtr)>,
    /// Each name a line or a loop in it declares.
    pub own: HashSet<DyadPtr>,
}

impl Outside {
    /// What all of `parts` do together.
    pub(crate) fn of_all(parts: impl IntoIterator<Item = Outside>) -> Outside {
        let (mut all, mut seen) = (Outside::default(), HashSet::new());
        for part in parts {
            all.uses.extend(part.uses.into_iter().filter(|&used| seen.insert(used)));
            all.own.extend(part.own);
        }
        all
    }
}

struct Asked<'a> {
    starts: &'a Starts,
    types: &'a Core,
    /// Each node asked (›Reading a program takes time in step with its size; no walk runs once per
    /// path‹ [[R170]]).
    seen: HashSet<DyadPtr>,
    noted: HashSet<(Use, DyadPtr)>,
    outside: Outside,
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
    let mut asked = Asked {
        starts,
        types,
        seen: HashSet::new(),
        noted: HashSet::new(),
        outside: Outside::default(),
    };
    asked.ask(value)?;
    let Outside { mut uses, own } = asked.outside;
    uses.retain(|(used, _)| !matches!(used, Use::Name(name) if own.contains(name)));
    Ok(Outside { uses, own })
}

impl Asked<'_> {
    fn note(&mut self, used: Use) {
        self.note_by(std::ptr::null_mut(), used);
    }

    /// The run of `node` does `used`.
    fn note_by(&mut self, node: DyadPtr, used: Use) {
        if self.noted.insert((used, node)) {
            self.outside.uses.push((used, node));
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
            self.note_by(node, Use::Unseen);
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
            self.note_by(node, Use::Unseen);
        } else if ty == types.for_ {
            self.outside.own.insert(for_mod::counter_of(node));
        } else if ty == types.declare_ {
            self.outside.own.insert(declare::binding_of(node));
        } else if let Some((place, ended)) = drop_model::memory_ended(types, node) {
            self.note(Use::Ends(place, ended, this::field_written(types, node)));
            if mint::origin(ty) == types.assign {
                self.ask_written(place, *(dyad::value(node) as *const DyadPtr).add(1));
            }
        } else if let Some(t) = start::started(types, node) {
            let made = start::of_type(self.starts, types, t).outside(self.starts, types);
            made.uses.into_iter().for_each(|(used, by)| self.note_by(by, used));
            self.outside.own.extend(made.own);
        }
        if let Some(union) = union::selected_in(types, node) {
            self.note(Use::Ends(union, read::output_type(types, union), None));
        }
        self.ask_made(drop_model::made_end(types, node));
        if let Some(slot) = slots::run_by(types, node) {
            self.note_by(node, Use::Call(slot, Hands::Unknown));
        }
        let Some((layout, words)) = words_of(types, node) else { return Ok(()) };
        if layout == Layout::Call {
            self.ask(ty)?;
            self.note_by(node, Use::Call(ty, Hands::Call(node)));
            for (_, function) in fn_mod::handed(types, ty, &words) {
                self.note_by(node, Use::Handed(function));
            }
        } else if let Read::Executable(Dispatch::Call(f)) = read_kind(types, node) {
            self.note_by(node, Use::Call(f, Hands::Unknown));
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
                self.ask_made(drop_model::teardown_of_type(self.types, ty));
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
        let own = self.outside.own.contains(&place);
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
