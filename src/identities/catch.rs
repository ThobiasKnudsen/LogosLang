// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `catch`: the `T!` on its left handled on the spot, its `value`, or where it holds `err`, what
//! the arm on its right gives, landed in `T`; the arm may leave instead. The node is `[lhs,
//! choice, op, output_type]`, run in that order: `lhs`, a value the line makes and keeps,
//! null where the `T!` is a place; and `choice`, `if v holds err (arm) else (v.value)`.
//! ›Target: errors are values (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad::{self, DyadPtr};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct CatchIds {
    /// The word, and the type of the node it builds.
    pub catch: DyadPtr,
    pub leaf: DyadPtr,
}

/// Read as it is lexed, as `if` is: it takes the node on its left and reads its arm.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> CatchIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::READER,
        crate::parse::Assoc::Left,
        &["lhs", "choice", "op", "output_type"],
        &["lhs", "choice"],
    );
    let catch = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `catch` carries the record just built, whose roles name `choice`.
    unsafe { meta::install_hands_on(catch, &["choice"], &[]) };
    cx.declare("catch", catch);
    cx.metas.insert(catch, |p, _id, tape| {
        if !p.finds_right_side(tape) {
            return Ok(crate::parse::Constructed::Decline);
        }
        p.construct_catch(tape)
    });
    cx.lower.insert(catch, lower);
    cx.placings.insert(catch, super::place::by_arms);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    CatchIds { catch, leaf }
}

/// The `catch` node over `first`, null or the kept value to run first, and `choice`, which gives
/// a value of `output_type`.
pub(crate) fn build(
    store: &mut Store,
    types: &Core,
    first: DyadPtr,
    choice: DyadPtr,
    output_type: DyadPtr,
) -> DyadPtr {
    store.alloc_words(types.catch.catch, &[first, choice, types.catch.leaf, output_type])
}

/// # Safety
/// `node` must be a `catch` node [`build`] made.
unsafe fn parts(node: DyadPtr) -> [DyadPtr; 2] {
    let ops = dyad::value(node) as *const DyadPtr;
    [*ops, *ops.add(1)]
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `catch` node, its parts reduced dyads, the first null where it reads a
    // place.
    unsafe {
        let [first, choice] = parts(node);
        if !first.is_null() {
            rt.run(first)?;
        }
        rt.run(choice)
    }
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let [first, choice] = parts(node);
        if !first.is_null() {
            lw.lower(first)?;
        }
        lw.lower(choice)
    }
}
