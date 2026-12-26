// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a new place of a type starts with before any write, `v := T`: the defaults its fields
//! declare, the empty map where a map lies, and a new empty node where its values are nodes (›A
//! value of several fields is filled one field at a time‹ [[R105]], ›A declared hashmap is the
//! empty map: `m := hashmap K -> V`‹ [[R17]]). [`of_type`] answers it once for the parse, which
//! leaves the rest unwritten, and for both tiers, which write it each time the line runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use cranelift_codegen::ir::{types::I64, Value};

use super::assign::{lower_put, lower_take, put, take};
use super::callable::{self, Callables};
use super::default::Outside;
use super::read::{carry_of, place_layout, Carry, Read};
use super::{array, by_copy, default, drop_model, hashmap, hole, instance, meta, this, union, Cx};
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

/// [`of_type`]'s answer for each type with fields it was asked of in a run (›Reading a program takes
/// time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
pub(crate) struct Starts(RefCell<HashMap<DyadPtr, Rc<Start>>>);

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
pub(crate) enum Start {
    /// Nothing: the whole place waits for a write.
    Nothing,
    /// The default its field declares.
    Default(Default),
    EmptyMap,
    /// A new node of this type, whose slots hold the defaults its fields declare.
    Node(DyadPtr),
    /// A plain record, in a new block where its type is kept `behind` a pointer, whether its parts
    /// leave nothing unwritten, and what they use of the code around them.
    Record {
        behind: Option<DyadPtr>,
        parts: Vec<Part>,
        whole: bool,
        outside: Outside,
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
    outside: Outside,
}

/// A field of a plain record: its hole, its byte in a value, and what it starts with.
#[derive(Debug)]
pub(crate) struct Part {
    field: DyadPtr,
    byte: usize,
    start: Rc<Start>,
}

impl Start {
    /// Whether the place starts written, so nothing in it waits for a write.
    ///
    /// # Safety
    /// `self` must be an answer of [`of_type`], or a part of one.
    pub(crate) unsafe fn is_whole(&self) -> bool {
        match self {
            Start::Nothing => false,
            Start::Default(_) | Start::EmptyMap => true,
            &Start::Node(t) => defaults(t).all(|default| !default.is_null()),
            Start::Record { whole, .. } => *whole,
        }
    }

    /// What the defaults it starts with use of the code around them.
    ///
    /// # Safety
    /// `self` must be an answer of [`of_type`], or a part of one.
    pub(crate) unsafe fn outside(&self, types: &Core) -> Outside {
        match self {
            Start::Nothing | Start::EmptyMap => Outside::default(),
            Start::Default(Default { outside, .. }) | Start::Record { outside, .. } => {
                outside.clone()
            }
            &Start::Node(t) => {
                let held = defaults(t).filter(|default| !default.is_null());
                // SAFETY: `t` is the record type this answers for.
                Outside::of_all(held.map(|default| unsafe { outside_of(types, default) }))
            }
        }
    }

    /// What `field` starts with, the hole of a field this leaves unwritten, whole or in part.
    pub(crate) fn part(&self, field: DyadPtr) -> &Start {
        match self {
            Start::Record { parts, .. } => {
                parts.iter().find(|p| p.field == field).map_or(&Start::Nothing, |p| &*p.start)
            }
            _ => &Start::Nothing,
        }
    }

    /// The hole of each field of `t` this leaves unwritten, whole or in part.
    ///
    /// # Safety
    /// `self` must be [`of_type`]'s answer for the record type `t`, or [`Start::Nothing`].
    pub(crate) unsafe fn left(&self, t: DyadPtr) -> Vec<DyadPtr> {
        #[cfg(test)]
        START_STEPS.with(|n| n.set(n.get() + 1));
        if let Start::Record { parts, .. } = self {
            return parts.iter().filter(|p| !p.start.is_whole()).map(|p| p.field).collect();
        }
        let node = matches!(self, Start::Node(_));
        let fields = array::items(meta::record_fields_of(t)).iter().copied();
        // SAFETY: each field is a hole from the store.
        fields.filter(|&field| !node || unsafe { hole::default_in(field) }.is_null()).collect()
    }
}

/// What the default `value` uses of the code around it.
///
/// # Safety
/// `value` must be the default of a field from the store.
unsafe fn outside_of(types: &Core, value: DyadPtr) -> Outside {
    default::outside(types, value).expect("a field takes no default that does not fit")
}

/// What the defaults that the node `node` still holds use of the code around them: a read of such
/// a field runs its default.
///
/// # Safety
/// `node` must be a node from the store of a record type that is not plain.
pub(crate) unsafe fn held_outside(types: &Core, node: DyadPtr) -> Outside {
    let slots = dyad::value(node) as *const DyadPtr;
    let held = defaults(dyad::ty(node)).enumerate().filter(|&(at, default)| {
        // SAFETY: a node of a record type has a slot for each of its fields.
        !default.is_null() && unsafe { *slots.add(at) } == default
    });
    // SAFETY: a field's default is a reduced dyad from the store.
    Outside::of_all(held.map(|(_, default)| unsafe { outside_of(types, default) }))
}

/// The default each field of `t` declares, null for none.
///
/// # Safety
/// `t` must be a record type from the store.
unsafe fn defaults(t: DyadPtr) -> impl Iterator<Item = DyadPtr> {
    // SAFETY: each field is a hole from the store.
    array::items(meta::record_fields_of(t)).iter().map(|&field| unsafe { hole::default_in(field) })
}

/// What a new place of type `t` starts with, kept from the first time it is asked of a type with
/// fields whose body is read; any other type is answered anew.
///
/// # Safety
/// `t` must be a type node from the store.
pub(crate) unsafe fn of_type(starts: &Starts, types: &Core, t: DyadPtr) -> Rc<Start> {
    if let Some(start) = starts.0.borrow().get(&t) {
        return start.clone();
    }
    let start = Rc::new(read_off(starts, types, t));
    if meta::is_record_type(t) {
        starts.0.borrow_mut().insert(t, start.clone());
    }
    start
}

/// # Safety
/// As [`of_type`].
unsafe fn read_off(starts: &Starts, types: &Core, t: DyadPtr) -> Start {
    #[cfg(test)]
    START_STEPS.with(|n| n.set(n.get() + 1));
    if hashmap::is_hashmap(types, t) {
        return Start::EmptyMap;
    }
    // A union holds no member until one is written.
    if !meta::is_record_type(t) || union::is_union(types, t) {
        return Start::Nothing;
    }
    let behind = match place_layout(types, t) {
        Some((Read::Container(_), _)) if meta::is_node_valued(t) => return Start::Node(t),
        Some((Read::Behind(t), _)) => Some(t),
        Some((Read::Aggregate, _)) if meta::defined(t) => None,
        _ => return Start::Nothing,
    };
    let parts: Vec<Part> = instance::field_offsets(t)
        .map(|(field, byte)| Part { field, byte, start: of_field(starts, types, t, field) })
        .collect();
    if !parts.is_empty() && parts.iter().all(|p| matches!(*p.start, Start::Nothing)) {
        return Start::Nothing;
    }
    let whole = parts.iter().all(|p| p.start.is_whole());
    // SAFETY: each part is an answer of this read.
    let outside = Outside::of_all(parts.iter().map(|p| unsafe { p.start.outside(types) }));
    Start::Record { behind, parts, whole, outside }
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
        return Rc::new(carry_of(types, own).map_or(Start::Nothing, |carry| {
            // SAFETY: a default is a reduced dyad from the store.
            let (made, outside) =
                unsafe { (drop_model::makes(types, value, true), outside_of(types, value)) };
            Start::Default(Default { value, carry, made, outside })
        }));
    }
    if own == t {
        return Rc::new(Start::Nothing);
    }
    let start = of_type(starts, types, own);
    match *start {
        Start::Node(node) if defaults(node).all(|default| default.is_null()) => {
            Rc::new(Start::Nothing)
        }
        _ => start,
    }
}

#[cfg(test)]
thread_local! {
    /// How many times the fields of a type were gone over on this thread, for what a place of it
    /// starts with or is left without.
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
        write(rt, at, &start)?;
    }
    Ok(0)
}

/// # Safety
/// `at` must be a place of the type `start` is the answer for, holding nothing to end.
unsafe fn write(rt: &mut Runtime, at: *mut u8, start: &Start) -> Result<(), RunError> {
    match start {
        Start::Nothing => {}
        Start::Default(Default { value, carry, made, .. }) => {
            let mark = rt.line_mark();
            rt.push_plan(made);
            let written = take(rt, *carry, *value).map(|taken| put(*carry, at, taken));
            rt.pop_plan();
            drop_model::end_line(rt, mark, written)?;
        }
        Start::EmptyMap => std::ptr::write_unaligned(at.cast::<usize>(), 0),
        &Start::Node(t) => {
            let node = this::empty_node(rt.store(), t);
            std::ptr::write_unaligned(at.cast::<usize>(), node as usize);
        }
        Start::Record { behind, parts, .. } => {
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

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let (place, t) = parts(node);
        let start = of_type(lw.starts(), lw.types(), t);
        lower_write(lw, At::Place(place), &start)?;
    }
    Ok(lw.const_i32(0))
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
    match start {
        Start::Nothing => Ok(()),
        &Start::Default(Default { value, carry, ref made, .. }) => {
            let (base, offset) = at.bytes(lw)?;
            lw.lower_own_line(value, made.clone(), |lw| {
                let taken = lower_take(lw, carry, value)?;
                lower_put(lw, carry, base, offset, taken);
                Ok(())
            })
        }
        Start::EmptyMap => {
            let empty = lw.const_i64(0);
            at.write_word(lw, empty)
        }
        &Start::Node(t) => {
            let t = lw.node_addr(t);
            let node = lw.call_seed(compiled_empty_node as *const () as usize, &[t])?;
            at.write_word(lw, node)
        }
        Start::Record { behind, parts, .. } => {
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
