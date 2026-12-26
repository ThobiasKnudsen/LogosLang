// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `type X`, a type written as a value: the row `[type_value | X]`, whose first word tells it from
//! `X` standing as itself (›`?` is one value, the unknown; `key := T` declares without a value, and
//! `key := T ?` is refused‹ [[R103]]). Every reader of a type looks through it in the one walk of
//! [`super::binding`].

use super::read::output_type;
use super::{gate, meta, tape, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::store::Store;
use crate::Core;

pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["held"],
        &["held"],
    );
    cx.store.alloc_head(cx.type_, record)
}

/// The row that holds `held`, a type or the node that gives one when it runs; `held` itself where
/// it is such a row, so no row holds another.
///
/// # Safety
/// `held` must be a reduced dyad from the store.
pub(crate) unsafe fn build(store: &mut Store, types: &Core, held: DyadPtr) -> DyadPtr {
    if is_row(types, held) {
        return held;
    }
    store.alloc_head(types.type_value, held as *mut u8)
}

/// The row that holds `node` where `node` gives a type, a read of a tape's cell taken as one when it
/// runs (›A tape read checked against a number type reads as that number‹ [[R229]]); any other node
/// as it is, `?` among them.
///
/// # Safety
/// As [`build`].
pub(crate) unsafe fn of_given(store: &mut Store, types: &Core, node: DyadPtr) -> DyadPtr {
    if types.is_hole(node) {
        return node;
    }
    let given = tape::build_cell_into(store, types, node, types.type_).unwrap_or(node);
    if output_type(types, given) == types.type_ {
        build(store, types, given)
    } else {
        node
    }
}

/// Whether `p` is such a row, no mark on it.
///
/// # Safety
/// `p` must be null or a dyad from the store.
#[inline]
pub(crate) unsafe fn is_row(types: &Core, p: DyadPtr) -> bool {
    !p.is_null() && dyad::ty(p) == types.type_value
}

/// What the row `p` holds; `None` for any other node.
///
/// # Safety
/// As [`is_row`].
#[inline]
pub(crate) unsafe fn held(types: &Core, p: DyadPtr) -> Option<DyadPtr> {
    is_row(types, p).then(|| dyad::head(p) as DyadPtr)
}

/// Whether the node `p`, marked or not, holds a type as a value.
///
/// # Safety
/// As [`is_row`].
pub(crate) unsafe fn holds_type(types: &Core, p: DyadPtr) -> bool {
    is_row(types, gate::value_under(p))
}

/// [`holds_type`] of the node a path reached, where `p` is such a path, and of `p` itself otherwise
/// (›Reading a path runs nothing‹ [[R273]]).
///
/// # Safety
/// As [`is_row`].
pub(crate) unsafe fn stands_for_type(types: &Core, p: DyadPtr) -> bool {
    let p = gate::value_under(p);
    holds_type(types, super::dyad_place::path_reached(types, p).unwrap_or(p))
}
