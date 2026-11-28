// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `type`: the one classifier, the `type : type` self-loop whose layout is the seed's only
//! a-priori knowledge. `type ( body )` defines a type
//! ([`crate::parse::Parser::parse_type_body`]), `type T` holds the type `T`
//! ([`crate::parse::Parser::construct_type`]); bare, it is the classifier as a value.
//! ›The ground is one identity, spelled `type`; `logos` is a language‹ [[R134]]

use super::{meta, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::store::Store;
use crate::Core;

pub(super) fn register_root(store: &mut Store) -> DyadPtr {
    let type_ = store.alloc_leaf(std::ptr::null_mut());
    // SAFETY: `type_` was just allocated; make it its own type.
    unsafe {
        dyad::set_ty(type_, type_);
    }
    type_
}

/// A type with nothing in it, a new value of `ty`, whose values are types: the record `type ( )`
/// lays out, not yet kept by `type_mint`, which the parse that made it calls (›Every type is
/// minted by its contents through `type_mint`; the name that holds a `type ( … )` gives it its
/// identity‹ [[R383]]).
pub(super) fn empty(store: &mut Store, types: &Core, ty: DyadPtr) -> DyadPtr {
    let scope = super::scope::mint(store, types.scope, std::ptr::null_mut());
    let none = super::array::build(store, types.array_, &[]);
    let extent = meta::Extent { size_bytes: 0, align: 1 };
    let (rank, assoc, parse) = (meta::prec::APPLY, crate::parse::Assoc::Left, types.derived_parse);
    let record = meta::record_layout(store, scope, none, none, extent, scope, rank, assoc, parse);
    store.alloc_head(ty, record)
}

/// Returns `,`.
pub(super) fn register_syntax(cx: &mut Cx) -> DyadPtr {
    // Spelled here, not in `register_root`: the trie and the root scope did not exist yet.
    cx.declare("type", cx.type_);
    cx.metas.insert(cx.type_, |p, id, tape| p.construct_type(id, tape));

    let record = meta::token_record(cx, meta::prec::COMMA, crate::parse::Assoc::Left, &[]);
    let comma = cx.store.alloc_head(cx.type_, record);
    cx.declare(",", comma);

    comma
}
