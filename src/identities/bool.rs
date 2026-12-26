// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `bool`: the type of a boolean value, physically an `i32` 0/1, and `bool1`, the `bool` that
//! takes one bit, a `u8` 0/1 in a place of its own. `true` and `false` are shared value nodes
//! typed `bool` with no parse construct.

use super::numtype::NumType;
use super::{meta, value_type, Cx};
use crate::dyad::DyadPtr;

/// Returns `(bool, bool1)`.
pub(super) fn register(cx: &mut Cx) -> (DyadPtr, DyadPtr) {
    // The record carries the I32 width kind; bool-ness lives in the identity itself.
    let record = meta::value_type_record(cx.store, NumType::I32 as u8);
    let bool_ = cx.store.alloc_head(cx.type_, record);
    cx.declare("bool", bool_);
    cx.metas.insert(bool_, value_type::exact);
    let record = meta::narrow_type_record(cx.store, NumType::U8 as u8, 1);
    let bool1 = cx.store.alloc_head(cx.type_, record);
    cx.declare("bool1", bool1);
    cx.metas.insert(bool1, value_type::exact);

    let true_ = literal(cx, bool_, 1);
    cx.declare("true", true_);
    let false_ = literal(cx, bool_, 0);
    cx.declare("false", false_);

    (bool_, bool1)
}

fn literal(cx: &mut Cx, bool_: DyadPtr, v: i32) -> DyadPtr {
    cx.store.alloc_blob(bool_, &v.to_ne_bytes())
}

pub(crate) fn literal_node(store: &mut crate::store::Store, bool_: DyadPtr, v: bool) -> DyadPtr {
    store.alloc_blob(bool_, &i32::from(v).to_ne_bytes())
}
