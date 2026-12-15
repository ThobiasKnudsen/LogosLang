// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `is`, membership: in `x is c` the word `c` checks the left side through its own parse, which
//! takes `is` (›`x is c` is membership‹ [[R281]]); and the collections identities/collections.logos
//! writes, which the seed reads at its start.

use super::{carried, dyad, extern_mod, gate, meta, numtype, Cx};
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, FN_BCODE, FN_BODY};
use crate::regex_trie::RegexTrie;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// `pointer`'s member that tells a pointer type, given machine code here.
const MADE_BY_AT: &str = "made_by_at";

/// `is` at the rank of `==`, below the words right of it whose parse takes it: an attribute word,
/// a collection.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::token_record(cx, meta::prec::COMPARE, Assoc::Left, &["lhs", "rhs"]);
    let is = cx.store.alloc_head(cx.type_, record);
    cx.declare("is", is);
    cx.metas.insert(is, |p, _id, tape| p.construct_unasked_membership(tape));
    is
}

/// Gives `pointer`'s `made_by_at`, in `section`, identities/collections.logos's, its machine-code
/// body.
///
/// # Errors
/// Where the file lacks it, what it lacks.
pub(super) fn read(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    section: DyadPtr,
) -> Result<(), String> {
    let (_, pointer) = carried::type_in(trie, section, "pointer")?;
    let f = carried::function_in(trie, pointer, MADE_BY_AT)?;
    // SAFETY: `f` is a function dyad, whose value holds its slots.
    unsafe {
        let slots = dyad::value(f) as *mut DyadPtr;
        *slots.add(FN_BCODE) = extern_mod::code(store, core, &extern_mod::POINTER_MADE_BY_AT);
        *slots.add(FN_BODY) = std::ptr::null_mut();
    }
    Ok(())
}

/// `pointer.made_by_at(t)`: whether `t`, under its gates, is a pointer type. Native, since Logos
/// cannot ask a type what it was made from yet: stand-in for #549.
///
/// # Safety
/// The last of `args` must be the type node the call hands `t`.
pub(super) unsafe fn pointer_made_by_at(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let t = args[args.len() - 1] as DyadPtr;
    Ok(i64::from(numtype::is_pointer_type(gate::under(t))))
}
