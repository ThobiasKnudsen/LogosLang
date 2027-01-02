// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A field read or written from outside a type that fills `read` or `write` is a dereference of a
//! `slot` node `[base, read, write, access, member, op, output_type]`, which runs the slot its
//! access names on the value, given the field's place among the fields each value has, and gives the
//! value's address; where `read` gives `void!`, a read is a `fails` node `[field, address, op,
//! output_type]`, which gives `read`'s error or else the field's value, or its address where `&`
//! takes it, as a `T!`. ›A type may fill the slots `read` and `write`, which run when one of its
//! fields is read or written from outside; the union fills them‹ [[R389]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::numtype::NumType;
use super::{meta, pointer, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct SlotIds {
    pub slot: DyadPtr,
    pub leaf: DyadPtr,
    pub fails: DyadPtr,
    pub fails_leaf: DyadPtr,
}

/// Which slot a slot node runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read = 0,
    Write = 1,
    /// Neither: the place is reached, as `move`, `free` and a `fails` node reach it, and no slot
    /// runs.
    Place = 2,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> SlotIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["base", "read", "write", "access", "member", "op", "output_type"],
        &["base"],
    );
    let slot = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `slot` carries the record just built, whose roles name `base`.
    unsafe { meta::install_place_slot(slot, "base") };
    cx.lower.insert(slot, lower_slot);
    let leaf = callable::mint_native(cx.store, cs.callable, run_slot, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["field", "address", "op", "output_type"],
        &["field"],
    );
    let fails = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `fails` carries the record just built, whose roles name `field`.
    unsafe {
        meta::mark_own(fails);
        meta::install_place_slot(fails, "field");
    }
    cx.lower.insert(fails, lower_fails);
    let fails_leaf = callable::mint_native(cx.store, cs.callable, run_fails, cs.seed_native);
    SlotIds { slot, leaf, fails, fails_leaf }
}

/// The field whose binding is `binding`, at byte `offset` and of type `field_type`, of the value
/// at the place `place` of the type `ty`, whose `read` and `write` functions are `read` and
/// `write`, either null, and which is the `member`th field each value of `ty` has: a dereference
/// of the place's address, reached through a read.
///
/// # Safety
/// `place` must be a node from the store, a name's place or a dereference, whose type
/// is `ty`, a plain record type kept in its bytes, and `read` and `write` null or `fn` nodes
/// taking a value of `ty` and a `u64`.
pub(crate) unsafe fn build_field(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
    (ty, member): (DyadPtr, u64),
    [read, write]: [DyadPtr; 2],
    (binding, field_type, offset): (DyadPtr, DyadPtr, usize),
) -> Result<DyadPtr, RunError> {
    let base = pointer::build_address(store, types, types.addr_, place, std::ptr::null_mut(), ty)?;
    let u64_ = types.numtypes[NumType::U64 as usize];
    let word = store.alloc_blob(u64_, &(Access::Read as u64).to_ne_bytes());
    let member = store.alloc_blob(u64_, &member.to_ne_bytes());
    let at = pointer::make_pointer_type(store, types, ty)?;
    let ops = [base, read, write, word, member, types.slots.leaf, at];
    let slot = store.alloc_words(types.slots.slot, &ops);
    Ok(pointer::build_field_deref(store, types, slot, field_type, offset, binding))
}

/// `field`, a dereference through a slot node whose `read` gives `void!`, read as a `fails` node
/// that gives `union`, the `T!` of the field's type; the slot node then runs no slot itself.
///
/// # Safety
/// `field` must be a dereference [`reads_failing`] holds of, and `union` the `T!` of its type.
pub(crate) unsafe fn build_fails(
    store: &mut Store,
    types: &Core,
    field: DyadPtr,
    union: DyadPtr,
) -> DyadPtr {
    std::ptr::write_unaligned(access_word(pointer::deref_parts(field).0), Access::Place as u64);
    let address = store.alloc_blob(types.numtypes[NumType::U64 as usize], &0u64.to_ne_bytes());
    store.alloc_words(types.slots.fails, &[field, address, types.slots.fails_leaf, union])
}

/// Makes the `fails` node `node`, which `&` takes, give the field's address in `union` where it
/// gave the field's value, so `read` still runs first.
///
/// # Safety
/// `node` must be a `fails` node from [`build_fails`], and `union` the `T!` of a pointer to its
/// field's type.
pub(crate) unsafe fn gives_address(node: DyadPtr, union: DyadPtr) {
    let words = dyad::value(node) as *mut DyadPtr;
    std::ptr::write_unaligned(dyad::value(*words.add(1)) as *mut u64, 1);
    *words.add(3) = union;
}

/// The field a `fails` node reads, the place `&`, `move` and `free` take; `None` for any other
/// node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn failing_field(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.slots.fails).then(|| *(dyad::value(node) as *const DyadPtr))
}

/// Whether `node` is a dereference through a slot node that reads, whose `read` gives `void!`.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn reads_failing(types: &Core, node: DyadPtr) -> bool {
    slot_of(types, node).is_some_and(|slot| {
        let read = *(dyad::value(slot) as *const DyadPtr).add(1);
        std::ptr::read_unaligned(access_word(slot)) == Access::Read as u64
            && !read.is_null()
            && super::by_copy::result_width(types, read).is_some()
    })
}

/// Whether a read of `node`, or of a member of the group it is, asks a `read` that gives `void!`
/// anywhere on the path to its place.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn fails_within(types: &Core, node: DyadPtr) -> bool {
    if let Some((_, a, b)) = super::group::members(types, node) {
        return fails_within(types, types.through(a)) || fails_within(types, types.through(b));
    }
    let mut fails = false;
    walk_along(types, node, &mut |at| fails |= reads_failing(types, at));
    fails
}

/// Makes each slot step on the path to the place `node` reaches a write, so `=` asks `write` of
/// every type on the path that declares it, and each union step selects its member as
/// [`super::union::select_along`] does. The unions a step selects a member of.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn writes_along(types: &Core, node: DyadPtr) -> Vec<DyadPtr> {
    if let Some(from) = read_from(types, node) {
        writes_into(types, from);
    }
    set_along(types, node, Access::Write)
}

/// Makes each field read on the path to the place `node` reaches, `node` too, one that a write
/// goes through ([`super::this::write_through`]).
///
/// # Safety
/// As [`writes_along`].
pub(crate) unsafe fn writes_into(types: &Core, node: DyadPtr) {
    walk_along(types, node, &mut |at| super::this::write_through(types, at));
}

/// Makes each slot step on the path to the place `node` reaches run no slot: the place is taken,
/// not read or written.
///
/// # Safety
/// As [`writes_along`].
pub(crate) unsafe fn places_along(types: &Core, node: DyadPtr) {
    set_along(types, node, Access::Place);
}

/// # Safety
/// As [`writes_along`].
unsafe fn set_along(types: &Core, node: DyadPtr, access: Access) -> Vec<DyadPtr> {
    let mut selected = Vec::new();
    walk_along(types, node, &mut |at| {
        if let Some(slot) = slot_of(types, at) {
            let word = access_word(slot);
            if std::ptr::read_unaligned(word) == Access::Read as u64 {
                std::ptr::write_unaligned(word, access as u64);
            }
        } else if access == Access::Write && is_member_step(types, at) {
            super::union::select_along(types, at, &mut selected);
        }
    });
    selected
}

/// Gives `visit` each step on the path to the place `node` reaches, `node` first, down through
/// slot steps, union members and fields; the walk stops at the first step that is none of them.
///
/// # Safety
/// As [`writes_along`].
unsafe fn walk_along(types: &Core, node: DyadPtr, visit: &mut dyn FnMut(DyadPtr)) {
    visit(node);
    let mut at = node;
    while let Some(from) = read_from(types, at) {
        visit(from);
        at = from;
    }
}

/// What the one step `node` along a path is read from: a field, reached through its type's slots
/// or not, from the value it is a field of, and a union's member from the union; `None` for any
/// other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn read_from(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if let Some(beneath) = place_beneath(types, node) {
        return Some(beneath);
    }
    if is_member_step(types, node) {
        let base = base_in(pointer::deref_parts(node).0);
        return Some(pointer::address_place(types, base).unwrap_or(base));
    }
    super::this::field_step(types, node).map(|(into, _)| into)
}

/// # Safety
/// `node` must be a reduced dyad from the store.
pub(super) unsafe fn is_member_step(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.deref_ && dyad::ty(pointer::deref_parts(node).0) == types.union.member
}

/// The place whose field the dereference `node` reaches through a slot node, or the value it is
/// read off where no place holds it; `None` for any other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn place_beneath(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let base = base_in(slot_of(types, node)?);
    Some(pointer::address_place(types, base).unwrap_or(base))
}

/// The slot node the dereference `node` reaches its field through; `None` for any other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn slot_of(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(node) != types.deref_ {
        return None;
    }
    let slot = pointer::deref_parts(node).0;
    (dyad::ty(slot) == types.slots.slot).then_some(slot)
}

/// # Safety
/// `node` must be a slot node from [`build_field`] or a union's member node, each holding its
/// base first.
unsafe fn base_in(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr)
}

/// The address the slot node `node` enters its field from; `None` for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn enters_from(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.slots.slot).then(|| base_in(node))
}

/// The function the slot node `node` runs; `None` where it runs none, and for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn run_by(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(node) != types.slots.slot {
        return None;
    }
    let ops = dyad::value(node) as *const DyadPtr;
    let slot = match std::ptr::read_unaligned(access_word(node)) {
        0 => *ops.add(1),
        1 => *ops.add(2),
        _ => std::ptr::null_mut(),
    };
    (!slot.is_null()).then_some(slot)
}

/// Each `write` that a write of the place `node` runs, once [`writes_along`] made it one.
///
/// # Safety
/// As [`writes_along`].
pub(crate) unsafe fn written_by(types: &Core, node: DyadPtr) -> Vec<DyadPtr> {
    let mut found = Vec::new();
    walk_along(types, node, &mut |at| {
        found.extend(slot_of(types, at).and_then(|slot| run_by(types, slot)));
    });
    found
}

/// # Safety
/// `node` must be a slot node from [`build_field`].
unsafe fn access_word(node: DyadPtr) -> *mut u64 {
    dyad::value(*(dyad::value(node) as *const DyadPtr).add(3)) as *mut u64
}

/// # Safety
/// `node` must be a slot node from [`build_field`].
unsafe fn member_in(node: DyadPtr) -> u64 {
    std::ptr::read_unaligned(
        dyad::value(*(dyad::value(node) as *const DyadPtr).add(4)) as *const u64
    )
}

/// Runs the slot `f` on the value at `at`, given `member`: the room of the error it gave, where
/// it gives `void!` and that holds an error; `None` otherwise.
///
/// # Safety
/// `f` must be a slot function [`crate::parse`]'s slot check let through, and `at` the address of
/// a value of the type it fills.
unsafe fn ask(
    rt: &mut Runtime,
    f: DyadPtr,
    at: *mut u8,
    member: u64,
) -> Result<Option<*const u8>, RunError> {
    use super::union;
    let types = rt.types();
    let Some(width) = super::by_copy::result_width(types, f) else {
        rt.apply_values(f, &[at as i64, member as i64])?;
        return Ok(None);
    };
    let given = rt.scratch(width);
    rt.apply_values(f, &[given as i64, at as i64, member as i64])?;
    let output = *(dyad::value(f) as *const DyadPtr).add(crate::parse::FN_OUTPUT);
    let output = super::read::type_under(types, output).unwrap_or(output);
    let (_, err) =
        union::fallible_members(types, output).expect("a slot's bytes result is `void!`");
    Ok(union::held_member(output, given).filter(|&(m, _)| m == err).map(|(_, room)| room))
}

/// The slot the node `node` runs on the value at `at`, then `at`: the one step both tiers take.
/// An error the slot gives that no read of the node hands on, as a `write`'s is, stops the run
/// with it.
///
/// # Safety
/// `node` must be a slot node from [`build_field`], `at` null or the address of a value of the
/// type whose slots it holds.
unsafe fn enter(rt: &mut Runtime, node: DyadPtr, at: *mut u8) -> Result<i64, RunError> {
    if at.is_null() {
        return Err(RunError::NullPointer);
    }
    if let Some(slot) = run_by(rt.types(), node) {
        if let Some(room) = ask(rt, slot, at, member_in(node))? {
            return Err(super::error::handed_on(rt, std::ptr::read_unaligned(room.cast()))?);
        }
    }
    Ok(at as i64)
}

fn run_slot(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a slot node, whose base runs to the address of a value of its type.
    unsafe {
        let at = rt.run(base_in(node))?;
        enter(rt, node, at as usize as *mut u8)
    }
}

fn lower_slot(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_slot`].
    unsafe {
        let at = lw.lower(base_in(node))?;
        let node = lw.node_addr(node);
        lw.call_seed(compiled_enter as *const () as usize, &[node, at])
    }
}

/// # Safety
/// Called only by compiled code, with its context, a slot node `lower_slot` baked and the
/// address of a value of its type.
unsafe extern "C" fn compiled_enter(ctx: *mut crate::run::Context, node: DyadPtr, at: i64) -> i64 {
    crate::run::interpret_step(ctx, |rt| enter(rt, node, at as usize as *mut u8))
}

/// The field a `fails` node reads, the slot node it reads it through, whether it gives the
/// field's address, and the `T!` it gives.
///
/// # Safety
/// `node` must be a `fails` node from [`build_fails`].
unsafe fn fails_parts(node: DyadPtr) -> (DyadPtr, DyadPtr, bool, DyadPtr) {
    let words = dyad::value(node) as *const DyadPtr;
    let field = *words;
    let address = std::ptr::read_unaligned(dyad::value(*words.add(1)) as *const u64) != 0;
    (field, pointer::deref_parts(field).0, address, *words.add(3))
}

/// Runs the `read` of the `fails` node `node` on the value at `at`, and writes at `out` its `T!`:
/// the error `read` gave, or else the field's value or address.
///
/// # Safety
/// `node` must be a `fails` node from [`build_fails`], `at` null or the address of a value of the
/// type whose slots it reads through, and `out` writable for its `T!`'s width.
unsafe fn give(rt: &mut Runtime, node: DyadPtr, at: *mut u8, out: *mut u8) -> Result<(), RunError> {
    use super::{assign, hole, read, union};
    if at.is_null() {
        return Err(RunError::NullPointer);
    }
    let (field, slot, address, given) = fails_parts(node);
    let read = *(dyad::value(slot) as *const DyadPtr).add(1);
    let failed = ask(rt, read, at, member_in(slot))?;
    let types = rt.types();
    let (value, err) = union::fallible_members(types, given).expect("a `fails` node gives `T!`");
    let load = |member, from| {
        read::carry_of(types, hole::type_in(member)).map_or(0, |c| assign::load(c, from))
    };
    // The field's bytes, where `pointer::place_addr` finds them: the slot node's address plus
    // the dereference's offset.
    let field_at = at.add(pointer::deref_parts(field).2 as usize);
    let (member, taken) = match failed {
        Some(room) => (err, load(err, room.cast_mut())),
        None if address => (value, field_at as i64),
        None => (value, load(value, field_at)),
    };
    union::put(types, given, member, out, taken);
    Ok(())
}

fn run_fails(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `fails` node, whose slot node's base runs to the address of a value of
    // its type.
    unsafe {
        let (_, slot, _, given) = fails_parts(node);
        let at = rt.run(base_in(slot))?;
        let out = rt.scratch(meta::size_bytes_of(given) as usize);
        give(rt, node, at as usize as *mut u8, out)?;
        Ok(out as i64)
    }
}

fn lower_fails(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_fails`].
    unsafe {
        let (_, slot, _, given) = fails_parts(node);
        let at = lw.lower(base_in(slot))?;
        let out = lw.scratch_slot(meta::size_bytes_of(given) as usize);
        let node = lw.node_addr(node);
        lw.call_seed(compiled_give as *const () as usize, &[node, at, out])?;
        Ok(out)
    }
}

/// # Safety
/// Called only by compiled code, with its context, a `fails` node `lower_fails` baked, the
/// address of a value of the type it reads through and room for its `T!`.
unsafe extern "C" fn compiled_give(
    ctx: *mut crate::run::Context,
    node: DyadPtr,
    at: i64,
    out: i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract.
        unsafe { give(rt, node, at as usize as *mut u8, out as usize as *mut u8)? };
        Ok(0)
    })
}
