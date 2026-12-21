// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a node of a parse's right side would freeze by running once, as the parse does: the first
//! word in it that can change later, where it also reads a value of the parse's own, which ends
//! before the placed node runs (›A tape read checked against a number type reads as that number‹
//! [[R229]]).

use super::binding::Binding;
use super::place::{in_running_call, makes_for_line, running_read, words_of, Layout};
use super::read::{output_type, read_kind, Dispatch, Read};
use super::{array, copy, declare, gate, hole, meta, numtype, scope, tape, this};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::Core;
use std::collections::HashMap;

/// A word that can give something else when it is read later.
#[derive(Clone, Copy)]
enum Word {
    Name(DyadPtr),
    /// A call that takes no value of the parse's own, by its callee.
    Call(DyadPtr),
    /// A line of the tape found by running code, so what it holds is not known before.
    Line,
}

struct Asked<'a> {
    types: &'a Core,
    /// Each node asked, with whether it reads a value of the parse's own (›Reading a program takes
    /// time in step with its size; no walk runs once per path‹ [[R170]]).
    seen: HashMap<DyadPtr, bool>,
    /// The first value of the parse's own: its name, null for one without.
    own: Option<DyadPtr>,
    changes: Option<Word>,
    /// The lines held for the run in it, asked once they are parsed.
    held: Vec<DyadPtr>,
}

/// `run`, which runs `node` for a line that keeps what it gives: refused where `node` reads a
/// value of the parse's own, `beside` where what stands over it already does, and holds a word that
/// can change later, whose value now the line would keep.
///
/// # Safety
/// `node` must be a reduced dyad from the store; `beside` a name's binding, or null for a value no
/// name holds.
pub(super) unsafe fn run_once<T>(
    rt: &mut Runtime,
    node: DyadPtr,
    beside: Option<DyadPtr>,
    run: impl FnOnce(&mut Runtime) -> Result<T, RunError>,
) -> Result<T, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let mut asked =
        Asked { types, seen: HashMap::new(), own: beside, changes: None, held: Vec::new() };
    asked.reads_own(rt, node);
    let Some(own) = asked.own else { return run(rt) };
    if let Some(word) = asked.changes {
        return Err(RunError::Freezes(Box::new((own_name(own), word_name(types, own, word)))));
    }
    let lines: Vec<_> = asked.held.iter().map(|&line| super::waiting::line_parts(line).1).collect();
    let before: Vec<_> = lines.iter().map(|&line| (*line).beside().replace(Some(own))).collect();
    let ran = run(rt);
    for (&line, before) in lines.iter().zip(before).rev() {
        (*line).beside().set(before);
    }
    ran
}

impl Asked<'_> {
    /// Whether `node` reads a value of the parse's own; the words in it that can change are noted
    /// as they are met.
    ///
    /// # Safety
    /// `node` must be null or a reduced dyad from the store.
    unsafe fn reads_own(&mut self, rt: &mut Runtime, node: DyadPtr) -> bool {
        let node = scope::whole_line(self.types, node);
        if node.is_null() {
            return false;
        }
        if let Some(&own) = self.seen.get(&node) {
            return own;
        }
        self.seen.insert(node, false);
        let own = self.ask(rt, node);
        self.seen.insert(node, own);
        own
    }

    /// # Safety
    /// As [`Self::reads_own`], `node` a whole line.
    unsafe fn ask(&mut self, rt: &mut Runtime, node: DyadPtr) -> bool {
        let types = self.types;
        let ty = dyad::ty(node);
        if ty == types.waiting.line {
            self.held.push(node);
            return false;
        }
        if meta::is_function(node) {
            return false;
        }
        if this::is_field_read(types, node) && this::is_fill(types, node) {
            // A field nothing filled is the run's own error.
            return this::held(rt, node).is_ok_and(|held| self.reads_own(rt, held));
        }
        let place = place_read(types, node);
        if in_running_call(rt, place) {
            return self.notes_own(place);
        }
        if dyad::ty(place) == types.binding_ {
            // A field's name reads nothing alone: the pointer beside it says what is read.
            if !Binding::read(place).is_field()
                && (crate::parse::can_change(types, place)
                    || reaches_mut(types, output_type(types, node), &mut Vec::new()))
            {
                self.changes(Word::Name(place));
            }
            return false;
        }
        if place != node {
            let own = self.reads_own(rt, place);
            if !own && makes_for_line(rt, place) {
                self.own.get_or_insert(std::ptr::null_mut());
                return true;
            }
            return own;
        }
        if tape::names_line(types, node) {
            if !tape::is_named_by_reads(types, node) {
                self.changes(Word::Line);
                return false;
            }
            return tape::named_line(rt, node)
                .is_some_and(|line| line.is_ok_and(|line| self.reads_own(rt, line)));
        }
        if ty == types.declare_ {
            let own = self.reads_own(rt, declare::rhs_of(node));
            self.seen.insert(declare::binding_of(node), own);
            return own;
        }
        if ty == types.scope {
            let lines: Vec<DyadPtr> = scope::lines_run(node).collect();
            return self.any_reads_own(rt, &lines);
        }
        if ty == types.square_brackets {
            return self.any_reads_own(rt, scope::exprs_of(node).unwrap_or(&[]));
        }
        let Some((layout, words)) = words_of(types, node) else { return false };
        let mut own = layout == Layout::Call && self.reads_own(rt, ty);
        for (i, &word) in words.iter().enumerate() {
            own |= if layout == Layout::Call && takes_node(types, ty, i) {
                running_read(rt, word).is_some_and(|place| self.notes_own(place))
            } else {
                self.reads_own(rt, word)
            };
        }
        if let Read::Executable(Dispatch::Call(f)) = read_kind(types, node) {
            let same =
                meta::is_function(f) && crate::parse::same_whenever_run(rt.store(), types, f);
            if !own && !same {
                self.changes(Word::Call(f));
            }
        }
        own
    }

    /// # Safety
    /// As [`Self::reads_own`], of each of `nodes`.
    unsafe fn any_reads_own(&mut self, rt: &mut Runtime, nodes: &[DyadPtr]) -> bool {
        let mut own = false;
        for &node in nodes {
            own |= self.reads_own(rt, node);
        }
        own
    }

    /// `true`, with `place`, one of the running call, noted as the value of the parse's own.
    ///
    /// # Safety
    /// `place` must be a valid dyad from the store.
    unsafe fn notes_own(&mut self, place: DyadPtr) -> bool {
        let named = dyad::ty(place) == self.types.binding_;
        self.own.get_or_insert(if named { place } else { std::ptr::null_mut() });
        true
    }

    fn changes(&mut self, word: Word) {
        self.changes.get_or_insert(word);
    }
}

/// The place `node` reads: what its fields are read in, down to what is no field; `node` itself
/// for any other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn place_read(types: &Core, mut node: DyadPtr) -> DyadPtr {
    while let Some((into, _)) = this::field_step(types, node) {
        node = scope::whole_line(types, into);
    }
    node
}

/// Whether a value of type `ty` holds the address of a place that can be written.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn reaches_mut(types: &Core, ty: DyadPtr, seen: &mut Vec<DyadPtr>) -> bool {
    let ty = gate::under(ty);
    if ty.is_null() || seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    if numtype::is_pointer_type(ty) {
        let to = numtype::gated_pointee_of(ty);
        return gate::has(to, types.mut_) || reaches_mut(types, to, seen);
    }
    meta::is_record_type(ty) && copy::fields(ty).any(|(_, field)| reaches_mut(types, field, seen))
}

/// Whether parameter `i` of `callee` takes the node it is handed, so that the call freezes no word
/// in it, where a receiver takes the value it is called on.
///
/// # Safety
/// `callee` must be a function node or a place a signature types.
unsafe fn takes_node(types: &Core, callee: DyadPtr, i: usize) -> bool {
    !super::is_receiver(callee, i)
        && super::fn_mod::call_parts(types, callee).is_some_and(|(input, _)| {
            let params = array::items(meta::record_fields_of(input));
            params.get(i).is_some_and(|&param| hole::type_in(param) == types.dyad_)
        })
}

/// How the parse wrote `own`; `None` for a value no name holds, and for the unspelled name `&`
/// holds one in.
///
/// # Safety
/// `own` must be null or a name's binding.
unsafe fn own_name(own: DyadPtr) -> Option<String> {
    (!own.is_null()).then(|| Binding::spelling(own)).filter(|name| !name.is_empty())
}

/// How the parse that reads `own` wrote `word`; `None` for a word it wrote no name of.
///
/// # Safety
/// `own` must be null or a name's binding, `word` one of a node that reads it.
unsafe fn word_name(types: &Core, own: DyadPtr, word: Word) -> Option<String> {
    match word {
        Word::Name(name) => Some(Binding::spelling(name)),
        Word::Line => None,
        Word::Call(f) => {
            let Some((Frame::Call(parse), _)) = types.frame_of(own) else { return None };
            let read = crate::parse::fn_outer(parse).iter().find(|&&b| types.through(b) == f)?;
            Some(Binding::spelling(*read) + "()")
        }
    }
}
