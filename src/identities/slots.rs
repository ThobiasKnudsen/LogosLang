// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A field read from outside a type that declares `read` or `write` is a dereference of a `slot`
//! node `{type: slot, value: [base, read, write, access, op, output_type]}`, which runs to the
//! address of the value's bytes once the slot its access names has run on them. ›A type may fill
//! the slots `read` and `write`, which run when one of its fields is read or written from outside;
//! the union fills them‹ [[R389]]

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
}

/// Which slot a slot node runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read = 0,
    Write = 1,
    /// Neither: the place is reached, as `&` reaches it, and no slot runs.
    Place = 2,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> SlotIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["base", "read", "write", "access", "op", "output_type"],
        &["base"],
    );
    let slot = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `slot` carries the record just built, whose roles name `base`.
    unsafe { meta::install_place_slot(slot, "base") };
    cx.lower.insert(slot, lower_slot);
    let leaf = callable::mint_native(cx.store, cs.callable, run_slot, cs.seed_native);
    SlotIds { slot, leaf }
}

/// The field whose binding is `binding`, at byte `offset` and of type `field_type`, of the value
/// at the place `place` of the type `ty`, whose `read` and `write` functions are `read` and
/// `write`, either null: a dereference of the place's address, reached through a read.
///
/// # Safety
/// `place` must be a node from the store, a name's place or a dereference, whose type
/// is `ty`, a plain record type kept in its bytes, and `read` and `write` null or `fn` nodes
/// taking a value of `ty`.
pub(crate) unsafe fn build_field(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
    ty: DyadPtr,
    [read, write]: [DyadPtr; 2],
    (binding, field_type, offset): (DyadPtr, DyadPtr, usize),
) -> Result<DyadPtr, RunError> {
    let base = pointer::build_address(store, types, types.addr_, place, std::ptr::null_mut(), ty)?;
    let word = store
        .alloc_blob(types.numtypes[NumType::U64 as usize], &(Access::Read as u64).to_ne_bytes());
    let at = pointer::make_pointer_type(store, types, ty)?;
    let ops = [base, read, write, word, types.slots.leaf, at];
    let slot = store.alloc_words(types.slots.slot, &ops);
    Ok(pointer::build_field_deref(store, types, slot, field_type, offset, binding))
}

/// Makes each slot step on the path to the place `node` reaches a write, so `=` asks `write` of
/// every type on the path that declares it, and each union step selects its member as
/// [`super::union::select_along`] does. The walk stops at the first step that is neither a slot
/// step, a member nor a field.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn writes_along(types: &Core, node: DyadPtr) {
    set_along(types, node, Access::Write);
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
unsafe fn set_along(types: &Core, node: DyadPtr, access: Access) {
    let mut at = node;
    loop {
        if let Some(beneath) = place_beneath(types, at) {
            let word = access_word(pointer::deref_parts(at).0);
            if std::ptr::read_unaligned(word) == Access::Read as u64 {
                std::ptr::write_unaligned(word, access as u64);
            }
            at = beneath;
        } else if dyad::ty(at) == types.deref_
            && dyad::ty(pointer::deref_parts(at).0) == types.union.member
        {
            if access == Access::Write {
                super::union::select_along(types, at);
            }
            let base = base_in(pointer::deref_parts(at).0);
            at = pointer::address_place(types, base).unwrap_or(base);
        } else if let Some((into, _)) = super::this::field_step(types, at) {
            at = into;
        } else {
            return;
        }
    }
}

/// The place whose field the dereference `node` reaches through a slot node, or the value it is
/// read off where no place holds it; `None` for any other node.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn place_beneath(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(node) != types.deref_ {
        return None;
    }
    let slot = pointer::deref_parts(node).0;
    if dyad::ty(slot) != types.slots.slot {
        return None;
    }
    let base = base_in(slot);
    Some(pointer::address_place(types, base).unwrap_or(base))
}

/// # Safety
/// `node` must be a slot node from [`build_field`] or a union's member node, each holding its
/// base first.
unsafe fn base_in(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr)
}

/// # Safety
/// `node` must be a slot node from [`build_field`].
unsafe fn access_word(node: DyadPtr) -> *mut u64 {
    dyad::value(*(dyad::value(node) as *const DyadPtr).add(3)) as *mut u64
}

/// The slot the node `node` runs on the value at `at`, then `at`: the one step both tiers take.
///
/// # Safety
/// `node` must be a slot node from [`build_field`], `at` null or the address of a value of the
/// type whose slots it holds.
unsafe fn enter(rt: &mut Runtime, node: DyadPtr, at: *mut u8) -> Result<i64, RunError> {
    if at.is_null() {
        return Err(RunError::NullPointer);
    }
    let ops = dyad::value(node) as *const DyadPtr;
    let slot = match std::ptr::read_unaligned(access_word(node)) {
        0 => *ops.add(1),
        1 => *ops.add(2),
        _ => std::ptr::null_mut(),
    };
    if !slot.is_null() {
        rt.apply_values(slot, &[at as i64])?;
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
