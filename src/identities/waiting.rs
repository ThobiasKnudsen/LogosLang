// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What waits for the run to parse it, since a type its parse needs is known only then: the part
//! of a line of a body that reads a `dyad` value or reads after a type any node gives only then,
//! or a `while` condition that reads a `dyad` call, parsed where it is written up to that read and
//! from there each time it runs, over the nodes and types such values hold then (›A `dyad ?`
//! place is transparent: a placeholder for a new node of any type‹ [[R293]], ›A type known only
//! when the program runs still works; what needs it is parsed when its line runs‹ [[R377]]).

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::drop_model::hold_made;
use super::place::{self, At, Placed};
use super::{array, meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad::{self, DyadPtr};
use crate::parse::{Assoc, HeldLine};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct WaitingIds {
    /// `[text, cells, scope, frames, into, op, output_type, own]`: `into` is the type the line's
    /// value lands in, null for a line whose value nothing takes; `own` the `own` word where
    /// `into` says the value is made for whoever takes it.
    pub line: DyadPtr,
    pub line_leaf: DyadPtr,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> WaitingIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["text", "cells", "scope", "frames", "into", "op", "output_type", "own"],
        &[],
    );
    let line = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(line, lower_line);
    cx.placings.insert(line, place_line);
    let line_leaf = callable::mint_native(cx.store, cs.callable, run_line, cs.seed_native);
    WaitingIds { line, line_leaf }
}

/// A line is parsed when it runs, and placed it runs as the write does: what stands in its place is
/// the line the parse makes of it, placed (›A type known only when the program runs still works;
/// what needs it is parsed when its line runs‹ [[R377]]). What is written before it may write a
/// place its parse reads, so it is parsed only once that has run.
///
/// # Safety
/// `node` must be a node from [`build_line`].
unsafe fn place_line(_: &mut Runtime, node: DyadPtr, at: At) -> Result<Placed, RunError> {
    Ok(Placed::New(Box::new(move |rt| {
        run_parsed(rt, node, true, |rt, line| {
            // A block's end frees what its placed line makes, so the running line holds of that
            // only what runs now.
            let in_block = at.within().block;
            if !in_block {
                hold_made(rt, line, true);
            }
            let placed = place::place(rt, line, at)?;
            if in_block {
                hold_made(rt, line, true);
            }
            place::make(rt, line, placed)
        })
    })))
}

/// Compiled code has baked the decisions a type's fields drive, so it cannot parse a line when it
/// runs (›A type known only when the program runs still works; what needs it is parsed when its
/// line runs‹ [[R377]]).
fn lower_line(_: &mut Lowerer, _: DyadPtr) -> Result<Value, CompileError> {
    Err(CompileError::ParsedAtRun)
}

/// The slot of a `u64` node whose value is the address of the line's [`HeldLine`].
pub(crate) const CELLS: usize = 1;
const INTO: usize = 4;
const LINE_OUTPUT: usize = 6;
const OWN: usize = 7;

/// `text` holds the line; `line` must live for the run; `scope` is the scope open where it is
/// written, `frames` the `fn` nodes open there, outermost first.
pub(crate) fn build_line(
    store: &mut Store,
    types: &Core,
    text: DyadPtr,
    line: *mut HeldLine,
    scope: DyadPtr,
    frames: &[DyadPtr],
) -> DyadPtr {
    let u64_ty = types.numtypes[super::NumType::U64 as usize];
    let cells = store.alloc_blob(u64_ty, &(line as usize as u64).to_ne_bytes());
    let frames = if frames.is_empty() {
        std::ptr::null_mut()
    } else {
        array::build(store, types.array_, frames)
    };
    let none = std::ptr::null_mut();
    let ops = [text, cells, scope, frames, none, types.waiting.line_leaf, types.void_, none];
    store.alloc_words(types.waiting.line, &ops)
}

/// The line `node` gives a value of `into`, which its parse at run lands there as a function's
/// last value lands in its result, one it only borrows as its copy (›A last value moves out‹
/// [[R66]]).
///
/// # Safety
/// `node` must be a node from [`build_line`] that has not run.
pub(crate) unsafe fn set_into(types: &Core, node: DyadPtr, into: DyadPtr) {
    let ops = dyad::value(node) as *mut DyadPtr;
    *ops.add(INTO) = into;
    *ops.add(LINE_OUTPUT) = into;
    let own = super::drop_model::made_for_taker(types, into);
    *ops.add(OWN) = if own { types.own_ } else { std::ptr::null_mut() };
}

/// Where `value` ends in a line held for the run, itself, a block's last line or an `if`'s arm,
/// that line lands its value in `into` when it runs, unless its type is written, as a call's is:
/// it gives that one. Whether such a line gives a value is known only when it runs, so where a
/// value is needed the line that ends the block gives it. Whether one lands in `into`.
///
/// # Safety
/// `value` must be null or a reduced dyad from the store, parsed just now; `into` a type node.
pub(crate) unsafe fn lands_in(types: &Core, value: DyadPtr, into: DyadPtr) -> bool {
    if value.is_null() {
        return false;
    }
    let ty = dyad::ty(value);
    if ty == types.waiting.line {
        if typed_by_run(types, value) {
            set_into(types, value, into);
        }
        return lands_as(types, value, into);
    }
    if ty == types.scope {
        let lands = last_line(types, value).is_some_and(|line| lands_in(types, line, into));
        if lands {
            super::scope::forget_kept(value);
        }
        return lands;
    }
    if ty == types.if_ {
        let (then, els) = super::if_mod::arm_slots(value);
        return lands_in(types, *then, into) | lands_in(types, *els, into);
    }
    false
}

/// Whether `node` is a line held for the run whose type only that run gives.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn typed_by_run(types: &Core, node: DyadPtr) -> bool {
    lands_as(types, node, std::ptr::null_mut()) || lands_as(types, node, types.dyad_)
}

/// Whether `node` is a line held for the run that lands its value in `into`.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn lands_as(types: &Core, node: DyadPtr, into: DyadPtr) -> bool {
    dyad::ty(node) == types.waiting.line && line_parts(node).4 == into
}

/// The line of the block `scope` that [`lands_in`] lands: its last line that is not prose.
///
/// # Safety
/// `scope` must be a scope node from the store.
pub(crate) unsafe fn last_line(types: &Core, scope: DyadPtr) -> Option<DyadPtr> {
    super::scope::lines_run(scope).rev().find(|&line| !super::flow::is_prose(types, line))
}

/// The parts [`build_line`] stored: text, line, scope, the open `fn` nodes, `into`.
///
/// # Safety
/// `node` must be a node from `build_line`; the store must outlive the returned slice.
pub(crate) unsafe fn line_parts<'a>(
    node: DyadPtr,
) -> (DyadPtr, *mut HeldLine, DyadPtr, &'a [DyadPtr], DyadPtr) {
    let ops = dyad::value(node) as *const DyadPtr;
    let line = std::ptr::read_unaligned(dyad::value(*ops.add(CELLS)) as *const u64);
    let frames = *ops.add(3);
    let frames = if frames.is_null() { &[][..] } else { array::items(frames) };
    (*ops, line as usize as *mut HeldLine, *ops.add(2), frames, *ops.add(INTO))
}

/// `node` run as a line of its scope where nothing lands its value: what it gives ends its block
/// and passes out, or is refused where a scope it reaches gives none (›A scope's value is what it
/// evaluates to, and `return` is an optional early exit from the enclosing function‹ [[R207]]),
/// neither of which a line parsed at run can do, so the run stops rather than drop the value;
/// stand-in for #697.
///
/// # Safety
/// `node` must be a node from [`build_line`] that nothing landed.
pub(crate) unsafe fn run_unlanded(
    rt: &mut Runtime,
    node: DyadPtr,
) -> Result<Option<i64>, RunError> {
    let (text, line, ..) = line_parts(node);
    let gave = run_parsed(rt, node, false, |rt, built| {
        hold_made(rt, built, false);
        run_built(rt, line, built, |rt| rt.run_line(built))
    })?;
    if gave.is_none() {
        return Ok(None);
    }
    let text = std::str::from_utf8(super::string::text(text)).expect("copied from the source text");
    let why = (*line).value_refused().unwrap_or(
        "this line gave a value, which ends its block and passes out of it, and a line parsed \
         only when it runs cannot pass a value out yet",
    );
    let at = crate::report::render("held line", text, 0, why);
    Err(RunError::HeldValueThrown(Box::new(at)))
}

fn run_line(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build_line`, whose op slot holds this leaf.
    unsafe {
        let line = line_parts(node).1;
        run_parsed(rt, node, false, |rt, built| {
            hold_made(rt, built, true);
            run_built(rt, line, built, |rt| rt.run(built))
        })
    }
}

/// `run` over what `node` is parsed as, `placed` where a write keeps that. What the parse ran
/// early and nothing took, the running line holds to its end as it holds what its other parts make
/// (›Holding is decided at the binding site, parameters included‹ [[R61]]).
///
/// # Safety
/// `node` must be a node from [`build_line`].
unsafe fn run_parsed<T>(
    rt: &mut Runtime,
    node: DyadPtr,
    placed: bool,
    run: impl FnOnce(&mut Runtime, DyadPtr) -> Result<T, RunError>,
) -> Result<T, RunError> {
    let mark = rt.line_mark();
    let mut stood = Vec::new();
    let ran = rt.parse_waiting(node, placed, &mut stood).and_then(|built| run(rt, built));
    rt.hold_stood(mark, stood);
    ran
}

/// `run`, which runs `built`, what `line` was parsed as: asked as the node the line stands in was,
/// where that runs for a line that keeps what it gives.
///
/// # Safety
/// `built` must be a reduced dyad from the store, `line` the held line it was parsed from.
unsafe fn run_built<T>(
    rt: &mut Runtime,
    line: *const HeldLine,
    built: DyadPtr,
    run: impl FnOnce(&mut Runtime) -> Result<T, RunError>,
) -> Result<T, RunError> {
    match (*line).beside().get() {
        Some(own) => super::frozen::run_once(rt, built, Some(own), run),
        None => run(rt),
    }
}
