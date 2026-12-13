// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Record instances: construction (`point(3, 4)`, the type applied to its field values)
//! and field resolution (`p.x`). An instance is bytes laid out from the field declarations
//! in order, made into the name that takes it or into scratch; a field is a place at its
//! byte offset inside the record's storage, so every scalar read, write and lowering path
//! serves it unchanged.

use crate::binding::Binding;
use crate::Core;
use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::read::{carry_of, Carry};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::ParseError;
use crate::run::{RunError, Runtime};
use crate::store::Store;

/// Where a construct node's arguments begin.
const ARGS: usize = 4;

/// The handles: `construct` and its leaf, the `field` place, `.`, `square_brackets`, `[`, `]`,
/// `{`, `}`.
pub(super) struct InstanceIds {
    pub construct: DyadPtr,
    pub construct_leaf: DyadPtr,
    pub field: DyadPtr,
    pub dot: DyadPtr,
    pub square_brackets: DyadPtr,
    pub open_sq: DyadPtr,
    pub close_sq: DyadPtr,
    pub open_curly: DyadPtr,
    pub close_curly: DyadPtr,
}

/// `construct` and `field` have no spelling: the parser builds the one from a record-typed
/// callee and the other from `p.x` over a record's storage.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> InstanceIds {
    let record = meta::operand_record(
        cx,
        meta::LIST_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["target", "type", "op", "output_type"],
        &[],
    );
    let construct = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `construct` carries the record built above.
    unsafe { meta::mark_own(construct) };
    cx.lower.insert(construct, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);

    // A field of a record's storage: read through two bindings, the record's and the field's,
    // its address the record's plus the field's offset; no leaf, since it is storage, not a step.
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["record", "field", "op"],
        &["record"],
    );
    let field = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `field` carries the record just built, whose roles name `record`.
    unsafe { meta::install_place_slot(field, "record") };
    cx.placings.insert(field, super::place::by_frame);

    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::TIGHT, crate::parse::Assoc::Left, sides);
    let dot = cx.store.alloc_head(cx.type_, record);
    cx.declare(".", dot);
    // `.` reads its member's spelling off the cell to its right, and a `[i]` or `()` cell after
    // that where the read takes one.
    cx.metas.insert(dot, |p, _id, tape| p.construct_field_access(tape));

    // `[` is `(` in square brackets: it parses its interior as any bracket's into a
    // `square_brackets` cell the reads after `.` consume, or, after a tape, into the element read.
    let record = meta::token_record(cx, meta::prec::OPEN, crate::parse::Assoc::Left, &["lhs"]);
    let open_sq = cx.store.alloc_head(cx.type_, record);
    cx.declare("[", open_sq);
    cx.metas.insert(open_sq, |p, _id, tape| p.construct_index(tape));
    let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, &[]);
    let close_sq = cx.store.alloc_head(cx.type_, record);
    cx.declare("]", close_sq);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["dyads", "op", "output_type"],
        &["dyads"],
    );
    let square_brackets = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `square_brackets` carries the operand record just made, and no node of it exists.
    unsafe {
        meta::keep_node_words(square_brackets, super::scope::SLOTS);
        meta::keep_extent(square_brackets, meta::NODE_ADDRESS);
    }
    cx.declare("square_brackets", square_brackets);
    cx.placings.insert(square_brackets, super::place::whole);

    // Outside text, `{` is the curly bracket: its lines kept as a value of the record its names
    // lay out (›`{ … }` outside text is a scope kept as a value, read with `.`‹ [[R374]]).
    let record = meta::token_record(cx, meta::prec::OPEN, crate::parse::Assoc::Left, &[]);
    let open_curly = cx.store.alloc_head(cx.type_, record);
    cx.declare("{", open_curly);
    cx.metas.insert(open_curly, |p, _id, tape| p.construct_curly(tape));
    let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, &[]);
    let close_curly = cx.store.alloc_head(cx.type_, record);
    cx.declare("}", close_curly);

    InstanceIds {
        construct,
        construct_leaf: leaf,
        field,
        dot,
        square_brackets,
        open_sq,
        close_sq,
        open_curly,
        close_curly,
    }
}

/// `p.x`: the place of field `x` inside the record's storage `record`, `binding` the field's.
pub(crate) fn build_field(
    store: &mut Store,
    types: &Core,
    record: DyadPtr,
    binding: DyadPtr,
) -> DyadPtr {
    store.alloc_words(types.field_, &[record, binding, std::ptr::null_mut()])
}

/// The names a `{ … }` keeps: its live declarations, in written order.
///
/// # Safety
/// `scope` must be a scope node from the store.
pub(crate) unsafe fn kept_names(types: &Core, scope: DyadPtr) -> Vec<DyadPtr> {
    let lines = super::scope::exprs_of(scope).unwrap_or_default();
    lines
        .iter()
        .filter(|&&line| dyad::ty(line) == types.declare_)
        .map(|&line| super::declare::binding_of(line))
        .filter(|&name| {
            let b = Binding::read(name);
            b.scope == scope && !b.is_dead()
        })
        .collect()
}

/// The record `line` makes a value of, when `line` makes a `{ … }`'s value.
///
/// # Safety
/// `line` must be a node from the store.
unsafe fn made_by(types: &Core, line: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(line) != types.construct_ {
        return None;
    }
    let ty = *(dyad::value(line) as *const DyadPtr).add(1);
    keeps_scope(types, ty).then_some(ty)
}

/// The line that makes a `{ … }`'s value, when `scope` is that `{ … }`'s block: the parse adds it
/// after every line written there.
///
/// # Safety
/// `scope` must be a node from the store.
pub(crate) unsafe fn kept_line(types: &Core, scope: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(scope) != types.scope {
        return None;
    }
    let kept_as = super::scope::kept_as(scope);
    let line = super::scope::exprs_of(scope)?.last().copied()?;
    (!kept_as.is_null() && made_by(types, line) == Some(kept_as)).then_some(line)
}

/// The names a `{ … }` value keeps and the line that makes the value, when `node` is one: the
/// block, or that line alone, an empty `{ }`'s, which keeps no name.
///
/// # Safety
/// `node` must be a node from the store.
pub(crate) unsafe fn kept_value(types: &Core, node: DyadPtr) -> Option<(Vec<DyadPtr>, DyadPtr)> {
    if dyad::ty(node) == types.scope {
        return kept_line(types, node).map(|line| (kept_names(types, node), line));
    }
    made_by(types, node).map(|_| (Vec::new(), node))
}

/// Whether `ty` is a record a `{ … }` lays out: its body is the block of the `{ … }` that made
/// it, kept as a value of `ty`.
///
/// # Safety
/// `ty` must be null or a valid dyad from the store.
pub(crate) unsafe fn keeps_scope(types: &Core, ty: DyadPtr) -> bool {
    if !meta::is_record_type(ty) {
        return false;
    }
    let body = meta::record_body_of(ty);
    !body.is_null() && dyad::ty(body) == types.scope && super::scope::kept_as(body) == ty
}

/// The record's storage and the field's binding a `field` place was built over.
///
/// # Safety
/// `node` must be a `field` node from `build_field`.
pub(crate) unsafe fn field_parts(node: DyadPtr) -> (DyadPtr, DyadPtr) {
    let p = dyad::value(node) as *const DyadPtr;
    (*p, *p.add(1))
}

/// The byte the field `binding` starts at in each value of its type, where its record's layout
/// put it: in a type body the byte its `offset N` relation holds, which the layout reads there
/// alone (›Inside a type body, a field's byte is its `offset N` relation: `a := offset 1 mut
/// i32`‹ [[R385]]).
///
/// # Safety
/// `binding` must be a field's binding dyad from the store.
pub(crate) unsafe fn field_byte(binding: DyadPtr) -> usize {
    Binding::read(binding).offset
}

/// Each field of a value of `ty` with its byte in the value, as [`field_byte`] reads it.
///
/// # Safety
/// `ty` must be a record type node from the store.
pub(crate) unsafe fn field_offsets(ty: DyadPtr) -> impl Iterator<Item = (DyadPtr, usize)> {
    let fields = super::array::items(meta::record_fields_of(ty));
    let bindings = super::array::items(meta::record_field_bindings_of(ty));
    fields.iter().zip(bindings).map(|(&field, &binding)| {
        // SAFETY: the record keeps a binding per field, minted when its field was declared.
        (field, unsafe { field_byte(binding) })
    })
}

/// Where each field of a value of `ty` lies and how a whole value of its type moves into it;
/// `None` where a field's type moves none.
///
/// # Safety
/// `ty` must be a record type node from the store.
unsafe fn places(types: &Core, ty: DyadPtr) -> Option<Vec<(usize, Carry)>> {
    field_offsets(ty)
        .map(|(field, offset)| Some((offset, carry_of(types, super::hole::type_in(field))?)))
        .collect()
}

/// `[target, type, op, output_type, args…, null]`: the value is made into the name `target`
/// when one takes it (`:=` writes its binding there), else into scratch; the node yields its
/// address. `holder` says who ends what a field takes: a `{ … }`'s value its entries, and nobody
/// yet for any other record's fields.
///
/// # Safety
/// `record_logos` must be a record type node and `args` reduced dyads, all from the store.
pub(crate) unsafe fn build_ctor(
    store: &mut Store,
    types: &Core,
    construct: DyadPtr,
    record_logos: DyadPtr,
    args: &[DyadPtr],
    holder: super::dyad_place::Holder,
) -> Result<DyadPtr, ParseError> {
    // A union holds one member, which its fields in a row cannot say.
    if super::union::is_union(types, record_logos) {
        return Err(ParseError::UnionApplied);
    }
    let places = places(types, record_logos).ok_or(ParseError::UnsupportedOperands)?;
    if args.len() != places.len() {
        return Err(ParseError::CtorArity);
    }
    let mut ops = Vec::with_capacity(ARGS + args.len() + 1);
    ops.push(std::ptr::null_mut());
    ops.push(record_logos);
    ops.push(types.ops.construct_);
    ops.push(record_logos);
    let fields = super::array::items(meta::record_fields_of(record_logos));
    let bindings = super::array::items(meta::record_field_bindings_of(record_logos));
    for ((&arg, &field), &binding) in args.iter().zip(fields).zip(bindings) {
        let ty = super::hole::type_in(field);
        let landed = super::land_held(store, types, arg, ty, holder)?;
        // A field that owns what it holds takes a copy of a value it would only borrow, as a
        // name does (›A filled `static free` is the value's teardown; one name owns each value‹
        // [[R65]]); a `dyad` field's node is the holder's to copy.
        let owns = ty != types.dyad_ && super::copy::field_needs_owner(types, binding);
        let held = if owns { super::copy::taken(store, types, landed) } else { Ok(landed) };
        ops.push(held.map_err(ParseError::Run)?);
    }
    ops.push(std::ptr::null_mut());
    Ok(store.alloc_words(construct, &ops))
}

/// The arguments run first, then the bytes are taken and filled, so an argument's own
/// scratch never sits inside them; yields the instance's address.
fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a construct node from `build_ctor`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let ty = *ops.add(1);
        let places = places(rt.types(), ty).ok_or(RunError::NoLayout(ty))?;
        let mut taken = Vec::with_capacity(places.len());
        for (i, &(_, carry)) in places.iter().enumerate() {
            taken.push(super::assign::take(rt, carry, *ops.add(ARGS + i))?);
        }
        let blob = super::by_copy::dest_of(rt, node)?;
        for (&(offset, carry), &value) in places.iter().zip(&taken) {
            super::assign::put(carry, blob.add(offset), value);
        }
        Ok(blob as i64)
    }
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a construct node from `build_ctor`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let ty = *ops.add(1);
        let places = places(lw.types(), ty).ok_or(CompileError::NoLayout(ty))?;
        let mut taken = Vec::with_capacity(places.len());
        for (i, &(_, carry)) in places.iter().enumerate() {
            taken.push(super::assign::lower_take(lw, carry, *ops.add(ARGS + i))?);
        }
        let base = super::by_copy::lower_dest_of(lw, node)?;
        for (&(offset, carry), &value) in places.iter().zip(&taken) {
            super::assign::lower_put(lw, carry, base, offset as i64, value);
        }
        Ok(base)
    }
}
