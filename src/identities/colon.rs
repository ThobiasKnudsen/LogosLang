// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The two colon reads, both at `.`'s precedence. `.:` is the raw read: `b.:start.rhs` reads one
//! stored field at a time, so it is `(b.:start).rhs`; over a name it reads the name's binding,
//! stand-in for #821. `:` is the finder: `x:type` is the fact the word `type` finds on `x`. The
//! reads live in [`crate::parse::Parser::construct_raw_read`] and
//! [`crate::parse::Parser::construct_finder`] (›Four readers: `.` a field the value's type
//! declares, its marks seen through; `:` a fact a word finds; `::` one field of a binding; `.:` one
//! stored field, raw‹ [[R283]]).

use super::{meta, Cx};
use crate::dyad::DyadPtr;

/// `.:` and `:`, in that order. The trie longest-matches `.:` over `.`, as it does `:=` over `:`.
pub(super) fn register(cx: &mut Cx) -> (DyadPtr, DyadPtr) {
    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::TIGHT, crate::parse::Assoc::Left, sides);
    let raw_read = cx.store.alloc_head(cx.type_, record);
    cx.declare(".:", raw_read);
    cx.metas.insert(raw_read, |p, _id, tape| p.construct_raw_read(tape));
    let record = meta::token_record(cx, meta::prec::TIGHT, crate::parse::Assoc::Left, sides);
    let finder = cx.store.alloc_head(cx.type_, record);
    cx.declare(":", finder);
    cx.metas.insert(finder, |p, _id, tape| p.construct_finder(tape));
    (raw_read, finder)
}
