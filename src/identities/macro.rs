// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `macro x`: runs the expression to its right while the pass builds what holds it, and the code
//! each `inline` in it gave stands where it stands. No node of it is ever built.
//! ›`macro x` runs `x` while the pass builds what holds it, and stands as its value; `inline «…»`
//! reads its text as code in the place of the nearest `macro`‹ [[R400]]

use super::{meta, Cx};
use crate::dyad::DyadPtr;

/// A reader at the rank of `if` and `defer` (›Every identity has a `parse_rank`, and `(` works in
/// two steps‹ [[R259]]): it drives its right side to the boundary.
pub(crate) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::READER,
        crate::parse::Assoc::Right,
        &["expr", "op"],
        &["expr"],
    );
    let word = cx.store.alloc_head(cx.type_, record);
    cx.declare("macro", word);
    cx.metas.insert(word, |p, _id, tape| {
        if !p.finds_right_side(tape) {
            return Ok(crate::parse::Constructed::Decline);
        }
        p.construct_macro(tape)
    });
    word
}
