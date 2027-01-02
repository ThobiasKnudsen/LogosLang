// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The reading rule: how a node's value is read, decided once in `read_kind`, which
//! every reader asks. What decides it: the binding hop, storage by its declared type, then the
//! type's record: whether a value of it is its node's address, else its run entry; a type word
//! that is a value, a function, by its own type's record.
//! DESIGN ›The dyad's read surface‹, ›A scope lays out its declarations…‹. Beside it,
//! `place_of`: whether a node is a place at all.

use super::callable;
use super::meta::{self, node_read, PlaceRead, RunRead};
use super::numtype::{self, NumType, ADDR_TAG};
use crate::binding::{Denoted, Storage};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::RunError;
use crate::store::Store;
use crate::Core;
use std::collections::HashMap;

/// `Copy` and register-sized: it is asked on every interpreted value read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// Load at the type's width.
    Scalar(NumType),
    /// Eight bytes holding an address; the pointee is here for `@` and `=` to consult.
    Pointer(DyadPtr),
    /// Eight bytes holding a node address; carries the declared type (`type`, `dyad`, or
    /// null for a bracket parameter's slot) so a writer knows what the box may take.
    Container(DyadPtr),
    /// A type standing as a value: its own address is the value.
    Identity,
    /// A node whose type's record says its own address is the value: text, a node a Logos
    /// `parse` built.
    Node,
    /// A dyad view: the stored address is the value.
    Address,
    /// A `rational_number`: sixteen bytes `[num, den]`, a node's own or a place's, read by
    /// address and copied like a record.
    Rational,
    /// A record instance place: read by field or by address, never whole.
    Aggregate,
    /// Eight bytes holding the address of a record of this type kept behind a pointer of its
    /// own, 0 once it is freed or moved or before it is written (›`free` and `move` end a name; no
    /// drop flag‹ [[R60]]): the address is the value, its fields read through it.
    Behind(DyadPtr),
    /// No whole-value read: an array, a callable, a convention, a parse-only identity.
    Opaque,
    /// Prose, or a function whose signature is not known, typed `fn` alone: yields 0.
    Unit,
    Executable(Dispatch),
    /// A slot marker: a hole, a field node, or no node.
    Undefined,
}

/// Carried out of `read_kind` so neither tier re-derives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// The callee: the node's type, or that type's `code`.
    Call(DyadPtr),
    /// The callable leaf in the node's op slot, already checked to be one.
    Leaf(DyadPtr),
    /// An operand record with no leaf in its op slot: a named refusal.
    None,
}

/// # Safety
/// `node` must be null or a valid dyad from the store; every identity standing in a
/// type slot carries its record.
pub unsafe fn read_kind(types: &Core, node: DyadPtr) -> Read {
    step_kind(types, types.denoted(node))
}

/// [`read_kind`] of a node already walked: a mark a name holds over a value is not looked under.
///
/// # Safety
/// As [`read_kind`]; `at` must be what [`Core::denoted`] gives now.
pub(crate) unsafe fn step_kind(types: &Core, at: Denoted) -> Read {
    kind_in(types, at.storage, at.node)
}

/// The kind of what a run of the node reads, under every mark.
///
/// # Safety
/// As [`step_kind`].
pub(crate) unsafe fn denoted_kind(types: &Core, at: Denoted) -> Read {
    kind_in(types, at.storage, at.end)
}

/// # Safety
/// As [`step_kind`], of the `storage` and one of the nodes of its `at`.
unsafe fn kind_in(types: &Core, storage: Option<Storage>, node: DyadPtr) -> Read {
    // Storage is known by having come through a binding, never by a mark on the value word.
    if let Some(storage) = storage {
        return place_kind(types, storage.ty);
    }
    if node.is_null() {
        return Read::Undefined;
    }
    let op = dyad::ty(node);
    let value = dyad::value(node);
    // A hole or a field node holds nothing.
    if op == types.unknown {
        return Read::Undefined;
    }
    let Some(kind) = meta::kind_of(op) else {
        // A type word that is no type is a value, or a place holding one, and its type's record
        // says whether it is called.
        if meta::values_are_called(dyad::ty(op))
            || super::fn_mod::place_signature(types, op).is_some()
        {
            return Read::Executable(Dispatch::Call(op));
        }
        // The roots are back-filled in `Core::build`, and holes never stand in a type
        // slot, so no reachable node is classified by a type with no record.
        debug_assert!(!dyad::head(op).is_null(), "a type with no record stands in a type slot");
        return Read::Undefined;
    };
    // A gated type is a type, `mut i32` as `i32` (›Gates are type nodes: `x := mut i32 5`; the
    // record holds no gates‹ [[R381]]).
    if kind == meta::RELATION_TAG && read_kind(types, super::gate::under(node)) == Read::Identity {
        return Read::Identity;
    }
    if holds_nodes(op, place_entry(types, op).node) {
        return Read::Node;
    }
    let leaf = match run_entry(types, op) {
        RunRead::Scalar => return Read::Scalar(numtype::of_type_node(op)),
        RunRead::Pointer => return Read::Pointer(numtype::pointee_of(op)),
        RunRead::Identity => return Read::Identity,
        RunRead::Address => return Read::Address,
        RunRead::Rational => return Read::Rational,
        RunRead::Unit => return Read::Unit,
        RunRead::Instruction => {
            return Read::Executable(Dispatch::Leaf(meta::mint_op_of(meta::instruction_of(op))))
        }
        RunRead::Spec => {
            // The node runs as the function built for its field-type set, and not at all until
            // one exists.
            let spec = super::run_body::spec_of(node);
            return Read::Executable(if spec.is_null() {
                Dispatch::None
            } else {
                Dispatch::Call(spec)
            });
        }
        RunRead::Record => {
            // A node holding a record behind its pointer holds the record's address.
            return match place_layout(types, op) {
                Some((Read::Behind(t), _)) => Read::Behind(t),
                _ => Read::Aggregate,
            };
        }
        // A mint holds the operation its nodes share; a type that does not mint keeps it in each
        // node.
        RunRead::Mint => meta::mint_op_of(op),
        RunRead::OpSlot => *(value as *const DyadPtr).add(meta::op_slot_in(op)),
        RunRead::NoOp => return Read::Executable(Dispatch::None),
        RunRead::Opaque => {
            debug_assert!(matches!(
                kind,
                meta::ARRAY_TAG
                    | meta::CALLABLE_TAG
                    | meta::CONVENTION_TAG
                    | meta::TOKEN_TAG
                    | meta::RELATION_TAG
            ));
            return Read::Opaque;
        }
    };
    if !leaf.is_null() && callable::is_callable(leaf) {
        Read::Executable(Dispatch::Leaf(leaf))
    } else {
        Read::Executable(Dispatch::None)
    }
}

/// The run entry `t`'s record keeps, checked in a debug build as [`place_entry`] is.
///
/// # Safety
/// `t` must be a type identity that carries a record.
unsafe fn run_entry(types: &Core, t: DyadPtr) -> RunRead {
    let kept = meta::run_entry_of(t);
    debug_assert_eq!(
        kept,
        meta::run_entry_in(dyad::head(t)),
        "the run entry of `{}` at {t:p} was not kept after a write of what decides it",
        super::message_type_name(types, t)
    );
    kept
}

/// The type `node` gives back when it runs, read from the node: a place's declared type, a
/// call's `-> T`, the output a Logos-written type's set was built for, the `output_type` its
/// mint shares, the `output_type` slot a built-in that does not mint wrote, what an `if` or a
/// block gives as [`super::flow::value_type`] works it out, `void` for a node that runs and
/// declares no `output_type`; a node of no other kind is a value and gives back its own type.
/// Null where nothing knows it before the program runs. ›A mint's output type is written in its
/// `output_type := static …` declaration; a type that does not mint has its parse write it into
/// each node‹ [[R194]], ›`=` sits beside `:=`, and returns nothing‹ [[R277]]. A gated type written
/// there reads as the type it gates, for the chooser, the mints and the layout that ask this
/// (›Gates are type nodes: `x := mut i32 5`; the record holds no gates‹ [[R381]]).
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub unsafe fn output_type(types: &Core, node: DyadPtr) -> DyadPtr {
    super::gate::under(given_type(types, node))
}

/// [`output_type`] as the node holds it, a gate node where one was written: a value a gate word
/// gave has its type word, `mut i32` for `mut i32 5`.
///
/// # Safety
/// As [`output_type`].
pub(crate) unsafe fn given_type(types: &Core, node: DyadPtr) -> DyadPtr {
    use crate::parse::FN_OUTPUT;
    let at = crate::binding::denoted(types, node);
    if super::gate::is_value(at.node) {
        return dyad::ty(at.node);
    }
    if let Some(storage) = at.storage {
        return storage.ty;
    }
    let node = at.end;
    if node.is_null() {
        return node;
    }
    let op = dyad::ty(node);
    if let Some((_, output)) = super::fn_mod::call_parts(types, op) {
        return output;
    }
    // A function standing as a value is of its signature; its own `output_type` field is what its
    // calls give back.
    if meta::values_are_called(op) {
        return op;
    }
    if meta::is_record_type(op) && !meta::run_body_of(op).is_null() {
        let spec = super::run_body::spec_of(node);
        return if spec.is_null() {
            spec
        } else {
            *(dyad::value(spec) as *const DyadPtr).add(FN_OUTPUT)
        };
    }
    if stores_no_output(types, node) {
        return super::flow::value_type(types, node).unwrap_or(types.void_);
    }
    if let Some(t) = super::mint::output_type_of(op) {
        return t;
    }
    match meta::output_slot_of(op) {
        Some(i) => *(dyad::value(node) as *const DyadPtr).add(i),
        None if meta::op_slot_of(op).is_some() => types.void_,
        None => types.logos_of(node),
    }
}

/// Whether `node` is an `if` or a block, which store no type of what they give: it is worked out
/// when asked, from the line that gives the value (›A mint's output type is written in its
/// `output_type := static …` declaration; a type that does not mint has its parse write it into
/// each node‹ [[R194]]).
///
/// # Safety
/// `node` must be null or a dyad from the store, read through its binding.
pub(crate) unsafe fn stores_no_output(types: &Core, node: DyadPtr) -> bool {
    !node.is_null() && (dyad::ty(node) == types.if_ || dyad::ty(node) == types.scope)
}

/// The type `node` gives where its value is used, or the error that says why it gives none.
/// DESIGN ›`=` sits beside `:=`, and returns nothing‹, ›`if` reads its own right side‹.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn value_type(
    types: &Core,
    node: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    let d = types.through(node);
    let unwritten = !d.is_null() && dyad::ty(d) == types.unwritten.unwritten;
    if stores_no_output(types, d) || unwritten {
        return super::flow::value_type(types, d);
    }
    if returns_nothing(types, node) {
        return Err(crate::parse::ParseError::StatementAsValue);
    }
    Ok(output_type(types, node))
}

/// Whether `node` is a line that returns nothing (›`=` sits beside `:=`, and returns nothing‹
/// [[R277]]): it gives `void` and holds no place declared without a value, by path or not, since
/// such a place of `void` is a node like any other (›`.size_bytes` is a `u64`, and `.align_bytes`
/// is a field beside it‹ [[R282]]).
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn returns_nothing(types: &Core, node: DyadPtr) -> bool {
    output_type(types, node) == types.void_ && !types.holds_nothing(node)
}

/// What `node` gives when it runs, as `:gives` finds it (›`:gives` finds the type a node gives
/// when it runs, on any node; `:type` stays the node's own type‹ [[R387]]): the type
/// [`super::land_untyped`] works out, `void` where it gives nothing; a value refused anywhere is
/// refused.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn gives(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    match super::land_untyped(store, types, node) {
        Err(e) if gives_nothing(&e) => Ok(types.void_),
        given => given,
    }
}

/// The type word of the node `node` is, as `:type` finds it before [`seen_through`]: an
/// operation's mint, an `if`'s `if`, a bracket's kind; a value's own type with its relation node,
/// and a call's the type it returns.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn own_type(types: &Core, node: DyadPtr) -> DyadPtr {
    let node = crate::binding::through(types, node);
    if let Some(bracket) = super::tape::bracket_kind(types, node) {
        return bracket;
    }
    match operator_node(types, node) {
        Some(node) => dyad::ty(node),
        None => given_type(types, node),
    }
}

/// `:type` or `:gives` of a node the parse knows, the one read of it at the top level, in a body
/// and on a parse's tape alike (›`:gives` finds the type a node gives when it runs, on any node;
/// `:type` stays the node's own type‹ [[R387]]): `reached`, a node a path reached, else the node
/// `value`, or the name `root` it was read by, stands for
/// ([`super::dyad_place::known_node`]); its own type, its marks still on it for [`seen_through`],
/// or what it gives. `None` where the parse knows no node for it.
///
/// # Safety
/// `value` must be a reduced dyad from the store, `reached` a node from the store, and `root`
/// null or a binding dyad.
pub(crate) unsafe fn known_type(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    reached: Option<DyadPtr>,
    root: DyadPtr,
    which: super::tape::TypeRead,
) -> Option<Result<DyadPtr, crate::parse::ParseError>> {
    let node = reached.or_else(|| super::dyad_place::known_node(types, value, root))?;
    Some(match which {
        super::tape::TypeRead::Own => Ok(types.type_of(node)),
        super::tape::TypeRead::Gives => gives(store, types, node),
    })
}

/// `t` as `:type` finds it, with every mark seen through: its own relation node and those under
/// a pointer, so `@ mut i32` is `@i32`, on every tier and inside a parse (›`.` reads the fields a
/// value's type declares and `:type` its type, each with every mark seen through; `.:` follows the
/// graph one stored field at a time‹ [[R279]]). A node that reads the type when the program runs
/// is handed back as it is; the error is the one the pointer type's mint fails with.
///
/// # Safety
/// `t` must be null or a dyad from the store.
pub(crate) unsafe fn seen_through(
    store: &mut Store,
    types: &Core,
    t: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let t = super::gate::under(t);
    if read_kind(types, t) != Read::Identity || !numtype::is_pointer_type(t) {
        return Ok(t);
    }
    let pointee = numtype::gated_pointee_of(t);
    let bare = seen_through(store, types, pointee)?;
    if bare == pointee {
        Ok(t)
    } else if meta::destructor_of(t).is_null() {
        super::pointer::make_pointer_type(store, types, bare)
    } else {
        super::pointer::make_owning_pointer_type(store, types, bare)
    }
}

/// The operation `node` is, read as its node, reached through the copy that carries its record
/// result (`y mk`): a node that runs, whose type word is a type with a `run` body, the one a parse
/// stamped (`x ^ 3`, its type minted by `^`'s chooser), or an identity with a parse of its own
/// (`&x`, an `if`, a bracket), or a mint of one (`x + 2`). `None` for a call, whose type word is a
/// function or an inner node with no parse (`pt(3, 4)`, `m[k]`), and which stands for what it
/// returns.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn operator_node(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let node = super::by_copy::carried(types, node);
    let ty = super::mint::origin(dyad::ty(node));
    let kind = if ty.is_null() { None } else { meta::kind_of(ty) };
    // A rank write is an `=` line whose node type has neither: stand-in for #874.
    let operator = kind.is_some()
        && matches!(read_kind(types, node), Read::Executable(_))
        && (kind == Some(meta::RECORD_TAG)
            || !meta::constructor_of(ty).is_null()
            || ty == types.rank_write);
    operator.then_some(node)
}

/// Whether reading `node` as a value would run code: a block, or an operator, a declaration or a
/// call, as against a name, a literal or a place (›Reading a path runs nothing‹ [[R273]]).
///
/// # Safety
/// `node` must be a node from the store.
pub(crate) unsafe fn runs_when_read(types: &Core, node: DyadPtr) -> bool {
    let ty = dyad::ty(node);
    ty != types.binding_
        && (ty == types.scope || matches!(read_kind(types, node), Read::Executable(_)))
}

/// Whether a node gives a value where giving none is allowed, at the echo: a node that gives
/// nothing gives none, and a value refused anywhere, as an `if` whose arms give two types, is
/// refused here. DESIGN ›A value is shown as the text its type's `print` slot gives
/// back‹, ›`if` reads its own right side‹.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub unsafe fn gives_value(types: &Core, node: DyadPtr) -> Result<bool, crate::parse::ParseError> {
    match value_type(types, node) {
        Ok(_) => Ok(true),
        Err(e) if gives_nothing(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether `e`, from [`value_type`], says that the node gives nothing, where any other error
/// refuses a value it gives.
pub(crate) fn gives_nothing(e: &crate::parse::ParseError) -> bool {
    use crate::parse::ParseError;
    matches!(
        e,
        ParseError::StatementAsValue | ParseError::MissingElse | ParseError::ArmGivesNothing
    )
}

/// How storage declared `t` reads: at the type's own layout, or as the eight-byte
/// container every other type's place holds (a node's address, a bracket parameter's operand).
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub unsafe fn place_kind(types: &Core, t: DyadPtr) -> Read {
    match place_layout(types, t) {
        Some((read, _)) => read,
        None => Read::Container(t),
    }
}

/// The type identity `t` is, read through its top relation node: `mut i32` is laid out, ended and
/// read as `i32`, and only a relation's own check asks the node (›A type's attributes are one
/// relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]); `offset` and
/// `static` say where a place lies, which its holder reads. `None` where `t` is no type identity.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(crate) unsafe fn type_under(types: &Core, t: DyadPtr) -> Option<DyadPtr> {
    super::type_identity_of(types, t).map(|t| super::gate::under(t))
}

/// What a place of `t` reads as and how many bytes it takes, or `None` when no place of
/// `t` can exist. The allocation side of `read_kind`: a read of a place must agree with
/// its allocation, or two frame slots overlap and no read-side check can catch it. The bytes are
/// the `size_bytes` the type's record keeps: a word where the place holds the address of the
/// value's node, and none where the type has no value to hold, so its place holds no node
/// (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹ [[R282]]). A type whose
/// `parse` has not ended has no bytes yet, so no place.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub unsafe fn place_layout(types: &Core, t: DyadPtr) -> Option<(Read, usize)> {
    let t = type_under(types, t)?;
    meta::kind_of(t)?;
    if !meta::built(t) {
        return None;
    }
    let width = meta::size_bytes_of(t) as usize;
    if width != 0 {
        if let Some(read) = node_read(types, t) {
            return Some((read, width));
        }
    }
    let read = match place_entry(types, t).read {
        PlaceRead::Rational => Read::Rational,
        PlaceRead::Scalar => Read::Scalar(numtype::of_type_node(t)),
        PlaceRead::Pointer => Read::Pointer(numtype::pointee_of(t)),
        PlaceRead::Container => Read::Container(t),
        PlaceRead::Aggregate => Read::Aggregate,
        PlaceRead::None => return None,
    };
    Some((read, width))
}

/// The place entry `t`'s record keeps; in a debug build, checked against the one its bytes give
/// now, so a write of what decides it that kept no entry fails at the read.
///
/// # Safety
/// `t` must be a type identity that carries a record.
unsafe fn place_entry(types: &Core, t: DyadPtr) -> meta::PlaceEntry {
    let kept = meta::place_entry_of(t);
    debug_assert_eq!(
        kept,
        meta::place_entry_in(dyad::head(t)),
        "the place entry of `{}` at {t:p} was not kept after a write of what decides it",
        super::message_type_name(types, t)
    );
    kept
}

/// Whether a value of `t` is its node's address, as the place entry's `node` bits of `t` say and,
/// where they leave it to a `parse` line, the constructor slot says.
///
/// # Safety
/// `t` must be a type identity that carries a record.
unsafe fn holds_nodes(t: DyadPtr, node: u8) -> bool {
    node & node_read::ALWAYS != 0
        || node & node_read::PARSE != 0 && !meta::written_parse_of(t).is_null()
}

/// What a place of the type `t` reads as where a value of `t` is the address of its node, or
/// `None` where it lies in the place's own bytes.
///
/// # Safety
/// `t` must be a type identity that carries a record.
unsafe fn node_read(types: &Core, t: DyadPtr) -> Option<Read> {
    let node = place_entry(types, t).node;
    if holds_nodes(t, node) {
        return Some(Read::Container(t));
    }
    if node & node_read::FREE == 0 {
        return None;
    }
    match super::drop_model::teardown_of_type(types, t) {
        super::drop_model::Teardown::Behind(t) => Some(Read::Behind(t)),
        _ => None,
    }
}

/// The bytes and the alignment a place of `t` takes, the one home of both: the extent `t`'s
/// record keeps (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹ [[R282]]),
/// `dyad`'s where `t` is null. A `t` that is not built yet, as a type's own node while its body is
/// read, has no field laid out, so it takes no bytes at 1, as a record of no fields does.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(crate) unsafe fn record_extent(types: &Core, t: DyadPtr) -> (usize, usize) {
    // A bracket parameter's slot is typeless and holds any dyad by its address: stand-in for #208.
    let t = if t.is_null() { types.dyad_ } else { t };
    match type_under(types, t).filter(|&t| is_built(t)) {
        Some(t) => (meta::size_bytes_of(t) as usize, meta::align_bytes_of(t) as usize),
        None => (0, 1),
    }
}

/// Whether the type `t` is built: it carries a record, and the `parse` that makes it has ended.
///
/// # Safety
/// `t` must be a type identity from the store.
pub(crate) unsafe fn is_built(t: DyadPtr) -> bool {
    meta::kind_of(t).is_some() && meta::built(t)
}

/// Writes into `t`'s record the extent a place of `t` takes, once its slots are installed: a word,
/// aligned as one, where the place holds the value's address, the node's own bytes staying its
/// [`meta::block_bytes_of`] (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹
/// [[R282]]).
///
/// # Safety
/// `t` must be a record type no value of which is laid out yet.
pub(crate) unsafe fn keep_place_extent(types: &Core, t: DyadPtr) {
    if holds_address(types, t) {
        meta::keep_extent(t, meta::NODE_ADDRESS);
    }
}

/// Whether a place of the record type `t` holds the value's address. A type whose fields take no
/// bytes has none to hold, unless its body fills `free`: a value whose type fills `free` is kept
/// behind a pointer (›`free` and `move` end a name; no drop flag‹ [[R60]]).
///
/// # Safety
/// `t` must be a record type, its slots installed and its [`meta::block_bytes_of`] written.
pub(crate) unsafe fn holds_address(types: &Core, t: DyadPtr) -> bool {
    let holds = meta::block_bytes_of(t) != 0 || !meta::instances_free_of(t).is_null();
    holds && travels_by_address(types, t)
}

/// Whether a value of the record type `t` travels as its address, whatever its fields are.
///
/// # Safety
/// `t` must be a record type, its slots installed.
pub(crate) unsafe fn travels_by_address(types: &Core, t: DyadPtr) -> bool {
    node_read(types, t).is_some()
}

/// The byte a place of `t` starts at a multiple of, as C aligns it (›Foreign code is a
/// declaration, and the C ABI is the common language‹ [[R186]]): the `align_bytes` of
/// [`record_extent`].
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub unsafe fn place_align(types: &Core, t: DyadPtr) -> usize {
    record_extent(types, t).1
}

/// How a whole value moves into a place and back out of one. Either way the write is the
/// type's width of bytes through the place's address (DESIGN ›`=` sits beside `:=`, and returns
/// nothing‹); the two differ in what a run of the value hands over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// The value itself, one word, written at this machine type's width.
    Word(NumType),
    /// The address of the value's bytes, this many of which are copied.
    Bytes(usize),
}

impl Carry {
    /// The bytes it moves, which a place of the type has room for.
    pub fn width(self) -> usize {
        match self {
            Carry::Word(nt) => nt.bytes(),
            Carry::Bytes(width) => width,
        }
    }

    /// The width a value handed over by its address is copied at.
    pub fn bytes(self) -> Option<usize> {
        match self {
            Carry::Bytes(width) => Some(width),
            Carry::Word(_) => None,
        }
    }
}

/// How a whole value of `t` is put into a place: the one answer `=`, a declaration's first
/// write, a cell through a pointer, `alloc` and a call's argument block ask. A number is a word
/// at its own type; a pointer and every eight-byte box a word of address (DESIGN ›A value of a
/// type built by a Logos `parse` travels as a pointer‹); a run-time rational and a record a
/// `type (…)` body wrote are their bytes. A place of no bytes takes none of them. `None` where no
/// whole value of `t` moves, a native record (a tape handle, a map) among them.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub unsafe fn carry_of(types: &Core, t: DyadPtr) -> Option<Carry> {
    let (read, width) = place_layout(types, t)?;
    let carry = match read {
        Read::Scalar(nt) => Carry::Word(nt),
        Read::Pointer(_) | Read::Container(_) | Read::Behind(_) => Carry::Word(NumType::U64),
        Read::Rational => Carry::Bytes(width),
        Read::Aggregate if meta::defined(type_under(types, t)?) => Carry::Bytes(width),
        _ => return None,
    };
    if width == 0 {
        return Some(Carry::Bytes(0));
    }
    debug_assert!(carry.width() <= width, "a place holds what a carry moves into it");
    Some(carry)
}

/// What makes a node a place (DESIGN ›The checker reads a fact base the graph provides; the
/// rules over it are user-definable‹, Places, and ›`a[k]` is an application, exactly as
/// `a(k)`‹).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A name, a field path, a dereference, or a cell of the tape, of its `is_constructed`
    /// flags or of a map.
    Itself,
    /// A call that ends in a dereference: its place is that dereference.
    Call(CallTail),
}

/// A call whose callee is a `fn`, and the value its body ends in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallTail {
    call: DyadPtr,
    callee: DyadPtr,
    end: End,
}

/// The one value a function's body ends in, as written there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct End {
    body: DyadPtr,
    tail: DyadPtr,
    /// The body line the value stands on; `None` when the body is the value.
    line: Option<usize>,
}

/// What [`unheld`] found of the functions it was asked of. A body is written once, whole, and no
/// node is freed, so an answer holds for the run (›Reading a program takes time in step with its
/// size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
pub struct Ends {
    /// Where each function's body ends, `None` where that is not known.
    at: HashMap<DyadPtr, Option<End>>,
    /// What the walk of [`unheld`] and [`holders`] found of a body, by where it enters it: for
    /// the first, where it met nothing unheld on any way.
    left: HashMap<At, Left>,
}

/// What a walk found of a body it left.
#[derive(Default, Clone)]
struct Left {
    /// The names it leaves the body through, each with [`At::owned`] there.
    names: Vec<(DyadPtr, Option<Owned>)>,
    /// What it met in the body, and in each it went into from there.
    met: Vec<Met>,
}

impl Ends {
    /// [`end_of`] `callee`, kept.
    ///
    /// # Safety
    /// As [`end_of`].
    unsafe fn of(&mut self, types: &Core, callee: DyadPtr) -> Option<End> {
        *self.at.entry(callee).or_insert_with(|| end_of(types, callee))
    }
}

impl CallTail {
    /// The value the callee's body ends in: of a [`Place::Call`] the dereference, the place the
    /// call stands for.
    pub fn tail(&self) -> DyadPtr {
        self.end.tail
    }

    /// The argument the call hands its callee's parameter `name`; `None` where `name` is no
    /// parameter of it, or its argument's node is its own value.
    ///
    /// # Safety
    /// `self` must come from [`place_of`] or [`call_end`].
    unsafe fn handed_to(&self, types: &Core, name: DyadPtr) -> Option<Step> {
        let (input, _) = super::fn_mod::call_parts(types, self.callee)?;
        let params = super::array::items(meta::record_field_bindings_of(input));
        let at = params.iter().position(|&param| param == name)?;
        let args = crate::parse::null_terminated(dyad::value(self.call) as *const DyadPtr);
        super::dyad_place::quoted(types, *args.get(at)?).map(Step::Node)
    }
}

/// Whether `node` is a place, and which; `None` for a value nothing holds. A binding's own
/// field, `x.:f`, is read at elaboration and is no place.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub unsafe fn place_of(types: &Core, node: DyadPtr) -> Option<Place> {
    place_by(types, node, |callee| end_of(types, callee))
}

/// [`place_of`], with `end` answering for [`end_of`].
///
/// # Safety
/// As `place_of`.
unsafe fn place_by(
    types: &Core,
    node: DyadPtr,
    end: impl FnOnce(DyadPtr) -> Option<End>,
) -> Option<Place> {
    if node.is_null() {
        return None;
    }
    let ty = dyad::ty(node);
    let itself = if ty == types.field_ {
        types.binding_field_of(node).is_none()
    } else {
        ty == types.binding_
            || super::this::is_field_read(types, node)
            || super::this::is_named(types, node)
            || is_owning_slot(node)
            || ty == types.deref_
            || ty == types.hashmap.get
            || ty == types.tape.is_constructed
            || super::tape::is_cell_read(types, node)
    };
    if itself {
        return Some(Place::Itself);
    }
    call_tail(types, node, end).map(Place::Call)
}

/// `x.:lex_rank`: a binding's own field and so no place, yet the one a program sets after the
/// declaration (DESIGN ›`lex_rank` belongs to the binding, not the type‹).
///
/// # Safety
/// As `place_of`.
pub unsafe fn is_lex_rank_field(types: &Core, node: DyadPtr) -> bool {
    types.binding_field_of(node).is_some_and(|f| crate::binding::Binding::spelling(f) == "lex_rank")
}

/// The node an owning field's slot holds, which a read of a node known at parse folds to:
/// only a field's slot is typed an owning pointer, never a value, and a hole's type is `?`.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn is_owning_slot(node: DyadPtr) -> bool {
    let ty = dyad::ty(node);
    meta::kind_of(ty) == Some(ADDR_TAG) && !meta::destructor_of(ty).is_null()
}

/// The call that ends in a dereference `node` is, if it is one.
///
/// # Safety
/// As `place_of`.
unsafe fn call_tail(
    types: &Core,
    node: DyadPtr,
    end: impl FnOnce(DyadPtr) -> Option<End>,
) -> Option<CallTail> {
    let (call, callee) = called(types, node)?;
    // What the call holds ends with it, before its place would be used.
    let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
    if args.iter().any(|&a| dyad::ty(a) == types.hold_) {
        return None;
    }
    let mut call = call_end(call, callee, end)?;
    // A record is handed back as its bytes, and a dereference of a value with an end as its copy;
    // the place is what these read (›A last value moves out‹ [[R66]]).
    let tail = types.through(super::by_copy::handed(types, call.end.tail));
    call.end.tail = super::copy::copied(types, tail).map_or(tail, |copied| types.through(copied));
    (dyad::ty(call.end.tail) == types.deref_).then_some(call)
}

/// `call` with the one value the body of its `callee` ends in, as written there; `None` where that
/// is not known.
///
/// # Safety
/// `call` and `callee` must come from [`called`].
unsafe fn call_end(
    call: DyadPtr,
    callee: DyadPtr,
    end: impl FnOnce(DyadPtr) -> Option<End>,
) -> Option<CallTail> {
    if body_of(callee).is_null() {
        return None;
    }
    Some(CallTail { call, callee, end: end(callee)? })
}

/// The call of a `fn` the parse knows that `node` is, reached through the copy that carries its
/// record result, and that `fn`.
///
/// # Safety
/// As `place_of`.
unsafe fn called(types: &Core, node: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    let node = super::by_copy::carried(types, node);
    let Read::Executable(Dispatch::Call(callee)) = read_kind(types, node) else {
        return None;
    };
    meta::is_function(callee).then(|| (types.through(node), callee))
}

/// The body of the function `callee`, null until it is read.
///
/// # Safety
/// `callee` must be a function from the store.
unsafe fn body_of(callee: DyadPtr) -> DyadPtr {
    *(dyad::value(callee) as *const DyadPtr).add(crate::parse::FN_BODY)
}

/// The one value the body of the function `callee` ends in; `None` where that is not known. A
/// body holding a `return` could leave with a value where the place owes an address, and one whose
/// end runs something, a name of its own or a parameter holding what the call passed it, would free
/// what the address points at before the place is used (›Holding is decided at the binding site,
/// parameters included‹ [[R61]]).
///
/// # Safety
/// `callee` must be a function from the store whose body is read.
unsafe fn end_of(types: &Core, callee: DyadPtr) -> Option<End> {
    #[cfg(test)]
    UNHELD_STEPS.with(|n| n.set(n.get() + 1));
    let body = body_of(callee);
    if super::flow::holds_return(types, body) {
        return None;
    }
    let body = types.through(body);
    if dyad::ty(body) != types.scope {
        return Some(End { body, tail: body, line: None });
    }
    if super::drop_model::any_held_somewhere(super::scope::exit_items(body)) {
        return None;
    }
    // The one line that gives the body's value, every line before it giving none.
    let (i, tail) = super::scope::lines_run(body)
        .enumerate()
        .find(|&(_, e)| super::flow::of(types, e) != super::flow::Flow::STATEMENT)?;
    (super::flow::of(types, tail) == super::flow::Flow::VALUE).then_some(End {
        body,
        tail,
        line: Some(i),
    })
}

/// A value nothing holds, which a place is or is read out of: a call's result, a value an
/// application made, a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unheld {
    /// The node is the value itself.
    Value,
    /// The node is a field, an element or a dereference that lies in the value, which ends with
    /// its line, or an owning pointer's cell, which ends with the pointer (›An access along a path
    /// needs every gate on the path to grant it‹ [[R122]]).
    Within,
}

/// Where the walk of [`unheld`] goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Step {
    /// At this node: what it is read from.
    Node(DyadPtr),
    /// At the place this pointer points at.
    Pointee(DyadPtr),
}

/// Whether a new value of the place a walk of [`holders`] is at ends the memory it asks of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Owned {
    /// No: the address asked of leads to this very place, which a new value leaves where it is.
    AtAddress,
    /// Where the place's type ends its parts.
    ByType,
    /// Yes, as of every place further out.
    Always,
}

impl Owned {
    /// The same, asked of the place around this one.
    fn further_out(self) -> Self {
        match self {
            Owned::AtAddress => Owned::ByType,
            further => further,
        }
    }
}

/// A step, and what the walk to it passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct At {
    step: Step,
    /// `None` for [`unheld`], which does not ask.
    owned: Option<Owned>,
}

/// What [`holders`] meets on the way to a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Met {
    /// A place of this type, whose end or whose new value ends the memory the value lies in.
    Holder(DyadPtr),
    /// The name the way ends at, its own record where an import copied it; null where it ends at a
    /// pointer that only borrows.
    Root(DyadPtr),
}

/// A function's body the walk of [`unheld`] goes into, or the line it starts in, which no call
/// leads into.
#[derive(Default)]
struct Body {
    /// Each call that leads into it, with the body that call stands in.
    calls: Vec<(usize, CallTail)>,
    /// What the walk came to in it, a parameter among its names where it leaves it.
    left: Left,
}

/// The bodies the walk of [`unheld`] goes into, each once however many calls lead there, so a
/// function that ends in a call of itself ends the walk (›Reading a program takes time in step with
/// its size; no walk runs once per path‹ [[R170]]).
struct Bodies {
    all: Vec<Body>,
    /// Whether the walk is that of [`holders`], which keeps what it meets.
    asks_holders: bool,
    /// Where in `all` the body stands whose value a step starts at.
    at: HashMap<At, usize>,
    /// Whether the walk met a call of a function whose body is still being read, so the next walk
    /// may go further.
    unread: bool,
}

impl Bodies {
    /// Goes from `call`, met in body `from`, into the body whose value is at `value`: that body if
    /// no walk was in it, and what the call hands each parameter the walk already leaves it through.
    ///
    /// # Safety
    /// `call` must come from [`place_of`] or [`call_end`].
    unsafe fn enter(
        &mut self,
        ends: &Ends,
        types: &Core,
        from: usize,
        call: CallTail,
        value: At,
    ) -> Vec<(usize, At)> {
        let into = *self.at.entry(value).or_insert(self.all.len());
        if into == self.all.len() {
            let kept = ends.left.get(&value).cloned();
            let new = kept.is_none();
            self.all.push(Body { calls: Vec::new(), left: kept.unwrap_or_default() });
            if new {
                self.all[into].calls.push((from, call));
                return vec![(into, value)];
            }
        }
        let body = &mut self.all[into];
        body.calls.push((from, call));
        let Left { names, met } = body.left.clone();
        for met in met {
            self.meet(from, met);
        }
        let handed = |(name, owned)| Some((from, At { step: call.handed_to(types, name)?, owned }));
        names.into_iter().filter_map(handed).collect()
    }

    /// The walk meets `met` in body `at`, and so in each that leads there.
    fn meet(&mut self, at: usize, met: Met) {
        let mut todo = if self.asks_holders { vec![at] } else { Vec::new() };
        while let Some(at) = todo.pop() {
            let body = &mut self.all[at];
            if !body.left.met.contains(&met) {
                body.left.met.push(met);
                todo.extend(body.calls.iter().map(|&(from, _)| from));
            }
        }
    }

    /// Leaves body `from` through `name`: what each call that leads into it hands that parameter;
    /// nothing for a name that is no parameter of it, which holds its value.
    ///
    /// # Safety
    /// `name` must be a binding from the store.
    unsafe fn leave(
        &mut self,
        types: &Core,
        from: usize,
        name: DyadPtr,
        owned: Option<Owned>,
    ) -> Vec<(usize, At)> {
        let body = &mut self.all[from];
        if body.left.names.contains(&(name, owned)) {
            return Vec::new();
        }
        body.left.names.push((name, owned));
        let handed =
            |&(b, c): &(usize, CallTail)| Some((b, At { step: c.handed_to(types, name)?, owned }));
        body.calls.iter().filter_map(handed).collect()
    }

    /// Keeps what a walk that met nothing unheld found of each body, for the walks after it.
    fn keep(mut self, ends: &mut Ends) {
        if self.unread {
            return;
        }
        for (value, at) in self.at {
            ends.left.entry(value).or_insert_with(|| std::mem::take(&mut self.all[at].left));
        }
    }
}

/// Whether nothing holds what `node` is read from, the one question a write asks of its place:
/// [`place_of`] asked of the node, then of what each step to it is read from, down to a name, a
/// cell or a borrowed pointer's target, which hold it, or to a value that is no place, which
/// nothing holds (›The checker reads a fact base the graph provides; the rules over it are
/// user-definable‹ [[R78]]); a value that gives a pointer it only borrows reaches what is held
/// elsewhere. A step into a call that ends in a dereference goes on in its body, and from a
/// parameter there to what the call hands it. `None` too where the steps end in what the parse
/// cannot follow, a callee known only when the call runs, and where a call never gives a value.
///
/// # Safety
/// As `place_of`.
pub(crate) unsafe fn unheld(ends: &mut Ends, types: &Core, node: DyadPtr) -> Option<Unheld> {
    walk(ends, types, Step::Node(node), &HashMap::new(), None)
}

/// A place whose end or new value ends the memory a value lies in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Holder {
    pub ty: DyadPtr,
    /// How many of the places written on the path to the value lie further in.
    pub further_in: usize,
    /// Whether a pointer kept on that path points into that memory.
    pub kept_pointer: bool,
}

/// The last step to a place. Two that differ never lead to one place, as far as each is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LastStep {
    /// None: a declared name's own place, which lies in no other value.
    Name,
    /// To the field of this binding.
    Field(DyadPtr),
    /// To the element of this index in a block its pointer owns, where the index is known here.
    Element(Option<i64>),
}

impl LastStep {
    pub(crate) fn is_apart(self, other: LastStep) -> bool {
        use LastStep::{Element, Field, Name};
        match (self, other) {
            (Field(field), Field(of)) => field != of,
            (Element(Some(index)), Element(Some(of))) => index != of,
            (Name, step) | (step, Name) => step != Name,
            (Field(_), Element(_)) | (Element(_), Field(_)) => true,
            (Element(_), Element(_)) => false,
        }
    }
}

/// What holds the memory a value lies in: [`holders`].
#[derive(Default)]
pub(crate) struct Holders {
    /// Each place that does, outwards: from the value itself where it owns memory, else from the
    /// innermost place that does.
    pub within: Vec<Holder>,
    /// Whether the path goes through a pointer that a place keeps and that only borrows.
    pub kept_pointer: bool,
    /// Whether a function on the path follows such a pointer, one it was not handed.
    pub kept_in_call: bool,
    /// The names the path may start at; null for a pointer that only borrows.
    pub roots: Vec<DyadPtr>,
    /// The type of each place written on the path, from the value itself out to the name.
    pub written: Vec<DyadPtr>,
    /// The last step to the value itself, where it is known here.
    pub last: Option<LastStep>,
    /// Whether more than one path leads to the value, so the last of the holders may lie on one.
    pub forks: bool,
}

impl Holders {
    /// Takes what the walk met since the last step, from the body it starts in: none of it lies
    /// further out than the places written so far.
    fn take(&mut self, start: &mut Body) {
        for met in start.left.met.drain(..) {
            match met {
                Met::Holder(ty) if self.within.iter().all(|held| held.ty != ty) => {
                    let (further_in, kept_pointer) = (self.written.len(), self.kept_pointer);
                    self.within.push(Holder { ty, further_in, kept_pointer });
                }
                Met::Root(root) if !self.roots.contains(&root) => self.roots.push(root),
                _ => {}
            }
        }
    }
}

/// What holds the memory the value `node` lies in, by the steps [`unheld`] takes, each copy the
/// pass reads for a place seen as that place, which `stood` gives; empty for a value nothing
/// holds, which no other code reaches.
///
/// # Safety
/// As `place_of`, of `node` and each node of `stood`.
pub(crate) unsafe fn holders(
    ends: &mut Ends,
    types: &Core,
    node: DyadPtr,
    stood: &HashMap<DyadPtr, DyadPtr>,
) -> Holders {
    let mut found = Holders::default();
    walk(ends, types, Step::Node(node), stood, Some(&mut found));
    found.last = last_step(ends, types, place_stood_for(types, node, stood));
    found
}

/// The place `node` is read for in `stood`, or `node`.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn place_stood_for(
    types: &Core,
    node: DyadPtr,
    stood: &HashMap<DyadPtr, DyadPtr>,
) -> DyadPtr {
    if stood.is_empty() {
        return node;
    }
    let copy = super::by_copy::handed_where_it_lies(types, node).unwrap_or(node);
    stood.get(&copy).copied().unwrap_or(node)
}

/// The last step to the place `node`; `None` where the place is reached another way.
///
/// # Safety
/// As `place_of`.
unsafe fn last_step(ends: &mut Ends, types: &Core, node: DyadPtr) -> Option<LastStep> {
    use super::{binary, drop_model, pointer, tape, this};
    let mut at = types.through(super::scope::value_node(types, node));
    let lies_in = |at| {
        super::by_copy::handed_where_it_lies(types, at)
            .or_else(|| pointer::lent_where_it_lies(types, at))
            .or_else(|| this::reads_into(types, at).filter(|_| dyad::ty(at) == types.this.block))
    };
    while let Some(place) = lies_in(at) {
        at = types.through(place);
    }
    if dyad::ty(at) == types.binding_ {
        // A parameter may stand for any place.
        let own = types.denoted(at).storage.is_some() && !drop_model::is_parameter(types, at);
        return own.then_some(LastStep::Name);
    }
    let (at, call) = match place_by(types, at, |f| ends.of(types, f))? {
        Place::Itself => (at, None),
        Place::Call(call) => (types.through(call.end.tail), Some(call)),
    };
    // A union's members lie in one place.
    if super::slots::is_member_step(types, at) {
        return None;
    }
    let field = match this::field_step(types, at) {
        Some((_, field)) => field,
        None if dyad::ty(at) == types.deref_ => pointer::field_of(at),
        None => return None,
    };
    if !field.is_null() {
        return Some(LastStep::Field(field));
    }
    if !pointer::is_cell(types, at) {
        return None;
    }
    // The place of a call that ends in a dereference is reached by a call that gives its address.
    let mut pointer = pointer::deref_parts(at).0;
    let mut call = call;
    if let Some((node, callee)) = called(types, pointer) {
        let found = call_end(node, callee, |f| ends.of(types, f))?;
        pointer = found.end.tail;
        call = Some(found);
    }
    let (pointer, index) = binary::step_parts(types, pointer)?;
    if !drop_model::is_owning_place(types, pointer) {
        return None;
    }
    let handed = call.and_then(|call| call.handed_to(types, types.through(index)));
    let given = match handed {
        Some(Step::Node(given)) => given,
        _ => index,
    };
    let ty = super::gate::under(output_type(types, index));
    Some(LastStep::Element(tape::constant_of(types, types.through(given), ty)))
}

/// Whether `root`, one of [`Holders::roots`], may stand for a place some other name holds: what a
/// pointer that only borrows points at, or what a call was given for a parameter.
///
/// # Safety
/// `root` must be null or a binding from the store.
pub(crate) unsafe fn stands_for_any(types: &Core, root: DyadPtr) -> bool {
    root.is_null() || super::drop_model::is_parameter(types, root)
}

/// [`holders`] of the value the address `pointer` gives points at.
///
/// # Safety
/// `pointer` must be a reduced dyad from the store whose type is a pointer type.
pub(crate) unsafe fn holders_at(ends: &mut Ends, types: &Core, pointer: DyadPtr) -> Holders {
    let mut found = Holders::default();
    walk(ends, types, Step::Pointee(pointer), &HashMap::new(), Some(&mut found));
    found
}

/// What holds what the address `pointer`, one of [`addresses_kept`], gives points at; `None` where
/// nothing says where it points.
///
/// # Safety
/// As [`holders_at`].
pub(crate) unsafe fn may_hold(
    ends: &mut Ends,
    types: &Core,
    mut pointer: DyadPtr,
) -> Option<Holders> {
    loop {
        // A slot gives the address it was given.
        while let Some(given) = super::slots::enters_from(types, pointer) {
            pointer = given;
        }
        let holders = holders_at(ends, types, pointer);
        if !holders.within.is_empty() || !holders.roots.contains(&std::ptr::null_mut()) {
            return Some(holders);
        }
        // A call whose body gives a pointer it was handed points where that one does.
        let (call, callee) = called(types, pointer)?;
        let call = call_end(call, callee, |f| ends.of(types, f))?;
        let gives = super::binary::step_base(types, call.end.tail);
        if dyad::ty(gives) != types.binding_ || super::gate::name_has(types, gives, types.mut_) {
            return None;
        }
        let Step::Node(handed) = call.handed_to(types, gives)? else { return None };
        pointer = handed;
    }
}

/// Where the borrowed `pointer` points, where the line that made it says so: what `&` lent, or
/// what the pointer a name that is never written took points at.
///
/// # Safety
/// `pointer` must be a reduced dyad from the store.
unsafe fn borrowed_from(types: &Core, pointer: DyadPtr) -> Option<Step> {
    if let Some(place) = super::pointer::lent_where_it_lies(types, pointer) {
        return Some(Step::Node(place));
    }
    made_of(types, pointer).map(Step::Pointee)
}

/// The right side of the line that declares `name`, where nothing else gives the name its value.
///
/// # Safety
/// `name` must be a reduced dyad from the store.
unsafe fn made_of(types: &Core, name: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(name) != types.binding_ || super::gate::name_has(types, name, types.mut_) {
        return None;
    }
    super::binding::declaring_line(types, name)
        .map(|line| super::declare::rhs_of(line))
        .filter(|&made| !made.is_null() && !super::hole::is_hole(types.unknown, made))
}

/// The walk of [`unheld`], and with `found` of [`holders`], which a value nothing holds does not
/// end.
///
/// # Safety
/// As [`holders`].
unsafe fn walk(
    ends: &mut Ends,
    types: &Core,
    step: Step,
    stood: &HashMap<DyadPtr, DyadPtr>,
    mut found: Option<&mut Holders>,
) -> Option<Unheld> {
    let mut bodies = Bodies {
        all: vec![Body::default()],
        asks_holders: found.is_some(),
        at: HashMap::new(),
        unread: false,
    };
    let itself = match step {
        Step::Node(at)
            if super::by_copy::shares(types, super::gate::under(output_type(types, at))) =>
        {
            Owned::Always
        }
        Step::Node(_) => Owned::ByType,
        Step::Pointee(_) => Owned::AtAddress,
    };
    let start = At { step, owned: found.is_some().then_some(itself) };
    let mut todo = vec![(0, start, Unheld::Value)];
    while let Some((body, At { step, owned }, end)) = todo.pop() {
        #[cfg(test)]
        UNHELD_STEPS.with(|n| n.set(n.get() + 1));
        let step = match step {
            Step::Node(at) => Step::Node(place_stood_for(types, at, stood)),
            Step::Pointee(at) => Step::Pointee(place_stood_for(types, at, stood)),
        };
        // The end of a value held by its address, or of a union that owns, ends the memory of each
        // part of it, whatever that part owns. Any other record keeps a part that owns nothing.
        let ends_parts = |ty| {
            super::drop_model::holds_by_address(types, ty)
                || super::union::is_union(types, ty) && super::by_copy::shares(types, ty)
        };
        let owned = match (step, owned) {
            (Step::Node(at), Some(Owned::ByType))
                if ends_parts(super::gate::under(output_type(types, at))) =>
            {
                Some(Owned::Always)
            }
            _ => owned,
        };
        let on = |step| At { step, owned };
        let out = |step| At { step, owned: owned.map(Owned::further_out) };
        let always = |step| At { step, owned: owned.map(|_| Owned::Always) };
        if let Some(found) = found.as_deref_mut() {
            found.forks |= !todo.is_empty();
            if let Step::Node(at) = step {
                let ty = super::gate::under(output_type(types, at));
                if owned == Some(Owned::Always) {
                    bodies.meet(body, Met::Holder(ty));
                }
                found.take(&mut bodies.all[0]);
                // A copy or a bracket around a place is no place of its own.
                if body == 0 && found.written.last() != Some(&ty) {
                    found.written.push(ty);
                }
            }
        }
        let (call, value) = match step {
            Step::Pointee(pointer) => {
                let pointer = super::binary::step_base(types, pointer);
                if super::drop_model::is_owning_place(types, pointer) {
                    todo.push((body, always(Step::Node(pointer)), Unheld::Within));
                    continue;
                }
                if let Some(found) = found.as_deref_mut() {
                    let kept = called(types, pointer).is_none()
                        && super::pointer::lent_where_it_lies(types, pointer).is_none();
                    match body {
                        0 => found.kept_pointer |= kept,
                        _ => {
                            let handed = dyad::ty(pointer) == types.binding_
                                && super::drop_model::is_parameter(types, pointer);
                            found.kept_in_call |= kept && !handed;
                        }
                    }
                }
                if let Some(step) = owned.and_then(|_| borrowed_from(types, pointer)) {
                    todo.push((body, on(step), Unheld::Within));
                    continue;
                }
                // The place of a call that ends in a dereference is reached by a call that gives
                // its address.
                let Some((call, callee)) = called(types, pointer) else {
                    bodies.meet(body, Met::Root(std::ptr::null_mut()));
                    continue;
                };
                let Some(call) = call_end(call, callee, |f| ends.of(types, f)) else {
                    bodies.unread |= body_of(callee).is_null();
                    bodies.meet(body, Met::Root(std::ptr::null_mut()));
                    continue;
                };
                (call, Step::Pointee(call.end.tail))
            }
            Step::Node(at) if dyad::ty(at) == types.binding_ => {
                use super::drop_model::{is_parameter, only_borrows};
                let handed = bodies.leave(types, body, at, owned);
                todo.extend(handed.into_iter().map(|(b, s)| (b, s, Unheld::Within)));
                if owned.is_none() || body != 0 && is_parameter(types, at) {
                    continue;
                }
                let pointer = super::numtype::is_pointer_type(types.type_of(at));
                if is_parameter(types, at) || pointer || !only_borrows(types, at) {
                    bodies.meet(body, Met::Root(crate::binding::Binding::origin_of(at)));
                } else if let Some(made) = made_of(types, at) {
                    todo.push((body, on(Step::Node(made)), end));
                } else {
                    bodies.meet(body, Met::Root(std::ptr::null_mut()));
                }
                continue;
            }
            Step::Node(at) => {
                let at = types.through(at);
                match place_by(types, at, |f| ends.of(types, f)) {
                    Some(Place::Itself) => {
                        let from = read_from(types, at);
                        let folded = match (from, &found) {
                            (Some(Step::Pointee(pointer)), Some(_)) => {
                                folded_records(types, at, pointer)
                            }
                            _ => Vec::new(),
                        };
                        // A dereference that reads the whole is the very place its pointer gives.
                        let whole = matches!(from, Some(Step::Pointee(_))) && folded.is_empty();
                        if let Some(found) = found.as_deref_mut().filter(|_| body == 0) {
                            found.written.extend(folded);
                        }
                        match from {
                            Some(step) if whole => todo.push((body, on(step), Unheld::Within)),
                            Some(step) => todo.push((body, out(step), Unheld::Within)),
                            None => bodies.meet(body, Met::Root(std::ptr::null_mut())),
                        }
                        continue;
                    }
                    Some(Place::Call(call)) => (call, Step::Node(call.end.tail)),
                    None => {
                        let lies_in = owned.and_then(|_| goes_on_in(types, at));
                        if let Some(place) = super::dyad_place::reached_place(types, at) {
                            // The end of a `dyad` ends the node it holds, whatever that owns.
                            todo.push((body, always(Step::Node(place)), Unheld::Within));
                        } else if let Some(place) =
                            super::dyad_place::led_to_from(types, at).or(lies_in)
                        {
                            todo.push((body, out(Step::Node(place)), Unheld::Within));
                        } else if super::drop_model::only_borrows(types, at) {
                            bodies.meet(body, Met::Root(std::ptr::null_mut()));
                        } else if let Some(operands) = super::drop_model::handed_operands(types, at)
                        {
                            // The value a branch, a bracket or a `try` hands on is what its operand
                            // gives.
                            let steps = operands.into_iter().rev().map(Step::Node);
                            todo.extend(steps.map(|s| (body, on(s), end)));
                        } else if owned.is_none() {
                            return Some(end);
                        }
                        continue;
                    }
                }
            }
        };
        let steps = bodies.enter(ends, types, body, call, on(value));
        todo.extend(steps.into_iter().map(|(b, s)| (b, s, Unheld::Within)));
    }
    if let Some(found) = found {
        found.take(&mut bodies.all[0]);
    }
    bodies.keep(ends);
    None
}

#[cfg(test)]
thread_local! {
    /// How many steps [`unheld`] took and how many bodies were read for their end on this thread.
    pub(crate) static UNHELD_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The records whose fields the dereference `at` of `pointer` steps through at once, the innermost
/// first; none where it reads the whole of what `pointer` points at.
///
/// # Safety
/// `at` must be a dereference from the store, and `pointer` its pointer.
unsafe fn folded_records(types: &Core, at: DyadPtr, pointer: DyadPtr) -> Vec<DyadPtr> {
    use super::{instance, meta, numtype};
    let mut records = Vec::new();
    let field = super::pointer::field_of(at);
    let target = output_type(types, pointer);
    if field.is_null() || !numtype::is_pointer_type(target) {
        return records;
    }
    let mut ty = super::gate::under(numtype::gated_pointee_of(target));
    let mut offset = super::pointer::deref_parts(at).2 as usize;
    while meta::is_record_type(ty) {
        records.push(ty);
        let bindings = super::array::items(meta::record_field_bindings_of(ty));
        if bindings.contains(&field) {
            break;
        }
        // Of the fields that start there or before, the last as written: with `offset` they may
        // overlay or stand out of order, and another may be the one meant.
        let Some((step, byte)) = instance::field_offsets(ty).filter(|f| f.1 <= offset).last()
        else {
            break;
        };
        ty = super::gate::under(super::hole::type_in(step));
        offset -= byte;
    }
    records.reverse();
    records
}

/// What the place `at` is read from, where something else holds it: a field's value, an entry's
/// map, what a dereference's pointer points at; `None` where the place holds itself, or it is a
/// slot a parse fills, whose node the tape holds.
///
/// # Safety
/// `at` must be a node [`place_of`] answers [`Place::Itself`].
unsafe fn read_from(types: &Core, at: DyadPtr) -> Option<Step> {
    if super::this::is_field_read(types, at) && super::this::is_fill(types, at) {
        return None;
    }
    if let Some(from) = super::slots::read_from(types, at) {
        return Some(Step::Node(from));
    }
    if dyad::ty(at) == types.hashmap.get {
        return Some(Step::Node(super::hashmap::map_of(at)));
    }
    (dyad::ty(at) == types.deref_).then(|| Step::Pointee(super::pointer::deref_parts(at).0))
}

/// What the path to a place runs before the place is found.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ahead {
    /// A node run for its value: a map's key, how far a pointer steps, or the value the path starts
    /// from.
    Value(DyadPtr),
    /// A call of a finder, whose arguments but its receiver are run.
    Arguments { call: DyadPtr, finder: DyadPtr },
}

/// A path to a place: what runs before the place is found, or what that gave, a `T` for each, in
/// the order it runs.
pub(crate) struct Path<T> {
    pub ahead: Vec<T>,
    /// The outermost step whose running shows, which runs once after all of `ahead`, and which of
    /// `ahead` it takes. The path goes on from the address it gives, wherever the place lies by
    /// then.
    pub once: Option<(DyadPtr, std::ops::Range<usize>)>,
}

/// What the path `node` runs before its place is found: the keys, the value it starts from, the
/// indexes and how far each `p + k` steps. A name, a field and what a pointer in a place points at
/// are read as the place is found, and a call the program wrote for a place runs its body there
/// (›`a[k]` is an application, exactly as `a(k)`‹ [[R227]]). `ran` says which node of the path gave
/// its value already, and `shows` which function does what a caller sees. `None` where `node` is
/// itself the value a path would start from, which no place holds.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn path_of(
    types: &Core,
    node: DyadPtr,
    ran: impl Fn(DyadPtr) -> bool,
    shows: impl Fn(DyadPtr) -> bool,
) -> Option<Path<Ahead>> {
    if dyad::ty(node) == types.binding_ && types.is_storage(node) {
        return Some(Path { ahead: Vec::new(), once: None });
    }
    let (mut ahead, mut arguments, mut once) = (Vec::new(), Vec::new(), None);
    let whole = super::scope::value_node(types, node);
    for (at, goes) in path(types, node) {
        if ran(at) {
            ahead.push(Ahead::Value(at));
            break;
        }
        if dyad::ty(at) == types.hashmap.get {
            ahead.push(Ahead::Value(super::hashmap::key_of(at)));
        }
        let above = (at, ahead.len(), arguments.len());
        match goes {
            Goes::In(_) => {
                if super::slots::run_by(types, at).is_some_and(&shows) {
                    once.get_or_insert(above);
                }
            }
            Goes::By(_, bytes) => {
                if matches!(read_kind(types, bytes), Read::Executable(_)) {
                    arguments.push(Ahead::Value(bytes));
                }
            }
            Goes::Finds(finder) => {
                if shows(crate::parse::found_by(finder)) || is_handed_address(types, at, finder) {
                    once.get_or_insert(above);
                }
                arguments.push(Ahead::Arguments { call: at, finder });
            }
            Goes::Value if at == whole => return None,
            Goes::Value => ahead.push(Ahead::Value(at)),
            Goes::Place => {}
        }
    }
    let all = ahead.len() + arguments.len();
    ahead.extend(arguments.into_iter().rev());
    Some(Path { ahead, once: once.map(|(at, from, above)| (at, from..all - above)) })
}

/// The nodes [`path_of`] runs for the place `node`, in the order they run, each argument of a finder
/// but its receiver on its own.
///
/// # Safety
/// As [`path_of`].
pub(crate) unsafe fn ahead_of(types: &Core, node: DyadPtr) -> Option<Vec<DyadPtr>> {
    let mut nodes = Vec::new();
    for step in path_of(types, node, |_| false, |_| false)?.ahead {
        match step {
            Ahead::Value(node) => nodes.push(node),
            Ahead::Arguments { call, finder } => {
                let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
                nodes.extend(&args[usize::from(super::is_receiver(finder, 0))..]);
            }
        }
    }
    Some(nodes)
}

/// The path `node` with each node of `ran` as what stands for it once it ran, over its own nodes
/// elsewhere.
///
/// # Safety
/// As [`path_of`]; `ran` must pair nodes [`ahead_of`] gave with reduced dyads of their types.
pub(crate) unsafe fn path_over(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    ran: &[(DyadPtr, DyadPtr)],
) -> Result<DyadPtr, RunError> {
    let stood = |node| ran.iter().find(|&&(of, _)| of == node).map(|&(_, stood)| stood);
    let at = super::scope::value_node(types, node);
    if let Some(stood) = stood(node).or_else(|| stood(at)) {
        return Ok(stood);
    }
    let next = goes_on(types, at).next(at);
    let Some((layout, mut words)) = super::place::words_of(types, at) else { return Ok(node) };
    let mut changed = false;
    for word in &mut words {
        let over = match stood(*word) {
            Some(stood) => stood,
            None if Some(*word) == next => path_over(store, types, *word, ran)?,
            None => *word,
        };
        changed |= over != *word;
        *word = over;
    }
    if !changed {
        return Ok(node);
    }
    super::place::rebuild(store, types, at, layout, &words)
}

/// Whether the call `call` of `finder` hands it, besides the value it is called on, what may hold
/// an address, which it may then give again whatever moved: anything but a number or a text.
///
/// # Safety
/// `call` must be a call of the finder `finder` from the store.
unsafe fn is_handed_address(types: &Core, call: DyadPtr, finder: DyadPtr) -> bool {
    use super::numtype::{is_pointer_type, is_scalar_type};
    let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
    args.iter().skip(usize::from(super::is_receiver(finder, 0))).any(|&arg| {
        let ty = super::gate::under(output_type(types, arg));
        ty != types.string_ && (!is_scalar_type(ty) || is_pointer_type(ty))
    })
}

/// The addresses the path `node` goes on from wherever its place lies by then: the one it runs once
/// for, each that a value or a function gives from where nothing on the path says, and each that a
/// place keeps and only borrows. `shows` is as [`path_of`] takes it. `None` where that gives none.
///
/// # Safety
/// As [`path_of`].
pub(crate) unsafe fn addresses_kept(
    ends: &mut Ends,
    types: &Core,
    node: DyadPtr,
    shows: impl Fn(DyadPtr) -> bool,
) -> Option<Vec<DyadPtr>> {
    let once = path_of(types, node, |_| false, shows)?.once.map(|(call, _)| call);
    let mut kept = Vec::new();
    // Whether a function further along the path may follow a pointer that a place keeps.
    let mut asks = true;
    // Whether the step before follows `at` to a `dyad` that a name holds.
    let mut to_name = false;
    for (at, goes) in path(types, node) {
        let of_name = std::mem::take(&mut to_name);
        if once == Some(at) {
            kept.push(at);
            break;
        }
        match goes {
            Goes::In(_) if dyad::ty(at) == types.deref_ => {
                let pointer = super::binary::step_base(types, super::pointer::deref_parts(at).0);
                // `&` gives the address of a `dyad` only where a name holds it, which nothing
                // moves: stand-in for #794.
                to_name = super::gate::under(output_type(types, at)) == types.dyad_
                    && may_hold(ends, types, pointer).is_none();
                if !to_name && is_kept_pointer(types, pointer) {
                    kept.push(pointer);
                }
            }
            Goes::Value if super::numtype::is_pointer_type(output_type(types, at)) => kept.push(at),
            // An address the pass ran early for, which stands as what the run gave.
            Goes::Place
                if !of_name
                    && place_by(types, at, |_| None).is_none()
                    && super::numtype::is_pointer_type(output_type(types, at)) =>
            {
                kept.push(at);
            }
            Goes::Finds(_) if asks => {
                asks = may_hold(ends, types, at).is_none_or(|holders| holders.kept_in_call);
                if asks {
                    kept.push(at);
                }
            }
            _ => {}
        }
    }
    Some(kept)
}

/// Whether `pointer`, which a dereference on a path follows, is read from a place that keeps it and
/// only borrows what it points at.
///
/// # Safety
/// `pointer` must be a reduced dyad from the store whose type is a pointer type.
unsafe fn is_kept_pointer(types: &Core, pointer: DyadPtr) -> bool {
    let mut pointer = types.through(super::scope::value_node(types, pointer));
    while let Some(copied) = super::by_copy::handed_where_it_lies(types, pointer) {
        pointer = types.through(super::scope::value_node(types, copied));
    }
    matches!(place_by(types, pointer, |_| None), Some(Place::Itself))
        && !super::drop_model::is_owning_place(types, pointer)
}

/// Whether following the path `node` again finds its place wherever it lies by then, `holders` being
/// what [`holders`] gives for it, and `shows` as [`path_of`] takes it: the path starts at a name
/// whose own place it is, and no step goes through an address that the program took, which a place
/// keeps or a call gave.
///
/// # Safety
/// As `place_of`.
pub(crate) unsafe fn is_found_again(
    ends: &mut Ends,
    types: &Core,
    node: DyadPtr,
    holders: &Holders,
    shows: impl Fn(DyadPtr) -> bool,
) -> bool {
    !holders.kept_pointer
        && !holders.roots.iter().any(|&root| stands_for_any(types, root))
        && addresses_kept(ends, types, node, shows).is_some_and(|kept| kept.is_empty())
}

/// Whether the path `node` reads what another place holds before the arguments that follow it run,
/// so what those end it has already read: a node on it stands in `stood` for a place the pass has
/// read, or a pointer leads it out of a value that [`path_of`] runs ahead.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn reads_ahead(
    types: &Core,
    node: DyadPtr,
    stood: &HashMap<DyadPtr, DyadPtr>,
) -> bool {
    let mut leads_out = false;
    path(types, node).any(|(at, goes)| {
        leads_out |= dyad::ty(at) == types.deref_;
        stood.contains_key(&at) || leads_out && matches!(goes, Goes::Value)
    })
}

/// How a path goes on from one of its nodes.
#[derive(Clone, Copy)]
enum Goes {
    /// In this node ([`goes_on_in`]).
    In(DyadPtr),
    /// From this pointer, by this many bytes.
    By(DyadPtr, DyadPtr),
    /// Where this finder finds: in the value it is called on, where it takes one.
    Finds(DyadPtr),
    /// It starts here, with a value that no place holds.
    Value,
    /// It starts here otherwise.
    Place,
}

impl Goes {
    /// The node the path goes on in from `at`; `None` where it starts there.
    ///
    /// # Safety
    /// `self` must be how the path goes on from `at`.
    unsafe fn next(self, at: DyadPtr) -> Option<DyadPtr> {
        match self {
            Goes::In(node) | Goes::By(node, _) => Some(node),
            Goes::Finds(finder) => {
                super::is_receiver(finder, 0).then(|| *(dyad::value(at) as *const DyadPtr))
            }
            Goes::Value | Goes::Place => None,
        }
    }
}

/// The nodes the path `node` goes through, from the place it gives to where it starts, each with
/// how it goes on.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn path(types: &Core, node: DyadPtr) -> impl Iterator<Item = (DyadPtr, Goes)> + '_ {
    let mut next = Some(node);
    std::iter::from_fn(move || {
        let at = super::scope::value_node(types, next.take()?);
        let goes = goes_on(types, at);
        next = goes.next(at);
        Some((at, goes))
    })
}

/// How the path to a place goes on from `at`, a node on it.
///
/// # Safety
/// `at` must be a reduced dyad from the store.
unsafe fn goes_on(types: &Core, at: DyadPtr) -> Goes {
    if let Some(node) = goes_on_in(types, at) {
        return Goes::In(node);
    }
    let Read::Executable(does) = read_kind(types, at) else { return Goes::Place };
    if let Some((pointer, bytes)) = super::binary::step_of(types, at) {
        return Goes::By(pointer, bytes);
    }
    match does {
        Dispatch::Call(finder) if crate::parse::is_finder(finder) => Goes::Finds(finder),
        _ => Goes::Value,
    }
}

/// What `at`, a node on the path to a place, finds its own place through: what it hands on, the
/// place it gives the address of, or the value it reaches into. `None` where a path starts, and at
/// a call.
///
/// # Safety
/// `at` must be a reduced dyad from the store.
unsafe fn goes_on_in(types: &Core, at: DyadPtr) -> Option<DyadPtr> {
    let ty = dyad::ty(at);
    if ty == types.deref_ {
        return Some(super::pointer::deref_parts(at).0);
    }
    if ty == types.hashmap.get {
        return Some(super::hashmap::map_of(at));
    }
    super::by_copy::handed_where_it_lies(types, at)
        .or_else(|| super::pointer::lent_where_it_lies(types, at))
        .or_else(|| super::slots::enters_from(types, at))
        .or_else(|| super::union::enters_from(types, at))
        .or_else(|| super::this::reads_into(types, at))
        .or_else(|| super::dyad_place::reaches_into(types, at))
}

/// The node every word meets a place as: `node` itself, or for a call that ends in a
/// dereference, that dereference, or for a field read through a `read` that gives `void!`, the
/// field it reads, which runs no slot. `None` when `node` is no place.
///
/// # Safety
/// As `place_of`.
pub unsafe fn place_node(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> Result<Option<DyadPtr>, RunError> {
    if let Some(field) = super::slots::failing_field(types, node) {
        return Ok(Some(field));
    }
    match place_of(types, node) {
        None => Ok(None),
        Some(Place::Itself) => Ok(Some(node)),
        Some(Place::Call(call)) => call_place(store, types, call).map(Some),
    }
}

/// What a `.` or a `[…]` that goes on along a path takes `node` as: the dereference a call that
/// ends in one stands for, so the path reads and writes where the call's body points and the
/// call hands nothing back; any other node is itself.
///
/// # Safety
/// As `place_of`.
pub unsafe fn on_path(store: &mut Store, types: &Core, node: DyadPtr) -> Result<DyadPtr, RunError> {
    match call_tail(types, node, |callee| end_of(types, callee)) {
        Some(call) => call_place(store, types, call),
        None => Ok(node),
    }
}

/// The call's dereference, over a call of a copy of the callee whose body yields the address
/// where the original reads through it: the body runs with the call's arguments, bounds
/// check included, and the place is where its dereference points.
///
/// # Safety
/// `call` must come from [`place_of`].
pub unsafe fn call_place(
    store: &mut Store,
    types: &Core,
    call: CallTail,
) -> Result<DyadPtr, RunError> {
    use crate::parse::{FN_BCODE, FN_BODY, FN_FINDS, FN_OUTPUT, FN_SLOTS};
    let End { body, tail, line } = call.end;
    let (address, pointee, offset) = super::pointer::deref_parts(tail);
    let body = match line {
        None => address,
        Some(i) => {
            let mut lines = super::array::items(super::scope::exprs_array(body)).to_vec();
            lines[i] = address;
            super::scope::with_exprs(store, types, body, &lines)
        }
    };
    let fields = dyad::value(call.callee) as *const DyadPtr;
    let mut record: Vec<DyadPtr> = (0..FN_SLOTS).map(|k| *fields.add(k)).collect();
    // The address keeps the gates of what it points at, so `&` and `=` of the place read them.
    let target = output_type(types, address);
    let gated = match super::numtype::is_pointer_type(target) {
        true => super::numtype::gated_pointee_of(target),
        false => pointee,
    };
    let gated = if super::gate::under(gated) == pointee { gated } else { pointee };
    record[FN_OUTPUT] = super::pointer::make_pointer_type(store, types, gated)?;
    record[FN_BODY] = body;
    record[FN_BCODE] = std::ptr::null_mut();
    record[FN_FINDS] = call.callee;
    let finder = store.alloc_words(dyad::ty(call.callee), &record);
    let args = crate::parse::null_terminated(dyad::value(call.call) as *const DyadPtr);
    let found = crate::parse::build_call(store, finder, args);
    let field = super::pointer::field_of(tail);
    Ok(super::pointer::build_field_deref(store, types, found, pointee, offset as usize, field))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::{array, by_copy, declare, Core};
    use crate::parse::{Parser, ScopeStack};
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    /// Parse `src` in a fresh core and return the sequence's items, with the index they resolve in.
    fn parse_seq(src: &str) -> (Store, RegexTrie, Core, Vec<DyadPtr>) {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let seq = {
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
            p.parse_sequence().unwrap()
        };
        // SAFETY: a sequence node's first slot is its expression array.
        let exprs = unsafe { array::items(*(dyad::value(seq) as *const DyadPtr)).to_vec() };
        (store, trie, core, exprs)
    }

    #[test]
    fn every_identity_is_an_identity() {
        // Every root and everything classified by it.
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let types = &core;
        // SAFETY: all handles are identities Core::build just allocated.
        unsafe {
            for id in [
                core.type_,
                core.fn_type,
                core.scope,
                core.binding_,
                core.i32_,
                core.bool_,
                core.void_,
                core.string_,
                core.rational,
                core.dyad_,
                core.plus,
                core.direction,
            ] {
                assert_eq!(read_kind(types, id), Read::Identity, "{id:p}");
            }
            for value in [types.left_, types.right_] {
                assert_eq!(read_kind(types, value), Read::Scalar(NumType::I32), "{value:p}");
            }
            for &n in &types.numtypes {
                assert_eq!(read_kind(types, n), Read::Identity);
            }
        }
    }

    #[test]
    fn places_read_by_their_type_and_values_by_their_kind() {
        let (_store, _trie, core, exprs) = parse_seq(
            "x := i32 5,\n\
             p := &x,\n\
             a := type,\n\
             d := dyad,\n\
             w := type ( y := i64 ),\n\
             q := w(7),\n\
             f := fn (n := i32, b := dyad) -> i32 ( n ),\n\
             e7 := true,\n\
             e8 := 5,\n\
             e9 := «hi»,\n\
             # prose\n\
             e11 := w.scope,\n\
             e12 := x + i32 2,\n\
             e13 := f(1, 2)",
        );
        let types = &core;
        // SAFETY: every node was just parsed into `_store`, which is alive.
        unsafe {
            let exprs: Vec<DyadPtr> = exprs
                .iter()
                .enumerate()
                .map(|(i, &e)| if matches!(i, 7..=9 | 11..=13) { declare::rhs_of(e) } else { e })
                .collect();
            // The place is behind the binding's initializer store or construction.
            let declared = |i: usize| {
                let d = declare::declared_of(exprs[i]);
                if crate::identities::mint::origin(dyad::ty(d)) == core.assign {
                    types.through(crate::identities::operands(d).0)
                } else if dyad::ty(d) == core.construct_ {
                    *(dyad::value(d) as *const DyadPtr)
                } else {
                    d
                }
            };
            assert_eq!(read_kind(types, declared(0)), Read::Scalar(NumType::I32));
            assert!(types.is_storage(declared(0)));
            assert_eq!(read_kind(types, declared(1)), Read::Pointer(core.i32_));
            assert_eq!(read_kind(types, declared(2)), Read::Container(core.type_));
            assert_eq!(read_kind(types, declared(3)), Read::Container(core.dyad_));
            assert_eq!(read_kind(types, declared(4)), Read::Identity);
            assert_eq!(read_kind(types, declared(5)), Read::Aggregate);
            let f = declared(6);
            assert_eq!(read_kind(types, f), Read::Node);
            let input = *(dyad::value(f) as *const DyadPtr).add(crate::parse::FN_INPUT);
            let mut params = ScopeStack::new();
            params.push(meta::record_scope_of(input));
            let param = |name: &str| params.resolve(&_trie, name).unwrap().binding;
            assert_eq!(read_kind(types, param("n")), Read::Scalar(NumType::I32));
            assert_eq!(read_kind(types, param("b")), Read::Container(core.dyad_));
            assert_eq!(types.frame_of(param("b")), Some((crate::binding::Frame::Call(f), 4)));
            assert_eq!(read_kind(types, exprs[7]), Read::Scalar(NumType::I32));
            assert!(!types.is_storage(exprs[7]), "a literal is no storage");
            assert_eq!(read_kind(types, exprs[8]), Read::Rational);
            assert_eq!(read_kind(types, exprs[9]), Read::Node);
            assert_eq!(read_kind(types, exprs[10]), Read::Unit);
            assert_eq!(read_kind(types, exprs[11]), Read::Address);
            match read_kind(types, exprs[12]) {
                Read::Executable(Dispatch::Leaf(leaf)) => assert!(callable::is_callable(leaf)),
                other => panic!("a `+` application reads as its leaf, got {other:?}"),
            }
            assert_eq!(read_kind(types, exprs[13]), Read::Executable(Dispatch::Call(f)));
            // A line that is `?` alone is code not written yet, so `?` is read by its spelling.
            let mut root = ScopeStack::new();
            root.push(core.root_scope);
            let unknown = root.resolve(&_trie, "?").unwrap().binding;
            assert_eq!(read_kind(types, unknown), Read::Identity);
        }
    }

    #[test]
    fn a_node_of_a_run_type_is_a_call_of_its_function_and_a_leafless_record_is_named() {
        let (mut store, _trie, core, exprs) = parse_seq(
            "pw := type (\n\
                 a := i32, b := i32, output_type := static type i32, run := static pub fn () -> output_type ( a ),\n\
                 parse_rank := static pub (*.parse_rank + 1),\n\
                 associativity := static pub right,\n\
                 parse := static pub fn (tape := parsing_tape) -> void! (\n\
                     tape[0].type = pw, tape[0].a = tape[-1],\n\
                     tape[0].b = tape[1],\n\
                     tape.is_constructed[0] = true,\n\
                     tape.remove(1),\n\
                     tape.remove(-1)\n\
                 )\n\
             ),\n\
             x := i32 2,\n\
             x pw 3",
        );
        let types = &core;
        // SAFETY: nodes just parsed; the hand-built node below is well-formed.
        unsafe {
            let pw = declare::declared_of(exprs[0]);
            assert_eq!(read_kind(types, pw), Read::Identity);
            let spec = crate::identities::run_body::spec_of(exprs[2]);
            assert!(!spec.is_null());
            assert_eq!(read_kind(types, exprs[2]), Read::Executable(Dispatch::Call(spec)));
            // A node of `+` itself, no mint of it, has no operation to run.
            let leafless = store.alloc_words(core.plus, &[exprs[2], exprs[2]]);
            assert_eq!(read_kind(types, leafless), Read::Executable(Dispatch::None));
        }
    }

    #[test]
    fn a_binding_laid_out_in_a_frame_is_the_storage_and_reads_by_its_type() {
        use crate::binding::{Binding, Frame};
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let name = crate::identities::string::build_text(&mut store, core.string_, b"n");
        let mut bind = |dyad: DyadPtr| {
            Binding::alloc(&mut store, core.binding_, Binding::new(dyad, core.root_scope, name))
        };
        let (top, alias, local, bare, boxed, field) = (
            bind(std::ptr::null_mut()),
            bind(core.i32_),
            bind(std::ptr::null_mut()),
            bind(std::ptr::null_mut()),
            bind(std::ptr::null_mut()),
            bind(std::ptr::null_mut()),
        );
        let f = store.alloc_words(core.fn_type, &[std::ptr::null_mut(); crate::parse::FN_SLOTS]);
        let field_node = crate::identities::hole::build(
            &mut store,
            core.unknown,
            core.i32_,
            std::ptr::null_mut(),
        );
        let off = store.arena_alloc(4);
        // SAFETY: every handle was just minted into `store`, which outlives the reads.
        unsafe {
            Binding::lay_out(top, core.i32_, core.root_scope, off);
            Binding::lay_out(local, core.i32_, f, 8);
            Binding::lay_out(bare, std::ptr::null_mut(), f, 16);
            Binding::lay_out(boxed, core.type_, core.root_scope, 8);
            Binding::set_dyad(field, field_node);
            Binding::set_field_offset(field, core.i32_, 4);
            // Storage stands as itself, its type the declared one, its bytes in its frame.
            assert_eq!(core.through(top), top);
            assert_eq!(core.type_of(top), core.i32_);
            assert!(core.is_storage(top));
            assert_eq!(core.frame_of(top), Some((Frame::Root, off)));
            assert_eq!(read_kind(&core, top), Read::Scalar(NumType::I32));
            assert_eq!(core.frame_of(local), Some((Frame::Call(f), 8)));
            assert_eq!(read_kind(&core, local), Read::Scalar(NumType::I32));
            assert_eq!(read_kind(&core, bare), Read::Container(std::ptr::null_mut()));
            assert_eq!(read_kind(&core, boxed), Read::Container(core.type_));
            // A name for an identity hops to it; a field's binding is no storage of its own.
            assert_eq!(core.through(alias), core.i32_);
            assert!(!core.is_storage(alias));
            assert_eq!(read_kind(&core, alias), Read::Identity);
            assert_eq!(core.through(field), field_node);
            assert_eq!(core.frame_of(field), None);
            assert_eq!(core.type_of(field), core.i32_);
            // The binding type lays its own fields out, `frame` and `offset` among them.
            let fields = array::items(meta::record_fields_of(core.binding_));
            assert_eq!(fields.len(), 8);
            let mut scope = ScopeStack::new();
            scope.push(meta::record_scope_of(core.binding_));
            for (name, at) in [("dyad", 0), ("lex_rank", 40), ("frame", 48), ("offset", 56)] {
                let r = scope.resolve(&trie, name).unwrap();
                assert_eq!(Binding::read(r.binding).offset, at, "{name}");
                assert_eq!(Binding::read(r.binding).frame, core.binding_, "{name}");
            }
        }
    }

    #[test]
    fn a_value_word_is_never_read_for_a_mark() {
        // A node whose value word carries bits 63, 62 and 47 is read by its type alone: the
        // word is never followed.
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let bits: *mut u8 = std::ptr::without_provenance_mut((1 << 63) | (1 << 62) | (1 << 47));
        let i64_ = core.numtypes[NumType::I64 as usize];
        let mut marked = |ty: DyadPtr| store.alloc_head(ty, bits);
        let (n, t, d, r) =
            (marked(i64_), marked(core.type_), marked(core.dyad_), marked(core.rational));
        // SAFETY: the nodes were just minted; `read_kind` reads only their type slots.
        unsafe {
            assert_eq!(read_kind(&core, n), Read::Scalar(NumType::I64));
            assert_eq!(read_kind(&core, t), Read::Identity);
            assert_eq!(read_kind(&core, d), Read::Address);
            assert_eq!(read_kind(&core, r), Read::Rational);
            assert!(!core.is_storage(n) && !core.is_storage(t));
        }
    }

    #[test]
    fn a_place_is_a_name_a_field_path_a_dereference_a_cell_or_a_call_that_ends_in_one() {
        let (mut store, _trie, core, exprs) = parse_seq(
            "point := type ( x := pub i32, y := i32 ),\n\
             v := mut point (1, 2),\n\
             x := i32 1,\n\
             a := &x,\n\
             get := fn (p := @i32) -> i32 ( p@ ),\n\
             seven := fn () -> i32 ( 7 ),\n\
             early := fn (p := @i32) -> i32 ( return p@ ),\n\
             kept := fn (p := @i32) -> i32 ( q := dyad (i32 2), p@ ),\n\
             e8 := v.x,\n\
             e9 := a@,\n\
             e10 := get(a),\n\
             e11 := seven(),\n\
             e12 := early(a),\n\
             e13 := kept(a),\n\
             e14 := 5,\n\
             e15 := a + 1,\n\
             e16 := v.:lex_rank,\n\
             e17 := get(try alloc 1 of i32 3),\n\
             @i32 ?",
        );
        let types = &core;
        // SAFETY: every node was just parsed into `store`, which is alive.
        unsafe {
            let exprs: Vec<DyadPtr> = exprs
                .iter()
                .enumerate()
                .map(|(i, &e)| if (8..=17).contains(&i) { declare::rhs_of(e) } else { e })
                .collect();
            let a = declare::binding_of(exprs[3]);
            assert_eq!(place_of(types, a), Some(Place::Itself), "a name");
            assert_eq!(place_of(types, exprs[8]), Some(Place::Itself), "a field path");
            assert_eq!(place_of(types, exprs[9]), Some(Place::Itself), "a dereference");
            assert!(matches!(place_of(types, exprs[10]), Some(Place::Call(_))));
            let place =
                place_node(&mut store, types, exprs[10]).ok().flatten().expect("a call place");
            assert_eq!(dyad::ty(place), types.deref_, "met as the dereference it ends in");
            let (found, pointee, _) = super::super::pointer::deref_parts(place);
            assert_eq!(pointee, core.i32_);
            // The copy of the callee yields the address its body reads through.
            let finder = dyad::ty(found);
            let output = *(dyad::value(finder) as *const DyadPtr).add(crate::parse::FN_OUTPUT);
            assert_eq!(numtype::pointee_of(output), core.i32_);
            for (k, what) in [
                (11, "a call ending in a literal"),
                (12, "a call whose body holds a `return`"),
                (13, "a call whose body holds a teardown of its own"),
                (14, "a literal"),
                (15, "an arithmetic value"),
                (16, "a binding's own field"),
                (17, "a call that frees what it holds as it returns"),
                (18, "a hole"),
            ] {
                assert_eq!(place_of(types, exprs[k]), None, "{what}");
                assert_eq!(place_node(&mut store, types, exprs[k]), Ok(None), "{what}");
            }
            assert!(is_lex_rank_field(types, exprs[16]));
            assert!(!is_lex_rank_field(types, exprs[8]));
            assert!(
                matches!(read_kind(types, exprs[17]), Read::Executable(Dispatch::Call(_))),
                "the call that holds its argument is a call of `get`, a place but for what it holds"
            );
        }
    }

    #[test]
    fn a_place_of_a_type_is_sized_by_the_same_rule() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let types = &core;
        // SAFETY: all handles are identities Core::build just allocated.
        unsafe {
            assert_eq!(place_layout(types, core.i32_), Some((Read::Scalar(NumType::I32), 4)));
            assert_eq!(place_layout(types, core.bool_), Some((Read::Scalar(NumType::I32), 4)));
            assert_eq!(
                place_layout(types, types.numtypes[NumType::F64 as usize]),
                Some((Read::Scalar(NumType::F64), 8))
            );
            assert_eq!(place_layout(types, core.type_), Some((Read::Container(core.type_), 8)));
            assert_eq!(place_layout(types, core.dyad_), Some((Read::Container(core.dyad_), 8)));
            assert_eq!(place_layout(types, core.rational), Some((Read::Rational, 16)));
            assert_eq!(place_layout(types, core.string_), Some((Read::Container(core.string_), 8)));
            for t in [core.void_, core.comment_, core.plus, core.fn_type] {
                assert_eq!(place_layout(types, t), None, "{t:p}");
            }
            assert_eq!(place_layout(types, std::ptr::null_mut()), None);
        }
        let (_store, _trie, core, exprs) = parse_seq(
            "w := type ( x := i64, y := i64 ),\n\
             c := type ( a := i32, run := static pub fn () -> void ( print «{a}» ) )",
        );
        let types = &core;
        // SAFETY: the declared identities were just parsed.
        unsafe {
            let w = declare::declared_of(exprs[0]);
            assert_eq!(place_layout(types, w), Some((Read::Aggregate, 16)));
            let c = declare::declared_of(exprs[1]);
            assert_eq!(place_layout(types, c), None);
            assert_eq!((by_copy::place_width(types, c), place_align(types, c)), (4, 4));
        }
    }

    #[test]
    fn a_place_of_a_type_no_layout_reads_takes_its_records_extent() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let types = &core;
        // SAFETY: all handles are identities Core::build or this test allocated.
        unsafe {
            let extent = |t| (by_copy::place_width(types, t), place_align(types, t));
            for t in [core.fn_type, core.scope, core.square_brackets, core.relation] {
                assert_eq!(place_layout(types, t), None, "{t:p}");
                assert_eq!(record_extent(types, t), (8, 8), "{t:p}");
                assert_eq!(extent(t), (8, 8), "{t:p}");
            }
            for t in [core.void_, core.if_, core.plus] {
                assert_eq!(extent(t), (0, 1), "a type whose fields take no bytes: {t:p}");
            }
            assert_eq!(extent(std::ptr::null_mut()), (8, 8), "a bracket parameter's slot");
            let unbuilt = store.alloc_leaf(core.type_);
            assert_eq!(extent(unbuilt), (0, 1), "a type node with no record yet");
            // A kind `place_layout` reads no place of, so only the record says how wide one is.
            let record = meta::record(&mut store, meta::CALLABLE_TAG, meta::prec::INERT);
            let t = store.alloc_head(core.type_, record);
            assert_eq!(place_layout(types, t), None);
            meta::keep_extent(t, meta::Extent { size_bytes: 24, align: 4 });
            assert_eq!(extent(t), (24, 4));
        }
    }

    #[test]
    fn a_place_of_a_type_with_no_value_to_hold_holds_no_node() {
        let (_store, _trie, core, exprs) = parse_seq(
            "q := type ( parse := static fn (tape := parsing_tape) -> void! ( \
             tape.is_constructed[0] = true ) ),\n\
             e := type ( )",
        );
        let types = &core;
        // SAFETY: the declared identities were just parsed.
        unsafe {
            let q = declare::declared_of(exprs[0]);
            assert!(meta::value_is_node(q));
            let e = declare::declared_of(exprs[1]);
            for t in [q, e] {
                assert_eq!(place_layout(types, t), Some((Read::Aggregate, 0)), "{t:p}");
                assert_eq!(record_extent(types, t), (0, 1), "{t:p}");
            }
        }
    }

    #[test]
    fn a_place_of_a_type_that_fills_free_holds_its_address_with_no_fields() {
        let (_store, _trie, core, exprs) = parse_seq(
            "nb := type ( free := static pub fn () -> void ( print «freed» ) ),\n\
             t := type ( a := pub u8, b := pub nb, free := static pub fn () -> void ( print «t» ) )",
        );
        let types = &core;
        // SAFETY: the declared identities were just parsed.
        unsafe {
            let nb = declare::declared_of(exprs[0]);
            assert_eq!(place_layout(types, nb), Some((Read::Behind(nb), 8)));
            assert_eq!(record_extent(types, nb), (8, 8));
            let t = declare::declared_of(exprs[1]);
            assert_eq!(meta::block_bytes_of(t), 16, "a field of `nb` beside a `u8`");
            assert_eq!(record_extent(types, t), (8, 8));
        }
    }

    #[test]
    fn a_place_is_aligned_as_c_aligns_it() {
        let (_store, _trie, core, exprs) = parse_seq(
            "n := type ( a := u8, b := i64, c := u8 ),\n\
             h := type ( a := u8, b := u16 ),\n\
             o := type ( c := u8, d := h ),\n\
             e := type ( ),\n\
             k := type ( a := u8, m := hashmap i32 -> i32 ? )",
        );
        let types = &core;
        // SAFETY: the handles are identities Core::build allocated or the program declared.
        unsafe {
            let u8_ = types.numtypes[NumType::U8 as usize];
            let scalars = [(u8_, 1), (core.i32_, 4), (core.bool_, 4), (core.rational, 8)];
            for (t, align) in scalars.into_iter().chain([(core.type_, 8), (core.string_, 8)]) {
                assert_eq!(place_align(types, t), align, "{t:p}");
            }
            assert_eq!(place_align(types, std::ptr::null_mut()), 8);
            let offsets = |k: usize| {
                let t = declare::declared_of(exprs[k]);
                let at: Vec<usize> =
                    crate::identities::instance::field_offsets(t).map(|(_, at)| at).collect();
                (at, meta::size_bytes_of(t), place_align(types, t))
            };
            assert_eq!(offsets(0), (vec![0, 8, 16], 24, 8));
            assert_eq!(offsets(1), (vec![0, 2], 4, 2));
            assert_eq!(offsets(2), (vec![0, 2], 6, 2), "a record inside one takes its alignment");
            assert_eq!(offsets(3), (vec![], 0, 1));
            assert_eq!(offsets(4), (vec![0, 8], 16, 8), "a map's bytes are one pointer");
        }
    }

    /// A place of a type reads by what the type's record holds when it is read: a `parse` or a
    /// `run` written into the record after the type is laid out decides it from then on, and a
    /// debug build checks the kept entry against the record at every read.
    #[test]
    fn a_place_reads_by_what_its_type_holds_after_a_later_write() {
        let (_store, _trie, core, exprs) =
            parse_seq("w := type ( y := i64 ),\nf := fn (tape := parsing_tape) -> void! ( )");
        let types = &core;
        // SAFETY: `w` is a record type the program declared and `f` a `fn` node of it, a `parse`
        // line's value; neither is called.
        unsafe {
            let w = declare::declared_of(exprs[0]);
            let f = declare::declared_of(exprs[1]);
            assert_eq!(crate::identities::mint::origin(dyad::ty(f)), core.fn_type);
            assert_eq!(place_layout(types, w), Some((Read::Aggregate, 8)));
            meta::install_constructor(w, f);
            assert_eq!(place_layout(types, w), Some((Read::Container(w), 8)));
            meta::install_run_body(w, f);
            assert_eq!(place_layout(types, w), None, "a node of a type with a run is a call");
        }
    }

    /// A node runs by what its type's record holds when it is read: a run kept as one instruction
    /// after a node of the type exists makes that node run the instruction's operation, as the
    /// nodes of `+` over two `i32` do.
    #[test]
    fn a_node_runs_by_what_its_type_holds_after_a_later_write() {
        let (mut store, _trie, core, exprs) =
            parse_seq("w := type ( y := i64 ),\ns := mut i32 0,\ns + s");
        let types = &core;
        // SAFETY: `w` is a record type the program declared, with no run, and `s + s` a node of
        // the record type `+` is over two `i32`, whose run is one instruction; no node is run.
        unsafe {
            let w = declare::declared_of(exprs[0]);
            let node = store.alloc_head(w, std::ptr::null_mut());
            assert_eq!(read_kind(types, node), Read::Aggregate);
            let plus = dyad::ty(exprs[2]);
            assert!(meta::is_record_type(plus), "{:?}", read_kind(types, exprs[2]));
            let instruction = meta::instruction_of(plus);
            assert!(!instruction.is_null(), "`+` keeps its run as one instruction");
            meta::keep_instruction(w, instruction);
            let runs = read_kind(types, exprs[2]);
            assert!(matches!(runs, Read::Executable(Dispatch::Leaf(_))), "{runs:?}");
            assert_eq!(read_kind(types, node), runs);
        }
    }

    /// A node whose type word is a value calls it where the value's type says its values are
    /// called, as the type holds it when the node is read: a function's call does, and a node
    /// over a value of a type made so after the node exists does from then on.
    #[test]
    fn a_node_over_a_value_calls_it_once_the_values_type_says_so() {
        let (mut store, _trie, core, exprs) = parse_seq("f := fn () -> i32 ( 1 ),\nf()");
        let types = &core;
        // SAFETY: `f` is the function the program declared and `f()` its call; `t` is a type this
        // test lays, `v` a value of it and `node` a node over `v`; no node is run.
        unsafe {
            let f = declare::declared_of(exprs[0]);
            assert_eq!(crate::identities::mint::origin(dyad::ty(f)), core.fn_type);
            assert_eq!(read_kind(types, f), Read::Node);
            assert_eq!(read_kind(types, exprs[1]), Read::Executable(Dispatch::Call(f)));
            let record = meta::record(&mut store, meta::CALLABLE_TAG, meta::prec::INERT);
            let t = store.alloc_head(core.type_, record);
            let v = store.alloc_words(t, &[core.i32_]);
            let node = store.alloc_head(v, std::ptr::null_mut());
            assert_eq!(read_kind(types, node), Read::Undefined);
            meta::keep_values_called(t);
            assert_eq!(read_kind(types, node), Read::Executable(Dispatch::Call(v)));
            assert_eq!(read_kind(types, v), Read::Unit);
        }
    }
}
