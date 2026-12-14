// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `fn`: the type whose values are functions, the record
//! `[input, output, body, bcode, frame, outer]`. The surface parse lives in
//! [`crate::parse::Parser::parse_fn`]; here the identity, its construct, the
//! `->` arrow, and the `compile` member.

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::Assoc;
use crate::run::{RunError, Runtime};
use crate::store::Store;

/// Called before the build context exists, since `=`/`+` reference `fn` as their logos.
pub(super) fn register(store: &mut Store, type_: DyadPtr) -> DyadPtr {
    store.alloc_leaf(type_)
}

/// Returns the `->` arrow.
pub(super) fn register_syntax(cx: &mut Cx) -> DyadPtr {
    cx.declare("fn", cx.fn_type);
    cx.placings.insert(cx.fn_type, super::place::whole);
    // The pending `:=` binding is claimed so a self-call in the body
    // resolves the published signature.
    // `fn` is a word of the one rank whose literal is its own: the parameters' `( … )` held with
    // the `-> T ( … )` after it (›Every identity has a `parse_rank`, and `(` works in two steps‹
    // [[R259]]); with nothing it takes to its right it stands as itself.
    cx.metas.insert(cx.fn_type, |p, id, tape| {
        let Some(literal) = p.own_bracket(tape) else {
            if !p.finds_right_side(tape) {
                return Ok(crate::parse::Constructed::Decline);
            }
            return match tape.in_reach(1).copied() {
                Some(other) if p.takes_unknown(tape, &other, id)? => {
                    Ok(crate::parse::Constructed::Placed)
                }
                Some(other) => Err(p.fail_at(other.start, crate::parse::ParseError::ExpectedOpen)),
                None => Err(crate::parse::ParseError::ExpectedOpen),
            };
        };
        // Claimed only when the literal is the whole value, the gate words that gate it aside;
        // elsewhere suppressed around the parse so a deeper literal can still claim it.
        let claims = p.opens_value(tape);
        let node = p.read_own_bracket(tape, literal, |p| {
            if claims {
                let binding = p.take_pending_binding();
                // SAFETY: `binding` is null or the binding `:=` handed over.
                unsafe { p.parse_fn(id, binding) }
            } else {
                let suppressed = p.take_pending_binding();
                // SAFETY: a null `binding` publishes nothing.
                let node = unsafe { p.parse_fn(id, std::ptr::null_mut()) };
                p.restore_pending_binding(suppressed);
                node
            }
        })?;
        tape.place(node);
        Ok(crate::parse::Constructed::Placed)
    });

    // Installed now that the string logos exists for the role names. `bcode`
    // is null until compiled, `frame` null for a function with no locals,
    // `outer` null for one that reads no outer name, `receiver` null for one
    // that neither reads nor writes a field of its `static` value.
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::ONE_RANK,
        Assoc::Right,
        &crate::parse::FN_FIELDS,
        &crate::parse::FN_FIELDS,
    );
    // SAFETY: `fn_type` was allocated by [`register`] and nothing has read its value slot.
    unsafe {
        dyad::set_head(cx.fn_type, record);
        meta::keep_node_words(cx.fn_type, crate::parse::FN_SLOTS);
        meta::keep_extent(cx.fn_type, meta::NODE_ADDRESS);
        // Every function is a value of `fn`, the one signature type: stand-in for #474.
        meta::keep_values_called(cx.fn_type);
    }

    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, sides);
    let arrow = cx.store.alloc_head(cx.type_, record);
    cx.declare("->", arrow);
    arrow
}

/// `f.compile()`: lower `f`'s body into the `code` leaf, minted at parse since
/// minting needs the store. Resolves only after `.` on an fn-typed value, a
/// stand-in for `static` member resolution through the type's scope.
pub(super) fn register_compile(cx: &mut Cx, cs: &Callables) -> (DyadPtr, DyadPtr) {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["function", "code", "op"],
        &["function"],
    );
    let compile_ = cx.store.alloc_head(cx.type_, record);
    let leaf = callable::mint_native(cx.store, cs.callable, compile_run, cs.seed_native);
    (compile_, leaf)
}

/// # Safety
/// `node` must be a compile node `[function, code, op]`.
unsafe fn parts(node: DyadPtr) -> (DyadPtr, DyadPtr) {
    let p = dyad::value(node) as *const DyadPtr;
    (*p, *p.add(1))
}

fn compile_run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a valid compile node with `[function, code]` operands.
    unsafe {
        let (fn_node, code_leaf) = parts(node);
        rt.compile_member(fn_node, code_leaf)?;
        Ok(0)
    }
}
