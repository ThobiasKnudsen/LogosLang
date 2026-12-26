// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `is`, membership: in `x is c` the word `c` checks the left side through its own parse, which
//! takes `is` (›`x is c` is membership‹ [[R281]]); and the Rust functions `number` and `pointer`
//! of identities/collections.logos call.

use super::{gate, meta, numtype, Cx};
use crate::dyad::DyadPtr;
use crate::parse::Assoc;
use crate::run::{RunError, Runtime};

/// `is` at the rank of `==`, below the words right of it whose parse takes it: an attribute word,
/// a collection.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::token_record(cx, meta::prec::COMPARE, Assoc::Left, &["lhs", "rhs"]);
    let is = cx.store.alloc_head(cx.type_, record);
    cx.declare("is", is);
    cx.metas.insert(is, |p, _id, tape| p.construct_unasked_membership(tape));
    is
}

/// `(t := type) -> bool`: whether `t`, under its gates, is a number type: one the machine has, a
/// narrow one or `rational_number`, as its record says.
///
/// # Safety
/// The last of `args` must be the type node the call hands `t`.
pub(super) unsafe fn is_number(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let t = gate::under(args[args.len() - 1] as DyadPtr);
    Ok(i64::from(t == rt.types().rational || meta::is_number(t)))
}

/// `(t := type) -> bool`: whether `t`, under its gates, is a pointer type. Rust's work, since Logos
/// cannot ask a type what it was made from yet: stand-in for #549.
///
/// # Safety
/// The last of `args` must be the type node the call hands `t`.
pub(super) unsafe fn pointer_made_by_at(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let t = args[args.len() - 1] as DyadPtr;
    Ok(i64::from(numtype::is_pointer_type(gate::under(t))))
}
