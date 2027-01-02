// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `scope`: the type of a scope node, the parser's membership marker and, for
//! a block, the sequence node itself: `[exprs, op, parent, exit, held, flow, kept_as, as_line,
//! depth, fence, moved, value, kept, section, kept_by]`, the parent link and the numbers read off
//! it set at [`mint`], the expressions (the `dyads` field) pushed as each line completes, the op
//! set at [`fill`] when the block closes, and the exit, what the scope's end runs, and what its
//! lines' ends free, set when it closes.
//! DESIGN ›Meta-navigation walks the graph; the scope stack is the graph's own spine‹

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::drop_model::{Ends, ExitItem};
use super::flow::{Flow, ValueRead};
use super::place::{At, Made, Placed};
use super::{array, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::Constructed;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// Called before the build context exists, since the root scope is itself typed `scope`.
pub(super) fn register(store: &mut Store, type_: DyadPtr) -> DyadPtr {
    store.alloc_leaf(type_)
}

/// Returns the sequence leaf a sequence node references from its op slot.
/// DESIGN ›The scope's constructor is the driver‹: `scope (…)` is `(…)`; with
/// no bracket to its right, `scope` stands as the type.
pub(super) fn register_exec(cx: &mut Cx, scope_: DyadPtr, cs: &Callables) -> DyadPtr {
    cx.declare("scope", scope_);
    cx.metas.insert(scope_, |p, _id, tape| {
        if !p.reads_own_bracket(tape) {
            return Ok(Constructed::Decline);
        }
        p.expect_open()?;
        let body = p.parse_sequence()?;
        p.expect_close()?;
        tape.place_bracket(body);
        Ok(Constructed::Placed)
    });
    cx.lower.insert(scope_, lower);
    cx.placings.insert(scope_, place);
    callable::mint_native(cx.store, cs.callable, run, cs.seed_native)
}

/// A block that stands for its line is placed as that line, and a block of one line that holds no
/// name by its line, whose end stays the block's; any other is kept whole, its lines running where
/// it runs.
///
/// # Safety
/// As [`super::place::whole`].
unsafe fn place(rt: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    let line = value_of(rt.types(), node);
    if line != node {
        return super::place::place(rt, line, at);
    }
    let (Some(&[line]), true, []) = (exprs_of(node), kept_by(node).is_null(), exit_items(node))
    else {
        return super::place::whole(rt, node, at);
    };
    let make = match super::place::place(rt, line, at.in_block())? {
        Placed::New(make) => make,
        placed => return Ok(placed),
    };
    Ok(Placed::New(Box::new(move |rt| {
        // Only the placed block reaches its end, so what runs now is the running line's to end.
        super::drop_model::hold_made(rt, line, true);
        let made = make(rt)?;
        let types: *const Core = rt.types();
        let mut over = |line| with_exprs(rt.store(), &*types, node, &[line]);
        Ok(match made {
            Made::Node(line) => Made::Node(over(line)),
            Made::Frame(line) => Made::Frame(over(line)),
        })
    })))
}

/// The slots of a scope node's value, `[exprs, op, parent, exit, held, flow, kept_as, as_line,
/// depth, fence, moved, value, kept, section, kept_by]`. A `square_brackets` node holds as many,
/// laid out alike but for slot 2.
const EXPRS: usize = 0;
const OP: usize = 1;
/// Slot 2, which each bracket kind uses for its own thing: a scope's [`PARENT`], a
/// `square_brackets` node's `output_type`.
const BY_KIND: usize = 2;
const PARENT: usize = BY_KIND;
/// Null, or an `array` of exit items (`drop_model::exit_item`) in line order.
const EXIT: usize = 3;
/// Null until [`held_lines`] reads the lines, then `void` where no line holds a value, else an
/// `array` whose item `i` is line `i`'s own: null, or an `array` of the nodes whose values that
/// line makes and nothing takes, which its end frees (›A value's teardown runs where its life
/// ends; the ending identity reads the type's `free` slot‹ [[R57]]).
const HELD: usize = 4;
/// How a closed block's lines end, once a walk has read it: null before, else a word,
/// `1 + gives + 2 * falls`, never an address.
const FLOW: usize = 5;
/// Null, or the type whose own names the scope's names are: for the block of a `{ … }` the record
/// its value is of, which other `{ … }` of the same shape share (›`{ … }` outside text is a scope
/// kept as a value, read with `.`‹ [[R374]]), and for the root scope and each `logos_v0_1_0 ( … )`
/// the version (›A version of Logos is a type, `logos_v0_1_0`: the core files write its fields
/// inside `logos_v0_1_0 ( … )` …‹ [[R408]]).
const KEPT_AS: usize = 6;
/// Null, or a word for a block of one line that stands for that line: what the line holds, the
/// line around the block holds, so the block runs and lowers as its line there.
const AS_LINE: usize = 7;
/// A word, never an address: how many scopes lie between this one and the outermost, its parent's
/// plus one, 0 with no parent (›A scope node links only to its enclosing scope, spelled `back`‹
/// [[R315]]).
const DEPTH: usize = 8;
/// A word, never an address: the depth of the nearest scope at or around this one whose lines
/// run again or later, a loop's or a function's, 0 where none does, since the outermost runs once.
const FENCE: usize = 9;
/// For a closed block of its own lines that keeps it ([`KEPT_MOVED`]), the node its value moves
/// out at, null for none (`drop_model::keep_moved`).
const MOVED: usize = 10;
/// For a closed block whose lines' value has been read ([`KEPT_VALUE`]), the type of that value,
/// null where no line gives one (`flow::value_read`).
const VALUE: usize = 11;
/// A word, never an address: [`KEPT_MOVED`], [`KEPT_VALUE`] and [`KEPT_UNLANDED`], and above
/// [`ENDS_SHIFT`] who owns the kept value, an [`Ends`]. What is kept is
/// marked here, not by the block's own address, which a copy of the node does not share.
const KEPT: usize = 12;
const KEPT_MOVED: usize = 1;
const KEPT_VALUE: usize = 2;
/// Whether the kept value is `ValueRead::unlanded`.
const KEPT_UNLANDED: usize = 4;
const ENDS_SHIFT: u32 = 3;
/// Null, or the section a scope two or more inside the outermost stands in, once [`section_of`]
/// asked for it or [`mark_section`] made the scope one.
const SECTION: usize = 13;
/// Null, or for the block of a `{ … }` the line that makes its value. It runs after every line
/// written in the block and is none of them, so `dyads` leaves it out.
const KEPT_BY: usize = 14;
pub(crate) const SLOTS: usize = KEPT_BY + 1;
/// The slots that hold a number, never an address.
pub(crate) const NUMBERS: [usize; 5] = [FLOW, AS_LINE, DEPTH, FENCE, KEPT];

/// The block's membership key while it parses, and the sequence node once
/// [`fill`] gives it its expressions; `parent` is null at the arche. A scope that
/// holds names alone (the root, a type's member scope) is minted with no parent.
/// `depth` is `parent`'s plus one, 0 with no parent; `fence` is `depth` for a scope whose lines
/// run again or later, else `parent`'s, 0 with no parent.
pub(crate) fn mint(
    store: &mut Store,
    scope_ty: DyadPtr,
    parent: DyadPtr,
    depth: usize,
    fence: usize,
) -> DyadPtr {
    let none = std::ptr::null_mut();
    let mut slots = [none; SLOTS];
    slots[PARENT] = parent;
    slots[DEPTH] = std::ptr::without_provenance_mut(depth);
    slots[FENCE] = std::ptr::without_provenance_mut(fence);
    store.alloc_words(scope_ty, &slots)
}

/// How many scopes lie between `node` and the outermost, set at [`mint`].
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn depth_of(node: DyadPtr) -> usize {
    (*(dyad::value(node) as *const DyadPtr).add(DEPTH)).addr()
}

/// The depth of the nearest scope at or around `node` whose lines run again or later, 0 where
/// none does, set at [`mint`].
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn fence_of(node: DyadPtr) -> usize {
    (*(dyad::value(node) as *const DyadPtr).add(FENCE)).addr()
}

/// The type whose own names `node`'s names are: the record a `{ … }`'s block is kept as a value
/// of, or the version, of the root scope and its brackets; null of any other scope.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn kept_as(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(KEPT_AS)
}

/// The names of `node` are the type `ty`'s own, as [`kept_as`] gives it.
///
/// # Safety
/// `node` must be a scope node from the store and `ty` the record of its `{ … }` or the version.
pub(crate) unsafe fn set_kept_as(node: DyadPtr, ty: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr).add(KEPT_AS) = ty;
}

/// The line that makes the value of the block `node`, when it is a `{ … }`'s; null otherwise.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn kept_by(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(KEPT_BY)
}

/// `line` makes the value of the block `node`, a `{ … }`'s.
///
/// # Safety
/// `node` must be a scope node from the store and `line` a reduced dyad.
pub(crate) unsafe fn set_kept_by(node: DyadPtr, line: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr).add(KEPT_BY) = line;
}

/// How the closed block `node`'s lines end, if a walk has read it.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn kept_flow(node: DyadPtr) -> Option<Flow> {
    let word = *(dyad::value(node) as *const DyadPtr).add(FLOW) as usize;
    (word != 0).then(|| Flow {
        gives: (word - 1) & 1 != 0,
        falls: (word - 1) & 2 != 0,
        unwritten: (word - 1) & 4 != 0,
    })
}

/// Keeps how `node`'s lines end, once it is closed, so no walk reads them again (›Reading a
/// program takes time in step with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// `node` must be a scope node from the store, and `flow` how its lines end.
pub(crate) unsafe fn keep_flow(node: DyadPtr, flow: Flow) {
    let slots = dyad::value(node) as *mut DyadPtr;
    if (*slots.add(OP)).is_null() {
        return;
    }
    let word =
        1 + usize::from(flow.gives) + 2 * usize::from(flow.falls) + 4 * usize::from(flow.unwritten);
    *slots.add(FLOW) = std::ptr::without_provenance_mut(word);
}

/// The node the closed block `node`'s value moves out at, `None` for none, if it keeps that.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn kept_moved(node: DyadPtr) -> Option<Option<DyadPtr>> {
    let moved = *(dyad::value(node) as *const DyadPtr).add(MOVED);
    (kept_word(node) & KEPT_MOVED != 0).then(|| (!moved.is_null()).then_some(moved))
}

/// Keeps the node the closed block `node`'s value moves out at, so no walk reads its lines again
/// (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// `node` must be a closed scope node from the store, and `moved` what its value moves out at.
pub(crate) unsafe fn keep_moved(node: DyadPtr, moved: Option<DyadPtr>) {
    *(dyad::value(node) as *mut DyadPtr).add(MOVED) = moved.unwrap_or(std::ptr::null_mut());
    set_kept_word(node, kept_word(node) | KEPT_MOVED);
}

/// The value the closed block `node`'s lines give, `None` where none gives one, if it keeps that.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn kept_value(node: DyadPtr) -> Option<Option<ValueRead>> {
    let word = kept_word(node);
    let ty = *(dyad::value(node) as *const DyadPtr).add(VALUE);
    let ends = [Ends::Neither, Ends::Borrowed, Ends::Made, Ends::Differ][word >> ENDS_SHIFT];
    let unlanded = word & KEPT_UNLANDED != 0;
    (word & KEPT_VALUE != 0).then(|| (!ty.is_null()).then_some(ValueRead { ty, ends, unlanded }))
}

/// Keeps the value the closed block `node`'s lines give, so no read walks them again (›Reading a
/// program takes time in step with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// `node` must be a closed scope node from the store, and `value` what its lines give.
pub(crate) unsafe fn keep_value(node: DyadPtr, value: Option<ValueRead>) {
    *(dyad::value(node) as *mut DyadPtr).add(VALUE) = value.map_or(std::ptr::null_mut(), |v| v.ty);
    let ends = value.map_or(Ends::Neither, |v| v.ends) as usize;
    let unlanded = if value.is_some_and(|v| v.unlanded) { KEPT_UNLANDED } else { 0 };
    let word = (kept_word(node) & KEPT_MOVED) | KEPT_VALUE | unlanded | (ends << ENDS_SHIFT);
    set_kept_word(node, word);
}

/// # Safety
/// `node` must be a scope node from the store.
unsafe fn kept_word(node: DyadPtr) -> usize {
    (*(dyad::value(node) as *const DyadPtr).add(KEPT)).addr()
}

/// # Safety
/// `node` must be a scope node from the store.
unsafe fn set_kept_word(node: DyadPtr, word: usize) {
    *(dyad::value(node) as *mut DyadPtr).add(KEPT) = std::ptr::without_provenance_mut(word);
}

/// Drops what [`keep_flow`], [`keep_moved`], [`keep_value`] and [`held_lines`] kept, once a line
/// of `node`, or a node that gives its value, changed.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn forget_kept(node: DyadPtr) {
    let slots = dyad::value(node) as *mut DyadPtr;
    for slot in [FLOW, MOVED, VALUE, KEPT, HELD] {
        *slots.add(slot) = std::ptr::null_mut();
    }
}

/// The block closed: it runs as a sequence over its `dyads`.
///
/// # Safety
/// `node` must be a scope [`mint`] built; nothing else may hold its slots.
pub(crate) unsafe fn fill(types: &Core, node: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr).add(OP) = types.ops.scope_;
}

/// The block of one line closed, standing for that line, whose ends the line around it holds:
/// a reader of its value takes the line, and the block runs as the line where a taker of the
/// bracket lands it (›A scope's value is what it evaluates to, and `return` is an optional early
/// exit from the enclosing function‹ [[R207]]).
///
/// # Safety
/// As [`fill`]; `node` must hold exactly one line.
pub(crate) unsafe fn fill_as_line(types: &Core, node: DyadPtr) {
    fill(types, node);
    *(dyad::value(node) as *mut DyadPtr).add(AS_LINE) = std::ptr::without_provenance_mut(1);
}

/// What a reader of `node`'s value reads: for a block that stands for its line, that line, read
/// through every such block; any other node itself (›A scope's value is what it evaluates to, and
/// `return` is an optional early exit from the enclosing function‹ [[R207]]). A tape cell asks it
/// of the node it holds, and so does every reader of a node a parse holds.
///
/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn value_of(types: &Core, node: DyadPtr) -> DyadPtr {
    let mut node = node;
    while !node.is_null() && dyad::ty(node) == types.scope {
        let Some(line) = line_of(node) else { break };
        node = line;
    }
    node
}

/// [`value_of`] the node `node` names, read through its binding, and of that its binding.
///
/// # Safety
/// As [`value_of`].
pub(crate) unsafe fn value_node(types: &Core, node: DyadPtr) -> DyadPtr {
    types.through(value_of(types, types.through(node)))
}

/// The line `node` hands on where it is taken whole: [`value_of`] it, with the marks on the block
/// and on the line taken off.
///
/// # Safety
/// As [`value_of`].
pub(crate) unsafe fn whole_line(types: &Core, node: DyadPtr) -> DyadPtr {
    use super::gate::value_under;
    value_under(value_of(types, value_under(node)))
}

/// The line the block `node` stands for, where [`fill_as_line`] closed it; `None` for a block of
/// its own.
///
/// # Safety
/// `node` must be a scope node from the store.
unsafe fn line_of(node: DyadPtr) -> Option<DyadPtr> {
    let as_line = !(*(dyad::value(node) as *const DyadPtr).add(AS_LINE)).is_null();
    as_line.then(|| exprs_of(node).and_then(|lines| lines.first().copied())).flatten()
}

/// The scope's `dyads`, made empty on first read.
///
/// # Safety
/// `node` must be a scope or `square_brackets` node from the store.
pub(crate) unsafe fn dyads(store: &mut Store, array_ty: DyadPtr, node: DyadPtr) -> DyadPtr {
    let slot = (dyad::value(node) as *mut DyadPtr).add(EXPRS);
    if (*slot).is_null() {
        *slot = array::build(store, array_ty, &[]);
    }
    *slot
}

/// The scope's `dyads` are `lines`.
///
/// # Safety
/// `node` must be a scope node from the store; `lines` reduced dyads.
pub(crate) unsafe fn set_dyads(
    store: &mut Store,
    array_ty: DyadPtr,
    node: DyadPtr,
    lines: &[DyadPtr],
) {
    *(dyad::value(node) as *mut DyadPtr).add(EXPRS) = array::build(store, array_ty, lines);
}

/// A line of the scope is complete: it joins `dyads` while the scope is still
/// open, so a read inside it sees the lines above.
///
/// # Safety
/// `node` must be a scope node from the store; `item` a reduced dyad.
pub(crate) unsafe fn push_item(store: &mut Store, array_ty: DyadPtr, node: DyadPtr, item: DyadPtr) {
    let arr = dyads(store, array_ty, node);
    if !arr.is_null() {
        array::push(store, arr, item);
    }
}

/// Line `k` of the scope is `item` from here.
///
/// # Safety
/// `node` must be a scope or `square_brackets` node from the store holding more than `k` lines;
/// `item` a reduced dyad.
pub(crate) unsafe fn set_item(node: DyadPtr, k: usize, item: DyadPtr) {
    let (len, lines) = array::parts(exprs_array(node));
    debug_assert!(k < len, "line {k} of a scope with {len}");
    *(lines as *mut DyadPtr).add(k) = item;
}

/// Null for a scope that is no sequence yet: a record or parameter scope, one whose
/// lines nobody has read.
///
/// # Safety
/// `node` must be a scope or `square_brackets` node from the store.
pub(crate) unsafe fn exprs_array(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(EXPRS)
}

/// # Safety
/// `node` must be a scope or `square_brackets` node from the store; the store must
/// outlive the returned slice.
pub(crate) unsafe fn exprs_of<'a>(node: DyadPtr) -> Option<&'a [DyadPtr]> {
    let arr = exprs_array(node);
    if arr.is_null() {
        None
    } else {
        Some(array::items(arr))
    }
}

/// The slots of the lines `node` runs, in order: each line written in it, then the one that makes
/// a `{ … }`'s value.
///
/// # Safety
/// `node` must be a scope node from the store, its lines unchanged in number while the slots are
/// read.
pub(crate) unsafe fn run_slots(node: DyadPtr) -> impl DoubleEndedIterator<Item = *mut DyadPtr> {
    let written = exprs_array(node);
    let (len, lines) =
        if written.is_null() { (0, std::ptr::null()) } else { array::parts(written) };
    let made = (dyad::value(node) as *mut DyadPtr).add(KEPT_BY);
    (0..len).map(move |i| lines.cast_mut().add(i)).chain((!(*made).is_null()).then_some(made))
}

/// The lines in [`run_slots`].
///
/// # Safety
/// As [`run_slots`].
pub(crate) unsafe fn lines_run(node: DyadPtr) -> impl DoubleEndedIterator<Item = DyadPtr> {
    run_slots(node).map(|line| *line)
}

/// A closed sequence with `node`'s op and parent running `exprs` instead of the lines written in
/// it.
///
/// # Safety
/// `node` must be a closed sequence node from the store; `exprs` reduced dyads.
pub(crate) unsafe fn with_exprs(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    exprs: &[DyadPtr],
) -> DyadPtr {
    rebuilt(store, types, node, exprs, &[OP, PARENT, EXIT, DEPTH, FENCE, KEPT_BY])
}

/// A bracket of `bracket`'s kind holding `lines`: it keeps its [`BY_KIND`] slot and a scope's
/// depth and fence, and nothing its own lines made or that runs them.
///
/// # Safety
/// `bracket` must be a scope or `square_brackets` node from the store; `lines` dyads from it.
pub(crate) unsafe fn holding(
    store: &mut Store,
    types: &Core,
    bracket: DyadPtr,
    lines: &[DyadPtr],
) -> DyadPtr {
    rebuilt(store, types, bracket, lines, &[BY_KIND, DEPTH, FENCE])
}

/// A node of `node`'s kind holding `lines`, with `node`'s slots `kept`.
///
/// # Safety
/// As [`holding`]; `kept` slots below [`SLOTS`].
unsafe fn rebuilt(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
    lines: &[DyadPtr],
    kept: &[usize],
) -> DyadPtr {
    let slots = dyad::value(node) as *const DyadPtr;
    let mut words = [std::ptr::null_mut(); SLOTS];
    words[EXPRS] = array::build(store, types.array_, lines);
    for &k in kept {
        words[k] = *slots.add(k);
    }
    store.alloc_words(dyad::ty(node), &words)
}

/// What each line of a scope frees at its end ([`HELD`]).
#[derive(Clone, Copy)]
pub(crate) struct HeldLines<'a>(&'a [DyadPtr]);

impl<'a> HeldLines<'a> {
    /// Whether no line holds a value.
    pub(crate) fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    /// The nodes whose values line `i` frees at its end.
    pub(crate) fn at(self, i: usize) -> &'a [DyadPtr] {
        // SAFETY: an item of a `HELD` array is null or an array [`plans_at`] made.
        self.0.get(i).map_or(&[], |&list| unsafe { items_or_none(list) })
    }
}

/// [`HELD`], read off the lines ([`super::drop_model::made_by_line`]) when the scope first runs. A
/// `parse` writes the lines of the brackets on its own tape alone, which have not run yet.
///
/// # Safety
/// `node` must be a closed scope node from the store; the store must outlive what is returned.
pub(crate) unsafe fn held_lines<'a>(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> HeldLines<'a> {
    let held = (dyad::value(node) as *mut DyadPtr).add(HELD);
    plans_at(store, types, held, || super::drop_model::made_by_line(types, node))
}

/// The lists `held` keeps, one a line, as [`HELD`] does; `read` gives them where it is null.
///
/// # Safety
/// `held` must be a slot of a node from the store, which must outlive what is returned, null
/// before the first call.
pub(super) unsafe fn plans_at<'a>(
    store: &mut Store,
    types: &Core,
    held: *mut DyadPtr,
    read: impl FnOnce() -> Vec<Vec<DyadPtr>>,
) -> HeldLines<'a> {
    if (*held).is_null() {
        let lists = read();
        *held = if lists.iter().all(Vec::is_empty) {
            types.void_
        } else {
            let lists: Vec<DyadPtr> = lists
                .iter()
                .map(|made| match made.is_empty() {
                    true => std::ptr::null_mut(),
                    false => array::build(store, types.array_, made),
                })
                .collect();
            array::build(store, types.array_, &lists)
        };
    }
    HeldLines(if *held == types.void_ { &[] } else { array::items(*held) })
}

/// The items of `array`, none where it is null.
///
/// # Safety
/// `array` must be null or an array node from the store, which must outlive the returned slice.
pub(crate) unsafe fn items_or_none<'a>(array: DyadPtr) -> &'a [DyadPtr] {
    if array.is_null() {
        &[]
    } else {
        array::items(array)
    }
}

/// # Safety
/// `node` must be a scope node from the store; the store must outlive the returned slice.
pub(crate) unsafe fn exit_items<'a>(node: DyadPtr) -> &'a [DyadPtr] {
    items_or_none(*(dyad::value(node) as *const DyadPtr).add(EXIT))
}

/// The scope's exit is `items` from here.
///
/// # Safety
/// `node` must be a scope node from the store; `items` exit items.
pub(crate) unsafe fn set_exit(
    store: &mut Store,
    array_ty: DyadPtr,
    node: DyadPtr,
    items: &[DyadPtr],
) {
    *(dyad::value(node) as *mut DyadPtr).add(EXIT) = array::build(store, array_ty, items);
}

/// Appends `items` to the scope's exit, the array made on first use.
///
/// # Safety
/// `node` must be a scope node from the store; `items` exit items.
pub(crate) unsafe fn extend_exit(
    store: &mut Store,
    array_ty: DyadPtr,
    node: DyadPtr,
    items: &[DyadPtr],
) {
    if items.is_empty() {
        return;
    }
    let slot = (dyad::value(node) as *mut DyadPtr).add(EXIT);
    if (*slot).is_null() {
        *slot = array::build(store, array_ty, &[]);
    }
    for &item in items {
        array::push(store, *slot, item);
    }
}

/// The scope's end, reached after `reached` of its lines completed: every exit item held
/// there runs, last first, an authored `defer` its expression and a held name its
/// value's teardown (DESIGN ›A value's teardown runs where its life ends; the ending
/// identity reads the type's `free` slot‹ [[R57]]). Compiled, `Lowerer::end_to`.
///
/// # Safety
/// `node` must be a scope node from the store, its places laid out in the frame `rt` runs.
pub(crate) unsafe fn run_exit(
    rt: &mut Runtime,
    node: DyadPtr,
    reached: usize,
) -> Result<(), RunError> {
    run_exit_items(rt, node, |_, item| item.held_at(reached))
}

/// The scope's end after its line `failed` faulted: what [`run_exit`] would run there, and what
/// that line ended and did not reach (DESIGN ›`free` and `move` end a name; no drop flag‹).
///
/// # Safety
/// As [`run_exit`].
unsafe fn run_exit_after_fault(
    rt: &mut Runtime,
    node: DyadPtr,
    failed: usize,
) -> Result<(), RunError> {
    run_exit_items(rt, node, |types, item| item.held_at_fault(types, failed))
}

/// A fault stops the end. A `defer` line's values end with it, when the exit runs it.
///
/// # Safety
/// As [`run_exit`].
unsafe fn run_exit_items(
    rt: &mut Runtime,
    node: DyadPtr,
    runs: impl Fn(&crate::Core, &ExitItem) -> bool,
) -> Result<(), RunError> {
    for &item in exit_items(node).iter().rev() {
        let item = super::drop_model::exit_item_of(item);
        if runs(rt.types(), &item) {
            item.run(rt)?;
        }
    }
    Ok(())
}

/// Null at the arche.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn parent_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(PARENT)
}

#[cfg(test)]
thread_local! {
    /// How many scopes [`section_of`] stepped through on this thread.
    pub(crate) static SECTION_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `node` is the scope of its chain just inside the outermost, where the section a
/// program's text is read in stands. `Core::start_scope` stands there too, and no text is read in
/// it: a file the start reads has its section one scope further in, made one by [`mark_section`].
///
/// # Safety
/// `node` must be a scope node from the store.
unsafe fn is_section(node: DyadPtr) -> bool {
    let parent = parent_of(node);
    !parent.is_null() && parent_of(parent).is_null()
}

/// Makes `node` a section where it stands further in than one: the walk of [`section_of`] stops at
/// a scope that keeps an answer.
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn mark_section(node: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr).add(SECTION) = node;
}

/// The section `node` stands in. None for a scope with no parent: the root, or a member scope Rust
/// made; a type's member scope that a program opens stands in the program's section. Each scope
/// the walk passes keeps the answer, so no lookup steps past it again (›Reading a program takes
/// time in step with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// `node` must be a scope node from the store.
pub(crate) unsafe fn section_of(node: DyadPtr) -> Option<DyadPtr> {
    let kept = |at: DyadPtr| (dyad::value(at) as *mut DyadPtr).add(SECTION);
    if parent_of(node).is_null() {
        return None;
    }
    let mut at = node;
    let section = loop {
        #[cfg(test)]
        SECTION_STEPS.with(|n| n.set(n.get() + 1));
        if is_section(at) {
            break at;
        }
        if !(*kept(at)).is_null() {
            break *kept(at);
        }
        at = parent_of(at);
    };
    let mut at = node;
    while at != section && (*kept(at)).is_null() {
        #[cfg(test)]
        SECTION_STEPS.with(|n| n.set(n.get() + 1));
        *kept(at) = section;
        at = parent_of(at);
    }
    Some(section)
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a sequence node; its first slot is its expression array.
    unsafe {
        let line = value_of(rt.types(), node);
        if line != node {
            return rt.run(line);
        }
        run_given(rt, node).map(|given| given.unwrap_or(0))
    }
}

/// The scope run as a line: the value its first line that gives one gave, its lines after that
/// never run, or `None` where every line went on without one (›A scope's value is what it
/// evaluates to, and `return` is an optional early exit from the enclosing function‹ [[R207]]).
///
/// # Safety
/// `node` must be a sequence node from the store.
pub(super) unsafe fn run_given(rt: &mut Runtime, node: DyadPtr) -> Result<Option<i64>, RunError> {
    let line = value_of(rt.types(), node);
    if line != node {
        return rt.run_line(line);
    }
    if exprs_array(node).is_null() {
        return Err(RunError::EmptyScope);
    }
    rt.push_plan(&[]);
    let ran = run_lines(rt, node);
    rt.pop_plan();
    ran
}

/// The scope's lines from its cursor, each ended as it completes, then its end.
///
/// # Safety
/// `node` must be a sequence node from the store.
unsafe fn run_lines(rt: &mut Runtime, node: DyadPtr) -> Result<Option<i64>, RunError> {
    let start = rt.take_cursor(node);
    // The pass ran the line that gave the value in this frame already.
    if let Some(value) = start.given {
        run_exit(rt, node, start.at + 1)?;
        return Ok(Some(value));
    }
    let mut reached = start.at;
    let types = rt.types();
    let lists = held_lines(rt.store(), types, node);
    for (i, expr) in lines_run(node).enumerate().skip(start.at) {
        if !lists.is_empty() {
            rt.set_plan(lists.at(i));
        }
        // A line's scratch is freed with the line; a value given is handed on with its own.
        let mark = rt.stack_mark();
        let held = rt.line_mark();
        let ran = rt.run_line(expr);
        match super::drop_model::end_line(rt, held, ran) {
            Ok(None) => {
                rt.stack_release(mark);
                reached = i + 1;
            }
            // The line that gave the value completed and ends the scope.
            Ok(Some(value)) => {
                run_exit(rt, node, i + 1)?;
                return Ok(Some(value));
            }
            // A `return` leaves through this scope: what it holds at line `i` ends.
            Err(RunError::Return(v)) => {
                run_exit(rt, node, i)?;
                return Err(RunError::Return(v));
            }
            // A fault ends the scope from line `i`; the fault is the error shown, whatever
            // its cleanup meets (DESIGN ›A checked error is a fault: the task that hit it is
            // cancelled‹).
            Err(fault) => {
                let _ = run_exit_after_fault(rt, node, i);
                return Err(fault);
            }
        }
    }
    run_exit(rt, node, reached)?;
    Ok(None)
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let line = value_of(lw.types(), node);
        if line != node {
            return lw.lower(line);
        }
        if exprs_array(node).is_null() {
            return Err(CompileError::EmptyScope);
        }
        lw.lower_scope(node)?.ok_or(CompileError::EmptyScope)
    }
}

/// [`run_given`]'s lowering: the value a line gives passes out.
///
/// # Safety
/// As [`run`].
pub(super) unsafe fn lower_given(lw: &mut Lowerer, node: DyadPtr) -> Result<(), CompileError> {
    let line = value_of(lw.types(), node);
    if line != node {
        return super::flow::lower_line(lw, line);
    }
    if exprs_array(node).is_null() {
        return Err(CompileError::EmptyScope);
    }
    lw.lower_scope_given(node).map(|_| ())
}
