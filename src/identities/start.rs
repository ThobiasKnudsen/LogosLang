// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a new place of a type starts with before any write, `v := T`: the defaults its fields
//! declare, the empty map where a map lies, a new empty node where its values are nodes, and zero
//! in the bytes no field's write fills (›A value of several fields is filled one field at a time‹
//! [[R105]], ›A declared hashmap is the empty map: `m := hashmap K -> V`‹ [[R17]]). [`of_type`]
//! answers it once for [`super::fills`], which says what that leaves unwritten, and for both tiers,
//! which write it each time the line runs.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cranelift_codegen::ir::{types::I64, Value};

use super::assign::{lower_put, lower_take, put, take};
use super::callable::{self, Callables};
use super::default::Outside;
use super::drop_model::EndAt;
use super::fills::Waits;
use super::read::{carry_of, place_layout, Carry, Ends, Read};
use super::Cx;
use super::{
    array, by_copy, copy, default, drop_model, hashmap, hole, instance, meta, this, union,
};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{Context, RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct StartIds {
    /// What `v := T` runs where a place of `T` starts with something: `[place, type, op]`.
    pub start: DyadPtr,
    pub leaf: DyadPtr,
}

/// Some fields of a type, by their places among its fields.
type FieldsOf = (DyadPtr, Vec<usize>);

/// What a new place starts with and what waits in it, for each type asked of in a run (›Reading a
/// program takes time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
pub(crate) struct Starts {
    starts: RefCell<HashMap<DyadPtr, Rc<Start>>>,
    /// What each default does.
    outsides: RefCell<HashMap<DyadPtr, Rc<Outside>>>,
    /// What the defaults of some fields of a type do together.
    held: RefCell<HashMap<FieldsOf, Rc<Outside>>>,
    /// What [`default`] found of the functions a default hands a place on through.
    pub(crate) ends: RefCell<Ends>,
    /// [`super::fills::in_new`]'s answers.
    pub(crate) waits: RefCell<HashMap<DyadPtr, Waits>>,
}

pub(crate) fn register(cx: &mut Cx, cs: &Callables) -> StartIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["place", "type", "op"],
        &[],
    );
    let start = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(start, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    StartIds { start, leaf }
}

/// What a place holds before any write of it.
#[derive(Debug)]
pub(crate) struct Start {
    /// The bytes that are zero before anything is written, as `(byte, length)`: those of a plain
    /// record no field lies on, and a union's tag. None in what lies in a new block or node, which
    /// is zero already.
    unused: Vec<(usize, usize)>,
    pub(crate) first: First,
}

/// How many runs of unused bytes a [`Start`] keeps before it keeps all between them as one, so
/// the runs of a type take no more steps to go over than its fields.
const MOST_RUNS: usize = 8;

/// What a place is written with where it is made.
#[derive(Debug)]
pub(crate) enum First {
    /// Nothing: the whole place waits for a write.
    Nothing,
    /// The default its field declares.
    Default(Default),
    EmptyMap,
    /// A new node of this type, whose slots hold the defaults its fields declare.
    Node(DyadPtr),
    /// A plain record of the type `t`, its fields in the order of its lines, in a new block where
    /// `t` is kept `behind` a pointer, and what they use of the code around them.
    Record {
        t: DyadPtr,
        behind: bool,
        parts: Vec<Part>,
        outside: Rc<Outside>,
        /// Whether a default gives one of its fields a value that owns something.
        owns: bool,
    },
}

/// A default its place runs as a line of its own.
#[derive(Debug)]
pub(crate) struct Default {
    value: DyadPtr,
    carry: Carry,
    /// What it makes that the place does not take ([`drop_model::makes`]), ended once the place
    /// is written.
    made: Vec<DyadPtr>,
    /// What it uses of the code around it.
    outside: Rc<Outside>,
}

/// A field of a plain record: the bytes of a value it lies on, and what it starts with.
#[derive(Debug)]
pub(crate) struct Part {
    pub(crate) byte: usize,
    pub(crate) length: usize,
    pub(crate) start: Rc<Start>,
    /// Whether a default gives it, or a field inside it, a value that owns something.
    owns: bool,
    /// The field's binding, where what it starts with must be ended.
    ends: Option<DyadPtr>,
}

impl Part {
    /// Whether its start writes one of the bytes from `from` up to `to`, counted as its own are.
    /// `asked` holds each question that found none, so a type is opened once for each place it lies
    /// at (›Reading a program takes time in step with its size; no walk runs once per path‹
    /// [[R170]]).
    fn writes(
        &self,
        from: isize,
        to: isize,
        asked: &mut HashSet<(*const Start, isize, isize)>,
    ) -> bool {
        let at = self.byte as isize;
        if from.max(at) >= to.min(at + self.length as isize) {
            return false;
        }
        let (from, to) = (from - at, to - at);
        match &self.start.first {
            First::Nothing => false,
            First::Record { behind: false, parts, .. } => {
                asked.insert((Rc::as_ptr(&self.start), from, to))
                    && parts.iter().any(|part| part.writes(from, to, asked))
            }
            _ => true,
        }
    }
}

impl Start {
    /// A place that waits for a write of all of it, in memory nothing reads before.
    fn nothing() -> Start {
        Start { unused: Vec::new(), first: First::Nothing }
    }

    /// Writes zero into the unused bytes of a new value at `at`.
    ///
    /// # Safety
    /// `at` must be a place of the type `self` is the answer for, holding nothing yet.
    pub(crate) unsafe fn clear(&self, at: *mut u8) {
        for &(byte, length) in &self.unused {
            std::ptr::write_bytes(at.add(byte), 0, length);
        }
    }

    /// [`Self::clear`]'s compiled half.
    ///
    /// # Safety
    /// As [`Self::clear`].
    pub(crate) unsafe fn lower_clear(
        &self,
        lw: &mut Lowerer,
        at: Value,
    ) -> Result<(), CompileError> {
        lower_clear(lw, At::Bytes(at, 0), &self.unused)
    }

    /// Whether nothing is written into the place.
    fn is_nothing(&self) -> bool {
        matches!(self.first, First::Nothing)
    }

    /// The type of the new block or node whose address the place holds.
    fn block(&self) -> Option<DyadPtr> {
        match self.first {
            First::Node(t) => Some(t),
            First::Record { t, behind: true, .. } => Some(t),
            First::Nothing | First::Default(_) | First::EmptyMap | First::Record { .. } => None,
        }
    }

    /// Whether `v := T` has something to run.
    pub(crate) fn runs(&self) -> bool {
        !self.unused.is_empty() || !self.is_nothing()
    }

    /// Whether a line that waits for the run may run while the place is written.
    fn may_wait(&self) -> bool {
        match &self.first {
            // A new node's slots take the defaults as they stand.
            First::Nothing | First::EmptyMap | First::Node(_) => false,
            First::Default(Default { outside, .. }) | First::Record { outside, .. } => {
                outside.may_wait()
            }
        }
    }

    /// What the defaults it starts with use of the code around them.
    ///
    /// # Safety
    /// `self` must be an answer of [`of_type`], or a part of one.
    pub(crate) unsafe fn outside(&self, starts: &Starts, types: &Core) -> Rc<Outside> {
        match &self.first {
            First::Nothing | First::EmptyMap => Rc::default(),
            First::Default(Default { outside, .. }) | First::Record { outside, .. } => {
                outside.clone()
            }
            &First::Node(t) => {
                let given = defaults(t).enumerate().filter(|(_, default)| !default.is_null());
                held_by(starts, types, t, given.map(|(at, _)| at).collect())
            }
        }
    }
}

/// What the default `value` uses of the code around it, kept from the first time it is asked.
///
/// # Safety
/// `value` must be the default of a field from the store.
unsafe fn outside_of(starts: &Starts, types: &Core, value: DyadPtr) -> Rc<Outside> {
    if let Some(outside) = starts.outsides.borrow().get(&value) {
        return outside.clone();
    }
    let outside = default::outside(starts, types, value);
    let outside = Rc::new(outside.expect("a field takes no default that does not fit"));
    starts.outsides.borrow_mut().insert(value, outside.clone());
    outside
}

/// What the defaults of the fields `at` of `t` use of the code around them, kept from the first
/// time it is asked of a type that is defined.
///
/// # Safety
/// `t` must be a record type from the store, and `at` the places of fields that have a default.
unsafe fn held_by(starts: &Starts, types: &Core, t: DyadPtr, at: Vec<usize>) -> Rc<Outside> {
    if at.is_empty() {
        return Rc::default();
    }
    let asked = (t, at);
    if let Some(outside) = starts.held.borrow().get(&asked) {
        return outside.clone();
    }
    let fields = array::items(meta::record_fields_of(t));
    // SAFETY: a field's default is a reduced dyad from the store.
    let each = |&at: &usize| unsafe { outside_of(starts, types, hole::default_in(fields[at])) };
    let outside = Outside::of_all(starts, types, asked.1.iter().map(each).collect());
    if meta::defined(t) {
        starts.held.borrow_mut().insert(asked, outside.clone());
    }
    outside
}

/// The defaults that the node `node` still holds, each with the place of its field.
///
/// # Safety
/// `node` must be a node from the store of a record type that is not plain.
pub(crate) unsafe fn held_in(node: DyadPtr) -> impl Iterator<Item = (usize, DyadPtr)> {
    let slots = dyad::value(node) as *const DyadPtr;
    defaults(dyad::ty(node)).enumerate().filter(move |&(at, default)| {
        // SAFETY: a node of a record type has a slot for each of its fields.
        !default.is_null() && unsafe { *slots.add(at) } == default
    })
}

/// What the defaults [`held_in`] `node` use of the code around them: a read of such a field runs
/// its default.
///
/// # Safety
/// As [`held_in`].
pub(crate) unsafe fn held_outside(starts: &Starts, types: &Core, node: DyadPtr) -> Rc<Outside> {
    held_by(starts, types, dyad::ty(node), held_in(node).map(|(at, _)| at).collect())
}

/// What a read of the field `at` of `value`, a value of `t`, uses of the code around it: what the
/// field's default does, which runs there where the value is a node that still holds it, or may;
/// `None` where no default runs, as in a `{ … }`, whose type has no record while its functions are
/// read.
///
/// # Safety
/// `value` must be a reduced dyad from the store that gives a value of the type `t`, and `at` the
/// index of one of its fields.
pub(crate) unsafe fn read_outside(
    starts: &Starts,
    types: &Core,
    value: DyadPtr,
    t: DyadPtr,
    at: usize,
) -> Option<Rc<Outside>> {
    if !meta::is_record_type(t) || this::is_plain(t) {
        return None;
    }
    let default = hole::default_in(array::items(meta::record_fields_of(t))[at]);
    if default.is_null() {
        return None;
    }
    let written =
        dyad::ty(value) == t && *(dyad::value(value) as *const DyadPtr).add(at) != default;
    (!written).then(|| outside_of(starts, types, default))
}

/// The default each field of `t` declares, null for none.
///
/// # Safety
/// `t` must be a record type from the store.
unsafe fn defaults(t: DyadPtr) -> impl Iterator<Item = DyadPtr> {
    // SAFETY: each field is a hole from the store.
    array::items(meta::record_fields_of(t)).iter().map(|&field| unsafe { hole::default_in(field) })
}

/// What a new place of type `t` starts with, kept from the first time it is asked of a type that
/// is defined.
///
/// # Safety
/// `t` must be a type node from the store.
pub(crate) unsafe fn of_type(starts: &Starts, types: &Core, t: DyadPtr) -> Rc<Start> {
    if let Some(start) = starts.starts.borrow().get(&t) {
        return start.clone();
    }
    let start = Rc::new(read_off(starts, types, t));
    if meta::is_record_type(t) && meta::defined(t) {
        starts.starts.borrow_mut().insert(t, start.clone());
    }
    start
}

/// # Safety
/// As [`of_type`].
unsafe fn read_off(starts: &Starts, types: &Core, t: DyadPtr) -> Start {
    #[cfg(test)]
    START_STEPS.with(|n| n.set(n.get() + 1));
    let only = |first| Start { unused: Vec::new(), first };
    if hashmap::is_hashmap(types, t) {
        return only(First::EmptyMap);
    }
    // A type whose nodes run has no value.
    if !meta::is_record_type(t) || !meta::run_body_of(t).is_null() {
        return Start::nothing();
    }
    // A union holds no member until one is written.
    if union::is_union(types, t) {
        return Start { unused: vec![(0, union::TAG_BYTES)], first: First::Nothing };
    }
    let behind = match place_layout(types, t) {
        Some((Read::Container(_), _)) if meta::is_node_valued(t) => return only(First::Node(t)),
        Some((Read::Behind(_), _)) => true,
        Some((Read::Aggregate, _)) if meta::defined(t) => false,
        _ => return Start::nothing(),
    };
    let parts = parts_of(starts, types, t);
    let unused = if behind { Vec::new() } else { unused_bytes(t, &parts) };
    let first = if !parts.is_empty() && parts.iter().all(|p| p.start.is_nothing()) {
        First::Nothing
    } else {
        // SAFETY: each part is an answer of this read.
        let each = parts.iter().map(|p| unsafe { p.start.outside(starts, types) });
        let outside = Outside::of_all(starts, types, each.collect());
        let owns = parts.iter().any(|p| p.owns);
        First::Record { t, behind, parts, outside, owns }
    };
    Start { unused, first }
}

/// The fields of the plain record `t`, in the order of its lines.
///
/// # Safety
/// `t` must be a record type from the store.
unsafe fn parts_of(starts: &Starts, types: &Core, t: DyadPtr) -> Vec<Part> {
    let bindings = array::items(meta::record_field_bindings_of(t));
    // SAFETY: each field is a hole from the store, and a record keeps a binding for each.
    let part = |((field, byte), &binding)| unsafe {
        let start = of_field(starts, types, t, field);
        let given = match &start.first {
            First::Nothing | First::EmptyMap => false,
            First::Default(_) => true,
            // No default of a node owns anything ([`owned_by_a_node`]).
            First::Node(_) => false,
            First::Record { owns, .. } => *owns,
        };
        let needs = copy::field_needs_owner(types, binding);
        Part {
            byte,
            length: by_copy::place_width(types, hole::type_in(field)),
            owns: given && needs,
            ends: (needs && (given || start.block().is_some())).then_some(binding),
            start,
        }
    };
    instance::field_offsets(t).zip(bindings).map(part).collect()
}

/// Each two of `parts` that share a byte, by their places among them.
pub(crate) fn on_shared_bytes(parts: &[Part]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut by_byte: Vec<usize> = (0..parts.len()).collect();
    by_byte.sort_by_key(|&k| parts[k].byte);
    (0..by_byte.len()).flat_map(move |i| {
        let first = by_byte[i];
        let end = parts[first].byte + parts[first].length;
        let after = by_byte[i + 1..].iter().copied().take_while(|&k| parts[k].byte < end);
        after.map(|next| (first, next)).collect::<Vec<_>>()
    })
}

/// The binding of the first field of `t`, a type whose values are nodes, whose default gives it
/// something to own: stand-in for #1077.
///
/// # Safety
/// As [`over_an_owner`].
pub(crate) unsafe fn owned_by_a_node(types: &Core, t: DyadPtr) -> Option<DyadPtr> {
    if this::is_plain(t) {
        return None;
    }
    let mut fields = defaults(t).zip(array::items(meta::record_field_bindings_of(t)));
    // SAFETY: a record keeps a binding for each field.
    let owns = |b| unsafe { copy::field_needs_owner(types, b) };
    fields.find(|&(default, &b)| !default.is_null() && owns(b)).map(|(_, &b)| b)
}

/// The first field of the record type `t` that each new value writes over what an earlier line's
/// field starts with and owns, which nothing would end then (›Inside a type body, where a field
/// starts is its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]): that
/// earlier field's binding, then its own. The address of a new block or node, where no default gives
/// it something to own, may give way to another of its type, which the earlier field then ends.
///
/// # Safety
/// `t` must be a record type from the store, its fields laid out.
pub(crate) unsafe fn over_an_owner(
    starts: &Starts,
    types: &Core,
    t: DyadPtr,
) -> Option<(DyadPtr, DyadPtr)> {
    // A node keeps each field in a slot of its own.
    if !this::is_plain(t) || copy::owning_fields(types, t).next().is_none() {
        return None;
    }
    let parts = parts_of(starts, types, t);
    let fields = array::items(meta::record_field_bindings_of(t));
    let lost = |&(over, under): &(usize, usize)| {
        let (owner, over) = (&parts[under], &parts[over]);
        let (from, to) = (owner.byte as isize, (owner.byte + owner.length) as isize);
        let replaced = owner.byte == over.byte && owner.start.block() == over.start.block();
        let owns = owner.ends.is_some() && (owner.owns || !replaced);
        owns && over.writes(from, to, &mut HashSet::new())
    };
    let pairs = on_shared_bytes(&parts).map(|(a, b)| (a.max(b), a.min(b)));
    pairs.filter(lost).min().map(|(over, under)| (fields[under], fields[over]))
}

/// The bytes of a value of the plain record `t`, whose fields are `parts`, that no field lies on,
/// and those unused in each field.
///
/// # Safety
/// `t` must be a record type from the store, its values their own bytes.
unsafe fn unused_bytes(t: DyadPtr, parts: &[Part]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut fields = Vec::with_capacity(parts.len() + 1);
    for part in parts {
        fields.push((part.byte, part.length));
        runs.extend(part.start.unused.iter().map(|&(byte, length)| (part.byte + byte, length)));
    }
    fields.push((meta::block_bytes_of(t) as usize, 0));
    fields.sort_unstable();
    let mut end = 0;
    for (byte, length) in fields {
        if byte > end {
            runs.push((end, byte - end));
        }
        end = end.max(byte + length);
    }
    runs.sort_unstable();
    if runs.len() > MOST_RUNS {
        let end = runs.iter().map(|&(byte, length)| byte + length).max().unwrap_or_default();
        return vec![(runs[0].0, end - runs[0].0)];
    }
    runs
}

/// What a field of the plain record `t` starts with: its default, else what its type starts with.
/// A value that starts in a value of its own type would start without end, and a node whose fields
/// declare no default is made by the write of the field, so both start with nothing.
///
/// # Safety
/// `field` must be the hole of a field of `t` from the store.
unsafe fn of_field(starts: &Starts, types: &Core, t: DyadPtr, field: DyadPtr) -> Rc<Start> {
    let (own, value) = (hole::type_in(field), hole::default_in(field));
    if !value.is_null() {
        return Rc::new(carry_of(types, own).map_or(Start::nothing(), |carry| {
            // SAFETY: a default is a reduced dyad from the store.
            let (made, outside) = unsafe {
                (drop_model::makes(types, value, true), outside_of(starts, types, value))
            };
            let default = Default { value, carry, made, outside };
            Start { unused: Vec::new(), first: First::Default(default) }
        }));
    }
    if own == t {
        return Rc::new(Start::nothing());
    }
    let start = of_type(starts, types, own);
    match start.first {
        First::Node(node) if defaults(node).all(|default| default.is_null()) => {
            Rc::new(Start::nothing())
        }
        _ => start,
    }
}

#[cfg(test)]
thread_local! {
    /// How many times the fields of a type were gone over on this thread, for what a place of it
    /// starts with or what waits in it.
    pub(crate) static START_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What `v := t` runs: `place` written with what a place of `t` starts with.
pub(crate) fn build(store: &mut Store, types: &Core, place: DyadPtr, t: DyadPtr) -> DyadPtr {
    store.alloc_words(types.start.start, &[place, t, types.start.leaf])
}

/// The type whose start `node` writes into a place; `None` for a node that writes none.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(super) unsafe fn started(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.start.start).then(|| parts(node).1)
}

/// # Safety
/// `node` must be a node [`build`] made.
unsafe fn parts(node: DyadPtr) -> (DyadPtr, DyadPtr) {
    let ops = dyad::value(node) as *const DyadPtr;
    (*ops, *ops.add(1))
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node [`build`] made, its place laid out for its type.
    unsafe {
        let (place, t) = parts(node);
        let at = rt.place_addr(place).ok_or(RunError::NoActivation)?;
        let start = of_type(&rt.store.starts, rt.types(), t);
        start.clear(at);
        rt.while_running(std::ptr::null_mut(), node, |rt| write(rt, at, &start))?;
    }
    Ok(0)
}

/// # Safety
/// `at` must be a place of the type `start` is the answer for, holding nothing to end.
unsafe fn write(rt: &mut Runtime, at: *mut u8, start: &Start) -> Result<(), RunError> {
    match &start.first {
        First::Nothing => {}
        First::Default(Default { value, carry, made, .. }) => {
            let mark = rt.line_mark();
            rt.push_plan(made);
            let written = take(rt, *carry, *value).map(|taken| put(*carry, at, taken));
            rt.pop_plan();
            drop_model::end_line(rt, mark, written)?;
        }
        First::EmptyMap => std::ptr::write_unaligned(at.cast::<usize>(), 0),
        &First::Node(t) => {
            let node = this::empty_node(rt.store(), t);
            std::ptr::write_unaligned(at.cast::<usize>(), node as usize);
        }
        &First::Record { t, behind, ref parts, .. } => {
            let record = if behind { drop_model::new_behind(rt, t)? } else { at };
            for (made, part) in parts.iter().enumerate() {
                if let Err(fault) = write(rt, record.add(part.byte), &part.start) {
                    let _ = unmake(rt, record, start, made);
                    return Err(fault);
                }
            }
            // The place holds the value only once it is whole: a fault before ends its fields, not
            // it (›A checked error is a fault: the task that hit it is cancelled‹ [[R141]]).
            if behind {
                std::ptr::write_unaligned(at.cast::<usize>(), record as usize);
            }
        }
    }
    Ok(())
}

/// Ends what the first `made` fields of a new record at `record`, which never came whole, start
/// with, last first, one that faults skipping the rest; then frees the record's block.
///
/// # Safety
/// `start` must be what the record starts with, its first `made` fields written.
unsafe fn unmake(
    rt: &mut Runtime,
    record: *mut u8,
    start: &Start,
    made: usize,
) -> Result<(), RunError> {
    let First::Record { behind, parts, .. } = &start.first else {
        return Ok(());
    };
    let ended = parts[..made].iter().rev().filter_map(|part| part.ends).try_for_each(|field| {
        let ty = rt.types().type_of(field);
        // SAFETY: the field is written.
        unsafe {
            let held = (record as i64).take_part(rt.types(), field, ty);
            drop_model::end_of_type(rt, ty, held).map(|_| ())
        }
    });
    if *behind {
        drop_model::heap_free(record);
        rt.note_free();
    }
    ended
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let (place, t) = parts(node);
        let start = of_type(lw.starts(), lw.types(), t);
        lower_clear(lw, At::Place(place), &start.unused)?;
        let write = |lw: &mut Lowerer| lower_write(lw, At::Place(place), &start);
        if start.may_wait() {
            lw.while_running(node, write)?;
        } else {
            write(lw)?;
        }
    }
    Ok(lw.const_i32(0))
}

/// The longest run of bytes compiled code writes zero into without a call.
const SHORT_RUN: usize = 64;

/// Writes zero into the `runs` of bytes at `at`, a short one in place and a long one by a call, so
/// the code of a line stays in step with its text.
///
/// # Safety
/// `at` must be a place that holds the bytes.
unsafe fn lower_clear(
    lw: &mut Lowerer,
    at: At,
    runs: &[(usize, usize)],
) -> Result<(), CompileError> {
    for &(byte, length) in runs {
        match at {
            At::Place(place) if length <= SHORT_RUN => lw.clear_place(place, byte, length)?,
            At::Bytes(base, offset) if length <= SHORT_RUN => {
                lw.zero_bytes(base, offset as usize + byte, length);
            }
            _ => {
                let (base, offset) = at.bytes(lw)?;
                let from = lw.offset_addr(base, offset + byte as i64);
                let length = lw.const_i64(length as i64);
                lw.call_seed(compiled_clear as *const () as usize, &[from, length])?;
            }
        }
    }
    Ok(())
}

/// # Safety
/// Called only by compiled code, with its context and `length` writable bytes at `at`.
unsafe extern "C" fn compiled_clear(_: *mut Context, at: *mut u8, length: usize) -> i64 {
    std::ptr::write_bytes(at, 0, length);
    0
}

/// Where compiled code writes a start: a name's place, whose one word may be kept in a register,
/// or the bytes this far past an address.
#[derive(Clone, Copy)]
enum At {
    Place(DyadPtr),
    Bytes(Value, i64),
}

impl At {
    /// # Safety
    /// A [`At::Place`] must be a place eight bytes wide.
    unsafe fn write_word(self, lw: &mut Lowerer, word: Value) -> Result<(), CompileError> {
        match self {
            At::Place(place) => lw.write_place(place, I64, word),
            At::Bytes(base, offset) => {
                lw.store_at(I64, base, offset, word);
                Ok(())
            }
        }
    }

    /// # Safety
    /// A [`At::Place`] must be a place node from the store.
    unsafe fn bytes(self, lw: &mut Lowerer) -> Result<(Value, i64), CompileError> {
        match self {
            At::Place(place) => Ok((lw.place_addr(place)?, 0)),
            At::Bytes(base, offset) => Ok((base, offset)),
        }
    }
}

/// [`write`]'s compiled half.
///
/// # Safety
/// As [`write`].
unsafe fn lower_write(lw: &mut Lowerer, at: At, start: &Start) -> Result<(), CompileError> {
    match &start.first {
        First::Nothing => Ok(()),
        &First::Default(Default { value, carry, ref made, .. }) => {
            let (base, offset) = at.bytes(lw)?;
            lw.lower_own_line(value, made.clone(), |lw| {
                let taken = lower_take(lw, carry, value)?;
                lower_put(lw, carry, base, offset, taken);
                Ok(())
            })
        }
        First::EmptyMap => {
            let empty = lw.const_i64(0);
            at.write_word(lw, empty)
        }
        &First::Node(t) => {
            let t = lw.node_addr(t);
            let node = lw.call_seed(compiled_empty_node as *const () as usize, &[t])?;
            at.write_word(lw, node)
        }
        &First::Record { t, behind, ref parts, .. } => {
            let (base, offset) =
                if behind { (by_copy::lower_new_behind(lw, t)?, 0) } else { at.bytes(lw)? };
            let record = lw.offset_addr(base, offset);
            lw.making(record, t, parts, |lw, part| {
                lower_write(lw, At::Bytes(base, offset + part.byte as i64), &part.start)
            })?;
            if behind {
                at.write_word(lw, record)?;
            }
            Ok(())
        }
    }
}

/// [`unmake`] compiled, for a new record of `t`.
///
/// # Safety
/// As [`unmake`].
pub(crate) unsafe fn lower_unmake(
    lw: &mut Lowerer,
    record: Value,
    t: DyadPtr,
    made: usize,
) -> Result<Value, CompileError> {
    let (t, made) = (lw.node_addr(t), lw.const_i64(made as i64));
    lw.call_seed(compiled_unmake as *const () as usize, &[record, t, made])
}

/// # Safety
/// Called only by compiled code, with its context and what [`lower_unmake`] was handed.
unsafe extern "C" fn compiled_unmake(
    ctx: *mut Context,
    record: *mut u8,
    t: DyadPtr,
    made: i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract.
        unsafe {
            let start = of_type(&rt.store.starts, rt.types(), t);
            unmake(rt, record, &start, made as usize).map(|()| 0)
        }
    })
}

/// # Safety
/// Called only by compiled code, with its context and a type whose values are nodes.
unsafe extern "C" fn compiled_empty_node(ctx: *mut Context, t: DyadPtr) -> i64 {
    this::empty_node((*crate::run::runtime_of(ctx)).store(), t) as i64
}
