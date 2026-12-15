// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a new place of a type starts with before any write, `v := T`: the defaults its fields
//! declare, the empty map where a map lies, and a new empty node where its values are nodes (›A
//! value of several fields is filled one field at a time‹ [[R105]], ›A declared hashmap is the
//! empty map: `m := hashmap K -> V`‹ [[R17]]). [`of_type`] answers it once for the parse, which
//! leaves the rest unwritten, and for both tiers, which write it each time the line runs.

use std::collections::HashMap;

use cranelift_codegen::ir::{types::I64, Value};

use super::assign::{lower_put, lower_take, put, take};
use super::callable::{self, Callables};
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
    Default(DyadPtr, Carry),
    EmptyMap,
    /// A new node of this type, whose slots hold the defaults its fields declare.
    Node(DyadPtr),
    /// A plain record, in a new block where its type is kept `behind` a pointer: each field's byte
    /// and start, and whether they leave nothing unwritten.
    Record {
        behind: Option<DyadPtr>,
        fields: Vec<(usize, Start)>,
        whole: bool,
    },
}

impl Start {
    /// Whether the place starts written, so nothing in it waits for a write.
    ///
    /// # Safety
    /// `self` must be an answer of [`of_type`], or a part of one.
    pub(crate) unsafe fn is_whole(&self) -> bool {
        match self {
            Start::Nothing => false,
            Start::Default(..) | Start::EmptyMap => true,
            &Start::Node(t) => defaults(t).all(|default| !default.is_null()),
            Start::Record { whole, .. } => *whole,
        }
    }

    /// The binding of each field of `t` this leaves unwritten, whole or in part, with what that
    /// field starts with.
    ///
    /// # Safety
    /// `self` must be [`of_type`]'s answer for the record type `t`, or [`Start::Nothing`].
    pub(crate) unsafe fn left(&self, t: DyadPtr) -> Vec<(DyadPtr, &Start)> {
        let bindings = array::items(meta::record_field_bindings_of(t)).iter().copied();
        let fields = bindings.zip(defaults(t)).enumerate().map(|(k, (binding, default))| {
            let start = match self {
                Start::Record { fields, .. } => Some(&fields[k].1),
                Start::Node(_) if !default.is_null() => None,
                _ => Some(&Start::Nothing),
            };
            (binding, start)
        });
        fields
            .filter_map(|(binding, start)| start.map(|start| (binding, start)))
            // SAFETY: a part of `self`.
            .filter(|(_, start)| unsafe { !start.is_whole() })
            .collect()
    }
}

/// The default each field of `t` declares, null for none.
///
/// # Safety
/// `t` must be a record type from the store.
unsafe fn defaults(t: DyadPtr) -> impl Iterator<Item = DyadPtr> {
    // SAFETY: each field is a hole from the store.
    array::items(meta::record_fields_of(t)).iter().map(|&field| unsafe { hole::default_in(field) })
}

/// What a new place of type `t` starts with.
///
/// # Safety
/// `t` must be a type node from the store.
pub(crate) unsafe fn of_type(types: &Core, t: DyadPtr) -> Start {
    Walk { types, within: Vec::new(), nothing: HashMap::new() }.of_type(t)
}

/// One walk down the types of a value's fields.
struct Walk<'a> {
    types: &'a Core,
    /// The types whose fields are being walked, each with whether a field in it is of that type.
    within: Vec<(DyadPtr, bool)>,
    /// The types found to start with nothing, numbered in the order they were found, so that each
    /// is walked once.
    nothing: HashMap<DyadPtr, usize>,
}

impl Walk<'_> {
    /// # Safety
    /// As [`of_type`].
    unsafe fn of_type(&mut self, t: DyadPtr) -> Start {
        if hashmap::is_hashmap(self.types, t) {
            return Start::EmptyMap;
        }
        // A union holds no member until one is written, and a type whose nodes run has no value.
        if !meta::is_record_type(t)
            || !meta::run_body_of(t).is_null()
            || union::is_union(self.types, t)
        {
            return Start::Nothing;
        }
        let behind = match place_layout(self.types, t) {
            Some((Read::Container(_), _)) if meta::is_node_valued(t) => return Start::Node(t),
            Some((Read::Behind(t), _)) => Some(t),
            Some((Read::Aggregate, _)) if meta::defined(t) => None,
            _ => return Start::Nothing,
        };
        if self.nothing.contains_key(&t) {
            return Start::Nothing;
        }
        // A value that starts in a value of its own type would start without end.
        if let Some((_, met)) = self.within.iter_mut().find(|(outer, _)| *outer == t) {
            *met = true;
            return Start::Nothing;
        }
        let known = self.nothing.len();
        self.within.push((t, false));
        let fields: Vec<(usize, Start)> =
            instance::field_offsets(t).map(|(field, byte)| (byte, self.of_field(field))).collect();
        let met = self.within.pop().is_some_and(|(_, met)| met);
        if !fields.is_empty() && fields.iter().all(|(_, start)| matches!(start, Start::Nothing)) {
            self.nothing.insert(t, self.nothing.len());
            return Start::Nothing;
        }
        // What was found in `t` took a `t` in it for nothing, which holds only there.
        if met {
            self.nothing.retain(|_, found| *found < known);
        }
        let whole = fields.iter().all(|(_, start)| start.is_whole());
        Start::Record { behind, fields, whole }
    }

    /// What a plain record's field starts with: its default, else what its type starts with. A
    /// node whose fields declare no default is made by the write of the field.
    ///
    /// # Safety
    /// `field` must be a field's hole from the store.
    unsafe fn of_field(&mut self, field: DyadPtr) -> Start {
        let (t, default) = (hole::type_in(field), hole::default_in(field));
        if !default.is_null() {
            return carry_of(self.types, t)
                .map_or(Start::Nothing, |carry| Start::Default(default, carry));
        }
        match self.of_type(t) {
            Start::Node(t) if defaults(t).all(|default| default.is_null()) => Start::Nothing,
            start => start,
        }
    }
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
        let start = of_type(rt.types(), t);
        write(rt, at, &start)?;
    }
    Ok(0)
}

/// # Safety
/// `at` must be a place of the type `start` is the answer for, holding nothing to end.
unsafe fn write(rt: &mut Runtime, at: *mut u8, start: &Start) -> Result<(), RunError> {
    match start {
        Start::Nothing => {}
        &Start::Default(default, carry) => {
            let taken = take(rt, carry, default)?;
            put(carry, at, taken);
        }
        Start::EmptyMap => std::ptr::write_unaligned(at.cast::<usize>(), 0),
        &Start::Node(t) => {
            let node = this::empty_node(rt.store(), t);
            std::ptr::write_unaligned(at.cast::<usize>(), node as usize);
        }
        Start::Record { behind, fields, .. } => {
            let mut base = at;
            if let &Some(t) = behind {
                base = drop_model::new_behind(rt, t)?;
                std::ptr::write_unaligned(at.cast::<usize>(), base as usize);
            }
            for (byte, start) in fields {
                write(rt, base.add(*byte), start)?;
            }
        }
    }
    Ok(())
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let (place, t) = parts(node);
        let start = of_type(lw.types(), t);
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
        &Start::Default(default, carry) => {
            let (base, offset) = at.bytes(lw)?;
            let taken = lower_take(lw, carry, default)?;
            lower_put(lw, carry, base, offset, taken);
            Ok(())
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
        Start::Record { behind, fields, .. } => {
            let (base, offset) = if let &Some(t) = behind {
                let block = by_copy::lower_new_behind(lw, t)?;
                at.write_word(lw, block)?;
                (block, 0)
            } else {
                at.bytes(lw)?
            };
            for (byte, start) in fields {
                lower_write(lw, At::Bytes(base, offset + *byte as i64), start)?;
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
