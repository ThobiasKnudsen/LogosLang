// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Placing: the node a write into a tape cell or a field keeps. When the write runs, its right
//! side is walked once, each node placed as its type's record says, as its run is: a read of a
//! line or field the parse holds becomes that node, and what needs the running call runs, since
//! that call is gone when the placed node runs. A node whose type says nothing is placed operand
//! by operand, and stays the graph it was built as where none of them changes. The walk decides
//! what runs before any of it runs, a line held for the run once it is parsed, so each part runs
//! once, in the order it is written.

use super::binding::Binding;
use super::callable::{self, Callables};
use super::dyad_place::Holder;
use super::read::{output_type, place_layout, Read};
use super::{gate, meta, Cx};
use crate::binding::Frame;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::reflect::{describe, Shape};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct PlaceIds {
    /// `[value, op, output_type]`: the node a write keeps for `value`, placed each time it runs.
    pub place: DyadPtr,
    pub cell_leaf: DyadPtr,
    pub field_leaf: DyadPtr,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> PlaceIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["value", "op", "output_type"],
        &["value"],
    );
    let place = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `place` carries the record just built, whose roles name `value`.
    unsafe { meta::install_takes(place, &["value"]) };
    let mut leaf = |run| callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    let (cell_leaf, field_leaf) = (leaf(run_cell), leaf(run_field));
    PlaceIds { place, cell_leaf, field_leaf }
}

/// The operand of a write into a tape cell, which keeps `value` as a node.
///
/// # Safety
/// As [`build`].
pub(crate) unsafe fn build_cell(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    build(store, types, value, types.place.cell_leaf)
}

/// The operand of a write into a field, which keeps `value` as a node.
///
/// # Safety
/// As [`build`].
pub(crate) unsafe fn build_field(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    build(store, types, value, types.place.field_leaf)
}

/// A line held for the run is parsed only where it runs, so it is no node to keep: the write
/// waits with it, and is parsed whole when it runs (›A type known only when the program runs
/// still works; what needs it is parsed when its line runs‹ [[R377]]).
///
/// # Safety
/// `value` must be null or a reduced dyad from the store.
unsafe fn build(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    leaf: DyadPtr,
) -> Result<DyadPtr, crate::parse::ParseError> {
    if !value.is_null() && dyad::ty(value) == types.waiting.line {
        return Err(crate::parse::ParseError::WaitsForRun(None));
    }
    let output = super::pointer::at_dyad(store, types).map_err(crate::parse::ParseError::Run)?;
    Ok(store.alloc_words(types.place.place, &[value, leaf, output]))
}

/// Whether a write of `target` places its right side: a cell of the tape, a field the
/// parse fills, or a field of a type the parse learns as it runs.
///
/// # Safety
/// `target` must be a reduced dyad from the store.
pub(crate) unsafe fn is_placed_into(types: &Core, target: DyadPtr) -> bool {
    let target = types.through(target);
    super::tape::is_cell_read(types, target)
        || super::this::is_named(types, target)
        || super::this::is_field_read(types, target) && super::this::is_fill(types, target)
}

/// What a parse's placed right side makes of a node of one type, held by the type's record
/// (›A tape read checked against a number type reads as that number‹ [[R229]]). It only decides:
/// what the node needs run is in the [`Make`] it gives.
pub(crate) type PlaceFn = unsafe fn(&mut Runtime, DyadPtr, At) -> Result<Placed, RunError>;

/// Where a node stands in the right side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum At {
    /// The whole of it, for a tape cell, which ends nothing.
    Cell,
    /// The whole of it, for a field: one whose type fills `free` ends what it holds (›A field
    /// whose type fills `free` owns what it holds; one that only borrows is written `@t ?`‹
    /// [[R68]]).
    Field,
    /// An argument of a call in it, with who ends what the parameter takes.
    Argument(Holder),
    /// An operand of any other node over it.
    Inside,
}

impl At {
    pub(crate) fn is_whole(self) -> bool {
        matches!(self, At::Cell | At::Field)
    }
}

pub(crate) enum Placed {
    Kept,
    New(Make),
    /// It needs the running call and gives nothing a node can hold: the node over it runs, and
    /// reads it as any run does.
    Frame,
}

/// Makes what stands in, once the whole right side is decided, and runs what that takes.
pub(crate) type Make = Box<dyn FnOnce(&mut Runtime) -> Result<Made, RunError>>;

pub(crate) enum Made {
    Node(DyadPtr),
    /// [`Placed::Frame`], known only now: the node over it runs with this one in its place.
    Frame(DyadPtr),
}

impl Placed {
    pub(crate) fn new(
        make: impl FnOnce(&mut Runtime) -> Result<DyadPtr, RunError> + 'static,
    ) -> Placed {
        Placed::New(Box::new(move |rt| make(rt).map(Made::Node)))
    }
}

fn run_cell(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    run_place(rt, node, At::Cell)
}

fn run_field(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    run_place(rt, node, At::Field)
}

/// ›A tape read checked against a number type reads as that number‹ [[R229]].
fn run_place(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<i64, RunError> {
    // SAFETY: `node` is a place node from `build`, whose value is a reduced dyad.
    unsafe {
        let value = *(dyad::value(node) as *const DyadPtr);
        match make_placed(rt, value, at)? {
            Made::Node(placed) => Ok(placed as i64),
            Made::Frame(value) if at == At::Cell && owns(rt.types(), value) => {
                Err(RunError::EndsWithParse(name_given(rt, value).map(Box::new)))
            }
            Made::Frame(_) => Err(RunError::NoWholeRead),
        }
    }
}

/// `node` placed where nothing written before it is left to run, and made at once.
///
/// # Safety
/// As [`place`].
pub(crate) unsafe fn make_placed(
    rt: &mut Runtime,
    node: DyadPtr,
    at: At,
) -> Result<Made, RunError> {
    match place(rt, node, at)? {
        Placed::Kept => Ok(Made::Node(node)),
        Placed::New(make) => make(rt),
        Placed::Frame => Ok(Made::Frame(node)),
    }
}

/// Whether the value `node` gives owns memory, which its owner frees (›A filled `free` is the
/// value's teardown; one name owns each value‹ [[R65]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn owns(types: &Core, node: DyadPtr) -> bool {
    super::copy::owns(types, output_type(types, node))
}

/// The spelling of the running call's name whose value `value` gives, where every path that hands
/// one on gives that name's.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn name_given(rt: &Runtime, value: DyadPtr) -> Option<String> {
    let types = rt.types();
    let mut given = Vec::new();
    taken_from(types, value, &mut given);
    let (&name, others) = given.split_first()?;
    let one = dyad::ty(name) == types.binding_ && others.iter().all(|&other| other == name);
    (one && in_running_call(rt, name)).then(|| Binding::spelling(name))
}

/// What the value `node` gives is taken from, on each path that hands one on: what an attribute
/// word, a `move` or a copy stands over is taken from there.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
unsafe fn taken_from(types: &Core, node: DyadPtr, from: &mut Vec<DyadPtr>) {
    let mut given = Vec::new();
    super::drop_model::handed_leaves(types, node, &mut given);
    for leaf in given {
        let bare = gate::value_under(leaf);
        let under = super::drop_model::moved_place(types, bare)
            .or_else(|| super::copy::copied(types, bare))
            .unwrap_or(bare);
        if under == leaf {
            from.push(leaf);
        } else {
            taken_from(types, under, from);
        }
    }
}

/// `node` placed: a read in it of a local of the running function is read in its innermost call,
/// so it must be one that call wrote.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn place(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    if node.is_null() {
        return Ok(Placed::Kept);
    }
    match meta::placing_of(dyad::ty(node)) {
        Some(placing) => placing(rt, node, at),
        None => by_operands(rt, node, at),
    }
}

/// `node` placed operand by operand: kept where none changes, run where one needs the running
/// call and no node can hold it, and else a new node of its type over the placed ones.
///
/// # Safety
/// As [`place`].
pub(crate) unsafe fn by_operands(
    rt: &mut Runtime,
    node: DyadPtr,
    at: At,
) -> Result<Placed, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let Some((layout, mut words)) = words_of(types, node) else {
        return Ok(Placed::Kept);
    };
    let callee = (layout == Layout::Call).then(|| dyad::ty(node));
    let under = if layout == Layout::Mark { at } else { At::Inside };
    let mut made = Vec::new();
    for (i, &word) in words.iter().enumerate() {
        let stands = match callee {
            Some(callee) => At::Argument(super::param_holder(types, callee, i)),
            None => under,
        };
        match place(rt, word, stands)? {
            Placed::Kept => {}
            Placed::New(make) => made.push((i, make)),
            Placed::Frame => return run_now(rt, node, at),
        }
    }
    if made.is_empty() {
        return Ok(Placed::Kept);
    }
    Ok(Placed::New(Box::new(move |rt| {
        let types: *const Core = rt.types();
        let types = &*types;
        for (i, make) in made {
            words[i] = match make(rt)? {
                // A bracket handed to a call has its lines run where the call runs.
                Made::Node(new)
                    if callee.is_some() && super::tape::bracket_kind(types, new).is_some() =>
                {
                    super::tape::build_bracket_arg(rt.store(), types, new)?
                }
                Made::Node(new) => new,
                Made::Frame(operand) => {
                    words[i] = operand;
                    let over = rebuild(rt.store(), types, node, layout, &words)?;
                    return match run_now(rt, over, at)? {
                        Placed::New(make) => make(rt),
                        _ => Ok(Made::Frame(over)),
                    };
                }
            };
        }
        over_placed(rt, node, layout, &words).map(Made::Node)
    })))
}

/// Whether running `node` reads a place of the running call, which is gone when a placed node
/// runs. What a block's own lines read is asked where the block runs, as [`whole`] keeps it.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn reads_running(rt: &Runtime, node: DyadPtr) -> bool {
    reads(rt.types(), node, |place| in_running_call(rt, place))
}

/// Whether running `node` where the tape's line runs reads a place that is gone there: one of the
/// running call, or of any other call that line stands outside of, a caller's or one that ended.
///
/// # Safety
/// As [`reads_running`].
pub(crate) unsafe fn reads_gone(rt: &mut Runtime, node: DyadPtr) -> bool {
    let types: *const Core = rt.types();
    reads(&*types, node, |place| in_running_call(rt, place) || !rt.pass_reaches(place))
}

/// Whether running `node` reads a place `asked` answers.
///
/// # Safety
/// As [`reads_running`].
unsafe fn reads(types: &Core, node: DyadPtr, mut asked: impl FnMut(DyadPtr) -> bool) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    let mut left = vec![node];
    while let Some(node) = left.pop() {
        let node = super::scope::whole_line(types, node);
        if node.is_null() || !seen.insert(node) {
            continue;
        }
        if asked(node) {
            return true;
        }
        if let Some((_, words)) = words_of(types, node) {
            left.extend(words);
        }
    }
    false
}

/// A new node of `node`'s type over `words`, its operands placed; the type itself where `node`
/// gives one and nothing in it waits for the run.
///
/// # Safety
/// As [`rebuild`].
unsafe fn over_placed(
    rt: &mut Runtime,
    node: DyadPtr,
    layout: Layout,
    words: &[DyadPtr],
) -> Result<DyadPtr, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let copy = rebuild(rt.store(), types, node, layout, words)?;
    // ›Inside a body, a `-> type` call may take an argument known only at run‹ [[R296]].
    if layout == Layout::Call
        && output_type(types, node) == types.type_
        && words.iter().all(|&w| super::is_comptime_arg(types, w))
    {
        return rt.run(copy).map(|made| made as usize as DyadPtr);
    }
    Ok(copy)
}

/// A node whose lines run where it runs, a `fn` value's in a frame of its own and a bracket's
/// where the call it is handed to runs, is kept whole.
///
/// # Safety
/// As [`place`].
pub(crate) unsafe fn whole(_rt: &mut Runtime, _node: DyadPtr, _at: At) -> Result<Placed, RunError> {
    Ok(Placed::Kept)
}

/// A name whose bytes lie in a frame of the running function is read in its innermost call, and
/// any other is kept (›Reading a path runs nothing‹ [[R273]]). As the whole right side, the node
/// it gives is placed in turn ([`super::dyad_place::place_given`]).
///
/// # Safety
/// As [`place`].
pub(crate) unsafe fn by_frame(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    if !in_running_call(rt, node) {
        return Ok(Placed::Kept);
    }
    let read = match run_now(rt, node, at)? {
        Placed::New(read) if at.is_whole() => read,
        placed => return Ok(placed),
    };
    // Nothing stands before the whole right side, so the name is read as it is decided.
    let Made::Node(given) = read(rt)? else { return Ok(Placed::Frame) };
    Ok(match super::dyad_place::place_given(rt, node, given, at)? {
        Placed::Kept => Placed::new(move |_| Ok(given)),
        placed => placed,
    })
}

/// Whether `node`'s bytes lie in a frame of the running function: its innermost call answers the
/// read, whichever of its calls `node` was written in.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn in_running_call(rt: &Runtime, node: DyadPtr) -> bool {
    matches!(rt.types().frame_of(node), Some((Frame::Call(_), _))) && rt.place_addr(node).is_some()
}

/// # Safety
/// `node` must be a dyad from the store; `ty` a type node.
pub(crate) unsafe fn land(
    rt: &mut Runtime,
    node: DyadPtr,
    ty: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let types: *const Core = rt.types();
    super::land(rt.store(), &*types, node, ty).map_err(|e| RunError::Parse(Box::new(e)))
}

/// The placing of a node that needs the running call: it runs as the write does, and a node of
/// its value stands in: a number or rational as a constant, a type as itself, and a node as
/// itself, or inside the right side as [`super::tape::node_operand`] hands it on. A value of any
/// other type, one that ends before the placed node runs, and a node that gives none, is
/// [`Placed::Frame`].
///
/// # Safety
/// As [`place`].
pub(crate) unsafe fn run_now(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    let types: *const Core = rt.types();
    let types = &*types;
    let ty = output_type(types, node);
    let (read, width) = match place_layout(types, ty) {
        Some((Read::Pointer(p), width)) if p == types.dyad_ => (Read::Container(p), width),
        Some(layout @ (Read::Scalar(_) | Read::Rational, _)) => layout,
        Some(layout @ (Read::Container(_), _)) if outlives(types, node, at) => layout,
        _ => return Ok(Placed::Frame),
    };
    Ok(Placed::new(move |rt| {
        let bits = rt.run(node)?;
        let store = rt.store();
        Ok(match read {
            Read::Scalar(_) => store.alloc_blob(ty, &bits.to_ne_bytes()[..width]),
            Read::Rational => {
                store.alloc_blob(ty, std::slice::from_raw_parts(bits as usize as *const u8, width))
            }
            Read::Container(t) if t == rt.types().type_ => bits as usize as DyadPtr,
            _ if at.is_whole() => bits as usize as DyadPtr,
            _ => super::tape::node_operand(rt, bits as usize as DyadPtr)?,
        })
    }))
}

/// Whether the value `node` gives, held by its address, is still there when the placed node runs:
/// nothing ends it, a `dyad` is a node of the store, or the right side made or moved it for the
/// field that takes the node (›A filled `free` is the value's teardown; one name owns each value‹
/// [[R65]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn outlives(types: &Core, node: DyadPtr, at: At) -> bool {
    use super::drop_model::{teardown_of, teardown_of_type, Teardown};
    matches!(teardown_of_type(types, output_type(types, node)), Teardown::Nothing | Teardown::Dyad)
        || at == At::Field && teardown_of(types, node) != Teardown::Nothing
}

/// How a node keeps its operand words, as [`describe`] reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// A call's arguments, null-terminated.
    Call,
    /// An operand record's roles, one word each.
    Tuple,
    /// An operand record's roles, then a null-terminated tail.
    List,
    /// The value under marks, which stand over what comes of it (›A gate word reads the nearest
    /// value to its right and gives it with its type gated‹ [[R102]]).
    Mark,
}

/// `node`'s operand words and how it keeps them; `None` for a node that has none.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn words_of(types: &Core, node: DyadPtr) -> Option<(Layout, Vec<DyadPtr>)> {
    if gate::is_value(node) {
        return Some((Layout::Mark, vec![gate::value_under(node)]));
    }
    Some(match describe(types, node) {
        Shape::Call { args, .. } => (Layout::Call, args),
        Shape::Tuple { slots } => (Layout::Tuple, slots.iter().map(|s| s.node).collect()),
        Shape::List { head, tail } => {
            (Layout::List, head.iter().map(|s| s.node).chain(tail).collect())
        }
        _ => return None,
    })
}

/// A node of `node`'s type keeping `words` the way `node` keeps its own; stand-in for #101.
///
/// # Safety
/// `layout` must be how [`words_of`] read `node`, and `words` as many reduced dyads as it gave.
unsafe fn rebuild(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    layout: Layout,
    words: &[DyadPtr],
) -> Result<DyadPtr, RunError> {
    if let Some((_, marks)) = gate::value_parts(node) {
        return gate::joined_onto(store, types, marks, words[0]);
    }
    let ty = dyad::ty(node);
    let mut words = words.to_vec();
    if layout != Layout::Tuple {
        words.push(std::ptr::null_mut());
    }
    // A record whose node `describe` reads slots of is not plain, so the node is laid out with the
    // words after its fields.
    if meta::is_record_type(ty) {
        words.extend_from_slice(super::run_body::tail_of(node));
    }
    Ok(store.alloc_words(ty, &words))
}
