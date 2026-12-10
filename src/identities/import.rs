// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `import file «path»`: reads the file it is given as Logos, in the pass, and sets its `pub`
//! names where it stands. The node `[file, op]` is the trace of the load; running it does
//! nothing, the file having run once at the load.
//! ›`file «path»` and `url «address»` reach a file; `import` sets its `pub` names where it stands‹
//! [[R375]]

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad::DyadPtr;
use crate::parse::Assoc;
use crate::run::{RunError, Runtime};

/// Returns `(import identity, run leaf)`.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> (DyadPtr, DyadPtr) {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::IMPORT,
        Assoc::Left,
        &["file", "op"],
        &["file"],
    );
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare("import", id);
    cx.metas.insert(id, |p, _id, tape| p.construct_import(tape));
    cx.lower.insert(id, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    (id, leaf)
}

fn run(_rt: &mut Runtime, _node: DyadPtr) -> Result<i64, RunError> {
    Ok(0)
}

fn lower(lw: &mut Lowerer, _node: DyadPtr) -> Result<Value, CompileError> {
    Ok(lw.const_i32(0))
}
