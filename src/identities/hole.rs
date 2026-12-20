// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `?`: the one unknown, a value like any other; with a type to its left, that
//! type's valueless place, `key := T ?`, read-vetoed until its first write.
//! A hole is a node of `?` holding `[type, default]`: what `T ?` leaves on the
//! tape, and what a record keeps for each of its fields.
//! DESIGN ›Declarations are immutable by default‹

use super::{meta, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

pub(crate) fn build(store: &mut Store, unknown: DyadPtr, ty: DyadPtr, default: DyadPtr) -> DyadPtr {
    store.alloc_words(unknown, &[ty, default])
}

/// # Safety
/// `node` must be null or a dyad from the store.
pub(crate) unsafe fn is_hole(unknown: DyadPtr, node: DyadPtr) -> bool {
    !node.is_null() && dyad::ty(node) == unknown
}

/// The type a hole stands for, read as the type its gates stand over; null for a bracket
/// parameter's slot (›Gates are type nodes: `x := mut i32 5`; the record holds no gates‹
/// [[R381]]).
///
/// # Safety
/// `node` must be a hole built by [`build`].
pub(crate) unsafe fn type_in(node: DyadPtr) -> DyadPtr {
    super::gate::under(gated_type_in(node))
}

/// The type a hole stands for as it was declared: a gate node where the field is gated.
///
/// # Safety
/// As [`type_in`].
pub(crate) unsafe fn gated_type_in(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr)
}

/// The type the valueless form `T ?` made declares: a hole's, or the type of the empty node `?`
/// makes of a type whose nodes run (›`array` is a chooser‹ [[R223]]).
///
/// # Safety
/// `place` must be what `T ?` made: a hole built by [`build`], or an empty node of a record type.
pub(crate) unsafe fn declared_type(unknown: DyadPtr, place: DyadPtr) -> DyadPtr {
    if is_hole(unknown, place) {
        type_in(place)
    } else {
        dyad::ty(place)
    }
}

/// # Safety
/// As [`type_in`].
pub(crate) unsafe fn set_type(node: DyadPtr, ty: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr) = ty;
}

/// Writes both words of the hole, as [`build`] does.
///
/// # Safety
/// As [`type_in`].
pub(crate) unsafe fn rewrite(node: DyadPtr, ty: DyadPtr, default: DyadPtr) {
    set_type(node, ty);
    *(dyad::value(node) as *mut DyadPtr).add(1) = default;
}

/// The node a field starts as; null for none.
///
/// # Safety
/// As [`type_in`].
pub(crate) unsafe fn default_in(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(1)
}

/// Whether a place of type `t` may hold `?`: a `type`, a `dyad` or a map place does, a number
/// place does not (›`?` is one value, the unknown; `key := T` declares without a value, and
/// `key := T ?` is refused‹ [[R103]]).
///
/// # Safety
/// `t` must be null or a type node from the store.
pub(crate) unsafe fn tolerates_unknown(types: &Core, t: DyadPtr) -> bool {
    t == types.type_ || t == types.dyad_ || super::hashmap::is_hashmap(types, t)
}

/// Of a compare over the field types `key`, the index of a side whose places hold `?`, compared
/// as it stands with the other side, which gives the type `?` gives, `?` itself or another type.
/// A `type` side is none, `?` being a type that side compares with as two types compare.
///
/// # Safety
/// `key` must hold type nodes from the store, or null.
pub(crate) unsafe fn compared_with_unknown(types: &Core, key: &[DyadPtr]) -> Option<usize> {
    let unknown = super::read::output_type(types, types.unknown);
    let &[l, r] = key else { return None };
    let holds = |t: DyadPtr| t != unknown && tolerates_unknown(types, t);
    if holds(l) && r == unknown {
        Some(0)
    } else if holds(r) && l == unknown {
        Some(1)
    } else {
        None
    }
}

/// What `x == T` (`EQUAL`) or `x != T` runs, a node of a mint [`compared_with_unknown`] finds a
/// side in: whether what that side stands for reads as the type the other side gives, as two
/// types compare. A `dyad` stands for the node it holds, `?` where it holds none; a map for `?`
/// where it holds `?`, and for no type where it holds a table.
pub(super) fn unknown_cmp_run<const EQUAL: bool>(
    rt: &mut Runtime,
    node: DyadPtr,
) -> Result<i64, RunError> {
    // SAFETY: `node` is `[lhs, rhs]` under a mint whose key has the side's type at its index; a
    // map side gives the address of its eight bytes, a `dyad` side the node it holds, and the
    // other side a type node's address.
    unsafe {
        let types: *const Core = rt.types();
        let types = &*types;
        let key = super::mint::key_of(dyad::ty(node)).unwrap_or_default();
        let at = compared_with_unknown(types, key).ok_or(RunError::NotRunnable(node))?;
        let sides = dyad::value(node) as *const DyadPtr;
        let mut read = [std::ptr::null_mut(); 2];
        for (i, slot) in read.iter_mut().enumerate() {
            let side = *sides.add(i);
            *slot = if i != at {
                rt.run(side)? as usize as DyadPtr
            } else if super::hashmap::is_hashmap(types, key[at]) {
                let holds = super::hashmap::is_unknown(rt, side)?;
                if holds {
                    types.unknown
                } else {
                    std::ptr::null_mut()
                }
            } else {
                let held = rt.run(side)? as usize as DyadPtr;
                if held.is_null() {
                    types.unknown
                } else {
                    held
                }
            };
        }
        Ok(i64::from(super::ops::read_the_same_at_run(rt, read[0], read[1])? == EQUAL))
    }
}

pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::token_record(cx, meta::prec::HOLE, crate::parse::Assoc::Left, &["lhs"]);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare("?", id);
    cx.metas.insert(id, |p, id, tape| p.construct_hole(id, tape));
    id
}
