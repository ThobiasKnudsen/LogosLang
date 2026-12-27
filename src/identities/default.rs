// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a field's default may be, `size := pub u64 0` and `x := pub i32 g()`: code each new value
//! runs for its own field (›A value of several fields is filled one field at a time‹ [[R105]]),
//! wherever the value is made, so none that needs the call or the function its line stands in.

use std::collections::HashSet;

use super::binding::Binding;
use super::drop_model::{AtParse, EndStep};
use super::place::{words_of, Layout};
use super::read::{read_kind, Dispatch, Read};
use super::start::{self, Starts};
use super::{array, declare, drop_model, for_mod, meta, pointer, scope, this, waiting};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::Unfit;
use crate::Core;

/// What a default uses of the code around it, for the code that runs it to answer for.
#[derive(Debug, Clone, Default)]
pub(crate) struct Outside {
    /// The binding of each name it reads or points at, and each function it calls.
    pub reached: Vec<DyadPtr>,
    /// Each name a line or a loop in it declares, which a function written in it may read.
    pub own: HashSet<DyadPtr>,
    /// Whether it runs a line for what the line does, not for its value.
    pub does: bool,
}

impl Outside {
    /// What all of `parts` use together, each name and function once.
    pub(crate) fn of_all(parts: impl IntoIterator<Item = Outside>) -> Outside {
        let (mut all, mut seen) = (Outside::default(), HashSet::new());
        for part in parts {
            all.reached.extend(part.reached.into_iter().filter(|&used| seen.insert(used)));
            all.own.extend(part.own);
            all.does |= part.does;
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
    /// Each name a `move` or a `free` in it ends.
    ended: Vec<DyadPtr>,
    /// Each function it names as a value, which a call through a place may call.
    held: Vec<DyadPtr>,
    calls_a_place: bool,
    outside: Outside,
}

/// The first thing in `value` that keeps it from being a default, or what it uses of the code
/// around it where nothing does.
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
        ended: Vec::new(),
        held: Vec::new(),
        calls_a_place: false,
        outside: Outside::default(),
    };
    asked.ask(value)?;
    if asked.calls_a_place {
        let held = std::mem::take(&mut asked.held);
        held.into_iter().try_for_each(|function| asked.ask_callee(function))?;
    }
    let Asked { ended, mut outside, .. } = asked;
    // The next value would find an outer name dead.
    if let Some(&name) = ended.iter().find(|&name| !outside.own.contains(name)) {
        return Err(Unfit::Ends(Binding::spelling(name)));
    }
    let Outside { reached, own, .. } = &mut outside;
    reached.retain(|used| !own.contains(used));
    Ok(outside)
}

impl Asked<'_> {
    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    unsafe fn ask(&mut self, node: DyadPtr) -> Result<(), Unfit> {
        let types = self.types;
        if node.is_null() {
            return Ok(());
        }
        let node = scope::whole_line(types, node);
        if meta::is_function(node) {
            self.held.push(node);
            return Ok(());
        }
        if !self.seen.insert(node) {
            return Ok(());
        }
        let ty = dyad::ty(node);
        if ty == types.binding_ {
            return self.ask_name(node);
        }
        if ty == types.try_.try_ || ty == types.return_ {
            return Err(Unfit::Leaves);
        }
        if ty == types.declare_ {
            self.outside.own.insert(declare::binding_of(node));
        } else if ty == types.for_ {
            self.outside.own.insert(for_mod::counter_of(node));
        }
        if ty == types.scope {
            let lines: Vec<DyadPtr> = scope::lines_run(node).collect();
            self.outside.does |= lines.len() > 1;
            return self.ask_each(&lines);
        }
        if ty == types.waiting.line {
            // What its text calls is known only once it is parsed, where it runs.
            let line = &*waiting::line_parts(node).1;
            return line.uses().iter().try_for_each(|&used| self.ask_callee(types.through(used)));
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
        if let Some(t) = start::started(types, node) {
            self.take(start::of_type(self.starts, types, t).outside(self.starts, types));
        }
        if let Some((into, _)) = this::field_step(types, node) {
            return self.ask(into);
        }
        if ty == types.deref_ {
            return self.ask(pointer::deref_parts(node).0);
        }
        if let Some(place) = drop_model::ended_place(types, node) {
            self.ask_end(place);
        }
        // What it makes ends by its type's `free`, which may use a name too.
        let teardown = drop_model::teardown_of(types, node);
        drop_model::walk_end(types, teardown, AtParse, &mut |step, _| match step {
            EndStep::Free(free) => self.ask_callee(free),
            EndStep::Block | EndStep::Dyad => Ok(()),
        })?;
        let Some((layout, words)) = words_of(types, node) else { return Ok(()) };
        if layout == Layout::Call {
            self.ask_callee(ty)?;
            // A function handed on is called where it is handed (›A call is a use of every outer
            // name the callee's body reads‹ [[R71]]).
            let handed = words.iter().map(|&word| types.through(word));
            for function in handed.filter(|&word| meta::is_function(word)) {
                self.ask_callee(function)?;
            }
        } else if let Read::Executable(Dispatch::Call(f)) = read_kind(types, node) {
            self.ask_callee(f)?;
        }
        self.ask_each(&words)
    }

    /// `made` is what the defaults that a value made in it starts with use of the code around them.
    fn take(&mut self, made: Outside) {
        self.outside.does |= made.does;
        self.outside.own.extend(made.own);
        self.outside
            .reached
            .extend(made.reached.into_iter().filter(|&used| self.seen.insert(used)));
    }

    /// # Safety
    /// As [`Self::ask`], of each of `nodes`.
    unsafe fn ask_each(&mut self, nodes: &[DyadPtr]) -> Result<(), Unfit> {
        // SAFETY: the caller's.
        nodes.iter().try_for_each(|&node| unsafe { self.ask(node) })
    }

    /// # Safety
    /// `callee` must be what a call in the default calls: a function, or a name that holds one.
    unsafe fn ask_callee(&mut self, callee: DyadPtr) -> Result<(), Unfit> {
        if !meta::is_function(callee) {
            self.calls_a_place = true;
            return self.ask(callee);
        }
        if self.seen.insert(callee) {
            self.outside.reached.push(callee);
        }
        Ok(())
    }

    /// # Safety
    /// `place` must be what a `move` or a `free` in the default ends.
    unsafe fn ask_end(&mut self, mut place: DyadPtr) {
        while let Some((into, _)) = this::field_step(self.types, place) {
            place = into;
        }
        if dyad::ty(place) == self.types.binding_ {
            self.ended.push(place);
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
        self.outside.reached.push(name);
        Ok(())
    }
}
