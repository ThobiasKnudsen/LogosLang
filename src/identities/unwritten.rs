// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Code not written yet: a line that is `?` alone where its scope runs its lines. The node
//! `[unknown, place, op, output_type]` keeps the `?` written there and the text of its place;
//! running it ends the run there, and it has no spelling of its own.
//! ›`undefined`, `?`, `@void` and `native`‹ [[R135]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{meta, string, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

const PLACE: usize = 1;

#[derive(Debug, Clone, Copy)]
pub struct UnwrittenIds {
    pub unwritten: DyadPtr,
    pub leaf: DyadPtr,
}

pub(crate) fn register(cx: &mut Cx, cs: &Callables) -> UnwrittenIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["unknown", "place", "op", "output_type"],
    );
    let unwritten = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(unwritten, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    UnwrittenIds { unwritten, leaf }
}

/// The code not written yet at `place`, as a report names a source position.
pub(crate) fn build(store: &mut Store, types: &Core, place: &str) -> DyadPtr {
    let place = string::build_text(store, types.string_, place.as_bytes());
    let ids = types.unwritten;
    store.alloc_words(ids.unwritten, &[types.unknown, place, ids.leaf, types.void_])
}

/// Where the `?` of `node` is written.
///
/// # Safety
/// `node` must be a node [`build`] made.
pub(crate) unsafe fn place_of(node: DyadPtr) -> String {
    let place = *(dyad::value(node) as *const DyadPtr).add(PLACE);
    String::from_utf8_lossy(string::text(place)).into_owned()
}

/// # Safety
/// `node` must be a node [`build`] made.
unsafe fn reached(node: DyadPtr) -> RunError {
    RunError::Unwritten(Box::new(place_of(node)))
}

fn run(_rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: the run reaches this leaf only through a node `build` made.
    Err(unsafe { reached(node) })
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    let node = lw.node_addr(node);
    lw.call_seed(compiled_unwritten as *const () as usize, &[node])?;
    Ok(lw.const_i32(0))
}

/// # Safety
/// Called only by compiled code, with its context and a node [`build`] made.
unsafe extern "C" fn compiled_unwritten(ctx: *mut crate::run::Context, node: DyadPtr) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |_rt| Err(unsafe { reached(node) }))
}
