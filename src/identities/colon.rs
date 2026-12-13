// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `.:`, the raw read: `b.:start.rhs` reads one stored field at a time, at `.`'s precedence, so it
//! is `(b.:start).rhs`. Over a name it reads the name's binding, stand-in for #821. The reads live
//! in [`crate::parse::Parser::construct_raw_read`] (›Four readers: `.` a field the value's type
//! declares, its marks seen through; `:` a fact a word finds; `::` one field of a binding; `.:` one
//! stored field, raw‹ [[R283]]).

use super::{meta, Cx};
use crate::dyad::DyadPtr;

/// The trie longest-matches `.:` over `.`, as it does `:=` over `:`.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::TIGHT, crate::parse::Assoc::Left, sides);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(".:", id);
    cx.metas.insert(id, |p, _id, tape| p.construct_raw_read(tape));
    id
}
