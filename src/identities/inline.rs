// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `inline «…»`: the node `[parts, op]` makes its quote's text as `print` does, each `{…}` run
//! there, and gives it to the `macro` running around it, which reads it as code where it stands.
//! ›`macro x` runs `x` while the pass builds what holds it, and stands as its value; `inline «…»`
//! reads its text as code in the place of the nearest `macro`‹ [[R400]]

use super::callable::{self, Callables};
use super::{meta, print, Cx};
use crate::dyad::DyadPtr;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct InlineIds {
    pub inline: DyadPtr,
    pub leaf: DyadPtr,
}

/// At the rank `print` has, reading the quote to its right at discovery as `print` does:
/// stand-in for #747.
pub(crate) fn register(cx: &mut Cx, cs: &Callables) -> InlineIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::IMPORT,
        crate::parse::Assoc::Left,
        &["parts", "op"],
        &["parts"],
    );
    let inline = cx.store.alloc_head(cx.type_, record);
    cx.declare("inline", inline);
    cx.metas.insert(inline, |p, _id, tape| p.construct_inline(tape));
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    InlineIds { inline, leaf }
}

pub(crate) fn build(store: &mut Store, types: &Core, parts: &[DyadPtr]) -> DyadPtr {
    let parts = super::array::build(store, types.array_, parts);
    store.alloc_words(types.inline.inline, &[parts, types.inline.leaf])
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    let text = print::render(rt, node)?;
    rt.inline(text)?;
    Ok(0)
}
