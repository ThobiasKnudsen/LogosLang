// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `:=`, the declaration operator, one identity for its spelling and its nodes,
//! `[lhs, rhs, declared, op]`: the binding, the right side as written, and what
//! the seed made of it, so a reader sees a declaration without the source.
//! Running one runs `declared` for effect and yields unit.

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, ParseError};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

const DECL_LHS: usize = 0;
const DECL_RHS: usize = 1;
/// The declared binding, construction initializer or snapshot the run executes.
const DECL_DECLARED: usize = 2;

/// The trie longest-matches `:=` over the binding read `:`. The spelling and the nodes it builds
/// are one identity, so a `:=` line's `.type` is `:=` (›`.gives` reads the type a node gives when
/// it runs, on any node; `.type` stays the node's own type‹ [[R387]]), its first fields `lhs` and
/// `rhs` (›A `:=` node's fields are `lhs` and `rhs`‹ [[R274]]). Returns `(declare identity, leaf,
/// the binding of the spelling)`.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> (DyadPtr, DyadPtr, DyadPtr) {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::DECLARE,
        Assoc::Left,
        &["lhs", "rhs", "declared", "op"],
        &["lhs", "rhs"],
    );
    let declare = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `declare` carries the record built above, which names each.
    unsafe {
        meta::install_place_slot(declare, "lhs");
        meta::install_takes(declare, &["rhs", "declared"]);
    }
    let spelling = cx.declare(":=", declare);
    cx.metas.insert(declare, |p, _id, tape| p.construct_decl(tape));
    cx.lower.insert(declare, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    (declare, leaf, spelling)
}

pub(crate) fn build(
    store: &mut Store,
    types: &Core,
    lhs: DyadPtr,
    rhs: DyadPtr,
    declared: DyadPtr,
) -> DyadPtr {
    store.alloc_words(types.declare_, &[lhs, rhs, declared, types.ops.declare_])
}

/// # Safety
/// `node` must be a declare node as [`build`] lays it out.
pub(crate) unsafe fn binding_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(DECL_LHS)
}

/// # Safety
/// `node` must be a declare node as [`build`] lays it out.
pub(crate) unsafe fn rhs_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(DECL_RHS)
}

/// # Safety
/// `node` must be a declare node as [`build`] lays it out.
pub(crate) unsafe fn declared_of(node: DyadPtr) -> DyadPtr {
    *(dyad::value(node) as *const DyadPtr).add(DECL_DECLARED)
}

/// # Safety
/// `node` must be a declare node as [`build`] lays it out.
pub(crate) unsafe fn set_declared(node: DyadPtr, declared: DyadPtr) {
    *(dyad::value(node) as *mut DyadPtr).add(DECL_DECLARED) = declared;
}

/// The node a parse's write of `value` into slot `k` of a line, at `slot`, leaves there, and where
/// that slot is `rhs`, builds what the line runs from it: the value lands in the name's own bytes,
/// checked as the line's own right side was. A type or a hole of the type the old right side gave,
/// which holds no value as it did not, changes nothing the line runs, and neither does a field
/// line's own value under new marks; any other type or hole is refused, and so is any value
/// written into a `static` line.
///
/// # Safety
/// `slot` must be slot `k` of a declare node as [`build`] lays it out; `value` a reduced dyad.
pub(crate) unsafe fn rewrite(
    store: &mut Store,
    types: &Core,
    slot: *mut DyadPtr,
    k: usize,
    value: DyadPtr,
) -> Result<DyadPtr, RunError> {
    use super::drop_model::{name_holds, teardown_of, Teardown};
    let refused = |e: ParseError| RunError::Parse(Box::new(e));
    if k != DECL_RHS {
        return Ok(value);
    }
    let words = slot.sub(k);
    let (name, was) = (*words.add(DECL_LHS), *words.add(DECL_DECLARED));
    if let Some(ty) = valueless_type(types, value) {
        // The name's reads were checked against what its line gave it: stand-in for #885.
        if valueless_type(types, *slot) == Some(ty) {
            let kept = marked_again(store, types, value, *slot)?;
            if holds_type(types, kept) == holds_type(types, *slot) {
                return Ok(kept);
            }
        }
        return Err(refused(ParseError::WrittenRhsValueless));
    }
    let own = dyad::ty(name) == types.binding_ && types.frame_of(name).is_some();
    // A field's value is its type's default, taken as the body was read, so its line takes that
    // value back under the marks a parse adds (›Inside a type body, a field's byte is its `offset
    // N` relation: `a := offset 1 mut i32`‹ [[R385]]).
    if !own && stands_for(types, value, *slot) {
        return marked_again(store, types, value, *slot);
    }
    if !own || was != name && types.is_storage(was) {
        return Err(refused(ParseError::WrittenRhsNoOwnValue));
    }
    // A `static` line's value was made once where it is defined, and the line runs nothing:
    // stand-in for #885.
    if super::gate::name_has(types, name, types.static_) {
        return Err(refused(ParseError::WrittenRhsMadeOnce));
    }
    let taken = super::copy::taken(store, types, value)?;
    let declared = super::build_init(store, types, name, taken).map_err(refused)?;
    if name_holds(types, name) != (teardown_of(types, taken) != Teardown::Nothing) {
        return Err(refused(ParseError::WrittenRhsChangesHolding));
    }
    *words.add(DECL_DECLARED) = declared;
    marked_again(store, types, value, *slot)
}

/// Whether `value` is a path to the value of `rhs`, whatever marks stand over either.
///
/// # Safety
/// `value` and `rhs` must be reduced dyads from the store.
unsafe fn stands_for(types: &Core, value: DyadPtr, rhs: DyadPtr) -> bool {
    super::dyad_place::node_stood_for(types, value) == Some(super::gate::value_under(rhs))
}

/// What a line whose right side is `rhs` keeps of `value`: where that is a path to `rhs`, the node
/// itself, the marks over the path joined to its own, the new of one word standing, so a field's
/// relation node holds its byte beside the marks its line wrote (›Inside a type body, a field's
/// byte is its `offset N` relation: `a := offset 1 mut i32`‹ [[R385]]); `value` otherwise. The
/// marks of a line that gives a type as itself, `a := pub i32`, are that type's, as its own are.
///
/// # Safety
/// As [`stands_for`].
unsafe fn marked_again(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, RunError> {
    use super::gate;
    if !stands_for(types, value, rhs) {
        return Ok(value);
    }
    let marks = |p| gate::value_parts(p).map_or(gate::Gates::NONE, |(_, marks)| marks);
    if !gate::is_value(rhs) {
        if let Some(t) = super::type_identity_of(types, rhs) {
            let (under, own) = gate::parts(t);
            let joined = gate::union(store, types, marks(value), own)?;
            return gate::gated(store, types, joined, under);
        }
    }
    let joined = gate::union(store, types, marks(value), marks(rhs))?;
    gate::give(store, types, joined, gate::value_under(rhs), true)
        .map_err(|e| RunError::Parse(Box::new(e)))
}

/// Writes `offset`, holding `byte`, beside the marks the right side of `line`, a field's line, has
/// already, so that its relation node holds its byte (›Inside a type body, a field's byte is its
/// `offset N` relation: `a := offset 1 mut i32`‹ [[R385]]). Gives the type the right side gave
/// before, with its marks, and the one it gives now.
///
/// # Errors
/// The run error of a mint.
///
/// # Safety
/// `line` must be a declare node as [`build`] lays it out whose right side, with no `offset`, is a
/// type, a hole or a number, marked or not.
pub(crate) unsafe fn give_byte(
    store: &mut Store,
    types: &Core,
    line: DyadPtr,
    byte: u64,
) -> Result<[DyadPtr; 2], RunError> {
    use super::gate;
    let slot = (dyad::value(line) as *mut DyadPtr).add(DECL_RHS);
    let rhs = *slot;
    let identity = if gate::is_value(rhs) { None } else { super::type_identity_of(types, rhs) };
    let (was, value) = match (identity, gate::value_parts(rhs)) {
        (Some(t), _) => (t, None),
        (None, Some((value, _))) => (dyad::ty(rhs), Some(value)),
        (None, None) => (super::read::output_type(types, rhs), Some(rhs)),
    };
    debug_assert!(!was.is_null(), "the type of a field's line is known where the body is read");
    let now = gate::at_byte(store, types, byte, was)?;
    *slot = value.map_or(now, |value| store.alloc_head(now, value as *mut u8));
    Ok([was, now])
}

/// Whether `rhs`, a right side that declares without a value, gives its name a type to hold, `x :=
/// mut type i32`, and not the type of what it holds, `x := mut i32`.
///
/// # Safety
/// `rhs` must be a reduced dyad from the store.
unsafe fn holds_type(types: &Core, rhs: DyadPtr) -> bool {
    use super::gate;
    gate::is_value(rhs) && !super::hole::is_hole(types.unknown, gate::value_under(rhs))
}

/// The type a right side declares without a value, a hole's or a type's, under its gates and
/// through a node a path reached, as every read sees through it (›Reading a path runs nothing‹
/// [[R273]]); `None` for a value.
///
/// # Safety
/// `rhs` must be null or a reduced dyad from the store.
unsafe fn valueless_type(types: &Core, rhs: DyadPtr) -> Option<DyadPtr> {
    if rhs.is_null() {
        return None;
    }
    let under = super::gate::value_under(rhs);
    if let Some(node) = super::dyad_place::path_reached(types, under) {
        return valueless_type(types, node);
    }
    if super::hole::is_hole(types.unknown, under) {
        return Some(super::hole::type_in(under)).filter(|t| !t.is_null());
    }
    super::read::type_under(types, rhs)
}

/// The node the declaration `node` binds its name to without running it, where what it runs is
/// that node in a `dyad` (›Reading a path runs nothing‹ [[R273]]), as its landing kept it
/// ([`super::binding::Binding::bound`]); `None` for any other declaration.
///
/// # Safety
/// `node` must be a declare node as [`build`] lays it out.
pub(crate) unsafe fn bound_node(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    use super::binding::{Binding, Bound};
    let (name, declared) = (binding_of(node), declared_of(node));
    let bound = !name.is_null()
        && dyad::ty(name) == types.binding_
        && Binding::read(name).bound != Bound::Nothing
        && !declared.is_null()
        && dyad::ty(declared) == types.dyad_;
    bound.then(|| dyad::head(declared) as DyadPtr).filter(|held| !held.is_null())
}

/// Whether a declaration has nothing to run: the storage a hole laid out, `x := T ?`, which
/// nothing initializes, or a node with no run, which is data and was built whole at parse.
///
/// # Safety
/// `declared` must be a valid dyad from the store.
unsafe fn runs_nothing(types: &Core, declared: DyadPtr) -> bool {
    types.is_storage(declared)
        || super::read::read_kind(types, declared) == super::read::Read::Aggregate
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a valid declare node; its declared slot is a valid dyad.
    unsafe {
        let declared = declared_of(node);
        if !runs_nothing(rt.types(), declared) {
            rt.run(declared)?;
        }
    }
    Ok(0)
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run`].
    unsafe {
        let declared = declared_of(node);
        if !runs_nothing(lw.types(), declared) {
            lw.lower(declared)?;
        }
    }
    Ok(lw.const_i32(0))
}
