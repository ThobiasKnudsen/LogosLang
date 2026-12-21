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
    let scope = super::scope::mint(store, types.scope, std::ptr::null_mut(), 0, 0);
    let record = empty_record(store, types, scope, meta::Extent { size_bytes: 0, align: 1 });
    store.alloc_head(types.type_, record)
}

/// The record of a type with nothing in it, `body` null until the parse that makes the type ends.
pub(crate) fn empty_record(
    store: &mut Store,
    types: &Core,
    body: DyadPtr,
    extent: meta::Extent,
) -> *mut u8 {
    let none = super::array::build(store, types.array_, &[]);
    let (rank, assoc, parse) = (meta::prec::APPLY, crate::parse::Assoc::Left, types.derived_parse);
    meta::record_layout(store, body, none, none, extent, body, rank, assoc, parse)
}

/// A type whose fields Rust declares before the core stands: their bindings, in written order, in
/// the scope `scope`.
pub(crate) struct Native {
    pub(crate) ty: DyadPtr,
    pub(crate) scope: DyadPtr,
    pub(crate) bindings: Vec<DyadPtr>,
}

/// The type the right side of `x = type ( … )` built for a type `x` Rust made, and which of the
/// slots `parse`, `run`, `parse_rank` and `associativity` its body declares.
pub(crate) struct Written {
    pub(crate) made: DyadPtr,
    pub(crate) parse: bool,
    pub(crate) run: bool,
    pub(crate) rank: bool,
    pub(crate) assoc: bool,
}

/// Whether `native` is a type Rust laid out, which a file the start reads writes in place.
///
/// # Safety
/// `native` must be null or a dyad from the store.
pub(crate) unsafe fn is_native(types: &Core, native: DyadPtr) -> bool {
    !native.is_null()
        && dyad::ty(native) == types.type_
        && meta::kind_of(native).is_some()
        && !meta::defined(native)
}

/// What `x = type ( … )` in a file the start reads writes into `native`, the node Rust made for
/// `x`, at its address, so everything built before sees it (›A dependency cycle among core
/// identities is broken with native versions first‹ [[R16]], ›`=` sits beside `:=`, and returns
/// nothing‹ [[R277]]): its body, and the slots it declares. First, the body is checked against
/// what Rust lays out, `type`'s fields and no other type's.
///
/// # Safety
/// `native` must be one [`is_native`] takes and `written.made` a record type a type body built.
pub(crate) unsafe fn write_in_place(
    types: &Core,
    native: DyadPtr,
    written: Written,
) -> Result<(), ParseError> {
    let made = written.made;
    let fields: Vec<(DyadPtr, DyadPtr)> = super::copy::fields(made).collect();
    if native == types.type_ {
        check_fields(types, &fields)?;
    } else if let Some(&(field, _)) = fields.first() {
        return Err(ParseError::NativeLaidOut(Box::new(Binding::spelling(field))));
    }
    if written.run {
        return Err(ParseError::NativeLaidOut(Box::new("run".into())));
    }
    // Its members are the ones its body declares from now on, the slots a read gave it before
    // left behind.
    meta::give_body(native, meta::body_of(made));
    if written.parse {
        meta::install_constructor(native, meta::constructor_of(made));
    }
    let rank = meta::parse_rank_of(if written.rank { made } else { native });
    let assoc = meta::assoc_of(if written.assoc { made } else { native });
    meta::keep_rank(native, rank, assoc);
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
            let width = super::read::record_extent(types, ty).0;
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

/// The type, gates included, that `ty`'s body declares its field `name` with; `None` as
/// [`field_binding`].
///
/// # Safety
/// `ty` must be a type node carrying a record.
pub(crate) unsafe fn declared_field(types: &Core, ty: DyadPtr, name: &str) -> Option<DyadPtr> {
    let field = Binding::read(field_binding(types, ty, name)?).dyad;
    super::hole::is_hole(types.unknown, field).then(|| super::hole::gated_type_in(field))
}

/// The place of the map that `t` holds in its field `name`, a [`meta::TypeField::Map`] at `at`:
/// a dereference of its address in `t`'s record. `None` before the start has read the line that
/// declares the field.
///
/// # Safety
/// `t` must carry a record; `at` must be the offset [`meta::type_field`] gave for `name`.
pub(crate) unsafe fn map_place(
    store: &mut crate::store::Store,
    types: &Core,
    t: DyadPtr,
    name: &str,
    at: usize,
) -> Result<Option<DyadPtr>, crate::run::RunError> {
    let Some(map) = declared_field(types, types.type_, name) else { return Ok(None) };
    let binding = field_binding(types, types.type_, name).unwrap_or(std::ptr::null_mut());
    let pointer = super::pointer::make_pointer_type(store, types, map)?;
    let address = store.alloc_head(pointer, dyad::head(t).add(at));
    let map = super::gate::under(map);
    Ok(Some(super::pointer::build_field_deref(store, types, address, map, 0, binding)))
}

/// The binding a line of `ty`'s body declares its field `name` with, its gates on it; `None`
/// where no line but a `static` one declares that name, or the body has no lines yet, as that of
/// a type the seed builds itself with no fields (›A type keeps its fields in its `body`, the scope
/// it was written with, in written order, and no list beside it …‹ [[R392]]).
///
/// # Safety
/// As [`declared_field`].
pub(crate) unsafe fn field_binding(types: &Core, ty: DyadPtr, name: &str) -> Option<DyadPtr> {
    let body = meta::body_of(ty);
    if body.is_null() {
        return None;
    }
    let lines = super::scope::exprs_of(body)?.iter().copied();
    lines
        .filter(|&line| dyad::ty(line) == types.declare_)
        .map(|line| super::declare::binding_of(line))
        .find(|&binding| {
            dyad::ty(binding) == types.binding_
                && !super::gate::name_has(types, binding, types.static_)
                && Binding::spelling(binding) == name
        })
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
