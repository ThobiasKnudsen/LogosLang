// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a new place of a type starts with before any write, `v := T`: the defaults its fields
//! declare, the empty map where a map lies, a new empty node where its values are nodes, and zero
//! in the bytes no field's write fills (›A value of several fields is filled one field at a time‹
//! [[R105]], ›A declared hashmap is the empty map: `m := hashmap K -> V`‹ [[R17]]). [`of_type`]
//! answers it once for [`super::fills`], which says what that leaves unwritten, and for both tiers,
//! which write it each time the line runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use cranelift_codegen::ir::{types::I64, Value};

use super::assign::{lower_put, lower_take, put, take};
use super::callable::{self, Callables};
use super::fills::Waits;
use super::read::{carry_of, place_layout, Carry, Read};
use super::{array, by_copy, drop_model, hashmap, hole, instance, meta, this, union, Cx};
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

/// What a new place starts with and what waits in it, for each type asked of in a run (›Reading a
/// program takes time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
pub(crate) struct Starts {
    starts: RefCell<HashMap<DyadPtr, Rc<Start>>>,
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
    Default(DyadPtr, Carry),
    EmptyMap,
    /// A new node of this type, whose slots hold the defaults its fields declare and the values
    /// `held` start with.
    Node {
        t: DyadPtr,
        held: Vec<Held>,
    },
    /// A plain record, its fields in the order of its lines, in a new block where its type is kept
    /// `behind` a pointer.
    Record {
        behind: Option<DyadPtr>,
        parts: Vec<Part>,
    },
}

/// A field of a plain record: the bytes of a value it lies on, and what it starts with.
#[derive(Debug)]
pub(crate) struct Part {
    pub(crate) byte: usize,
    pub(crate) length: usize,
    pub(crate) start: Rc<Start>,
}

/// A field of a node whose slot holds a node of the field's type from the start, and what the value
/// in it starts with.
#[derive(Debug)]
pub(crate) struct Held {
    pub(crate) slot: usize,
    ty: DyadPtr,
    width: usize,
    pub(crate) start: Rc<Start>,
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

    /// Whether `v := T` has something to run.
    pub(crate) fn runs(&self) -> bool {
        !self.unused.is_empty() || !self.is_nothing()
    }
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
    if starts_as_node(types, t) {
        return only(First::Node { t, held: held(starts, types, t) });
    }
    let behind = match place_layout(types, t) {
        Some((Read::Behind(t), _)) => Some(t),
        Some((Read::Aggregate, _)) if meta::defined(t) => None,
        _ => return Start::nothing(),
    };
    let parts: Vec<Part> = instance::field_offsets(t)
        .map(|(field, byte)| Part {
            byte,
            length: by_copy::place_width(types, hole::type_in(field)),
            start: of_field(starts, types, t, field),
        })
        .collect();
    let unused = if behind.is_none() { unused_bytes(t, &parts) } else { Vec::new() };
    let first = if !parts.is_empty() && parts.iter().all(|p| p.start.is_nothing()) {
        First::Nothing
    } else {
        First::Record { behind, parts }
    };
    Start { unused, first }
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

/// Whether a new place of `t` holds a new node: `t` is a type whose values are nodes that do not
/// run.
///
/// # Safety
/// As [`of_type`].
unsafe fn starts_as_node(types: &Core, t: DyadPtr) -> bool {
    meta::is_record_type(t)
        && meta::run_body_of(t).is_null()
        && meta::is_node_valued(t)
        && !union::is_union(types, t)
        && matches!(place_layout(types, t), Some((Read::Container(_), _)))
}

/// The fields of `t`, a type whose values are nodes, that start as a node of their own type: each
/// with no default whose value is written part by part, as in a plain record.
///
/// # Safety
/// As [`of_type`].
unsafe fn held(starts: &Starts, types: &Core, t: DyadPtr) -> Vec<Held> {
    let mut held = Vec::new();
    for (slot, &field) in array::items(meta::record_fields_of(t)).iter().enumerate() {
        let ty = hole::type_in(field);
        let in_parts = hashmap::is_hashmap(types, ty)
            || matches!(place_layout(types, ty), Some((Read::Behind(_) | Read::Aggregate, _)));
        if in_parts && hole::default_in(field).is_null() {
            let width = by_copy::place_width(types, ty);
            held.push(Held { slot, ty, width, start: of_field(starts, types, t, field) });
        }
    }
    held
}

/// What a field of the record `t` starts with: its default, else what its type starts with.
/// A value that starts in a value of its own type would start without end, and a node whose fields
/// declare no default is made by the write of the field, so both start with nothing; a node in it
/// holds only the defaults its fields declare, since two types may hold each other.
///
/// # Safety
/// `field` must be the hole of a field of `t`, a record type from the store.
unsafe fn of_field(starts: &Starts, types: &Core, t: DyadPtr, field: DyadPtr) -> Rc<Start> {
    let (own, default) = (hole::type_in(field), hole::default_in(field));
    if !default.is_null() {
        let carry = carry_of(types, own);
        return Rc::new(carry.map_or(Start::nothing(), |carry| Start {
            unused: Vec::new(),
            first: First::Default(default, carry),
        }));
    }
    if own == t {
        return Rc::new(Start::nothing());
    }
    if starts_as_node(types, own) {
        let first = if declares_default(own) {
            First::Node { t: own, held: Vec::new() }
        } else {
            First::Nothing
        };
        return Rc::new(Start { unused: Vec::new(), first });
    }
    of_type(starts, types, own)
}

/// Whether a field of `t` declares a default.
///
/// # Safety
/// `t` must be a record type from the store.
unsafe fn declares_default(t: DyadPtr) -> bool {
    // SAFETY: each field is a hole from the store.
    let default = |&field: &DyadPtr| unsafe { hole::default_in(field) };
    array::items(meta::record_fields_of(t)).iter().any(|field| !default(field).is_null())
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
        write(rt, at, &start)?;
    }
    Ok(0)
}

/// # Safety
/// `at` must be a place of the type `start` is the answer for, holding nothing to end.
unsafe fn write(rt: &mut Runtime, at: *mut u8, start: &Start) -> Result<(), RunError> {
    match &start.first {
        First::Nothing => {}
        &First::Default(default, carry) => {
            let taken = take(rt, carry, default)?;
            put(carry, at, taken);
        }
        First::EmptyMap => std::ptr::write_unaligned(at.cast::<usize>(), 0),
        First::Node { t, held } => {
            let node = new_node(rt, *t, held)?;
            std::ptr::write_unaligned(at.cast::<usize>(), node as usize);
        }
        First::Record { behind, parts } => {
            let mut base = at;
            if let &Some(t) = behind {
                base = drop_model::new_behind(rt, t)?;
                std::ptr::write_unaligned(at.cast::<usize>(), base as usize);
            }
            for part in parts {
                write(rt, base.add(part.byte), &part.start)?;
            }
        }
    }
    Ok(())
}

/// A new node of `t`, each slot of `held` with a new node of its field's type, started.
///
/// # Safety
/// `held` must be [`held`]'s answer for `t`, or empty.
unsafe fn new_node(rt: &mut Runtime, t: DyadPtr, held: &[Held]) -> Result<DyadPtr, RunError> {
    let types: *const Core = rt.types();
    let node = this::empty_node(rt.store(), t);
    this::own_values(rt.store(), &*types, node);
    for Held { slot, ty, width, start } in held {
        let value = rt.store().alloc_blob(*ty, &vec![0; *width]);
        write(rt, dyad::value(value), start)?;
        *(dyad::value(node) as *mut DyadPtr).add(*slot) = value;
    }
    Ok(node)
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let (place, t) = parts(node);
        let start = of_type(lw.starts(), lw.types(), t);
        lower_clear(lw, At::Place(place), &start.unused)?;
        lower_write(lw, At::Place(place), &start)?;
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
        &First::Default(default, carry) => {
            let (base, offset) = at.bytes(lw)?;
            let taken = lower_take(lw, carry, default)?;
            lower_put(lw, carry, base, offset, taken);
            Ok(())
        }
        First::EmptyMap => {
            let empty = lw.const_i64(0);
            at.write_word(lw, empty)
        }
        First::Node { t, held } => {
            let make = if held.is_empty() { compiled_empty_node } else { compiled_new_node };
            let t = lw.node_addr(*t);
            let node = lw.call_seed(make as *const () as usize, &[t])?;
            at.write_word(lw, node)
        }
        First::Record { behind, parts } => {
            let (base, offset) = if let &Some(t) = behind {
                let block = by_copy::lower_new_behind(lw, t)?;
                at.write_word(lw, block)?;
                (block, 0)
            } else {
                at.bytes(lw)?
            };
            for part in parts {
                lower_write(lw, At::Bytes(base, offset + part.byte as i64), &part.start)?;
            }
            Ok(())
        }
    }
}

/// # Safety
/// Called only by compiled code, with its context and a type whose values are nodes.
unsafe extern "C" fn compiled_empty_node(ctx: *mut Context, t: DyadPtr) -> i64 {
    this::empty_node((*crate::run::runtime_of(ctx)).store(), t) as i64
}

/// # Safety
/// As [`compiled_empty_node`].
unsafe extern "C" fn compiled_new_node(ctx: *mut Context, t: DyadPtr) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        let start = of_type(&rt.store.starts, rt.types(), t);
        let First::Node { t, held } = &start.first else {
            unreachable!("lowered as a start in a node");
        };
        Ok(new_node(rt, *t, held)? as i64)
    })
}
