// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `type`: the one classifier, the `type : type` self-loop whose layout is the seed's only
//! a-priori knowledge. `type ( body )` defines a type
//! ([`crate::parse::Parser::parse_type_body`]), `type T` holds the type `T`
//! ([`crate::parse::Parser::construct_type`]); bare, it is the classifier as a value.
//! ›The ground is one identity, spelled `type`; `logos` is a language‹ [[R134]]

use super::{meta, Cx};
use crate::binding::Binding;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{FieldsDiffer, ParseError};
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

/// A type with nothing in it, a new value of `type`: the record `type ( )` lays out, not yet kept
/// by `type_mint`, which the parse that made it calls (›Every type is minted by its contents
/// through `type_mint`; the name that holds a `type ( … )` gives it its identity‹ [[R383]]).
pub(super) fn empty(store: &mut Store, types: &Core) -> DyadPtr {
    let scope = super::scope::mint(store, types.scope, std::ptr::null_mut());
    let none = super::array::build(store, types.array_, &[]);
    let extent = meta::Extent { size_bytes: 0, align: 1 };
    let (rank, assoc, parse) = (meta::prec::APPLY, crate::parse::Assoc::Left, types.derived_parse);
    let record = meta::record_layout(store, scope, none, none, extent, scope, rank, assoc, parse);
    store.alloc_head(types.type_, record)
}

/// The type the right side of `type = type ( … )` built, the bindings of its body's `static`
/// members, and which of the slots `parse`, `parse_rank` and `associativity` the body declares.
pub(crate) struct Written {
    pub(crate) made: DyadPtr,
    pub(crate) statics: Vec<DyadPtr>,
    pub(crate) parse: bool,
    pub(crate) rank: bool,
    pub(crate) assoc: bool,
}

/// What `type = type ( … )` in a file the start reads writes into the node Rust made for `type`,
/// at its address, so every type built before sees it (›A dependency cycle among core identities
/// is broken with native versions first‹ [[R16]], ›`=` sits beside `:=`, and returns nothing‹
/// [[R277]]): its two lists, the fields the body declares and its `static` members, each the node
/// of its name, and the slots the body declares. First, the fields are checked against those
/// every record starts with.
///
/// # Safety
/// `written.made` must be a record type a type body built.
pub(crate) unsafe fn write_in_place(
    store: &mut Store,
    types: &Core,
    written: Written,
) -> Result<(), ParseError> {
    let made = written.made;
    let fields: Vec<(DyadPtr, DyadPtr)> = super::copy::fields(made).collect();
    check_fields(types, &fields)?;
    let dynamic: Vec<DyadPtr> = fields.iter().map(|&(binding, _)| binding).collect();
    for (name, entries) in [("static_fields", &written.statics), ("dynamic_fields", &dynamic)] {
        let (_, at) = meta::type_field(name).expect("a field every record starts with");
        let k = meta::TYPE_FIELDS.iter().position(|&(spelled, _)| spelled == name);
        let list_type = fields[k.expect("listed above")].1;
        let list = list_of(store, types, list_type, entries)?
            .ok_or_else(|| ParseError::TypeListNotDyads(Box::new(name.into())))?;
        meta::put_type_field_word(types.type_, at, list as u64);
    }
    if written.parse {
        meta::install_constructor(types.type_, meta::constructor_of(made));
    }
    let rank =
        if written.rank { meta::parse_rank_of(made) } else { meta::parse_rank_of(types.type_) };
    let assoc = if written.assoc { meta::assoc_of(made) } else { meta::assoc_of(types.type_) };
    meta::keep_rank(types.type_, rank, assoc);
    Ok(())
}

/// The fields `type = type ( … )` declares, as the seed laid them out, against those every record
/// starts with: the same spelling, at the same byte, as many bytes wide, in the same order.
///
/// # Safety
/// `fields` must be a record type's fields, each its binding and its type.
unsafe fn check_fields(types: &Core, fields: &[(DyadPtr, DyadPtr)]) -> Result<(), ParseError> {
    for (k, &(name, holds)) in meta::TYPE_FIELDS.iter().enumerate() {
        let seed = (name, meta::type_field_offset(k), holds.bytes());
        let file = fields.get(k).map(|&(binding, ty)| {
            let width = super::read::place_layout(types, ty).map_or(0, |(_, width)| width);
            (Binding::spelling(binding), super::instance::field_byte(binding), width)
        });
        let agrees = file
            .as_ref()
            .is_some_and(|(spelled, at, width)| (spelled.as_str(), *at, *width) == seed);
        if !agrees {
            return Err(ParseError::TypeFieldsDiffer(Box::new(FieldsDiffer { k, file, seed })));
        }
    }
    Ok(())
}

/// A new value of `list_type`, a list of `dyad` as identities/vec.logos builds one, holding
/// `entries`: its `ptr` a block of their addresses, its `size` and `capacity` their count; `None`
/// where `list_type` is no such list (›A type keeps its fields as `dynamic_fields` and
/// `static_fields`, each a `vec dyad` in written order (an `array dyad` until 6 December 2026); no
/// spelling keys them‹ [[R392]]).
///
/// # Safety
/// `list_type` must be a type node from the store, `entries` nodes from the store.
unsafe fn list_of(
    store: &mut Store,
    types: &Core,
    list_type: DyadPtr,
    entries: &[DyadPtr],
) -> Result<Option<DyadPtr>, ParseError> {
    if !meta::is_record_type(list_type) {
        return Ok(None);
    }
    let fields: Vec<(String, DyadPtr)> = super::copy::fields(list_type)
        .map(|(binding, ty)| (Binding::spelling(binding), ty))
        .collect();
    let slot = |name: &str| fields.iter().position(|(spelled, _)| spelled == name);
    let (Some(ptr), Some(size), Some(capacity)) = (slot("ptr"), slot("size"), slot("capacity"))
    else {
        return Ok(None);
    };
    let (ptr_type, size_type) = (fields[ptr].1, fields[size].1);
    let addresses = meta::kind_of(ptr_type) == Some(super::numtype::ADDR_TAG)
        && super::numtype::pointee_of(ptr_type) == types.dyad_;
    let u64_ty = types.numtypes[super::numtype::NumType::U64 as usize];
    if !addresses || size_type != u64_ty || fields[capacity].1 != u64_ty {
        return Ok(None);
    }
    let block = super::drop_model::heap_alloc(std::mem::size_of_val(entries)) as *mut DyadPtr;
    if block.is_null() {
        return Err(ParseError::Run(crate::run::RunError::OutOfMemory));
    }
    for (k, &entry) in entries.iter().enumerate() {
        block.add(k).write(entry);
    }
    let list = super::this::empty_node(store, list_type);
    let slots = dyad::value(list) as *mut DyadPtr;
    *slots.add(ptr) = store.alloc_blob(ptr_type, &(block as u64).to_ne_bytes());
    for at in [size, capacity] {
        *slots.add(at) = store.alloc_blob(u64_ty, &(entries.len() as u64).to_ne_bytes());
    }
    Ok(Some(list))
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
