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

const FILE: carried::File = carried::File {
    path: "identities/collections.logos",
    source: include_str!("../../identities/collections.logos"),
};
const NAMES: [&str; 2] = ["number", "pointer"];

/// `is` at the rank of `==`, below the words right of it whose parse takes it: an attribute word,
/// a collection.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::token_record(cx, meta::prec::COMPARE, Assoc::Left, &["lhs", "rhs"]);
    let is = cx.store.alloc_head(cx.type_, record);
    cx.declare("is", is);
    cx.metas.insert(is, |p, _id, tape| p.construct_unasked_membership(tape));
    is
}

/// Reads identities/collections.logos into `section`, the carried files' own, gives `pointer`'s
/// `made_by_at` its machine-code body, and gives the root the collections.
///
/// # Panics
/// Where the file the seed was built with does not parse or run: a defect of the seed.
pub(super) fn load(store: &mut Store, trie: &mut RegexTrie, core: &Core, section: DyadPtr) {
    carried::read(store, trie, core, section, &FILE);
    let pointer = carried::name_in(trie, section, &FILE, "pointer").identity;
    // SAFETY: the file declared `pointer` as a type with a body, and `made_by_at` a function in it.
    unsafe {
        let made_by_at = carried::name_in(trie, meta::record_body_of(pointer), &FILE, MADE_BY_AT);
        let f = made_by_at.identity;
        assert!(dyad::ty(f) == core.fn_type, "{}: `{MADE_BY_AT}` is no function", FILE.path);
        let slots = dyad::value(f) as *mut DyadPtr;
        let entry = pointer_made_by_at as *const () as usize;
        *slots.add(FN_BCODE) = callable::mint(store, core.callable_, entry, core.conv_container);
        *slots.add(FN_BODY) = std::ptr::null_mut();
    }
    let published: Vec<(String, DyadPtr)> = NAMES
        .iter()
        .map(|&name| (name.to_string(), carried::name_in(trie, section, &FILE, name).binding))
        .collect();
    carried::publish(store, trie, core, &FILE, &published);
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
