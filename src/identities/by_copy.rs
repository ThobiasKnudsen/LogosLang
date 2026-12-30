// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! A plain record crosses a call by copy: the caller copies each argument into the
//! callee's argument block at the argument's own width, and a record result comes back
//! through a slot the caller provides. A run-time rational travels the same way, its
//! sixteen bytes the record. DESIGN ›Operands travel on the stack‹. stand-in for #127

use cranelift_codegen::ir::Value;

use super::callable::{self, Callables};
use super::drop_model::{teardown_of_type, Teardown};
use super::read::{carry_of, read_kind, record_extent, step_kind, Carry, Dispatch, Read};
use super::{array, meta, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::Assoc;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct ByCopyIds {
    /// `[target, call, type, op]`: a call whose record result, of `type`, is copied into the
    /// name `target`, or into scratch when no name takes it (`target` null).
    pub result: DyadPtr,
    pub result_leaf: DyadPtr,
    /// `[expr, op]`: the address of a record value's bytes, what a record function hands back.
    pub out: DyadPtr,
    pub out_leaf: DyadPtr,
}

/// Neither has a spelling: the parser builds them around calls and tails of record type.
pub(super) fn register(cx: &mut Cx, cs: &Callables) -> ByCopyIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["target", "call", "type", "op", "output_type"],
        &["call"],
    );
    let result = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `result` carries the record built above, which names `call`.
    unsafe { meta::install_hands_on(result, &["call"], &[]) };
    cx.lower.insert(result, lower_result);
    let result_leaf = callable::mint_native(cx.store, cs.callable, run_result, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        Assoc::Left,
        &["expr", "op", "output_type"],
        &["expr"],
    );
    let out = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `out` carries the record built above, which names `expr`.
    unsafe { meta::install_hands_on(out, &["expr"], &[]) };
    cx.lower.insert(out, lower_out);
    let out_leaf = callable::mint_native(cx.store, cs.callable, run_out, cs.seed_native);
    ByCopyIds { result, result_leaf, out, out_leaf }
}

pub(crate) fn build_result(
    store: &mut Store,
    types: &Core,
    target: DyadPtr,
    call: DyadPtr,
    ty: DyadPtr,
) -> DyadPtr {
    store.alloc_words(types.by_copy.result, &[target, call, ty, types.by_copy.result_leaf, ty])
}

/// `node`, a value a field starts as: where it is made into the name its line declares, as
/// `x := q (1)` makes it, one that makes it into scratch, for each value of the type to take into
/// its own field (›Two muts, and the storage partition‹ [[R129]]).
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn unnamed(
    store: &mut Store,
    types: &Core,
    node: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let makes = dyad::ty(node) == types.construct_ || dyad::ty(node) == types.by_copy.result;
    if !makes || (*(dyad::value(node) as *const DyadPtr)).is_null() {
        return Ok(node);
    }
    let (layout, mut words) =
        super::place::words_of(types, node).expect("a node that makes a value names its operands");
    words[0] = std::ptr::null_mut();
    super::place::rebuild(store, types, node, layout, &words)
}

/// The node a `result` node runs, the expression it carries the record result of; `node` itself
/// when it is no `result` node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn carried(types: &Core, node: DyadPtr) -> DyadPtr {
    if dyad::ty(node) == types.by_copy.result {
        *(dyad::value(node) as *const DyadPtr).add(1)
    } else {
        node
    }
}

/// Whether `node` is a call whose result its caller takes as bytes, so it runs only through the
/// `result` node over it.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn is_carried(types: &Core, node: DyadPtr) -> bool {
    matches!(read_kind(types, node), Read::Executable(Dispatch::Call(f)) if result_width(types, f).is_some())
}

/// Where a `construct` or `result` node puts its value: a new block for a record kept behind its
/// pointer, whose address the name that takes it holds (›`free` and `move` end a name; no drop
/// flag‹ [[R60]]); else the name's storage, or scratch of the value's width taken now.
///
/// # Safety
/// `node` must be a `construct` or `result` node from the store.
pub(crate) unsafe fn dest_of(rt: &mut Runtime, node: DyadPtr) -> Result<*mut u8, RunError> {
    let target = *(dyad::value(node) as *const DyadPtr);
    let ty = super::read::output_type(rt.types(), node);
    if let Teardown::Behind(t) = teardown_of_type(rt.types(), ty) {
        let block = super::drop_model::new_behind(rt, t)?;
        if !target.is_null() {
            let slot = rt.place_addr(target).ok_or(RunError::NoActivation)?;
            std::ptr::write_unaligned(slot as *mut usize, block as usize);
        }
        return Ok(block);
    }
    if target.is_null() {
        return Ok(rt.scratch(place_width(rt.types(), ty)));
    }
    rt.place_addr(target).ok_or(RunError::NoActivation)
}

/// [`dest_of`]'s compiled half: a stack slot of this function for scratch, and a record's block
/// taken by the seed.
///
/// # Safety
/// As [`dest_of`].
pub(crate) unsafe fn lower_dest_of(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    let target = *(dyad::value(node) as *const DyadPtr);
    let ty = super::read::output_type(lw.types(), node);
    if let Teardown::Behind(t) = teardown_of_type(lw.types(), ty) {
        let block = lower_new_behind(lw, t)?;
        if !target.is_null() {
            lw.write_place(target, cranelift_codegen::ir::types::I64, block)?;
        }
        return Ok(block);
    }
    if target.is_null() {
        return Ok(lw.scratch_slot(place_width(lw.types(), ty)));
    }
    lw.place_addr(target)
}

/// The address of a new block for a record of type `t`, kept behind its pointer.
///
/// # Safety
/// `t` must be a type [`teardown_of_type`] answers [`Teardown::Behind`].
pub(crate) unsafe fn lower_new_behind(lw: &mut Lowerer, t: DyadPtr) -> Result<Value, CompileError> {
    let t = lw.node_addr(t);
    lw.call_seed(compiled_new_behind as *const () as usize, &[t])
}

/// # Safety
/// Called only by compiled code, with its context and a type [`teardown_of_type`] answers
/// [`Teardown::Behind`].
unsafe extern "C" fn compiled_new_behind(ctx: *mut crate::run::Context, t: DyadPtr) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract.
        unsafe { super::drop_model::new_behind(rt, t) }.map(|block| block as i64)
    })
}

/// # Safety
/// `expr` must be a reduced dyad from the store.
pub(crate) unsafe fn build_out(store: &mut Store, types: &Core, expr: DyadPtr) -> DyadPtr {
    let output = super::read::output_type(types, expr);
    store.alloc_words(types.by_copy.out, &[expr, types.by_copy.out_leaf, output])
}

/// The record expression whose bytes the out node `node` hands back; `node` itself when it is no
/// out node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn handed(types: &Core, node: DyadPtr) -> DyadPtr {
    if dyad::ty(node) == types.by_copy.out {
        *(dyad::value(node) as *const DyadPtr)
    } else {
        node
    }
}

/// The width of `f`'s result when it is its bytes, whose slot address rides the block's first
/// word.
///
/// # Safety
/// `f` must be a `fn` node or a place of a signature, from the store.
pub(crate) unsafe fn result_width(types: &Core, f: DyadPtr) -> Option<usize> {
    carry_of(types, parts(types, f).1).and_then(Carry::bytes)
}

/// `f`'s parameter record and output type, as a call through it reads them.
///
/// # Safety
/// As [`result_width`].
unsafe fn parts(types: &Core, f: DyadPtr) -> (DyadPtr, DyadPtr) {
    super::fn_mod::call_parts(types, f).expect("a call's callee is a function or a place of one")
}

/// One parameter's place in the argument block: its first 8-byte word, the record width
/// it is copied at, `None` for a one-word container, its offset in the call's frame, and the
/// bytes its place there takes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Slot {
    pub(crate) param: DyadPtr,
    pub(crate) word: usize,
    pub(crate) width: Option<usize>,
    pub(crate) offset: usize,
    pub(crate) own: usize,
}

/// The bytes a place of `t` takes, a name's in a frame or a field's in a record: the `size_bytes`
/// of [`record_extent`].
///
/// # Safety
/// `t` must be null or a valid dyad from the store.
pub(crate) unsafe fn place_width(types: &Core, t: DyadPtr) -> usize {
    record_extent(types, t).0
}

/// A call's argument block: the width of a result that is its bytes, whose slot address rides the
/// first word, the parameters in order, the block's length in words, and whether the first
/// parameter is a receiver.
pub(crate) struct Block {
    pub(crate) result: Option<usize>,
    pub(crate) slots: Vec<Slot>,
    pub(crate) words: usize,
    pub(crate) receiver: bool,
}

/// The argument block of a call of `f`, each parameter at its word in it and its offset in the
/// frame: the parameters come first there, packed by `place_width`, as the parser laid them out.
///
/// # Safety
/// As [`result_width`].
pub(crate) unsafe fn block(types: &Core, f: DyadPtr) -> Block {
    let (input, output) = parts(types, f);
    let result = carry_of(types, output).and_then(Carry::bytes);
    let params = array::items(meta::record_fields_of(input));
    let mut slots = Vec::with_capacity(params.len());
    let mut words = usize::from(result.is_some());
    let mut offset = 0;
    for &param in params {
        let ty = super::hole::type_in(param);
        let width = carry_of(types, ty).and_then(Carry::bytes);
        let own = place_width(types, ty);
        slots.push(Slot { param, word: words, width, offset, own });
        words += width.map_or(1, |w| w.div_ceil(8));
        offset += own;
    }
    Block { result, slots, words, receiver: super::is_receiver(f, 0) }
}

/// The parameters of [`block`].
///
/// # Safety
/// As [`result_width`].
pub(crate) unsafe fn slots(types: &Core, f: DyadPtr) -> impl Iterator<Item = Slot> {
    block(types, f).slots.into_iter()
}

/// The length of [`block`] in words.
///
/// # Safety
/// As [`result_width`].
pub(crate) unsafe fn words(types: &Core, f: DyadPtr) -> usize {
    block(types, f).words
}

/// Evaluate `node`, whose value is a record's bytes, and yield their address: a record place's
/// own, the block a place of a record behind its pointer holds, or the address the node runs to,
/// as every node that makes or reaches such a value does.
///
/// # Safety
/// `node` must be a valid dyad from the store whose type is a plain record or moves as its bytes.
pub(crate) unsafe fn record_addr(rt: &mut Runtime, node: DyadPtr) -> Result<*mut u8, RunError> {
    let node = super::scope::value_node(rt.types(), node);
    let at = rt.types().denoted(node);
    match step_kind(rt.types(), at) {
        // No whole read of a record place: its bytes are where it lies, as a node's that runs as
        // nothing are.
        Read::Aggregate | Read::Unit => {
            let addr = rt.address_of(at).ok_or(RunError::NoActivation)?;
            if addr.is_null() {
                return Err(RunError::Uninitialized);
            }
            Ok(addr)
        }
        // NULL: freed or moved by a line the parse could not follow.
        Read::Behind(_) => match rt.run(node)? {
            0 => Err(RunError::NullPointer),
            addr => Ok(addr as usize as *mut u8),
        },
        _ => rt.run(node).map(|addr| addr as usize as *mut u8),
    }
}

/// [`record_addr`]'s compiled half.
///
/// # Safety
/// As [`record_addr`].
pub(crate) unsafe fn lower_record_addr(
    lw: &mut Lowerer,
    node: DyadPtr,
) -> Result<Value, CompileError> {
    let node = super::scope::value_node(lw.types(), node);
    let at = lw.types().denoted(node);
    match step_kind(lw.types(), at) {
        Read::Aggregate | Read::Unit => {
            lw.translated(at.node, |_, addr| Ok(addr), |lw| lw.addr_at(at))
        }
        Read::Behind(_) => {
            let addr = lw.lower(node)?;
            lw.guard_non_null(addr, cranelift_codegen::ir::types::I64, |_| Ok(addr))
        }
        _ => lw.lower(node),
    }
}

/// The value of `node`, of whatever type: a record's is the address [`lower_record_addr`] gives.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn lower_whole(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    let types = lw.types();
    match carry_of(types, super::read::output_type(types, node)) {
        Some(carry) => super::assign::lower_take(lw, carry, node),
        None => lw.lower(node),
    }
}

fn run_result(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a result node from `build_result`: a call of a `fn`, a rational
    // arithmetic node, or a literal, run into the name's storage or scratch.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let dest = dest_of(rt, node)?;
        let call = *ops.add(1);
        match read_kind(rt.types(), call) {
            Read::Executable(Dispatch::Call(f)) => rt.apply_into(f, call, Some(dest)),
            Read::Executable(Dispatch::Leaf(_)) => {
                super::rational::run_into(rt, call, dest)?;
                Ok(dest as i64)
            }
            Read::Rational => {
                std::ptr::copy_nonoverlapping(record_addr(rt, call)?, dest, 16);
                Ok(dest as i64)
            }
            _ => Err(RunError::NoWholeRead),
        }
    }
}

fn lower_result(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_result`]; a rational step is interpreted only.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let dest = lower_dest_of(lw, node)?;
        let call = *ops.add(1);
        let into_dest = |lw: &mut Lowerer, addr| {
            let ty = super::read::output_type(lw.types(), node);
            lw.copy_bytes(dest, addr, place_width(lw.types(), ty));
            Ok(dest)
        };
        lw.translated(call, into_dest, |lw| match read_kind(lw.types(), call) {
            Read::Executable(Dispatch::Call(f)) => lw.lower_call_into(f, call, Some(dest)),
            _ => Err(CompileError::NotLowerable(node)),
        })
    }
}

/// What an out node hands on the bytes of: the place a block's last line moves out, or its
/// expression.
///
/// # Safety
/// `node` must be an out node from `build_out`.
unsafe fn out_of(types: &Core, node: DyadPtr) -> DyadPtr {
    let expr = *(dyad::value(node) as *const DyadPtr);
    super::drop_model::moved_place(types, expr).unwrap_or(expr)
}

/// The width of the place a `move` under the out node `node` empties, its bytes handed on as a
/// copy and the place zeroed, its NULL form: one whose type has an end, so a `return` that leaves
/// its line before another arm ends the same place, and frees what its line ended, finds it empty
/// (›`free` and `move` end a name; no drop flag‹ [[R60]]). `None` for any other out node.
///
/// # Safety
/// `node` must be an out node from `build_out`.
unsafe fn emptied_width(types: &Core, node: DyadPtr) -> Option<usize> {
    let place = super::drop_model::moved_place(types, *(dyad::value(node) as *const DyadPtr))?;
    let ty = super::read::output_type(types, place);
    (teardown_of_type(types, ty) != Teardown::Nothing).then(|| place_width(types, ty))
}

/// What the out node `node` hands on the bytes of where they lie; `None` for one that empties its
/// place, which hands on a copy, and for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn handed_where_it_lies(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    (dyad::ty(node) == types.by_copy.out && emptied_width(types, node).is_none())
        .then(|| out_of(types, node))
}

/// Whether a value of type `ty` handed on as its place holds it shares what it owns with that
/// place: a call takes its bytes, or the address in them, and copies nothing deep.
///
/// # Safety
/// `ty` must be null or a type node from the store.
pub(crate) unsafe fn shares(types: &Core, ty: DyadPtr) -> bool {
    super::drop_model::holds_by_address(types, ty)
        || teardown_of_type(types, ty) != Teardown::Nothing
}

/// Whether a call that takes `arg` has a value of its own: one made or moved there, an element's
/// deep copy among them, or one that owns nothing (›A filled `free` is the value's teardown; one
/// name owns each value‹ [[R65]]).
///
/// # Safety
/// `arg` must be a reduced dyad from the store.
pub(crate) unsafe fn is_own_copy(types: &Core, arg: DyadPtr) -> bool {
    let ty = super::gate::under(super::read::output_type(types, arg));
    !shares(types, ty) || super::drop_model::moves_out(types, arg)
}

fn run_out(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is an out node from `build_out`; a place it empties is `width` bytes.
    unsafe {
        let addr = record_addr(rt, out_of(rt.types(), node))?;
        let Some(width) = emptied_width(rt.types(), node) else {
            return Ok(addr as i64);
        };
        let copy = rt.scratch(width);
        std::ptr::copy_nonoverlapping(addr, copy, width);
        std::ptr::write_bytes(addr, 0, width);
        Ok(copy as i64)
    }
}

fn lower_out(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_out`].
    unsafe {
        let addr = lower_record_addr(lw, out_of(lw.types(), node))?;
        let Some(width) = emptied_width(lw.types(), node) else {
            return Ok(addr);
        };
        let copy = lw.scratch_slot(width);
        lw.copy_bytes(copy, addr, width);
        lw.zero_bytes(addr, 0, width);
        Ok(copy)
    }
}
