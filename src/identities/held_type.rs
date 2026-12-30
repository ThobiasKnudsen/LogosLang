// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A `type (…)` written in a body: lexed once where it is written and built each
//! time the node runs, with that run's values. Node shape
//! `{type: held_type, value: [text, cells, scope, frames, name, former, op]}` (›A `type (…)`
//! inside a body is built again only where its key is new‹ [[R297]]).

use super::callable::{self, Callables};
use super::numtype::NumType;
use super::{meta, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::HeldLine;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct HeldTypeIds {
    pub held_type: DyadPtr,
    pub leaf: DyadPtr,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> HeldTypeIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["text", "cells", "scope", "frames", "name", "former", "op", "output_type"],
        &[],
    );
    let held_type = cx.store.alloc_head(cx.type_, record);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    HeldTypeIds { held_type, leaf }
}

/// `text` holds the body from its `(` to its `)`; `cells` is its line held for the run, which
/// must live for the run; `scope` is the scope open where it is written, `frames` the `fn` nodes
/// open there, outermost first, `name` the binding of the name its declaration gives the type, or
/// null, and `former` the identity written before the body, whose parse builds it. The name is
/// kept by its address, as `cells` is: the node names it and never reads it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build(
    store: &mut Store,
    types: &Core,
    text: DyadPtr,
    cells: *mut HeldLine,
    scope: DyadPtr,
    frames: &[DyadPtr],
    name: DyadPtr,
    former: DyadPtr,
) -> DyadPtr {
    let u64_ty = types.numtypes[NumType::U64 as usize];
    let cells = store.alloc_blob(u64_ty, &(cells as usize as u64).to_ne_bytes());
    let frames = if frames.is_empty() {
        std::ptr::null_mut()
    } else {
        super::array::build(store, types.array_, frames)
    };
    let name = store.alloc_blob(u64_ty, &(name as usize as u64).to_ne_bytes());
    let ops = [text, cells, scope, frames, name, former, types.held_type.leaf, types.type_];
    store.alloc_words(types.held_type.held_type, &ops)
}

/// The slots of the `u64` nodes whose values are the addresses of the held line and of the name.
pub(crate) const CELLS: usize = 1;
pub(crate) const NAME: usize = 4;

/// What `build` stored.
pub(crate) struct Parts<'a> {
    pub(crate) text: DyadPtr,
    pub(crate) cells: *mut HeldLine,
    pub(crate) scope: DyadPtr,
    pub(crate) frames: &'a [DyadPtr],
    pub(crate) name: DyadPtr,
    pub(crate) former: DyadPtr,
}

/// # Safety
/// `node` must be a node from `build`; the store must outlive the returned slice.
pub(crate) unsafe fn parts<'a>(node: DyadPtr) -> Parts<'a> {
    let ops = dyad::value(node) as *const DyadPtr;
    let word = |k: usize| std::ptr::read_unaligned(dyad::value(*ops.add(k)) as *const u64);
    let frames = *ops.add(3);
    Parts {
        text: *ops,
        cells: word(CELLS) as usize as *mut HeldLine,
        scope: *ops.add(2),
        frames: if frames.is_null() { &[][..] } else { super::array::items(frames) },
        name: word(NAME) as usize as DyadPtr,
        former: *ops.add(5),
    }
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    rt.while_running(std::ptr::null_mut(), node, |rt| {
        // SAFETY: `node` is a held type node, whose op slot holds this leaf.
        unsafe { rt.mint_held(node) }
    })
}
