// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The copy a place that holds its value takes of a value it would only borrow: a new value made
//! from the old one's fields, each part it owns copied by its own type's copy, a `&` or a plain
//! `@T` kept as the address it is. ›`:=` decides nothing about copy or reference; the type's
//! reading rule does‹ [[R107]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::drop_model::{handed_slots, hands_on_held, moves_out, teardown_of_type, Teardown};
use super::read::{carry_of, Carry};
use super::{array, meta, Cx};
use crate::binding::Binding;
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ParseError};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// `copy` is `[value]` under its mint for the type of the value it copies, which it gives. It
/// has no spelling: the parse builds it where a value lands in a place that holds it.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> (DyadPtr, DyadPtr) {
    let roles = &["value"];
    let record =
        meta::operand_record(cx, meta::TUPLE_TAG, meta::prec::INERT, Assoc::Left, roles, roles);
    let copy = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `copy` carries the record built above.
    unsafe { meta::mark_own(copy) };
    cx.lower.insert(copy, lower);
    cx.choosers.insert(copy, choose);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    (copy, leaf)
}

/// What `copy`'s mint over the field type `key` gives back, that type, and runs;
/// stand-in for #462.
///
/// # Safety
/// `key` must hold a type node from the store.
unsafe fn choose(
    _: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<super::mint::Made>, RunError> {
    let &[t] = key else {
        return Ok(None);
    };
    Ok(Some(super::mint::Made { output_type: t, op: types.ops.copy_ }))
}

/// What a value owns beyond its own bytes, which its copy copies too.
#[derive(Debug, Clone, Copy)]
enum Owned {
    /// An owning `@T`: the block, each cell copied by the pointee's copy.
    Block(DyadPtr),
    /// A node a Logos `parse` built, of a type that fills `free`: the node, field by field.
    Node(DyadPtr),
    /// A record of a type that fills `free`, behind its pointer: a new block holding its bytes,
    /// each part it owns copied there.
    Behind(DyadPtr),
    /// A `{ … }` value kept in its bytes, whose entries have ends: its fields, in place.
    Record(DyadPtr),
    /// A map: its table, each map among its values copied too. The store keeps every table.
    Map(DyadPtr),
    /// A `dyad` entry of a `{ … }` or a cell of a `dyad`: the node it holds, as a `dyad ?` place
    /// copies it.
    Dyad,
}

/// Whether a value of `ty` owns memory, so its bytes alone are not its copy.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(crate) unsafe fn owns(types: &Core, ty: DyadPtr) -> bool {
    owned(types, ty).is_some()
}

/// Whether a copy of a value of `ty` must be freed by an owner, so only a place that holds its
/// value takes one; a map's tables the store keeps, so any place takes a copy of a map.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(crate) unsafe fn needs_owner(types: &Core, ty: DyadPtr) -> bool {
    !matches!(owned(types, ty), None | Some(Owned::Map(_)))
}

/// `None` where a value of `ty` owns no memory, so its bytes are its copy.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn owned(types: &Core, ty: DyadPtr) -> Option<Owned> {
    if super::hashmap::is_hashmap(types, ty) {
        return Some(Owned::Map(ty));
    }
    match teardown_of_type(types, ty) {
        Teardown::Block(pointee) => Some(Owned::Block(pointee)),
        Teardown::Node(_) => Some(Owned::Node(ty)),
        Teardown::Behind(t) => Some(Owned::Behind(t)),
        Teardown::Parts(t) => Some(Owned::Record(t)),
        // A `dyad ?` place copies the node it holds itself.
        Teardown::Dyad | Teardown::Nothing => None,
    }
}

/// What a cell a pointer to `pointee` points at owns: what a value of `pointee` does, and a
/// `dyad` the node it holds.
///
/// # Safety
/// `pointee` must be a type node from the store.
unsafe fn cell_owned(types: &Core, pointee: DyadPtr) -> Option<Owned> {
    match teardown_of_type(types, pointee) {
        Teardown::Dyad => Some(Owned::Dyad),
        _ => owned(types, pointee),
    }
}

/// Whether a cell a pointer to `pointee` points at owns more than its bytes ([`deepen_cell`]).
///
/// # Safety
/// `pointee` must be a type node from the store.
pub(crate) unsafe fn cell_owns(types: &Core, pointee: DyadPtr) -> bool {
    cell_owned(types, pointee).is_some()
}

/// What field `binding` of type `ty` owns: what a value of `ty` owns, a `dyad`'s node too for a
/// part of a value that ends its parts, an entry of a `{ … }` (›`{ … }` outside text is a scope
/// kept as a value, read with `.`‹ [[R374]]) or a union's member. So a field whose type fills
/// `free` owns what it holds, a node and a record alike, and one that only borrows is a plain
/// pointer (›A field whose type fills `free` owns what it holds; one that only borrows is written
/// `@t ?`‹ [[R68]]).
///
/// # Safety
/// `binding` must be a field's binding dyad, laid out in its record type, and `ty` its declared
/// type, from the store.
unsafe fn field_owned(types: &Core, binding: DyadPtr, ty: DyadPtr) -> Option<Owned> {
    let owner = Binding::read(binding).frame;
    if let Teardown::Parts(_) = teardown_of_type(types, owner) {
        if let Teardown::Dyad = teardown_of_type(types, ty) {
            return Some(Owned::Dyad);
        }
    }
    owned(types, ty)
}

/// Whether field `binding` holds a value its holder must free, as [`needs_owner`] says of a value.
///
/// # Safety
/// `binding` must be a field's binding dyad from the store.
pub(crate) unsafe fn field_needs_owner(types: &Core, binding: DyadPtr) -> bool {
    !matches!(field_owned(types, binding, types.type_of(binding)), None | Some(Owned::Map(_)))
}

/// Whether `node` reads a field that [`field_needs_owner`].
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn is_owning_read(types: &Core, node: DyadPtr) -> bool {
    super::this::field_step(types, node)
        .is_some_and(|(_, b)| !b.is_null() && field_needs_owner(types, b))
}

/// The bindings of the fields of the record type `ty` whose values its own `free` must free
/// (›A type whose fields carry teardowns must write its own destructor‹ [[R59]]).
///
/// # Safety
/// `ty` must be a record type node from the store.
pub(crate) unsafe fn owning_fields<'a>(
    types: &'a Core,
    ty: DyadPtr,
) -> impl Iterator<Item = DyadPtr> + 'a {
    // SAFETY: each is a field's binding dyad from the store.
    fields(ty).map(|(b, _)| b).filter(move |&b| unsafe { field_needs_owner(types, b) })
}

/// Each field of a value of the record type `ty`, with its binding and declared type.
///
/// # Safety
/// `ty` must be a record type node from the store.
pub(crate) unsafe fn fields<'a>(ty: DyadPtr) -> impl Iterator<Item = (DyadPtr, DyadPtr)> + 'a {
    let fields = array::items(meta::record_fields_of(ty));
    let bindings = array::items(meta::record_field_bindings_of(ty));
    // SAFETY: each field is a hole node from the store.
    bindings.iter().zip(fields).map(|(&b, &field)| (b, unsafe { super::hole::type_in(field) }))
}

/// What a place that holds its value takes of `value`: `value` itself when it is made or moved
/// there, or owns no memory; otherwise its copy, which the place owns (›A filled `static free`
/// is the value's teardown; one name owns each value‹ [[R65]]), noted in the store's open list
/// of copies for the parse to check where it is made. Where a path ends in a line held for the
/// run, which makes what it gives, only the paths that lend are copied, each where it lends.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn taken(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let ty = super::read::output_type(types, value);
    if owned(types, ty).is_none() || moves_out(types, value) {
        return Ok(value);
    }
    if types.through(value) == value && hands_on_held(types, value) {
        let mut value = value;
        if super::flow::passes_value(types, value) {
            super::flow::rewrite_given(types, &mut value, &mut |leaf| {
                taken(store, types, leaf).map_err(ParseError::Run)
            })
            .map_err(|e| match e {
                ParseError::Run(e) => e,
                e => RunError::Parse(Box::new(e)),
            })?;
        } else {
            for slot in handed_slots(value) {
                *slot = taken(store, types, *slot)?;
            }
        }
        return Ok(value);
    }
    let copy = build(store, types, ty, value)?;
    store.note_copy(copy);
    Ok(copy)
}

/// A node that gives a new copy of what `value` gives each time it runs, a value of `ty`, so the
/// marks `ty` carries stand over the copy.
///
/// # Safety
/// As [`taken`]; `ty` must be the type `value` gives, with or without marks.
pub(crate) unsafe fn build(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, RunError> {
    super::mint::node_of_any(store, types, types.copy_, &[ty], &[value])
}

/// The value a `copy` node copies; `None` for any other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn copied(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (super::mint::operation_of(dyad::ty(node)) == Some(types.ops.copy_))
        .then(|| *(dyad::value(node) as *const DyadPtr))
}

/// The place at `at` holds a value of `ty` copied bit for bit; each part the value owns becomes a
/// copy of its own, a NULL owner staying NULL.
///
/// # Safety
/// `at` must hold a whole value of `ty`, a type node from the store, laid out as its places are.
pub(crate) unsafe fn deepen(rt: &mut Runtime, ty: DyadPtr, at: *mut u8) -> Result<(), RunError> {
    match owned(rt.types(), ty) {
        Some(what) => deepen_as(rt, what, at),
        None => Ok(()),
    }
}

/// [`deepen`] of the cell at `at`, which a pointer to `pointee` points at.
///
/// # Safety
/// As [`deepen`], of `pointee`.
pub(crate) unsafe fn deepen_cell(
    rt: &mut Runtime,
    pointee: DyadPtr,
    at: *mut u8,
) -> Result<(), RunError> {
    match cell_owned(rt.types(), pointee) {
        Some(what) => deepen_as(rt, what, at),
        None => Ok(()),
    }
}

/// [`deepen`] of a value at `at` that owns `what`.
///
/// # Safety
/// As [`deepen`], the value at `at` owning `what`.
unsafe fn deepen_as(rt: &mut Runtime, what: Owned, at: *mut u8) -> Result<(), RunError> {
    match what {
        Owned::Block(pointee) => {
            let block = std::ptr::read_unaligned(at as *const u64) as usize as *mut u8;
            if !block.is_null() {
                let copy = copy_block(rt, pointee, block)?;
                std::ptr::write_unaligned(at as *mut u64, copy as u64);
            }
        }
        Owned::Node(t) => {
            let node = std::ptr::read_unaligned(at as *const DyadPtr);
            if !node.is_null() {
                let copy = copy_node(rt, t, node)?;
                std::ptr::write_unaligned(at as *mut DyadPtr, copy);
            }
        }
        Owned::Behind(t) => {
            let block = std::ptr::read_unaligned(at as *const usize) as *mut u8;
            if !block.is_null() {
                let copy = super::drop_model::new_behind(rt, t)?;
                std::ptr::copy_nonoverlapping(block, copy, meta::block_bytes_of(t) as usize);
                deepen_fields(rt, fields(t).collect(), copy)?;
                std::ptr::write_unaligned(at as *mut usize, copy as usize);
            }
        }
        Owned::Record(t) => {
            let parts = super::drop_model::kept_parts(rt.types(), t, Some(at)).unwrap_or_default();
            deepen_fields(rt, parts, at)?;
        }
        Owned::Map(t) => super::hashmap::deepen(rt, t, at)?,
        Owned::Dyad => {
            let held = std::ptr::read_unaligned(at as *const usize) as DyadPtr;
            let copy = super::dyad_place::copy(rt, held)?;
            std::ptr::write_unaligned(at as *mut i64, copy);
        }
    }
    Ok(())
}

/// [`deepen`] of each of `fields`, a field's binding and declared type, in the record at `at`.
///
/// # Safety
/// `at` must hold a whole record whose fields include `fields`, each holding a whole value.
unsafe fn deepen_fields(
    rt: &mut Runtime,
    fields: Vec<(DyadPtr, DyadPtr)>,
    at: *mut u8,
) -> Result<(), RunError> {
    for (binding, field_ty) in fields {
        if let Some(what) = field_owned(rt.types(), binding, field_ty) {
            deepen_as(rt, what, at.add(super::instance::field_byte(binding)))?;
        }
    }
    Ok(())
}

/// A new block of `block`'s length holding its bytes, each cell then deepened as `pointee`'s.
///
/// # Safety
/// `block` must be a live block from `alloc` whose cells hold values of `pointee`.
unsafe fn copy_block(
    rt: &mut Runtime,
    pointee: DyadPtr,
    block: *mut u8,
) -> Result<*mut u8, RunError> {
    let total = super::drop_model::block_size(block);
    let copy = super::drop_model::heap_alloc(total);
    if copy.is_null() {
        return Err(RunError::OutOfMemory);
    }
    std::ptr::copy_nonoverlapping(block, copy, total);
    rt.note_alloc();
    if cell_owns(rt.types(), pointee) {
        let width = super::by_copy::place_width(rt.types(), pointee);
        for k in 0..total / width {
            deepen_cell(rt, pointee, copy.add(k * width))?;
        }
    }
    Ok(copy)
}

/// A new node of `ty` holding `node`'s fields, each owned one a copy of its own: a node as its
/// slot holds it, an owning pointer as a new node of the field's type holding the new block's
/// address, as a field write stores one.
///
/// # Safety
/// `node` must be a node of `ty`, a type a Logos `parse` builds, laid out as its fresh nodes are.
unsafe fn copy_node(rt: &mut Runtime, ty: DyadPtr, node: DyadPtr) -> Result<DyadPtr, RunError> {
    let copy = super::this::copy_of(rt.store(), node);
    let slots = dyad::value(copy) as *mut DyadPtr;
    for (k, (binding, field_ty)) in fields(ty).enumerate() {
        let held = *slots.add(k);
        if held.is_null() {
            continue;
        }
        match field_owned(rt.types(), binding, field_ty) {
            Some(Owned::Node(t)) => *slots.add(k) = copy_node(rt, t, held)?,
            Some(Owned::Block(_)) => {
                let mut word = std::ptr::read_unaligned(dyad::value(held) as *const u64);
                deepen(rt, field_ty, (&mut word as *mut u64).cast())?;
                *slots.add(k) = rt.store().alloc_blob(field_ty, &word.to_ne_bytes());
            }
            // A field of a record or a map keeps the node it was written from, run at each read.
            Some(Owned::Behind(_) | Owned::Record(_) | Owned::Map(_) | Owned::Dyad) | None => {}
        }
    }
    Ok(copy)
}

/// The copy of a value that is one word: an owning pointer, or a node's address.
///
/// # Safety
/// `word` must be a whole value of `ty`, a type node from the store.
unsafe fn copy_word(rt: &mut Runtime, ty: DyadPtr, word: i64) -> Result<i64, RunError> {
    let mut word = word;
    deepen(rt, ty, (&mut word as *mut i64).cast())?;
    Ok(word)
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `copy` node `[value]` under its mint for the value's type.
    unsafe {
        let value = *(dyad::value(node) as *const DyadPtr);
        let ty = super::read::output_type(rt.types(), node);
        let carry = carry_of(rt.types(), ty).ok_or(RunError::NoLayout(ty))?;
        let taken = super::assign::take(rt, carry, value)?;
        match carry {
            Carry::Word(_) => copy_word(rt, ty, taken),
            Carry::Bytes(width) => {
                let copy = rt.scratch(width);
                std::ptr::copy_nonoverlapping(taken as usize as *const u8, copy, width);
                deepen(rt, ty, copy)?;
                Ok(copy as i64)
            }
        }
    }
}

/// A record's copy is made in a stack slot of the function, as a record result's scratch is;
/// the parts it owns are copied by the seed.
fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let value = *(dyad::value(node) as *const DyadPtr);
        let ty = super::read::output_type(lw.types(), node);
        let carry = carry_of(lw.types(), ty).ok_or(CompileError::NotLowerable(node))?;
        let taken = super::assign::lower_take(lw, carry, value)?;
        let ty = lw.node_addr(ty);
        match carry {
            Carry::Word(_) => lw.call_seed(compiled_copy_word as *const () as usize, &[ty, taken]),
            Carry::Bytes(width) => {
                let copy = lw.scratch_slot(width);
                lw.copy_bytes(copy, taken, width);
                lw.call_seed(compiled_deepen as *const () as usize, &[ty, copy])?;
                Ok(copy)
            }
        }
    }
}

/// # Safety
/// Called only by compiled code, with its context, a type `lower` baked and a whole value of it.
unsafe extern "C" fn compiled_copy_word(
    ctx: *mut crate::run::Context,
    ty: DyadPtr,
    word: i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| copy_word(rt, ty, word))
}

/// # Safety
/// Called only by compiled code, with its context, a type `lower` baked and the address of a
/// record of it copied bit for bit.
unsafe extern "C" fn compiled_deepen(ctx: *mut crate::run::Context, ty: DyadPtr, at: i64) -> i64 {
    crate::run::interpret_step(ctx, |rt| deepen(rt, ty, at as usize as *mut u8).map(|()| 0))
}
