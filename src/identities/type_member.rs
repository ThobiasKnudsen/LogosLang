// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A member every type has in one form, read out of a type known only when the line runs:
//! `t.parse_rank` with `t := type` a parameter, or of the type a `dyad`'s node answers through. The
//! line is parsed once, where it is written, and the member is looked up each time it runs (›A type
//! known only when the program runs still works; what needs it is parsed when its line runs‹
//! [[R377]]).

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad::{self, DyadPtr};
use crate::parse::{Assoc, ParseError};
use crate::run::{Context, RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct TypeMemberIds {
    /// `[owner, name, scope, op, output_type]`: `owner` gives a type, or a node a type answers for;
    /// `scope` is where the line stands, which the member's gate is asked from; `output_type` is
    /// the type of `type`'s own member of that name.
    pub read: DyadPtr,
    pub read_leaf: DyadPtr,
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> TypeMemberIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["owner", "name", "scope", "op", "output_type"],
        &["owner"],
    );
    let read = cx.store.alloc_head(cx.type_, record);
    cx.lower.insert(read, lower_read);
    cx.placings.insert(read, super::place::run_now);
    let read_leaf = callable::mint_native(cx.store, cs.callable, run_read, cs.seed_native);
    TypeMemberIds { read, read_leaf }
}

/// What a type has for a member's name.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TypeMember {
    /// The member its body declares: the node, and the name's binding or null.
    Declared(DyadPtr, DyadPtr),
    Recorded(Recorded),
}

/// What a type's record keeps for a slot its body declares no line for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Recorded {
    Rank(f64),
    Node(DyadPtr),
    /// A native leaf, or the body of a `run`: no value of a type.
    Leaf(DyadPtr),
}

/// `owner.name`, written in `scope`, where `type` declares its own `name` as an `output`.
pub(crate) fn build(
    store: &mut Store,
    types: &Core,
    owner: DyadPtr,
    name: &str,
    scope: DyadPtr,
    output: DyadPtr,
) -> DyadPtr {
    let name = super::string::build_text(store, types.string_, name.as_bytes());
    let ids = types.type_member;
    store.alloc_words(ids.read, &[owner, name, scope, ids.read_leaf, output])
}

/// The type of what `node` reads, where it is [`build`]'s; `None` for any other node.
///
/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn output_of(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    let is_read = !node.is_null() && dyad::ty(node) == types.type_member.read;
    is_read.then(|| parts(node).3)
}

/// # Safety
/// `node` must be a node from [`build`].
unsafe fn parts(node: DyadPtr) -> (DyadPtr, DyadPtr, DyadPtr, DyadPtr) {
    let ops = dyad::value(node) as *const DyadPtr;
    (*ops, *ops.add(1), *ops.add(2), *ops.add(4))
}

fn run_read(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node from `build`.
    unsafe {
        let owner = parts(node).0;
        let held = if super::tape::node_read(rt.types(), owner, || false).is_some() {
            super::tape::held_now(rt, owner)?
        } else {
            rt.run(owner)? as DyadPtr
        };
        member_of(rt, node, held)
    }
}

/// What `node` reads out of `held`, the type or the node its owner gave.
///
/// # Safety
/// `node` must be a node from [`build`] and `held` null or a live node.
unsafe fn member_of(rt: &mut Runtime, node: DyadPtr, held: DyadPtr) -> Result<i64, RunError> {
    if held.is_null() {
        return Err(RunError::NullPointer);
    }
    let (_, name, scope, output) = parts(node);
    let name = std::str::from_utf8(super::string::text(name)).expect("copied from the source text");
    if let Some((_, at)) = meta::type_field(name) {
        let t = super::gate::under(rt.through(held));
        let unbuilt = || RunError::Parse(Box::new(meta::why_unbuilt(t)));
        return rt.type_word(t, at).map(|word| word as i64).ok_or_else(unbuilt);
    }
    let member = match rt.type_member(held, name, scope)? {
        TypeMember::Recorded(Recorded::Rank(rank)) => return Ok(rank.to_bits() as i64),
        TypeMember::Recorded(Recorded::Node(member)) | TypeMember::Declared(member, _) => member,
        TypeMember::Recorded(Recorded::Leaf(_)) => return Err(other_form(name)),
    };
    if super::read::output_type(rt.types(), member) != output {
        return Err(other_form(name));
    }
    match rt.through(member) {
        f if meta::is_function(f) => Ok(f as i64),
        _ => rt.run(member),
    }
}

fn other_form(name: &str) -> RunError {
    RunError::Parse(Box::new(ParseError::MemberOfOtherForm(Box::new(name.to_string()))))
}

fn lower_read(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node from `build`.
    unsafe {
        let (owner, _, _, output) = parts(node);
        let kind = crate::compile::return_kind(lw.types(), output)?;
        let held = lw.lower(owner)?;
        let at = lw.node_addr(node);
        let word = lw.call_seed(compiled_member as *const () as usize, &[at, held])?;
        Ok(match kind {
            Some(nt) => lw.narrow(word, nt),
            None => return Err(CompileError::NotLowerable(node)),
        })
    }
}

/// # Safety
/// Called only by compiled code, with its context, a node from [`build`] and what its owner gave.
unsafe extern "C" fn compiled_member(ctx: *mut Context, node: DyadPtr, held: DyadPtr) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe { member_of(rt, node, held) })
}
