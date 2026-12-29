// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `fn`: the former of every signature type, whose values are functions, the record
//! `[input, output, body, bcode, frame, outer]`. A program's `fn` is identities/fn.logos's; here
//! the identity, the Rust functions that file reaches, the `->` arrow, the signature mint, and the
//! `compile` member.

use super::callable::{self, Callables};
use super::tape::tape_behind;
use super::type_mint::KeyPart;
use super::{gate, meta, Cx};
use crate::binding::Binding;
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, FnStep};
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
    // `fn` is a word of the one rank whose literal is its own: the parameters' `( … )` held with
    // the `-> T ( … )` after it (›Every identity has a `parse_rank`, and `(` works in two steps‹
    // [[R259]]).
    cx.metas.insert(cx.fn_type, |p, _id, tape| p.construct_fn(tape));

    // Installed now that the string logos exists for the role names. `bcode`
    // is null until compiled, `frame` null for a function with no locals,
    // `outer` null for one that reads no outer name, `receiver` null for one
    // that takes no value to work on.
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
        // Each signature minted under `fn` copies it, so a call reads its callee by its type.
        meta::keep_values_called(cx.fn_type);
    }

    let sides = &["lhs", "rhs"];
    let record = meta::token_record(cx, meta::prec::INERT, crate::parse::Assoc::Left, sides);
    let arrow = cx.store.alloc_head(cx.type_, record);
    cx.declare("->", arrow);
    arrow
}

/// `(tape := @parsing_tape) -> bool`, [`crate::parse::Parser::fn_head`].
pub(super) unsafe fn head(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let [.., tape] = args else { panic!("one word, got {}", args.len()) };
    rt.fn_step(FnStep::Head(tape_behind(*tape)?))
}

/// `(tape := @parsing_tape) -> type`, [`crate::parse::Parser::fn_signature`].
pub(super) unsafe fn signature_over(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let [.., tape] = args else { panic!("one word, got {}", args.len()) };
    rt.fn_step(FnStep::Signature(tape_behind(*tape)?))
}

/// `(tape := @parsing_tape, signature := type) -> bool`, [`crate::parse::Parser::fn_body`].
pub(super) unsafe fn body(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let [.., tape, signature] = args else { panic!("two words, got {}", args.len()) };
    rt.fn_step(FnStep::Body {
        tape: tape_behind(*tape)?,
        signature: *signature as usize as DyadPtr,
    })
}

/// The signature type of a function over the parameter record `input` giving `output`, minted
/// under `fn` by each parameter's name, attributes and type in order and its output, as
/// identities/fn.logos walks them, its record's key the types alone (›`fn` is not a primitive:
/// `fn (…) -> T` is a function's type, and its body the value‹ [[R199]]); `fn` itself where a
/// parameter's type or the output is not known.
///
/// # Safety
/// `input` must be a record node and `output` null or a type node, both from the store.
pub(crate) unsafe fn signature(
    store: &mut Store,
    types: &crate::Core,
    input: DyadPtr,
    output: DyadPtr,
) -> Result<DyadPtr, RunError> {
    let names = super::array::items(meta::record_field_bindings_of(input));
    let mut parts = Vec::with_capacity(3 * names.len() + 1);
    for (&binding, ty) in names.iter().zip(parameter_types(input)) {
        if ty.is_null() {
            return Ok(types.fn_type);
        }
        parts.push(KeyPart::Name(Binding::spelling(binding)));
        parts.push(KeyPart::Node(if gate::is_node(ty) { ty } else { types.unknown }));
        parts.push(KeyPart::Node(gate::under(ty)));
    }
    if output.is_null() {
        return Ok(types.fn_type);
    }
    parts.push(KeyPart::Node(output));
    let made = super::type_mint::mint_of_parts(store, types, types.fn_type, &parts, |store| {
        Ok(Some(unkept(store, types, input, output)))
    })?;
    Ok(made.expect("a signature is made"))
}

/// The type of each parameter of the record `input` under its attributes' relation, in order.
unsafe fn parameter_types(input: DyadPtr) -> impl Iterator<Item = DyadPtr> {
    super::array::items(meta::record_fields_of(input))
        .iter()
        .map(|&field| super::hole::gated_type_in(field))
}

/// A new signature over the parameter record `input` giving `output`, which `type_mint` does not
/// keep yet.
///
/// # Safety
/// `input` must be a record node whose fields' types are known, and `output` a type node, both
/// from the store.
pub(crate) unsafe fn unkept(
    store: &mut Store,
    types: &crate::Core,
    input: DyadPtr,
    output: DyadPtr,
) -> DyadPtr {
    let key: Vec<DyadPtr> = parameter_types(input).chain(std::iter::once(output)).collect();
    let key = super::array::build(store, types.array_, &key);
    let record = meta::signature_record(store, types.fn_type, key, input);
    store.alloc_head(types.type_, record)
}

/// What a call through `callee` is read by, its parameter record and output type: a function's
/// own, or, for a place a signature types, the signature's, the body being read where the call
/// runs (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its body the value‹
/// [[R199]]). `None` for anything else.
///
/// # Safety
/// `callee` must be null or a dyad from the store.
pub(crate) unsafe fn call_parts(
    types: &crate::Core,
    callee: DyadPtr,
) -> Option<(DyadPtr, DyadPtr)> {
    if meta::is_function(callee) {
        let fields = dyad::value(callee) as *const DyadPtr;
        return Some((*fields.add(crate::parse::FN_INPUT), *fields.add(crate::parse::FN_OUTPUT)));
    }
    let s = place_signature(types, callee)?;
    let output = *super::array::items(meta::mint_key_of(s)).last()?;
    Some((meta::signature_input_of(s), output))
}

/// The signature typing the place `p` names, a parameter or a name, whose function is read
/// where a call through it runs; `None` for a value and for a place of any other type.
///
/// # Safety
/// `p` must be null or a dyad from the store.
pub(crate) unsafe fn place_signature(types: &crate::Core, p: DyadPtr) -> Option<DyadPtr> {
    signature_under(types, types.storage_type(p)?)
}

/// Each of `args` that a call of `callee` hands to a parameter of a signature, which it calls there
/// (›A call is a use of every outer name the callee's body reads‹ [[R71]]), after the name of that
/// parameter where it has one.
///
/// # Safety
/// `callee` must be null or a dyad from the store.
pub(crate) unsafe fn handed(
    types: &crate::Core,
    callee: DyadPtr,
    args: &[DyadPtr],
) -> Vec<(Option<DyadPtr>, DyadPtr)> {
    let Some((input, _)) = call_parts(types, callee) else { return Vec::new() };
    let names = super::array::items(meta::record_field_bindings_of(input));
    let params = super::array::items(meta::record_fields_of(input)).iter().zip(args).enumerate();
    // SAFETY: a parameter is a hole from the store.
    let called = |param| unsafe { signature_under(types, super::hole::type_in(param)) }.is_some();
    params
        .filter(|&(_, (&param, _))| called(param))
        .map(|(k, (_, &arg))| (names.get(k).copied(), arg))
        .collect()
}

/// The signature `t` is under its gates, `None` for any other type.
///
/// # Safety
/// `t` must be null or a type node from the store.
pub(crate) unsafe fn signature_under(types: &crate::Core, t: DyadPtr) -> Option<DyadPtr> {
    if t.is_null() {
        return None;
    }
    let t = super::read::type_under(types, t)?;
    (t != types.fn_type && super::mint::origin(t) == types.fn_type).then_some(t)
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
