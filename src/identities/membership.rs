// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `is`, membership: in `x is c` the word `c` checks the left side through its own parse, which
//! takes `is` (›`x is c` is membership‹ [[R281]]); and the collections identities/collections.logos
//! writes, which the seed reads at its start.

use super::{callable, carried, dyad, gate, meta, numtype, Cx};
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, FN_BCODE, FN_BODY};
use crate::regex_trie::RegexTrie;
use crate::run::Context;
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
    let f = carried::function_in(trie, core, pointer, MADE_BY_AT)?;
    // SAFETY: `f` is a function dyad, whose value holds its slots.
    unsafe {
        let slots = dyad::value(f) as *mut DyadPtr;
        let entry = pointer_made_by_at as *const () as usize;
        *slots.add(FN_BCODE) = callable::mint(store, core.callable_, entry, core.conv_container);
        *slots.add(FN_BODY) = std::ptr::null_mut();
    }
    Ok(())
}

/// `pointer.made_by_at(t)`: whether `t`, under its gates, is a pointer type. Native, since Logos
/// cannot ask a type what it was made from yet: stand-in for #549.
///
/// # Safety
/// `argv` must hold `argc` words, the last of them the type node the call hands `t`.
unsafe extern "C" fn pointer_made_by_at(_: *mut Context, argv: *const i64, argc: usize) -> i64 {
    let t = *argv.add(argc - 1) as DyadPtr;
    i64::from(numtype::is_pointer_type(gate::under(t)))
}
