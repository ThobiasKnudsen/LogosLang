// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a `dyad ?` place holds: a value that is no node is written into a new node `[T | bytes]`
//! on the heap, which the place owns and frees, with the value's own end unless it borrows the
//! value, when a write replaces it and when its life ends; a value that is itself a node the store
//! keeps, such as a list, is held by that node's address; a node of the graph that holds no value
//! is held as it is and never freed; and the one read of the node a `dyad` value no name holds
//! gives, wherever a value is read from it. ›A `dyad ?` place is transparent: a placeholder for a
//! new node of any type‹ [[R293]].

use cranelift_codegen::ir::Value;

use super::assign::{handed_type, load, lower_load, lower_take, put, take};
use super::callable::{self, Callables};
use super::drop_model::{
    build_hold, end_of_type, heap_alloc, heap_free, teardown_of, teardown_of_type, Teardown,
};
use super::place::{At, Made, Placed};
use super::read::{carry_of, place_layout, Carry, Read};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad::{self, DyadPtr, PAYLOAD_OFFSET};
use crate::parse::{Assoc, ParseError};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct DyadPlaceIds {
    /// `[value, from, borrows, op, output_type]`: a new node of type `from` holding `value`; with
    /// `from` `dyad`, a copy of the node another `dyad ?` place holds, where that place owns it;
    /// `borrows` is non-null where a name holds `value`, which the node then ends without.
    pub new_node: DyadPtr,
    pub new_node_leaf: DyadPtr,
    /// `[value, into, own, lossy, exact, op, output_type]`: the value of type `into` read out of the
    /// node `value` gives; `own` is `own` where `value` is made there, and the read moves the
    /// value out and frees that node unless the line holds it, and `into` where another owns the
    /// node and the value is taken, which the run refuses; `lossy` is non-null where the node
    /// lands in `into` as in `into lossy (…)`; `exact` is non-null where a node of another type is
    /// refused, not converted ([`read_exactly`]).
    pub read: DyadPtr,
    pub read_leaf: DyadPtr,
    /// `[place, type, op, output_type]`: the record of `type` the `dyad` place `place` holds,
    /// reached through the place each time the line runs: a plain record's bytes, which lie in the
    /// node, and a record whose values are nodes, that node.
    pub reach: DyadPtr,
    pub reach_leaf: DyadPtr,
    /// `[node, own, op, output_type, start]`: a new copy of the node reached by path whose address
    /// `node` gives, as a `dyad`; `own` is non-null where the one that takes the copy ends it,
    /// null where nothing ends what the place takes; `start` as in `reached`.
    pub copy: DyadPtr,
    pub copy_leaf: DyadPtr,
    /// `[node, read, start]`: the node a path reached, standing where the path is written; every
    /// read sees through it to `read`, what reading `node` gives ([`build_reached`]), and a
    /// `dyad ?` place takes a copy of `node` ([`land`]). `start` is the type of what the path
    /// starts at: `binding_` at a name's own line, `parsing_tape` at a node the pass read off the
    /// tape, null anywhere else.
    pub reached: DyadPtr,
    /// `[pointer, op, output_type]`: the dyad whose address the `@dyad` `pointer` gives, as a
    /// `dyad` ([`build_pointed`]).
    pub pointed: DyadPtr,
    pub pointed_leaf: DyadPtr,
}

/// No spelling: the landing in a `dyad ?` place builds the new node, a read of a `dyad` value
/// the read.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> DyadPlaceIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["value", "from", "borrows", "op", "output_type"],
        &["value"],
    );
    let new_node = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `new_node` carries the record built above, whose roles name `value`.
    unsafe {
        meta::mark_own(new_node);
        meta::install_takes(new_node, &["value"]);
    }
    cx.lower.insert(new_node, lower_new_node);
    let new_node_leaf = callable::mint_native(cx.store, cs.callable, run_new_node, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["value", "into", "own", "lossy", "exact", "op", "output_type"],
        &["value", "into"],
    );
    let read = cx.store.alloc_head(cx.type_, record);
    // SAFETY: as above.
    unsafe { meta::install_takes(read, &["value"]) };
    cx.lower.insert(read, lower_read);
    let read_leaf = callable::mint_native(cx.store, cs.callable, run_read, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["place", "type", "op", "output_type"],
        &["place"],
    );
    let reach = cx.store.alloc_head(cx.type_, record);
    let reach_leaf = callable::mint_native(cx.store, cs.callable, run_reach, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["node", "own", "op", "output_type", "start"],
        &["node"],
    );
    let copy = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(copy, lower_copy);
    let copy_leaf = callable::mint_native(cx.store, cs.callable, run_copy, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["node", "read", "start"],
        &["node"],
    );
    let reached = cx.store.alloc_head(cx.type_, record);
    cx.placings.insert(reached, place_reached);
    cx.placings.insert(copy, place_copy);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["pointer", "op", "output_type"],
        &["pointer"],
    );
    let pointed = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(pointed, lower_pointed);
    let pointed_leaf = callable::mint_native(cx.store, cs.callable, run_pointed, cs.seed_native);
    DyadPlaceIds {
        new_node,
        new_node_leaf,
        read,
        read_leaf,
        reach,
        reach_leaf,
        copy,
        copy_leaf,
        reached,
        pointed,
        pointed_leaf,
    }
}

/// `pointer@` of an `@dyad`: the dyad whose address `pointer` gives when the line runs, as a
/// `dyad`. It is no place, since what lies at that address is the dyad and no place that holds one
/// (›A `dyad ?` place is transparent: a placeholder for a new node of any type‹ [[R293]]).
pub(crate) fn build_pointed(store: &mut Store, types: &Core, pointer: DyadPtr) -> DyadPtr {
    let ids = types.dyad_place;
    store.alloc_words(ids.pointed, &[pointer, ids.pointed_leaf, types.dyad_])
}

/// The pointer `node` reads a dyad through, where it is [`build_pointed`]'s; `None` for any other
/// node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn pointed_through(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.dyad_place.pointed).then(|| *(dyad::value(node) as *const DyadPtr))
}

/// What gave a node its reader has: of a type whose values are nodes, an address reaches the value
/// itself, wherever it lies, and a place may hold a node it made for that value ([`value_in`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GivenBy {
    Address,
    Place,
}

/// What gives the node that running `node` gives: an address where every path through a block or an
/// `if` ends in one read through ([`build_pointed`]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn given_by(types: &Core, node: DyadPtr) -> GivenBy {
    let mut every = true;
    each_given(types, node, &mut |pointer| every &= pointer.is_some());
    if every {
        GivenBy::Address
    } else {
        GivenBy::Place
    }
}

/// Whether what `node` gives is only read, some path through a block or an `if` ending in a read
/// through an `@dyad` that is no `@mut dyad` (›A pointer points at a gated type: `&a` of a
/// `mut i32` is `@ mut i32`, and `mut` before a pointer gates the pointer itself‹ [[R382]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn only_read(types: &Core, node: DyadPtr) -> bool {
    let mut only_read = false;
    each_given(types, node, &mut |pointer| {
        // SAFETY: the pointer of a read through is a reduced dyad from the store.
        only_read |= pointer.is_some_and(|p| unsafe { !super::pointer::writes_where(types, p) });
    });
    only_read
}

/// Tells `each` what every path through `node` reads its value through, `None` for a value no
/// address gives.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn each_given(types: &Core, node: DyadPtr, each: &mut dyn FnMut(Option<DyadPtr>)) {
    let mut value = super::gate::value_under(node);
    if !super::flow::passes_value(types, value) {
        return each(pointed_through(types, value));
    }
    // A walk fails only where `each` does, and this one never does.
    let _ = super::flow::walk(types, &mut value, &mut |slot: *mut DyadPtr| {
        // SAFETY: the walk hands on only a slot that holds a reduced dyad from the store.
        each(unsafe { pointed_through(types, super::gate::value_under(*slot)) });
        Ok(())
    });
}

fn run_pointed(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_pointed`.
    let held = unsafe { rt.run(*(dyad::value(node) as *const DyadPtr)) }?;
    if held == 0 {
        return Err(RunError::NullPointer);
    }
    Ok(held)
}

fn lower_pointed(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_pointed`.
    let held = unsafe { lw.lower(*(dyad::value(node) as *const DyadPtr)) }?;
    lw.guard_non_null(held, cranelift_codegen::ir::types::I64, |_| Ok(held))
}

/// `node`, a node a path reached, as it stands where the path is written: read, it gives the node
/// itself, a `dyad`, where reading `node` gives nothing, and else what `node` gives, each time the
/// line runs (›Reading a path runs nothing‹ [[R273]]); `start` as [`DyadPlaceIds::reached`] says.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn build_reached(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    start: DyadPtr,
) -> DyadPtr {
    let read = if super::read::given_type(types, node) == types.void_ {
        store.alloc_head(types.dyad_, node.cast())
    } else {
        node
    };
    store.alloc_words(types.dyad_place.reached, &[node, read, start])
}

/// The node a path reached that `p` stands for, where `p` is [`build_reached`]'s; `None` for any
/// other dyad.
///
/// # Safety
/// `p` must be null or a valid dyad from the store.
pub(crate) unsafe fn path_reached(types: &Core, p: DyadPtr) -> Option<DyadPtr> {
    reached_slot(types, p, 0)
}

/// What reading `p` gives, where `p` is [`build_reached`]'s; `None` for any other dyad.
///
/// # Safety
/// As [`path_reached`].
pub(crate) unsafe fn reached_read(types: &Core, p: DyadPtr) -> Option<DyadPtr> {
    reached_slot(types, p, 1)
}

/// What the path `value` is, or is `dyad` over, starts at ([`DyadPlaceIds::reached`]); null where
/// `value` is neither.
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
pub(crate) unsafe fn path_start(types: &Core, value: DyadPtr) -> DyadPtr {
    let value = super::gate::value_under(value);
    let ids = types.dyad_place;
    let slot = match value.is_null() {
        false if dyad::ty(value) == ids.reached => 2,
        false if dyad::ty(value) == ids.copy => 4,
        _ => return std::ptr::null_mut(),
    };
    *(dyad::value(value) as *const DyadPtr).add(slot)
}

/// Placed, a node a path reached stays the node the path reached, and none of its operands runs
/// (›Reading a path runs nothing‹ [[R273]]). What it reads of the running call is gone when the
/// placed node runs, so a node that does is placed as the same line written in the right side is
/// (›A tape read checked against a number type reads as that number‹ [[R229]]).
///
/// # Safety
/// `reached` must be a node from [`build_reached`].
unsafe fn place_reached(rt: &mut Runtime, reached: DyadPtr, at: At) -> Result<Placed, RunError> {
    let node = path_reached(rt.types(), reached).expect("a path reached a node");
    Ok(match place_given(rt, reached, node, at)? {
        Placed::New(make) => Placed::New(Box::new(move |rt| {
            Ok(match make(rt)? {
                Made::Node(node) => Made::Node(as_reached(rt, node)),
                frame => frame,
            })
        })),
        placed => placed,
    })
}

/// `node`, which `value`, a path or a name, gives, placed as the same line written in the right
/// side is where it reads a local of the innermost call; any other is kept.
///
/// # Safety
/// `value` and `node` must be reduced dyads from the store.
pub(super) unsafe fn place_given(
    rt: &mut Runtime,
    value: DyadPtr,
    node: DyadPtr,
    at: At,
) -> Result<Placed, RunError> {
    if !gives_innermost_calls(rt.types(), value) || !super::place::reads_running(rt, node) {
        return Ok(Placed::Kept);
    }
    super::place::place(rt, node, at)
}

/// Whether a local of the running function that the node `value` gives reads is taken for the
/// innermost call's. A node off the tape was there before that call began, so a path from one is
/// not; a name's node may be any call's, unless its line gives it by a path from a name's own
/// line. Nothing in a node tells two calls of one function apart: stand-in for #924.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn gives_innermost_calls(types: &Core, value: DyadPtr) -> bool {
    if path_reached(types, value).is_some() {
        return path_start(types, value) != types.tape.parsing_tape;
    }
    super::binding::declaring_line(types, value)
        .is_some_and(|line| path_start(types, super::declare::rhs_of(line)) == types.binding_)
}

/// `node`, which a placed right side gives as a node, standing as one a path reached: a cell
/// takes the node itself, a `dyad` field a copy of it and any other field what it gives.
///
/// # Safety
/// `node` must be a dyad from the store.
pub(super) unsafe fn as_reached(rt: &mut Runtime, node: DyadPtr) -> DyadPtr {
    let types: *const Core = rt.types();
    build_reached(rt.store(), &*types, node, std::ptr::null_mut())
}

/// Whether `value`, read through, gives what reading `node`, a node a path reached, gives
/// ([`build_reached`]): `node`, or `node` itself in a `dyad`.
///
/// # Safety
/// `value` must be a valid dyad from the store.
pub(crate) unsafe fn reads_as(types: &Core, value: DyadPtr, node: DyadPtr) -> bool {
    let read = super::gate::value_under(types.through(value));
    read == node || (dyad::ty(read) == types.dyad_ && dyad::head(read) as DyadPtr == node)
}

/// # Safety
/// As [`path_reached`].
unsafe fn reached_slot(types: &Core, p: DyadPtr, slot: usize) -> Option<DyadPtr> {
    (!p.is_null() && dyad::ty(p) == types.dyad_place.reached)
        .then(|| *(dyad::value(p) as *const DyadPtr).add(slot))
}

/// The node `value` stands for as a node, every mark seen through: one a path reached, or the
/// one a name was bound to by its `:=` ([`super::declare::bound_node`]); `None` for any other
/// value.
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
pub(crate) unsafe fn node_stood_for(types: &Core, value: DyadPtr) -> Option<DyadPtr> {
    let value = super::gate::value_under(value);
    if let Some(node) = path_reached(types, value) {
        return Some(super::gate::value_under(node));
    }
    let start = super::binding::declaring_line(types, value)?;
    super::declare::bound_node(types, start)
}

/// The node an `@dyad` value, or the `@` of one, stands for when the parse knows it, every mark
/// seen through: an address no `=` writes, or a name `root` no `=` can move, followed through its
/// declaring line to the right side as written (DESIGN ›The dyad's read surface‹: a binding gets
/// you a dyad or a node).
///
/// # Safety
/// `value` must be a dyad from the store; `root` null or a binding dyad.
pub(crate) unsafe fn known_node(types: &Core, value: DyadPtr, root: DyadPtr) -> Option<DyadPtr> {
    use super::{declare, gate};
    if !root.is_null() {
        if node_read_at_run(types, root) {
            return None;
        }
        let start = super::binding::declaring_line(types, root)?;
        if let Some(node) = declare::bound_node(types, start) {
            return Some(node);
        }
        // The right side as written carries the marks its attribute words gave.
        let rhs = gate::value_under(declare::rhs_of(start));
        let next = if dyad::ty(rhs) == types.binding_ { rhs } else { std::ptr::null_mut() };
        return known_node(types, types.through(rhs), next);
    }
    if let Some(pointer) = pointed_through(types, value) {
        let name = if dyad::ty(pointer) == types.binding_ { pointer } else { std::ptr::null_mut() };
        return known_node(types, types.through(pointer), name);
    }
    let stored = dyad::value(value);
    if stored.is_null()
        || types.is_storage(value)
        || !matches!(super::read::read_kind(types, value), Read::Pointer(p) if p == types.dyad_)
    {
        return None;
    }
    let node = *(stored as *const DyadPtr);
    // ›`.` reads the fields a value's type declares and `:type` its type, each with every mark
    // seen through; `.:` follows the graph one stored field at a time‹ [[R279]]
    (!node.is_null()).then(|| gate::value_under(node))
}

/// Whether `value` is a name whose node is read only when the program runs: a `mut` one, which an
/// `=` may move first, or one whose `:=` took its node from such a name, as its landing kept it
/// (›Reading a path runs nothing‹ [[R273]]).
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
pub(crate) unsafe fn node_read_at_run(types: &Core, value: DyadPtr) -> bool {
    use super::binding::{Binding, Bound};
    let name = super::gate::value_under(value);
    !name.is_null()
        && dyad::ty(name) == types.binding_
        && (super::gate::name_has(types, name, types.mut_)
            || Binding::read(name).bound == Bound::NodeReadAtRun)
}

/// Whether `value` is a name that stands for a node ([`node_stood_for`]) the pass may not read
/// ([`node_read_at_run`]): nothing of that node is known before the program runs.
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
pub(crate) unsafe fn stands_for_node_at_run(types: &Core, value: DyadPtr) -> bool {
    node_read_at_run(types, value) && node_stood_for(types, value).is_some()
}

/// A new copy of the node `value` stands for as a node ([`node_stood_for`]), or of the one its run
/// reaches ([`reaches_at_run`]), as `dyad (x)` holds it, each time the line runs: what a
/// `dyad ?` place takes of it (›Reading a path runs nothing‹ [[R273]]), a binding as much as any
/// other node, though [`copy_node`] holds a binding as it is. `None` for any other value.
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
pub(crate) unsafe fn reached_copy(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    if let Some(node) = node_stood_for(types, value) {
        let view = store.alloc_head(types.dyad_, node.cast());
        return Ok(Some(build_copy(store, types, view, types.own_, path_start(types, value))));
    }
    Ok(reaches_at_run(types, value).then(|| {
        let node = super::gate::value_under(value);
        build_copy(store, types, node, types.own_, std::ptr::null_mut())
    }))
}

/// `dyad` over `value`, which gives what other nodes give, as an `if` gives what its arms give,
/// where each of them gives a node: one that stands for a node, written over with its
/// [`reached_copy`], or a line held for the run that lands in a new node
/// ([`super::waiting::lands_in`]). `value` then gives the node of the one that runs, whatever its
/// kind (›Reading a path runs nothing‹ [[R273]]). `None` where one gives anything else.
///
/// # Safety
/// `value` must be null or a reduced dyad from the store.
pub(crate) unsafe fn given_copies(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    use super::flow::{self, Given};
    struct Nodes<'a>(&'a Core, bool);
    impl Given for Nodes<'_> {
        fn value(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
            // SAFETY: the walk hands on only a slot that holds a reduced dyad from the store.
            self.1 &= unsafe { stands_for_node(self.0, *slot) || lands_in_node(self.0, *slot) };
            Ok(())
        }
        fn unwritten(&mut self, _: *mut DyadPtr) -> Result<(), ParseError> {
            self.1 = false;
            Ok(())
        }
    }
    if value.is_null() || !flow::passes_value(types, value) {
        return Ok(None);
    }
    let mut at = value;
    let mut nodes = Nodes(types, true);
    if flow::walk(types, &mut at, &mut nodes)? != flow::Flow::VALUE || !nodes.1 {
        return Ok(None);
    }
    flow::rewrite_given(types, &mut at, &mut |node| {
        // SAFETY: the walk hands on only a reduced dyad from the store.
        Ok(unsafe { reached_copy(store, types, node) }?.unwrap_or(node))
    })?;
    Ok(Some(value))
}

/// Whether `value` is a line held for the run that lands its value in a new `dyad` node.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn lands_in_node(types: &Core, value: DyadPtr) -> bool {
    dyad::ty(value) == types.waiting.line && super::waiting::line_parts(value).4 == types.dyad_
}

/// Whether `value` stands for a node ([`node_stood_for`]) or its run reaches one
/// ([`reaches_at_run`]).
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
unsafe fn stands_for_node(types: &Core, value: DyadPtr) -> bool {
    node_stood_for(types, value).is_some() || reaches_at_run(types, value)
}

/// Whether `value` gives the address of a node only its run reaches, every mark seen through: one a
/// pointer points at ([`build_pointed`]), or, a stand-in for #970, one off the tape a parse runs on
/// or the element of an array of nodes at an index known only then.
///
/// # Safety
/// `value` must be null or a valid dyad from the store.
unsafe fn reaches_at_run(types: &Core, value: DyadPtr) -> bool {
    let value = super::gate::value_under(value);
    !value.is_null()
        && (pointed_through(types, value).is_some()
            || super::array::is_element_read(types, value)
            || super::tape::is_line_read(types, value))
}

/// Who ends what a `dyad ?` place takes (›Holding is decided at the binding site, parameters
/// included‹ [[R61]]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Holder {
    /// A field, a `mut` parameter, a `static` function's receiver: nothing ends what the place
    /// takes, so it takes only a node: stand-in for #256.
    #[default]
    Nobody,
    /// A call, for its parameter: it ends a value made or moved there, and borrows a named one,
    /// freeing the new node it lands in without the value's end (›A filled `static free` is the
    /// value's teardown; one name owns each value‹ [[R65]]).
    Call,
    /// A name, a cell, or the caller of a `-> dyad` function: it ends a value made or moved there,
    /// and a copy of a named one (›`:=` decides nothing about copy or reference; the type's reading
    /// rule does‹ [[R107]]).
    Owner,
}

/// Whether a place of `ty` that `holder` holds is a `dyad ?` place that ends nothing, which takes
/// the node a value gives, not a value read from it.
///
/// # Safety
/// `ty` must be null or a valid dyad from the store.
pub(crate) unsafe fn takes_the_node(types: &Core, ty: DyadPtr, holder: Holder) -> bool {
    holder == Holder::Nobody && super::read::type_under(types, ty) == Some(types.dyad_)
}

/// `value` landed in a `dyad ?` place: a node a path reached, a name bound to one, or a node only
/// the run picks ([`reaches_at_run`]), as a new copy of it ([`reached_copy`]); any other node the
/// store holds as it is; where `holder` ends what the place takes, a value whose type moves whole
/// in a new node of that type, one a name holds borrowed there by a call or copied by an owner,
/// and what another `dyad ?` place holds borrowed by a call or copied by an owner, unless it moves
/// out of where it was made.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn land(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    holder: Holder,
) -> Result<DyadPtr, ParseError> {
    let copy = reached_copy(store, types, value)?
        .or_else(|| (dyad::ty(value) == types.dyad_place.copy).then_some(value));
    if let Some(copy) = copy {
        if holder != Holder::Nobody {
            return Ok(copy);
        }
        let node = *(dyad::value(copy) as *const DyadPtr);
        return Ok(build_copy(store, types, node, std::ptr::null_mut(), path_start(types, copy)));
    }
    if types.is_hole(types.through(value)) {
        return Ok(value);
    }
    let from = super::read::output_type(types, value);
    let made = is_made(types, value);
    if from == types.dyad_ {
        return match (holder, made) {
            (Holder::Nobody, true) => Err(ParseError::DyadTakesNode),
            (Holder::Owner, _) => Ok(owned(store, types, value)),
            // A place no name holds borrows what another place holds, as a `static` function's
            // receiver does: stand-in for #256.
            _ => Ok(value),
        };
    }
    if holder != Holder::Nobody && is_data(types, from) {
        return Ok(match holder {
            Holder::Owner => {
                let taken = super::copy::taken(store, types, value).map_err(ParseError::Run)?;
                build_new_node(store, types, taken, from)
            }
            _ if made || teardown_of_type(types, from) == Teardown::Nothing => {
                build_new_node(store, types, value, from)
            }
            _ => node_of(store, types, value, from, types.dyad_),
        });
    }
    if super::assign::box_takes(types, types.dyad_, value) {
        return Ok(value);
    }
    Err(ParseError::DyadTakesNode)
}

/// What an owner takes of `value`, which gives a `dyad`: the node it gives where that is made or
/// moved there, else a copy of it each time the line runs ([`copy`]).
///
/// # Safety
/// `value` must be a reduced dyad from the store that gives a `dyad`.
pub(super) unsafe fn owned(store: &mut Store, types: &Core, value: DyadPtr) -> DyadPtr {
    if is_made(types, value) {
        return value;
    }
    build_new_node(store, types, value, types.dyad_)
}

/// Whether what `value` gives is made or moved there, so who takes it ends it.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn is_made(types: &Core, value: DyadPtr) -> bool {
    teardown_of(types, value) != Teardown::Nothing && !moved_from_nobody(types, value)
}

/// Whether `value` moves out of a `dyad` field, whose node nothing ends ([`Holder::Nobody`]), so
/// who takes it has nothing to end.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn moved_from_nobody(types: &Core, value: DyadPtr) -> bool {
    let Some(place) = super::drop_model::moved_place(types, value) else {
        return false;
    };
    let place = types.through(place);
    let is_field = super::this::field_step(types, place).is_some()
        || (dyad::ty(place) == types.deref_ && !super::pointer::is_cell(types, place));
    is_field && takes_the_node(types, super::read::output_type(types, place), Holder::Nobody)
}

/// `dyad (value)`: `value` landed in `ty`, the type it gives, where the line is written, held in a
/// new node of `ty` each time the line runs (›`dyad (T, v)` makes a new node of `T` holding `v`
/// each time its line runs‹ [[R371]]).
///
/// # Safety
/// `ty` must be a type identity and `value` a reduced dyad, both from the store.
pub(crate) unsafe fn build_of_type(
    store: &mut Store,
    types: &Core,
    ty: DyadPtr,
    value: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if let Some(empty) = empty_type(types, value) {
        let leaf = store.alloc_leaf(empty);
        return Ok(build_new_node(store, types, leaf, empty));
    }
    // A value that is a node itself: stand-in for #673.
    if ty == types.dyad_ || !is_data(types, ty) {
        return Err(ParseError::BadDyadType);
    }
    let landed = super::land(store, types, value, ty)?;
    // The node ends what it holds, so it holds a copy of a value it would only borrow.
    let landed = super::copy::taken(store, types, landed).map_err(ParseError::Run)?;
    Ok(build_new_node(store, types, landed, ty))
}

/// `T ?`, parsed when its line runs since `T` is known only then: a new node of `T`, its bytes
/// zeroed, which no read reaches before a write fills it (›A type known only when the program
/// runs still works; what needs it is parsed when its line runs‹ [[R377]]).
///
/// # Safety
/// `hole` must be a hole from the store.
pub(crate) unsafe fn lay_out(
    store: &mut Store,
    types: &Core,
    hole: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let ty = super::hole::type_in(hole);
    // Zeroed bytes are no node.
    if !is_data(types, ty) || meta::is_node_valued(ty) {
        return Err(ParseError::RunPlaceNotData);
    }
    Ok(build_new_node(store, types, hole, ty))
}

/// The type `value` is, written bare, where its nodes hold nothing: it has one value, so the type
/// alone says it whole. A node a Logos `parse` builds holds the words that parse fills.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn empty_type(types: &Core, value: DyadPtr) -> Option<DyadPtr> {
    let t = super::gate::under(super::type_identity_of(types, super::gate::value_under(value))?);
    (node_carry(types, t) == Some(Carry::Bytes(0)) && !meta::is_node_valued(t)).then_some(t)
}

/// How what a node of `t` holds moves whole: as a value of `t` does into a place, and as no bytes
/// where the node runs as nothing and is its type word alone, which no place takes.
///
/// # Safety
/// `t` must be a valid dyad from the store.
unsafe fn node_carry(types: &Core, t: DyadPtr) -> Option<Carry> {
    carry_of(types, t).or_else(|| {
        let empty = super::read::is_built(t)
            && meta::run_entry_of(t) == meta::RunRead::Unit
            && meta::size_bytes_of(t) == 0
            && meta::node_words_of(t) == 0;
        empty.then_some(Carry::Bytes(0))
    })
}

/// A type whose value a place holds and moves whole: a number, a pointer, a rational, a record, its
/// bytes or its address, or a value that is a node the store keeps, that node's address.
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
unsafe fn is_data(types: &Core, t: DyadPtr) -> bool {
    let Some((read, _)) = place_layout(types, t) else { return false };
    let whole = match read {
        Read::Scalar(_) | Read::Pointer(_) | Read::Rational => true,
        Read::Aggregate | Read::Behind(_) => true,
        Read::Container(of) => meta::is_node_valued(of),
        _ => false,
    };
    whole && carry_of(types, t).is_some()
}

/// The value `node`, a live node of a type whose value moves as `carry`, holds. Of a type whose
/// values are nodes, a node an address reached or the store keeps is that value itself, and one a
/// place made holds its address.
///
/// # Safety
/// `node` must be a live node of a type whose value moves as `carry`.
pub(crate) unsafe fn value_in(store: &Store, carry: Carry, node: DyadPtr, by: GivenBy) -> i64 {
    if meta::is_node_valued(dyad::ty(node)) && (by == GivenBy::Address || !made(store, node)) {
        return node as i64;
    }
    load(carry, dyad::value(node))
}

/// `dyad n` over `node`, whose run gives the address of a node reached by path, as its `dyad`
/// view does: a new copy of that node each time the line runs (›Reading a path runs nothing‹
/// [[R273]]); `own` and `start` as [`DyadPlaceIds::copy`] says.
fn build_copy(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    own: DyadPtr,
    start: DyadPtr,
) -> DyadPtr {
    let ids = types.dyad_place;
    store.alloc_words(ids.copy, &[node, own, ids.copy_leaf, types.dyad_, start])
}

/// Placed, a copy of a reached node is a new copy (›Reading a path runs nothing‹ [[R273]]).
///
/// # Safety
/// `node` must be a node from [`build_copy`].
unsafe fn place_copy(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    let read = *(dyad::value(node) as *const DyadPtr);
    if !at.is_whole() {
        return super::place::run_now(rt, node, at);
    }
    Ok(Placed::new(move |rt| {
        let reached = rt.run(read)? as usize as DyadPtr;
        let by = given_by(rt.types(), read);
        let copied = copy_reached(rt, reached, by, false)? as usize as DyadPtr;
        Ok(as_reached(rt, copied))
    }))
}

/// The placing of the argument a call holds as `held`: a copy of a whole line off the tape lands
/// in its parameter as one written there does, or goes on as its node where it gives no value or
/// reads a call that is gone. `None` for any other argument.
///
/// # Safety
/// `held` must be a reduced dyad from the store.
pub(super) unsafe fn place_held_line(types: &Core, held: DyadPtr) -> Option<Placed> {
    if dyad::ty(held) != types.dyad_place.copy {
        return None;
    }
    let read = *(dyad::value(held) as *const DyadPtr);
    super::tape::is_line_read(types, read)
        .then(|| Placed::new(move |rt| argument_of_line(rt, read)))
}

/// The argument a call that ends what it takes gets for the line `read` reads off the tape.
///
/// # Safety
/// `read` must be a node [`super::tape::is_line_read`] accepts.
unsafe fn argument_of_line(rt: &mut Runtime, read: DyadPtr) -> Result<DyadPtr, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let reached = rt.run(read)? as usize as DyadPtr;
    let line = super::scope::whole_line(types, reached);
    let landed = if types.is_hole(types.through(line)) || super::place::reads_gone(rt, line) {
        Err(ParseError::DyadTakesNode)
    } else {
        land(rt.store(), types, line, Holder::Call)
    };
    let argument = match landed {
        Ok(argument) => argument,
        Err(ParseError::DyadTakesNode) => {
            let copied = copy_reached(rt, line, GivenBy::Place, false)? as usize as DyadPtr;
            return super::tape::node_operand(rt, copied);
        }
        Err(e) => return Err(RunError::Parse(Box::new(e))),
    };
    Ok(match teardown_of(types, argument) {
        Teardown::Nothing => argument,
        _ => build_hold(rt.store(), types, argument),
    })
}

fn run_copy(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_copy`, whose operand gives a node's address.
    unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        let reached = rt.run(*slots)? as usize as DyadPtr;
        let by = given_by(rt.types(), *slots);
        copy_reached(rt, reached, by, !(*slots.add(1)).is_null())
    }
}

fn lower_copy(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_copy`.
    let (reached, by_address, own) = unsafe {
        let slots = dyad::value(node) as *const DyadPtr;
        let by_address = given_by(lw.types(), *slots) == GivenBy::Address;
        (lw.lower(*slots)?, by_address, !(*slots.add(1)).is_null())
    };
    let [by_address, own] = [by_address, own].map(|flag| lw.const_i64(i64::from(flag)));
    lw.call_seed(compiled_copy_reached as *const () as usize, &[reached, by_address, own])
}

/// # Safety
/// Called only by compiled code, with its context, `reached` a node's address, `by_address`, whether
/// an address reached it, and `own` 0 or 1.
unsafe extern "C" fn compiled_copy_reached(
    ctx: *mut crate::run::Context,
    reached: DyadPtr,
    by_address: i64,
    own: i64,
) -> i64 {
    let by = if by_address == 0 { GivenBy::Place } else { GivenBy::Address };
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { copy_reached(rt, reached, by, own != 0) })
}

/// A node that holds a value is copied with that value ([`copy_value`]), but where nothing ends
/// the copy, `own` 0, it is the graph's own node ([`keep`]). A node of a kind neither that nor
/// [`copy_node`] copies is held as it is, a binding too, never read through to the value it names.
///
/// # Safety
/// `reached` must be null or a live node.
unsafe fn copy_reached(
    rt: &mut Runtime,
    reached: DyadPtr,
    by: GivenBy,
    own: bool,
) -> Result<i64, RunError> {
    let types = rt.types();
    // Each node on the way may carry marks of its own.
    let mut reached = super::gate::value_under(reached);
    while let Some(read) = reached_read(types, reached) {
        reached = super::gate::value_under(read);
    }
    if reached.is_null() {
        return Err(RunError::NullPointer);
    }
    let ty = dyad::ty(reached);
    if is_data(types, ty) {
        return match own {
            true => copy_value(rt, reached, by),
            false => keep(rt, reached, by).map(|n| n as i64),
        };
    }
    Ok(copy_node(rt.store(), reached).unwrap_or(reached) as i64)
}

/// A new node of `node`'s type holding its slots, the nodes they hold shared: an operator's or a
/// `:=`'s operands. `None` for a node of any other kind.
///
/// # Safety
/// `node` must be a node from the store.
unsafe fn copy_node(store: &mut Store, node: DyadPtr) -> Option<DyadPtr> {
    let ty = dyad::ty(node);
    let origin = super::mint::origin(ty);
    if meta::kind_of(origin) != Some(meta::TUPLE_TAG) {
        return None;
    }
    let len = meta::node_words_of(origin);
    let slots = std::slice::from_raw_parts(dyad::value(node) as *const DyadPtr, len).to_vec();
    Some(store.alloc_words(ty, &slots))
}

pub(crate) fn build_new_node(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    from: DyadPtr,
) -> DyadPtr {
    node_of(store, types, value, from, std::ptr::null_mut())
}

/// A new node of `from` holding `value`, which it borrows where `borrows` is non-null.
fn node_of(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    from: DyadPtr,
    borrows: DyadPtr,
) -> DyadPtr {
    store.alloc_words(
        types.dyad_place.new_node,
        &[value, from, borrows, types.dyad_place.new_node_leaf, types.dyad_],
    )
}

/// Whether the node `value` gives, or the argument `value` passes, borrows the value it holds, on
/// some path that hands it on: then the one that holds the node frees it without that value's end.
/// Every such path borrows alike or ends nothing more than its bytes, since an `if` whose arms make
/// a value in one and borrow one in another is refused.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn borrows(types: &Core, value: DyadPtr) -> bool {
    let value = super::drop_model::held_value(types, value);
    super::drop_model::handed_through(types, value).into_iter().any(|node| {
        dyad::ty(node) == types.dyad_place.new_node
            && !(*(dyad::value(node) as *const DyadPtr).add(BORROWS)).is_null()
    })
}

/// The value `node` holds as its own, where it is a new node that does not borrow it.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn held_in(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let slots = dyad::value(node) as *const DyadPtr;
    (dyad::ty(node) == types.dyad_place.new_node
        && (*slots.add(BORROWS)).is_null()
        && copied_made(types, node).is_none())
    .then(|| *slots)
}

/// What gives the node that `node` copies, where `node` is a new node and that one is made there:
/// the copy takes nothing, so the line ends what it copied.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn copied_made(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(node) != types.dyad_place.new_node {
        return None;
    }
    let (value, from) = parts(node);
    (from == types.dyad_ && is_made(types, value)).then_some(value)
}

/// The slot of a new node's `borrows` mark.
const BORROWS: usize = 2;

/// The type of the node `value` makes, where that is known where it is written: `dyad (v)`'s,
/// the type `v` gives, which a `.type` on it reads through to (›A `dyad ?` place is
/// transparent: a placeholder for a new node of any type‹ [[R293]]).
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn made_type(types: &Core, value: DyadPtr) -> Option<DyadPtr> {
    let node = types.through(value);
    if dyad::ty(node) != types.dyad_place.new_node {
        return None;
    }
    let (_, from) = parts(node);
    (from != types.dyad_).then_some(from)
}

/// Whether the node `value` gives, and so its type, is known only when the program runs: a
/// `dyad` place or call the pass has not read through. A hole gives no node, `dyad (v)` gives one
/// of the type `v` gives, and a value that stands for a node ([`node_stood_for`]) gives that one.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn known_only_at_run(types: &Core, value: DyadPtr) -> bool {
    super::read::output_type(types, value) == types.dyad_
        && !types.is_hole(types.through(value))
        && made_type(types, value).is_none()
        && node_stood_for(types, value).is_none()
}

/// What `value` gives where a value is read from it, when it gives a `dyad` no name holds: the
/// value the node it gives holds (›A `dyad ?` place is transparent: a placeholder for a new
/// node of any type‹ [[R293]]), read each time the line runs at the type that node is made of
/// where that is known where `value` is written (`dyad (v)`'s, the type `v` gives), else at
/// `into`, the type of the place it lands in, which the node lands in when it runs, as
/// `into lossy (…)` with `lossy`. `None` for any other value, into a `dyad ?` or `type ?` box,
/// which takes the node, and where neither type is known here.
///
/// # Safety
/// `value` must be a reduced dyad from the store; `into` null or a type node.
pub(crate) unsafe fn read_through(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    into: DyadPtr,
    lossy: bool,
) -> Option<DyadPtr> {
    if super::read::output_type(types, value) != types.dyad_ || types.is_hole(types.through(value))
    {
        return None;
    }
    if !into.is_null() && is_box(types, into) {
        return None;
    }
    let read_as = made_type(types, value).or((!into.is_null()).then_some(into))?;
    let none = std::ptr::null_mut();
    let lossy = if lossy { types.lossy } else { none };
    Some(build_read(store, types, value, read_as, lossy, none))
}

/// The value of `into` the node `value` gives holds, `lossy` and `exact` as
/// [`DyadPlaceIds::read`] says.
///
/// # Safety
/// `value` must be a reduced dyad from the store that gives a `dyad`; `into` a type node.
unsafe fn build_read(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    into: DyadPtr,
    lossy: DyadPtr,
    exact: DyadPtr,
) -> DyadPtr {
    let ids = types.dyad_place;
    let made = teardown_of(types, value) == Teardown::Dyad;
    let own = if made { types.own_ } else { std::ptr::null_mut() };
    store.alloc_words(ids.read, &[value, into, own, lossy, exact, ids.read_leaf, into])
}

/// `part`, one of the parts a value is given by, another of which gives a `ty`: where it gives a
/// `dyad`, the `ty` the node it gives holds, a node of another type refused as two parts of two
/// known types are, where it is written if its type is known there and else when it runs (›`if`
/// reads its own right side‹ [[R264]]). Any other part stands as it is.
///
/// # Safety
/// `part` must be a reduced dyad from the store; `ty` a type [`holds_values_of`] accepts.
pub(super) unsafe fn read_exactly(
    store: &mut Store,
    types: &Core,
    part: DyadPtr,
    ty: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if super::read::output_type(types, part) != types.dyad_ {
        return Ok(part);
    }
    match made_type(types, part) {
        Some(made) if !super::same_type(made, ty) => Err(ParseError::ArmsDiffer),
        _ => Ok(build_read(store, types, part, ty, std::ptr::null_mut(), ty)),
    }
}

/// Whether a place of type `t` takes the node a `dyad` holds, not the value read out of it.
///
/// # Safety
/// `t` must be a valid dyad from the store.
unsafe fn is_box(types: &Core, t: DyadPtr) -> bool {
    matches!(place_layout(types, t), Some((Read::Container(of), _)) if of == types.dyad_ || of == types.type_)
}

/// Whether a value of `t` is read out of the node a `dyad` holds, as a place of `t` takes it.
///
/// # Safety
/// `t` must be a valid dyad from the store.
pub(super) unsafe fn holds_values_of(types: &Core, t: DyadPtr) -> bool {
    let node_held = matches!(place_layout(types, t), Some((Read::Container(_), _)));
    (is_data(types, t) || node_held) && !is_box(types, t)
}

/// # Safety
/// `node` must be a node from [`build_new_node`], [`read_through`] or [`build_reach`].
unsafe fn parts(node: DyadPtr) -> (DyadPtr, DyadPtr) {
    let p = dyad::value(node) as *const DyadPtr;
    (*p, *p.add(1))
}

/// How a read takes the value out of the node its value gives.
#[derive(Debug, Clone, Copy)]
struct ReadMarks {
    /// The node is made there: the value moves out of it, and the read frees it unless the line
    /// holds it.
    own: bool,
    /// Whoever takes the value owns it ([`take_read`]), and the node is another's.
    taken: bool,
    lossy: bool,
    /// A node of another type is refused.
    exact: bool,
}

/// # Safety
/// `node` must be a node from [`build_read`].
unsafe fn read_marks(types: &Core, node: DyadPtr) -> ReadMarks {
    let p = dyad::value(node) as *const DyadPtr;
    let marked = |slot: usize| !(*p.add(slot)).is_null();
    let own = *p.add(OWN) == types.own_;
    ReadMarks { own, taken: marked(OWN) && !own, lossy: marked(3), exact: marked(4) }
}

/// The slot of a read's `own` mark: `own` where the node is made there, the type read where its
/// value is only taken ([`take_read`]).
const OWN: usize = 2;

/// Where `node` reads an owning pointer out of a `dyad` whose node only the run knows, for whoever
/// takes it to own: the value moves out, or the run refuses a node that only lends it, since no
/// copy stands in for a pointer (›Three fail-closed ownership rules, and `-> own @T`‹ [[R62]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store that nothing has run.
pub(super) unsafe fn take_read(types: &Core, node: DyadPtr) {
    if !read_at_run(types, node) {
        return;
    }
    let (_, into) = parts(node);
    let mark = (dyad::value(node) as *mut DyadPtr).add(OWN);
    if (*mark).is_null() && super::drop_model::owning_pointee(into).is_some() {
        *mark = into;
    }
}

/// Whether `node` reads a `dyad` whose node only the run knows. That node may be a name that
/// stands for a line, and what a read of it makes, nothing before the run can name.
///
/// # Safety
/// `node` must be a dyad from the store.
pub(crate) unsafe fn read_at_run(types: &Core, node: DyadPtr) -> bool {
    dyad::ty(node) == types.dyad_place.read && made_type(types, parts(node).0).is_none()
}

/// Whether a `dyad ?` place made `held`: a node the store does not hold.
pub(crate) fn made(store: &Store, held: DyadPtr) -> bool {
    !held.is_null() && !store.holds(held as *const u8)
}

/// What a line the parse builds over `held`, the node a `dyad ?` place holds now, stands on: a
/// node the store holds as it is, and of any other the value where that is a node, else a copy the
/// store holds, so no line outlives the node it reads.
///
/// # Safety
/// `held` must be a live node, given as `by` says.
pub(crate) unsafe fn stable(
    store: &mut Store,
    types: &Core,
    held: DyadPtr,
    by: GivenBy,
) -> DyadPtr {
    if !made(store, held) {
        return held;
    }
    let ty = dyad::ty(held);
    let Some(carry) = node_carry(types, ty) else {
        return held;
    };
    if meta::is_node_valued(ty) {
        return value_in(store, carry, held, by) as usize as DyadPtr;
    }
    let bytes = std::slice::from_raw_parts(dyad::value(held) as *const u8, carry.width());
    store.alloc_blob(ty, bytes)
}

/// `value`, which [`land`] gave a `dyad` field, as the node the field holds: a graph node itself,
/// and of one another place holds a copy of the field's own ([`copy`]), which nothing ends:
/// stand-in for #256.
///
/// # Safety
/// `value` must be a reduced dyad from the store that [`land`] gave.
pub(super) unsafe fn build_in_field(store: &mut Store, types: &Core, value: DyadPtr) -> DyadPtr {
    if types.is_hole(types.through(value))
        || super::read::output_type(types, value) != types.dyad_
        || dyad::ty(value) == types.dyad_place.copy
    {
        return value;
    }
    build_new_node(store, types, value, types.dyad_)
}

/// `held` as a node of the graph: a node the store holds is that very node, and one a place made
/// is copied, with a copy of each part its value owns, into a node the store keeps.
///
/// # Safety
/// `held` must be null or a live node.
pub(crate) unsafe fn keep(
    rt: &mut Runtime,
    held: DyadPtr,
    by: GivenBy,
) -> Result<DyadPtr, RunError> {
    if !made(rt.store, held) {
        return Ok(held);
    }
    keep_value(rt, held, by)
}

/// A new node the store keeps, holding a copy of the value `held` holds, each part that value
/// owns copied too.
///
/// # Safety
/// `held` must be a live node of a type [`is_data`] accepts, or one a place made.
unsafe fn keep_value(rt: &mut Runtime, held: DyadPtr, by: GivenBy) -> Result<DyadPtr, RunError> {
    let ty = dyad::ty(held);
    let carry = node_carry(rt.types(), ty).ok_or(RunError::NoWholeRead)?;
    if meta::is_node_valued(ty) {
        let mut value = value_in(rt.store, carry, held, by) as usize as DyadPtr;
        super::copy::deepen(rt, ty, (&mut value as *mut DyadPtr).cast())?;
        return Ok(value);
    }
    let bytes = std::slice::from_raw_parts(dyad::value(held) as *const u8, carry.width());
    let kept = rt.store().alloc_blob(ty, bytes);
    super::copy::deepen(rt, ty, dyad::value(kept))?;
    Ok(kept)
}

/// `held`, which its place gives up, as a node the store keeps: the value moves into it whole.
///
/// # Safety
/// `held` must be null or a live node nothing else holds.
pub(crate) unsafe fn take_over(rt: &mut Runtime, held: DyadPtr) -> DyadPtr {
    let types: *const Core = rt.types();
    let kept = stable(rt.store(), &*types, held, GivenBy::Place);
    if kept != held {
        release(rt, held as i64);
    }
    kept
}

/// `given`, the node `node` gave when a placed right side ran it, as the store keeps it: taken
/// over where it is made or moved there, else as [`keep`] keeps it. Inside the right side it stands
/// as an operand: one taken over as a new node of a copy of its value, made each time it runs.
///
/// # Safety
/// `node` must be a reduced dyad from the store that gives a `dyad`, `given` what it gave.
pub(super) unsafe fn placed_node(
    rt: &mut Runtime,
    node: DyadPtr,
    given: DyadPtr,
    at: At,
) -> Result<DyadPtr, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let is_made = is_made(types, node);
    let kept = if is_made { take_over(rt, given) } else { keep(rt, given, GivenBy::Place)? };
    if at.is_whole() {
        return Ok(kept);
    }
    if is_made && kept != given {
        return land(rt.store(), types, kept, Holder::Owner)
            .map_err(|e| RunError::Parse(Box::new(e)));
    }
    super::tape::node_operand(rt, kept)
}

/// Whether the `dyad` place `place` holds a node of its own, which a write into it ends: a name
/// that holds its node ([`super::drop_model::holds_dyad`]) and a cell.
///
/// # Safety
/// `place` must be a reduced dyad from the store, a place of type `dyad`.
pub(crate) unsafe fn holds_its_node(types: &Core, place: DyadPtr) -> bool {
    if dyad::ty(place) == types.binding_ {
        return super::drop_model::holds_dyad(types, place);
    }
    super::pointer::is_cell(types, place)
}

/// What `.` reads a member of over `place`, a `dyad` place the parse read as `held` ([`stable`]):
/// a record the place holds is reached through the place each time the line runs, so a field
/// written through it, by `=` or by a `static` function, is written in the node the place holds
/// then (›A `dyad ?` place is transparent: a placeholder for a new node of any type‹ [[R293]]);
/// any other node, which has no field to write, is read as `held`.
///
/// # Safety
/// `place` must be a reduced dyad from the store and `held` a node from the store.
pub(crate) unsafe fn build_reach(
    store: &mut Store,
    types: &Core,
    place: DyadPtr,
    held: DyadPtr,
) -> DyadPtr {
    let ty = dyad::ty(held);
    let plain = super::this::is_plain(ty) && carry_of(types, ty).is_some();
    if !plain && !meta::is_node_valued(ty) {
        return held;
    }
    let ids = types.dyad_place;
    store.alloc_words(ids.reach, &[place, ty, ids.reach_leaf, ty])
}

/// The `dyad` place whose node the reach ([`build_reach`]) or the read ([`read_through`]) `node`
/// goes through; `None` for any other node.
///
/// # Safety
/// `node` must be a dyad from the store.
pub(crate) unsafe fn reached_place(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let (ty, ids) = (dyad::ty(node), types.dyad_place);
    (ty == ids.reach || ty == ids.read).then(|| parts(node).0)
}

/// What the value a new node `node` holds lies in, where that value is an address, so what it leads
/// to lies where it did before the node was made; `None` for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn led_to_from(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let node = super::drop_model::held_value(types, node);
    if dyad::ty(node) != types.dyad_place.new_node {
        return None;
    }
    let (value, from) = parts(node);
    let is_address = matches!(
        place_layout(types, from),
        Some((Read::Pointer(_) | Read::Behind(_) | Read::Container(_), _))
    );
    is_address.then_some(value)
}

/// The place whose node the reach `node` finds its place in; `None` for any other node, a read,
/// which gives a value, included.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn reaches_into(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.dyad_place.reach).then(|| parts(node).0)
}

/// The expression the argument `node` of a call hands on, seen through the `dyad` a value given by
/// its node goes in; `None` where that node is its own value, which a method's receiver is handed
/// as whether a name was declared over it or not.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn quoted(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    if dyad::ty(node) != types.dyad_ {
        return Some(node);
    }
    let quoted = dyad::head(node) as DyadPtr;
    (super::read::read_kind(types, quoted) != Read::Node).then_some(quoted)
}

/// The line is built for a node of its `type`, so a node of another type, which a write into the
/// place put there while the line ran, is refused, never read or written by that type's layout.
fn run_reach(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_reach`; a `dyad` place gives a node's address or 0.
    unsafe {
        let (place, ty) = parts(node);
        let held = rt.run(place)? as usize as DyadPtr;
        if held.is_null() {
            return Err(RunError::NullPointer);
        }
        if dyad::ty(held) != ty {
            return Err(RunError::HeldNodeReplaced);
        }
        if super::this::in_bytes(rt.types(), ty) {
            return Ok(dyad::value(held) as i64);
        }
        Ok(value_in(rt.store, Carry::Word(super::NumType::U64), held, GivenBy::Place))
    }
}

fn run_new_node(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_new_node`; a `dyad` value is a node's address or 0.
    unsafe {
        let (value, from) = parts(node);
        if from == rt.types().dyad_ {
            let held = rt.run(value)? as usize as DyadPtr;
            return copy(rt, held);
        }
        let carry = node_carry(rt.types(), from).ok_or(RunError::NoWholeRead)?;
        if rt.types().is_hole(value) {
            let node = alloc_node(rt, from, carry.width())?;
            std::ptr::write_bytes(dyad::value(node), 0, carry.width());
            return Ok(node as i64);
        }
        let taken = take(rt, carry, value)?;
        make(rt, from, carry, taken)
    }
}

fn run_read(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `read_through`; a `dyad` value is a node's address or 0.
    unsafe {
        let (value, into) = parts(node);
        let marks = read_marks(rt.types(), node);
        let own = marks.own && !rt.planned(value);
        let held = rt.run(value)? as usize as DyadPtr;
        if held.is_null() {
            return Err(RunError::NullPointer);
        }
        let by = given_by(rt.types(), value);
        let read = read_held(rt, (held, by), into, ReadMarks { own, ..marks });
        if marks.taken {
            return read.and(Err(RunError::Parse(Box::new(ParseError::NonOwningIntoOwning))));
        }
        if !own {
            return read;
        }
        // What took the read holds the value it moves out of the node; a failed read leaves the
        // value there, which ends with it, the fault staying the error shown.
        match read {
            Ok(v) => {
                release(rt, held as i64);
                Ok(v)
            }
            Err(fault) => {
                let _ = end(rt, held as i64);
                Err(fault)
            }
        }
    }
}

/// The value of `into` `held` gives: its own where it is of `into`, else what it lands as there,
/// refused as the parse error it is where it cannot. A node whose reading would run code gives
/// none, so reading the place runs nothing (›Reading a path runs nothing‹ [[R273]]). One handed
/// on by its bytes' address is copied into the line's scratch, so it outlives `held`, which may
/// end first. What the read makes is the line's, but for its value where that moves out, `own`.
///
/// # Safety
/// `held` must be a live node, given as `by` says; `into` a type node.
unsafe fn read_held(
    rt: &mut Runtime,
    (held, by): (DyadPtr, GivenBy),
    into: DyadPtr,
    marks: ReadMarks,
) -> Result<i64, RunError> {
    let types: *const Core = rt.types();
    let carry = carry_of(&*types, into);
    let value = match carry {
        Some(carry) if dyad::ty(held) == into && is_data(&*types, into) => {
            value_in(rt.store, carry, held, by)
        }
        _ => {
            let mut node = stable(rt.store(), &*types, held, by);
            if super::read::runs_when_read(&*types, node) {
                return Err(RunError::Parse(Box::new(ParseError::TypeMismatch)));
            }
            if marks.exact {
                // A node that is itself a `dyad` place is read on to what it holds.
                node = read_exactly(rt.store(), &*types, node, into)
                    .map_err(|e| RunError::Parse(Box::new(e)))?;
                let given = super::read::output_type(&*types, node);
                if !super::same_type(given, into) {
                    let named = [given, into].map(|t| super::message_name(&*types, t));
                    return Err(RunError::PartsDiffer(Box::new(named)));
                }
            }
            let landed = super::land_read(rt.store(), &*types, node, into, marks.lossy)
                .map_err(|e| RunError::Parse(Box::new(e)))?;
            // Only this run knows the node, so no line's plan names what it makes.
            let made = super::drop_model::makes(&*types, landed, marks.own);
            rt.push_plan(&made);
            let value = match carry {
                Some(bytes @ Carry::Bytes(_)) => take(rt, bytes, landed),
                _ => rt.run(landed),
            };
            rt.pop_plan();
            value?
        }
    };
    let Some(Carry::Bytes(width)) = carry else {
        return Ok(value);
    };
    let copy = rt.scratch(width);
    std::ptr::copy_nonoverlapping(value as usize as *const u8, copy, width);
    Ok(copy as i64)
}

/// Only where the node's type is known where the value is written: a read whose node lands at
/// run stays interpreted.
fn lower_read(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_read`.
    unsafe {
        let (value, into) = parts(node);
        if made_type(lw.types(), value) != Some(into) {
            // A value that cannot be compiled says why itself, one parsed only when it runs too.
            lw.lower(value)?;
            return Err(if read_at_run(lw.types(), node) {
                CompileError::TypeAtRun
            } else {
                CompileError::NotLowerable(node)
            });
        }
        let carry = carry_of(lw.types(), into).ok_or(CompileError::NotLowerable(node))?;
        let own = read_marks(lw.types(), node).own && !lw.planned(value);
        let held = lw.lower(value)?;
        lw.guard_non_null(held, handed_type(carry), |lw| {
            let mut read = lower_load(lw, carry, held, PAYLOAD_OFFSET);
            if let Carry::Bytes(width) = carry {
                let copy = lw.scratch_slot(width);
                lw.copy_bytes(copy, read, width);
                read = copy;
            }
            if own {
                lw.call_seed(compiled_release as *const () as usize, &[held])?;
            }
            Ok(read)
        })
    }
}

/// A new node of `ty` on the heap holding what [`take`] handed over.
///
/// # Safety
/// `taken` must be what `take` gave for `carry`, the carry of `ty`.
unsafe fn make(rt: &mut Runtime, ty: DyadPtr, carry: Carry, taken: i64) -> Result<i64, RunError> {
    let node = alloc_node(rt, ty, carry.width())?;
    put(carry, dyad::value(node), taken);
    Ok(node as i64)
}

/// A new node of `ty` on the heap, its `width` bytes not yet written.
///
/// # Safety
/// `ty` must be a type node.
unsafe fn alloc_node(rt: &mut Runtime, ty: DyadPtr, width: usize) -> Result<DyadPtr, RunError> {
    let node = heap_alloc(PAYLOAD_OFFSET as usize + width) as DyadPtr;
    if node.is_null() {
        return Err(RunError::OutOfMemory);
    }
    dyad::set_ty(node, ty);
    rt.note_alloc();
    Ok(node)
}

/// `held` again for a place of its own: a node that holds a value copied with it, and any other as
/// it is.
///
/// # Safety
/// `held` must be null or a live node.
pub(crate) unsafe fn copy(rt: &mut Runtime, held: DyadPtr) -> Result<i64, RunError> {
    if made(rt.store, held) || !held.is_null() && is_data(rt.types(), dyad::ty(held)) {
        return copy_value(rt, held, GivenBy::Place);
    }
    Ok(held as i64)
}

/// A new node a place owns, holding a copy of the value `held` holds.
///
/// # Safety
/// As [`keep_value`].
unsafe fn copy_value(rt: &mut Runtime, held: DyadPtr, by: GivenBy) -> Result<i64, RunError> {
    let ty = dyad::ty(held);
    let carry = node_carry(rt.types(), ty).ok_or(RunError::NoWholeRead)?;
    let taken = value_in(rt.store, carry, held, by);
    let node = make(rt, ty, carry, taken)?;
    // Each part the value owns becomes a copy of its own (›`:=` decides nothing about copy or
    // reference; the type's reading rule does‹ [[R107]]).
    if let Err(e) = super::copy::deepen(rt, ty, dyad::value(node as usize as DyadPtr)) {
        release(rt, node);
        return Err(e);
    }
    Ok(node)
}

/// The end of what a `dyad ?` place held: the node it made ends the value it holds as the
/// value's type ends one, an owning pointer's block freed and a record's `free` run over its
/// bytes, and is freed; a node the store holds is not. Gives what [`end_of_type`] gives.
///
/// # Safety
/// `word` must be 0 or the address of a live node a `dyad ?` place held.
pub(crate) unsafe fn end(rt: &mut Runtime, word: i64) -> Result<bool, RunError> {
    let held = word as usize as DyadPtr;
    if !made(rt.store, held) {
        return Ok(false);
    }
    let ty = dyad::ty(held);
    let ended = match node_carry(rt.types(), ty) {
        Some(carry) => end_of_type(rt, ty, load(carry, dyad::value(held))),
        None => Ok(false),
    };
    release(rt, word);
    ended
}

/// The node a `dyad ?` place made is freed, its value moved out whole; a node the store holds
/// is not.
///
/// # Safety
/// `word` must be 0 or the address of a live node a `dyad ?` place held.
pub(crate) unsafe fn release(rt: &mut Runtime, word: i64) {
    let held = word as usize as DyadPtr;
    if made(rt.store, held) {
        heap_free(held as *mut u8);
        rt.note_free();
    }
}

fn lower_new_node(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as `run_new_node`.
    unsafe {
        let (value, from) = parts(node);
        if from == lw.types().dyad_ {
            let held = lw.lower(value)?;
            return lw.call_seed(compiled_copy as *const () as usize, &[held]);
        }
        let carry = node_carry(lw.types(), from).ok_or(CompileError::NotLowerable(node))?;
        let mut taken = lower_take(lw, carry, value)?;
        if let Carry::Word(nt) = carry {
            taken = lw.widen(taken, nt);
        }
        let ty = lw.node_addr(from);
        lw.call_seed(compiled_make as *const () as usize, &[ty, taken])
    }
}

/// # Safety
/// Called only by compiled code, with its context, `ty` a type whose value moves whole and
/// `taken` what `take` gives for it.
unsafe extern "C" fn compiled_make(ctx: *mut crate::run::Context, ty: DyadPtr, taken: i64) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe {
        let carry = node_carry(rt.types(), ty).ok_or(RunError::NoWholeRead)?;
        make(rt, ty, carry, taken)
    })
}

/// # Safety
/// Called only by compiled code, with its context and `held` a node a `dyad ?` place holds.
unsafe extern "C" fn compiled_copy(ctx: *mut crate::run::Context, held: DyadPtr) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { copy(rt, held) })
}

/// # Safety
/// Called only by compiled code, with its context and `word` a node a `dyad ?` place made, its
/// value moved out.
unsafe extern "C" fn compiled_release(ctx: *mut crate::run::Context, word: i64) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe {
        release(rt, word);
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use crate::parse::{Parser, ScopeStack};
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;
    use crate::Core;

    /// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
    /// an alias of a name bound to a reached node reads what its name's line kept, so a chain of
    /// aliases follows a bounded number of `:=` lines for each line, `mut` at its head or not.
    #[test]
    fn a_chain_of_aliases_follows_a_bounded_number_of_lines() {
        fn chain(head: &str, n: usize) -> String {
            let aliases: Vec<String> = (2..=n).map(|k| format!("m{k} := m{}", k - 1)).collect();
            format!(
                "x := mut i32 2, b := x + 3, n := {head}b.:start.rhs, m1 := n, {}, m{n} + 1",
                aliases.join(", ")
            )
        }
        let thread = std::thread::Builder::new().name("aliases".to_owned());
        let followed = crate::stack::on_work_stack(thread, || {
            let lines = || super::super::binding::LINES_FOLLOWED.with(|l| l.get());
            ["mut ", ""]
                .into_iter()
                .flat_map(|head| [100, 800].map(|n| (head, n)))
                .map(|(head, n)| {
                    let src = chain(head, n);
                    let mut store = Store::new();
                    let mut trie = RegexTrie::new();
                    let core = Core::build(&mut store, &mut trie)
                        .expect("the start reads every carried file");
                    let mut scopes = ScopeStack::new();
                    scopes.push(core.root_scope);
                    let before = lines();
                    Parser::new(&src, &mut store, &mut trie, &core, scopes)
                        .parse_sequence()
                        .unwrap();
                    (head, n, lines() - before)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        assert!(
            followed.iter().all(|&(_, n, lines)| lines <= 2 * n),
            "(head, n, lines followed): {followed:?}"
        );
    }
}
