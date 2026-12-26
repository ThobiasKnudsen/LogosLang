// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `error`: the word of error values. `error.X := «description»` declares the category `X`, a
//! name of the scope it stands in, and `error.X «message»` raises it, `{…}` read as `print`
//! reads it. Inside a function that gives `T!` the raise fills the result's `err` and leaves the
//! function; anywhere else it is the node `[parts, op, output_type, category]`, whose run ends the
//! run as a fault. A `try` that passes an error on makes it one hop longer here, and one at the
//! top level hands it to the command line.
//! ›Error values are in v0.1.0; an error names a category, which is a scoped name‹ [[R143]]

use cranelift_codegen::ir::Value;

use super::binding::Binding;
use super::callable::{self, Callables};
use super::{carried, hole, meta, print, union, Cx};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::regex_trie::RegexTrie;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// The binding record of the category a raise names.
const CATEGORY: usize = 3;
/// The `try` node a passing node stands in, its hop's location.
const LOCATION: usize = 3;

#[derive(Debug, Clone, Copy)]
pub struct ErrorIds {
    pub error: DyadPtr,
    pub leaf: DyadPtr,
    /// The error value's type, `array hop`, which `error` names where a type is wanted; the
    /// native one until identities/error.logos is read.
    pub value: DyadPtr,
    /// The error value's native type, which `value` is until identities/error.logos is read, and
    /// which a `T!` made before then holds as `err`.
    pub native: DyadPtr,
    /// The type of one element of the error value.
    pub hop: DyadPtr,
    /// error.logos's function that makes the error value of one raise.
    pub one_hop: DyadPtr,
    /// The binding record of `error.out_of_memory`, the category of an `alloc` that gets no
    /// memory; null until identities/error.logos is read.
    pub out_of_memory: DyadPtr,
    /// The binding record of `error.no_whole_number`, the category of a float converted into an
    /// integer type that has no whole number; null until identities/error.logos is read.
    pub no_whole_number: DyadPtr,
    /// The binding record of `error.unreadable_word`, the category of a word of a text that cannot
    /// be read; null until identities/error.logos is read.
    pub unreadable_word: DyadPtr,
    /// A raise read as the error value it makes, `[parts, op, output_type, category]`: what a
    /// raise inside a function that gives `T!` fills `err` with.
    pub raised: DyadPtr,
    pub raised_leaf: DyadPtr,
    /// error.logos's function that makes the error value a `try` passes on.
    pub passed: DyadPtr,
    /// The error value a `try` passes on, `[source, op, output_type, location]`, `source` the one
    /// it was handed and `location` the `try`.
    pub passing: DyadPtr,
    pub passing_leaf: DyadPtr,
    /// The error value a `try` at the top level hands to the command line, `[source, op,
    /// output_type]`, `source` the one it was handed: its run stops the run with that error.
    pub handed: DyadPtr,
    pub handed_leaf: DyadPtr,
    /// An `alloc` read as the `@T!` it gives, `[given, refused, op, output_type]`: `given` fills
    /// the union's `value` with the block, and `refused` its `err` where the alloc gets no memory.
    pub refusable: DyadPtr,
    pub refusable_leaf: DyadPtr,
    /// The error value of an `alloc` that got no memory, `[op, output_type]`: one hop of
    /// `error.out_of_memory`.
    pub refused: DyadPtr,
    pub refused_leaf: DyadPtr,
}

const OUT_OF_MEMORY: &str = "error.out_of_memory";
const NO_WHOLE_NUMBER: &str = "error.no_whole_number";
const UNREADABLE_WORD: &str = "error.unreadable_word";

/// Finds in `section`, identities/error.logos's: the error value's type, its element's, the
/// function that makes the value of one raise, and the categories the seed raises, of an `alloc`
/// that gets no memory, of a float with no whole number and of a word of a text that cannot be
/// read, which the root is given.
///
/// # Errors
/// Where the file lacks one of them, or the root refuses a category, what it lacks or why.
pub(super) fn read(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    section: DyadPtr,
) -> Result<(), String> {
    let ty = |name| {
        let named = carried::name_in(trie, section, name)?;
        // SAFETY: a binding of the section is a binding dyad from the store.
        unsafe { super::type_identity_of(core, Binding::read(named.binding).dyad) }
            .ok_or_else(|| format!("`{name}` is no type, and the seed reads it as one"))
    };
    let function = |name| carried::function_in(trie, section, name);
    let ids = ErrorIds {
        value: ty("hops")?,
        hop: ty("hop")?,
        one_hop: function("one_hop")?,
        out_of_memory: carried::name_in(trie, section, OUT_OF_MEMORY)?.binding,
        no_whole_number: carried::name_in(trie, section, NO_WHOLE_NUMBER)?.binding,
        unreadable_word: carried::name_in(trie, section, UNREADABLE_WORD)?.binding,
        passed: function("passed")?,
        ..core.error.get()
    };
    // The seed hands every program the categories it raises, which their file cannot write `pub`:
    // stand-in for #463.
    let published = [
        (OUT_OF_MEMORY.to_string(), ids.out_of_memory),
        (NO_WHOLE_NUMBER.to_string(), ids.no_whole_number),
        (UNREADABLE_WORD.to_string(), ids.unreadable_word),
    ];
    carried::publish(store, trie, core, &published)?;
    core.error.set(ids);
    Ok(())
}

/// At the rank `lex` and `print` have: a word that reads its own right side at discovery.
pub(crate) fn register(cx: &mut Cx, cs: &Callables) -> ErrorIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::IMPORT,
        crate::parse::Assoc::Left,
        &["parts", "op", "output_type", "category"],
        &["parts"],
    );
    let error = cx.store.alloc_head(cx.type_, record);
    cx.declare("error", error);
    cx.metas.insert(error, |p, _id, tape| p.construct_error(tape));
    cx.lower.insert(error, lower);
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["parts", "op", "output_type", "category"],
        &["parts"],
    );
    let raised = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `raised` carries the record just built.
    unsafe { meta::mark_own(raised) };
    cx.lower.insert(raised, lower_raised);
    let raised_leaf = callable::mint_native(cx.store, cs.callable, run_raised, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["source", "op", "output_type", "location"],
        &["source"],
    );
    let passing = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `passing` carries the record just built.
    unsafe { meta::mark_own(passing) };
    cx.lower.insert(passing, lower_passing);
    let passing_leaf = callable::mint_native(cx.store, cs.callable, run_passing, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["source", "op", "output_type"],
        &["source"],
    );
    let handed = cx.store.alloc_head(cx.type_, record);
    let handed_leaf = callable::mint_native(cx.store, cs.callable, run_handed, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["given", "refused", "op", "output_type"],
        &["given"],
    );
    let refusable = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `refusable` carries the record just built, whose roles name `given`.
    unsafe {
        meta::mark_own(refusable);
        meta::install_takes(refusable, &["given"]);
    }
    let refusable_leaf =
        callable::mint_native(cx.store, cs.callable, run_refusable, cs.seed_native);
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::INERT,
        crate::parse::Assoc::Left,
        &["op", "output_type"],
        &[],
    );
    let refused = cx.store.alloc_head(cx.type_, record);
    // SAFETY: `refused` carries the record just built.
    unsafe { meta::mark_own(refused) };
    let refused_leaf = callable::mint_native(cx.store, cs.callable, run_refused, cs.seed_native);
    let null = std::ptr::null_mut();
    ErrorIds {
        error,
        leaf,
        value: null,
        native: null,
        hop: null,
        one_hop: null,
        out_of_memory: null,
        no_whole_number: null,
        unreadable_word: null,
        raised,
        raised_leaf,
        passed: null,
        passing,
        passing_leaf,
        handed,
        handed_leaf,
        refusable,
        refusable_leaf,
        refused,
        refused_leaf,
    }
}

/// The error value's native type: the address of a block of a static array's two words, `ptr`
/// then `size`, which error.logos's `hops` keeps too, so a place of either holds the same word. `array`, which
/// `hops` is built from, has `parse` bodies that give `void!`, whose `err` is the error value, so
/// the native type is made before any file is read and the `T!`s made before error.logos is
/// read hold it (›A dependency cycle among core identities is broken with native versions
/// first‹ [[R16]]). No program reaches a value of it: only the driver reads one, which it ends
/// as error.logos's `hops`.
pub(super) fn native(store: &mut Store, core: &Core) -> ErrorIds {
    let scope = super::scope::mint(store, core.scope, std::ptr::null_mut(), 0, 0);
    let none = super::array::build(store, core.array_, &[]);
    let extent = super::array::STATIC_EXTENT;
    let (rank, assoc, parse) = (meta::prec::APPLY, crate::parse::Assoc::Left, core.derived_parse);
    let record = meta::record_layout(store, scope, none, none, extent, scope, rank, assoc, parse);
    let block = store.alloc_head(core.type_, record);
    // SAFETY: `block` is the type node just made.
    let value = unsafe { super::pointer::make_pointer_type(store, core, block) }
        .expect("a type minted before `type_mint` stands is noted, and noting cannot fail");
    ErrorIds { value, native: value, ..core.error.get() }
}

/// Whether `t` is the error value's type: error.logos's `hops`, or the native type that stands
/// for it in the `T!`s made before error.logos is read.
pub(crate) fn is_value(types: &Core, t: DyadPtr) -> bool {
    let ids = types.error.get();
    t == ids.value || t == ids.native
}

/// A raise of `category`, the binding record its declaration made.
pub(crate) fn build(
    store: &mut Store,
    types: &Core,
    parts: &[DyadPtr],
    category: DyadPtr,
) -> DyadPtr {
    let parts = super::array::build(store, types.array_, parts);
    let ids = types.error.get();
    store.alloc_words(ids.error, &[parts, ids.leaf, types.void_, category])
}

/// A raise of `category` read as the error value it makes where it runs: an array of one hop,
/// holding the category's record, the message, the raise's own node and `?` (›A raise is
/// `error.X «message»`; the error value is an array with one element per hop‹ [[R144]]).
pub(crate) fn build_raised(
    store: &mut Store,
    types: &Core,
    parts: &[DyadPtr],
    category: DyadPtr,
) -> DyadPtr {
    let parts = super::array::build(store, types.array_, parts);
    let ids = types.error.get();
    store.alloc_words(ids.raised, &[parts, ids.raised_leaf, ids.value, category])
}

/// The error value the raised node `node` makes with `message`: error.logos's `one_hop` of the
/// category's record, the message and the raise's own node.
///
/// # Safety
/// `node` must be a node [`build_raised`] built.
unsafe fn made(rt: &mut Runtime, node: DyadPtr, message: &[u8]) -> Result<i64, RunError> {
    let category = *(dyad::value(node) as *const DyadPtr).add(CATEGORY);
    hop(rt, category, node, message, || fault(node, message))
}

/// error.logos's `one_hop` of `category`'s record, `message` and the node `at` that makes it.
/// Until the start has read error.logos nothing can hold an error value, so the run stops with
/// `unread` (›Target: errors are values (`T!`), handled by `if`, passed on by `try` (handled by
/// `match` until 9 October 2026)‹ [[R140]]).
///
/// # Safety
/// `category` must be a category's binding record once error.logos is read.
unsafe fn hop(
    rt: &mut Runtime,
    category: DyadPtr,
    at: DyadPtr,
    message: &[u8],
    unread: impl FnOnce() -> RunError,
) -> Result<i64, RunError> {
    let types: *const Core = rt.types();
    // SAFETY: the runtime borrows the core, so the store's growth leaves it where it is.
    let types = &*types;
    let one_hop = types.error.get().one_hop;
    if one_hop.is_null() {
        return Err(unread());
    }
    let text = super::string::build_text(rt.store(), types.string_, message);
    rt.apply_values(one_hop, &[category as i64, text as i64, at as i64])
}

fn run_raised(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    let message = print::render(rt, node)?;
    // SAFETY: `node` is a raised node `build_raised` made.
    unsafe { made(rt, node, &message) }
}

fn lower_raised(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a raised node `build_raised` made; its parts are reduced dyads.
    unsafe {
        let values = print::lower_parts(lw, node)?;
        let node = lw.node_addr(node);
        lw.call_seed(compiled_raised as *const () as usize, &[node, values])
    }
}

/// # Safety
/// Called only by compiled code, with its context, a raised node from the store and a block
/// holding one container per part, in order.
unsafe extern "C" fn compiled_raised(
    ctx: *mut crate::run::Context,
    node: DyadPtr,
    values: *const i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract is `render_compiled`'s and `made`'s.
        unsafe {
            let message = print::render_compiled(rt, node, values)?;
            made(rt, node, &message)
        }
    })
}

/// The run error the error value `value` stops the run with where nobody receives it, at the top
/// level and in a parse that gives one back: its first hop's category and message, the raise's,
/// as a raise nobody handles shows (›Target: errors are values (`T!`), handled by `if`, passed on
/// by `try`…‹ [[R140]]). `value` is only read: whoever holds it ends it.
///
/// # Safety
/// As [`first_hop`].
pub(crate) unsafe fn handed_on(rt: &mut Runtime, value: DyadPtr) -> Result<RunError, RunError> {
    let hop = first_hop(rt, value)?;
    let (category, message, _) = hop.expect("an error value holds its raise's hop");
    Ok(RunError::Raised(Box::new((category, message))))
}

/// A `try` at the top level handing `source`, the error value it was handed, to the command line.
pub(crate) fn build_handed(store: &mut Store, types: &Core, source: DyadPtr) -> DyadPtr {
    let ids = types.error.get();
    store.alloc_words(ids.handed, &[source, ids.handed_leaf, types.void_])
}

fn run_handed(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a handed node, whose source gives a value of the error value's type.
    unsafe {
        let value = rt.run(*(dyad::value(node) as *const DyadPtr))?;
        Err(handed_on(rt, value as DyadPtr)?)
    }
}

/// The `alloc` node `alloc` read as the `@T!` it gives, `fallible`, whose member holes are `value`
/// and `err`: the block fills `value`, and where the alloc gets no memory, an error of
/// `error.out_of_memory` fills `err` (›There is no bare `error «…»`; `abort «…»` stops the
/// program; `alloc` returns `@T!`‹ [[R145]]).
///
/// # Safety
/// `alloc` must be an `alloc` node, `fallible` the union `@T!` of the pointer it gives, and
/// `value` and `err` its member holes.
pub(crate) unsafe fn build_refusable(
    store: &mut Store,
    types: &Core,
    alloc: DyadPtr,
    [fallible, value, err]: [DyadPtr; 3],
) -> DyadPtr {
    let ids = types.error.get();
    let given = union::build_fill(store, types, alloc, fallible, value);
    let made = store.alloc_words(ids.refused, &[ids.refused_leaf, hole::type_in(err)]);
    let refused = union::build_fill(store, types, made, fallible, err);
    let words = [given, refused, ids.refusable_leaf, fallible];
    store.alloc_words(ids.refusable, &words)
}

fn run_refusable(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a refusable node, whose `given` and `refused` are fill nodes of its union.
    unsafe {
        let parts = dyad::value(node) as *const DyadPtr;
        match rt.run(*parts) {
            Err(RunError::OutOfMemory) => {
                let refused = *parts.add(1);
                rt.refusing_alloc(|rt| rt.run(refused)).unwrap_or(Err(RunError::OutOfMemory))
            }
            given => given,
        }
    }
}

/// error.logos's `one_hop` of `error.out_of_memory`, its own node the hop's location. The category
/// is read where it runs, since the `alloc`s of the files read before error.logos are built before
/// it is declared.
fn run_refused(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    let category = rt.types().error.get().out_of_memory;
    // SAFETY: `category` is set where error.logos is read.
    unsafe { hop(rt, category, node, b"this alloc got no memory", || RunError::OutOfMemory) }
}

/// error.logos's `one_hop` of `error.no_whole_number`, `at` the hop's location: the error value
/// of a float converted into an integer type that has no whole number.
pub(crate) fn no_whole_number(rt: &mut Runtime, at: DyadPtr) -> Result<i64, RunError> {
    let category = rt.types().error.get().no_whole_number;
    let message = b"this float is not a number (NaN) or is infinite";
    // SAFETY: `category` is set where error.logos is read.
    unsafe { hop(rt, category, at, message, || RunError::NoWholeNumber) }
}

/// The dyad that holds the error of a word that cannot be read: error.logos's `one_hop` of
/// `error.unreadable_word`, `message` saying why it cannot be read and `at` the hop's location.
pub(crate) fn unreadable_word(
    rt: &mut Runtime,
    at: DyadPtr,
    message: &str,
) -> Result<DyadPtr, RunError> {
    let category = rt.types().error.get().unreadable_word;
    let unread = || RunError::Lex(Box::new(message.to_string()));
    // The value is its node (›A value of a type built by a Logos `parse` travels as a pointer‹
    // [[R225]]).
    // SAFETY: `category` is set where error.logos is read.
    let error = unsafe { hop(rt, category, at, message.as_bytes(), unread) }?;
    Ok(error as usize as DyadPtr)
}

/// The category, the message and the location of the first hop of the error value `value`, the
/// raise's. `None` for an error value with no hop.
///
/// # Safety
/// `value` must be a value of error.logos's `hops`, which is its node (›A value of a type built
/// by a Logos `parse` travels as a pointer‹ [[R225]]).
pub(super) unsafe fn first_hop(
    rt: &mut Runtime,
    value: DyadPtr,
) -> Result<Option<(String, String, DyadPtr)>, RunError> {
    let types: *const Core = rt.types();
    // SAFETY: the runtime borrows the core, so the store's growth leaves it where it is.
    let types = &*types;
    let ids = types.error.get();
    let (hops, hop) = (ids.value, ids.hop);
    let field = |ty: DyadPtr, name: &str| {
        let bindings = super::array::items(meta::record_field_bindings_of(ty));
        let k = bindings.iter().position(|&b| Binding::spelling(b) == name);
        let k = k.expect("error.logos declares the field");
        let field = super::array::items(meta::record_fields_of(ty))[k];
        (k, super::hole::type_in(field), super::instance::field_byte(bindings[k]))
    };
    let ((ptr, ptr_type, _), (size, size_type, _)) = (field(hops, "ptr"), field(hops, "size"));
    let first = super::this::slot_value(rt, value, ptr, ptr_type)? as *const u8;
    if first.is_null() || super::this::slot_value(rt, value, size, size_type)? == 0 {
        return Ok(None);
    }
    // The hops lie one after another in `ptr`'s block, each in its own bytes.
    debug_assert!(super::this::in_bytes(types, hop));
    let word = |name| std::ptr::read_unaligned(first.add(field(hop, name).2) as *const usize);
    let category = word("category") as DyadPtr;
    let message = super::string::text(word("message") as DyadPtr);
    let message = String::from_utf8_lossy(message).into_owned();
    Ok(Some((Binding::spelling(category), message, word("location") as DyadPtr)))
}

/// The error value a `try` at `location` passes on where it runs: `source`'s, the error value it
/// was handed, with one more hop, its own (›A raise is `error.X «message»`; the error value is an
/// array with one element per hop‹ [[R144]]).
pub(crate) fn build_passing(
    store: &mut Store,
    types: &Core,
    source: DyadPtr,
    location: DyadPtr,
) -> DyadPtr {
    let ids = types.error.get();
    store.alloc_words(ids.passing, &[source, ids.passing_leaf, ids.value, location])
}

/// error.logos's `passed` of `below`, the error value a passing node `node` was handed, with the
/// node's location as the new hop's: the one step both tiers take.
///
/// # Safety
/// `node` must be a node [`build_passing`] built, `below` a value of the error value's type.
unsafe fn passed_on(rt: &mut Runtime, node: DyadPtr, below: i64) -> Result<i64, RunError> {
    let passed = rt.types().error.get().passed;
    let location = *(dyad::value(node) as *const DyadPtr).add(LOCATION);
    rt.apply_values(passed, &[below, location as i64])
}

fn run_passing(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a passing node, whose source gives the error value it was handed.
    unsafe {
        let below = rt.run(*(dyad::value(node) as *const DyadPtr))?;
        passed_on(rt, node, below)
    }
}

fn lower_passing(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: as [`run_passing`].
    unsafe {
        let below = lw.lower(*(dyad::value(node) as *const DyadPtr))?;
        let node = lw.node_addr(node);
        lw.call_seed(compiled_passing as *const () as usize, &[node, below])
    }
}

/// # Safety
/// Called only by compiled code, with its context, a passing node `lower_passing` baked and the
/// error value its source gave.
unsafe extern "C" fn compiled_passing(
    ctx: *mut crate::run::Context,
    node: DyadPtr,
    below: i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract is `passed_on`'s.
        unsafe { passed_on(rt, node, below) }
    })
}

/// Whether `binding` is a category's record: a name `error` goes by, spelled with its path, so a
/// lex of it wakes `error`'s parse.
///
/// # Safety
/// `binding` must be null or a binding dyad from the store.
pub(crate) unsafe fn is_category(types: &Core, binding: DyadPtr) -> bool {
    !binding.is_null()
        && Binding::read(binding).dyad == types.error.get().error
        && Binding::spelling(binding).starts_with("error.")
}

/// Whether a node of type `ty` ends the run where it runs: a raise, an `abort`, or an error a
/// `try` hands to the command line.
pub(crate) fn ends_run(types: &Core, ty: DyadPtr) -> bool {
    let ids = types.error.get();
    ty == ids.error || ty == types.abort.abort || ty == ids.handed
}

/// The run error the raise `node` stops the run with, `message` its text.
///
/// # Safety
/// `node` must be a raise [`build`] or [`build_raised`] made.
unsafe fn fault(node: DyadPtr, message: &[u8]) -> RunError {
    let category = *(dyad::value(node) as *const DyadPtr).add(CATEGORY);
    let message = String::from_utf8_lossy(message).into_owned();
    RunError::Raised(Box::new((Binding::spelling(category), message)))
}

fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    let message = print::render(rt, node)?;
    // SAFETY: `node` is a raise `build` made.
    Err(unsafe { fault(node, &message) })
}

fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a raise `build` made; its parts are reduced dyads.
    unsafe { print::lower_shown(lw, node, compiled_raise) }
}

/// # Safety
/// Called only by compiled code, with its context, a raise from the store and a block holding
/// one container per part, in order.
unsafe extern "C" fn compiled_raise(
    ctx: *mut crate::run::Context,
    node: DyadPtr,
    values: *const i64,
) -> i64 {
    crate::run::interpret_step(ctx, |rt| {
        // SAFETY: the caller's contract is `render_compiled`'s and `fault`'s.
        Err(unsafe { fault(node, &print::render_compiled(rt, node, values)?) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::{array, by_copy, numtype, read};

    #[test]
    fn the_native_error_value_holds_what_hops_holds() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let ids = core.error.get();
        let (native, hops) = (ids.native, ids.value);
        assert_ne!(native, hops, "error.logos's `hops` replaces the native type");
        // SAFETY: both are type nodes `Core::build` made, `native` a pointer type.
        unsafe {
            assert_eq!(read::carry_of(&core, native), read::carry_of(&core, hops));
            assert_eq!(by_copy::place_width(&core, native), by_copy::place_width(&core, hops));
            let block = numtype::pointee_of(native);
            assert_eq!(meta::size_bytes_of(block), meta::block_bytes_of(hops));
            assert_eq!(meta::align_bytes_of(block), meta::align_bytes_of(hops));
            let words = [("ptr", array::PTR), ("size", array::SIZE)];
            let laid: Vec<(String, usize)> = array::items(meta::record_field_bindings_of(hops))
                .iter()
                .map(|&b| (Binding::spelling(b), super::super::instance::field_byte(b)))
                .filter(|(name, _)| words.iter().any(|&(word, _)| word == name))
                .collect();
            assert_eq!(laid, words.map(|(name, at)| (name.to_string(), at)));
        }
    }

    #[test]
    fn either_error_value_type_is_the_error_value() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let ids = core.error.get();
        assert!(is_value(&core, ids.value));
        assert!(is_value(&core, ids.native));
        assert!(!is_value(&core, ids.hop));
    }
}
