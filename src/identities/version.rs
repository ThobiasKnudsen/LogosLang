// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The version of Logos the seed builds, a type whose body is the root scope: a program reads its
//! names bare or through it, and the core files write them inside its bracket.
//! ›A version of Logos is a type, `logos_v0_1_0`: the core files write its fields inside
//! `logos_v0_1_0 ( … )` …‹ [[R408]]

use super::{meta, scope, Cx};
use crate::dyad::DyadPtr;
use crate::parse::{Constructed, ParseError, Parser, ParsingTape};
use crate::Core;

/// Returns the version being built.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record = meta::record(cx.store, meta::TYPEREC_TAG, meta::prec::READER);
    let version = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `version` carries the record just made, and the root scope is a scope node.
    unsafe {
        meta::give_body(version, cx.root_scope);
        scope::set_kept_as(cx.root_scope, version);
    }
    cx.declare("logos_v0_1_0", version);
    cx.metas.insert(version, construct);
    version
}

fn construct(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    if p.reads_own_bracket(tape) {
        return p.construct_version_bracket(id, tape);
    }
    Ok(Constructed::Decline)
}

/// Whether `scope` holds the lines of one of the version's brackets.
///
/// # Safety
/// `scope` must be null or a scope node from the store.
pub(crate) unsafe fn is_bracket(types: &Core, scope: DyadPtr) -> bool {
    // SAFETY: the caller's contract.
    !scope.is_null()
        && scope != types.root_scope
        && unsafe { scope::kept_as(scope) } == types.version
}
