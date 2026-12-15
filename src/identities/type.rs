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
use crate::run::RunError;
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
    let none = super::array::build(store, types.array_, &[]);
    let extent = meta::Extent { size_bytes: 0, align: 1 };
    let (rank, assoc, parse) = (meta::prec::APPLY, crate::parse::Assoc::Left, types.derived_parse);
    let record = meta::record_layout(store, scope, none, none, extent, scope, rank, assoc, parse);
    store.alloc_head(types.type_, record)
}

/// The type the right side of `x = type ( … )` built for a type `x` Rust made, the bindings of its
/// body's `static` members, and which of the slots the body declares.
pub(crate) struct Written {
    pub(crate) made: DyadPtr,
    pub(crate) statics: Vec<DyadPtr>,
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
/// nothing‹ [[R277]]): its two lists, the fields the body declares and its `static` members, each
/// the node of its name, where `type` is written; the body itself; and the slots it declares.
/// First, the body is checked against what Rust lays out, `type`'s fields and no other type's.
///
/// # Safety
/// `native` must be one [`is_native`] takes and `written.made` a record type a type body built.
pub(crate) unsafe fn write_in_place(
    store: &mut Store,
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
    let dynamic: Vec<DyadPtr> = fields.iter().map(|&(binding, _)| binding).collect();
    for (name, entries) in [("static_fields", &written.statics), ("dynamic_fields", &dynamic)] {
        let (_, at) = meta::type_field(name).expect("a field every record starts with");
        let own = fields.iter().find(|&&(b, _)| Binding::spelling(b) == name).map(|&(_, t)| t);
        let Some(list_type) = own.or_else(|| declared_field(types, types.type_, name)) else {
            continue;
        };
        let list = list_of(store, types, super::gate::under(list_type), entries)
            .map_err(ParseError::Run)?
            .ok_or_else(|| ParseError::TypeListNotDyads(Box::new(name.into())))?;
        meta::put_type_field_word(native, at, list as u64);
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

/// The type, gates included, that the body which built `ty` declares its field `name` with, read
/// from `ty`'s `dynamic_fields`; `None` where `ty` holds no such list, as every type the seed
/// builds itself, or no field of that name (›A type keeps its fields as `dynamic_fields` and
/// `static_fields`, each a `vec dyad` in written order; no spelling keys them‹ [[R392]]).
///
/// # Safety
/// `ty` must be a type node carrying a record.
pub(crate) unsafe fn declared_field(types: &Core, ty: DyadPtr, name: &str) -> Option<DyadPtr> {
    declared_type(types, field_binding(types, ty, name)?)
}

/// The binding among `ty`'s `dynamic_fields` that declares its field `name`, its gates on it;
/// `None` where `ty` holds no such list or no field of that name.
///
/// # Safety
/// As [`declared_field`].
pub(crate) unsafe fn field_binding(types: &Core, ty: DyadPtr, name: &str) -> Option<DyadPtr> {
    declared_fields(types, ty)
        .find(|&entry| dyad::ty(entry) == types.binding_ && Binding::spelling(entry) == name)
}

/// The place of the field `name` among `ty`'s `dynamic_fields`, 0 for the first, or among its
/// record's fields where `ty` holds no such list, as [`write_in_place`] lists `type`'s own; `None`
/// where it has no field of that name.
///
/// # Safety
/// As [`declared_field`].
pub(crate) unsafe fn field_number(types: &Core, ty: DyadPtr, name: &str) -> Option<usize> {
    if fields_block(types, ty).is_none() {
        return super::copy::fields(ty).position(|(binding, _)| Binding::spelling(binding) == name);
    }
    declared_fields(types, ty)
        .position(|entry| dyad::ty(entry) == types.binding_ && Binding::spelling(entry) == name)
}

/// The entries of `ty`'s `dynamic_fields`, each read as the walk reaches it; none where `ty` holds
/// no such list.
///
/// # Safety
/// `ty` must be a type node carrying a record, and the walk must end before that list changes.
unsafe fn declared_fields(types: &Core, ty: DyadPtr) -> impl Iterator<Item = DyadPtr> {
    let (base, count) = fields_block(types, ty).unwrap_or((std::ptr::null(), 0));
    // SAFETY: the list's block holds `size` entries while the list is unchanged, as the caller
    // keeps it.
    (0..count).map(move |k| unsafe { base.add(k).read() })
}

/// Where `ty`'s `dynamic_fields` keeps its entries, and its `size`.
///
/// # Safety
/// `ty` must be a type node carrying a record.
unsafe fn fields_block(types: &Core, ty: DyadPtr) -> Option<(*const DyadPtr, usize)> {
    let (_, at) = meta::type_field("dynamic_fields")?;
    let list = meta::type_field_word(ty, at) as usize as DyadPtr;
    if list.is_null() {
        return None;
    }
    let at = list_slots(types, dyad::ty(list))?;
    let slots = dyad::value(list) as *const DyadPtr;
    let word = |k: usize| {
        let held = *slots.add(k);
        (!held.is_null()).then(|| (dyad::value(held) as *const u64).read_unaligned())
    };
    let (base, count) = (word(at.ptr)? as usize as *const DyadPtr, word(at.size)? as usize);
    (!base.is_null()).then_some((base, count))
}

/// The type, gates included, a binding among a type's `dynamic_fields` declares its field with;
/// `None` where it declares no field.
///
/// # Safety
/// `entry` must be a node from the store.
unsafe fn declared_type(types: &Core, entry: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(entry) != types.binding_ {
        return None;
    }
    let field = Binding::read(entry).dyad;
    super::hole::is_hole(types.unknown, field).then(|| super::hole::gated_type_in(field))
}

/// A new type a Logos `parse` stamps starts with an empty list in each field every record starts
/// with that the seed lays out as a node and `type`'s body declares a list of `dyad`, of the type
/// it declares, for the parse to `append` to; none where no file has written `type` yet (›A type
/// keeps its fields as `dynamic_fields` and `static_fields`, each a `vec dyad` in written order;
/// no spelling keys them‹ [[R392]]).
///
/// # Safety
/// `ty` must be a type node carrying a record.
pub(crate) unsafe fn give_empty_lists(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
) -> Result<(), RunError> {
    // `check_fields` refuses a `type` whose first fields are not the ones every record starts
    // with, so no later entry can match.
    let entries: Vec<DyadPtr> =
        declared_fields(types, types.type_).take(meta::TYPE_FIELDS.len()).collect();
    for entry in entries {
        let Some(declared) = declared_type(types, entry) else { continue };
        let Some((meta::TypeField::Node, at)) = meta::type_field(&Binding::spelling(entry)) else {
            continue;
        };
        if let Some(list) = list_of(store, types, super::gate::under(declared), &[])? {
            meta::put_type_field_word(ty, at, list as u64);
        }
    }
    Ok(())
}

/// The list type `type`'s body declares `static_fields` with; `None` where no file has written
/// `type` yet.
///
/// # Safety
/// `types.type_` must carry its record.
pub(crate) unsafe fn static_fields_type(types: &Core) -> Option<DyadPtr> {
    declared_field(types, types.type_, "static_fields").map(|t| super::gate::under(t))
}

/// Gives `ty` a `static_fields` of `list_type` holding `entries`, in their order.
///
/// # Safety
/// `ty` must be a type node carrying a record, `list_type` what [`static_fields_type`] gave and
/// `entries` nodes from the store.
pub(crate) unsafe fn give_static_fields(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
    list_type: DyadPtr,
    entries: &[DyadPtr],
) -> Result<(), RunError> {
    let (_, at) = meta::type_field("static_fields").expect("a field every record starts with");
    if let Some(list) = list_of(store, types, list_type, entries)? {
        meta::put_type_field_word(ty, at, list as u64);
    }
    Ok(())
}

/// Where a list of `dyad` as identities/vec.logos builds one keeps its `ptr`, `size` and
/// `capacity` among the fields of a list type, and the type of `ptr`.
struct ListSlots {
    ptr: usize,
    size: usize,
    capacity: usize,
    ptr_type: DyadPtr,
}

/// `list_type`'s `ListSlots`; `None` where it is no list of `dyad`.
///
/// # Safety
/// `list_type` must be a type node from the store.
unsafe fn list_slots(types: &Core, list_type: DyadPtr) -> Option<ListSlots> {
    if !meta::is_record_type(list_type) {
        return None;
    }
    let fields: Vec<(String, DyadPtr)> = super::copy::fields(list_type)
        .map(|(binding, ty)| (Binding::spelling(binding), ty))
        .collect();
    let slot = |name: &str| fields.iter().position(|(spelled, _)| spelled == name);
    let (ptr, size, capacity) = (slot("ptr")?, slot("size")?, slot("capacity")?);
    let ptr_type = fields[ptr].1;
    let addresses = meta::kind_of(ptr_type) == Some(super::numtype::ADDR_TAG)
        && super::numtype::pointee_of(ptr_type) == types.dyad_;
    let u64_ty = types.numtypes[super::numtype::NumType::U64 as usize];
    (addresses && fields[size].1 == u64_ty && fields[capacity].1 == u64_ty).then_some(ListSlots {
        ptr,
        size,
        capacity,
        ptr_type,
    })
}

/// A new value of `list_type`, a list of `dyad` as identities/vec.logos builds one, holding
/// `entries`: its `ptr` a block of their addresses, its `size` and `capacity` their count; `None`
/// where `list_type` is no such list (›A type keeps its fields as `dynamic_fields` and
/// `static_fields`, each a `vec dyad` in written order; no spelling keys them‹ [[R392]]).
///
/// # Safety
/// `list_type` must be a type node from the store, `entries` nodes from the store.
unsafe fn list_of(
    store: &mut Store,
    types: &Core,
    list_type: DyadPtr,
    entries: &[DyadPtr],
) -> Result<Option<DyadPtr>, RunError> {
    let Some(at) = list_slots(types, list_type) else {
        return Ok(None);
    };
    let block = super::drop_model::heap_alloc(std::mem::size_of_val(entries)) as *mut DyadPtr;
    if block.is_null() {
        return Err(RunError::OutOfMemory);
    }
    for (k, &entry) in entries.iter().enumerate() {
        block.add(k).write(entry);
    }
    let list = super::this::empty_node(store, list_type);
    let slots = dyad::value(list) as *mut DyadPtr;
    *slots.add(at.ptr) = store.alloc_blob(at.ptr_type, &(block as u64).to_ne_bytes());
    let u64_ty = types.numtypes[super::numtype::NumType::U64 as usize];
    for slot in [at.size, at.capacity] {
        *slots.add(slot) = store.alloc_blob(u64_ty, &(entries.len() as u64).to_ne_bytes());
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
