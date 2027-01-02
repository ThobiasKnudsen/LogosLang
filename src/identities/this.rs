// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The value a type's bodies work on: a parse's node, `tape[0]`, or a `free`'s or `static`
//! function's value, its unnamed first parameter, a `dyad ?` place holding the value's address:
//! a node's, or a plain record's bytes. A field read, `tape[0].f` or a bare `f`, reaches field
//! `f` of the value by its index: a node's slot holding the node the field
//! holds, or for a field of a number or pointer type the value that node yields; a plain
//! record's bytes at the field's offset. As `=`'s target, the write of the right side's
//! node, or of a node holding the value it yields. The owner type each read carries says
//! which. Only the per-run copy lowers.

use super::callable::{self, Callables};
use super::drop_model::{teardown_of_type, Teardown};
use super::numtype::NumType;
use super::place::{At, Placed};
use super::read::{carry_of, place_layout, Carry, Read};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;
use cranelift_codegen::ir::Value;

/// The handles: the slot read and the slot write, each with its run leaf.
#[derive(Debug, Clone, Copy)]
pub struct ThisIds {
    /// A field read: `[value, k, binding, fill, owner, op]`, yielding the node slot `k` holds;
    /// `binding` the field's, null for a read built at run, `fill` the mark below or null,
    /// `owner` the type whose value it is.
    pub slot: DyadPtr,
    pub slot_leaf: DyadPtr,
    /// A field write: `[value, k, v, owner, binding, op]`, storing `v`'s node into slot `k`.
    pub write: DyadPtr,
    pub write_leaf: DyadPtr,
    /// A read of a field typed by `build_field_read`: `[value, k, type, binding, fill, owner,
    /// op]`, the value it holds.
    pub load: DyadPtr,
    pub load_leaf: DyadPtr,
    /// The mark a field read carries when the type's own `parse` built it: the constructor's
    /// fill of its fresh node, which needs no `mut`.
    pub fill: DyadPtr,
    /// The mark one carries that a write goes through, into a part of the field's value.
    pub part: DyadPtr,
    /// A write there: `[value, k, v, type, owner, binding, op]`, a node of `type` holding v's
    /// value.
    pub store: DyadPtr,
    pub store_leaf: DyadPtr,
    /// `[template, op]`: a new node of the template's type holding its slots, made per run.
    pub copy: DyadPtr,
    pub copy_leaf: DyadPtr,
    /// `[type, places, op]`: a new value of `type` holding a run's field values, made per run.
    pub pack: DyadPtr,
    pub pack_leaf: DyadPtr,
    /// `[read, op, output_type]`: `.type` of a `dyad` field of the parse's own node, the type of
    /// the node it holds, read as a tape cell's is.
    pub field_type: DyadPtr,
    pub field_type_leaf: DyadPtr,
    /// `[read, op, output_type]`: `.gives` of such a field, the type the node it holds gives.
    pub field_gives: DyadPtr,
    pub field_gives_leaf: DyadPtr,
    /// A field of the node `tape[0]` holds once the parse stamped a type it got as it ran:
    /// `[cell, name, scope, op, output_type]`, the field looked up by its name then and read as
    /// the gate read lets the parse's `scope` read it, yielding the node it holds.
    pub named: DyadPtr,
    pub named_leaf: DyadPtr,
    /// A write there: `[cell, name, scope, v, op]`.
    pub named_write: DyadPtr,
    pub named_write_leaf: DyadPtr,
    /// `[place, op, output_type]`: the address of the record a place keeps behind its pointer,
    /// for a `static` function that writes it, a new block where the place holds none.
    pub block: DyadPtr,
    pub block_leaf: DyadPtr,
}

/// Neither has a spelling: `.` builds the read right of a parse's `tape[0]`, a bare field in a
/// `free` or `static` function builds it too, and `=` the write over it.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> ThisIds {
    let op = |cx: &mut Cx, roles: &[&str], fields: &[&str], run: crate::run::RunFn| {
        let record = meta::operand_record(
            cx,
            meta::TUPLE_TAG,
            meta::prec::INERT,
            crate::parse::Assoc::Left,
            roles,
            fields,
        );
        let id = cx.store.alloc_head(cx.type_, record);
        let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
        (id, leaf)
    };
    let (slot, slot_leaf) = op(
        cx,
        &["value", "k", "binding", "fill", "owner", "op", "output_type"],
        &["value"],
        run_slot,
    );
    cx.lower.insert(slot, lower_slot);
    let (write, write_leaf) =
        op(cx, &["value", "k", "v", "owner", "binding", "op"], &["value", "v"], run_write);
    let (load, load_leaf) = op(
        cx,
        &["value", "k", "type", "binding", "fill", "owner", "op", "output_type"],
        &["value"],
        run_load,
    );
    cx.lower.insert(load, lower_load);
    let mark = |cx: &mut Cx| {
        let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, &[]);
        cx.store.alloc_head(cx.type_, record)
    };
    let (fill, part) = (mark(cx), mark(cx));
    let (store, store_leaf) =
        op(cx, &["value", "k", "v", "type", "owner", "binding", "op"], &["value", "v"], run_store);
    cx.lower.insert(store, lower_store);
    let (copy, copy_leaf) = op(cx, &["this", "op", "output_type"], &["this"], run_copy);
    // SAFETY: `copy` carries the record `op` built.
    unsafe { meta::mark_own(copy) };
    cx.lower.insert(copy, lower_copy);
    let (pack, pack_leaf) =
        op(cx, &["type", "places", "op", "output_type"], &["type", "places"], run_pack);
    cx.lower.insert(pack, lower_pack);
    let (field_type, field_type_leaf) =
        op(cx, &["read", "op", "output_type"], &["read"], super::tape::run_line_type);
    let (field_gives, field_gives_leaf) =
        op(cx, &["read", "op", "output_type"], &["read"], super::tape::run_line_type);
    let (named, named_leaf) =
        op(cx, &["cell", "name", "scope", "op", "output_type"], &["cell", "name"], run_named);
    let (named_write, named_write_leaf) =
        op(cx, &["cell", "name", "scope", "v", "op"], &["cell", "name", "v"], run_named_write);
    let (block, block_leaf) = op(cx, &["place", "op", "output_type"], &["place"], run_block);
    cx.lower.insert(block, lower_block);
    // SAFETY: each carries the record `op` built above, whose roles name the role given.
    unsafe {
        meta::install_place_slot(slot, "value");
        meta::install_place_slot(write, "value");
        meta::install_place_slot(load, "value");
        meta::install_place_slot(store, "value");
        meta::install_place_slot(named, "cell");
        meta::install_place_slot(named_write, "cell");
        meta::install_place_slot(block, "place");
        meta::install_takes(write, &["v"]);
        meta::install_takes(store, &["v"]);
        meta::install_takes(named_write, &["v"]);
    }
    cx.placings.insert(slot, place_field);
    cx.placings.insert(load, place_field);
    cx.holdings.insert(slot, super::drop_model::read_holding);
    cx.holdings.insert(load, super::drop_model::read_holding);
    cx.placings.insert(named, place_named);
    cx.placings.insert(field_type, super::place::run_now);
    cx.placings.insert(field_gives, super::place::run_now);
    ThisIds {
        slot,
        slot_leaf,
        write,
        write_leaf,
        load,
        load_leaf,
        fill,
        part,
        store,
        store_leaf,
        copy,
        copy_leaf,
        pack,
        pack_leaf,
        field_type,
        field_type_leaf,
        field_gives,
        field_gives_leaf,
        named,
        named_leaf,
        named_write,
        named_write_leaf,
        block,
        block_leaf,
    }
}

fn node(
    store: &mut Store,
    op: DyadPtr,
    leaf: DyadPtr,
    operands: &[DyadPtr],
    output: DyadPtr,
) -> DyadPtr {
    let mut v = operands.to_vec();
    v.extend([leaf, output]);
    store.alloc_words(op, &v)
}

/// A write gives its line nothing, so its node has no output word.
fn act(store: &mut Store, op: DyadPtr, leaf: DyadPtr, operands: &[DyadPtr]) -> DyadPtr {
    let mut v = operands.to_vec();
    v.push(leaf);
    store.alloc_words(op, &v)
}

/// `k` is the field's index among the instance fields, as a `u64` literal; `owner` the type
/// whose value `this` is. The read gives the field's declared type, as the field read through
/// a name does; `@dyad` only for a field no type was declared for.
#[allow(clippy::too_many_arguments)]
fn build_slot(
    store: &mut Store,
    types: &Core,
    this: DyadPtr,
    k: DyadPtr,
    declared: DyadPtr,
    binding: DyadPtr,
    fill: DyadPtr,
    owner: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let output = if declared.is_null() { super::pointer::at_dyad(store, types)? } else { declared };
    let ops = [this, k, binding, fill, owner];
    Ok(node(store, types.this.slot, types.this.slot_leaf, &ops, output))
}

/// A type's own `parse` placing a call on its fresh node: each run of the call takes its own
/// instance, begun as the parse left the node.
///
/// # Safety
/// `template` must be a node from the store.
pub(crate) unsafe fn build_copy(store: &mut Store, types: &Core, template: DyadPtr) -> DyadPtr {
    node(store, types.this.copy, types.this.copy_leaf, &[template], dyad::ty(template))
}

/// A node of `ty` with each field at its default or null, then the words `run_body::TAIL_LEN`
/// counts; every word null for a type that Rust laid out.
///
/// # Safety
/// `ty` must be a type node from the store whose values are nodes.
pub(crate) unsafe fn empty_node(store: &mut Store, ty: DyadPtr) -> DyadPtr {
    if !meta::is_record_type(ty) {
        return store.alloc_words(ty, &vec![std::ptr::null_mut(); meta::node_words_of(ty)]);
    }
    let mut slots: Vec<DyadPtr> = super::array::items(meta::record_fields_of(ty))
        .iter()
        .map(|&field| super::hole::default_in(field))
        .collect();
    slots.resize(slots.len() + super::run_body::TAIL_LEN, std::ptr::null_mut());
    store.alloc_words(ty, &slots)
}

/// The new node `tape[0].type = T` makes of `ty`, for the parse to fill (›A type body describes
/// one level‹ [[R222]]): [`empty_node`] for a type whose values are nodes, a type with nothing in
/// it for `type`; `None` for any other type: stand-in for #626.
///
/// # Safety
/// `ty` must be null or a valid dyad from the store.
pub(crate) unsafe fn fresh_node(store: &mut Store, types: &Core, ty: DyadPtr) -> Option<DyadPtr> {
    if meta::is_record_type(ty) && !is_plain(ty) {
        return Some(empty_node(store, ty));
    }
    (ty == types.type_).then(|| super::type_mod::empty(store, types))
}

/// Whether a field of `ty` holds a node itself, a `type`, a `dyad` or text, as its value.
///
/// # Safety
/// `ty` must be null or a type node from the store.
unsafe fn holds_node(types: &Core, ty: DyadPtr) -> bool {
    matches!(place_layout(types, ty), Some((Read::Container(t), _)) if !meta::is_node_valued(t))
}

/// Whether a read of a field declared `declared` moves a whole value of that type: a number, a
/// pointer, a rational or a record, or a node a Logos `parse` built (DESIGN ›A value of a type
/// built by a Logos `parse` travels as a pointer‹); not a `?`, `type` or `dyad` field, whose read
/// is the node it holds.
///
/// # Safety
/// `declared` must be null or a type node from the store.
pub(crate) unsafe fn reads_whole(types: &Core, declared: DyadPtr) -> bool {
    !declared.is_null() && !holds_node(types, declared) && carry_of(types, declared).is_some()
}

/// A field read: a `load` when [`reads_whole`], so the read carries the declared type; else the
/// slot's node.
///
/// # Safety
/// `declared` must be null or a type node from the store.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_field_read(
    store: &mut Store,
    types: &Core,
    this: DyadPtr,
    k: DyadPtr,
    declared: DyadPtr,
    binding: DyadPtr,
    fill: DyadPtr,
    owner: DyadPtr,
) -> Result<DyadPtr, RunError> {
    if reads_whole(types, declared) {
        Ok(build_load(store, types, this, k, declared, binding, fill, owner))
    } else {
        build_slot(store, types, this, k, declared, binding, fill, owner)
    }
}

/// `ty` is the field's declared type.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_load(
    store: &mut Store,
    types: &Core,
    this: DyadPtr,
    k: DyadPtr,
    ty: DyadPtr,
    binding: DyadPtr,
    fill: DyadPtr,
    owner: DyadPtr,
) -> DyadPtr {
    node(store, types.this.load, types.this.load_leaf, &[this, k, ty, binding, fill, owner], ty)
}

/// Either field read.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn is_field_read(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.this.slot || dyad::ty(node) == types.this.load
}

/// The binding of the field a read reaches, null for a read built at run.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn field_binding_of(types: &Core, read: DyadPtr) -> DyadPtr {
    let ops = dyad::value(read) as *const DyadPtr;
    *ops.add(if dyad::ty(read) == types.this.slot { 2 } else { 3 })
}

/// The binding of the field a write reaches; `None` for any other node, and for a write to a field
/// found by its name at run.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn field_written(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let at = match dyad::ty(node) {
        ty if ty == types.this.write => 4,
        ty if ty == types.this.store => 5,
        _ => return None,
    };
    Some(*(dyad::value(node) as *const DyadPtr).add(at)).filter(|field| !field.is_null())
}

/// What a field read, or the block of a place, reaches into; `None` for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn reads_into(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (is_field_read(types, node) || dyad::ty(node) == types.this.block)
        .then(|| *(dyad::value(node) as *const DyadPtr))
}

/// Whether the type's own `parse` built the read.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn is_fill(types: &Core, read: DyadPtr) -> bool {
    let ops = dyad::value(read) as *const DyadPtr;
    *ops.add(if dyad::ty(read) == types.this.slot { 3 } else { 4 }) == types.this.fill
}

/// Makes `read`, where it is a field read, one that a write goes through into a part of the
/// field's value, so a field that still holds its default takes the default's value first
/// ([`load`]).
///
/// # Safety
/// `read` must be a reduced dyad from the store, built for this write alone.
pub(super) unsafe fn write_through(types: &Core, read: DyadPtr) {
    if dyad::ty(read) == types.this.load {
        let mark = (dyad::value(read) as *mut DyadPtr).add(4);
        if (*mark).is_null() {
            *mark = types.this.part;
        }
    }
}

/// Whether the read is of a line's side, which a parse fills naming no field's binding; its
/// operand is run as it stands, with no landing at run.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn is_line_side(types: &Core, read: DyadPtr) -> bool {
    is_fill(types, read) && field_binding_of(types, read).is_null()
}

/// Whether what `value` gives has a type known only when the parse runs: none, a node, or a
/// pointer to one.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn given_at_run(types: &Core, value: DyadPtr) -> bool {
    let given = super::read::output_type(types, value);
    given.is_null()
        || given == types.dyad_
        || matches!(place_layout(types, given), Some((Read::Pointer(p), _)) if p == types.dyad_)
}

/// The field's declared type, for a read of a number or pointer field.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn load_type(types: &Core, read: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(read) == types.this.load).then(|| *(dyad::value(read) as *const DyadPtr).add(2))
}

/// The type whose value the read reaches into.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn owner_of(types: &Core, read: DyadPtr) -> DyadPtr {
    let ops = dyad::value(read) as *const DyadPtr;
    *ops.add(if dyad::ty(read) == types.this.slot { 4 } else { 5 })
}

/// `.type` or `.gives` of `read`, a `dyad` field of the parse's own node.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn build_field_type(
    store: &mut Store,
    types: &Core,
    read: DyadPtr,
    which: super::tape::TypeRead,
) -> DyadPtr {
    let ids = &types.this;
    let (op, leaf) = match which {
        super::tape::TypeRead::Own => (ids.field_type, ids.field_type_leaf),
        super::tape::TypeRead::Gives => (ids.field_gives, ids.field_gives_leaf),
    };
    node(store, op, leaf, &[read], types.type_)
}

/// The field a read or a write of a field reaches, keyed as a check narrows a tape cell: the
/// value, the field's index, the whole field.
///
/// # Safety
/// `node` must be a node `is_field_read` accepts or a write `build_write` built.
pub(crate) unsafe fn field_key(
    types: &Core,
    node: DyadPtr,
) -> Option<(DyadPtr, i32, super::tape::Line)> {
    let ops = dyad::value(node) as *const DyadPtr;
    let k = types.through(*ops.add(1));
    let k = super::numtype::read_scalar(dyad::ty(k), dyad::value(k) as *const u8);
    Some((types.through(*ops), i32::try_from(k).ok()?, super::tape::Line::Cell))
}

/// What a place is as a field path (DESIGN ›`move` and `free` take a field path too‹).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FieldPath {
    /// No field: a name, a cell, a value.
    NoField,
    /// A field reached from a name through fields: the name's binding, then each field's
    /// binding, the name's first.
    From(DyadPtr, Vec<DyadPtr>),
    /// A field reached through a pointer, an element or a value no name holds.
    Unfollowed,
}

/// What `node` reads a field of, with the field's binding, null for a read built at run: a field
/// read or a record's `field` place; `None` for any other node, a binding's own field (`x.:f`)
/// included.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn field_step(types: &Core, node: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    if is_field_read(types, node) {
        Some((*(dyad::value(node) as *const DyadPtr), field_binding_of(types, node)))
    } else if dyad::ty(node) == types.field_ && types.binding_field_of(node).is_none() {
        Some(super::instance::field_parts(node))
    } else {
        None
    }
}

/// Whether `read` reaches its value through names alone: each field read or record field steps
/// to what it reads into, down to a name or the parameter holding the value a body is about, so
/// running `read` runs nothing but reads.
///
/// # Safety
/// `read` must be a reduced dyad from the store.
pub(crate) unsafe fn reached_by_name(types: &Core, read: DyadPtr) -> bool {
    let mut at = read;
    while !at.is_null() {
        match field_step(types, at) {
            Some((into, _)) => at = into,
            None => return at != read && dyad::ty(at) == types.binding_,
        }
    }
    false
}

/// The field path `node` is, read off the reads it is built of: each field read, record field
/// or field reached through its type's slots steps to the value it reads into, until a name,
/// the value `held` the parse read the name `root` as, or something else.
///
/// # Safety
/// `node` must be a reduced dyad from the store; `root` null or a binding dyad.
pub(crate) unsafe fn field_path(
    types: &Core,
    node: DyadPtr,
    root: DyadPtr,
    held: DyadPtr,
) -> FieldPath {
    let mut fields = Vec::new();
    let mut at = node;
    loop {
        if let Some(place) = super::slots::place_beneath(types, at) {
            fields.push(super::pointer::field_of(at));
            at = place;
        } else if let Some((into, field)) = field_step(types, at) {
            fields.push(field);
            at = into;
        } else {
            break;
        }
    }
    if dyad::ty(at) == types.deref_ && !super::pointer::field_of(at).is_null() {
        return FieldPath::Unfollowed;
    }
    if fields.is_empty() {
        return FieldPath::NoField;
    }
    if !root.is_null() && !at.is_null() && (at == held || at == types.through(root)) {
        at = root;
    }
    if at.is_null() || dyad::ty(at) != types.binding_ || fields.iter().any(|f| f.is_null()) {
        return FieldPath::Unfollowed;
    }
    fields.reverse();
    FieldPath::From(at, fields)
}

/// A field a parse fills keeps the node placing makes of the right side, landed in the field's
/// type unless that node's type is known only when the parse runs (›A field is filled at run, per
/// evaluation; its type decides how the operand is used‹ [[R193]]), so a value of a type the
/// field cannot hold is refused here. A line's side, which nothing lands at run, refuses such a
/// node, but a `dyad` side and a `:=` line's right side. Elsewhere a number or pointer field
/// takes the value the right side yields, molded to the field's type, a node-valued field the
/// node it yields, a field that holds a node the right side landed in its type, as a field of a
/// type known in the pass takes it (›A type known only when the program runs still works; what
/// needs it is parsed when its line runs‹ [[R377]]), and any other field the node placing makes
/// of it.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts; `value` a reduced dyad.
pub(crate) unsafe fn build_write(
    store: &mut Store,
    types: &Core,
    read: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    use crate::parse::ParseError;
    let ops = dyad::value(read) as *const DyadPtr;
    let (this, k, owner) = (*ops, *ops.add(1), owner_of(types, read));
    let binding = field_binding_of(types, read);
    let fill = is_fill(types, read);
    let line = is_line_side(types, read);
    let write = |store: &mut Store, value: DyadPtr| {
        let value = if fill { super::place::build_field(store, types, value)? } else { value };
        Ok(act(store, types.this.write, types.this.write_leaf, &[this, k, value, owner, binding]))
    };
    let known = load_type(types, read);
    let lands_in = match known {
        Some(ty) => meta::is_node_valued(ty).then_some(ty),
        None if line && owner != types.declare_ => {
            let ty = super::read::output_type(types, read);
            if ty != types.dyad_ && given_at_run(types, value) {
                return Err(ParseError::LineSideUnchecked);
            }
            (ty != types.dyad_).then_some(ty)
        }
        None if !fill => {
            let ty = super::read::output_type(types, read);
            holds_node(types, ty).then_some(ty)
        }
        None => None,
    };
    if let Some(ty) = lands_in {
        let mut value = super::land(store, types, value, ty)?;
        if ty == types.dyad_ && is_plain(owner) {
            value = super::dyad_place::build_in_field(store, types, value);
        }
        return write(store, value);
    }
    if let Some(ty) = known {
        // A `dyad` is read through at the field's type, as a landing reads it (›A `dyad ?`
        // place is transparent: a placeholder for a new node of any type‹ [[R293]]); a fill
        // places the node itself.
        let read = (!fill).then(|| super::dyad_place::read_through(store, types, value, ty, false));
        let value = read.flatten().unwrap_or(value);
        if !fill || !given_at_run(types, value) {
            let value = super::land(store, types, value, ty)?;
            if fill {
                return write(store, value);
            }
            let ops = [this, k, value, ty, owner, binding];
            return Ok(act(store, types.this.store, types.this.store_leaf, &ops));
        }
        if line {
            return Err(ParseError::LineSideUnchecked);
        }
    }
    super::read::value_type(types, value)?;
    let value = super::place::build_field(store, types, value)?;
    Ok(act(store, types.this.write, types.this.write_leaf, &[this, k, value, owner, binding]))
}

/// `tape[0].f` in a parse that stamps a type it gets as it runs: `f` is looked up among that
/// type's fields when the read runs, and a type without it is the error that says so (›`.` reads
/// the fields a value's type declares and `:type` its type, each with every mark seen through;
/// `.:` follows the graph one stored field at a time‹ [[R279]]), as is a field
/// the gate read does not let `scope`, where the read is written, reach. `declared` is the type
/// the stamped type declares `f` with, where the stamp names one whose body does; the read gives
/// a value of it where such a value is the node the run hands, and `@dyad` otherwise.
///
/// # Safety
/// `declared` must be null or a type node from the store.
pub(crate) unsafe fn build_named(
    store: &mut Store,
    types: &Core,
    cell: DyadPtr,
    name: &str,
    scope: DyadPtr,
    declared: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let name = super::string::build_text(store, types.string_, name.as_bytes());
    let output = match place_layout(types, declared) {
        Some((Read::Container(_), _)) => declared,
        _ => super::pointer::at_dyad(store, types)?,
    };
    Ok(node(store, types.this.named, types.this.named_leaf, &[cell, name, scope], output))
}

/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn is_named(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.this.named
}

/// The right side is placed when the write runs and lands in the field's type there, as
/// [`build_write`] lands it where the field is known (›A field is filled at run, per evaluation;
/// its type decides how the operand is used‹ [[R193]]).
///
/// # Safety
/// `read` must be a node [`is_named`] accepts; `value` a reduced dyad.
pub(crate) unsafe fn build_named_write(
    store: &mut Store,
    types: &Core,
    read: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    match super::read::value_type(types, value) {
        Ok(_) | Err(crate::parse::ParseError::ArmsDiffer) => {}
        Err(e) => return Err(e),
    }
    let ops = dyad::value(read) as *const DyadPtr;
    let value = super::place::build_field(store, types, value)?;
    let ops = [*ops, *ops.add(1), *ops.add(2), value];
    Ok(act(store, types.this.named_write, types.this.named_write_leaf, &ops))
}

/// The index among `ty`'s fields of the one spelled `name` and its binding, resolved in the
/// type's own scope as a parse's field is resolved where the type is known; a type with no
/// record of fields, such as `type`, has none.
///
/// # Safety
/// `ty` must be a valid dyad from the store.
unsafe fn field_named(rt: &Runtime, ty: DyadPtr, name: &str) -> Option<(usize, DyadPtr)> {
    if !meta::is_record_type(ty) {
        return None;
    }
    let mut scope = crate::parse::ScopeStack::new();
    scope.push(meta::record_scope_of(ty));
    let found = scope.resolve(rt.index()?, name).ok().filter(|r| r.matched == name.len())?;
    let fields = super::array::items(meta::record_fields_of(ty));
    Some((fields.iter().position(|&f| f == found.identity)?, found.binding))
}

/// Where a named read or write reaches the node the parse is building.
enum Named {
    /// The slot of a field of its type, with the field's index and declared type.
    Slot(*mut DyadPtr, usize, DyadPtr),
    /// A field of `type` in the record of a new type, the node `tape[0].type = type` made: the
    /// type, what the field holds and where it lies there.
    OfType(DyadPtr, meta::TypeField, usize),
}

/// The spelling a named read or write names its field by.
///
/// # Safety
/// As [`named_slot`].
unsafe fn field_name<'a>(ops: *const DyadPtr) -> &'a str {
    std::str::from_utf8(super::string::text(*ops.add(1))).unwrap_or("")
}

/// The field a named read or write reaches, with the field's declared type; only the node the
/// parse is building has its fields reached so.
///
/// # Safety
/// `ops` must be the operands of a node [`build_named`] or [`build_named_write`] built.
unsafe fn named_slot(rt: &mut Runtime, ops: *const DyadPtr) -> Result<Named, RunError> {
    let placed = rt.run(*ops)? as DyadPtr;
    let this = if placed.is_null() { placed } else { rt.through(placed) };
    if this.is_null() || rt.fresh_this() != Some(this) || rt.unstamped(this) {
        return Err(RunError::FieldBeforeStamp);
    }
    let ty = dyad::ty(this);
    let name = field_name(ops);
    if ty == rt.types().type_ {
        if let Some((holds, at)) = meta::type_field(name) {
            return Ok(Named::OfType(this, holds, at));
        }
    }
    let Some((k, binding)) = field_named(rt, ty, name) else {
        return Err(RunError::NoFieldNamed(Box::new(name.to_string())));
    };
    if !binding.is_null() && !super::gate::grants_read(rt.types(), binding, *ops.add(2)) {
        let e = crate::parse::ParseError::NotPub(Box::new(name.to_string()));
        return Err(RunError::Parse(Box::new(e)));
    }
    let field = super::array::items(meta::record_fields_of(ty))[k];
    Ok(Named::Slot((dyad::value(this) as *mut DyadPtr).add(k), k, super::hole::type_in(field)))
}

fn run_named(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a named read from `build_named`.
    unsafe {
        match named_slot(rt, dyad::value(node) as *const DyadPtr)? {
            Named::Slot(slot, k, _) => {
                let held = slot.read_unaligned();
                if held.is_null() {
                    return Err(RunError::UnfilledField(k));
                }
                Ok(held as i64)
            }
            Named::OfType(t, holds, at) => {
                let Some(word) = rt.type_word(t, at) else {
                    return Err(RunError::Parse(Box::new(meta::why_unbuilt(t))));
                };
                let types: *const Core = rt.types();
                Ok(match holds {
                    meta::TypeField::Map => {
                        let name = field_name(dyad::value(node) as *const DyadPtr);
                        let place = super::type_mod::map_place(rt.store(), &*types, t, name, at);
                        place?.unwrap_or((*types).unknown) as i64
                    }
                    meta::TypeField::U64 => {
                        let u64_ = (*types).numtypes[super::numtype::NumType::U64 as usize];
                        rt.store().alloc_blob(u64_, &word.to_ne_bytes()) as i64
                    }
                    meta::TypeField::Node if word == 0 => (*types).unknown as i64,
                    meta::TypeField::Node => word as i64,
                })
            }
        }
    }
}

fn run_named_write(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a named write from `build_named_write`, its value operand a place node.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let placed = rt.run(*ops.add(3))? as DyadPtr;
        let types: *const Core = rt.types();
        let land = |rt: &mut Runtime, declared: DyadPtr| {
            super::land(rt.store(), &*types, placed, declared)
                .map_err(|e| RunError::Parse(Box::new(e)))
        };
        match named_slot(rt, ops)? {
            Named::Slot(slot, k, declared) => {
                let value =
                    if reads_whole(&*types, declared) { land(rt, declared)? } else { placed };
                slot.write_unaligned(value);
                super::run_body::set_owns_values(node_of_slot(slot, k), false);
            }
            // Kept as written until the parse ends (`Parser::settle_type`).
            Named::OfType(_, meta::TypeField::U64, at) => {
                let u64_ = (*types).numtypes[super::numtype::NumType::U64 as usize];
                let value = land(rt, u64_)?;
                let written = rt.run(value)? as u64;
                if written > crate::store::ARENA_CAP as u64 {
                    let e = crate::parse::ParseError::LayoutTooFar;
                    return Err(RunError::Parse(Box::new(e)));
                }
                if let Some(fields) = rt.written_fields() {
                    if let Some(word) = fields.word(at) {
                        *word = Some(written);
                    }
                    if fields.align_bytes == Some(0) {
                        let e = crate::parse::ParseError::TypeAlignedAtZero;
                        return Err(RunError::Parse(Box::new(e)));
                    }
                }
            }
            Named::OfType(t, meta::TypeField::Node, at) if rt.write_type_node(t, at, placed) => {}
            Named::OfType(_, meta::TypeField::Node | meta::TypeField::Map, _) => {
                let name = field_name(ops).to_string();
                let e = crate::parse::ParseError::TypeFieldWritten(Box::new(name));
                return Err(RunError::Parse(Box::new(e)));
            }
        }
        Ok(0)
    }
}

/// Where field `k` of the value lies: a node's slot, or the bytes of a plain record, the one a
/// `static` function called through it writes (›A `static` function writes the value it is called
/// on, and respects `mut`‹ [[R239]]), with the field's declared type; each with the field's
/// index.
enum Field {
    Slot(*mut DyadPtr, usize),
    Bytes(*mut u8, DyadPtr, usize),
}

/// A plain record, laid out in bytes: neither a node a Logos `parse` builds nor one that runs.
///
/// # Safety
/// `owner` must be a type node from the store.
pub(crate) unsafe fn is_plain(owner: DyadPtr) -> bool {
    meta::is_record_type(owner)
        && meta::run_body_of(owner).is_null()
        && !meta::is_node_valued(owner)
}

/// A plain record kept in its place's own bytes: one whose type fills no `free`, a `{ … }`'s
/// value included. One whose type fills `free` lives behind a pointer of its own (›`free` and
/// `move` end a name; no drop flag‹ [[R60]]).
///
/// # Safety
/// `t` must be null or a type node from the store.
pub(crate) unsafe fn in_bytes(types: &Core, t: DyadPtr) -> bool {
    is_plain(t) && !matches!(teardown_of_type(types, t), Teardown::Behind(_))
}

/// # Safety
/// `ops` must be the operands of a field read or write, `owner` its owner type and `name` its
/// field's binding, null for one built at run.
unsafe fn field_of(
    rt: &mut Runtime,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<Field, RunError> {
    let this = receiver(rt, *ops, owner)?;
    field_at(rt, this, ops, owner, name)
}

/// Where a place of a record kept behind its pointer keeps the record's address, 0 while it holds
/// none (›`free` and `move` end a name; no drop flag‹ [[R60]]), with the record's type; `None` for
/// any other value `this` gives, and for a field that holds no value.
///
/// # Safety
/// `this` must be a reduced dyad from the store and `owner` a type node.
unsafe fn behind_place(
    rt: &mut Runtime,
    this: DyadPtr,
    owner: DyadPtr,
) -> Result<Option<(*mut usize, DyadPtr)>, RunError> {
    let this = rt.through(this);
    let Teardown::Behind(t) = teardown_of_type(rt.types(), owner) else {
        return Ok(None);
    };
    if super::read::place_of(rt.types(), this).is_none() {
        return Ok(None);
    }
    Ok(super::pointer::held_place_addr(rt, this)?.map(|slot| (slot.cast(), t)))
}

/// [`field_of`] for a write: a place of a record kept behind its pointer that holds none yet takes
/// a new block first, its other fields zero, so `a := mut bag ?` holds 0 until a write gives it a
/// value.
///
/// # Safety
/// As [`field_of`].
unsafe fn field_to_write(
    rt: &mut Runtime,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<Field, RunError> {
    let Some((slot, t)) = behind_place(rt, *ops, owner)? else {
        return field_of(rt, ops, owner, name);
    };
    if slot.read_unaligned() == 0 {
        let block = super::drop_model::new_behind(rt, t)?;
        slot.write_unaligned(block as usize);
    }
    field_at(rt, slot.read_unaligned() as DyadPtr, ops, owner, name)
}

/// [`field_of`], `None` where a place of a record kept behind its pointer holds none: a field of
/// a record that is not there holds nothing to free.
///
/// # Safety
/// As [`field_of`].
unsafe fn field_if_held(
    rt: &mut Runtime,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<Option<Field>, RunError> {
    let Some((slot, _)) = behind_place(rt, *ops, owner)? else {
        return field_of(rt, ops, owner, name).map(Some);
    };
    match slot.read_unaligned() {
        0 => Ok(None),
        this => field_at(rt, this as DyadPtr, ops, owner, name).map(Some),
    }
}

/// The value a field read or write of `owner` works on, what its first operand `this` gives: a
/// plain record's bytes by their address, as every whole read of a record hands them, so a record
/// that lies in a node's own bytes is read where it lies; any other value as it runs.
///
/// # Safety
/// `this` must be a reduced dyad from the store and `owner` a type node.
unsafe fn receiver(rt: &mut Runtime, this: DyadPtr, owner: DyadPtr) -> Result<DyadPtr, RunError> {
    if is_plain(owner) {
        return super::by_copy::record_addr(rt, this).map(<*mut u8>::cast);
    }
    Ok(rt.run(this)? as DyadPtr)
}

/// [`receiver`]'s compiled half.
///
/// # Safety
/// As [`receiver`].
unsafe fn lower_receiver(
    lw: &mut Lowerer,
    this: DyadPtr,
    owner: DyadPtr,
) -> Result<Value, CompileError> {
    if is_plain(owner) {
        return super::by_copy::lower_record_addr(lw, this);
    }
    lw.lower(this)
}

/// As [`field_of`], of the value `this` the read's first operand gave.
///
/// # Safety
/// As [`field_of`]; `this` is null or what the first operand yields.
unsafe fn field_at(
    rt: &mut Runtime,
    this: DyadPtr,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<Field, RunError> {
    if this.is_null() {
        return own_name(rt, ops, name);
    }
    if is_plain(owner) {
        let bytes = this as *mut u8;
        let k = rt.run(*ops.add(1))?;
        let (index, (field, offset)) = usize::try_from(k)
            .ok()
            .and_then(|k| Some((k, super::instance::field_offsets(owner).nth(k)?)))
            .ok_or(RunError::BadIndex(k))?;
        return Ok(Field::Bytes(bytes.add(offset), super::hole::type_in(field), index));
    }
    if rt.unstamped(this) {
        return Err(RunError::FieldBeforeStamp);
    }
    let slots = dyad::value(this) as *mut DyadPtr;
    let k = rt.run(*ops.add(1))?;
    if k < 0 {
        return Err(RunError::BadIndex(k));
    }
    Ok(Field::Slot(slots.add(k as usize), k as usize))
}

/// A field of no value: a bare call made in a `{ … }`'s own lines hands on none, being about the
/// scope it builds, whose field `name` is that name itself, where it lies (›`{ … }` outside text
/// is a scope kept as a value, read with `.`‹ [[R374]]). Any other field of no value is the
/// checked error.
///
/// # Safety
/// As [`field_of`].
unsafe fn own_name(
    rt: &mut Runtime,
    ops: *const DyadPtr,
    name: DyadPtr,
) -> Result<Field, RunError> {
    let place = rt.types().denoted(name).storage.ok_or(RunError::NoThis)?;
    let addr = rt.bytes_of(place).ok_or(RunError::NoActivation)?;
    let k = rt.run(*ops.add(1))?;
    let index = usize::try_from(k).map_err(|_| RunError::BadIndex(k))?;
    Ok(Field::Bytes(addr, place.ty, index))
}

/// Where the node a field a write reaches holds is kept: a node's slot, or the word a plain
/// record keeps for a field whose value is a node's address, a `type`, a `dyad` or a node a Logos
/// `parse` built, packed so at any offset; any other field of a plain record holds no node.
///
/// # Safety
/// As `field_of`.
unsafe fn slot_of(
    rt: &mut Runtime,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<(*mut DyadPtr, usize), RunError> {
    let field = field_to_write(rt, ops, owner, name)?;
    slot_in(rt, field)
}

/// As [`slot_of`], of the value `this` the read's first operand gave.
///
/// # Safety
/// As [`field_at`].
unsafe fn slot_at(
    rt: &mut Runtime,
    this: DyadPtr,
    ops: *const DyadPtr,
    owner: DyadPtr,
    name: DyadPtr,
) -> Result<(*mut DyadPtr, usize), RunError> {
    let field = field_at(rt, this, ops, owner, name)?;
    slot_in(rt, field)
}

/// # Safety
/// `field` must lie in a live value.
unsafe fn slot_in(rt: &Runtime, field: Field) -> Result<(*mut DyadPtr, usize), RunError> {
    match field {
        Field::Slot(slot, k) => Ok((slot, k)),
        Field::Bytes(addr, ty, k)
            if matches!(place_layout(rt.types(), ty), Some((Read::Container(_), _))) =>
        {
            Ok((addr.cast(), k))
        }
        Field::Bytes(..) => Err(RunError::NoThis),
    }
}

/// Where the value a node's slot holds for a field of type `ty` lies: the slot, where a value of
/// `ty` is a node's address, else the bytes of the node of `ty` it holds. `None` where it holds no
/// value: it is unwritten, or keeps the operand a parse put there, a node of another type (›A field
/// is filled at run, per evaluation; its type decides how the operand is used‹ [[R193]]).
///
/// # Safety
/// `slot` must be a field slot of a live node, `ty` the field's declared type.
pub(crate) unsafe fn value_in(types: &Core, slot: *mut DyadPtr, ty: DyadPtr) -> Option<*mut u8> {
    let under = super::read::type_under(types, ty)?;
    let by_address = matches!(place_layout(types, under), Some((Read::Container(_), _)));
    if by_address && !meta::is_node_valued(under) {
        return Some(slot.cast());
    }
    let held = slot.read_unaligned();
    if held.is_null() {
        return None;
    }
    let held_ty = dyad::ty(held);
    if held_ty != ty && super::read::type_under(types, held_ty) != Some(under) {
        return None;
    }
    Some(if by_address { slot.cast() } else { dyad::value(held) })
}

/// A node of `ty` holding the value `taken`, as [`super::assign::take`] gives it for `carry`: what
/// a slot holds for a field whose value is no node's address.
///
/// # Safety
/// `ty` must be a type node from the store whose values move as `carry`, `taken` one of them.
unsafe fn holding(store: &mut Store, ty: DyadPtr, carry: Carry, taken: i64) -> DyadPtr {
    match carry {
        Carry::Word(_) => store.alloc_blob(ty, &taken.to_ne_bytes()[..carry.width()]),
        Carry::Bytes(width) => {
            store.alloc_blob(ty, std::slice::from_raw_parts(taken as usize as *const u8, width))
        }
    }
}

/// The node whose field `k` lies in `slot`.
///
/// # Safety
/// `slot` must be slot `k` of a live node.
unsafe fn node_of_slot(slot: *mut DyadPtr, k: usize) -> DyadPtr {
    dyad::of_value(slot.sub(k).cast())
}

/// Whether a write of a field of `ty` writes the node its slot holds: a value that moves as bytes
/// or has an end is held by a node no other slot holds. A number's or a plain pointer's node may
/// be a copy's too, so its write makes a new one: stand-in for #1275.
///
/// # Safety
/// `ty` must be a type node from the store whose values move as `carry`.
unsafe fn written_in_place(types: &Core, ty: DyadPtr, carry: Carry) -> bool {
    matches!(carry, Carry::Bytes(_)) || teardown_of_type(types, ty) != Teardown::Nothing
}

/// Gives each slot of `node` whose field is [`written_in_place`] a node of its own, where it
/// holds a value another node may hold too: a default, an operand a parse put there, or what the
/// node was copied with.
///
/// # Safety
/// `node` must be a node of a type a Logos `parse` or `run` builds, with [`empty_node`]'s words,
/// each slot null or holding what [`value_in`] asks for: a node, or the address that is the value.
pub(crate) unsafe fn own_values(store: &mut Store, types: &Core, node: DyadPtr) {
    if super::run_body::owns_values(node) {
        return;
    }
    let slots = dyad::value(node) as *mut DyadPtr;
    for (k, (_, ty)) in super::copy::fields(dyad::ty(node)).enumerate() {
        let slot = slots.add(k);
        let Some(carry) = carry_of(types, ty).filter(|&c| written_in_place(types, ty, c)) else {
            continue;
        };
        if let Some(at) = value_in(types, slot, ty).filter(|&at| at != slot.cast()) {
            *slot = store.alloc_blob(ty, std::slice::from_raw_parts(at, carry.width()));
        }
    }
    super::run_body::set_owns_values(node, true);
}

/// Where the field `read` reaches lies: in a plain record's bytes, or where [`value_in`] finds the
/// value a node's slot holds, the slot itself where it holds none.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn field_addr(rt: &mut Runtime, read: DyadPtr) -> Result<*mut u8, RunError> {
    let (owner, name) = (owner_of(rt.types(), read), field_binding_of(rt.types(), read));
    Ok(match field_of(rt, dyad::value(read) as *const DyadPtr, owner, name)? {
        Field::Slot(slot, _) => {
            let ty = super::read::output_type(rt.types(), read);
            value_in(rt.types(), slot, ty).unwrap_or(slot.cast())
        }
        Field::Bytes(bytes, ..) => bytes,
    })
}

/// [`field_addr`], `None` where the field holds no value or lies in a record that is not there.
///
/// # Safety
/// As [`field_addr`].
pub(crate) unsafe fn held_field_addr(
    rt: &mut Runtime,
    read: DyadPtr,
) -> Result<Option<*mut u8>, RunError> {
    let (owner, name) = (owner_of(rt.types(), read), field_binding_of(rt.types(), read));
    Ok(match field_if_held(rt, dyad::value(read) as *const DyadPtr, owner, name)? {
        None => None,
        Some(Field::Bytes(bytes, ..)) => Some(bytes),
        Some(Field::Slot(slot, _)) => {
            value_in(rt.types(), slot, super::read::output_type(rt.types(), read))
        }
    })
}

/// Placed, a field of the parse's own node that its `parse` filled is the node the field holds
/// (›A tape read checked against a number type reads as that number‹ [[R229]]), landed in the
/// field's type inside the right side; a field of what one of the parse's own names holds is read
/// as it is placed, and one of what another name holds is kept. No line ends a value the placed
/// node makes, so a field read in one that the parse's own line ends is read as it is placed; any
/// other field is placed by what it is read in.
///
/// # Safety
/// `read` must be a reduced node `is_field_read` accepts.
unsafe fn place_field(rt: &mut Runtime, read: DyadPtr, at: At) -> Result<Placed, RunError> {
    if !is_fill(rt.types(), read) {
        if reached_by_name(rt.types(), read) {
            return if super::place::reads_running(rt, read) {
                super::place::run_now(rt, read, at)
            } else {
                Ok(Placed::Kept)
            };
        }
        return if super::place::makes_for_line(rt, *(dyad::value(read) as *const DyadPtr)) {
            super::place::run_whole(rt, read, at)
        } else {
            super::place::by_operands(rt, read, at)
        };
    }
    Ok(Placed::new(move |rt| {
        let held = held(rt, read)?;
        match load_type(rt.types(), read) {
            Some(ty) if !at.is_whole() => super::place::land(rt, held, ty),
            _ => Ok(held),
        }
    }))
}

/// Placed, a field looked up by its name when it runs is the node it holds.
///
/// # Safety
/// `node` must be a reduced node [`is_named`] accepts.
unsafe fn place_named(_: &mut Runtime, node: DyadPtr, _: At) -> Result<Placed, RunError> {
    Ok(Placed::new(move |rt| Ok(rt.run(node)? as DyadPtr)))
}

/// The node the field a read reaches holds; an unfilled one is the checked error.
///
/// # Safety
/// `read` must be a node `is_field_read` accepts.
pub(crate) unsafe fn held(rt: &mut Runtime, read: DyadPtr) -> Result<DyadPtr, RunError> {
    let owner = owner_of(rt.types(), read);
    let this = receiver(rt, *(dyad::value(read) as *const DyadPtr), owner)?;
    held_at(rt, read, this)
}

/// As [`held`], of the value `this` the read's first operand gave.
///
/// # Safety
/// As [`held`]; `this` is null or what the read's first operand yields.
unsafe fn held_at(rt: &mut Runtime, read: DyadPtr, this: DyadPtr) -> Result<DyadPtr, RunError> {
    let (owner, name) = (owner_of(rt.types(), read), field_binding_of(rt.types(), read));
    let (slot, k) = slot_at(rt, this, dyad::value(read) as *const DyadPtr, owner, name)?;
    let held = slot.read_unaligned();
    if held.is_null() {
        return Err(RunError::UnfilledField(k));
    }
    Ok(held)
}

fn run_slot(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a slot node from the store; its value holds a node with a slot per field.
    unsafe { Ok(held(rt, node)? as i64) }
}

/// The receiver is read in the compiled frame and the node by [`held_at`], as [`lower_load`]
/// reads a value.
fn lower_slot(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a slot node from `build_slot`, its receiver its first operand.
    unsafe {
        let owner = owner_of(lw.types(), node);
        let this = lower_receiver(lw, *(dyad::value(node) as *const DyadPtr), owner)?;
        let read = lw.node_addr(node);
        lw.call_seed(compiled_slot as *const () as usize, &[read, this])
    }
}

/// # Safety
/// Called only by compiled code, with its context, a slot node `lower_slot` baked and the
/// value its first operand gave there.
unsafe extern "C" fn compiled_slot(ctx: *mut crate::run::Context, read: DyadPtr, this: i64) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        held_at(rt, read, this as usize as DyadPtr).map(|n| n as i64)
    })
}

fn run_load(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a load node from `build_load`, its receiver its first operand.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let this = receiver(rt, *ops, *ops.add(5))?;
        load(rt, node, this)
    }
}

/// The value the field holds, as a whole read of a place of its type hands it over: read from a
/// plain record's bytes, or yielded by the node a slot holds; an unfilled slot is the checked
/// error. A number field of the parse's own node has a value only where it holds a constant, and
/// a plain number a number field holds reads as that number type, exactly (›A tape read checked
/// against a number type reads as that number‹ [[R229]]).
///
/// # Safety
/// `node` must be a load node from `build_load`; `this` what its first operand yields. The node
/// a slot holds is one this file or a constructor stored; a record's bytes are its layout's.
unsafe fn load(rt: &mut Runtime, node: DyadPtr, this: DyadPtr) -> Result<i64, RunError> {
    let ops = dyad::value(node) as *const DyadPtr;
    let ty = *ops.add(2);
    let carry = carry_of(rt.types(), ty).ok_or(RunError::NoLayout(ty))?;
    match field_at(rt, this, ops, *ops.add(5), *ops.add(3))? {
        Field::Bytes(addr, ..) => Ok(super::assign::load(carry, addr)),
        Field::Slot(slot, k) => {
            // The field's default, where the slot still holds it, runs for this read.
            let given = rt.while_running(std::ptr::null_mut(), node, |rt| {
                read_slot(rt, slot, k, ty, carry, is_fill(rt.types(), node))
            })?;
            let in_part = *ops.add(4) == rt.types().this.part && matches!(carry, Carry::Bytes(_));
            if !in_part || *slot != default_of(dyad::ty(node_of_slot(slot, k)), k) {
                return Ok(given);
            }
            *slot = holding(rt.store(), ty, carry, given);
            Ok(dyad::value(*slot) as i64)
        }
    }
}

/// The default the field `k` of `t` declares, null for none.
///
/// # Safety
/// `t` must be a record type from the store with more than `k` fields.
unsafe fn default_of(t: DyadPtr, k: usize) -> DyadPtr {
    super::hole::default_in(super::array::items(meta::record_fields_of(t))[k])
}

/// What the field `k` of `this` gives, of type `ty`, `this` a value of a record that is no plain
/// one: its node, one slot per field (›A value of a type built by a Logos `parse` travels as a
/// pointer‹ [[R225]]).
///
/// # Safety
/// `this` must be such a node, holding at least `k + 1` slots.
pub(crate) unsafe fn slot_value(
    rt: &mut Runtime,
    this: DyadPtr,
    k: usize,
    ty: DyadPtr,
) -> Result<i64, RunError> {
    let carry = carry_of(rt.types(), ty).ok_or(RunError::NoLayout(ty))?;
    read_slot(rt, (dyad::value(this) as *mut DyadPtr).add(k), k, ty, carry, false)
}

/// What the field node in `slot`, the `k`th, of type `ty`, gives; `fill` for a read a fill makes.
///
/// # Safety
/// `slot` must be a field slot of a node, holding null or a node this file or a constructor
/// stored.
unsafe fn read_slot(
    rt: &mut Runtime,
    slot: *mut DyadPtr,
    k: usize,
    ty: DyadPtr,
    carry: Carry,
    fill: bool,
) -> Result<i64, RunError> {
    if (*slot).is_null() {
        return Err(RunError::UnfilledField(k));
    }
    if super::numtype::is_scalar_type(ty)
        && (fill || super::read::output_type(rt.types(), *slot) == rt.types().rational)
    {
        return super::tape::constant_value(rt.types(), *slot, ty);
    }
    super::assign::take(rt, carry, *slot)
}

/// The receiver is read in the compiled frame and the field by [`load`], so both tiers read a
/// field one way.
fn lower_load(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a load node from `build_load`, `[this, k, type, binding, fill, owner]`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let ty = *ops.add(2);
        // A rational or a record travels as the address of its bytes.
        let nt = match carry_of(lw.types(), ty) {
            Some(Carry::Word(nt)) => Some(nt),
            Some(Carry::Bytes(_)) => None,
            None => return Err(CompileError::NotLowerable(node)),
        };
        let this = lower_receiver(lw, *ops, *ops.add(5))?;
        let read = lw.node_addr(node);
        let bits = lw.call_seed(compiled_load as *const () as usize, &[read, this])?;
        Ok(match nt {
            Some(nt) => lw.narrow(bits, nt),
            None => bits,
        })
    }
}

/// # Safety
/// Called only by compiled code, with its context, a load node `lower_load` baked and the
/// value its first operand gave there.
unsafe extern "C" fn compiled_load(ctx: *mut crate::run::Context, read: DyadPtr, this: i64) -> i64 {
    crate::run::interpret_step(ctx, |rt| load(rt, read, this as usize as DyadPtr))
}

/// Into a plain record's bytes, the value itself, and into the node a slot holds for its value, so
/// an address of it stays valid (›Writing a value writes in place; the dyad keeps its address‹
/// [[R99]]); into a slot that holds no value, or one [`written_in_place`] leaves out, a new node of
/// the field's type holding it, the way a literal holds its own. The right side runs before the
/// field is reached (›`=` sits beside `:=`, and returns nothing‹ [[R277]]), so one that replaces
/// the node a `dyad` the path goes through holds is written into the node held then.
fn run_store(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `run_load`; the type operand is a type node a whole value of which moves.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (value, ty, owner) = (*ops.add(2), *ops.add(3), *ops.add(4));
        let carry = carry_of(rt.types(), ty).ok_or(RunError::NoLayout(ty))?;
        super::drop_model::store_over(rt, carry, value, |rt, taken| {
            match field_to_write(rt, ops, owner, *ops.add(5))? {
                Field::Bytes(addr, ..) => super::assign::put(carry, addr, taken),
                Field::Slot(slot, k) => {
                    let types: *const Core = rt.types();
                    let held = if written_in_place(&*types, ty, carry) {
                        own_values(rt.store(), &*types, node_of_slot(slot, k));
                        value_in(&*types, slot, ty)
                    } else {
                        None
                    };
                    match held {
                        Some(at) => super::assign::put(carry, at, taken),
                        None => *slot = holding(rt.store(), ty, carry, taken),
                    }
                }
            }
            Ok(0)
        })
    }
}

/// The right side runs first, then the field is reached in a plain record's bytes as
/// [`run_store`] reaches it: a name of the frame holding no record behind its pointer takes a new
/// block first. A field of a node, or of a record behind a place no frame holds, keeps the
/// function interpreted.
fn lower_store(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a store node from `build_write`, `[this, k, value, type, owner, binding]`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (this, value, ty) = (*ops, *ops.add(2), *ops.add(3));
        let (owner, binding) = (*ops.add(4), *ops.add(5));
        if binding.is_null() || !is_plain(owner) {
            return Err(CompileError::NotLowerable(node));
        }
        let carry = carry_of(lw.types(), ty).ok_or(CompileError::NotLowerable(node))?;
        super::drop_model::lower_store_over(lw, carry, value, |lw, taken| {
            let base = match teardown_of_type(lw.types(), owner) {
                Teardown::Behind(t) => {
                    let slot = lower_held_slot(lw, this)?;
                    let t = lw.node_addr(t);
                    lw.call_seed(compiled_held_block as *const () as usize, &[slot, t])?
                }
                _ => lower_receiver(lw, this, owner)?,
            };
            let offset = super::instance::field_byte(binding) as i64;
            super::assign::lower_put(lw, carry, base, offset, taken);
            Ok(lw.const_i32(0))
        })
    }
}

/// The receiver of a `static` function that writes it, `place` a name of a record kept behind its
/// pointer: the function writes the record's fields, so a place that holds none takes a new block
/// first, as a field write into it does.
///
/// # Safety
/// `place` must be a reduced dyad from the store, a place [`receives_block`] accepts.
pub(crate) unsafe fn build_block(store: &mut Store, types: &Core, place: DyadPtr) -> DyadPtr {
    let output = super::read::output_type(types, place);
    node(store, types.this.block, types.this.block_leaf, &[place], output)
}

/// Whether `place` is a name, field or cell of a record kept behind its pointer, which a `static`
/// function writing it reaches through [`build_block`].
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn receives_block(types: &Core, place: DyadPtr) -> bool {
    let place = types.through(place);
    let ty = super::read::output_type(types, place);
    matches!(teardown_of_type(types, ty), Teardown::Behind(_))
        && super::read::place_of(types, place).is_some()
}

fn run_block(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a block node from `build_block`.
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr);
        let owner = super::read::output_type(rt.types(), place);
        let (slot, t) = behind_place(rt, place, owner)?.ok_or(RunError::NoThis)?;
        if slot.read_unaligned() == 0 {
            let block = super::drop_model::new_behind(rt, t)?;
            slot.write_unaligned(block as usize);
        }
        Ok(slot.read_unaligned() as i64)
    }
}

/// The place is reached as [`lower_held_slot`] reaches it.
fn lower_block(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a block node from `build_block`.
    unsafe {
        let place = *(dyad::value(node) as *const DyadPtr);
        let ty = super::read::output_type(lw.types(), place);
        let Teardown::Behind(t) = teardown_of_type(lw.types(), ty) else {
            return Err(CompileError::NotLowerable(node));
        };
        let slot = lower_held_slot(lw, place)?;
        let t = lw.node_addr(t);
        lw.call_seed(compiled_held_block as *const () as usize, &[slot, t])
    }
}

/// Where `place` keeps the word it holds, compiled, 0 where it is a field of a record behind its
/// pointer that is not there: a name of the frame, a cell, or a field of a plain record reached
/// through the place that keeps it. Any other place keeps the function interpreted.
///
/// # Safety
/// `place` must be a reduced dyad from the store.
pub(crate) unsafe fn lower_held_slot(
    lw: &mut Lowerer,
    place: DyadPtr,
) -> Result<Value, CompileError> {
    let place = lw.through(place);
    if lw.types().is_storage(place) {
        return lw.place_addr(place);
    }
    if is_field_read(lw.types(), place) {
        let this = *(dyad::value(place) as *const DyadPtr);
        let (binding, owner) = (field_binding_of(lw.types(), place), owner_of(lw.types(), place));
        if !binding.is_null() && is_plain(owner) {
            let offset = super::instance::field_byte(binding) as i64;
            if in_bytes(lw.types(), owner) {
                let base = lower_receiver(lw, this, owner)?;
                return Ok(lw.offset_addr(base, offset));
            }
            let outer = lower_held_slot(lw, this)?;
            let offset = lw.const_i64(offset);
            return lw.call_seed(compiled_field_slot as *const () as usize, &[outer, offset]);
        }
    }
    if dyad::ty(place) == lw.types().deref_ {
        return super::pointer::lower_at_place(
            lw,
            place,
            NumType::U64.cranelift_type(),
            |_, slot| Ok(slot),
        );
    }
    Err(CompileError::NotLowerable(place))
}

/// # Safety
/// Called only by compiled code, with `outer` 0 or the address of a place holding a record behind
/// its pointer or 0, and `offset` a field's offset in that record.
unsafe extern "C" fn compiled_field_slot(
    _ctx: *mut crate::run::Context,
    outer: *const usize,
    offset: i64,
) -> i64 {
    if outer.is_null() {
        return 0;
    }
    match outer.read_unaligned() {
        0 => 0,
        block => block as i64 + offset,
    }
}

/// `slot` 0, a field of a record that is not there, is the fault a read through that record gives.
///
/// # Safety
/// Called only by compiled code, with its context, 0 or the address of a place holding a record of
/// `t` behind its pointer or 0, and `t` a type [`teardown_of_type`] answers [`Teardown::Behind`].
unsafe extern "C" fn compiled_held_block(
    ctx: *mut crate::run::Context,
    slot: *mut usize,
    t: DyadPtr,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        if slot.is_null() {
            return Err(RunError::NullPointer);
        }
        // SAFETY: the caller's contract.
        unsafe {
            if slot.read_unaligned() == 0 {
                let block = super::drop_model::new_behind(rt, t)?;
                slot.write_unaligned(block as usize);
            }
            Ok(slot.read_unaligned() as i64)
        }
    })
}

/// The value written is the right side's node, the operand as graph, never a number read out of
/// it, run before the field is reached, as [`run_store`] runs it. A write naming no field's
/// binding is of a line's side, and the parse running notes the line.
fn run_write(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `run_slot`; the value operand is a reduced dyad.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (owner, binding) = (*ops.add(3), *ops.add(4));
        let carry = Carry::Word(NumType::U64);
        super::drop_model::store_over(rt, carry, *ops.add(2), |rt, taken| {
            let value = taken as DyadPtr;
            // [`build_write`] gave a plain record's field its node; any other owner is itself
            // graph.
            let value = if is_plain(owner) {
                value
            } else {
                super::dyad_place::keep(rt, value, super::dyad_place::GivenBy::Place)?
            };
            let (slot, k) = if binding.is_null() {
                let line = receiver(rt, *ops, owner)?;
                rt.note_line_written(line);
                slot_at(rt, line, ops, owner, binding)?
            } else {
                slot_of(rt, ops, owner, binding)?
            };
            let types = rt.types();
            let kept = if owner == types.declare_ {
                super::declare::rewrite(rt.store(), types, slot, k, value)?
            } else {
                value
            };
            slot.write_unaligned(kept);
            Ok(0)
        })
    }
}

fn run_copy(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a copy node from `build_copy`.
    unsafe { Ok(copy_of(rt.store(), *(dyad::value(node) as *const DyadPtr)) as i64) }
}

/// The template is baked; the new node is the store's, so the step calls back into the seed.
fn lower_copy(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a copy node from `build_copy`.
    let template = unsafe { *(dyad::value(node) as *const DyadPtr) };
    let template = lw.node_addr(template);
    lw.call_seed(compiled_copy as *const () as usize, &[template])
}

/// # Safety
/// Called only by compiled code, with its context and a template `build_copy` was handed.
unsafe extern "C" fn compiled_copy(ctx: *mut crate::run::Context, template: DyadPtr) -> i64 {
    copy_of((*crate::run::runtime_of(ctx)).store(), template) as i64
}

/// The slots are copied, never the nodes they hold: a field write replaces its slot, or gives the
/// copy nodes of its own first ([`own_values`]).
///
/// # Safety
/// `template` must be a node `run_logos_ctor` minted, `[field…]` and the words
/// `run_body::TAIL_LEN` counts.
pub(crate) unsafe fn copy_of(store: &mut Store, template: DyadPtr) -> DyadPtr {
    let ty = dyad::ty(template);
    let n = super::array::items(meta::record_fields_of(ty)).len() + super::run_body::TAIL_LEN;
    let slots = std::slice::from_raw_parts(dyad::value(template) as *const DyadPtr, n).to_vec();
    store.alloc_words(ty, &slots)
}

/// The value a `run` hands on when it calls a `static` function bare: a new value of `ty` whose
/// fields are the run's own, `places` its parameters in field order (›A bare call of a `static`
/// function works on the value the calling body is about‹ [[R238]]). The
/// node itself would not do: its fields hold the operands as written, which the run evaluates.
pub(crate) fn build_pack(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
    places: &[DyadPtr],
) -> DyadPtr {
    let places = super::array::build(store, types.array_, places);
    node(store, types.this.pack, types.this.pack_leaf, &[ty, places], ty)
}

/// A value a run hands over as itself or as its bytes' address is held as a node of its type, as
/// a field write stores it; one that is a node's address is what the slot holds.
///
/// # Safety
/// `ty` must be a record type from the store; `places` its run's parameters in field order,
/// `bits` their values.
unsafe fn pack_of(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
    places: &[DyadPtr],
    bits: &[i64],
) -> DyadPtr {
    let mut slots: Vec<DyadPtr> = places
        .iter()
        .zip(bits)
        .map(|(&place, &b)| {
            let pty = types.type_of(place);
            if pty.is_null() || matches!(place_layout(types, pty), Some((Read::Container(_), _))) {
                return b as DyadPtr;
            }
            match carry_of(types, pty) {
                Some(carry) => holding(store, pty, carry, b),
                None => b as DyadPtr,
            }
        })
        .collect();
    slots.resize(slots.len() + super::run_body::TAIL_LEN, std::ptr::null_mut());
    store.alloc_words(ty, &slots)
}

fn run_pack(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a pack node from `build_pack`, `[type, places, op]`.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (ty, places) = (*ops, super::array::items(*ops.add(1)));
        let bits = places.iter().map(|&p| rt.run(p)).collect::<Result<Vec<_>, _>>()?;
        let types: *const Core = rt.types();
        Ok(pack_of(rt.store(), &*types, ty, places, &bits) as i64)
    }
}

/// Each place is read at its own width and travels widened, as an argument does.
fn lower_pack(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    use cranelift_codegen::ir::types;
    // SAFETY: `node` is a pack node from `build_pack`; its places are the run's frame places.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let (ty, arr) = (*ops, *ops.add(1));
        let mut values = Vec::new();
        for &place in super::array::items(arr) {
            let pty = lw.types().type_of(place);
            values.push(if super::numtype::is_scalar_type(pty) {
                let nt = super::numtype::of_type_node(pty);
                let v = lw.read_place(place, nt.cranelift_type())?;
                lw.widen(v, nt)
            } else {
                lw.read_place(place, types::I64)?
            });
        }
        let argv = lw.spill(&values);
        let (ty, arr) = (lw.node_addr(ty), lw.node_addr(arr));
        lw.call_seed(compiled_pack as *const () as usize, &[ty, arr, argv])
    }
}

/// # Safety
/// Called only by compiled code, with its context, the operands `lower_pack` baked and
/// `argv` one value per place.
unsafe extern "C" fn compiled_pack(
    ctx: *mut crate::run::Context,
    ty: DyadPtr,
    places: DyadPtr,
    argv: *const i64,
) -> i64 {
    let rt = &mut *crate::run::runtime_of(ctx);
    let places = super::array::items(places);
    let bits = std::slice::from_raw_parts(argv, places.len());
    let types: *const Core = rt.types();
    pack_of(rt.store(), &*types, ty, places, bits) as i64
}
