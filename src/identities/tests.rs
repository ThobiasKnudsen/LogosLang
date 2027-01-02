// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The identities' tests: whole programs parsed, run, compiled, and compared
//! across the two tiers. A child of `identities`, so every helper is in reach.

use super::*;
use crate::compile::{compile_fn, compile_nullary_i32};
use crate::dyad;
use crate::parse::{Parser, ScopeStack, SlotKind, FN_BCODE, FN_BODY, FN_INPUT, FN_OUTPUT};
use crate::run::{RunError, Runtime};

fn new_core() -> (Store, RegexTrie, Core) {
    let mut store = Store::new();
    let mut trie = RegexTrie::new();
    let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
    (store, trie, core)
}

/// The operator a node applies, with the type its mint gives back and the leaf it runs.
///
/// # Safety
/// `node` must be a valid dyad from the store.
unsafe fn minted(node: DyadPtr) -> (DyadPtr, Option<DyadPtr>, Option<DyadPtr>) {
    let m = dyad::ty(node);
    (mint::origin(m), mint::output_type_of(m), mint::operation_of(m))
}

/// What a node of `+`, written in identities/arithmetic.logos, is: its mint, the type it gives back
/// and the instruction its nodes jump to.
///
/// # Safety
/// `node` must be a valid dyad from the store.
unsafe fn added(core: &Core, node: DyadPtr) -> (DyadPtr, DyadPtr, Option<DyadPtr>) {
    let m = dyad::ty(node);
    (m, read::output_type(core, node), mint::operation_of(m))
}

/// What `+`'s parse raises where a side is no number.
fn no_sum() -> ParseError {
    ParseError::ConstructorFailed(Box::new(
        "error.operands: `+` takes numbers, and this type is none".into(),
    ))
}

/// What `+`'s parse raises where a side gives nothing.
fn no_value_side() -> ParseError {
    ParseError::ConstructorFailed(Box::new("error.operands: `+` needs a value on each side".into()))
}

/// What an operation over two plain numbers raises where the exact result has no value.
fn no_exact_value() -> ParseError {
    ParseError::ConstructorFailed(Box::new(crate::report::run_message(
        &crate::run::RunError::RationalArithmetic,
    )))
}

/// The mint identities/arithmetic.logos made for two values of `t` under the operation whose
/// instruction is `rational_number.<step>`, kept under the key its maker walks: `arithmetic`,
/// that instruction, then `t` twice.
///
/// # Safety
/// `t` must be a type node from the store.
unsafe fn arithmetic_mint(
    store: &mut Store,
    trie: &RegexTrie,
    core: &Core,
    step: &str,
    t: DyadPtr,
) -> DyadPtr {
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let arithmetic = scopes.resolve(trie, "arithmetic").expect("the root names the maker").identity;
    let which = instruction::member(core, core.rational, step).expect("`rational_number`'s member");
    type_mint::mint_of(store, core, arithmetic, &[which, t, t], |_| Ok(None))
        .expect("`type_mint` walks the key")
        .expect("the operation made its mint for `t`")
}

/// A binding dyad naming `identity`, for a name a test declares by hand, in the store
/// like every binding, so its record is in the program frame.
fn test_binding(store: &mut Store, binding_ty: DyadPtr, identity: DyadPtr) -> DyadPtr {
    Binding::alloc(
        store,
        binding_ty,
        Binding::new(identity, std::ptr::null_mut(), std::ptr::null_mut()),
    )
}

/// A hand-built variable the test writes: `bytes` of `ty` laid out in the program frame on
/// a `mut` binding, and the address of those bytes for the test to read back.
fn place(store: &mut Store, core: &Core, ty: DyadPtr, bytes: &[u8]) -> (DyadPtr, *mut u8) {
    let offset = store.arena_alloc(bytes.len());
    let at = store.arena_at(offset);
    // SAFETY: `at` is the start of the `bytes.len()` arena bytes just taken.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len()) };
    let binding = test_binding(store, core.binding_, std::ptr::null_mut());
    // SAFETY: `binding` was just built into the store; `ty` is a type node.
    unsafe {
        Binding::lay_out(binding, ty, core.root_scope, offset);
        let gates = crate::identities::gate::of_words(store, core, &[core.mut_]).expect("minted");
        crate::identities::gate::add_to_name(store, core, binding, gates).expect("minted");
    }
    (binding, at)
}

#[test]
fn a_spelling_of_the_start_is_named_as_written_and_a_pattern_by_its_text() {
    let (_store, trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    for (text, name) in [
        ("(", "("),
        (")", ")"),
        (".", "."),
        ("..", ".."),
        ("[", "["),
        ("]", "]"),
        ("?", "?"),
        ("+", "+"),
        ("*", "*"),
        ("->", "->"),
        ("12", r"[0-9]+(?:\.[0-9]+)?"),
    ] {
        let r = scopes.resolve(&trie, text).unwrap();
        assert_eq!(r.matched, text.len(), "{text}");
        // SAFETY: a resolved binding is a binding dyad from the store.
        assert_eq!(unsafe { Binding::spelling(r.binding) }, name);
    }
}

#[test]
fn parses_a_equals_a_plus_one() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, _a_val) = place(&mut store, &core, core.i32_, &0i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let root = {
        let mut p = Parser::new("a = a + 1", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    unsafe {
        let put = core.ops.put_leaf(super::read::Carry::Word(NumType::I32));
        assert_eq!(minted(root), (core.assign, Some(core.void_), Some(put)));
        let top = dyad::value(root) as *const DyadPtr;
        assert_eq!(core.through(*top), a);
        let sum = *top.add(1);
        let add = core.ops.arith_leaf(numtype::ArithOp::Add, NumType::I32);
        let mint = arithmetic_mint(&mut store, &trie, &core, "add", core.i32_);
        assert_eq!(added(&core, sum), (mint, core.i32_, Some(add)));
        let sops = dyad::value(sum) as *const DyadPtr;
        assert_eq!(core.through(*sops), a);
        let one = *sops.add(1);
        assert_eq!(dyad::ty(one), core.i32_);
        assert_eq!(std::ptr::read_unaligned(dyad::value(one) as *const i32), 1);
    }
}

#[test]
fn runs_a_equals_a_plus_one() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &0i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let root = {
        let mut p = Parser::new("a = a + 1", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `root` is the valid dyad tree just parsed into `store`.
    let result = unsafe { rt.run(root) }.unwrap();
    assert_eq!(result, 1);
    unsafe {
        assert_eq!(std::ptr::read_unaligned(a_val as *const i32), 1);
    }
}

#[test]
fn runs_a_compound_function_by_walking_its_body() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &41i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let main = {
        let mut p =
            Parser::new("fn () -> i32 ( return a + 1 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(main);

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`main`/body are valid nodes in `store`.
    let result = unsafe { rt.run(call) }.unwrap();
    assert_eq!(result, 42);
    unsafe {
        assert_eq!(std::ptr::read_unaligned(a_val as *const i32), 41);
    }
}

#[test]
fn a_return_is_written_only_inside_a_function() {
    for src in [
        "return 7",
        "( return 40 + 2 )",
        "( ( return 5 ) )",
        "( x := i32 4, return x )",
        "( return 5, 6 )",
        "if (1 < 2) (return 1)",
    ] {
        assert_eq!(parse_err(src), ParseError::ReturnOutsideFunction, "{src}");
    }
    diff_nullary_fn("fn () -> i32 ( ( return 40 + 2 ) )", 42);
    diff_nullary_fn("fn () -> i32 ( ( ( return 5 ) ) )", 5);
}

#[test]
fn unclosed_bracket_is_an_error() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let mut p = Parser::new("( 40 + 2", &mut store, &mut trie, &core, scopes);
    assert_eq!(p.parse_expression(), Err(crate::parse::ParseError::UnclosedBracket));
}

#[test]
fn parses_and_runs_a_fn() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let func = {
        let mut p =
            Parser::new("fn () -> i32 ( return 40 + 2 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    unsafe {
        assert_eq!(mint::origin(dyad::ty(func)), core.fn_type);
        let v = dyad::value(func) as *const DyadPtr;
        let (input, output, body) = (*v.add(FN_INPUT), *v.add(FN_OUTPUT), *v.add(FN_BODY));
        assert_eq!(dyad::ty(input), core.type_);
        assert!(array::items(meta::record_fields_of(input)).is_empty());
        assert_eq!(output, core.i32_);
        assert!(!body.is_null());
    }

    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/body are valid nodes in `store`.
    let result = unsafe { rt.run(call) }.unwrap();
    assert_eq!(result, 42);
}

#[test]
fn parses_a_fn_with_a_param_visible_in_the_body() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let func = {
        let mut p =
            Parser::new("fn (x := i32) -> i32 ( return x )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    unsafe {
        assert_eq!(mint::origin(dyad::ty(func)), core.fn_type);
        let v = dyad::value(func) as *const DyadPtr;
        let (input, output, body) = (*v.add(FN_INPUT), *v.add(FN_OUTPUT), *v.add(FN_BODY));
        assert_eq!(output, core.i32_);
        let x_field = array::items(meta::record_fields_of(input))[0];
        assert_eq!(hole::type_in(x_field), core.i32_);
        // The use of `x` is its binding, laid out first in the function's frame.
        let return_operand = *(dyad::value(body) as *const DyadPtr);
        assert_eq!(core.through(return_operand), return_operand);
        assert_eq!(core.type_of(return_operand), core.i32_);
        assert_eq!(core.frame_of(return_operand), Some((crate::binding::Frame::Call(func), 0)));
    }
}

#[test]
fn an_unnamed_result_is_scratch_freed_with_its_line() {
    // `pt(i, 1)` handed to a call has no name: its bytes are taken when the node runs and
    // given back with the line, so a loop of them leaves the stack where it found it.
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "pt := type (a := pub i32, b := pub i32), f := fn (p := pt) -> i32 ( p.a + p.b ), \
               s := mut i32 0, for i in 0..200 ( s = s + f(pt(i, 1)) ), s";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    let before = rt.stack_mark();
    // SAFETY: `root` is the sequence just parsed into `store`, which outlives `rt`.
    let v = unsafe { rt.run(root) }.unwrap();
    assert_eq!(v, (0..200).sum::<i64>() + 200);
    assert_eq!(rt.stack_mark(), before, "no line's scratch outlives the line");
}

#[test]
fn compiles_and_runs_a_fn_with_arguments() {
    let (mut store, mut trie, core) = new_core();

    let add = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i32, y := i32) -> i32 ( return x + y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };

    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "add", test_binding(&mut store, core.binding_, add)) }
            .unwrap();
        let mut p = Parser::new("add(40, 2)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`add`/args are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();

    // SAFETY: `add` is the fn node just built and outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, add) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();

    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

#[test]
fn fn_without_arrow_is_an_error() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let mut p = Parser::new("fn () ( return 1 )", &mut store, &mut trie, &core, scopes);
    assert_eq!(p.parse_expression(), Err(crate::parse::ParseError::ExpectedArrow));
}

#[test]
fn calls_a_function_with_arguments() {
    let (mut store, mut trie, core) = new_core();

    let add = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i32, y := i32) -> i32 ( return x + y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };

    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "add", test_binding(&mut store, core.binding_, add)) }
            .unwrap();
        let mut p = Parser::new("add(40, 2)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };

    unsafe {
        assert_eq!(dyad::ty(call), add);
    }

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`add`/args are valid nodes just parsed.
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 42);
}

#[test]
fn calling_with_the_wrong_arity_errors() {
    let (mut store, mut trie, core) = new_core();

    let add = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i32, y := i32) -> i32 ( return x + y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };

    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "add", test_binding(&mut store, core.binding_, add)) }
            .unwrap();
        let mut p = Parser::new("add(40)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`add` are valid nodes just parsed.
    assert_eq!(unsafe { rt.run(call) }, Err(crate::run::RunError::ArityMismatch));
}

#[test]
fn fn_body_return_is_optional() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let func = {
        let mut p = Parser::new("fn () -> i32 ( 40 + 2 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/body are valid nodes just parsed.
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 42);
}

#[test]
fn parses_an_empty_record() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let node = {
        let mut p = Parser::new("type ()", &mut store, &mut trie, &core, scopes);
        // SAFETY: the parse gave a node from the store.
        unsafe { core.through(p.parse_expression().unwrap()) }
    };

    unsafe {
        assert_eq!(dyad::ty(node), core.type_);
        assert!(!meta::record_scope_of(node).is_null());
        assert!(array::items(meta::record_fields_of(node)).is_empty());
        assert_eq!(meta::size_bytes_of(node), 0);
        assert_eq!(meta::align_bytes_of(node), 1);
    }
}

#[test]
fn parses_a_record_with_typed_fields() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let node = {
        let mut p = Parser::new("type (x := i32, y := i32)", &mut store, &mut trie, &core, scopes);
        // SAFETY: the parse gave a node from the store.
        unsafe { core.through(p.parse_expression().unwrap()) }
    };

    let (scope, fx, fy) = unsafe {
        assert_eq!(dyad::ty(node), core.type_);
        let fields = array::items(meta::record_fields_of(node));
        assert_eq!(fields.len(), 2);
        assert_eq!(meta::size_bytes_of(node), 8); // two i32s, each at its alignment
        assert_eq!(meta::align_bytes_of(node), 4);
        (meta::record_scope_of(node), fields[0], fields[1])
    };
    unsafe {
        assert_eq!(hole::type_in(fx), core.i32_);
        assert!(hole::default_in(fx).is_null());
        assert_eq!(hole::type_in(fy), core.i32_);
        assert!(hole::default_in(fy).is_null());
    }

    let mut inner = ScopeStack::new();
    inner.push(scope);
    assert_eq!(inner.resolve(&trie, "x").unwrap().identity, fx);
    assert_eq!(inner.resolve(&trie, "y").unwrap().identity, fy);
}

/// Every type keeps its `size_bytes` in its record, written where the type is built, and a place
/// of the type takes what the record keeps (›`.size_bytes` is a `u64`‹ [[R282]]).
#[test]
fn every_type_keeps_its_size_bytes_where_it_is_built() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let pt = {
        let mut p = Parser::new("type (a := u8, b := f64)", &mut store, &mut trie, &core, scopes);
        // SAFETY: the parse gave a node from the store.
        unsafe { core.through(p.parse_expression().unwrap()) }
    };
    // SAFETY: each node is a type node of `core` or the record type just parsed, no value of
    // which is laid out.
    unsafe {
        for (t, bytes) in [
            (core.numtypes[NumType::U8 as usize], 1),
            (core.i32_, 4),
            (core.void_, 0),
            (core.rational, 16),
            (core.type_, 8),
            (core.dyad_, 8),
            (core.string_, 8),
            (core.scope, 8),
            (core.fn_type, 8),
            (core.square_brackets, 8),
            (core.relation, 8),
            (core.eq, 0),
            (core.if_, 0),
            (pt, 16),
        ] {
            assert_eq!(meta::size_bytes_of(t), bytes, "{t:p}");
        }
        meta::keep_size_bytes(pt, 24);
        assert_eq!(meta::size_bytes_of(pt), 24);
        assert_eq!(read::place_layout(&core, pt).map(|(_, width)| width), Some(24));
    }
}

/// Every record starts with the fields identities/type.logos declares first in `type`'s body, each
/// at the byte `meta::TYPE_FIELDS` lays it at: `size_bytes` and `align_bytes` hold the size and the
/// alignment the type keeps, `origin` the type a mint is of, and a type the seed builds in Rust
/// holds no body before the first read of it, where `type`, which identities/type.logos writes in
/// place, holds its own (›A dependency cycle among core identities is broken with native versions
/// first‹ [[R16]]).
#[test]
fn every_record_starts_with_the_fields_type_logos_declares_first() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, _) = place(&mut store, &core, core.i32_, &0i32.to_ne_bytes());
    // SAFETY: `a` is a binding just built into the store.
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();
    let assign =
        Parser::new("a = a + 1", &mut store, &mut trie, &core, scopes).parse_expression().unwrap();
    let at = |name: &str| {
        let k = meta::TYPE_FIELDS.iter().position(|&(n, _)| n == name).expect("a field of type");
        meta::type_field_offset(k)
    };
    // SAFETY: each node is a type node of `core` or a mint `core` made, each carrying a record
    // that starts with those fields.
    unsafe {
        let word = |t: DyadPtr, name: &str| {
            std::ptr::read_unaligned(dyad::head(t).add(at(name)) as *const usize)
        };
        let mint = dyad::ty(assign);
        for t in [core.i32_, core.void_, core.rational, core.type_, core.dyad_, mint] {
            assert_eq!(word(t, "size_bytes") as u64, meta::size_bytes_of(t));
            assert_eq!(word(t, "align_bytes") as u64, meta::align_bytes_of(t));
            assert_eq!(word(t, "origin"), meta::mint_of(t) as usize);
            assert_eq!(word(t, "body") != 0, t == core.type_, "only type.logos wrote a body");
        }
        assert_eq!(word(mint, "origin"), core.assign as usize, "a mint keeps what made it");
    }
}

/// Every type keeps its `align_bytes` beside its `size_bytes`, written where the type is built,
/// and a place of the type is aligned at what the record keeps (›`.size_bytes` is a `u64`, and
/// `.align_bytes` is a field beside it‹ [[R282]]).
#[test]
fn every_type_keeps_its_align_bytes_where_it_is_built() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let pt = {
        let mut p = Parser::new("type (a := u8, b := f64)", &mut store, &mut trie, &core, scopes);
        // SAFETY: the parse gave a node from the store.
        unsafe { core.through(p.parse_expression().unwrap()) }
    };
    // SAFETY: each node is a type node of `core` or the record type just parsed, no value of
    // which is laid out.
    unsafe {
        for (t, align) in [
            (core.numtypes[NumType::U8 as usize], 1),
            (core.i32_, 4),
            (core.bool_, 4),
            (core.void_, 1),
            (core.rational, 8),
            (core.type_, 8),
            (core.dyad_, 8),
            (core.string_, 8),
            (core.scope, 8),
            (core.fn_type, 8),
            (core.square_brackets, 8),
            (core.relation, 8),
            (core.eq, 1),
            (core.if_, 1),
            (pt, 8),
        ] {
            assert_eq!(meta::align_bytes_of(t), align, "{t:p}");
        }
        meta::keep_align_bytes(pt, 16);
        assert_eq!(read::place_align(&core, pt), 16);
    }
}

/// A start file's `type = type ( … )` that declares the fields every record starts with, then
/// `more`.
fn type_written_by(more: &str) -> carried::File {
    let source = format!(
        "logos_v0_1_0 (\ntype = type (\n    body := pub scope,\n    size_bytes := pub u64,\n    \
         origin := pub type,\n    align_bytes := pub u64,\n    \
         translations := pub mut hashmap type -> dyad,\n{more}\n)\n)"
    );
    carried::File::plain("start.logos", source.leak())
}

/// A file the start reads writes the node Rust made for `type` in place: the `type` it holds builds
/// the right side, and `type` then holds that body, its fields and its `static` members, its slots
/// among them, seen through every type built before (›A dependency cycle among core identities is
/// broken with native versions first‹ [[R16]], ›`=` sits beside `:=`, and returns nothing‹
/// [[R277]]). A program may not write it (›Sections, the arche, and effect identities: kernel
/// access is a position, not a mode‹ [[R88]]).
#[test]
fn a_start_file_writes_type_in_place_and_every_type_sees_its_body() {
    let (mut store, mut trie, core) = new_core();
    // SAFETY: `core.type_` carries its record.
    let (parse, assoc) = unsafe { (meta::constructor_of(core.type_), meta::assoc_of(core.type_)) };
    let file = type_written_by(
        "    width := static fn () -> u64 ( 8 ),\n    parse_rank := static pub 82.5,",
    );
    carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap();
    // SAFETY: as above.
    unsafe {
        assert_eq!(meta::parse_rank_of(core.type_), 82.5, "a slot the body declares is written");
        assert_eq!(
            meta::constructor_of(core.type_),
            parse,
            "one it does not keeps the one it held"
        );
        assert_eq!(meta::assoc_of(core.type_), assoc);
    }
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "type.body.dyads.size * 10 + i32:type.body.dyads.size";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    // SAFETY: `root` is the sequence just parsed.
    assert_eq!(unsafe { rt.run(root) }.unwrap(), 77);
    assert_eq!(
        script_parse_err("type = type ( x := pub i32 ), 1"),
        ParseError::NotMutable(Box::new("type".into()))
    );
}

/// The `parse` a start file's `type` body declares is what `type …` runs from then on (›A
/// dependency cycle among core identities is broken with native versions first‹ [[R16]]).
#[test]
fn a_start_file_s_type_parse_is_what_type_runs_after_it() {
    let (mut store, mut trie, core) = new_core();
    let file = type_written_by(
        "    parse := static pub fn (tape := parsing_tape) -> void! ( tape[0] = tape[1], \
         tape.is_constructed[0] = true, tape.remove(1) ),",
    );
    carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap();
    // SAFETY: `core.type_` carries its record.
    let parse = unsafe { meta::constructor_of(core.type_) };
    // SAFETY: the slot holds a node from the store.
    assert_eq!(
        unsafe { mint::origin(dyad::ty(parse)) },
        core.fn_type,
        "the body's `parse` is `type`'s"
    );
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new("(type f64) == f64", &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    // SAFETY: `root` is the sequence just parsed.
    assert_eq!(unsafe { rt.run(root) }.unwrap(), 1);
}

/// Once a start file writes `type` in place, its `parse` stamps each new type over the body it is
/// handed, as identities/type.logos does: the type's values are made and read at the bytes the
/// parse writes into the body's lines, and the size it works out is kept as written (›A dependency
/// cycle among core identities is broken with native versions first‹ [[R16]], ›Plain data and
/// hand-written types are one identity, `type`‹ [[R209]]).
#[test]
fn a_start_file_s_type_parse_lays_out_the_types_it_builds() {
    let (mut store, mut trie, core) = new_core();
    let file = type_written_by(
        "    parse_rank := static pub f64 fn.parse_rank,\n    associativity := static pub right,\n    \
         parse := static pub fn (tape := parsing_tape) -> void! (\n        \
         if tape[1]:type == scope (\n            tape[0].type = type,\n            \
         n := mut u64 tape[1].dyads.size,\n            \
         for k in 0..tape[1].dyads.size (\n                \
         f := dyad tape[1].dyads[k],\n                \
         tape[1].dyads[k].rhs = offset (k * 32) f.rhs\n            ),\n            \
         tape[0].body = tape[1],\n            tape[0].size_bytes = n * 4,\n            \
         tape[0].align_bytes = 4\n        ),\n        \
         tape.is_constructed[0] = true,\n        tape.remove(1)\n    ),",
    );
    carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap();
    let mut run = |src: &str| {
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
        let root = p.parse_sequence()?;
        let mut rt = p.into_runtime();
        // SAFETY: `root` is the sequence just parsed.
        unsafe { rt.run(root) }.map_err(ParseError::Run)
    };
    let pair = "pt := type ( a := pub i32, b := pub u8 )";
    assert_eq!(run(&format!("{pair}, pt.size_bytes")), Ok(8));
    assert_eq!(run(&format!("{pair}, v := pt (7, 2), v.a")), Ok(7));
    assert_eq!(run(&format!("{pair}, v := pt (7, 2), v.b")), Ok(2));
    let triple = "t := type ( a := pub i32, b := pub u8, c := pub u8 )";
    assert_eq!(run(&format!("{triple}, t.size_bytes")), Ok(12));
    assert_eq!(run(&format!("{triple}, v := t (7, 2, 3), v.c")), Ok(3));
    let refused = run("t := type ( a := pub i32, b := pub i64 ), 0").unwrap_err();
    let message = crate::report::parse_message(&refused);
    assert!(
        message.contains("writes 8 into `size_bytes`, where a place of it needs at least 12"),
        "{message}"
    );
}

/// A line of a start file's `type` parse that waits for the run is parsed then as the pass would
/// parse it where it is written, so a bare `type` in it names what `type` was there and never
/// wakes the parse the line stands in (›A type known only when the program runs still works; what
/// needs it is parsed when its line runs‹ [[R377]]).
#[test]
fn a_held_line_of_a_start_file_s_type_parse_does_not_wake_that_parse() {
    let message = on_work_stack(|| {
        let (mut store, mut trie, core) = new_core();
        let file = type_written_by(
            "    parse_rank := static pub f64 fn.parse_rank,\n    associativity := static pub right,\n    \
             parse := static pub fn (tape := parsing_tape) -> void! (\n        \
             if tape[1]:type == scope (\n            a := mut u64 1,\n            \
             if tape[1].dyads[0].rhs:type == i32 ( a = 2 ),\n        \
             ) else if tape[1]:type == type (\n            tape[0] = dyad type tape[1]\n        ),\n        \
             tape.is_constructed[0] = true,\n        tape.remove(1)\n    ),",
        );
        carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let src = "pt := type ( a := pub i32, b := pub u8 ), pt.size_bytes";
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
        let refused = p.parse_sequence().unwrap_err();
        crate::report::parse_message(&refused)
    });
    assert!(message.contains("`pt` is read before it is written"), "{message}");
}

/// `type` named in a line of a start file's `type` parse that waits for the run is `type` as it
/// stands where the line is written, never the parse the line stands in, which the start writes
/// into `type` after the line is held (›A type known only when the program runs still works; what
/// needs it is parsed when its line runs‹ [[R377]], ›`=` sits beside `:=`, and returns nothing‹
/// [[R277]]).
#[test]
fn a_held_line_of_a_start_file_s_type_parse_reads_type_as_it_stood_there() {
    let gives = |arm: &'static str| {
        on_work_stack(move || {
            let (mut store, mut trie, core) = new_core();
            let source = type_written_by(
                "    parse_rank := static pub f64 fn.parse_rank,\n    \
                 associativity := static pub right,\n    \
                 parse := static pub fn (tape := parsing_tape) -> void! (\n        \
                 if tape[1]:type == scope (\n            ARM\n        \
                 ) else if tape[1]:type == type (\n            tape[0] = u8\n        ),\n        \
                 tape.is_constructed[0] = true,\n        tape.remove(1)\n    ),",
            )
            .source
            .replace("ARM", arm);
            let file = carried::File::plain("start.logos", source.leak());
            carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap();
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            let src = "(type ( a := pub i64 )) == i64";
            let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
            let root = p.parse_sequence().map_err(|e| crate::report::parse_message(&e))?;
            let mut rt = p.into_runtime();
            // SAFETY: `root` is the sequence just parsed.
            unsafe { rt.run(root) }.map_err(|e| crate::report::run_message(&e))
        })
    };
    let pass = "found := type i64,\n            tape[0] = found";
    assert_eq!(gives(pass), Ok(1), "parsed in the pass");
    let tape = "found := type tape[1].dyads[0].rhs:type,\n            tape[0] = found";
    assert_eq!(gives(tape), Ok(1), "a tape node, parsed when its line runs");
    let kept = "key := u64 0,\n            found := type type_mint.kept(key),\n            \
                tape[0] = i64";
    assert_eq!(gives(kept), Ok(1), "a call over a local, parsed in the pass");
}

/// The start reads a file an `import` reaches where the import stands, before the rest of its
/// reader, whatever their order in the list, and once (›Importing is dropping the text there,
/// wrapped in its own scope‹ [[R306]]).
#[test]
fn the_start_reads_the_file_an_import_reaches_first_and_once() {
    let reader = carried::File::plain(
        "reader.logos",
        "import file «./reached.logos»,\ndoubled := pub i32 (answer * 2),",
    );
    let reached = carried::File::plain("reached.logos", "answer := pub i32 21,");
    let gives = after_start_files(vec![reader, reached], &["doubled + answer"]);
    assert_eq!(gives, Ok(vec![Ok(63)]));
}

/// Files the start reads whose imports close a cycle stop the start, the report naming both
/// (›Importing is dropping the text there, wrapped in its own scope‹ [[R306]]).
#[test]
fn files_the_start_reads_that_import_each_other_stop_it_naming_both() {
    let a = carried::File::plain("a.logos", "import file «./b.logos»,\nx := pub i32 1,");
    let b = carried::File::plain("b.logos", "import file «./a.logos»,\ny := pub i32 2,");
    let (mut store, mut trie, core) = new_core();
    let report = carried::read_after_start(&mut store, &mut trie, &core, &[a, b]).unwrap_err();
    let (outer, inner) = report.split_once("\nb.logos:1:").unwrap_or_else(|| panic!("{report}"));
    assert!(outer.starts_with("a.logos:1:"), "{report}");
    assert!(outer.contains("error: reading `./b.logos` as Logos failed:"), "{report}");
    assert!(inner.contains("error: reading `./a.logos` as Logos here closes a cycle"), "{report}");
}

/// A file the start reads that mints a type before identities/type_mint.logos is read stops the
/// start, the report naming the file and the import it lacks, whether the mint is a function's
/// type or a `type ( … )` body; with that import it reads (›Importing is dropping the text there,
/// wrapped in its own scope‹ [[R306]]).
#[test]
fn a_file_the_start_reads_that_mints_before_type_mint_stops_it_naming_the_import() {
    let read = |source: &'static str| {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::before_carried(&mut store, &mut trie);
        let file = carried::File::plain("identities/mints.logos", source);
        carried::read_first(&mut store, &mut trie, &core, &file)
    };
    let lacks =
        "before identities/type_mint.logos is read, and `type_mint` keeps every mint: import \
                 it at the top of this file, `import file «./type_mint.logos»,`";
    for (mints, at) in [
        ("f := fn () -> i32! ( 1 ),", "1:20"),
        ("t := type (\n    a := i32\n),\nu := type (a := i32, b := f64),", "1:11"),
    ] {
        let report = read(mints).unwrap_err();
        assert!(report.starts_with(&format!("identities/mints.logos:{at}:")), "{mints}: {report}");
        assert!(report.contains(lacks), "{mints}: {report}");
        assert_eq!(read(format!("import file «./type_mint.logos»,\n{mints}").leak()), Ok(()));
    }
}

/// A mistake in identities/array.logos that makes it raise where error.logos builds its own list, so
/// before error.logos can make an error value, stops the start with the raise's category and
/// message (›Target: errors are values (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]).
#[test]
fn an_array_logos_that_raises_on_the_list_of_error_logos_stops_the_start_with_the_raise() {
    let fits = "if not (tape[2].dyads[i]:gives ⊆ t)";
    let element = "error.element_type: an element does not fit the element type";
    let list = "error.not_a_list: the list is written in square brackets, `array i32 [1, 2]`, not \
                `array i32 (1, 2)`";
    for (edit, raised) in [
        ((fits, ""), element),
        ((fits, "if (tape[2].dyads[i]:gives ⊆ t)"), element),
        (("if (tape[2]:type == scope)", "if (tape[2]:type != scope)"), list),
    ] {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::before_carried(&mut store, &mut trie);
        let file = carried_with("identities/array.logos", &[edit]);
        let report = carried::read_first(&mut store, &mut trie, &core, &file).unwrap_err();
        let failed = "error: this identity's constructor failed while parsing: ";
        assert!(report.starts_with("identities/error.logos:"), "{edit:?}: {report}");
        assert!(report.contains(&format!("{failed}{raised}\n")), "{edit:?}: {report}");
    }
}

/// Before error.logos is read nothing can hold an error value, so a raise in a function that gives
/// `T!` stops the run with its category and message, interpreted and compiled, and what the seed
/// itself would give as an error value stops it too (›Target: errors are values (`T!`), handled by
/// `if`, passed on by `try`…‹ [[R140]]).
#[test]
fn an_error_made_before_error_logos_is_read_stops_the_run_on_both_tiers() {
    let odd = "error.odd := «odd»,\nf := fn (n := i32) -> i32! ( error.odd «{n} is odd» ),\n";
    let nan = "zero := f64 0.0,\nf := fn (x := f64) -> i32! ( i32 lossy x ),\n";
    let raised = "error.odd: 1 is odd";
    let no_whole = crate::report::run_message(&RunError::NoWholeNumber);
    let refused = crate::report::run_message(&RunError::OutOfMemory);
    let unread =
        format!("{LEXER},\nbyte := mut u32 0,\nlex_next(text_number(«5mango»), &byte, here.scope)");
    for (source, compiled, want) in [
        (format!("{odd}x := try f(1)"), Some(format!("{odd}f.compile(),\nx := try f(1)")), raised),
        (
            format!("{nan}x := try f(zero / zero)"),
            Some(format!("{nan}f.compile(),\nx := try f(zero / zero)")),
            &no_whole,
        ),
        ("r := alloc 100000000000000000 of i64 0".into(), None, &refused),
        (unread, None, "1:1: unknown name `5mango`"),
    ] {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::before_carried(&mut store, &mut trie);
        let source = format!("import file «./type_mint.logos»,\n{source}").leak();
        let file = carried::File::plain("identities/raises.logos", source);
        let report = carried::read_first(&mut store, &mut trie, &core, &file).unwrap_err();
        assert!(report.starts_with("identities/raises.logos:"), "{source}: {report}");
        assert!(report.contains(want), "{source}: {report}");
        // The start compiles nothing, so the compiled tier runs over the core it left.
        assert!(core.error.get().one_hop.is_null(), "error.logos is not read");
        let Some(compiled) = compiled else { continue };
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the open scope is the root, a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
        let mut p =
            Parser::new(&compiled, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        let gives = p.read_lines(crate::parse::LinesEnd::TextEnd).and_then(|_| p.finish());
        let stopped = crate::report::parse_message(&gives.unwrap_err());
        assert!(stopped.contains(want), "{compiled}: {stopped}");
    }
}

/// The start stops with an error at the `=` when the fields `type = type ( … )` declares first
/// are not those every record starts with, at their bytes (›A dependency cycle among core
/// identities is broken with native versions first‹ [[R16]]), where a body written into any other
/// type Rust laid out declares a field or a `run`, and where the name is no such type's.
#[test]
fn a_start_file_s_type_whose_fields_differ_from_the_record_stops_the_start() {
    let swapped =
        "logos_v0_1_0 ( type = type (\n    size_bytes := pub u64,\n    body := pub scope,\n    \
                   origin := pub type,\n    align_bytes := pub u64\n) )";
    let short = "logos_v0_1_0 ( type = type ( body := pub scope ) )";
    for (source, want) in [
        (
            swapped,
            "start.logos:1:16: error: field 1 of this `type` is `size_bytes`, at byte 0, 8 bytes, \
             where every type's record keeps `body`, at byte 0, 8 bytes",
        ),
        (
            short,
            "start.logos:1:16: error: field 2 of this `type` is nothing, where every type's record \
             keeps `size_bytes`, at byte 8, 8 bytes",
        ),
        (
            "logos_v0_1_0 ( i32 = type ( x := pub i32 ) )",
            "this body is written into a type whose values Rust lays out and runs, so it declares \
             no `x`",
        ),
        (
            "logos_v0_1_0 ( i32 = type ( run := static fn () -> void ( ) ) )",
            "this body is written into a type whose values Rust lays out and runs, so it declares \
             no `run`",
        ),
        ("logos_v0_1_0 ( type = i32 )", "takes a type body, `type = type ( … )`"),
        (
            "logos_v0_1_0 ( true = type ( x := pub i32 ) )",
            "a file the start reads writes in place only a type Rust laid out, and `true` is none",
        ),
    ] {
        let (mut store, mut trie, core) = new_core();
        let file = carried::File::plain("start.logos", source);
        let report = carried::read_after_start(&mut store, &mut trie, &core, &[file]).unwrap_err();
        assert!(report.contains(want), "{source}: {report}");
    }
}

/// What a file the start reads writes `pub` inside `logos_v0_1_0 ( … )` is the version's: every
/// bracket of every file continues the one scope a program reads bare or through the version, a
/// name without `pub` stays its bracket's, and `=` writes a name Rust made there and nowhere else
/// in the file (›A version of Logos is a type, `logos_v0_1_0`: the core files write its fields
/// inside `logos_v0_1_0 ( … )` …‹ [[R408]]).
#[test]
fn every_bracket_of_the_version_continues_its_one_scope() {
    let one = "top := i32 1,\n\
               error.lost := «a test raises it»,\n\
               logos_v0_1_0 (\n    \
                   hidden := i32 2,\n    \
                   error.found := «a test raises it»,\n    \
                   first := pub i32 (top + hidden),\n    \
                   raises := pub fn (n := i32) -> i32! (\n        \
                       if n == 0 error.lost «lost it»,\n        \
                       if n == 1 error.found «found it»,\n        \
                       n\n    \
                   )\n\
               ),\n\
               between := pub i32 (first + 1),\n\
               logos_v0_1_0 ( second := pub i32 (first + between) ),\n\
               logos_v0_1_0 ( )";
    let two = "import file «./one.logos»,\nlogos_v0_1_0 ( third := pub i32 (second * 2) )";
    let files =
        || vec![carried::File::plain("one.logos", one), carried::File::plain("two.logos", two)];
    let unknown = |name: &str| Err(format!("unknown name `{name}`"));
    let gives = after_start_files(
        files(),
        &[
            "first * 1000 + between * 100 + second * 10 + third",
            "logos_v0_1_0.first * 100 + logos_v0_1_0.second * 10 + logos_v0_1_0.between",
            "f := fn () -> i32 ( logos_v0_1_0.second * 10 + third ), f.compile(), f()",
            "g := fn (n := i32) -> i32 ( r := raises(n), if r holds err ( 9 ) else ( r.value ) ), \
             g.compile(), g(0) * 100 + g(1) * 10 + g(5)",
            "hidden",
            "top",
        ],
    );
    let want = vec![Ok(3484), Ok(374), Ok(84), Ok(995), unknown("hidden"), unknown("top")];
    assert_eq!(gives, Ok(want));
}

/// What a line of the version's bracket makes ends with that line, and what its names hold lives as
/// long as the run, as at its file's own top level (›Importing is dropping the text there, wrapped
/// in its own scope‹ [[R306]]).
#[test]
fn a_line_of_the_versions_bracket_ends_what_it_made_and_keeps_what_its_name_holds() {
    let start = "frees := mut i32 0,\n\
                 bag := type (\n    \
                     v := pub i32,\n    \
                     free := static pub fn () -> void ( frees = frees + 1 )\n\
                 ),\n\
                 logos_v0_1_0 (\n    \
                     ended := pub fn () -> i32 ( frees ),\n    \
                     four := pub i32 bag(4).v,\n    \
                     by_then := pub i32 frees,\n    \
                     kept := pub bag(5),\n    \
                     three := pub i32 bag(3).v\n\
                 )";
    let gives = after_start_file(
        carried::File::plain("start.logos", start),
        &[
            "four * 1000 + three * 100 + by_then * 10 + ended()",
            "kept.v * 10 + ended()",
            "f := fn () -> i32 ( logos_v0_1_0.kept.v * 10 + ended() ), f.compile(), f()",
        ],
    );
    assert_eq!(gives, Ok(vec![Ok(4312), Ok(52), Ok(52)]));
}

/// Inside the version's bracket `=` changes a name that was there before and `:=` declares one
/// that was not; two files declare no name twice, and the bracket is a line of its file's own top
/// level (›A version of Logos is a type, `logos_v0_1_0`: the core files write its fields inside
/// `logos_v0_1_0 ( … )` …‹ [[R408]], ›`=` sits beside `:=`, and returns nothing‹ [[R277]]).
#[test]
fn a_bracket_of_the_version_that_writes_no_field_of_it_stops_the_start() {
    let closed = "`logos_v0_1_0` is built and closed: only the core files the start reads write \
                  its names, each in lines of its own top level";
    let cases = [
        (
            "logos_v0_1_0 ( bool := pub type ( x := pub i32 ) )",
            "identities/after_start.logos:1:1: error: `bool` is already declared in this scope",
        ),
        (
            "logos_v0_1_0 ( type := pub type ( x := pub i32 ) )",
            "identities/after_start.logos:1:28: error: `type` is used inside its own declaration",
        ),
        (
            "logos_v0_1_0 ( x := pub i32 5, x ), y := i32 6",
            "identities/after_start.logos:1:39: error: this line never runs",
        ),
        (
            "logos_v0_1_0 ( fresh = pub type ( x := pub i32 ) )",
            "identities/after_start.logos:1:16: error: unknown name `fresh`",
        ),
        ("type = pub type ( x := pub i32 )", "`type` is not `mut`"),
        ("f := fn () -> void ( logos_v0_1_0 ( x := pub i32 5 ) )", closed),
        ("( logos_v0_1_0 ( x := pub i32 5 ) )", closed),
        ("logos_v0_1_0 ( logos_v0_1_0 ( x := pub i32 5 ) )", closed),
        ("y := logos_v0_1_0 ( x := pub i32 5 )", closed),
        ("logos_v0_1_0 ( x := pub i32 5", "this bracket is never closed"),
        (
            "error.lost := «a test raises it», \
             raises := fn (n := i32) -> i32! ( if n == 0 error.lost «lost it», n ), \
             logos_v0_1_0 ( r := raises(1) )",
            "`r` holds a value or an error, a `T!`, and nothing reads it",
        ),
    ];
    let reports = cases.map(|(source, want)| {
        let (mut store, mut trie, core) = new_core();
        let report = carried::read_text_after_start(&mut store, &mut trie, &core, source);
        (source, want, report)
    });
    let wrong: Vec<_> = reports
        .iter()
        .filter(|(_, want, report)| !report.as_ref().is_err_and(|r| r.contains(want)))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    let file = |path, source| carried::File::plain(path, source);
    let files = [
        file("one.logos", "logos_v0_1_0 ( same := pub i32 1 )"),
        file("two.logos", "logos_v0_1_0 ( same := pub i32 2 )"),
    ];
    let (mut store, mut trie, core) = new_core();
    let report = carried::read_after_start(&mut store, &mut trie, &core, &files).unwrap_err();
    assert!(report.starts_with("two.logos:1:1: error: "), "{report}");
    assert!(report.contains("`same`"), "{report}");
}

/// `fn` is the type identities/fn.logos writes into the node Rust made for it, its `parse` a Logos
/// function (›A dependency cycle among core identities is broken with native versions first‹ [[R16]],
/// ›An identity whose work is still done in Rust is written in Logos and calls Rust over the C ABI‹
/// [[R410]]).
#[test]
fn fn_is_the_type_fn_logos_writes() {
    let (_store, _trie, core) = new_core();
    // SAFETY: `core.fn_type` carries its record.
    unsafe {
        assert!(meta::is_function(meta::constructor_of(core.fn_type)));
        assert_eq!(meta::parse_rank_of(core.fn_type), 82.0);
        assert_eq!(meta::assoc_of(core.fn_type), crate::parse::Assoc::Right);
    }
}

/// A signature alone, a function and a member, each built by identities/fn.logos, run alike at the
/// top and on both tiers (›`fn` is not a primitive: `fn (…) -> T` is a function's type, and its body
/// the value‹ [[R199]]).
#[test]
fn what_fn_logos_builds_runs_alike_at_the_top_and_on_both_tiers() {
    let given = |condition: &str| format!("if {condition} ( i64 1 ) else ( i64 0 )");
    let two = |f: &str, h: &str| format!("f := fn {f}, h := fn {h}, {}", given("f:type == h:type"));
    for (body, value) in [
        (given("fn.parse_rank == 82.0"), 1),
        ("f := fn (x := i32) -> i32 ( x * 2 ), i64 f(3)".into(), 6),
        (
            "f := fn (n := i64) -> i64 ( if n < 2 ( i64 1 ) else ( n * f(n - 1) ) ), f(10)".into(),
            3_628_800,
        ),
        (
            "f := fn (g := fn (x := i32) -> i32, n := i32) -> i32 ( g(n) ), \
             i64 f(fn (x := i32) -> i32 ( x * 3 ), 4)"
                .into(),
            12,
        ),
        (
            "f := fn (x := i32) -> i32 ( g := fn (y := i32) -> i32 ( y + 1 ), g(x) * 2 ), i64 f(3)"
                .into(),
            8,
        ),
        (two("(x := i32) -> i32 ( x )", "(x := i32) -> i32 ( x + 1 )"), 1),
        (two("(x := i32) -> i32 ( x )", "(y := i32) -> i32 ( y )"), 0),
        (two("(x := i32) -> i32 ( x )", "(x := mut i32) -> i32 ( x )"), 0),
        (two("(x := @i32) -> void ( )", "(x := @mut i32) -> void ( )"), 0),
        (two("(x := @mut i32) -> void ( )", "(x := @mut i32) -> void ( )"), 1),
        (two("(x := @@i32) -> void ( )", "(x := @@mut i32) -> void ( )"), 0),
        (two("(x := i32) -> i32 ( x )", "(x := i32) -> i64 ( i64 x )"), 0),
    ] {
        assert_eq!(over_start_file("", &body), vec![Ok(value); 3], "{body}");
    }
    let gives = after_start(&[
        "v := { x := 4, f := pub fn (n := i32) -> i32 ( x + n ) }, i64 v.f(2)",
        "v := { x := 4, f := pub fn (n := i32) -> i32 ( x + n ) }, v.f.compile(), i64 v.f(2)",
        "t := type ( x := pub i32, f := static pub fn (n := i32) -> i32 ( n * 3 ) ), i64 t.f(2)",
    ]);
    assert_eq!(gives, vec![Ok(6); 3]);
}

/// The signature of a function Rust's `fn` built, before identities/fn.logos was read, or `extern`
/// builds, is the one `fn` gives for the same parameters and output from then on (›A dependency
/// cycle among core identities is broken with native versions first‹ [[R16]]).
#[test]
fn a_signature_rust_built_is_the_one_fn_logos_gives() {
    let same = "h := i64 0, if type_mint.step:type == (fn (at := u64, argument := type) -> u64) \
                ( i64 1 ) else ( h )";
    let other = "h := i64 0, if type_mint.step:type == (fn (at := u64, other := type) -> u64) \
                 ( i64 1 ) else ( h )";
    assert_eq!(after_start(&[same, other]), [Ok(1), Ok(0)]);
    for [read, written] in [["@i32", "@mut i32"], ["@@i32", "@@mut i32"], ["i32", "mut i32"]] {
        let takes = |ty: &str| format!("fn (to := {ty}, value := i32) -> void");
        let defs = format!(
            "reads := pub extern «logos_test_fill» {},\n\
             writes := pub extern «logos_test_fill» {}",
            takes(read),
            takes(written)
        );
        let is = |name: &str, ty: &str| {
            format!("(if {name}:type == ({}) ( i64 1 ) else ( i64 0 ))", takes(ty))
        };
        let own = format!("{} * 1000 + {} * 100", is("reads", read), is("writes", written));
        let other = format!("{} * 10 + {}", is("reads", written), is("writes", read));
        let body = format!("{own} + {other}");
        assert_eq!(over_start_file(&defs, &body), vec![Ok(1100); 3], "{body}");
    }
}

/// The Rust steps of `fn`'s parse run in their order, on the tape their parse was handed: a
/// signature and a body are read only over the parameters standing on it.
#[test]
fn the_rust_steps_of_fn_s_parse_refuse_any_other_order() {
    let defs = |parse: &str| {
        let source = format!(
            "steps := pub type (\n    \
             head := static extern «logos_fn_head» fn (tape := @parsing_tape) -> bool,\n    \
             signature := static extern «logos_fn_signature» fn (tape := @parsing_tape) -> type,\n    \
             with_body := static extern «logos_fn_body» fn (tape := @parsing_tape, \
             signature := type) -> bool,\n    \
             parse_rank := static pub f64 82.0,\n    \
             associativity := static pub right,\n    \
             parse := static pub fn (tape := parsing_tape) -> void! (\n        {parse}\n    )\n)"
        );
        carried::File::plain("start.logos", source.leak())
    };
    let off = "`fn` reads its parameters, then its body, only on the tape its running parse was \
               handed";
    for parse in [
        "tape[0] = signature(&tape)",
        "tape.is_constructed[0] = with_body(&tape, i32)",
        "if head(&tape) ( tape.remove(1), tape[0] = signature(&tape) )",
    ] {
        let gives = after_start_file(defs(parse), &["f := steps (x := i32) -> i32 ( x ), 1"]);
        let [Err(message)] = &gives.expect("the file reads")[..] else { panic!("{parse}") };
        assert!(message.contains(off), "{parse}: {message}");
    }
}

/// identities/type.logos, read as the start reads a file, writes `type` in place, whose body holds
/// its five fields and then its four slots, the `static` ones (›A type keeps its fields in its
/// `body`, the scope it was written with, in written order, and no list beside it …‹ [[R392]]).
#[test]
fn type_logos_read_as_a_start_file_gives_type_the_body_it_writes() {
    let src = "n := mut u64 0,\n\
               for k in 0..type.body.dyads.size (\n    \
               line := dyad type.body.dyads[k],\n    \
               if not (line.rhs is static) ( n = n * 10 + k + 1 )\n),\n\
               n * 100 + type.body.dyads.size * 10 + i32:type.body.dyads.size";
    assert_eq!(after_start(&[src]), vec![Ok(1234599)]);
}

/// The lines of a type's body that are no `static` one are the fields its record keeps, in order,
/// and each line's `offset` says, in bits, the byte its field is laid at: for every type the start
/// builds and one of each kind a program builds, each known here by its fields' names. A `{ … }`'s
/// lines say no byte yet, and a function's parameters have no body (›A type keeps its fields in its
/// `body`, the scope it was written with, in written order, and no list beside it …‹ [[R392]]).
#[test]
fn every_type_s_lines_are_the_fields_its_record_keeps() {
    let src = "t := type ( x := pub i32 ?, n := static pub i32 5, y := pub f64 ? ),\n\
               u := type union ( i := i32, f := f64 ),\n\
               o := type vec t,\n\
               a := type array u,\n\
               r := type i32!,\n\
               b := { p := u8 3, q := u64 4 },\n\
               f := fn ( p := u8, q := u64 ) -> t! ( t ( 1, 2.0 ) ),\n\
               t.size_bytes";
    let [agree, braces, parameters] = on_work_stack(move || {
        let (mut store, mut trie, core) = new_core();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the open scope is the root, a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        p.read_lines(crate::parse::LinesEnd::TextEnd).expect("the program reads");
        p.finish().expect("the program runs");
        drop(p);
        let [mut agree, mut braces, mut parameters] = [(); 3].map(|()| Vec::new());
        for ty in store.iter() {
            // SAFETY: `ty` is a dyad of the store, and what hangs off a built type is too.
            unsafe {
                if dyad::ty(ty) != core.type_ || !meta::is_record_type(ty) || !meta::built(ty) {
                    continue;
                }
                let holes = array::items(meta::record_fields_of(ty));
                let bindings = array::items(meta::record_field_bindings_of(ty));
                let names: Vec<String> = bindings.iter().map(|&b| Binding::spelling(b)).collect();
                let shown = names.join(" ");
                let body = meta::body_of(ty);
                if body.is_null() {
                    parameters.push(shown);
                    continue;
                }
                let lines = scope::exprs_of(body).unwrap_or_default().iter().copied();
                let fields: Vec<DyadPtr> = lines
                    .filter(|&line| dyad::ty(line) == core.declare_)
                    .filter(|&line| !gate::name_has(&core, declare::binding_of(line), core.static_))
                    .collect();
                assert_eq!(fields.len(), bindings.len(), "{shown}");
                assert_eq!(holes.len(), bindings.len(), "{shown}");
                let mut unsaid = 0;
                for ((&line, &binding), &hole) in fields.iter().zip(bindings).zip(holes) {
                    let name = Binding::spelling(binding);
                    assert_eq!(Binding::spelling(declare::binding_of(line)), name, "{shown}");
                    assert_eq!(Binding::read(binding).dyad, hole, "{shown}: {name}");
                    let rhs = declare::rhs_of(line);
                    let given = if gate::is_value(rhs) { dyad::ty(rhs) } else { rhs };
                    let Some(start) = gate::start_of(&core, given) else {
                        unsaid += 1;
                        continue;
                    };
                    assert_eq!(
                        start.byte(),
                        Binding::read(binding).offset as u64,
                        "{shown}: {name}"
                    );
                }
                assert!(unsaid == 0 || unsaid == fields.len(), "{shown}");
                if unsaid == 0 { &mut agree } else { &mut braces }.push(shown);
            }
        }
        [agree, braces, parameters]
    });
    // A type body, a union, a `T!`, a `vec`, an `array`, then four the start makes by itself.
    for fields in [
        "x y",
        "tag i f",
        "tag value err",
        "ptr size capacity",
        "ptr size",
        "body size_bytes origin align_bytes translations",
        "cells",
        "dyad scope start end name lex_rank frame offset",
    ] {
        assert!(agree.iter().any(|seen| seen == fields), "{fields}: {agree:?}");
    }
    assert_eq!(braces, ["p q"]);
    assert!(parameters.iter().any(|seen| seen == "p q"), "{parameters:?}");
}

/// A type the seed builds reads its slots as `static` members of its body, each read the same
/// whichever of a slot and the body is read first, on both tiers, and through a type known
/// only when a line runs, one the seed mints then among them (›Every type declares its own slots as
/// `static` fields; `type`'s parse checks the mandatory ones‹ [[R219]]). A type a definition gave
/// its body reads them alike, and keeps that body as written.
#[test]
fn a_seed_type_reads_its_slots_alike_whichever_is_read_first() {
    let programs = [
        "bool.parse_rank == 82",
        "s := bool.body.dyads.size, bool.parse_rank == 82",
        "bool.body.dyads.size",
        "r := bool.parse_rank, bool.body.dyads.size",
        "f := fn () -> bool ( bool.parse_rank == 82 ), g := fn () -> u64 ( bool.body.dyads.size ), \
         f.compile(), g.compile(), g()",
        "g := fn () -> u64 ( bool.body.dyads.size ), f := fn () -> bool ( bool.parse_rank == 82 ), \
         g.compile(), f.compile(), f()",
        "bool.body.dyads[0].rhs == bool.parse_rank",
        "bool.body.dyads[1].rhs == bool.associativity",
        "i32.body.dyads.size",
        "+.parse_rank == 60",
        "f := fn (t := type ?) -> u64 ( t.body.dyads.size ), f(i32)",
        "f := fn (t := type ?) -> u64 ( (@t).body.dyads.size ), f(u8)",
        "t := type ( x := pub i32 ), s := t.body.dyads.size, t.parse_rank == 91",
        "t := type ( x := pub i32 ), r := t.parse_rank, t.body.dyads.size",
    ];
    let gives = [
        Ok(1),
        Ok(1),
        Ok(3),
        Ok(3),
        Ok(3),
        Ok(1),
        Ok(1),
        Ok(1),
        Ok(3),
        Ok(1),
        Ok(3),
        Ok(3),
        Ok(1),
        Ok(1),
    ];
    assert_eq!(after_start(&programs), gives.to_vec());
    let read_first = after_start(&[
        "m := type ( lhs := pub i32, output_type := static pub type f64, \
         run := static pub fn () -> output_type ( parse_rank ) ), \
         q := type ( parse_rank := static pub 60, parse := static pub fn (tape := parsing_tape) \
         -> void! ( tape[0].type = m, tape[0].lhs = tape[1], tape.is_constructed[0] = true, \
         tape.remove(1) ) ), r := m.parse_rank, x := i32 3, q x",
        "m := type ( lhs := pub i32, output_type := static pub type f64, \
         run := static pub fn () -> output_type ( parse_rank ) ), \
         q := type ( parse_rank := static pub 60, parse := static pub fn (tape := parsing_tape) \
         -> void! ( tape[0].type = m, tape[0].lhs = tape[1], tape.is_constructed[0] = true, \
         tape.remove(1) ) ), x := i32 3, q x",
    ]);
    let not_in_scope = "`parse_rank` is not in scope here";
    assert!(read_first[0].as_ref().is_err_and(|e| e.contains(not_in_scope)), "{read_first:?}");
    assert_eq!(read_first[0], read_first[1]);
}

/// identities/type.logos, read as the start reads a file, raises from its `parse` the categories
/// it declares at its top, in their own words, and passes a type written after `type` through
/// (›Error values are in v0.1.0; an error names a category, which is a scoped name‹ [[R143]]).
#[test]
fn type_logos_read_as_a_start_file_raises_its_own_categories() {
    let programs = ["t := type i32, t == i32", "t := type 5, 0", "t := type i32 5, 0"];
    let gives = after_start(&programs);
    assert_eq!(gives[0], Ok(1));
    for given in &gives[1..] {
        let refused = given.as_ref().unwrap_err();
        let message =
            "error.not_type: what follows `type` is neither a type nor a body in brackets";
        assert!(refused.ends_with(message), "{refused}");
    }
}

/// identities/type.logos, read as the start reads a file, leaves `type` standing alone where the
/// word to its right is not built yet, an operator: `type == i32` compares `type` itself, and
/// identities/array.logos's mint, whose `type` stands before `and`, builds its arrays (›Every
/// identity has a `parse_rank`, and `(` works in two steps‹ [[R259]]).
#[test]
fn type_logos_stands_alone_where_its_right_side_is_not_built() {
    let programs = [
        "type == i32",
        "x := i32 5, x:type:type == type",
        "a := array i32 [1, 2, 3], a[1]",
        "f := fn () -> bool ( type == i32 ), f.compile(), f()",
        "f := fn () -> bool ( x := i32 5, x:type:type == type ), f.compile(), f()",
        "f := fn () -> i32 ( a := array i32 [1, 2, 3], a[1] ), f.compile(), f()",
    ];
    let gives = [Ok(0), Ok(1), Ok(2), Ok(0), Ok(1), Ok(2)];
    assert_eq!(after_start(&programs), gives.to_vec());
}

/// identities/type.logos, read as the start reads a file, stands alone before a `[ … ]`, a list
/// that is never its own, so the word to its left takes `type` and then the list: a type written
/// in Logos that counts it, and identities/array.logos's `array`, whose element type `type` is; a
/// list that no word takes is refused as one after `i32` is (›Every identity has a `parse_rank`,
/// and `(` works in two steps‹ [[R259]]).
#[test]
fn type_logos_stands_alone_before_a_list() {
    let count = "count := type ( parse_rank := static i32.parse_rank, \
                 associativity := static right, \
                 parse := static fn (tape := parsing_tape) -> void! ( \
                 tape[0] = u64 tape[2].dyads.size, tape.remove(2), tape.remove(1), \
                 tape.is_constructed[0] = true ) )";
    let array = "import file «identities/array.logos»";
    let programs = [
        format!("{count}, count type [i32, i64]"),
        format!("{count}, f := fn () -> u64 ( count type [i32, i64] ), f.compile(), f()"),
        format!("{array}, a := array type [i32, i64], a[1] == i64"),
        format!(
            "{array}, f := fn () -> bool ( a := array type [i32, i64], a[0] == i32 ), \
             f.compile(), f()"
        ),
        "t := type [i32], 0".into(),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    let gives = after_start(&programs);
    assert_eq!(gives[..4], [Ok(2), Ok(2), Ok(1), Ok(1)], "{gives:?}");
    let refused = gives[4].as_ref().unwrap_err();
    assert!(refused.contains("expected one expression, found more"), "{refused}");
}

/// identities/type.logos, read as the start reads a file, is handed a name with no parse of its own
/// built, as the read of its binding, whether its value is known in the pass or only when its line
/// runs: a parameter, called twice and compiled, a `mut type` local the body writes, and a name over
/// a node's type; a name that holds no type is refused as `type 5` is, and a word already built is
/// taken as it stands (›A `tape[k]` read past the lexed frontier lexes on demand for every
/// constructor‹ [[R231]]).
#[test]
fn type_logos_is_handed_a_name_built_whenever_its_value_is_known() {
    let pick = "f := fn (t := type) -> type ( type t )";
    let size = "f := fn (t := type) -> u64 ( u := type t, u.size_bytes )";
    let programs = [
        format!("{pick}, f(i32) == i32 and f(u8) == u8"),
        format!("{pick}, f(i32) == f(u8)"),
        format!("{pick}, f.compile(), f(i32) == i32 and f(u8) == u8"),
        format!("{size}, f(i32)"),
        format!("{size}, f(f64)"),
        "f := fn () -> u64 ( t := mut type i32, t = f64, u := type t, u.size_bytes ), f()".into(),
        "a := i32 1, u := type a.:start:type, w := type u, w == u".into(),
        "t := type i32, u := type t, u == i32".into(),
        "f := fn () -> type ( type ), f() == type".into(),
        "f := fn (n := i32) -> type ( type n ), f(i32 5), 0".into(),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    let gives = after_start(&programs);
    let built = [Ok(1), Ok(0), Ok(1), Ok(4), Ok(8), Ok(8), Ok(1), Ok(1), Ok(1)];
    assert_eq!(gives[..9], built, "{gives:?}");
    let refused = gives[9].as_ref().unwrap_err();
    assert!(
        refused.contains(
            "error.not_type: what follows `type` is neither a type nor a body in brackets"
        ),
        "{refused}"
    );
}

/// identities/type.logos, read as the start reads a file, takes as an alias what gives a type when
/// it runs, read with `:gives`: a call, an `if`, inside a parse a tape cell, whose type is checked
/// when that parse runs, also compiled, and a language; what gives a number is refused as `type 5`
/// is, and a tape cell that holds no type where a `type` parameter takes it (›`:gives` finds the type a node gives when it runs, on any node; `:type` stays the node's own
/// type‹ [[R387]]).
#[test]
fn type_logos_takes_as_an_alias_what_gives_a_type() {
    let exponent = "r := type ( parse_rank := static pub fn.parse_rank, \
        parse := static pub fn (tape := parsing_tape) -> void! ( \
        e := type if (tape[1]:gives ⊆ i64) (i64) else (tape[1]:gives), \
        tape[0] = dyad type e, tape.remove(1), tape.is_constructed[0] = true ) )";
    let passed = "g := fn (t := type) -> type ( t ), r := type ( \
        parse_rank := static pub fn.parse_rank, \
        parse := static pub fn (tape := parsing_tape) -> void! ( \
        tape[0] = dyad type g(type tape[1]), tape.remove(1), tape.is_constructed[0] = true ) )";
    let programs = [
        "mk := fn () -> type ( i32 ), t := type mk(), t == i32".into(),
        "c := bool true, t := type if c (i64) else (i32), t == i64".into(),
        format!("{exponent}, t := r u8 3, t == i64"),
        format!("{exponent}, t := r f64 0.5, t == f64"),
        format!("{exponent}, f := fn () -> bool ( t := r u8 3, t == i64 ), f.compile(), f()"),
        format!("{passed}, t := r i32, t == i32"),
        "x := type logos, x == logos".into(),
        "n := i32 5, t := type n, 0".into(),
        format!("{passed}, t := r 5, 0"),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    let gives = after_start(&programs);
    assert_eq!(gives[..7], [Ok(1), Ok(1), Ok(1), Ok(1), Ok(1), Ok(1), Ok(1)], "{gives:?}");
    let refused = gives[7].as_ref().unwrap_err();
    assert!(
        refused.contains(
            "error.not_type: what follows `type` is neither a type nor a body in brackets"
        ),
        "{refused}"
    );
    let refused = gives[8].as_ref().unwrap_err();
    assert!(refused.contains("the declared or assigned type must be a type value"), "{refused}");
}

/// identities/type.logos, read as the start reads a file, is handed the bracket after `type` read
/// as `type`'s own body, not as a block (›A `tape[k]` read past the lexed frontier lexes on demand
/// for every constructor‹ [[R231]]): a field is a place in each value, also in a function's body,
/// and a `static` line the type's own member (›A type body describes one level‹ [[R222]]).
#[test]
fn type_logos_is_handed_the_bracket_after_type_read_as_a_type_body() {
    let pair = "t := type ( a := pub i32, b := pub u8 ), v := t (4, 2)";
    let mixed = "t := type ( k := static pub i32 9, a := pub i32 ), v := t (3)";
    let programs = [
        format!("{pair}, v.a"),
        format!("{pair}, v.b"),
        format!("{pair}, t.size_bytes"),
        "f := fn () -> i32 ( t := type ( a := pub i32 ), v := t (4), v.a ), f()".into(),
        format!("{mixed}, t.k"),
        format!("{mixed}, v.a"),
        "t := type ( a := pub i32 ? ), t.a".into(),
        "t := type ( a := ? ), 0".into(),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    let gives = after_start(&programs);
    assert_eq!(gives[..6], [Ok(4), Ok(2), Ok(8), Ok(4), Ok(9), Ok(3)], "{gives:?}");
    for (given, want) in gives[6..].iter().zip([
        "`a` is a place in each node, not stored with the type: read it through a node",
        "a field needs a type",
    ]) {
        assert!(given.as_ref().is_err_and(|e| e.contains(want)), "{given:?}");
    }
}

/// Under type.logos, a `type ( … )` in a body that runs later is built again at each reach, so its
/// writable `static` runs three times over three loop reaches (›A `type (…)` inside a body is built
/// again only where its key is new‹ [[R297]]), and `type ?` is the valueless `type` place, which
/// no result type is.
#[test]
fn type_logos_builds_a_held_type_at_each_reach_and_reads_type_query_as_a_place() {
    let gives = after_start(&[
        "c := mut i32 0, bump := fn () -> i32 ( c = c + 1, c ), \
             for 0..3 ( t := type ( g := static mut i32 bump() ) ), c",
        "fn () -> type ? ( 7 )",
    ]);
    assert_eq!(gives[0], Ok(3), "{gives:?}");
    let refused = gives[1].as_ref().unwrap_err();
    assert!(refused.contains("the declared or assigned type must be a type value"), "{refused}");
}

/// Under type.logos, a held `type ( … )` is built from the text held from its bracket by the
/// parse of the identity written before it, as the seed's own parse builds it: an error names a
/// column of that text, a former other than the word `type` builds its body, the name that holds
/// each of two equal bodies gives it a type of its own, and a build at the next pass of a loop
/// leaves the type of the name's frame bytes, `type` itself, as it was (›A `type (…)` inside a
/// body is built again only where its key is new‹ [[R297]], ›Every type is minted by its contents
/// through `type_mints`; the place a `type ( … )` is written gives it its identity‹ [[R383]]).
#[test]
fn type_logos_builds_a_held_type_from_its_bracket_by_its_former_s_parse() {
    let gives = after_start(&[
        "f := fn () -> i32 ( m := type ( k := static pub i32 ( c := i32 ( move c ), 1 ) ), 1 ), \
             f()",
        "ns := type ( mk := static pub fn () -> type ( type ) ), \
             f := fn () -> i32 ( t := mut type i32, t = i32, w := t 1, lhs := ( \
             m := ns.mk() ( output_type := static pub type i32, \
             run := static pub fn () -> output_type ( lhs + 1 ), lhs := pub i32 ), w ), lhs ), f()",
        "g := fn () -> u64 ( p := type ( a := pub i32 ), q := type ( a := pub i32 ), \
             v := p (3), w := mut q, w = v, if w.a == 3 ( u64 3 ) else ( u64 0 ) ), g()",
        "for 0..2 ( t := type ( a := pub i32 ) ), i32 1",
    ]);
    let own = gives[0].as_ref().unwrap_err();
    let at = "type body:1:41: error: `c` is used inside its own declaration";
    assert!(own.contains(at), "{own}");
    assert_eq!(gives[1], Ok(1), "{gives:?}");
    let converted = gives[2].as_ref().unwrap_err();
    assert!(converted.contains("these types do not match"), "{converted}");
    assert_eq!(gives[3], Ok(1), "{gives:?}");
}

/// A start file's `type` parse that stamps `tape[0].type = type` is handed a body whose `static`
/// lines declare slots, and the type keeps each as the seed's own body keeps it: a rank and a side
/// that decide how a program groups, a `parse` that builds the node, and a `free` that runs at a
/// value's end, also in a compiled function; a slot not in its form is refused as there (›Every
/// type declares its own slots as `static` fields; `type`'s parse checks the mandatory ones‹
/// [[R219]]). A parse that reads on to the right before it has written the type groups no program
/// otherwise.
#[test]
fn a_start_file_s_type_parse_builds_the_slots_the_body_it_is_handed_declares() {
    let file = |reads_on: &str| {
        type_written_by(&format!(
            "    parse_rank := static pub f64 fn.parse_rank,\n    \
             associativity := static pub right,\n    \
             parse := static pub fn (tape := parsing_tape) -> void! (\n        \
             if tape.is_constructed[1] (\n            \
             if tape[1]:type == scope (\n                \
             tape[0].type = type,\n                {reads_on}at := mut u64 0,\n                \
             for k in 0..tape[1].dyads.size (\n                    \
             f := dyad tape[1].dyads[k],\n                    \
             if not (f.rhs is static) (\n                        \
             tape[1].dyads[k].rhs = offset (at * 8) f.rhs,\n                        \
             at = at + 8\n                    )\n                ),\n                \
             tape[0].body = tape[1],\n                \
             tape[0].size_bytes = at,\n                tape[0].align_bytes = 8\n            \
             ) else if tape[1]:type == type ( tape[0] = dyad type tape[1] ),\n            \
             if tape[1]:type != void ( tape.is_constructed[0] = true, tape.remove(1) )\n        \
             )\n    ),"
        ))
    };
    let sq = |rank: &str| {
        format!(
            "sqr := type ( a := pub i32, output_type := static type i32, run := static fn () -> \
             output_type ( a * a ) ), sq := type ( parse_rank := static (+.parse_rank {rank} 1), \
             parse := static fn (tape := parsing_tape) -> void! ( tape[0].type = sqr, tape[0].a = \
             tape[1], tape.remove(1), tape.is_constructed[0] = true ) )"
        )
    };
    let mn = |side: &str| {
        format!(
            "sub := type ( a := pub i32, b := pub i32, output_type := static type i32, run := \
             static fn () -> output_type ( a - b ) ), mn := type ( parse_rank := static \
             (+.parse_rank), associativity := static {side}, parse := static fn (tape := \
             parsing_tape) -> void! ( tape[0].type = sub, tape[0].a = tape[-1], tape[0].b = \
             tape[1], tape.is_constructed[0] = true, tape.remove(1), tape.remove(-1) ) )"
        )
    };
    let idq = "idq := type ( parse := static pub fn (tape := parsing_tape) -> void! ( tape[0] = \
               tape[1], tape.is_constructed[0] = true, tape.remove(1) ) )";
    let counted = "p := try alloc 1 of mut i32 0, r := type ( n := pub i32 ?, free := static pub \
                   fn () -> void ( p@ = p@ + n ) )";
    let programs = [
        format!("{}, sq 2 + 1", sq("+")),
        format!("{}, sq 2 + 1", sq("-")),
        format!("{}, f := fn () -> i32 ( sq 2 + 1 ), f.compile(), f()", sq("-")),
        format!("{}, 10 mn 2 mn 3", mn("left")),
        format!("{}, 10 mn 2 mn 3", mn("right")),
        format!("{}, f := fn () -> i32 ( 10 mn 2 mn 3 ), f.compile(), f()", mn("right")),
        format!("{idq}, (idq f64) == f64"),
        format!("{counted}, ( v := r (2) ), p@"),
        format!("{counted}, f := fn () -> i32 ( v := r (4), 0 ), f.compile(), f().free(), p@"),
        format!("{idq}, type ( a := pub i32, {} == i32", &idq["idq := type ( ".len()..]),
        "t := type ( run := static pub 5 ), 0".into(),
    ];
    let programs: Vec<&'static str> = programs.into_iter().map(|p| &*p.leak()).collect();
    for reads_on in ["", "if tape[2]:type == void ( n := 1 ),\n                "] {
        let gives = after_start_file(file(reads_on), &programs).unwrap();
        let built = [Ok(5), Ok(9), Ok(9), Ok(5), Ok(11), Ok(11), Ok(1), Ok(2), Ok(4), Ok(0)];
        assert_eq!(gives[..10], built, "{reads_on}: {gives:?}");
        let refused = gives[10].as_ref().unwrap_err();
        let want = "the slot `run` works on a value of the type, which only a `fn` written in the \
                    slot's own line takes";
        assert!(refused.contains(want), "{reads_on}: {refused}");
    }
}

/// A file a test reads after the start is a file section as one the start reads is, so the `parse`
/// its `type` body declares reads the names the file declares beside it, a category, a function
/// and a value, when a program's `type …` runs it (›Importing is dropping the text there, wrapped
/// in its own scope‹ [[R306]], ›A call is a use of every outer name the callee's body reads‹
/// [[R71]]).
#[test]
fn a_start_file_s_type_parse_reads_the_names_at_the_file_s_top() {
    let gives = |top: &str, check: &str| {
        let more = format!(
            "    parse := static pub fn (tape := parsing_tape) -> void! ( {check}tape[0] = \
             tape[1], tape.is_constructed[0] = true, tape.remove(1) ),"
        );
        let source = format!("error.p := «p»,\n{top}{}", type_written_by(&more).source);
        let file = carried::File::plain("start.logos", source.leak());
        after_start_file(file, &["(type f64) == f64", "t := type 5, 0"]).unwrap()
    };
    let refused =
        |what: &str| Err(format!("this identity's constructor failed while parsing: {what}"));
    let not_a_type = refused("error.p: not a type");
    let category = gives("", "if tape[1]:type != type error.p «not a type», ");
    assert_eq!(category, [Ok(1), not_a_type.clone()], "a category");
    let not_built = gives("", "if not tape.is_constructed[1] error.p «not built», ");
    assert_eq!(not_built[0], Ok(1), "a category, as type.logos raises it first");
    let function = gives(
        "is_type := fn (t := type) -> bool ( t == type ),\n",
        "if not is_type(tape[1]:type) error.p «not a type», ",
    );
    assert_eq!(function, [Ok(1), not_a_type], "a function");
    let value = gives("limit := u64 3,\n", "if limit == 3 error.p «at the limit», ");
    let at_the_limit = refused("error.p: at the limit");
    assert_eq!(value, [at_the_limit.clone(), at_the_limit], "a value");
}

/// What each of `programs` gives, each on a core of its own, in a scope of its own under the root,
/// and run in the one pass, as the command line runs it, so a `type ( … )` built when its body runs
/// reaches the parser.
fn after_start(programs: &[&'static str]) -> Vec<Result<i64, String>> {
    after_start_files(Vec::new(), programs).expect("the start reads no file more")
}

/// What each of `programs` gives, as [`after_start`] gives it, on a core that has read `file` as a
/// file the start reads, after the start; the report of the file's first error where it does not
/// read.
fn after_start_file(
    file: carried::File,
    programs: &[&'static str],
) -> Result<Vec<Result<i64, String>>, String> {
    after_start_files(vec![file], programs)
}

/// As [`after_start_file`], on a core that has read `files` so.
fn after_start_files(
    files: Vec<carried::File>,
    programs: &[&'static str],
) -> Result<Vec<Result<i64, String>>, String> {
    after_start_changed(files, |_| {}, programs)
}

/// As [`after_start_files`], on a core that `change` has changed once the start has read `files`.
fn after_start_changed(
    files: Vec<carried::File>,
    change: fn(&Core),
    programs: &[&'static str],
) -> Result<Vec<Result<i64, String>>, String> {
    let programs = programs.to_vec();
    on_work_stack(move || {
        let message = |e: ParseError| match e {
            ParseError::Run(e) => crate::report::run_message(&e),
            e => crate::report::parse_message(&e),
        };
        let mut gives = Vec::new();
        for src in programs {
            let (mut store, mut trie, core) = new_core();
            carried::read_after_start(&mut store, &mut trie, &core, &files)?;
            change(&core);
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            // SAFETY: the open scope is the root, a scope node from the store.
            unsafe { scopes.open_new(&mut store, core.scope) };
            let mut p =
                Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
            let given = p.read_lines(crate::parse::LinesEnd::TextEnd).and_then(|_| p.finish());
            let given = given.and_then(|given| p.end_tail().map(|()| given)).map_err(message);
            gives.push(
                given.and_then(|g| g.map(|(_, bits)| bits).ok_or(format!("{src}: no value"))),
            );
        }
        Ok(gives)
    })
}

/// What each of `programs` gives over a start that read tests/fixtures/comparison.logos, so
/// `<`, `<=`, `>`, `>=`, `==` and `!=` are the operations it writes.
fn over_written_comparisons(programs: &[&'static str]) -> Vec<Result<i64, String>> {
    let maker = carried::File::plain(
        "identities/comparison_maker.logos",
        include_str!("../../tests/fixtures/comparison_maker.logos"),
    );
    let mut comparison = carried::File::plain(
        "identities/comparison.logos",
        include_str!("../../tests/fixtures/comparison.logos"),
    );
    comparison.writes = &["<", "<=", ">", ">=", "==", "!="];
    after_start_files(vec![maker, comparison], programs).expect("the files read")
}

/// The comparisons written in Logos give what the native ones give, on both tiers: over signed and
/// unsigned numbers, `nan`, fractions, a plain number beside a typed one and the members of a
/// group, and `==` and `!=` over what is no number too (›Which machine operation an operator is
/// (`+` over `i32` → `add_i32`) is named by its mint when it is made, through the operand type's
/// own member‹ [[R185]]).
#[test]
fn comparisons_written_in_logos_give_what_the_native_ones_give() {
    let rows = [
        ("a < b", true),
        ("a <= b", true),
        ("a > b", false),
        ("a >= b", false),
        ("a == b", false),
        ("a != b", true),
        ("b <= b", true),
        ("b >= b", true),
        ("b < b", false),
        ("b == b", true),
        ("s < b", true),
        ("s < 1", true),
        ("u > v", true),
        ("u < v", false),
        ("w > 100", true),
        ("100 >= w", false),
        ("x < 1", true),
        ("x >= 0.5", true),
        ("x < s", false),
        ("x == 0.5", true),
        ("n < n", false),
        ("n >= n", false),
        ("n == n", false),
        ("n != n", true),
        ("n >= 1", false),
        ("q < 1", true),
        ("q <= 0.5", true),
        ("q >= 1", false),
        ("q == 0.5", true),
        ("q != 0.5", false),
        ("1 < 2", true),
        ("0.5 >= 1 / 2", true),
        ("0.5 == 1 / 2", true),
        ("a < (1 and 2)", true),
        ("b < (1 or 3)", true),
        ("a == (1 or -1)", true),
        ("a != (1 and 2)", true),
        ("(a and b) < 3", true),
        ("(a and b) < 2", false),
        ("i32 == i32", true),
        ("i32 != i64", true),
        ("a:type == i32", true),
        ("(a < b) == true", true),
        ("(a < b) == (b > a)", true),
        ("(a < b) != (b < a)", true),
        ("true == not (b < a)", true),
        ("is == is", true),
        ("type == i32:type", true),
    ];
    let counted: String = rows
        .iter()
        .enumerate()
        .map(|(i, (compared, _))| format!("    if ({compared}) ( m = m + {} ),\n", 1i64 << i))
        .collect();
    let f = format!(
        "f := fn () -> i64 (\n    a := i32 -1,\n    b := i32 2,\n    s := i8 -128,\n    \
         u := (u64 9223372036854775807) * 2,\n    v := u64 1,\n    w := u8 200,\n    x := f64 0.5,\n    \
         n := f64 0.0 / 0.0,\n    q := rational_number 0.5,\n    m := mut i64 0,\n{counted}    m\n)"
    );
    let want: i64 = rows.iter().enumerate().map(|(i, &(_, holds))| i64::from(holds) << i).sum();
    let programs = [format!("{f},\nf()"), format!("{f},\nf.compile(),\nf()")].map(|s| &*s.leak());
    for given in [after_start(&programs), over_written_comparisons(&programs)] {
        for given in given {
            let given = given.unwrap_or_else(|e| panic!("{f}: {e}"));
            let wrong: Vec<&str> = (0..rows.len())
                .filter(|i| (given ^ want) >> i & 1 == 1)
                .map(|i| rows[i].0)
                .collect();
            assert!(wrong.is_empty(), "wrong: {wrong:?}");
        }
    }
}

/// The comparisons written in Logos refuse the pairs the native ones refuse, and wait where a
/// side's type is not known yet (›Deferral is authored, and unfinished work is visible‹
/// [[R298]]).
#[test]
fn comparisons_written_in_logos_refuse_and_wait_where_the_native_ones_do() {
    let refused = [
        "i64 -1 < u64 1",
        "u32 1 >= i32 1",
        "rational_number 0.5 < f64 1",
        "true < false",
        "1 < ?",
        "i32 <= i64",
        "«a» > «b»",
        "x := i32 1, p := & x, p < p",
        "x := i32 1, x < 5.5",
        "x := i32 1, x < 1 < 2",
        "1 <",
        "< 1",
        "i64 -1 == u64 1",
        "rational_number 0.5 != f64 1",
        "i32 1 == true",
        "1 == ?",
        "1 == i32",
        "x := i32 1, x == 5.5",
        "x := i32 1, x == 1 == 2",
        "x := i32 1, x == (i32 or i64)",
        "1 ==",
        "== 1",
    ];
    for given in [after_start(&refused), over_written_comparisons(&refused)] {
        for (program, given) in refused.iter().zip(given) {
            assert!(given.is_err(), "{program}: {given:?}");
        }
    }
    let waits = [
        ("d < 3", "f(i32 2)", 1),
        ("d < 3", "f(u8 200)", 0),
        ("d < 3", "f(f64 2.5)", 1),
        ("d == 3", "f(i32 3)", 1),
        ("d != 3", "f(f64 3)", 0),
        ("d == ?", "f(i32 3)", 0),
    ];
    let programs = waits
        .map(|(body, call, _)| &*format!("f := fn (d := dyad) -> bool ( {body} ), {call}").leak());
    for given in [after_start(&programs), over_written_comparisons(&programs)] {
        assert_eq!(given, waits.map(|(_, _, gives)| Ok(gives)));
    }
}

/// A parse that stamps `tape[0].type = type` writes the bracket it was handed into the new type's
/// `body` and reads it there through the type; a parse that writes none is refused when it ends
/// (›A type keeps its fields in its `body`, the scope it was written with, in written order, and
/// no list beside it …‹ [[R392]]).
#[test]
fn a_parse_writes_the_body_of_the_type_it_stamps_and_reads_it_there() {
    let mk = |lines: &str| {
        format!(
            "mk := type (\n    parse_rank := static pub fn.parse_rank,\n    \
             associativity := static pub right,\n    \
             parse := static pub fn (tape := parsing_tape) -> void! (\n        \
             tape[0].type = type,\n        \
             for k in 0..tape[1].dyads.size (\n            \
             f := dyad tape[1].dyads[k],\n            \
             tape[1].dyads[k].rhs = offset (k * 32) f.rhs\n        ),\n        \
             tape[0].align_bytes = 4,\n        \
             {lines},\n        \
             tape.is_constructed[0] = true,\n        \
             tape.remove(1)\n    )\n),\n"
        )
    };
    let written = "tape[0].body = tape[1],\n        t := type tape[0],\n        \
                   tape[0].size_bytes = 6 + t.body.dyads.size";
    let read = "x := mk ( a := pub i32, b := pub u8 ),\nx.size_bytes * 10 + x.body.dyads.size";
    let gives = |lines: &str| {
        let programs = at_top_and_on_both_tiers(&mk(lines), read);
        after_start_file(type_written_by(""), &programs)
    };
    assert_eq!(gives(written), Ok(vec![Ok(82); 3]));
    for given in gives("tape[0].size_bytes = 8").unwrap() {
        let refused = given.unwrap_err();
        assert!(refused.contains("ends before it writes `body`;"), "{refused}");
    }
}

/// `body` after `defs` at a program's top, then as the body of `g := fn () -> u64`, called as
/// written and called compiled.
fn at_top_and_on_both_tiers(defs: &str, body: &str) -> [&'static str; 3] {
    let g = format!("{defs}g := fn () -> u64 (\n{body}\n),\n");
    [format!("{defs}{body}"), format!("{g}g()"), format!("{g}g.compile(),\ng()")]
        .map(|s| &*s.leak())
}

/// `body` after `defs` at a program's top, then as the body of `g := fn () -> u64`, called as
/// written: for a `body` that builds a type, which no compiled function does yet.
fn at_top_and_in_a_function(defs: &str, body: &str) -> [&'static str; 2] {
    let [top, in_g, _] = at_top_and_on_both_tiers(defs, body);
    [top, in_g]
}

/// A line of a parse that waits for the run reads the type the parse stamps as often as it names
/// it: what of the line runs before a value's own parse runs over the new node, never over the
/// value (›The pass runs only as far as it must, in order, and never twice‹ [[R288]]).
#[test]
fn a_held_line_of_a_parse_reads_the_type_it_stamps_twice() {
    let mk = "read := mut u64 0,\nmk := type (\n    \
              parse_rank := static pub fn.parse_rank,\n    \
              associativity := static pub right,\n    \
              parse := static pub fn (tape := parsing_tape) -> void! (\n        \
              tape[0].type = type,\n        tape[0].body = tape[1],\n        \
              if tape[1]:type == scope (\n            \
              f := dyad tape[1].dyads[0],\n            \
              if f.rhs is static ( s := 0 ) else (\n                \
              if tape[0].body == tape[0].body ( read = 7 )\n            \
              )\n        ),\n        \
              tape[1].dyads[0].rhs = offset 0 tape[1].dyads[0].rhs,\n        \
              tape[0].size_bytes = 4,\n        tape[0].align_bytes = 4,\n        \
              tape.is_constructed[0] = true,\n        \
              tape.remove(1)\n    )\n),\n";
    let programs = at_top_and_on_both_tiers(mk, "x := mk ( a := pub i32 ),\nread");
    assert_eq!(after_start_file(type_written_by(""), &programs), Ok(vec![Ok(7); 3]));
}

/// Nothing writes a type's body once the type is built: no name, gate or path that reaches it, or
/// one of its lines, is a place to write, from outside the type or from a function of its own
/// (›A type keeps its fields in its `body`, the scope it was written with, in written order, and no
/// list beside it …‹ [[R392]], ›An access along a path needs every gate on the path to grant it‹
/// [[R122]]).
#[test]
fn no_write_reaches_the_body_of_a_type_that_is_built() {
    let types = "pt := type ( a := pub i32, b := pub f64 ), qt := type ( c := pub u8 ),";
    let no_place = "this is not an assignable place";
    let rows = [
        ("pt.body = qt.body, 0", "`body` is not `mut`"),
        ("type.body = qt.body, 0", "`body` is not `mut`"),
        ("mt := mut type ( a := pub i32 ), mt.body = qt.body, 0", "`body` is not `mut`"),
        ("pt.body.dyads = qt.body.dyads, 0", no_place),
        ("pt.body.dyads[0] = qt.body.dyads[0], 0", no_place),
        ("pt.body.dyads[0].rhs = qt.body.dyads[0].rhs, 0", no_place),
        ("k := mut u64 0, pt.body.dyads[k].rhs = qt.body.dyads[k].rhs, 0", no_place),
        ("l := mut dyad pt.body.dyads[0], l.rhs = qt.body.dyads[0].rhs, 0", no_place),
        ("pt.body.dyads.append(qt.body.dyads[0]), 0", "has no field `append`"),
        (
            "t := type ( a := pub i32, f := static pub fn () -> void ( body = qt.body ) ), 0",
            "unknown name `body`",
        ),
    ];
    let programs = rows.map(|(write, _)| &*format!("{types} {write}").leak());
    for ((write, refused), got) in rows.iter().zip(after_start(&programs)) {
        assert!(got.as_ref().is_err_and(|e| e.contains(refused)), "{write}: {got:?}");
    }
}

/// identities/type.logos with `edits`.
fn type_logos_with(edits: &[(&str, &str)]) -> carried::File {
    carried_with("identities/type.logos", edits)
}

/// The carried file at `path` with `edits`.
fn carried_with(path: &'static str, edits: &[(&str, &str)]) -> carried::File {
    let mut source = std::fs::read_to_string(path).expect("the repository holds it");
    for &(from, to) in edits {
        assert!(source.contains(from), "{path} no longer holds {from:?}");
        source = source.replace(from, to);
    }
    carried::File::plain(path, source.leak())
}

/// type.logos's parse writes the `align_bytes` of each type it lays out, the widest of its fields',
/// or 8 for one whose values travel as a pointer, and the type keeps what is written
/// (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹ [[R282]], ›A dependency
/// cycle among core identities is broken with native versions first‹ [[R16]]).
#[test]
fn a_type_keeps_the_align_bytes_type_logos_writes() {
    let record = "pt := type ( a := pub i32, b := pub i64 ), pt.align_bytes";
    let behind = "bx := type ( x := pub i32, free := static fn () -> void ( ) ), bx.align_bytes";
    for (program, (from, to), written) in [
        (record, ("tape[0].align_bytes = widest", "tape[0].align_bytes = widest * 2"), 16),
        (behind, ("tape[0].align_bytes = 8", "tape[0].align_bytes = 4"), 4),
    ] {
        let kept = after_start_file(type_logos_with(&[]), &[program]);
        assert_eq!(kept, Ok(vec![Ok(8)]), "{program}");
        let got = after_start_file(type_logos_with(&[(from, to)]), &[program]);
        assert_eq!(got, Ok(vec![Ok(written)]), "{program}");
    }
}

/// identities/type.logos alone lays a type out: with the room it gives a field changed, the types
/// it builds have that layout, their values read and written there on both tiers, and no line of
/// the seed says otherwise (›A dependency cycle among core identities is broken with native
/// versions first‹ [[R16]], ›Plain data and hand-written types are one identity, `type`‹
/// [[R209]]).
#[test]
fn type_logos_alone_lays_out_a_type() {
    let pair = "t := type ( a := pub mut u8, b := pub mut u8 ),\n";
    let sum = "v := mut t (5, 7),\nv.b = u8 9,\nv.a = u8 6,\nu64 v.a * 10 + u64 v.b";
    let programs: Vec<&'static str> =
        ["t.size_bytes", "t.body.dyads[1].rhs:attributes[2].bit", sum]
            .into_iter()
            .flat_map(|body| at_top_and_on_both_tiers(pair, body))
            .collect();
    let roomy = ("stop := start + f.rhs:gives.size_bytes", "stop := start + 16");
    for (edits, size, bits) in [(&[][..], 2, 8), (&[roomy][..], 32, 128)] {
        let got = after_start_file(type_logos_with(edits), &programs);
        let want = [size, bits, 69].into_iter().flat_map(|v| [v; 3]).map(Ok).collect();
        assert_eq!(got, Ok(want), "{edits:?}");
    }
}

/// A mark the `parse` that lays a type out writes on a field's line is the field's, as one written
/// there is (›Inside a type body, where a field starts is its `offset N` relation, counted in bits:
/// `a := offset 8 mut i32`‹ [[R385]]).
#[test]
fn a_mark_type_logos_writes_on_a_fields_line_is_the_fields() {
    let programs = at_top_and_on_both_tiers(
        "t := type ( a := pub u32 ),\n",
        "v := mut t (3),\nv.a = 5,\nu64 v.a",
    );
    let marked = ("rhs = offset (at * 8) f.rhs", "rhs = offset (at * 8) mut f.rhs");
    assert_eq!(after_start_file(type_logos_with(&[marked]), &programs), Ok(vec![Ok(5); 3]));
    let got = after_start_file(type_logos_with(&[]), &programs);
    let refused = |r: &Result<i64, String>| matches!(r, Err(e) if e.contains("not `mut`"));
    assert!(got.as_ref().is_ok_and(|got| got.iter().all(refused)), "{got:?}");
}

/// A check of a type's lines is identities/type.logos's own: one it makes of itself refuses a type
/// as any of them does, and a line or a slot's form it lets stand stands, no line of the seed
/// saying otherwise (›Every type declares its own slots as `static` fields; `type`'s parse checks
/// the mandatory ones‹ [[R219]], ›A type body describes one level‹ [[R222]]).
#[test]
fn type_logos_alone_checks_the_lines_of_a_type() {
    let walk = "# The statics the body fills";
    let check = format!(
        "for k in 0..tape[1].dyads.size (\n    \
         f := dyad tape[1].dyads[k],\n    \
         if not (f.rhs is static) and f.rhs:type == f64\n        \
         error.not_type «no field is an `f64` here»\n),\n{walk}"
    );
    let programs: Vec<&'static str> = ["a := pub i32", "a := pub i32, b := f64"]
        .into_iter()
        .flat_map(|lines| at_top_and_in_a_function("", &format!("t := type ( {lines} ),\nu64 1")))
        .collect();
    let own = after_start_file(type_logos_with(&[(walk, &check)]), &programs).unwrap();
    assert_eq!(own[..2], [Ok(1), Ok(1)]);
    for given in &own[2..] {
        let refused = given.as_ref().unwrap_err();
        assert!(refused.contains("error.not_type: no field is an `f64` here"), "{refused}");
    }

    // Lines that declare nothing, let stand: they are lines of the body, and none of them runs.
    let stray = at_top_and_on_both_tiers(
        "n := mut u64 0,\nh := fn () -> u64 ( n = n + 1, 5 ),\n\
         t := type ( 5, a := pub u8, h(), b := pub u8 ),\n",
        "v := t (2, 3),\nt.body.dyads.size * 1000 + n * 100 + u64 v.a * 10 + u64 v.b",
    );
    let standing = type_logos_with(&[
        ("if stray == 0 and", "if false and"),
        ("if f.rhs is static (", "if f:type == lex «:=» ( if f.rhs is static ("),
        ("f.lhs.:name, f.rhs:gives)", "f.lhs.:name, f.rhs:gives) )"),
        ("if not (f.rhs is static) (", "if f:type == lex «:=» ( if not (f.rhs is static) ("),
        ("at = stop", "at = stop )"),
    ]);
    assert_eq!(after_start_file(standing, &stray), Ok(vec![Ok(4023); 3]));
    for given in after_start(&stray) {
        let refused = given.unwrap_err();
        assert!(refused.contains("the body's first line declares nothing"), "{refused}");
    }

    let seven = at_top_and_on_both_tiers(
        "s := type ( parse := static pub fn (t := parsing_tape) -> void! (\n    \
         t[0] = u64 7,\n    t.is_constructed[0] = true\n) ),\n",
        "s",
    );
    assert_eq!(after_start_file(type_logos_of_any_form(), &seven), Ok(vec![Ok(7); 3]));
    for given in after_start(&seven) {
        let refused = given.unwrap_err();
        assert!(refused.contains("error.slot_form: the slot `parse` is declared"), "{refused}");
    }
}

/// identities/type.logos with none of its checks of a slot's form.
fn type_logos_of_any_form() -> carried::File {
    type_logos_with(&[("] != ? and filled[", "] != ? and false and filled[")])
}

/// A slot works on a value of its type, which only a `fn` written in the slot's own line takes, and
/// the seed runs no other, whatever identities/type.logos lets pass (›Every type declares its own
/// slots as `static` fields; `type`'s parse checks the mandatory ones‹ [[R219]], ›`fn` is not a
/// primitive: `fn (…) -> T` is a function's type, and its body the value‹ [[R199]]).
#[test]
fn a_slot_takes_the_value_it_works_on_whatever_type_logos_lets_pass() {
    let slots = [
        (SlotKind::Parse, "fn (tape := parsing_tape) -> void! ( )"),
        (SlotKind::Run, "fn () -> void ( )"),
        (SlotKind::Free, "fn () -> void ( )"),
        (SlotKind::Read, "fn (member := u64) -> void ( )"),
        (SlotKind::Write, "fn (member := u64) -> void ( )"),
    ];
    let elsewhere: Vec<(&'static str, SlotKind)> = slots
        .into_iter()
        .flat_map(|(kind, f)| {
            let body =
                format!("t := type ( a := pub i32, {} := static h ),\nu64 1", kind.spelling());
            at_top_and_in_a_function(&format!("h := {f},\n"), &body).map(|src| (src, kind))
        })
        .collect();
    let programs: Vec<&'static str> = elsewhere.iter().map(|&(src, _)| src).collect();
    for given in
        [after_start(&programs), after_start_file(type_logos_of_any_form(), &programs).unwrap()]
    {
        for ((src, kind), given) in elsewhere.iter().zip(given) {
            let want = crate::report::parse_message(&ParseError::SlotFnElsewhere(*kind));
            let refused = given.unwrap_err();
            assert!(refused.contains(&want), "{src}: {refused}");
        }
    }

    let uncallable = [
        (SlotKind::Parse, "fn () -> void! ( )"),
        (SlotKind::Parse, "fn (tape := i32) -> void! ( )"),
        (SlotKind::Parse, "fn (tape := parsing_tape) -> void ( )"),
        (SlotKind::Run, "fn (x := i32) -> void ( )"),
        (SlotKind::Run, "fn () -> i32 ( 1 )"),
        (SlotKind::Free, "fn (x := i32) -> void ( )"),
        (SlotKind::Free, "fn () -> void! ( )"),
        (SlotKind::Read, "fn () -> void ( )"),
        (SlotKind::Read, "fn (member := i32) -> void ( )"),
        (SlotKind::Read, "fn (member := u64) -> i32 ( 1 )"),
        (SlotKind::Write, "fn (member := u64, n := u64) -> void ( )"),
    ];
    let programs = uncallable.map(|(kind, f)| {
        &*format!("t := type ( a := pub i32, {} := static {f} ),\n1", kind.spelling()).leak()
    });
    let given = after_start_file(type_logos_of_any_form(), &programs).unwrap();
    for ((kind, f), given) in uncallable.iter().zip(given) {
        let want = crate::report::parse_message(&ParseError::SlotCall(*kind));
        assert_eq!(given, Err(want), "{}: {f}", kind.spelling());
    }
}

/// A type whose values travel as a pointer is laid beside its neighbours at the size
/// identities/type.logos writes, and refused where the pointer does not fit in it (›`.size_bytes`
/// is a `u64`, and `.align_bytes` is a field beside it‹ [[R282]]).
#[test]
fn a_type_held_by_its_address_takes_the_bytes_type_logos_writes() {
    let freed = "r := type ( n := pub mut u64, free := static pub fn () -> void ( ) ),\n";
    let listed = "v := array r [r (3), r (4)],\nv[0].n * 10 + v[1].n";
    let programs: Vec<&'static str> = ["r.size_bytes", listed]
        .into_iter()
        .flat_map(|body| at_top_and_on_both_tiers(freed, body))
        .collect();
    let written = |size: &str| {
        type_logos_with(&[("tape[0].size_bytes = 8", &format!("tape[0].size_bytes = {size}"))])
    };
    for (size, bytes) in [("8", 8), ("24", 24)] {
        let want = [bytes, 34].into_iter().flat_map(|v| [v; 3]).map(Ok).collect();
        assert_eq!(after_start_file(written(size), &programs), Ok(want), "{size}");
    }
    let refused = "this type is refused: its parse writes 7 into `size_bytes`, where a place of \
                   it needs at least 8";
    let got = after_start_file(written("7"), &programs[..1]);
    assert_eq!(got, Ok(vec![Err(refused.to_string())]));
}

/// type.logos asks a field line's `rhs` for the attributes written in it (›A `:=` node's fields
/// are `lhs` and `rhs`‹ [[R274]]): a `static` field takes no byte, a `mut` one among them makes
/// the type unshared, and an `offset` one gives the field's byte, read on the walk over its
/// attributes; a field whose default is marked stays a field. A body whose fields take bytes and
/// that fills `free` or a Logos `parse`, and no `run`, gets the 8 bytes of the node's address, and
/// one whose fields take none keeps 0 (›`.size_bytes` is a `u64`, and `.align_bytes` is a field
/// beside it‹ [[R282]]). A branch nothing else shows is routed to a size no other branch writes.
#[test]
fn type_logos_reads_the_attributes_a_field_line_carries() {
    let fixed = "pt := type ( s := static pub i32 7, a := pub i32 ), pt.size_bytes";
    let written = "pt := type ( s := static pub mut i32 7, a := pub i32 ), pt.size_bytes";
    let plain = "pt := type ( a := pub mut i32, b := pub u8 ), pt.size_bytes";
    let defaulted = "pt := type ( a := pub i32 5, b := pub u8 ), v := pt (3, 4), v.a + i32 v.b";
    let offset = "pt := type ( o := offset 32 pub i32 ), pt.size_bytes";
    let got = after_start_file(type_logos_with(&[]), &[fixed, written, plain, defaulted]);
    assert_eq!(got, Ok(vec![Ok(4), Ok(4), Ok(8), Ok(7)]));
    let freed = "r := type ( n := pub mut i32, free := static pub fn () -> void ( ) ),";
    let parsed = "q := type ( n := pub mut i32, parse := static fn (tape := parsing_tape) -> \
                  void! ( tape.is_constructed[0] = true ) ),";
    let behind = [
        format!("{freed} r.size_bytes"),
        format!(
            "{freed} h := type ( b := pub mut r, free := static pub fn () -> void ( b.free() ) ), \
             h.size_bytes"
        ),
        format!("{parsed} q.size_bytes"),
        format!("{parsed} h := type ( a := pub u8, b := pub mut q ), h.size_bytes"),
        "z := type ( parse := static fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] \
         = true ) ), z.size_bytes"
            .to_string(),
    ]
    .map(|s| &*s.leak());
    let got = after_start_file(type_logos_with(&[]), &behind);
    assert_eq!(got, Ok(vec![Ok(8), Ok(8), Ok(8), Ok(16), Ok(0)]));
    let unshared = ("if f.rhs is mut ( shared = false )", "if f.rhs is mut ( end = 96 )");
    let got = after_start_file(type_logos_with(&[unshared]), &[fixed, written]);
    assert_eq!(got, Ok(vec![Ok(4), Ok(96)]));
    let walked =
        ("start = f.rhs:attributes[j].bit / 8", "start = f.rhs:attributes[j].bit / 8 + 96");
    let got = after_start_file(type_logos_with(&[walked]), &[offset, plain]);
    assert_eq!(got, Ok(vec![Ok(104), Ok(8)]));
}

/// type.logos reads where a field says it starts by walking its `rhs:attributes` for the element
/// whose type is `offset` and reading its `bit`, wherever it is written among the field's words
/// (›A type's attributes are one relation node, its type: `x := mut i32 5`; the binding holds
/// none‹ [[R381]]); the field lies there on both tiers, over the bytes of another field too, a
/// plain field written after it lies at the next byte its alignment allows after its end, and the
/// size reaches the end of the field that ends last (›Inside a type body, where a field starts is
/// its `offset N` relation, counted in bits: `a := offset 8 mut i32`‹ [[R385]]). The overlay row
/// pins the layout the seed gives now: stand-in for #700.
#[test]
fn type_logos_reads_where_a_field_says_it_starts() {
    let sizes = [
        "pt := type ( o := offset 32 pub i32 ), pt.size_bytes",
        "pt := type ( o := offset 96 pub mut u8 ), pt.size_bytes",
        "pt := type ( o := pub offset 16 u8 ), pt.size_bytes",
        "pt := type ( o := offset 32 pub u8, b := pub i32 ), pt.size_bytes",
        "pt := type ( a := offset 32 pub i32, b := offset 0 pub i32 ), pt.size_bytes",
    ];
    let got = after_start(&sizes);
    assert_eq!(got, vec![Ok(8), Ok(13), Ok(3), Ok(12), Ok(8)]);
    let overlay = "pt := type ( a := offset 0 pub mut u64, o := offset 32 pub mut u32 ),\n";
    let programs = at_top_and_on_both_tiers(overlay, "v := mut pt (0, 1),\nv.a");
    assert_eq!(after_start(&programs), vec![Ok(1 << 32); 3]);
}

/// type.logos lays out a field whose type is `void` in no bytes, its `offset` gating the field
/// line's right side, a place, as it gates any other (›`.size_bytes` is a `u64`, and
/// `.align_bytes` is a field beside it‹ [[R282]]), on both tiers; a gate over a line that returns
/// nothing is still refused where it is written (›`=` sits beside `:=`, and returns nothing‹
/// [[R277]]).
#[test]
fn type_logos_lays_out_a_field_whose_type_is_void_in_no_bytes() {
    let sizes = [
        "t := type ( e := pub void ), t.size_bytes",
        "t := type ( e := mut void, a := pub i32 ), t.size_bytes",
        "t := type ( a := pub u8, e := pub void, b := pub u8 ), t.size_bytes",
        "t := type ( e := offset 0 pub void, a := pub i32 ), t.size_bytes",
        "t := type ( e := pub void, k := static pub type e:type ), t.k == void",
    ];
    assert_eq!(after_start(&sizes), vec![Ok(0), Ok(4), Ok(2), Ok(4), Ok(1)]);
    let programs =
        at_top_and_on_both_tiers("t := type ( e := pub void, a := pub u8 ),\n", "t.size_bytes");
    assert_eq!(after_start(&programs), vec![Ok(1); 3]);
    let nothing = [
        "x := mut i32 1, y := offset 8 (x = 2), 0",
        "f := fn () -> void ( ), y := offset 0 f(), 0",
        "f := fn () -> void ( ), y := pub f(), 0",
    ];
    for got in after_start(&nothing) {
        let refused = got.as_ref().unwrap_err();
        assert!(refused.contains("this gives nothing, and a value is needed here"), "{refused}");
    }
}

/// type.logos gives a type that fills `free` the word a place of it takes even with no fields, as
/// the seed does, while one that fills only `parse` and has no fields keeps 0, as `type ( )` does
/// (›`.size_bytes` is a `u64`, and `.align_bytes` is a field beside it‹ [[R282]], ›`free` and
/// `move` end a name; no drop flag‹ [[R60]]).
#[test]
fn type_logos_gives_a_type_that_fills_free_a_word_with_no_fields() {
    let sizes = [
        "nb := type ( free := static pub fn () -> void ( print «freed» ) ), nb.size_bytes",
        "q := type ( parse := static fn (tape := parsing_tape) -> void! ( \
         tape.is_constructed[0] = true ) ), q.size_bytes",
        "e := type ( ), e.size_bytes",
    ];
    assert_eq!(after_start(&sizes), vec![Ok(8), Ok(0), Ok(0)]);
}

/// type.logos's own `parse` builds `mk`'s body, and the line `mk`'s `parse` holds still reads `mk`
/// as the pass did there, with no record, so it wakes no `parse` (›A type known only when the
/// program runs still works; what needs it is parsed when its line runs‹ [[R377]]).
#[test]
fn a_line_held_in_a_body_type_logos_builds_reads_that_type_as_the_pass_did() {
    let mk = "n := mut u64 0,\nmk := type (\n    \
              parse := static pub fn (tape := parsing_tape) -> void! (\n        \
              if tape[1]:type == scope (\n            \
              if tape[1].dyads[0].rhs:type == i32 ( if mk == i64 ( n = 2 ) else ( n = 1 ) )\n        \
              ),\n        \
              tape[0] = i64,\n        \
              tape.is_constructed[0] = true,\n        \
              tape.remove(1)\n    \
              )\n),\n";
    let programs = at_top_and_on_both_tiers(mk, "x := mk ( a := pub i32, b := pub u8 ),\nn");
    assert_eq!(after_start(&programs), vec![Ok(1); 3]);
}

/// type.logos writes each field's byte into the field's line whatever the field's type holds, a
/// map as an `i32`: the line's side takes the node written into it, never a copy of it (›A field
/// is filled at run, per evaluation; its type decides how the operand is used‹ [[R193]], ›Reading
/// a path runs nothing‹ [[R273]]).
#[test]
fn type_logos_writes_a_map_field_s_byte_into_its_line() {
    let programs = [
        "k := type ( a := u8, m := hashmap i32 -> i32 ? ), k.size_bytes",
        "k := type ( a := pub u8, m := pub hashmap i32 -> i32 ? ), k.align_bytes",
        "k := type ( a := pub i32 ? ), k.size_bytes",
    ];
    assert_eq!(after_start(&programs), vec![Ok(16), Ok(8), Ok(4)]);
}

/// Through type.logos, two bodies with equal contents are one mint whatever gates their fields
/// carry, as the seed's own `type` gives them; a writable static keeps two bodies apart (›Every
/// type is minted by its contents through `type_mints`; the name that holds a `type ( … )` gives
/// it its identity‹ [[R383]]).
#[test]
fn type_logos_gives_equal_gated_bodies_one_mint() {
    let (mut programs, mut gives) = (Vec::new(), Vec::new());
    let mut compared = |p: &str, q: &str, same: i64| {
        let defs = format!("p := type ( {p} ),\nq := type ( {q} ),\n");
        programs.extend(at_top_and_on_both_tiers(&defs, "if p == q ( u64 1 ) else ( u64 0 )"));
        gives.extend([same; 3].map(Ok));
    };
    for line in [
        "a := pub i32",
        "a := pub i32",
        "a := mut i32",
        "a := pub mut i32",
        "a := i32",
        "a := pub i32 5",
        "k := static pub i32 3",
        "a := pub i32, b := mut u8",
    ] {
        compared(line, line, 1);
    }
    compared("a := pub i32 3", "a := pub i32 4", 0);
    compared("a := pub i32", "a := pub i32 4", 0);
    compared("a := pub i32", "a := mut i32", 0);
    compared("n := static mut i32 0", "n := static mut i32 0", 0);
    let got = after_start(&programs);
    for ((program, got), gives) in programs.iter().zip(got).zip(gives) {
        assert_eq!(got, gives, "{program}");
    }
}

/// Through type.logos, each name that holds a `type ( … )` holds a dyad of its own over the mint
/// its contents share, as the seed's own `type` gives it: two such names are equal but not one
/// address, a value of one is refused in a place of the other, and a field of one keys apart from
/// a field of the other; an alias passes the identity through, and a writable static keeps two
/// bodies two mints (›Every type is minted by its contents through `type_mints`; the name that
/// holds a `type ( … )` gives it its identity‹ [[R383]]).
#[test]
fn type_logos_gives_each_name_a_dyad_of_its_own() {
    let mismatch =
        "these types do not match: a value converts only into a type known to hold every \
                    value of it";
    let (mut programs, mut gives) = (Vec::new(), Vec::new());
    let mut row = |defs: &str, body: &str, gave: Result<i64, &'static str>| {
        programs.extend(at_top_and_on_both_tiers(defs, body));
        gives.extend([gave; 3]);
    };
    for line in ["a := pub i32", "a := pub i32 5", "a := i32"] {
        let defs = format!("p := type ( {line} ),\nq := type ( {line} ),\n");
        row(&defs, "if p == q ( u64 1 ) else ( u64 0 )", Ok(1));
        row(&defs, "if &p == &q ( u64 1 ) else ( u64 0 )", Ok(0));
    }
    for (line, end) in
        [("a := pub i32", "if w.a == 3 ( u64 3 ) else ( u64 0 )"), ("a := i32", "u64 7")]
    {
        let defs = format!("p := type ( {line} ),\nq := type ( {line} ),\n");
        row(&defs, &format!("v := p (3),\nw := mut q,\nw = v,\n{end}"), Err(mismatch));
    }
    let fields = "r1 := type ( x := pub i32 ),\nr2 := type ( x := pub i32 ),\n\
                  p := type ( a := pub r1 ),\nq := type ( a := pub r2 ),\n";
    row(fields, "if p == q ( u64 1 ) else ( u64 0 )", Ok(0));
    let alias = "p := type ( a := pub i32 ),\nt := type p,\n";
    let landed = "v := p (3),\nw := mut t,\nw = v,\n\
                  if &t == &p ( if w.a == 3 ( u64 3 ) else ( u64 1 ) ) else ( u64 0 )";
    row(alias, landed, Ok(3));
    let written =
        "c1 := type ( n := static pub mut i32 0 ),\nc2 := type ( n := static pub mut i32 0 ),\n";
    let apart = "c1.n = 1,\nif c2.n == 0 ( if c1 == c2 ( u64 1 ) else ( u64 2 ) ) else ( u64 0 )";
    row(written, apart, Ok(2));
    let got = after_start(&programs);
    let wrong: Vec<_> = (programs.iter().zip(got).zip(gives))
        .filter(|((_, got), gives)| match gives {
            Ok(n) => *got != Ok(*n),
            Err(e) => !got.as_ref().is_err_and(|g| g.contains(e)),
        })
        .map(|((program, got), gives)| format!("{program}\n  gave {got:?}, not {gives:?}"))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// A type names itself in its own body whatever builds it: the seed's `type`, type.logos's parse,
/// and a parse that stamps `tape[0].type = type`, written alone or after `type` (›Every name of a
/// scope is seen from anywhere in it; written order counts in four cases only‹ [[R372]]).
#[test]
fn a_type_names_itself_in_its_own_body_whatever_builds_it() {
    let mk = "mk := type (\n    parse_rank := static pub fn.parse_rank,\n    \
              associativity := static pub right,\n    \
              parse := static pub fn (tape := parsing_tape) -> void! (\n        \
              tape[0].type = type,\n        \
              for k in 0..tape[1].dyads.size (\n            \
              f := dyad tape[1].dyads[k],\n            \
              tape[1].dyads[k].rhs = offset (k * 64) f.rhs\n        ),\n        \
              tape[0].body = tape[1],\n        \
              tape[0].size_bytes = 16,\n        tape[0].align_bytes = 8,\n        \
              tape.is_constructed[0] = true,\n        \
              tape.remove(1)\n    )\n),\n";
    let list = |name: &str, former: &str| {
        format!("{name} := {former} ( v := pub i32, next := pub @{name} ),\n")
    };
    // `t` and the `@t` its body names are one type.
    let one_type = "same := fn (a := @t) -> u64 ( 0 ),\n\
                    through := fn (b := t) -> u64 ( same(b.next) ),\n";
    let built =
        |defs: &str, name: &str| at_top_and_on_both_tiers(defs, &format!("{name}.size_bytes"));
    let seed = [
        (format!("{}{one_type}", list("t", "type")), "t"),
        (list("type", ".type"), "type"),
        (format!("{mk}{}", list("t", "mk")), "t"),
        (format!("{mk}{}", list("t", "type mk")), "t"),
    ];
    for (defs, name) in &seed {
        let got = after_start_file(type_written_by(""), &built(defs, name));
        assert_eq!(got, Ok(vec![Ok(16); 3]), "{defs}");
    }
    let t = format!("{}{one_type}", list("t", "type"));
    for (defs, name) in [(t, "t"), (list("type", ".type"), "type")] {
        let got = after_start(&built(&defs, name));
        assert_eq!(got, vec![Ok(16); 3], "through identities/type.logos: {defs}");
    }
}

#[test]
fn every_new_name_says_its_type() {
    for src in [
        "x := ?, 0",
        "x := mut ?, x = i32 5, x",
        "x := static ?, 0",
        "f := fn (a) -> i32 ( 1 ), 0",
        "f := fn (a := ?) -> i32 ( 1 ), 0",
        "f := fn (b := i32, a := mut ?) -> i32 ( b ), 0",
    ] {
        assert_eq!(script_parse_err(src), ParseError::NameNeedsType, "{src}");
    }
    for src in [
        "pt := type ( a := ? ), 0",
        "pt := type ( a ), 0",
        "pt := type ( a := i32, b := mut ? ), 0",
        "type (t)",
    ] {
        assert_eq!(script_parse_err(src), ParseError::FieldNeedsType, "{src}");
    }
    for src in [
        "x := mut i32, x = 5, x",
        "d := mut dyad, d = i64 5, d = f64 2.5, 0",
        "f := fn (a := dyad) -> i32 ( 1 ), f(i64 42)",
        "pt := type ( a := dyad ), 0",
    ] {
        assert!(run_script_result(src).is_ok(), "{src}");
    }
}

#[test]
fn bare_type_without_parens_yields_the_classifier() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let mut p = Parser::new("type", &mut store, &mut trie, &core, scopes);
    let value = p.parse_expression().unwrap();
    assert_eq!(unsafe { core.through(value) }, core.type_);
}

/// ›The ground is one identity, spelled `type`; `logos` is a language‹ [[R134]]
#[test]
fn logos_is_a_language_whose_bracket_is_the_plain_group() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let mut p = Parser::new("logos", &mut store, &mut trie, &core, scopes);
    let value = p.parse_expression().unwrap();
    unsafe {
        assert_eq!(core.through(value), core.logos);
        let language = dyad::ty(core.logos);
        assert_ne!(language, core.type_);
        assert_eq!(dyad::ty(language), core.type_);
    }
    assert_eq!(run_script("x := logos (1 + 2), x"), 3);
    assert_eq!(run_script("f := fn () -> i32 ( logos (2) * 4 ), f.compile(), f()"), 8);
    assert_eq!(run_script("if (logos:type == language) (1) else (0)"), 1);
}

#[test]
fn scopes_are_typed_scope() {
    let (mut store, mut trie, core) = new_core();

    unsafe {
        assert_eq!(dyad::ty(core.scope), core.type_);
        assert_eq!(dyad::ty(core.root_scope), core.scope);
    }

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let node = {
        let mut p = Parser::new("type (x := i32)", &mut store, &mut trie, &core, scopes);
        // SAFETY: the parse gave a node from the store.
        unsafe { core.through(p.parse_expression().unwrap()) }
    };
    unsafe {
        let scope = meta::record_scope_of(node);
        assert_eq!(dyad::ty(scope), core.scope);
    }
}

#[test]
fn jit_matches_the_interpreter() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &0i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let root = {
        let mut p = Parser::new("( a = a + 1, a )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `root` is the valid tree just parsed.
    let interp = unsafe { rt.run(root) }.unwrap();
    let interp_a = unsafe { std::ptr::read_unaligned(a_val as *const i32) };

    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 0) };
    // SAFETY: `root`/`a` live in `store`, which outlives the call.
    let compiled = unsafe { compile_nullary_i32(&mut rt, &core.lower, root) }.unwrap();
    let jit = unsafe { compiled.call(&mut rt) }.unwrap();
    let jit_a = unsafe { std::ptr::read_unaligned(a_val as *const i32) };

    assert_eq!(interp, 1);
    assert_eq!(jit, interp);
    assert_eq!(jit_a, interp_a);
    assert_eq!(jit_a, 1);
}

#[test]
fn assign_to_a_wide_variable_stores_at_full_width_both_tiers() {
    // A 4-byte store would drop the high word and leave 705_032_704.
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) =
        place(&mut store, &core, core.numtypes[NumType::I64 as usize], &0i64.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let func = {
        let mut p = Parser::new(
            "fn () -> i64 ( a = a + 5000000000, a )",
            &mut store,
            &mut trie,
            &core,
            scopes,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`a` are valid nodes just built in `store`.
    let interp = unsafe { rt.run(call) }.unwrap();
    let interp_a = unsafe { std::ptr::read_unaligned(a_val as *const i64) };

    unsafe { std::ptr::write_unaligned(a_val as *mut i64, 0) };
    // SAFETY: `func`/`a` live in `store`, which outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    let jit_a = unsafe { std::ptr::read_unaligned(a_val as *const i64) };

    assert_eq!(interp, 5_000_000_000, "interpreter result");
    assert_eq!(interp_a, 5_000_000_000, "interpreter side effect on a");
    assert_eq!(jit, interp, "jit result != interpreter");
    assert_eq!(jit_a, interp_a, "jit side effect on a != interpreter");
}

#[test]
fn milestone_2_fn_runs_interpreted_and_jit_identically() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let func = {
        let mut p =
            Parser::new("fn () -> i32 ( return 40 + 2 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };

    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);

    let interp = unsafe { rt.run(call) }.unwrap();
    unsafe {
        let bcode = *(dyad::value(func) as *const DyadPtr).add(FN_BCODE);
        assert!(bcode.is_null());
    }

    // SAFETY: `func` is the fn node just built and outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    unsafe {
        let bcode = *(dyad::value(func) as *const DyadPtr).add(FN_BCODE);
        assert!(!bcode.is_null());
    }

    let jit = unsafe { rt.run(call) }.unwrap();

    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

#[test]
fn a_decimal_reads_as_its_exact_rational() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let node = {
        let mut p = Parser::new("3.14", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    // SAFETY: `node` is the rational literal just parsed.
    unsafe {
        assert_eq!(dyad::ty(node), core.rational);
        assert_eq!(read::read_kind(&core, node), read::Read::Rational);
    }

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: as above; a rational value is the address of its bytes.
    let bits = unsafe { rt.run(node) }.unwrap();
    assert_eq!(unsafe { rational::read_at(bits as usize as *const u8) }, (157, 50));
}

#[test]
fn whole_valued_rationals_still_compute() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let node = {
        let mut p = Parser::new("6.0", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `node` is the rational literal just parsed.
    assert_eq!(unsafe { rational::as_number(&core, node, rt.run(node).unwrap()) }, 6);
}

#[test]
fn i32_overflow_matches_between_interpreter_and_jit() {
    // A concrete operand is required: two comptime literals would fold to an exact rational, not wrap.
    let expected = i64::from(2_000_000_000i32.wrapping_add(2_000_000_000));
    diff_var_fn(NumType::I32, 2_000_000_000, "fn () -> i32 ( a + a )", expected);
}

#[test]
fn a_four_parameter_fn_compiles_and_agrees_with_the_interpreter() {
    diff_typed_call(
        "fn (a := i32, b := i32, c := i32, d := i32) -> i32 ( return a + b + c + d )",
        "f(1, 2, 3, 4)",
        10,
    );
}

#[test]
fn compiling_an_uninitialized_read_errors_instead_of_crashing() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let x = hole::build(&mut store, core.unknown, core.i32_, std::ptr::null_mut());
    unsafe { scopes.declare(&mut trie, "x", test_binding(&mut store, core.binding_, x)) }.unwrap();

    let node = {
        let mut p = Parser::new("x", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `node` is the variable reference just parsed.
    assert_eq!(unsafe { rt.run(node) }, Err(crate::run::RunError::NoWholeRead));
    // SAFETY: same node; a hole has no whole read to lower.
    let compiled = unsafe { compile_nullary_i32(&mut rt, &core.lower, node) };
    assert!(matches!(compiled, Err(crate::compile::CompileError::NotLowerable(_))));
}

#[test]
fn plus_is_abstract_and_resolves_to_a_concrete_op() {
    let (mut store, mut trie, core) = new_core();

    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, _a_val) = place(&mut store, &core, core.i32_, &10i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let func = {
        let mut p =
            Parser::new("fn () -> i32 ( a + 20 + 12 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    unsafe {
        let body = *(dyad::value(func) as *const DyadPtr).add(FN_BODY);
        let add = core.ops.arith_leaf(numtype::ArithOp::Add, NumType::I32);
        let mint = arithmetic_mint(&mut store, &trie, &core, "add", core.i32_);
        assert_eq!(added(&core, body), (mint, core.i32_, Some(add)));
    }

    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/body are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` is the fn node just built and outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

#[test]
fn a_whole_file_runs_top_to_bottom_like_a_script() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new(
        "double := fn (x := i32) -> i32 ( x + x ),\npoint := type (a := i32),\ndouble(21)",
        &mut store,
        &mut trie,
        &core,
        scopes,
    );
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    // SAFETY: `root` is the sequence just parsed; its exprs are valid.
    let interp = unsafe { rt.run(root) }.unwrap();
    assert_eq!(interp, 42);

    // SAFETY: the sequence's first expression is the fn declaration.
    let func = unsafe {
        let arr = *(dyad::value(root) as *const DyadPtr);
        let first = crate::identities::array::items(arr)[0];
        declare::declared_of(first)
    };
    // SAFETY: `func` is the fn node just parsed and outlives the calls.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let compiled = unsafe { compile_nullary_i32(&mut rt, &core.lower, root) }.unwrap();
    // SAFETY: the artifacts are alive; the baked storage outlives the call.
    assert_eq!(unsafe { compiled.call(&mut rt) }.unwrap(), 42);
}

#[test]
fn parses_and_runs_bool_literals() {
    let (mut store, mut trie, core) = new_core();

    for (src, expect) in [("true", 1i64), ("false", 0i64)] {
        let node = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        // SAFETY: `node` is the literal just parsed, a use of `true`'s binding.
        unsafe {
            assert_eq!(dyad::ty(core.through(node)), core.bool_);
        }
        let mut rt = Runtime::new(&core, &mut store);
        // SAFETY: `node` is a valid `bool` literal.
        assert_eq!(unsafe { rt.run(node) }.unwrap(), expect);
        // SAFETY: same node; the `bool` lowering bakes its constant.
        let compiled = unsafe { compile_nullary_i32(&mut rt, &core.lower, node) }.unwrap();
        assert_eq!(unsafe { compiled.call(&mut rt) }.unwrap(), expect);
    }
}

/// Diff the interpreter against the JIT on a nullary i32 fn body; both must equal `expect`.
fn diff_nullary_fn(src: &str, expect: i64) {
    let (mut store, mut trie, core) = new_core();

    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/body are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` is the fn node just built and outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, expect, "interpreter: {src}");
    assert_eq!(jit, interp, "jit != interpreter: {src}");
}

/// A result type a relation marks is laid out as the type it marks, so the body's value lands in
/// it as in the plain type, on both tiers (›A type's attributes are one relation node, its type:
/// `x := mut i32 5`; the binding holds none‹ [[R381]]).
#[test]
fn a_result_type_a_relation_marks_is_laid_out_as_the_type_it_marks() {
    diff_nullary_fn("fn () -> mut i32 ( 3 )", 3);
    diff_nullary_fn("fn () -> pub i32 ( 3 + 4 )", 7);
    for tail in ["", "f.compile(), "] {
        assert_eq!(
            run_script(&format!("f := fn () -> mut i64 ( 3 ), {tail}f() + 1")),
            4,
            "{tail:?}"
        );
        assert_eq!(
            run_script(&format!("t := type pub i32, f := fn () -> t ( 5 ), {tail}f()")),
            5,
            "{tail:?}"
        );
        assert_eq!(
            run_script(&format!("f := fn () -> mut i32! ( 3 ), {tail}try f()")),
            3,
            "{tail:?}"
        );
    }
    let (mut store, _trie, core) = new_core();
    // SAFETY: `mut` is a gate word and `i32` a type node, both from this core's store.
    unsafe {
        let mut_ = gate::of_words(&mut store, &core, &[core.mut_]).expect("minted");
        let marked = gate::gated(&mut store, &core, mut_, core.i32_).expect("minted");
        assert_eq!(read::type_under(&core, marked), Some(core.i32_));
        assert_eq!(read::place_layout(&core, marked), read::place_layout(&core, core.i32_));
        assert_eq!(read::carry_of(&core, marked), read::carry_of(&core, core.i32_));
    }
}

/// An `offset` made before `type_mint` stands, as a field in its own file would make one, is
/// one instance per start, and `type_mint` keeps it from then on, as it keeps every early mint.
/// The bytes are ones no carried file lays a field at, so none is kept before.
#[test]
fn an_offset_made_before_type_mint_stands_is_kept_once_it_stands() {
    let (mut store, _trie, core) = new_core();
    let [first, second] = [1_000_003, 1_000_007].map(gate::Start::at_byte);
    let members = core.type_mint.replace(type_mint::Members::unread());
    let early = gate::offset(&mut store, &core, first);
    assert_eq!(gate::offset(&mut store, &core, first), early);
    assert_ne!(gate::offset(&mut store, &core, second), early);
    core.type_mint.set(members);
    type_mint::keep_early(&mut store, &core).expect("`type_mint` keeps the early mints");
    assert_eq!(gate::offset(&mut store, &core, first), early);
}

#[test]
fn subtraction_and_multiplication_match_between_tiers() {
    diff_nullary_fn("fn () -> i32 ( 10 - 3 )", 7);
    diff_nullary_fn("fn () -> i32 ( 2 * 4 )", 8);
    // `*` binds tighter than `+` (14); `-` is left-associative (5).
    diff_nullary_fn("fn () -> i32 ( 2 + 3 * 4 )", 14);
    diff_nullary_fn("fn () -> i32 ( 10 - 3 - 2 )", 5);
}

#[test]
fn minus_and_times_resolve_to_concrete_ops() {
    let (mut store, mut trie, core) = new_core();

    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p =
            Parser::new("fn (a := i32) -> i32 ( a - a * 3 )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    unsafe {
        let body = *(dyad::value(func) as *const DyadPtr).add(FN_BODY);
        let sub = core.ops.arith_leaf(numtype::ArithOp::Sub, NumType::I32);
        assert_eq!(minted(body), (core.minus, Some(core.i32_), Some(sub)));
        let rhs = *(dyad::value(body) as *const DyadPtr).add(1);
        let mul = core.ops.arith_leaf(numtype::ArithOp::Mul, NumType::I32);
        let times = arithmetic_mint(&mut store, &trie, &core, "mul", core.i32_);
        assert_eq!(added(&core, rhs), (times, core.i32_, Some(mul)));
    }
}

#[test]
fn multiplication_overflow_matches_between_interpreter_and_jit() {
    // A concrete operand is required: two comptime literals would fold to an exact rational, not wrap.
    let expected = i64::from(100_000i32.wrapping_mul(100_000));
    diff_var_fn(NumType::I32, 100_000, "fn () -> i32 ( a * a )", expected);
}

#[test]
fn less_than_matches_between_tiers() {
    diff_nullary_fn("fn () -> bool ( 3 < 5 )", 1);
    diff_nullary_fn("fn () -> bool ( 5 < 3 )", 0);
    diff_nullary_fn("fn () -> bool ( 5 < 5 )", 0);
    // `<` binds looser than arithmetic: (2 + 3) < (4 * 2) = 5 < 8 = 1.
    diff_nullary_fn("fn () -> bool ( 2 + 3 < 4 * 2 )", 1);
}

#[test]
fn an_operation_starts_the_word_at_its_side_that_is_not_built_yet() {
    // `==` is built before `not`, finds it unbuilt to its right and starts it.
    assert_eq!(run_script("a := true, b := false, c := a == not b, c"), 1);
    diff_nullary_fn("fn () -> bool ( a := true, b := false, a == not b )", 1);
}

#[test]
fn a_bare_for_body_reads_as_a_bracketed_one() {
    // The range is the first node after `in`; the body is built in the loop's scope.
    assert_eq!(run_script("x := mut i32 0, for i in 0..3 x = x + i, x"), 3);
    assert_eq!(run_script("x := mut i32 0, for i in 0..3 (x = x + i), x"), 3);
    assert_eq!(run_script("x := mut i32 0, n := i32 3, for i in 0..n + 1 x = x + i, x"), 6);
    assert_eq!(run_script("x := mut i32 0, for i in 0..6..2 x = x + i, x"), 6);
    assert_eq!(run_script("x := mut i32 0, for 0..3 x = x + 1, x"), 3);
    diff_nullary_fn("fn () -> i32 ( y := mut i32 0, for i in 0..4 y = y + i, y )", 6);
}

#[test]
fn move_is_built_after_if_and_return() {
    // A bare arm starts `move` as its own, so the else arm finds the name alive.
    assert_eq!(
        run_script("a := try alloc 1 of i32 7, c := mut i32 0, d := mut i32 0, if c == 1 move a else (d = a@), d"),
        7
    );
    assert_eq!(
        run_script("a := try alloc 1 of i32 7, c := mut i32 1, b := if c == 1 move a else (try alloc 1 of i32 8), b@"),
        7
    );
    // `return` finds `move` unbuilt to its right and starts it.
    assert_eq!(
        run_script(
            "mk := fn () -> (own @i32)! ( p := try alloc 1 of i32 7, return move p ), q := try mk(), q@"
        ),
        7
    );
}

#[test]
fn address_comparison_and_negation_stand_in_the_order() {
    // `&` is built at discovery after the reads after its node, so `=` takes `&x` whole.
    for (src, want) in [
        ("x := i32 5, p := &x, q := &p@, q@", 5),
        ("w := fn (n := i32) -> i32 ( n + 1 ), p := &w(7), p@", 8),
        ("q := i32 7, p := &(q), p@", 7),
        ("p := &i32 7, p@", 7),
    ] {
        assert_eq!(run_script(src), want, "{src}");
    }
    assert_eq!(script_parse_err("x := i32 5, &x = 3"), ParseError::BadAssignTarget);
    // The comparisons are one rank, built from the left.
    assert_eq!(run_script("a := i32 1, b := i32 2, a < b == true"), 1);
    assert_eq!(
        script_parse_err("a := i32 1, b := i32 2, true == a < b"),
        ParseError::UnsupportedOperands
    );
    // A negating `-` is built before `*`, and a number type takes it only bracketed.
    assert_eq!(run_script("y := i32 3, -y * 2"), -6);
    diff_nullary_fn("fn () -> i32 ( m := i32 3, i32 (-m) * 2 + 1 )", -5);
}

#[test]
fn less_than_is_abstract_and_resolves_to_lt_i32() {
    let (mut store, mut trie, core) = new_core();

    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("fn (a := i32) -> bool ( a < 5 )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    unsafe {
        let body = *(dyad::value(func) as *const DyadPtr).add(FN_BODY);
        let lt = core.ops.cmp_leaf(numtype::CmpOp::Lt, NumType::I32);
        assert_eq!(minted(body), (core.lt, Some(core.bool_), Some(lt)));
    }
}

#[test]
fn comparison_siblings_match_between_tiers() {
    diff_nullary_fn("fn () -> bool ( 5 > 3 )", 1);
    diff_nullary_fn("fn () -> bool ( 3 > 5 )", 0);
    diff_nullary_fn("fn () -> bool ( 5 > 5 )", 0);
    diff_nullary_fn("fn () -> bool ( 4 == 4 )", 1);
    diff_nullary_fn("fn () -> bool ( 4 == 5 )", 0);
    diff_nullary_fn("fn () -> bool ( 3 <= 3 )", 1);
    diff_nullary_fn("fn () -> bool ( 4 <= 3 )", 0);
    diff_nullary_fn("fn () -> bool ( 2 <= 3 )", 1);
    diff_nullary_fn("fn () -> bool ( 3 >= 3 )", 1);
    diff_nullary_fn("fn () -> bool ( 2 >= 3 )", 0);
    diff_nullary_fn("fn () -> bool ( 4 >= 3 )", 1);
    diff_nullary_fn("fn () -> bool ( 4 != 5 )", 1);
    diff_nullary_fn("fn () -> bool ( 4 != 4 )", 0);
    diff_nullary_fn("fn () -> bool ( 0 - 1 < 0 )", 1);
    diff_nullary_fn("fn () -> bool ( 2 + 3 == 10 - 5 )", 1);
}

#[test]
fn comparison_siblings_are_bool_conditions_for_if() {
    diff_nullary_fn("fn () -> i32 ( if (5 > 3) (100) else (200) )", 100);
    diff_nullary_fn("fn () -> i32 ( if (2 == 3) (100) else (200) )", 200);
    diff_nullary_fn("fn () -> i32 ( if (3 <= 3) (100) else (200) )", 100);
    diff_nullary_fn("fn () -> i32 ( if (3 >= 4) (100) else (200) )", 200);
    diff_nullary_fn("fn () -> i32 ( if (7 != 7) (100) else (200) )", 200);
}

#[test]
fn an_if_needs_no_brackets_in_both_tiers() {
    diff_nullary_fn("fn () -> i32 ( if 5 > 3 100 else 200 )", 100);
    diff_nullary_fn("fn () -> i32 ( if 2 == 3 100 else if 3 == 3 300 else 200 )", 300);
    diff_nullary_fn("fn () -> i32 ( if 2 == 3 (100) else if 3 > 4 (300) else 200 )", 200);
    let chain = "fn (n := i32) -> i32 ( if n > 2 7 else if n > 0 (1) else 0 )";
    diff_typed_call(chain, "f(5)", 7);
    diff_typed_call(chain, "f(1)", 1);
    diff_typed_call(chain, "f(0)", 0);
    diff_typed_call("fn (n := i32) -> i32 ( if n > 2 return 7, n + 1 )", "f(5)", 7);
    diff_typed_call("fn (n := i32) -> i32 ( if n > 2 return 7, n + 1 )", "f(1)", 2);
    let assign = "fn (n := i32) -> i32 ( k := mut i32 0, if n > 2 k = 1 else k = 2, k )";
    diff_typed_call(assign, "f(5)", 1);
    diff_typed_call(assign, "f(1)", 2);
    // A bare `else` binds to the nearest `if`.
    diff_typed_call("fn (n := i32) -> i32 ( if n > 0 if n > 5 1 else 2 else 3 )", "f(3)", 2);
}

#[test]
fn an_if_condition_is_its_first_complete_expression() {
    assert_eq!(run_script("m := mut type, m = ?, if m != ? (1) else (2)"), 2);
    assert_eq!(run_script("m := mut type, m = i32, if m != ? 1 else 2"), 1);
    // A type takes the `(` after it, so a compared type gets brackets around the condition
    // (›A call stays a call in a condition, and `while` reads as `if`‹ [[R266]]).
    assert_eq!(run_script("x := i32 1, if (x:type == scope) (10) else (20)"), 20);
    assert_eq!(run_script("x := i32 1, if (x:type == i32) (10) else (20)"), 10);
    assert_eq!(run_script("x := i32 1, p := &x, if (p:type == @i32) (10) else (20)"), 10);
    assert_eq!(
        script_parse_err("x := i32 1, p := &x, if p:type == @i32 (10) else (20)"),
        ParseError::TypeMismatch
    );
    // A value word is still the type's, and a condition not yet complete keeps its `(`.
    assert_eq!(run_script("x := i32 1, if x == i32 1 (10) else (20)"), 10);
    assert_eq!(run_script("f := fn (a := i32) -> i32 (a), if f(1) == 1 (10) else (20)"), 10);
    assert_eq!(run_script("x := i32 1, if not (x == 2) (10) else (20)"), 10);
    // The identity left of a `(` decides: a fn value takes it as its call, a type right of
    // `+` as its conversion.
    let f = "f := fn (a := i32) -> i32 (a), ";
    assert_eq!(run_script(&format!("{f}if 1 == f(1) (10) else (20)")), 10);
    assert_eq!(run_script(&format!("{f}if 1 == f(2) (10) else (20)")), 20);
    assert_eq!(run_script(&format!("{f}if 1 == (f(1)) (10) else (20)")), 10);
    assert_eq!(run_script(&format!("{f}if 1 == f(2) 10 else if 2 == f(2) 30 else 20")), 30);
    assert_eq!(run_script("x := i32 1, if x + i32 (1) == 2 (10) else (20)"), 10);
    // Anything yielding a bool is a condition; a complete one that does not is refused.
    let b = "b := fn (a := i32) -> bool (a == 1), ";
    assert_eq!(run_script(&format!("{b}if b(1) (10) else (20)")), 10);
    assert_eq!(run_script(&format!("{b}if not b(2) 10 else 20")), 10);
    assert_eq!(
        script_parse_err(&format!("{f}if f(1) (10) else (20)")),
        ParseError::NonBoolCondition
    );
    // Bare bodies on their own lines, as identities/array.logos writes them.
    assert_eq!(run_script("x := i32 1,\nif (not x:type == i32)\n    abort «not i32»,\n5"), 5);
    assert!(run_script_result("x := i32 1,\nif (x:type == i32)\n    abort «is i32»,\n5").is_err());
    // A bare branch is a scope, as a bracket is.
    assert!(matches!(script_parse_err("x := i32 1, if x == 1 y := 2, y"), ParseError::Resolve(_)));
    assert_eq!(script_parse_err("if 1 == 1 else 2"), ParseError::Empty);
}

#[test]
fn a_call_in_a_bare_condition_matches_between_tiers() {
    let src = "f := fn (a := i32) -> i32 (a),\n\
        g := fn (x := i32) -> i32 ( if 1 == f(x) (10) else if f(x) == 2 30 else (20) ),\n\
        before := g(1) * 100 + g(2),\n\
        g.compile(),\n\
        before * 10000 + g(1) * 100 + g(2)";
    assert_eq!(run_script(src), 10_30_10_30);
}

/// `≈` written in Logos, ranked with `==`: its record says it reads a left operand, and
/// its node's function yields a bool.
fn logos_comparison(field: &str, rank: &str) -> String {
    format!(
        "≈ := type (\n\
            lhs := {field},\n\
            rhs := {field},\n\
            output_type := type,\n\
            run := static pub fn () -> output_type ( lhs == rhs ),\n\
            parse_rank := static pub ({rank}),\n\
            parse := static pub fn (tape := parsing_tape) -> void! (\n\
                tape[0].type = ≈, tape[0].lhs = tape[-1],\n\
                tape[0].rhs = tape[1],\n\
                tape[0].output_type = bool,\n\
                ,\n\
                tape.is_constructed[0] = true,\n\
                tape.remove(1),\n\
                tape.remove(-1)\n\
            )\n\
        ),\n"
    )
}

#[test]
fn a_comparison_written_in_logos_ends_a_bare_condition() {
    let eq = logos_comparison("i32", "==.parse_rank");
    assert_eq!(run_script(&format!("{eq}x := i32 3, if x ≈ 3 (10) else (20)")), 10);
    assert_eq!(run_script(&format!("{eq}x := i32 3, if x ≈ 4 10 else 20")), 20);
    let g = "g := fn (y := i32) -> i32 ( n := mut i32 0, while not n ≈ y n = n + 1, n ),\n";
    assert_eq!(run_script(&format!("{eq}{g}before := g(4), g.compile(), before * 10 + g(4)")), 44);
    let types = logos_comparison("type", "==.parse_rank");
    assert_eq!(run_script(&format!("{types}x := i32 1, if (x:type ≈ i32) (10) else (20)")), 10);
    assert_eq!(run_script(&format!("{types}x := i32 1, if (x:type ≈ scope) (10) else (20)")), 20);
}

/// A type standing right of an infix ranked outside the comparisons takes the `(` after it, as
/// right of `+`, so `i32 (10)`, no type, lands in the field `rhs := type`.
#[test]
fn a_type_right_of_an_infix_outside_the_comparisons_takes_its_bracket() {
    let plus_ranked = logos_comparison("type", "+.parse_rank");
    assert_eq!(
        script_parse_err(&format!("{plus_ranked}x := i32 1, if x:type ≈ i32 (10) else (20)")),
        ParseError::BadDeclaredType
    );
    assert_eq!(
        run_script(&format!("{plus_ranked}x := i32 1, if (x:type ≈ i32) (10) else (20)")),
        10
    );
}

#[test]
fn a_while_body_needs_no_brackets() {
    assert_eq!(run_script("i := mut i32 0, while i < 5 i = i + 1, i"), 5);
    assert_eq!(run_script("i := mut i32 0, while i < 5 (i = i + 1), i"), 5);
    assert_eq!(run_script("i := mut i32 0, while (i < 5) (i = i + 1), i"), 5);
    let f = "f := fn (a := i32) -> i32 (a), ";
    assert_eq!(run_script(&format!("{f}i := mut i32 0, while f(i) < 5 i = i + 1, i")), 5);
    assert_eq!(run_script(&format!("{f}i := mut i32 0, while 5 > f(i) (i = i + 2), i")), 6);
    // Nested, and a bare `while` as a bare `if` branch ending at the `else`.
    assert_eq!(
        run_script(
            "i := mut i32 0, n := mut i32 0,\n\
             while i < 3 (i = i + 1, j := mut i32 0, while j < 2 j = j + 1, n = n + j), n"
        ),
        6
    );
    assert_eq!(run_script("i := mut i32 0, if i == 0 while i < 3 i = i + 1 else i = 9, i"), 3);
    assert_eq!(script_parse_err("while 1 2"), ParseError::NonBoolCondition);
    diff_nullary_fn("fn () -> i32 ( i := mut i32 0, while i < 5 i = i + 1, i )", 5);
    diff_nullary_fn(
        "fn () -> i32 ( a := mut i32 0, i := mut i32 0, while i < 5 ( a = a + i, i = i + 1 ), a )",
        10,
    );
}

#[test]
fn comparison_siblings_resolve_to_their_concrete_ops() {
    let (mut store, mut trie, core) = new_core();

    use numtype::CmpOp;
    let cases: [(&str, DyadPtr, DyadPtr); 5] = [
        ("fn (a := i32) -> bool ( a > 2 )", core.gt, core.ops.cmp_leaf(CmpOp::Gt, NumType::I32)),
        ("fn (a := i32) -> bool ( a == 2 )", core.eq, core.ops.cmp_leaf(CmpOp::Eq, NumType::I32)),
        ("fn (a := i32) -> bool ( a <= 2 )", core.le, core.ops.cmp_leaf(CmpOp::Le, NumType::I32)),
        ("fn (a := i32) -> bool ( a >= 2 )", core.ge, core.ops.cmp_leaf(CmpOp::Ge, NumType::I32)),
        ("fn (a := i32) -> bool ( a != 2 )", core.ne, core.ops.cmp_leaf(CmpOp::Ne, NumType::I32)),
    ];
    for (src, abstract_op, concrete) in cases {
        let func = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        // SAFETY: `func` is the fn node just parsed.
        unsafe {
            let body = *(dyad::value(func) as *const DyadPtr).add(FN_BODY);
            assert_eq!(minted(body), (abstract_op, Some(core.bool_), Some(concrete)), "`{src}`");
        }
    }
}

#[test]
fn an_operation_mints_once_per_set_of_field_types() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "x := i32 3, a := x + i32 1, b := x + 2, c := x + i64 2, x * i32 1";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    // SAFETY: `root` is the sequence just parsed into `store`, which is alive.
    unsafe {
        let lines = scope::exprs_of(root).unwrap();
        let [one, two, wide] = [lines[1], lines[2], lines[3]].map(|l| declare::rhs_of(l));
        let times = lines[4];
        let add = |nt| core.ops.arith_leaf(numtype::ArithOp::Add, nt);
        // `2` converts to `i32` where it lands, so both lines are nodes of one mint.
        assert_eq!(dyad::ty(one), dyad::ty(two));
        let mint = arithmetic_mint(&mut store, &trie, &core, "add", core.i32_);
        assert_eq!(added(&core, one), (mint, core.i32_, Some(add(NumType::I32))));
        // `x` lies inside `i64`: the mint is `+`'s for `i64`, its `lhs` the conversion of `x`.
        let i64_ = core.numtypes[NumType::I64 as usize];
        let wide_mint = arithmetic_mint(&mut store, &trie, &core, "add", i64_);
        assert_eq!(added(&core, wide), (wide_mint, i64_, Some(add(NumType::I64))));
        let conversion = minted(operands(wide).0);
        assert_eq!(conversion, (core.convert, Some(i64_), Some(core.ops.convert_)));
        assert_eq!(mint::key_of(dyad::ty(operands(wide).0)), Some(&[core.i32_, i64_][..]));
        assert_ne!(dyad::ty(one), dyad::ty(times));
        // The mint declares its operands as its fields, and nothing else.
        assert_eq!(array::items(meta::record_fields_of(mint)).len(), 2);
        assert_eq!(meta::op_slot_of(mint), None);
        assert_eq!(meta::output_slot_of(mint), None);
    }
}

#[test]
fn assignment_mints_once_per_place_type() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "x := mut i32 0, y := mut i32 1, x = 9, y = x, d := mut f64 0.0, d = 2";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    // SAFETY: `root` is the sequence just parsed into `store`, which is alive.
    unsafe {
        let lines = scope::exprs_of(root).unwrap();
        let put = |nt| core.ops.put_leaf(super::read::Carry::Word(nt));
        let i32_write = dyad::ty(lines[2]);
        assert_eq!(minted(lines[2]), (core.assign, Some(core.void_), Some(put(NumType::I32))));
        // A declaration's first write and every later one over an `i32` place are one mint.
        for write in
            [super::declare::declared_of(lines[0]), super::declare::declared_of(lines[1]), lines[3]]
        {
            assert_eq!(dyad::ty(write), i32_write);
        }
        assert_eq!(minted(lines[5]), (core.assign, Some(core.void_), Some(put(NumType::F64))));
        assert_ne!(dyad::ty(lines[5]), i32_write);
        // The node holds its place and its value and nothing else.
        assert_eq!(meta::arity_of(i32_write), 2);
        assert_eq!(meta::op_slot_of(i32_write), None);
    }
}

#[test]
fn a_write_through_a_pointer_or_a_call_place_is_a_node_of_the_mint_a_name_writes_with() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src =
        "x := mut i32 0, a := try alloc 2 of mut i32 3, get := fn (p := @ mut i32) -> i32 ( p@ ), \
               x = 9, a@ = 4, (a + 1)@ = 5, get(a) = 6";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    // SAFETY: `root` is the sequence just parsed into `store`, which is alive.
    unsafe {
        let lines = scope::exprs_of(root).unwrap();
        let name_write = dyad::ty(lines[3]);
        for write in &lines[4..7] {
            assert_eq!(dyad::ty(*write), name_write);
            assert_eq!(dyad::ty(super::operands(*write).0), core.deref_);
        }
    }
}

#[test]
fn logical_operators_match_between_tiers() {
    diff_nullary_fn("fn () -> bool ( true and true )", 1);
    diff_nullary_fn("fn () -> bool ( true and false )", 0);
    diff_nullary_fn("fn () -> bool ( false and true )", 0);
    diff_nullary_fn("fn () -> bool ( false and false )", 0);
    diff_nullary_fn("fn () -> bool ( true or true )", 1);
    diff_nullary_fn("fn () -> bool ( true or false )", 1);
    diff_nullary_fn("fn () -> bool ( false or true )", 1);
    diff_nullary_fn("fn () -> bool ( false or false )", 0);
    diff_nullary_fn("fn () -> bool ( not (true) )", 0);
    diff_nullary_fn("fn () -> bool ( not (false) )", 1);
    diff_nullary_fn("fn () -> bool ( 1 < 2 and 3 < 4 )", 1);
    diff_nullary_fn("fn () -> bool ( 1 < 2 and 3 > 4 )", 0);
    diff_nullary_fn("fn () -> bool ( 1 > 2 or 3 < 4 )", 1);
    diff_nullary_fn("fn () -> bool ( not (1 < 2) )", 0);
    // Comparisons bind tighter than `and`, which binds tighter than `or`.
    diff_nullary_fn("fn () -> bool ( 1 < 2 and 3 > 4 or 5 < 6 )", 1);
    diff_nullary_fn("fn () -> bool ( not (1 < 2) or not (3 < 4) )", 0);
    diff_nullary_fn("fn () -> i32 ( if (1 < 2 and 3 < 4) (100) else (200) )", 100);
}

#[test]
fn logical_operators_run_both_sides_on_the_interpreter() {
    // Observed via a right operand that errors although the left side decides.
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let y = hole::build(&mut store, core.unknown, core.i32_, std::ptr::null_mut());
        unsafe { s.declare(&mut trie, "y", test_binding(&mut store, core.binding_, y)) }.unwrap();
    }
    let mut rt = Runtime::new(&core, &mut store);

    let bad = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("y < 1", rt.store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    assert_eq!(unsafe { rt.run(bad) }, Err(crate::run::RunError::NoWholeRead));

    let and_sc = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("false and y < 1", rt.store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    assert_eq!(unsafe { rt.run(and_sc) }, Err(crate::run::RunError::NoWholeRead));

    let or_sc = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("true or y < 1", rt.store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    assert_eq!(unsafe { rt.run(or_sc) }, Err(crate::run::RunError::NoWholeRead));
}

#[test]
fn logical_operators_reject_non_bool_operands() {
    for src in ["true and 1", "1 or false", "not (1)", "1 xor 2", "true implies 1"] {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
        assert_eq!(
            p.parse_expression(),
            Err(crate::parse::ParseError::NonBoolOperands),
            "`{src}` should be rejected",
        );
    }
}

#[test]
fn not_takes_a_bare_operand() {
    let (mut store, mut trie, core) = new_core();
    for src in ["not true", "not (true)"] {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
        let node = p.parse_expression().unwrap();
        // SAFETY: `node` is the folded bool literal just built.
        assert_eq!(
            unsafe { crate::parse::bool_literal_value(&core, node) },
            Some(false),
            "`{src}`"
        );
    }
}

#[test]
fn if_with_bool_literal_conditions_match_between_tiers() {
    diff_nullary_fn("fn () -> i32 ( if (true) (100) else (200) )", 100);
    diff_nullary_fn("fn () -> i32 ( if (false) (100) else (200) )", 200);
    diff_nullary_fn("fn () -> i32 ( if (0 < 1) (100) else (200) )", 100);
    diff_nullary_fn("fn () -> i32 ( if (1 < 0) (100) else (200) )", 200);
}

#[test]
fn if_over_a_parameter_matches_between_tiers() {
    for (arg, expect) in [(0i64, 100i64), (5, 200)] {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");

        let func = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let mut p = Parser::new(
                "fn (n := mut i32) -> i32 ( if (n < 1) (100) else (200) )",
                &mut store,
                &mut trie,
                &core,
                s,
            );
            p.parse_expression().unwrap()
        };
        let call = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            unsafe { s.declare(&mut trie, "f", test_binding(&mut store, core.binding_, func)) }
                .unwrap();
            let src = format!("f({arg})");
            let mut p = Parser::new(&src, &mut store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        let mut rt = Runtime::new(&core, &mut store);
        // SAFETY: `call`/`func`/body are valid nodes just parsed.
        let interp = unsafe { rt.run(call) }.unwrap();
        // SAFETY: `func` is the fn node just built and outlives the call.
        unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
        let jit = unsafe { rt.run(call) }.unwrap();
        assert_eq!(interp, expect, "interpreter n={arg}");
        assert_eq!(jit, interp, "jit != interpreter n={arg}");
    }
}

#[test]
fn if_with_a_non_bool_condition_is_rejected() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);

    let mut p =
        Parser::new("fn () -> i32 ( if (1) (100) else (200) )", &mut store, &mut trie, &core, s);
    assert_eq!(p.parse_expression(), Err(crate::parse::ParseError::NonBoolCondition));
}

#[test]
fn nested_if_matches_between_tiers() {
    diff_nullary_fn("fn () -> i32 ( if (true) ( if (false) (1) else (2) ) else (3) )", 2);
}

#[test]
fn else_less_if_is_a_unit_statement_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &41i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();
    let func = {
        let mut p = Parser::new(
            "fn () -> void ( if (a < 100) (a = a + 1) )",
            &mut store,
            &mut trie,
            &core,
            scopes,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`a` are valid nodes just built in `store`.
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0, "unit (interpreted)");
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 42);
    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 100) };
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0);
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 100);
    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 41) };
    // SAFETY: `func`/`a` live in `store`, which outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0, "unit (compiled)");
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 42);
    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 100) };
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0);
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 100);
}

#[test]
fn else_less_if_in_a_void_fn_yields_unit_both_tiers() {
    diff_typed_call("fn (c := i32) -> void ( if (c < 1) ((42).free()) )", "f(0)", 0);
    diff_typed_call("fn (c := i32) -> void ( if (c < 1) ((42).free()) )", "f(5)", 0);
    assert_eq!(parse_err("fn (c := i32) -> void ( if (c < 1) (42) )"), ParseError::VoidBodyGives);
}

#[test]
fn a_scope_gives_the_value_of_the_first_line_that_gives_one_both_tiers() {
    diff_nullary_fn("fn () -> i32 ( ((9)) )", 9);
    diff_nullary_fn("fn () -> i32 ( x := i32 3, ( x + 1, # «done» ) )", 4);
    // An `if`, a loop and a block pass out a value given inside them.
    let pick = "fn (c := i32) -> i32 ( x := (if (c == 1) (i32 1), i32 2), x )";
    diff_typed_call(pick, "f(1)", 1);
    diff_typed_call(pick, "f(0)", 2);
    diff_nullary_fn("fn () -> i32 ( for i in 0..10 ( if i * i > 20 (i) ), 0 )", 5);
    diff_nullary_fn("fn () -> i32 ( for i in 0..3 ( if i > 5 (i) ), 7 )", 7);
    diff_nullary_fn(
        "fn () -> i32 ( k := mut i32 0, while (k < 10) ( k = k + 1, if (k * k > 10) (k) ), 0 )",
        4,
    );
    diff_nullary_fn(
        "fn () -> i32 ( for i in 0..5 ( for j in 0..5 ( if i * j == 6 (i * 10 + j) ) ), 0 )",
        23,
    );
    diff_nullary_fn("fn () -> i32 ( ( k := i32 2, ( if (k > 1) (k * 3) ) ), 0 )", 6);
    // A body every way out of which is a `return` closes on the function's result type.
    let both = "fn (c := i32) -> i64 ( if (c > 0) (return i64 5) else (return i64 6) )";
    diff_typed_call(both, "f(1)", 5);
    diff_typed_call(both, "f(0)", 6);
    // The lines of an array are data its reader takes, each kept.
    assert_eq!(
        run_script("import file «identities/array.logos», a := array i32 [1, 2, 3], a[2]"),
        3
    );
}

#[test]
fn a_line_after_one_that_always_gives_or_leaves_is_refused() {
    for src in ["x := (4, 5), x", "5, y := i32 1", "x := ( y := i32 1, (2), 3 ), x"] {
        assert_eq!(script_parse_err(src), ParseError::LineAfterValue, "{src}");
    }
    assert_eq!(parse_err("fn () -> i32 ( i32 4, i32 5 )"), ParseError::LineAfterValue);
    assert_eq!(
        parse_err("fn (c := i32) -> i32 ( if (c > 0) (1) else (2), 3 )"),
        ParseError::LineAfterValue
    );
    assert_eq!(parse_err("fn () -> i32 ( return 1, 2 )"), ParseError::LineAfterLeave);
    assert_eq!(
        parse_err("fn () -> i32 ( g := fn () -> i32 ( 7 ), f := fn () -> void ( g() ), 1 )"),
        ParseError::VoidBodyGives
    );
    assert_eq!(parse_err("x := for i in 0..3 (i)"), ParseError::StatementAsValue);
    // A `{ … }` gives the scope itself, so a line in it has nowhere to give a value.
    assert_eq!(parse_err("m := { a := i32 1, 5 }"), ParseError::KeptScopeGives);
    assert_eq!(run_script("m := { a := i32 1, (5).free(), b := pub i32 2 }, m.b"), 2);
    // A value nobody wants is thrown away, and the next line runs.
    assert_eq!(run_script("(5).free(), y := i32 1, y"), 1);
    // A `T!` is refused where it stands, and `.free()` refuses it: its error must be handled.
    let half = "half := fn (n := i32) -> i32! ( n / 2 )";
    for tail in ["half(8), y := i32 1", "g := fn () -> void ( half(8) )", "m := { half(8) }"] {
        let src = format!("{half}, {tail}");
        assert_eq!(script_parse_err(&src), ParseError::FallibleUnread, "{src}");
    }
    let src = format!("{half}, half(8).free(), 1");
    assert_eq!(script_parse_err(&src), ParseError::FreeOfFallible, "{src}");
}

#[test]
fn an_else_less_if_is_rejected_in_value_positions() {
    assert_eq!(parse_err("y := if (1 < 2) (1)"), ParseError::MissingElse);
    // `+` is handed the side as `void` and refuses it in its own words.
    assert_eq!(parse_err("( if (1 < 2) (1) ) + 1"), no_value_side());
    // A block whose one line gives on some paths only can end without a value.
    assert_eq!(parse_err("fn () -> i32 ( if (1 < 2) (1) )"), ParseError::EndsWithoutValue);
    assert_eq!(parse_err("( k := i32 1, if (1 < 2) (1) ) + 1"), ParseError::EndsWithoutValue);
}

#[test]
fn every_arm_of_an_if_whose_value_is_used_gives_one_type() {
    let f = |body: &str| format!("fn (c := bool) -> i32 ( {body}, i32 0 )");
    for (body, error) in [
        ("x := if c (i32 1) else (i64 2)", ParseError::ArmsDiffer),
        ("x := if c (i32 1) else (0)", ParseError::ArmsDiffer),
        ("x := (if c (i32 1) else (i64 2)) + 1", ParseError::ArmsDiffer),
        ("x := i32 (if c (i32 1) else (i64 2))", ParseError::NumberMayLose),
        ("x := if c (i32 1) else if c (i32 2) else (i64 3)", ParseError::ArmsDiffer),
        ("x := if c (i32 1) else if c (2) else (3)", ParseError::ArmsDiffer),
        ("x := if c (return 1) else (i32 2)", ParseError::ArmGivesNothing),
        ("x := if c (i32 1) else (y := mut i32 2, y = 3)", ParseError::ArmGivesNothing),
        ("x := if c (1) else (abort «no»)", ParseError::ArmGivesNothing),
        // An arm that gives nothing decides before a sibling whose arms differ, either order.
        ("x := if c (if c (i32 1) else (i64 2)) else (print «b»)", ParseError::ArmGivesNothing),
        ("x := if c (print «b») else (if c (i32 1) else (i64 2))", ParseError::ArmGivesNothing),
        // An arm is refused for its own reason, as a block's line that gives is.
        ("x := if c (y := i32 1, if c (5)) else (i32 2)", ParseError::EndsWithoutValue),
        ("x := mut i32 1, x = if c (2)", ParseError::MissingElse),
        ("x := if c (i32 1) else if c (i32 2)", ParseError::MissingElse),
        // A block's value is what its lines that give one give, refused for their reason.
        ("x := ( y := i32 1, if c (i32 1) else (i64 2) )", ParseError::ArmsDiffer),
        ("x := ( y := i32 1, if c (5) )", ParseError::EndsWithoutValue),
        ("x := ( if c (i32 1), i64 2 )", ParseError::ArmsDiffer),
    ] {
        assert_eq!(parse_err(&f(body)), error, "{body}");
    }
    for body in [
        "x := if c (1) else (2)",
        "x := if c (i32 1) else (i32 2)",
        "x := if c (i32 1) else if c (i32 2) else (i32 3)",
        // A nested `if`'s plain numbers are read as its arms, not as what it hands on.
        "x := if c (1) else if c (2) else (3)",
        "x := if c (1) else (print «a», if c (2) else (3))",
        "x := if c (y := i32 1, y) else (i32 2)",
        "if c (return 1) else (y := mut i32 2, y = 3)",
        // A `.` reads the `if` node and uses no arm's value.
        "x := (if c (i32 1) else (i64 2)):type == if",
    ] {
        assert_eq!(parses(&f(body)), Ok(()), "{body}");
    }
    // Each `alloc` mints its own owning `@i32`, one type with the other.
    let made = "fn (c := bool) -> i32! \
                ( x := if c (try alloc 1 of i32 5) else (try alloc 1 of i32 6), i32 0 )";
    assert_eq!(parses(made), Ok(()), "{made}");
}

#[test]
fn the_else_binds_to_the_outer_if_across_a_bracketed_branch() {
    // Were the `else` the inner if's, nothing would run and `a` would stay 5.
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &5i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();
    let func = {
        let mut p = Parser::new(
            "fn () -> void ( if (a < 1) ( if (a < 1) (a = a + 1) ) else (a = a + 2) )",
            &mut store,
            &mut trie,
            &core,
            scopes,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`a` are valid nodes just built in `store`.
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0);
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 7);
    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 5) };
    // SAFETY: `func`/`a` live in `store`, which outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 0);
    assert_eq!(unsafe { std::ptr::read_unaligned(a_val as *const i32) }, 7);
}

#[test]
fn assignment_commits_a_literal_to_the_targets_type() {
    diff_var_fn(NumType::I64, 0, "fn () -> i64 ( a = 5000000000, a )", 5_000_000_000);
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let (a, _a_val) = place(&mut store, &core, core.i32_, &0i32.to_ne_bytes());
    unsafe { s.declare(&mut trie, "a", a) }.unwrap();
    let mut p = Parser::new("a = 3.5", &mut store, &mut trie, &core, s);
    assert_eq!(p.parse_expression(), Err(ParseError::UncomputableLiteral));
}

#[test]
fn compiled_calls_between_compiled_functions_are_width_general() {
    // 2e9 * 3 crosses i32, so an i32-assuming boundary would truncate.
    let (mut store, mut trie, core) = new_core();

    let mul = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i64, y := i64) -> i64 ( x * y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let outer = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "mul", test_binding(&mut store, core.binding_, mul)) }
            .unwrap();
        let mut p =
            Parser::new("fn () -> i64 ( mul(2000000000, 3) )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(outer);

    // SAFETY: `mul` is the fn node just built and outlives every call.
    unsafe { compile_fn(&mut Runtime::new(&core, &mut store), &core.lower, mul) }.unwrap();
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`outer` are valid nodes; the callee's artifact is alive.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `outer` is the fn node just built; both artifacts stay alive.
    unsafe { compile_fn(&mut rt, &core.lower, outer) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();

    assert_eq!(interp, 6_000_000_000, "interpreter over compiled callee");
    assert_eq!(jit, interp, "fully compiled chain != oracle");
}

#[test]
fn compiled_calls_pass_floats_across_the_boundary() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, _a_val) = place(
        &mut store,
        &core,
        core.numtypes[NumType::F64 as usize],
        &2.5f64.to_bits().to_ne_bytes(),
    );
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();

    let g = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p =
            Parser::new("fn (x := f64) -> f64 ( x + 0.5 )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    unsafe { scopes.declare(&mut trie, "g", test_binding(&mut store, core.binding_, g)) }.unwrap();
    let outer = {
        let mut p = Parser::new("fn () -> f64 ( g(a) )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(outer);

    // SAFETY: `g` is the fn node just built and outlives every call.
    unsafe { compile_fn(&mut Runtime::new(&core, &mut store), &core.lower, g) }.unwrap();
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`outer`/`a` are valid nodes; the callee's artifact is alive.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `outer` is the fn node just built; both artifacts stay alive.
    unsafe { compile_fn(&mut rt, &core.lower, outer) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();

    assert_eq!(interp, 3.0f64.to_bits() as i64, "interpreter over compiled callee");
    assert_eq!(jit, interp, "fully compiled chain != oracle");
}

#[test]
fn compiled_self_recursion_is_width_general() {
    let (mut store, mut trie, core) = new_core();

    let s_fn = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "s := fn (n := i64) -> i64 ( if (n < 1) (2000000000 + 2000000000) else (s(n - 1)) )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    // SAFETY: `s_fn` is the declare node just parsed.
    let s_fn = unsafe { declare::declared_of(s_fn) };

    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("s(3)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call` applies the bound `s` to a literal.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `s_fn` is the fn node just built and outlives every call.
    unsafe { compile_fn(&mut rt, &core.lower, s_fn) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 4_000_000_000, "interpreter");
    assert_eq!(jit, interp, "compiled recursion != interpreter");
}

#[test]
fn compiled_call_with_wrong_arity_refuses_to_compile() {
    let (mut store, mut trie, core) = new_core();

    let add = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i32, y := i32) -> i32 ( x + y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    // SAFETY: `add` is the fn node just built.
    unsafe { compile_fn(&mut Runtime::new(&core, &mut store), &core.lower, add) }.unwrap();
    let outer = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "add", test_binding(&mut store, core.binding_, add)) }
            .unwrap();
        let mut p = Parser::new("fn () -> i32 ( add(40) )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    // SAFETY: `outer` is the fn node just built.
    let result = unsafe { compile_fn(&mut Runtime::new(&core, &mut store), &core.lower, outer) };
    assert!(matches!(result, Err(crate::compile::CompileError::ArityMismatch)));
}

#[test]
fn call_arguments_commit_to_parameter_types() {
    diff_typed_call("fn (x := i64) -> i64 ( x )", "f(3000000000)", 3_000_000_000);
    diff_typed_call("fn (x := f64) -> f64 ( x + 0.5 )", "f(2.5)", 3.0f64.to_bits() as i64);
}

#[test]
fn an_argument_that_does_not_fit_its_parameter_is_rejected() {
    let (mut store, mut trie, core) = new_core();
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("fn (x := i32) -> i32 ( x )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    unsafe { s.declare(&mut trie, "f", test_binding(&mut store, core.binding_, func)) }.unwrap();
    let mut p = Parser::new("f(2.5)", &mut store, &mut trie, &core, s);
    assert_eq!(p.parse_expression(), Err(ParseError::UncomputableLiteral));
}

#[test]
fn recursive_i64_factorial_matches_between_tiers() {
    // The self-call must read i64 from the signature the binding points at before the body parses.
    let (mut store, mut trie, core) = new_core();

    let fact = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fact := fn (n := i64) -> i64 ( if (n < 1) (1) else (n * fact(n - 1)) )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    // SAFETY: `fact` is the declare node just parsed.
    let fact = unsafe { declare::declared_of(fact) };
    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("fact(20)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call` applies the bound `fact` to a literal.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `fact` outlives every call; the artifact stays alive for the run.
    unsafe { compile_fn(&mut rt, &core.lower, fact) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 2_432_902_008_176_640_000, "interpreter 20!");
    assert_eq!(jit, interp, "compiled 20! != interpreter");
}

#[test]
fn hash_comments_are_trivia() {
    diff_nullary_fn("fn () -> i32 ( # the answer\n a := 40, # forty\n a + 2 )", 42);
}

#[test]
fn while_loop_sums_both_tiers() {
    diff_nullary_fn(
        "fn () -> i32 ( a := mut i32 0, i := mut i32 0, while (i < 5) ( a = a + i, i = i + 1 ), a )",
        10,
    );
}

#[test]
fn while_false_never_runs_its_body() {
    diff_nullary_fn("fn () -> i32 ( a := mut i32 7, a = 7, while (a < 0) (a = 0), a )", 7);
}

#[test]
fn for_loop_sums_a_range_both_tiers() {
    diff_nullary_fn("fn () -> i32 ( s := mut i32 0, for i in 0..10 ( s = s + i ), s )", 45);
    diff_nullary_fn("fn () -> i32 ( s := mut i32 0, for i in 0..10..2 ( s = s + i ), s )", 20);
    diff_nullary_fn("fn () -> i32 ( s := mut i32 7, for i in 5..5 ( s = 0 ), s )", 7);
}

#[test]
fn for_loop_endpoints_resolve_a_common_type() {
    diff_typed_call(
        "fn (n := i64) -> i64 ( s := mut i64 0, s = 0, for i in n..(n + 3) ( s = s + i ), s )",
        "f(5000000000)",
        15_000_000_003,
    );
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new(
        "fn (a := mut i32, b := u64) -> void ( for i in a..b ( a = 0 ) )",
        &mut store,
        &mut trie,
        &core,
        s,
    );
    assert_eq!(p.parse_expression(), Err(ParseError::NumberMayLose));
    diff_typed_call(
        "fn (a := i32, b := i64) -> i64 ( s := mut i64 0, for i in a..b ( s = s + i ), s )",
        "f(1, 4)",
        6,
    );
}

#[test]
fn for_loop_with_a_runtime_non_positive_step_runs_zero_iterations() {
    diff_typed_call(
        "fn (d := i32) -> i32 ( s := mut i32 3, s = 3, for i in 0..10..d ( s = 0 ), s )",
        "f(0)",
        3,
    );
}

#[test]
fn for_loop_whose_step_overshoots_the_width_ends_both_tiers() {
    // A wrapped counter would satisfy `i < end` again; the step that does not fit ends the loop after one iteration.
    diff_typed_call(
        "fn (d := i32) -> i32 ( s := mut i32 0, for i in 2147483640..2147483647..d ( s = s + 1 ), s )",
        "f(10)",
        1,
    );
}

#[test]
fn for_loop_without_an_index_both_tiers() {
    diff_nullary_fn("fn () -> i32 ( s := mut i32 0, for 0..10 ( s = s + 1 ), s )", 10);
    diff_nullary_fn("fn () -> i32 ( s := mut i32 0, for 0..10..2 ( s = s + 1 ), s )", 5);
    diff_typed_call(
        "fn (n := i32) -> i32 ( s := mut i32 0, s = 0, for 0..n ( s = s + 2 ), s )",
        "f(4)",
        8,
    );
    diff_typed_call(
        "fn (n := i32) -> i32 ( s := mut i32 0, s = 0, for n..(n + 3) ( s = s + 1 ), s )",
        "f(4)",
        3,
    );
}

#[test]
fn for_loop_shapes_are_checked() {
    assert_eq!(parse_err("for i in 0..10..0 ( 1 )"), ParseError::BadStep);
    assert_eq!(parse_err("for i in 10..0..-1 ( 1 )"), ParseError::BadStep);
    assert_eq!(parse_err("fn () -> i32 ( for i in 0..3 ( 1 ) )"), ParseError::EndsWithoutValue);
    assert_eq!(parse_err("for i in 0..3 ( return 1 )"), ParseError::ReturnOutsideFunction);
    assert_eq!(parse_err("for i 0..3 ( 1 )"), ParseError::ExpectedIn);
    assert_eq!(parse_err("for i in 0 ( 1 )"), ParseError::ExpectedRange);
    assert_eq!(parse_err("fn () -> i32 ( for 0..3 ( 1 ) )"), ParseError::EndsWithoutValue);
    assert_eq!(parse_err("for in 0..3 ( 1 )"), ParseError::ExpectedRange);
    assert_eq!(parse_err_after(&["x := i32 0"], "for x 0..3 ( 1 )"), ParseError::ExpectedRange);
    assert_eq!(parse_err("for (1)"), ParseError::ExpectedRange);
}

#[test]
fn while_condition_must_be_bool() {
    assert_eq!(parse_err("while (1) (2)"), ParseError::NonBoolCondition);
}

#[test]
fn a_while_loop_is_not_a_value() {
    // Its body's value passes out on some paths only.
    assert_eq!(parse_err("fn () -> i32 ( while (1 < 2) (3) )"), ParseError::EndsWithoutValue);
    assert_eq!(parse_err("( while (1 < 2) (3) ) + 1"), no_value_side());
    assert_eq!(parse_err("y := while (1 < 2) (3)"), ParseError::StatementAsValue);
}

#[test]
fn a_return_inside_a_loop_leaves_the_function() {
    assert_eq!(parse_err("while (1 < 2) (return 1)"), ParseError::ReturnOutsideFunction);
    diff_typed_call(
        "fn (n := i32) -> i32 ( k := mut i32 0, while (k < 100) ( k = k + 1, if (k == n) (return k * 2) ), 0 )",
        "f(7)",
        14,
    );
    diff_typed_call(
        "fn (n := i32) -> i32 ( for i in 0..n ( if (i == 3) (return i * 10) ), 0 - 1 )",
        "f(9)",
        30,
    );
    diff_typed_call(
        "fn (n := i32) -> i32 ( for i in 0..n ( if (i == 3) (return i * 10) ), 0 - 1 )",
        "f(2)",
        -1,
    );
}

#[test]
fn juxtaposition_types_a_literal() {
    diff_typed_call("fn () -> i64 ( x := i64 5000000000, x )", "f()", 5_000_000_000);
    assert_eq!(parse_err("i32 3.5"), ParseError::UncomputableLiteral);
    // `f(i32 3)` is one argument, the typed value; `f(i32, 3)` would be two.
    diff_typed_call("fn (x := i32) -> i32 ( x + 1 )", "f(i32 3)", 4);
}

#[test]
fn division_and_remainder_match_between_tiers() {
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x / y )", "f(10, 3)", 3);
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x / y )", "f(-10, 3)", -3);
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x % y )", "f(10, 3)", 1);
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x % y )", "f(-10, 3)", -1);
    diff_typed_call("fn (x := i32) -> i32 ( x - 4 / 2 )", "f(10)", 8);
}

#[test]
fn division_by_zero_saturates_to_max_both_tiers() {
    // Signed MIN/-1 saturates to MAX too; MIN % -1 is the well-defined 0.
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x / y )", "f(10, 0)", i64::from(i32::MAX));
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x % y )", "f(10, 0)", i64::from(i32::MAX));
    diff_typed_call("fn (x := u8, y := u8) -> u8 ( x / y )", "f(7, 0)", 255);
    diff_typed_call(
        "fn (x := i32, y := i32) -> i32 ( x / y )",
        "f(-2147483648, -1)",
        i64::from(i32::MAX),
    );
    diff_typed_call("fn (x := i32, y := i32) -> i32 ( x % y )", "f(-2147483648, -1)", 0);
}

#[test]
fn float_division_is_ieee_and_float_remainder_is_rejected() {
    diff_typed_call(
        "fn (x := f64, y := f64) -> f64 ( x / y )",
        "f(1.0, 2.0)",
        0.5f64.to_bits() as i64,
    );
    diff_typed_call(
        "fn (x := f64, y := f64) -> f64 ( x / y )",
        "f(1.0, 0.0)",
        f64::INFINITY.to_bits() as i64,
    );
    // No Cranelift float remainder; `%` over floats is rejected at parse.
    assert_eq!(
        parse_err("fn (x := f64) -> f64 ( x % 2.0 )"),
        ParseError::ConstructorFailed(Box::new(
            "error.operands: `%` has no instruction for a float".into()
        ))
    );
}

#[test]
fn comptime_division_is_exact_fractions() {
    diff_typed_call("fn () -> f64 ( f64(1 / 3 * 3) )", "f()", 1.0f64.to_bits() as i64);
    diff_typed_call("fn () -> i32 ( i32 lossy (10 / 3) )", "f()", 3);
    diff_typed_call("fn () -> i32 ( 10 % 3 )", "f()", 1);
    assert_eq!(parse_err("i32(1 / 0)"), no_exact_value());
    assert_eq!(parse_err("i32(1 % 0)"), no_exact_value());
    let h = "h := fn (x := rational_number, y := rational_number) -> rational_number ( x / y )";
    assert_eq!(
        run_script_result(&format!("{h}, h(1, 0)")),
        Err(crate::run::RunError::RationalArithmetic)
    );
}

#[test]
fn a_string_literal_reads_as_its_node_address() {
    let (mut store, mut trie, core) = new_core();
    let node = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("«hello world»", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    // SAFETY: `node` is the string literal just parsed.
    unsafe {
        assert_eq!(dyad::ty(node), core.string_);
        assert_eq!(crate::identities::string::text(node), b"hello world");
    }
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `node` is the string literal just parsed.
    unsafe {
        assert_eq!(read::read_kind(&core, node), read::Read::Node);
        assert_eq!(rt.run(node), Ok(node as i64));
    }
    assert_eq!(parse_err("«a» + 1"), no_sum());
}

#[test]
fn comments_are_reflectable_nodes_invisible_to_value_flow() {
    let (mut store, mut trie, core) = new_core();
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn () -> i32 ( # the answer\n 40 + 2\n # «checked twice» )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    unsafe {
        let body = *(dyad::value(func) as *const DyadPtr).add(FN_BODY);
        assert_eq!(dyad::ty(body), core.scope);
        let arr = *(dyad::value(body) as *const DyadPtr);
        assert_eq!(dyad::ty(arr), core.array_);
        let exprs = crate::identities::array::items(arr);
        let [c1, mid, c2] = exprs else {
            panic!("the sequence should hold exactly three expressions");
        };
        let (c1, mid, c2) = (*c1, *mid, *c2);
        assert_eq!(dyad::ty(c1), core.comment_);
        assert_eq!(crate::identities::string::text(dyad::head(c1).cast()), b"the answer");
        assert_eq!(dyad::ty(mid), core.i32_);
        assert_eq!(dyad::ty(c2), core.comment_);
        assert_eq!(crate::identities::string::text(dyad::head(c2).cast()), b"checked twice");
    }
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/body are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` outlives the call; the artifact stays alive.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

/// ›`-` negates where a space stands before it and none after, or no value stands to its left;
/// any other `-` subtracts‹ [[R157]]: the lexer picks one of the two identities `-` spells by
/// what stands left of it and its spacing, the last `-` of each text being the one it asks about.
#[test]
fn the_lexer_tells_negation_from_subtraction_where_the_minus_stands() {
    let (mut store, trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut last_minus = |text: &str| {
        let tape = crate::parse::lex_fragment(&s, &trie, &mut store, &core, text).unwrap();
        let cells = tape.cells();
        cells.iter().rev().find(|c| c.spelling() == "-").unwrap().identity(&core)
    };
    for text in [
        "-m",
        "- m",
        "(-m",
        "(- m",
        "[-m",
        "a, -m",
        "a = -m",
        "a * -m",
        "a - -m",
        "i32 lossy -m",
        "return -m",
        "i32 -m",
        "a -m",
        "(a) -m",
        "a@ -m",
        "1 -m",
    ] {
        assert_eq!(last_minus(text), core.negate, "{text}");
    }
    for text in
        ["a-m", "a - m", "a- m", "(a)-m", "(a) - m", "a@-m", "a@ - m", "1-m", "«s» - m", "a ?-m"]
    {
        assert_eq!(last_minus(text), core.minus, "{text}");
    }
}

#[test]
fn a_fragment_holds_a_quote_and_a_comment_each_as_one_cell() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let spellings = |store: &mut Store, text: &str| -> Vec<String> {
        let tape = crate::parse::lex_fragment(&s, &trie, store, &core, text).unwrap();
        tape.cells().iter().map(|c| c.spelling().to_string()).collect()
    };
    assert_eq!(spellings(&mut store, "* 2 # note"), ["*", "2", "# note"]);
    assert_eq!(spellings(&mut store, "print «a «b» c»"), ["print", "«a «b» c»"]);
    assert_eq!(
        spellings(&mut store, "# «a «b» ) c» x\n#\ty ( z\n)"),
        ["# «a «b» ) c»", "x", "#\ty ( z", ")"]
    );
    // A quote's scopes are lexed with it, beside the frontier: a held body reads them by position.
    let text = "print «a {x + «{y}»} b»";
    let tape = crate::parse::lex_fragment(&s, &trie, &mut store, &core, text).unwrap();
    let held: Vec<String> = tape.held_cells().iter().map(|c| c.spelling().to_string()).collect();
    assert_eq!(spellings(&mut store, text), ["print", "«a {x + «{y}»} b»"]);
    assert_eq!(held, ["print", "«a {x + «{y}»} b»", "x", "+", "«{y}»", "y"]);

    let mut p = Parser::new("# «a \\» {x} «c» b»", &mut store, &mut trie, &core, s);
    let node = p.parse_next().unwrap().unwrap();
    // SAFETY: `node` is the comment node just parsed, its value a string node.
    unsafe {
        assert_eq!(dyad::ty(node), core.comment_);
        assert_eq!(
            crate::identities::string::text(dyad::head(node).cast()),
            "a » {x} «c» b".as_bytes()
        );
    }
}

#[test]
fn a_scope_of_only_prose_has_no_value() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new("( # just a note\n)", &mut store, &mut trie, &core, s);
    let node = p.parse_expression().unwrap();
    // SAFETY: `node` is the scope just parsed; its value is `[exprs, op]`.
    unsafe {
        assert_eq!(dyad::ty(node), core.scope);
        let arr = *(dyad::value(node) as *const DyadPtr);
        let exprs = crate::identities::array::items(arr);
        assert_eq!(exprs.len(), 1, "the prose alone");
        assert!(numtype::is_comment_type(dyad::ty(exprs[0])));
    }
}

#[test]
fn pointers_mutate_caller_state_through_calls_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "incr := fn (p := @ mut i32) -> void ( p@ = p@ + 1 )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap();
    }
    let incr = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("incr", &mut store, &mut trie, &core, s);
        unsafe { core.through(p.parse_expression().unwrap()) }
    };
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn () -> i32 ( x := mut i32 41, x = 41, incr(&x), x )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`incr` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // Compile the callee first (the caller's call bakes its address).
    // SAFETY: both fn nodes outlive the calls; the artifacts stay alive.
    unsafe { compile_fn(&mut rt, &core.lower, incr) }.unwrap();
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

#[test]
fn pointer_variables_rewire_both_tiers() {
    // The explicit `p = &x` makes the body idempotent: the interpreted run leaves p on y.
    diff_nullary_fn(
        "fn () -> i32 ( x := mut i32 10, y := mut i32 20, x = 10, y = 20, p := mut &x, p = &x, s := mut i32 0, s = p@, p = &y, s + p@ )",
        30,
    );
}

#[test]
fn pointer_chains_and_field_pointers_work_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    declare_point(&mut store, &mut trie, &core);

    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn () -> i32 ( pt := mut point(3, 4), q := &pt, q@.x = q@.x + 10, fp := &pt.y, fp@ = fp@ + 1, pp := &q, pp@@.x + pt.y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // x: 3 + 10 = 13 (via q@.x); y: 4 + 1 = 5 (via fp@); 13 + 5 = 18.
    // SAFETY: `call`/`func` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` outlives the call; the artifact stays alive.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 18);
    assert_eq!(jit, interp);
}

#[test]
fn record_pointer_fields_hold_addresses_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("holder := type (r := pub @i32)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap();
    }
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn () -> i32 ( x := mut i32 7, x = 7, h := holder(&x), h.r@ + 1 )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` outlives the call; the artifact stays alive.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 8);
    assert_eq!(jit, interp);
}

#[test]
fn pointer_misuse_is_rejected() {
    assert_eq!(parse_err("( x := mut i32 1, x@ )"), ParseError::UnsupportedOperands);
    assert_eq!(
        parse_err("( x := mut i32 1, p := mut &x, p * 2 )"),
        ParseError::UnsupportedOperands
    );
    assert_eq!(parse_err("( x := mut i32 1, p := mut &x, p = 5 )"), ParseError::TypeMismatch);
    assert_eq!(parse_err("( y := 5, &y )"), ParseError::BadAddressOf);
    assert_eq!(parse_err("fn () -> i32 ( x := mut i32 1, x = 1, &x )"), ParseError::TypeMismatch);
}

#[test]
fn a_compiled_store_into_a_node_box_takes_its_width_from_the_leaf() {
    // The compiler used to re-derive the width from the target's logos, which a node box has none of, and panicked.
    for tail in ["", "f.compile(), "] {
        assert_eq!(
            run_script(&format!(
                "a := mut type, a = f64, f := fn () -> i32 ( a = i32, 5 ),\n{tail}f().free(), a == i32"
            )),
            1,
            "type box, {tail:?}"
        );
        assert_eq!(
            run_script(&format!(
                "a := mut dyad, a = i32, f := fn () -> i32 ( a = f64, 5 ),\n{tail}f().free(), a == f64"
            )),
            1,
            "dyad box, {tail:?}"
        );
    }
}

#[test]
fn a_bool_literal_agrees_across_tiers() {
    for tail in ["", "f.compile(), "] {
        assert_eq!(run_script(&format!("f := fn () -> bool ( true ),\n{tail}f()")), 1);
        assert_eq!(run_script(&format!("f := fn () -> bool ( false ),\n{tail}f()")), 0);
    }
}

#[test]
fn left_and_right_are_the_values_of_direction_on_both_tiers() {
    // ›Associativity's values are `left` and `right`, the values of the type `direction`‹ [[R216]]
    assert_eq!(run_script("right:type == direction"), 1);
    assert_eq!(run_script("left:type == direction"), 1);
    assert_eq!(
        run_script("t := type ( associativity := static pub right ), t.associativity == right"),
        1
    );
    // The slot reads the value, so a name or a member that holds `right` gives it too.
    for side in [
        "d := right, t := type ( associativity := static pub d ),",
        "u := type ( a := static pub right ), t := type ( associativity := static pub u.a ),",
    ] {
        assert_eq!(run_script(&format!("{side} t.associativity == right")), 1, "{side}");
    }
    for not_a_side in ["3", "direction ?", "direction"] {
        assert_eq!(
            parse_err(&format!("t := type ( associativity := static pub {not_a_side} )")),
            ParseError::BadAssociativity,
            "{not_a_side}"
        );
    }
    assert_eq!(run_script("+.associativity == left"), 1);
    for tail in ["", "f.compile(), "] {
        let held = "t := type ( a := static pub right ), f := fn () -> bool ( t.a == right ),\n";
        assert_eq!(run_script(&format!("{held}{tail}f()")), 1, "{tail:?}");
        let is_right = "f := fn (d := direction) -> bool ( d == right ),\n";
        assert_eq!(run_script(&format!("{is_right}{tail}f(right)")), 1, "{tail:?}");
        assert_eq!(run_script(&format!("{is_right}{tail}f(left)")), 0, "{tail:?}");
        let gives = "f := fn () -> direction ( left ),\n";
        assert_eq!(run_script(&format!("{gives}{tail}f() == left")), 1, "{tail:?}");
        let branches = "f := fn (b := bool) -> direction ( if b (left) else (right) ),\n";
        assert_eq!(run_script(&format!("{branches}{tail}f(false) == right")), 1, "{tail:?}");
        assert_eq!(run_script(&format!("{branches}{tail}f(true) == left")), 1, "{tail:?}");
    }
    // Held in a place, as a `bool` is.
    assert_eq!(run_script("d := mut right, d = left, d == left"), 1);
    assert_eq!(run_script("d := mut direction, d = right, d == right"), 1);
    let field = "pt := type ( d := pub mut direction, n := pub i32 ), p := mut pt (right, 3),";
    assert_eq!(run_script(&format!("{field} p.d = left, p.d == left")), 1);
    assert_eq!(run_script("d := right, x := static d, x == right"), 1);
    assert_eq!(run_script("f := fn () -> direction ( right ), x := static f(), x == right"), 1);
    assert_eq!(run_script("b := true, x := static b, x"), 1);
    // A `direction` is no number, as a `bool` is none.
    for (direction, bool_) in [
        ("right + 1", "true + 1"),
        ("right == 1", "true == 1"),
        ("i32 right", "i32 true"),
        ("x := mut i32 1, x = right", "x := mut i32 1, x = true"),
        ("right < left", "true < false"),
    ] {
        assert_eq!(script_parse_err(direction), script_parse_err(bool_), "{direction}");
    }
    assert_eq!(script_parse_err("if right (1) else (2)"), ParseError::NonBoolCondition);
    // No rule names it a map's key or value type yet, as none names `bool`.
    for map in ["hashmap direction -> i32", "hashmap i32 -> direction", "hashmap bool -> i32"] {
        assert_eq!(script_parse_err(&format!("m := {map}, 0")), ParseError::HashmapShape, "{map}");
    }
}

#[test]
fn a_type_read_agrees_across_tiers() {
    assert_eq!(
        run_script(
            "x := i32 5, f := fn () -> bool ( x:type == i32 ), a := f(), f.compile(), a == f()"
        ),
        1
    );
}

#[test]
fn a_type_is_a_value_a_place_can_hold() {
    for tail in ["", "f.compile(), "] {
        assert_eq!(
            run_script(&format!("f := fn (t := type) -> bool ( t == i32 ),\n{tail}f(i32)")),
            1
        );
        assert_eq!(
            run_script(&format!("f := fn (t := type) -> bool ( t == i32 ),\n{tail}f(f64)")),
            0
        );
        assert_eq!(
            run_script(&format!(
                "f := fn (t := type, u := type) -> bool ( t != u ),\n{tail}f(i32, f64)"
            )),
            1
        );
    }
    assert_eq!(
        run_script(
            "f := fn (t := type) -> bool ( t == f64 ),\ng := fn (u := type) -> bool ( f(u) ),\ng(f64)"
        ),
        1
    );
    assert_eq!(
        parse_err_after(&["f := fn (t := type) -> i32 ( 1 )"], "f(5)"),
        ParseError::BadDeclaredType
    );

    // What needs the type a box holds only at run is parsed when its line runs; what those lines
    // give is in tests/cli.rs, whose runs parse them.
    for src in ["fn (t := type) -> i32 ( x := t, 1 )", "fn (t := type) -> f64 ( t.parse_rank )"] {
        assert_eq!(parses(src), Ok(()), "{src}");
    }
    assert!(matches!(parse_err("fn (t := type) -> i32 ( x := t, x )"), ParseError::Unwritten(_)));

    assert_eq!(run_script("i32 == i32"), 1);
    assert_eq!(
        run_script(
            "f := fn (b := i32) -> type ( if (b < 1) (i32) else (f64) ),\nt := type f(0), x := t 5, x"
        ),
        5
    );
    // Declaring from a filled type box needs the top level's pass; that case is `a_type_box_is_an_ordinary_variable` in tests/cli.rs.
}

#[test]
fn a_type_returning_body_must_hand_back_a_type() {
    // A number handed back as a node address used to take the process down.
    assert_eq!(parse_err("fn () -> type ( 5 )"), ParseError::BadDeclaredType);
    assert_eq!(
        parse_err_after(&["x := i32 5"], "fn () -> type ( x )"),
        ParseError::BadDeclaredType
    );
    assert_eq!(parse_err("fn () -> type ( return 5 )"), ParseError::BadDeclaredType);
    assert_eq!(
        parse_err("fn (b := i32) -> type ( if (b < 1) (i32) else (5) )"),
        ParseError::BadDeclaredType
    );

    assert_eq!(run_script("f := fn () -> type ( i32 ), g := type f(), x := g 5, x"), 5);
    assert_eq!(
        run_script(
            "f := fn (b := i32) -> type ( if (b < 1) (i32) else (i64) ),\ng := type f(0), x := g 7, x"
        ),
        7
    );
}

#[test]
fn a_result_type_is_written_as_a_type_place_is() {
    for written in ["i32 ?", "@i32 ?", "f64 ?", "type ?", "dyad ?", "5", "1 + 2", "(5)"] {
        assert_eq!(
            parse_err(&format!("fn () -> {written} ( 7 )")),
            ParseError::BadDeclaredType,
            "-> {written}"
        );
        assert_eq!(
            parse_err_after(&["u := mut type"], &format!("u = {written}")),
            ParseError::BadDeclaredType,
            "u = {written}"
        );
    }
    assert_eq!(
        parse_err("fn () -> own @i32 ? ( try alloc 1 of i32 7 )"),
        ParseError::BadDeclaredType
    );
    assert_eq!(
        parse_err_after(&["pt := type ( a := i32, b := i32 )"], "fn () -> pt ? ( pt(1, 2) )"),
        ParseError::BadDeclaredType
    );
    assert_eq!(parse_err_after(&["x := i32 5"], "fn () -> x ( 7 )"), ParseError::BadDeclaredType);

    // A function is built where it is written, and a box there holds its type only at run.
    assert_eq!(
        parse_err("fn (t := type) -> i32 ( mk := fn () -> t ( 7 ), 1 )"),
        ParseError::TypeKnownOnlyAtRun
    );
    assert_eq!(
        parse_err("fn () -> i32 ( t := mut type, t = i32, mk := fn () -> t ( 7 ), 1 )"),
        ParseError::TypeKnownOnlyAtRun
    );

    for tail in ["", "mk.compile(), "] {
        for written in ["i32", "(i32)", "t"] {
            assert_eq!(
                run_script(&format!(
                    "t := type i32, mk := fn () -> {written} ( 7 ),\n{tail}mk() + 1"
                )),
                8,
                "-> {written}, {tail}"
            );
        }
    }
    assert_eq!(
        run_script("mk := fn () -> (own @i32)! ( try alloc 1 of i32 7 ), m := try mk(), m@ + 1"),
        8
    );
}

#[test]
fn every_place_that_needs_a_type_now_answers_one_operand_alike() {
    let defs = ["x := i32 5", "u := mut type"];
    for src in ["y := x ?", "fn () -> x ( 7 )", "u = x"] {
        assert_eq!(parse_err_after(&defs, src), ParseError::BadDeclaredType, "{src}");
    }
    for src in ["y := 5 ?", "y := dyad (i32 7) ?"] {
        assert_eq!(parse_err(src), ParseError::BadDeclaredType, "{src}");
    }

    for param in ["type", "dyad"] {
        let src = format!("fn (t := {param}) -> i32 ( mk := fn () -> t ( 7 ), 1 )");
        assert_eq!(parse_err(&src), ParseError::TypeKnownOnlyAtRun, "{src}");
    }
    assert_eq!(parses("fn (t := type) -> i32 ( t 5 )"), Ok(()));
    let f = ["f := fn () -> dyad ( i32 5 )"];
    for src in ["y := f() ?", "f() 5"] {
        assert_eq!(parse_err_after(&f, src), ParseError::TypeKnownOnlyAtRun, "{src}");
    }
    // A member reads the node the call gives, as it reads a value a name holds.
    let no_field = ParseError::NotAField(Box::new("parse_rank".into()));
    assert_eq!(parse_err_after(&f, "f().parse_rank"), no_field);
    assert_eq!(parse_err_after(&["x := i32 5"], "x.parse_rank"), no_field);
}

#[test]
fn a_dyad_returning_body_hands_back_a_node_its_caller_holds() {
    // A value that is no node lands in a new one, as `=` writes it into a `dyad ?` name; one with
    // an end of its own moves into it.
    for src in [
        "fn () -> dyad! ( try alloc 1 of i32 5 )",
        "fn () -> dyad ( i32 5 )",
        "fn () -> dyad ( 5 )",
        "fn (q := dyad) -> dyad ( q )",
        "fn (b := i32) -> dyad ( if (b < 1) (i32) else (5) )",
        "fn (b := i32) -> dyad ( if (b < 1) (return i32 5), i32 )",
    ] {
        assert_eq!(parses(src), Ok(()), "{src}");
    }
    assert_eq!(run_script("f := fn () -> dyad ( i32 5 ), x := f(), x:type == i32"), 1);
    assert_eq!(run_script("f := fn () -> dyad! ( try alloc 1 of i32 5 ), x := try f(), x@"), 5);
    assert_eq!(run_script("f := fn () -> dyad ( i32 ), g := f(), x := g 5, x"), 5);
    assert_eq!(
        run_script("f := fn () -> dyad ( d := mut dyad, d = i64, d ),\nt := f(), x := t 9, x"),
        9
    );
    assert_eq!(
        run_script(
            "g := fn () -> dyad ( i64 ), f := fn () -> dyad ( g() ),\nt := f(), x := t 7, x"
        ),
        7
    );
}

#[test]
fn runaway_depth_is_a_checked_error_not_an_abort() {
    on_work_stack(|| {
        // A skipped bracket costs the least stack; this wall outlasts the work stack even so.
        let deep = "(".repeat(1_000_000);
        assert_eq!(parse_err(&format!("{deep}1")), ParseError::TooDeep);
        let shut = ")".repeat(1_000_000);
        let skipped = format!("if false ( {deep}1{shut} ) else ( 1 )");
        assert_eq!(parse_err(&skipped), ParseError::TooDeep);
        let held = format!(
            "t := type ( a := i32, run := static pub fn () -> output_type ( {deep}1{shut} ) ), 5"
        );
        assert_eq!(parse_err(&held), ParseError::TooDeep);
        assert_eq!(run_script("(((((1)))))"), 1);

        let runaway = "f := fn (n := i32) -> i32 ( f(n + 1) ), f(1)";
        assert_eq!(run_script_result(runaway), Err(crate::run::RunError::TooDeep));
        // Each `if` around the call is one more level of the run inside the same call.
        let nested = "f := fn (n := i64) -> i64 ( if (n == -1) (1) else (if (n == -2) (2) \
                      else (if (n == -3) (3) else (n + f(n + 1)))) ), f(0)";
        assert_eq!(run_script_result(nested), Err(crate::run::RunError::TooDeep));
        let ending = "f := fn (n := i32) -> i32 ( if (n < 1) (0) else (f(n - 1)) ), f(9000)";
        assert_eq!(run_script(ending), 0);
        let runaway_compiled = "f := fn (n := i32) -> i32 ( f(n + 1) ), f.compile(), f(1)";
        assert_eq!(run_script_result(runaway_compiled), Err(crate::run::RunError::TooDeep));
        let ending_compiled =
            "f := fn (n := i32) -> i32 ( if (n < 1) (0) else (f(n - 1)) ), f.compile(), f(9000)";
        assert_eq!(run_script(ending_compiled), 0);
        // A compiled frame is small: no count of calls stops it, only the stack.
        let deep_compiled = "f := fn (n := i64) -> i64 ( if (n == 0) (0) else (n + f(n - 1)) ), \
                             f.compile(), f(100000)";
        assert_eq!(run_script(deep_compiled), 5_000_050_000);
    });
}

#[test]
fn a_compile_that_meets_the_stack_limit_is_a_checked_error() {
    on_work_stack(|| {
        let chain = format!("{}n{}", "n + (".repeat(500), ")".repeat(500));
        let src = format!("f := fn (n := i32) -> i32 ( {chain} ), 0");
        let (mut store, mut trie, core) = new_core();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(&src, &mut store, &mut trie, &core, scopes);
        let root = p.parse_sequence().unwrap();
        let mut rt = p.into_runtime();
        // SAFETY: `root` is the sequence just parsed; its first expression declares `f`.
        let f = unsafe {
            rt.run(root).unwrap();
            let items = crate::identities::array::items(*(dyad::value(root) as *const DyadPtr));
            declare::declared_of(items[0])
        };
        // SAFETY: `f` is the fn node just parsed and outlives the call.
        let compiled =
            with_stack_left(64 * 1024, || unsafe { compile_fn(&mut rt, &core.lower, f) });
        assert!(matches!(compiled, Err(crate::compile::CompileError::TooDeep)));
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// each bracket nested around a `dyad` waits for the run, and lexes what it holds past the
/// bracket inside it, not that bracket again.
#[test]
fn brackets_nested_around_a_dyad_lex_each_cell_once() {
    let nested = |depth: usize| {
        let inner = format!("{}a + 1){}", "(".repeat(depth), " + 1)".repeat(depth - 1));
        format!("f := fn (a := dyad) -> i64 ( {inner} )")
    };
    on_work_stack(move || {
        for depth in [10, 200] {
            let src = format!("{}, 0", nested(depth));
            let (mut store, mut trie, core) = new_core();
            let before = store.held_cells_lexed();
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            let mut p = Parser::new(&src, &mut store, &mut trie, &core, scopes);
            p.parse_sequence().unwrap();
            let lexed = p.into_runtime().store.held_cells_lexed() - before;
            assert!(lexed <= 4 * depth, "depth {depth}: {lexed} cells lexed");
        }
        assert_eq!(run_in_pass(&format!("{}, f(i64 1)", nested(300))), 301);
        let compiled = format!("{}, c := fn () -> i64 ( f(i64 1) ), c.compile(), c()", nested(300));
        assert_eq!(run_in_pass(&compiled), 301);
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// whether a cell may give a type known only at run is worked out once for it, and again only
/// once a constructor writes it, not at every constructor of its line.
#[test]
fn a_long_line_in_a_body_asks_each_cell_its_type_a_bounded_number_of_times() {
    let line = |terms: usize| format!("f := fn (a := i64) -> i64 ( a{} )", " + 1".repeat(terms));
    on_work_stack(move || {
        for terms in [50, 400] {
            let src = format!("{}, 0", line(terms));
            let (mut store, mut trie, core) = new_core();
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            let answers = || crate::parse::TYPE_ANSWERS.with(|n| n.get());
            let before = answers();
            Parser::new(&src, &mut store, &mut trie, &core, scopes).parse_sequence().unwrap();
            let asked = answers() - before;
            assert!(asked <= 8 * terms, "{terms} terms: {asked} answers");
        }
        assert_eq!(run_in_pass(&format!("{}, f(i64 1)", line(400))), 401);
    });
}

/// A group of place reads before many points on its line runs first once, and no later point runs
/// it or walks it again, so its members are read a number of times bounded by its size, not by
/// the points after it (›Reading a program takes time in step with its size; no walk runs once
/// per path‹ [[R170]], ›The pass runs only as far as it must, in order, and never twice‹ [[R288]]).
#[test]
fn many_points_after_a_group_walk_it_once() {
    let members = 300;
    let group = vec!["x"; members].join(" or ");
    let points = " and i32 is number".repeat(80);
    let src = format!("x := mut i32 1, y := ({group}) == 1{points} and true, y");
    on_work_stack(move || {
        let walked = || crate::parse::GROUP_WALKS.with(|n| n.get());
        let before = walked();
        assert_eq!(run_in_pass(&src), 1);
        let walks = walked() - before;
        assert!(walks <= 2 * members, "80 points read the group's members {walks} times");
    });
}

/// Whether an early value still stands is asked a number of times bounded by how many the line
/// makes, not once for each value the line made before it (›Reading a program takes time in step
/// with its size; no walk runs once per path‹ [[R170]]).
#[test]
fn a_long_list_asks_a_bounded_number_of_times_which_early_values_stand() {
    on_work_stack(|| {
        for items in [50, 400] {
            let src =
                format!("v := vec vec i64 [{}], v[0][0]", vec!["vec i64 [7]"; items].join(", "));
            let asked = || crate::run::STANDS_ASKED.with(|n| n.get());
            let before = asked();
            assert_eq!(run_in_pass(&src), 7);
            let asked = asked() - before;
            assert!(asked >= items, "{items} items: the count saw {asked}");
            assert!(asked <= 8 * items, "{items} items: asked {asked} times");
        }
    });
}

/// A line that runs many times, in a loop or in a function, holds no more early values after its
/// last run than after its first ones, whether a call takes each or nothing does (›Holding is
/// decided at the binding site, parameters included‹ [[R61]]).
#[test]
fn a_line_that_runs_many_times_holds_no_early_value_of_an_earlier_run() {
    let defs = "tt := mut type ?, tt = i32, \
                bag := type ( n := pub i32 ?, free := static fn () -> void ( ) ), \
                k := fn (b := bag ?, z := i32 ?) -> i32 ( z ), \
                w := fn (t := type ?, n := i32 ?) -> bag ( y := t n, bag(y) ), \
                f := fn (a := i32 ?, b := bag ?, c := i32 ?) -> i32 ( a + c ), \
                g := fn (i := i32 ?) -> i32 ( k(bag(i), tt 1) ), \
                h := fn () -> i32 ( w(i32, 1).n + ( tt 0 ) )";
    for line in [
        "k(bag(i), tt 1)",
        "k(w(i32, i), tt 1)",
        "f(k(bag(i), tt 1), w(i32, bag(3).n), tt 0)",
        "g(i)",
        "h()",
    ] {
        let longest = |runs: usize| {
            let src = format!(
                "{defs}, s := mut i32 0, i := mut i32 0, \
                 while i < {runs} ( s = s + {line}, i = i + 1 ), s"
            );
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), runs as i64, "{src}");
                crate::parse::LONGEST_STOOD.with(|n| n.get())
            })
        };
        let few = longest(4);
        assert!(few > 0, "{line}: no early value was held");
        assert_eq!(longest(100), few, "{line}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// in each shape below, the levels from 400 to 800 walk no more scopes per lookup than the levels
/// from 100 to 400. From the 100th level on, each level adds the same walks and lookups, so a walk
/// that grows with the levels shows here however slowly it grows, while the first levels and the
/// start files' sections that declare a spelling too fall out of the differences. How many lookups
/// a nest takes is not counted here.
#[test]
fn a_lookup_walks_a_bounded_number_of_scopes() {
    fn each(n: usize, one: impl Fn(usize) -> String) -> Vec<String> {
        (0..n).map(one).collect()
    }
    type Program = fn(usize) -> String;
    let shapes: [(&str, Program); 5] = [
        ("nested", |n| {
            let opens = each(n, |i| format!("( y{i} := c + 1, "));
            format!("c := i32 1, {}y := c{}", opens.concat(), " )".repeat(n))
        }),
        ("shadowed", |n| {
            format!("c := i32 1, {}z := y{}", "( y := c + 1, ".repeat(n), " )".repeat(n))
        }),
        ("brackets", |n| each(n, |i| format!("( x := i32 {i}, y := x + 1 )")).join(", ")),
        ("arms", |n| {
            let arms = each(n, |i| format!("if c == {i} ( x := i32 {i}, y := x + 1 )"));
            format!("c := i32 0, {} else ( x := i32 0 )", arms.join(" else "))
        }),
        ("types", |n| {
            each(n, |i| format!("t{i} := type ( a := pub i32, b := pub u8 )")).join(", ")
        }),
    ];
    on_work_stack(move || {
        let counts = || {
            let walked = crate::regex_trie::WALKED.with(|w| w.get());
            (walked, crate::parse::LOOKUPS.with(|l| l.get()))
        };
        let walked: Vec<(&str, usize, usize, usize)> = shapes
            .into_iter()
            .flat_map(|(shape, program)| [100, 400, 800].map(|n| (shape, program, n)))
            .map(|(shape, program, n)| {
                let src = format!("{}, 0", program(n));
                let (mut store, mut trie, core) = new_core();
                let mut scopes = ScopeStack::new();
                scopes.push(core.root_scope);
                let before = counts();
                Parser::new(&src, &mut store, &mut trie, &core, scopes).parse_sequence().unwrap();
                let after = counts();
                (shape, n, after.0 - before.0, after.1 - before.1)
            })
            .collect();
        assert!(
            walked.chunks(3).all(|sizes| {
                let [(_, _, w100, l100), (_, _, w400, l400), (_, _, w800, l800)] = sizes else {
                    unreachable!("each shape at 100, 400 and 800")
                };
                (w800 - w400) * (l400 - l100) <= (w400 - w100) * (l800 - l400)
            }),
            "(shape, n, walked, lookups): {walked:?}"
        );
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// a type's fields whose names a closed bracket declares each miss, and asking whether that
/// bracket stands in the text being read steps through each scope a bounded number of times:
/// from 100 levels to 800, whether the open brackets or the closed ones nest, at most 3 steps a
/// level more.
#[test]
fn a_miss_steps_through_each_scope_a_bounded_number_of_times() {
    const NAMES: usize = 100;
    let declared: String = (0..NAMES).map(|i| format!("a{i} := i32 1, ")).collect();
    let fields: Vec<String> = (0..NAMES).map(|i| format!("a{i} := pub i32")).collect();
    let ty = format!("t := type ( {} )", fields.join(", "));
    let programs: Vec<(&str, usize, String)> = [100, 800]
        .into_iter()
        .flat_map(|n| {
            let (opens, closes) = ("( ".repeat(n), " )".repeat(n));
            [
                ("open", n, format!("( {declared}z := i32 1 ), {opens}{ty}{closes}, 0")),
                ("closed", n, format!("{opens}{declared}z := i32 1{closes}, {ty}, 0")),
            ]
        })
        .collect();
    on_work_stack(move || {
        let steps = || crate::identities::scope::SECTION_STEPS.with(|n| n.get());
        let stepped: Vec<(&str, usize, usize)> = programs
            .into_iter()
            .map(|(shape, n, src)| {
                let (mut store, mut trie, core) = new_core();
                let mut scopes = ScopeStack::new();
                scopes.push(core.root_scope);
                let before = steps();
                Parser::new(&src, &mut store, &mut trie, &core, scopes).parse_sequence().unwrap();
                (shape, n, steps() - before)
            })
            .collect();
        let at = |shape, n| stepped.iter().find(|s| (s.0, s.1) == (shape, n)).map_or(0, |s| s.2);
        assert!(
            ["open", "closed"].iter().all(|&shape| {
                at(shape, 100) >= NAMES && at(shape, 800) <= at(shape, 100) + 3 * 700
            }),
            "(shape, n, steps): {stepped:?}"
        );
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// a call in any arm of a compiled `else if` chain finds its fault exit by reading what was
/// opened since the last call, not all the arms open around it, whether those arms free
/// nothing or each frees a name.
#[test]
fn a_call_deep_in_a_compiled_else_if_chain_finds_its_fault_exit_in_bounded_work() {
    fn chain(n: usize, arm: impl Fn(usize) -> String) -> String {
        (0..n).map(|i| format!("if k == {i} ( {} ) else ", arm(i))).collect()
    }
    fn calls(n: usize) -> String {
        // Two lines, since an arm of one line lowers as that line and opens no scope.
        format!("f := fn (k := i32) -> i32 ( {}( 0 ) )", chain(n, |_| "x := h(k), x".into()))
    }
    fn ends(n: usize) -> String {
        let names: String = (0..n).map(|i| format!("a{i} := bag({i}), ")).collect();
        let arms = chain(n, |i| format!("a{i}.free(), v(k)"));
        format!("f := fn (k := i32) -> i32 ( {names}{arms}( v(k) ), k + 1 )")
    }
    on_work_stack(|| {
        let reads = |program: fn(usize) -> String, n: usize| {
            let src = format!(
                "h := fn (k := i32) -> i32 ( k + 1 ), v := fn (k := i32) -> void ( x := k ), \
                 bag := type ( n := pub mut i32, free := static pub fn () -> void ( n = 0 ) ), \
                 {}, f.compile(), f(1)",
                program(n)
            );
            let read = || crate::compile::EXIT_ENTRIES_READ.with(|r| r.get());
            crate::compile::MOST_OPEN_AT_EXIT.with(|m| m.set(0));
            let before = read();
            assert_eq!(run_in_pass(&src), 2, "{n} arms");
            (read() - before, crate::compile::MOST_OPEN_AT_EXIT.with(|m| m.get()))
        };
        // The `ends` chain stays short: parsing it takes time worse than quadratic in its arms.
        for (shape, program, short, long) in
            [("calls", calls as fn(_) -> _, 50, 400), ("ends", ends, 20, 60)]
        {
            let (read_short, open_short) = reads(program, short);
            let (read_long, open_long) = reads(program, long);
            let (at_short, at_long) = (read_short / short, read_long / long);
            assert!(
                read_short > 0 && at_long <= at_short + 2,
                "{shape}: {read_short} reads at {short} arms, {read_long} at {long}"
            );
            // Arms that free nothing leave nothing open for the arms inside them.
            if shape == "calls" {
                assert_eq!(open_short, open_long, "calls: entries open at {short} and {long} arms");
            }
        }
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// a compiled body whose every line makes a bag and then calls what may fault holds
/// instructions in step with its lines, not with its lines times the bags open at each.
#[test]
fn a_compiled_body_of_many_faulting_lines_holds_instructions_in_step_with_its_lines() {
    on_work_stack(|| {
        let per_line = |n: usize| {
            let lines: String = (0..n).map(|i| format!("b{i} := bag({i}), v(k), ")).collect();
            let src = format!(
                "v := fn (k := i32) -> void ( x := k ), \
                 bag := type ( n := pub mut i32, free := static pub fn () -> void ( n = 0 ) ), \
                 f := fn (k := i32) -> i32 ( {lines}k + 1 ), f.compile(), f(1)"
            );
            let compiled = || crate::compile::INSTS_COMPILED.with(|c| c.get());
            let before = compiled();
            assert_eq!(run_in_pass(&src), 2, "{n} lines");
            (compiled() - before) / n
        };
        let (at_short, at_long) = (per_line(50), per_line(200));
        assert!(
            at_short > 0 && at_long <= at_short + 2,
            "{at_short} instructions per line at 50 lines, {at_long} at 200"
        );
    });
}

#[test]
fn the_unknown_is_one_value_a_type_or_dyad_place_holds() {
    assert_eq!(run_script("a := mut type, a = ?, a == ?"), 1);
    assert_eq!(run_script("a := mut type, a = ?, a != ?"), 0);
    assert_eq!(run_script("a := mut type, a = i32, a == ?"), 0);
    assert_eq!(run_script("a := mut type, a = i32, a != ?"), 1);
    assert_eq!(run_script("d := mut dyad, d = ?, d == ?"), 1);
    assert_eq!(run_script("? == ?"), 1);
    assert_eq!(run_script("f := fn (t := type) -> bool ( t != ? ),\nf(i32)"), 1);
    assert_eq!(run_script("f := fn (t := type) -> bool ( t != ? ),\nf(?)"), 0);
    assert_eq!(run_script("m := mut type, m = ?, if (m != ?) (1) else (2)"), 2);
    // A number place refuses it: the plain mismatch.
    assert_eq!(script_parse_err("x := mut i32 5, x = ?"), ParseError::TypeMismatch);
    assert_eq!(script_parse_err("x := i32 5, x == ?"), ParseError::UnsupportedOperands);
}

/// `?` reads nothing off the identity to its left: one still to take its turn, ranked with the
/// number types or not, takes `?` as its operand and decides what it is there.
#[test]
fn the_identity_that_takes_the_unknown_decides_what_it_is() {
    let q = "q := type ( v := pub u64, parse_rank := static pub i32.parse_rank, parse := static pub fn (tape := parsing_tape) -> void! ( \
             tape[0].type = q, if tape[1] == ? ( tape[0].v = 1 ) else ( tape[0].v = 2 ), \
             tape.remove(1), tape.is_constructed[0] = true ) ),\n";
    assert_eq!(run_script(&format!("{q}x := q ?, x.v")), 1);
    assert_eq!(run_script(&format!("{q}x := q 5, x.v")), 2);
    assert_eq!(run_script("x := mut i32 ?, x = 5, x"), 5);
    assert_eq!(run_script("T := type i64, x := mut T ?, x = 5, x"), 5);
    assert_eq!(run_script("f := fn () -> i32 ( x := mut i32 ?, x = 4, x ), f.compile(), f()"), 4);
    assert_eq!(run_script("r := mut rational_number ?, r = 1/4, r * 4"), 1);
}

#[test]
fn a_valueless_place_is_read_only_after_a_sibling_write() {
    let unwritten = |name: &str| ParseError::Unwritten(Box::new(name.into()));
    assert_eq!(script_parse_err("x := i32, x"), unwritten("x"));
    assert_eq!(script_parse_err("x := mut i32, x = x + 1, x"), unwritten("x"));
    assert_eq!(run_script("x := mut i32, x = 4, x + 1"), 5);
    assert_eq!(script_parse_err("x := mut i32, x:type == i32"), unwritten("x"));
    // A write nested in a group, an `if`, a loop or a `fn` body does not fill.
    assert_eq!(script_parse_err("x := mut i32, (x = 4), x"), unwritten("x"));
    assert_eq!(script_parse_err("x := mut i32, if (true) (x = 4), x"), unwritten("x"));
    assert_eq!(script_parse_err("x := mut i32, for 0..2 ( x = 1 ), x"), unwritten("x"));
    assert_eq!(
        script_parse_err("x := mut i32, f := fn () -> i32 ( x = 4, 1 ), f(), x"),
        unwritten("x")
    );
    // Text position decides: a body read before the write is refused, one after passes.
    assert_eq!(
        script_parse_err("x := mut i32, g := fn () -> i32 ( x ), x = 1, g()"),
        unwritten("x")
    );
    assert_eq!(run_script("x := mut i32, x = 1, g := fn () -> i32 ( x ), g()"), 1);
}

#[test]
fn a_read_or_write_through_an_unwritten_pointer_is_refused_at_parse() {
    let unwritten = |name: &str| ParseError::Unwritten(Box::new(name.into()));
    assert_eq!(script_parse_err("p := @i32, p@"), unwritten("p"));
    assert_eq!(script_parse_err("p := @i32, p@ = 5, 1"), unwritten("p"));
    assert_eq!(script_parse_err("f := fn () -> i32 ( p := @i32, p@ ), f()"), unwritten("p"));
    assert_eq!(script_parse_err("f := fn () -> f64 ( p := @f64, p@ ), f()"), unwritten("p"));

    assert_eq!(run_script("c := i32 7, q := &c, q@"), 7);
    assert_eq!(
        run_script("f := fn () -> i32 ( c := mut i32 1, q := &c, q@ = 9, c ), f.compile(), f()"),
        9
    );
}

#[test]
fn address_of_a_parameter_works_both_tiers() {
    diff_typed_call("fn (a := i32) -> i32 ( q := &a, q@ )", "f(7)", 7);
    diff_typed_call("fn (a := mut i32) -> i32 ( q := &a, q@ = 5, a )", "f(7)", 5);
}

#[test]
fn address_of_a_cell_a_field_through_a_pointer_and_a_call_place_both_tiers() {
    for (f, args, expect) in [
        ("f := fn (a := @ mut i32) -> i32 ( q := &(a@), q@ = 5, a@ )", "x := mut i32 3, f(&x)", 5),
        (
            "point := type ( x := i32, y := pub mut i32 ), \
             f := fn (p := @ mut point) -> i32 ( q := &(p@.y), q@ = 9, p@.y )",
            "v := mut point (1, 2), f(&v)",
            9,
        ),
        (
            "get := fn (p := @ mut i32) -> i32 ( p@ ), \
             f := fn (a := @ mut i32) -> i32 ( q := &(get(a)), q@ = 4, a@ )",
            "x := mut i32 3, f(&x)",
            4,
        ),
    ] {
        for compile in ["", "f.compile(), "] {
            assert_eq!(run_script(&format!("{f}, {compile}{args}")), expect, "{f} / {compile}");
        }
    }
    assert_eq!(run_script("a := try alloc 1 of mut i32 3, p := &(a@), p@ = 7, a@"), 7);
    // `&` keeps `mut` only where `=` into the place is granted: a `mut` field of a value read
    // through an `@point`, of a name that is not `mut`, of a pointer at an `i32`.
    for src in [
        "point := type ( y := pub mut i32 ), f := fn (p := @point) -> i32 ( q := &(p@.y), q@ = 9, 1 )",
        "point := type ( y := pub mut i32 ), v := point (2), q := &v.y, q@ = 9, 1",
        "get := fn (p := @i32) -> i32 ( p@ ), f := fn (a := @i32) -> i32 ( q := &(get(a)), q@ = 4, 1 )",
        "x := i32 3, q := &x, q@ = 4, 1",
    ] {
        assert_eq!(script_parse_err(src), ParseError::PointeeNotMutable, "{src}");
    }
}

#[test]
fn a_write_through_a_cell_a_field_through_a_pointer_and_a_call_place_both_tiers() {
    for (f, args, expect) in [
        ("f := fn (a := @ mut i32) -> i32 ( a@ = 4, a@ )", "x := mut i32 1, f(&x)", 4),
        (
            "point := type ( x := pub i32, y := pub mut i32 ), \
             f := fn (p := @ mut point) -> i32 ( p@.y = 9, p@ = point(5, p@.y), p@.x + p@.y )",
            "v := mut point (1, 2), f(&v)",
            14,
        ),
        (
            "get := fn (p := @ mut i32) -> i32 ( p@ ), \
             f := fn (a := @ mut i32) -> i32 ( get(a) = 7, a@ )",
            "x := mut i32 3, f(&x)",
            7,
        ),
    ] {
        for compile in ["", "f.compile(), "] {
            assert_eq!(run_script(&format!("{f}, {compile}{args}")), expect, "{f} / {compile}");
        }
    }
    // The base is checked before the write, as a read through it checks it.
    for compile in ["", "f.compile(), "] {
        let src = format!(
            "f := fn (q := @@ mut i32) -> i32 ( q@@ = 7, 1 ), {compile}p := try alloc 1 of @ mut i32 ?, f(p)"
        );
        let got = run_script_result(&src);
        assert!(matches!(got, Err(crate::run::RunError::NullPointer)), "{src}: {got:?}");
    }
}

#[test]
fn a_cell_that_owns_takes_a_copy_or_a_value_made_or_moved() {
    let made = "q := try alloc 1 of mut own @i32 ?, a := try alloc 1 of mut i32 5";
    assert_eq!(run_script(&format!("{made}, q@ = a, a@ = 6, q@@ * 10 + a@")), 56);
    assert_eq!(
        parse_err(&format!("( {made}, x := i32 3, q@ = &x )")),
        ParseError::NonOwningIntoOwning
    );
    assert_eq!(run_script(&format!("{made}, q@ = move a, q@@")), 5);
}

#[test]
fn address_of_what_has_no_address_is_refused() {
    for src in [
        // A name that is no place names its value already.
        "( x := 5, &x )",
        "( x := 1 + 2, &(x) )",
        "( &(i32 ?) )",
        "( x := i32 3, &x.:name )",
        "( m := mut hashmap i32 -> i32 ?, m.set(1, 2), &(m[1]) )",
    ] {
        assert_eq!(parse_err(src), ParseError::BadAddressOf, "{src}");
    }
}

#[test]
fn address_of_a_value_nothing_names_holds_it_both_tiers() {
    for (f, args, expect) in [
        ("w := type ( x := pub i64 ), g := fn () -> i64 ( p := &w(7), p@.x )", "g()", 7),
        ("f := fn () -> i32 ( 7 ), g := fn () -> i32 ( p := &(f()), p@ )", "g()", 7),
        ("g := fn (a := i32) -> i32 ( p := &(a + 1), q := &(a + 2), p@ * 10 + q@ )", "g(3)", 45),
        (
            "g := fn (a := i32) -> i32 ( s := mut i32 0, \
             for i in 0..3 ( p := &(a + i), s = s + p@ ), s )",
            "g(1)",
            6,
        ),
        // A call that ends in a `return` is no place: `&` holds a copy of what it gives.
        (
            "get := fn (p := @i32) -> i32 ( return p@ ), \
             g := fn (a := @ mut i32) -> i32 ( p := &(get(a)), a@ = 9, p@ )",
            "x := mut i32 3, g(&x)",
            3,
        ),
        ("g := fn (a := @i32) -> i32 ( p := &(a + 1), (p@ - 1)@ )", "x := mut i32 4, g(&x)", 4),
    ] {
        for compile in ["", "g.compile(), "] {
            assert_eq!(run_script(&format!("{f}, {compile}{args}")), expect, "{f} / {compile}");
        }
    }
    assert_eq!(run_script("x := i32 3, p := &x.:lex_rank, p@ == x.:lex_rank"), 1);
}

#[test]
fn a_pointer_steps_by_whole_cells_both_tiers() {
    // Cell k of the span `alloc n of T v` made is `(p + k)@`, for any cell width.
    assert_eq!(
        run_script("a := try alloc 3 of mut i32 7, b := a + 1, b@ = 9, (a + 2)@ = 11, a@ + (a + 1)@ * 10 + (b + 1)@ * 100 + (b - 1)@ * 1000"),
        8197
    );
    assert_eq!(
        run_script("a := try alloc 4 of mut i64 3, k := i32 3, (a + k)@ = 40, i := u8 1, (a + i)@ = 5, (a + 3)@ + (a + 1)@ + (a + 2)@"),
        48
    );
    assert_eq!(
        run_script("holder := type (r := pub @ mut i32), a := try alloc 3 of mut i32 4, h := holder(a), (h.r + 2)@ = 8, (h.r + 2)@ + a@"),
        12
    );
    let walk = "f := fn (p := @ mut i32, n := i32) -> i32 ( for i in 0..n ( (p + i)@ = i * 10 ), s := mut i32 0, for i in 0..n ( s = s + (p + n - 1 - i)@ ), s )";
    assert_eq!(run_script(&format!("{walk}, a := try alloc 4 of mut i32 0, f(a, 4)")), 60);
    assert_eq!(
        run_script(&format!("{walk}, f.compile(), a := try alloc 4 of mut i32 0, f(a, 4)")),
        60
    );
    // A step of any integer type counts cells: an unsigned one too.
    let step = "f := fn (p := @ mut i32, k := u64, j := u8) -> i32 ( (p + k)@ = 9, (p + 2 - j)@ )";
    assert_eq!(run_script(&format!("{step}, a := try alloc 3 of mut i32 7, f(a, 1, 1)")), 9);
    assert_eq!(
        run_script(&format!("{step}, f.compile(), a := try alloc 3 of mut i32 7, f(a, 1, 1)")),
        9
    );
    assert_eq!(
        run_script("a := try alloc 3 of mut i32 7, (a + (u64 1))@ = 9, b := a + 2, (b - (u8 1))@"),
        9
    );
}

#[test]
fn a_pointer_steps_only_by_an_integer_on_its_right() {
    let defs = &["p := try alloc 1 of i32 0", "q := try alloc 1 of i32 0"];
    assert_eq!(parse_err_after(defs, "p * 2"), ParseError::UnsupportedOperands);
    assert_eq!(parse_err_after(defs, "p + q"), ParseError::UnsupportedOperands);
    assert_eq!(parse_err_after(defs, "1 + p"), no_sum());
    assert_eq!(parse_err_after(defs, "p + f64 1"), ParseError::UnsupportedOperands);
    assert_eq!(parse_err_after(defs, "p + 1.5"), ParseError::UncomputableLiteral);
}

#[test]
fn parameter_reassignment_works_both_tiers() {
    diff_typed_call("fn (a := mut i32) -> i32 ( a = a + 1, a )", "f(41)", 42);
}

/// Parse `src` as a whole script and run it with the compiler attached, so `f.compile()` works.
fn run_script_result(src: &str) -> Result<i64, crate::run::RunError> {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    // SAFETY: `root` is the sequence just parsed; its exprs are valid.
    unsafe { rt.run(root).map(|bits| rational::as_number(&core, root, bits)) }
}

fn script_parse_err(src: &str) -> ParseError {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    p.parse_sequence().unwrap_err()
}

fn run_script(src: &str) -> i64 {
    run_script_result(src).unwrap()
}

/// Runs `src` in the one pass, as the command line does, so a `type ( … )` built when its body
/// runs reaches the parser: the value the program gives.
fn run_in_pass(src: &str) -> i64 {
    run_in_pass_result(src).unwrap()
}

/// [`run_in_pass`], or the error that stopped the program.
fn run_in_pass_result(src: &str) -> Result<i64, ParseError> {
    run_read(src, false).map(|(value, _)| value)
}

/// [`run_in_pass`] of a program in a section of its own, as `main` reads one: without it, the
/// program's names count as the start's.
fn run_in_section(src: &str) -> i64 {
    run_read(src, true).unwrap().0
}

/// The program's value, and how many bytes the store then holds.
fn run_read(src: &str, in_section: bool) -> Result<(i64, usize), ParseError> {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    if in_section {
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
    }
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
    p.read_lines(crate::parse::LinesEnd::TextEnd)?;
    let (node, bits) = p.finish()?.expect("the program gives a value");
    // SAFETY: `node` is the line that gave the program its value, `bits` that value.
    let value = unsafe { rational::as_number(&core, node, bits) };
    p.end_tail()?;
    Ok((value, store.stats().total_bytes()))
}

/// Runs `f` on the work stack, as `main` runs every program: a deep recursion then meets
/// the stack guard, not the harness's 2 MiB thread.
pub(super) fn on_work_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let test = std::thread::current().name().unwrap_or("work").to_owned();
    crate::stack::on_work_stack(std::thread::Builder::new().name(test), f)
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Runs `f` once no more than `left` bytes of the work stack stand above its limit.
fn with_stack_left<T>(left: usize, f: impl FnOnce() -> T) -> T {
    let pad = [0u8; 1024];
    std::hint::black_box(&pad);
    let r = if crate::stack::here() > crate::stack::limit() + left {
        with_stack_left(left, f)
    } else {
        f()
    };
    std::hint::black_box(&pad);
    r
}

#[test]
fn a_deoptimized_or_recompiled_callee_is_reached_by_an_earlier_compiled_caller() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "g := fn () -> i32 ( 41 ),\nf := fn () -> i32 ( g() + 1 ),\ng.compile(),\nf.compile(),\nf()";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    // SAFETY: `root` is the sequence just parsed; its first two lines declare `g` and `f`.
    let (g, f) = unsafe {
        assert_eq!(rt.run(root).unwrap(), 42);
        let items = crate::identities::array::items(*(dyad::value(root) as *const DyadPtr));
        let fn_of = |i: usize| declare::declared_of(items[i]);
        (fn_of(0), fn_of(1))
    };
    assert_eq!(rt.store.live_artifacts(), 2);
    let call = rt.store.alloc_leaf(f);

    // SAFETY: `call` applies the fn node `f`; `g` is a fn node; both from the store.
    unsafe {
        assert_eq!(rt.run(call).unwrap(), 42);
        // f's code reads g's entry at the jump: zero sends it to the body-walk.
        rt.deopt(g);
        assert_eq!(rt.store.live_artifacts(), 1);
        assert_eq!(rt.run(call).unwrap(), 42);
        compile_fn(&mut rt, &core.lower, g).unwrap();
        assert_eq!(rt.store.live_artifacts(), 2);
        assert_eq!(rt.run(call).unwrap(), 42);
        // A recompile with no jump live frees the old code at once.
        compile_fn(&mut rt, &core.lower, g).unwrap();
        assert_eq!(rt.store.live_artifacts(), 2);
        rt.deopt(f);
        assert_eq!(rt.store.live_artifacts(), 1);
        assert_eq!(rt.run(call).unwrap(), 42);
        rt.deopt(f);
        assert_eq!(rt.store.live_artifacts(), 1);
    }
}

#[test]
fn code_retired_under_a_live_jump_is_freed_when_the_jump_returns() {
    let (mut store, mut trie, core) = new_core();
    let node = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("i32 1 + i32 1", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `node` is the expression just parsed.
    let (first, second) = unsafe {
        (
            compile_nullary_i32(&mut rt, &core.lower, node).unwrap(),
            compile_nullary_i32(&mut rt, &core.lower, node).unwrap(),
        )
    };
    store.install_artifact(node, first);
    store.enter_jump();
    store.install_artifact(node, second);
    assert_eq!(store.live_artifacts(), 2, "retired, not freed, while a jump is live");
    store.leave_jump();
    assert_eq!(store.live_artifacts(), 1);
}

#[test]
fn interpreted_recursion_stacks_frames() {
    // 1..=500 sums right only if no call's frame aliases another's.
    let src = "f := fn (n := i64) -> i64 ( m := mut i64 0, m = n, if (n == 0) (0) else (m + f(n - 1)) ),\nf(500)";
    assert_eq!(on_work_stack(|| run_script(src)), 125_250);
}

#[test]
fn nested_calls_in_argument_position_release_frames_lifo() {
    // The callee's frame is claimed before its arguments evaluate; the inner calls must not clobber it.
    let src = "g := fn (x := i64) -> i64 ( x + x ),\nf := fn (a := i64, b := i64) -> i64 ( a + b ),\nf(g(3), g(4) + g(0))";
    assert_eq!(run_script(src), 14);
}

#[test]
fn compile_member_installs_code_the_next_call_jumps_to() {
    assert_eq!(
        run_script("double := fn (x := i64) -> i64 ( x + x ),\ndouble.compile(),\ndouble(21)"),
        42
    );
    assert_eq!(
        run_script(
            "fact := fn (n := i64) -> i64 ( if (n < 2) (1) else (n * fact(n - 1)) ),\nfact.compile(),\nfact(20)"
        ),
        2_432_902_008_176_640_000
    );
}

#[test]
fn compile_member_before_and_after_agree() {
    assert_eq!(
        run_script(
            "double := fn (x := i64) -> i64 ( x + x ),\na := double(21),\ndouble.compile(),\na + double(21)"
        ),
        84
    );
}

/// A power operator defined in Logos, spelled with a word so the script needs no fresh symbol,
/// minting through a function of its own by the base's type.
const POW_TYPE: &str = "pw := type (\n\
     get_mint := static fn (l := type) -> type (\n\
         place := type_mint.step(type_mint.step(0, pw), l),\n\
         mint := mut type type_mint.kept(place),\n\
         if mint != ? return mint,\n\
         mint = type ( a := pub l, b := pub i32, output_type := static type l, run := static pub fn () -> output_type ( r := mut output_type 1, for 0..b ( r = r * a ), r ) ),\n\
         type_mint.keep(place, mint),\n\
         mint\n\
     ),\n\
     parse_rank := static pub (*.parse_rank + 1),\n\
     associativity := static pub right,\n\
     parse := static pub fn (tape := parsing_tape) -> void! (\n\
         if tape[-1]:type == void abort «pw takes a left operand»,\n\
         tape[0].type = get_mint(tape[-1]:type), tape[0].a = tape[-1],\n\
         tape[0].b = tape[1],\n\
         tape.is_constructed[0] = true,\n\
         tape.remove(1),\n\
         tape.remove(-1)\n\
     )\n\
    ),\n";

#[test]
fn a_run_type_mints_through_its_chooser_once_per_set_of_field_types() {
    let (mut store, mut trie, core) = new_core();
    let src = format!(
        "{POW_TYPE}x := i32 2,\ny := i32 3,\nz := f64 2.0,\np3 := x pw 3,\nq2 := y pw 2,\nz2 := z pw 2,\nx pw 3 + y pw 2"
    );
    let seq = {
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(&src, &mut store, &mut trie, &core, scopes);
        p.parse_sequence().unwrap()
    };
    let f64_ = core.numtypes[NumType::F64 as usize];
    // SAFETY: a sequence node's first slot is its expression array; its lines are nodes.
    unsafe {
        let lines = array::items(*(dyad::value(seq) as *const DyadPtr));
        let pw = declare::declared_of(lines[0]);
        let [two, three, real] = [lines[4], lines[5], lines[6]].map(|l| declare::rhs_of(l));
        assert_ne!(dyad::ty(two), pw);
        // `x pw 3` and `y pw 2` are nodes of `pw`'s mint for `i32`, `z pw 2` of its mint for `f64`.
        assert_eq!(dyad::ty(three), dyad::ty(two));
        assert_ne!(dyad::ty(real), dyad::ty(two));
        assert_eq!(read::output_type(&core, two), core.i32_);
        assert_eq!(read::output_type(&core, real), f64_);
        // One function per mint, built for its first node and found for the next.
        assert!(!run_body::spec_of(two).is_null());
        assert_eq!(run_body::spec_of(three), run_body::spec_of(two));
        assert_ne!(run_body::spec_of(real), run_body::spec_of(two));
    }
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `seq` is the sequence just parsed.
    assert_eq!(unsafe { rt.run(seq) }.unwrap(), 17);
}

#[test]
fn a_node_of_a_run_type_runs_the_function_built_for_its_fields() {
    assert_eq!(run_script(&format!("{POW_TYPE}2 pw 10 + 1")), 1025);
    assert_eq!(run_script(&format!("{POW_TYPE}2 pw 3 pw 2")), 512);
    // A type with a run and no parse of its own has no call form.
    assert_eq!(
        parse_err_after(
            &["sq2 := type ( a := i32, run := static pub fn () -> void ( a * a ) )"],
            "sq2(5)"
        ),
        ParseError::RunTypeApplied
    );
}

#[test]
fn a_parse_is_ranked_by_what_it_takes_from_its_right() {
    let (mut store, mut trie, core) = new_core();
    for def in [
        "q := type ( parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true ) )",
        "chooser := type ( parse_rank := static pub fn.parse_rank, parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true ) )",
    ] {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        Parser::new(def, &mut store, &mut trie, &core, s).parse_expression().unwrap();
    }
    let [q, chooser] = ["q", "chooser"].map(|name| use_of(&mut store, &mut trie, &core, name));
    // SAFETY: each is the binding of a type with a record head.
    unsafe {
        let [q, chooser] = [q, chooser].map(|b| Binding::read(b).dyad);
        let apply = meta::prec::APPLY;
        assert_eq!(meta::parse_rank_of(q), apply);
        assert_eq!(meta::parse_rank_of(chooser), meta::parse_rank_of(core.fn_type));
        assert_eq!(meta::parse_rank_of(chooser), meta::prec::ONE_RANK);
    }
}

#[test]
fn a_run_hands_a_static_call_through_self_its_own_value_in_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    let src = "inc := type ( a := i32, output_type := type, \
        twice := static fn () -> i32 ( a * 2 ), run := static pub fn () -> output_type ( twice() + 1 ), \
        parse_rank := static pub (*.parse_rank + 1), parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = inc, \
        tape[0].a = tape[-1], tape[0].output_type = i32, tape.is_constructed[0] = true, \
        tape.remove(-1) ) ),\nf := fn (y := i32) -> i32 ( y inc ),\nf(5)";
    let seq = {
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        p.parse_sequence().unwrap()
    };
    // SAFETY: a sequence node's first slot is its expression array; `f`'s body is its one line.
    let (call, spec) = unsafe {
        let exprs = array::items(*(dyad::value(seq) as *const DyadPtr));
        let call = exprs[2];
        let read::Read::Executable(read::Dispatch::Call(f)) = read::read_kind(&core, call) else {
            panic!("`f(5)` is a call");
        };
        let body = *(dyad::value(f) as *const DyadPtr).add(FN_BODY);
        let node = if dyad::ty(body) == core.scope {
            *scope::exprs_of(body).unwrap().last().unwrap()
        } else {
            body
        };
        (call, run_body::spec_of(node))
    };
    assert!(!spec.is_null());
    let mut rt = Runtime::new(&core, &mut store).with_compiler(&core.lower);
    // SAFETY: `call` and `spec` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    unsafe { compile_fn(&mut rt, &core.lower, spec) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!((interp, jit), (11, 11));
}

#[test]
fn a_node_of_a_run_type_compiles_as_a_call_of_its_function() {
    // Only the caller compiles; the node's function stays interpreted behind the boundary.
    assert_eq!(
        run_script(&format!(
            "{POW_TYPE}f := fn (x := i32) -> i32 ( x pw 3 + 1 ),\na := f(2),\nf.compile(),\na + f(2)"
        )),
        18
    );
    assert_eq!(
        run_script(&format!(
            "{POW_TYPE}f := fn (x := i32) -> i32 ( x pw 3 + 1 ),\nf.compile(),\nf(2)"
        )),
        9
    );
}

/// What identities/type.logos raises for a slot declared in another form than its own.
fn wrong_form(kind: SlotKind) -> ParseError {
    ParseError::ConstructorFailed(Box::new(format!(
        "error.slot_form: the slot `{}` is declared `{}`",
        kind.spelling(),
        kind.form()
    )))
}

#[test]
fn a_slot_is_declared_in_its_own_form_and_a_run_type_has_no_place() {
    // ›Every type declares its own slots as `static` fields; `type`'s parse checks the mandatory
    // ones‹ [[R219]]
    assert_eq!(
        parse_err("t := type (run = 5)"),
        ParseError::SlotFilled(SlotKind::Run, Box::default())
    );
    assert_eq!(
        parse_err("t := type (parse_rank = 60)"),
        ParseError::SlotFilled(SlotKind::ParseRank, Box::new("60".into()))
    );
    assert_eq!(
        parse_err("t := type (parse_rank = *.parse_rank + 1)"),
        ParseError::SlotFilled(SlotKind::ParseRank, Box::new("(*.parse_rank + 1)".into()))
    );
    for (wrong, kind) in [
        ("t := type (run := static pub 5)", SlotKind::Run),
        (
            "t := type (parse := static pub fn (tape := parsing_tape) -> void ( tape.recenter(0) ))",
            SlotKind::Parse,
        ),
        (
            "t := type (parse := static pub fn (t := parsing_tape) -> void! ( t.recenter(0) ))",
            SlotKind::Parse,
        ),
        ("t := type (free := static pub fn (x := i32) -> void ( print «x» ))", SlotKind::Free),
        ("t := type (free := static pub fn () -> void! ( print «x» ))", SlotKind::Free),
        (
            "t := type (a := i32, output_type := static type i32, \
             run := static pub fn () -> output_type! ( a ))",
            SlotKind::Run,
        ),
        ("t := type (a := pub i32, run := static fn () -> void! ( ))", SlotKind::Run),
        ("t := type (a := pub i32, run := static fn () -> i32 ( 3 ))", SlotKind::Run),
        ("t := type (a := pub i32, read := static fn (m := u64) -> void ( ))", SlotKind::Read),
        ("t := type (a := pub i32, write := static fn (m := u64) -> void ( ))", SlotKind::Write),
        (
            "t := type (a := pub i32, write := static fn (member := mut u64) -> void ( ))",
            SlotKind::Write,
        ),
    ] {
        assert_eq!(parse_err(wrong), wrong_form(kind), "{wrong}");
    }
    for (wrong, kind) in [
        (
            "t := type (parse := pub fn (tape := parsing_tape) -> void! ( tape.recenter(0) ))",
            SlotKind::Parse,
        ),
        ("t := type (parse_rank := pub 60)", SlotKind::ParseRank),
        ("t := type (associativity := right)", SlotKind::Associativity),
    ] {
        assert_eq!(parse_err(wrong), ParseError::SlotForm(kind), "{wrong}");
    }
    // The form stands in the slot's line, and its body is built once every line is read.
    for wrong in [
        "t := type (free := static pub fn (x := i32) -> void ( 0 ))",
        "t := type (free := static pub fn () -> void! ( 0 ))",
    ] {
        assert_eq!(parse_err(wrong), wrong_form(SlotKind::Free), "{wrong}");
    }
    assert_eq!(
        parse_err("t := type (parse_rank := static pub *.parse_rank + 1)"),
        ParseError::SlotNotWhole(SlotKind::ParseRank)
    );
    assert_eq!(
        parse_err("t := type (parse_rank := static pub 60, parse_rank := static pub 61)"),
        ParseError::Resolve(crate::parse::ResolveError::Redeclared("parse_rank".into()))
    );
    assert_eq!(
        parse_err("t := type (a := i32, run := static pub fn () -> output_type ( a ))"),
        ParseError::RunArrow(false)
    );
    assert_eq!(
        parse_err(
            "t := type (a := i32, output_type := static type i32, \
             run := static pub fn () -> void ( a ))"
        ),
        ParseError::RunArrow(true)
    );
    // `run` works on a value of its type, so a call through the type has none to give it.
    for (call, name, member) in [("t.run()", "run", true), ("r := t.run, r()", "r", false)] {
        assert_eq!(
            parse_err(&format!(
                "( t := type (a := pub i32, run := static pub fn () -> void ( print «{{a}}» )),\n\
                 {call} )"
            )),
            ParseError::StaticFnNeedsValue { name: Box::new(name.into()), member },
            "{call}"
        );
    }
    assert_eq!(parse_err("free = 5"), ParseError::FreeIsNoPlace);
    // ›Slot words are known only inside a type body‹ [[R220]]: `b = 3` whatever `b` names.
    for written in [
        "t := type (a := static pub mut i32 1, a = 3)",
        "t := type (x := pub mut i32, x = 3)",
        "t := type (output_type := static type i32, output_type = i64)",
        "t := type (w = 5)",
    ] {
        assert_eq!(parse_err(written), ParseError::TypeBodyLine, "{written}");
    }
    assert_eq!(
        parse_err("t := type (x := pub i32, lex_rank := static pub 2)"),
        ParseError::LexRankDeclared
    );
    // `pw` is an infix still waiting for its operands, not a type applied to `?`.
    assert!(matches!(parse_err_after(&[POW_TYPE], "p := pw ?"), ParseError::ConstructorFailed(_)));
}

#[test]
fn a_slot_without_pub_ranks_its_parse_and_is_read_only_inside_its_type() {
    // ›Fields are read with a dot outside their type, and bare inside it‹ [[R234]]
    let sq = |rank: &str| {
        format!(
            "sq := type ( a := pub i32, output_type := static type i32, \
             run := static fn () -> output_type ( a * a ), \
             parse_rank := static ({rank}), parse := static fn (tape := parsing_tape) -> void! \
             ( tape[0].type = sq, tape[0].a = tape[1], tape.remove(1), \
             tape.is_constructed[0] = true ) ),\nf := fn () -> i32 ( sq 2 + 1 ),\n"
        )
    };
    for tail in ["", "f.compile(), "] {
        assert_eq!(run_script(&format!("{}{tail}f()", sq("+.parse_rank + 1"))), 5, "{tail:?}");
        assert_eq!(run_script(&format!("{}{tail}f()", sq("+.parse_rank - 1"))), 9, "{tail:?}");
    }
    for read in ["t.parse_rank", "f := fn () -> f64 ( t.parse_rank ), f.compile(), f()"] {
        assert_eq!(
            parse_err(&format!("( t := type ( x := pub i32, parse_rank := static 60 ),\n{read} )")),
            ParseError::NotPub(Box::new("parse_rank".into())),
            "{read}"
        );
    }
    let open = "t := type ( x := pub i32, parse_rank := static pub 60 ),\n\
                f := fn () -> bool ( t.parse_rank == f64 60 ),\n";
    for tail in ["", "f.compile(), "] {
        assert_eq!(run_script(&format!("{open}{tail}f()")), 1, "{tail:?}");
    }
    // A type built in the seed declares no gates, so its slots are read as they are.
    assert_eq!(run_script("+.associativity == left"), 1);
}

#[test]
fn equal_static_values_mint_one_type() {
    // ›Every type is minted by its contents through `type_mints`; the name that holds a
    // `type ( … )` gives it its identity‹ [[R383]]
    let pair = |a: &str, b: &str| {
        format!("a := type ( x := pub i32, {a} ),\nb := type ( x := pub i32, {b} ),\na == b")
    };
    // A rational is compared as the number it is, and a writable static never merges.
    for (a, b, same) in [
        ("60", "60", 1),
        ("60", "61", 0),
        ("(1/3)", "(2/6)", 1),
        ("(1/3)", "(1/4)", 0),
        ("rational_number 60", "rational_number 60", 1),
        ("mut 60", "mut 60", 0),
    ] {
        let src = pair(&format!("k := static pub {a}"), &format!("k := static pub {b}"));
        assert_eq!(run_script(&src), same, "{src}");
    }
    let (rank, side) = ("parse_rank := static pub", "associativity := static pub");
    for (a, b, same) in [
        ("60", "60", 1),
        ("60", "61", 0),
        ("f64 60", "f64 60", 1),
        ("f64 60", "f64 61", 0),
        ("60", "f64 60", 1),
        ("i32 60", "60", 1),
    ] {
        let src = pair(&format!("{rank} {a}"), &format!("{rank} {b}"));
        assert_eq!(run_script(&src), same, "{src}");
    }
    for (a, b, same) in [("right", "right", 1), ("right", "left", 0)] {
        let src = pair(&format!("{side} {a}"), &format!("{side} {b}"));
        assert_eq!(run_script(&src), same, "{src}");
    }
}

#[test]
fn a_bare_call_of_a_types_free_is_refused() {
    let free = "free := static pub fn () -> void ( print «bye» )";
    assert_eq!(
        parse_err(&format!(
            "r := type ( v := pub mut i32, {free}, g := static pub fn () -> void ( free() ) )"
        )),
        ParseError::TeardownUse
    );
    // A `{ … }`'s entry spelled `free` is no teardown.
    assert_eq!(run_script("s := { n := pub 4, free := pub fn () -> i32 ( n ) },\ns.free()"), 4);
}

#[test]
fn a_slots_fn_gated_in_brackets_is_read_as_any_members() {
    // ›Every type declares its own slots as `static` fields; `type`'s parse checks the mandatory
    // ones‹ [[R219]]
    let sq = "sq := type ( a := pub i32, output_type := static type i32, \
              run := static pub (fn () -> output_type ( a * a )), \
              parse_rank := static (+.parse_rank + 1), \
              parse := static (fn (tape := parsing_tape) -> void! ( tape[0].type = sq, \
              tape[0].a = tape[1], tape.remove(1), tape.is_constructed[0] = true )) ),\n\
              f := fn () -> i32 ( sq 3 + 1 ),\n";
    for tail in ["", "f.compile(), "] {
        assert_eq!(run_script(&format!("{sq}{tail}f()")), 10, "{tail:?}");
    }
}

#[test]
fn a_slot_body_reads_its_own_name_as_the_fn_it_builds() {
    for (slot, tail) in [
        ("free := static pub fn () -> void ( g := free, print «bye» )", "y := mut r,\ny.v = 3,\n1"),
        ("free := static pub fn () -> void ( print «{free}» )", "1"),
        ("parse := static pub fn (tape := parsing_tape) -> void! ( g := parse )", "1"),
    ] {
        let src = format!("r := type ( v := pub mut i32, {slot} ),\n{tail}");
        assert_eq!(run_script(&src), 1, "{src}");
    }
}

#[test]
fn a_read_or_write_slot_is_declared_in_its_form() {
    // ›A type may fill the slots `read` and `write`, which run when one of its fields is read or
    // written from outside; the union fills them‹ [[R389]]
    for (wrong, kind) in [
        ("t := type (read := static fn (a := i32) -> void ( ))", SlotKind::Read),
        ("t := type (read := static fn () -> void! ( ))", SlotKind::Read),
        ("t := type (read := static fn (member := i32) -> void ( ))", SlotKind::Read),
        ("t := type (read := static fn (member := u64, n := u64) -> void ( ))", SlotKind::Read),
        ("t := type (read := static fn (member := u64) -> i32 ( 1 ))", SlotKind::Read),
        ("t := type (write := static fn () -> void ( ))", SlotKind::Write),
        ("t := type (write := static fn (member := u64) -> i32 ( 1 ))", SlotKind::Write),
        ("t := type (write := static fn (member := u64) -> void! ( ))", SlotKind::Write),
    ] {
        assert_eq!(parse_err(wrong), wrong_form(kind), "{wrong}");
    }
    for (wrong, kind) in [
        ("t := type (read := pub i32)", SlotKind::Read),
        ("t := type (write := pub fn (member := u64) -> void ( ))", SlotKind::Write),
    ] {
        assert_eq!(parse_err(wrong), ParseError::SlotForm(kind), "{wrong}");
    }
    // A field read off another type's field holds no address its slots could run on.
    assert_eq!(
        parse_err(
            "( i := type ( j := pub mut i32,\n\
             read := static fn (member := u64) -> void ( print «r» ) ),\n\
             w := type ( k := pub mut i, peek := static fn () -> void ( print «{k.j}» ) ) )"
        ),
        ParseError::SlotUnplaced(Box::new("j".into()))
    );
}

#[test]
fn a_parsing_tape_takes_no_pointer_of_another_type() {
    assert_eq!(parse_err("( x := u64 7, t := parsing_tape (&x) )"), ParseError::TypeMismatch);
}

#[test]
fn a_compiled_caller_reaches_an_uncompiled_callee_through_the_interpreter() {
    assert_eq!(
        run_script(
            "g := fn (x := i32) -> i32 ( x + 1 ),\nf := fn (x := i32) -> i32 ( g(x) * 2 ),\nf.compile(),\na := f(3),\ng.compile(), f.compile(),\na + f(3)"
        ),
        16
    );
    assert_eq!(
        run_script(
            "h := fn () -> i32 ( 5 ),\ng := fn (x := i32) -> i32 ( h() + x ),\nf := fn (x := i32) -> i32 ( g(x) * 2 ),\nf.compile(),\nf(1)"
        ),
        12
    );
    assert_eq!(
        run_script(
            "v := fn (x := i32) -> void ( (x + 1).free() ),\nf := fn (x := i32) -> i32 ( v(x), x * 2 ),\nf.compile(),\nf(4)"
        ),
        8
    );
}

#[test]
fn a_second_compile_replaces_the_entry() {
    assert_eq!(
        run_script(
            "double := fn (x := i64) -> i64 ( x + x ),\ndouble.compile(),\ndouble.compile(),\ndouble(21)"
        ),
        42
    );
}

#[test]
fn compile_member_is_a_statement_not_a_value() {
    assert_eq!(
        parse_err("fn () -> i32 ( g := fn () -> i32 ( 1 ), g.compile() )"),
        ParseError::StatementAsValue
    );
}

#[test]
fn a_type_returning_fn_compiles_and_serves_comptime_calls() {
    // This used to panic on the type root's record tag.
    assert_eq!(
        run_script(
            "metatype := fn (i := i32) -> type ( if (i == 0) (i32) else (f64) ),\nmetatype.compile(),\nsame := metatype(0) == i32,\nother := metatype(1) == f64,\nif (same and other) (i64 1) else (i64 0)"
        ),
        1
    );
}

#[test]
fn compile_member_on_four_params_compiles_and_runs() {
    let v = run_script_result(
        "f := fn (a := i64, b := i64, c := i64, d := i64) -> i64 ( a + b + c + d ),\nf.compile(),\nf(1, 2, 3, 4)",
    );
    assert_eq!(v, Ok(10));
}

#[test]
fn an_addressed_local_stays_in_memory_under_promotion() {
    // A promoted `a` would return the stale 5.
    diff_typed_call("fn (x := i64) -> i64 ( a := mut i64 5, p := &a, p@ = 7, a + x )", "f(1)", 8);
}

#[test]
fn a_promoted_loop_matches_the_interpreter() {
    assert_eq!(
        run_script(
            "sum_to := fn (n := i64) -> i64 ( i := mut i64 0, s := mut i64 0, while (i < n) ( s = s + i, i = i + 1 ), s ),\nbefore := sum_to(1000),\nsum_to.compile(),\nbefore + sum_to(1000)"
        ),
        999_000
    );
}

#[test]
fn compile_is_reserved_only_on_fn_typed_values() {
    assert_eq!(run_script("point := type (compile := pub i32),\np := point(7),\np.compile"), 7);
}

#[test]
fn an_argument_must_be_the_parameters_logos() {
    let defs: &[&str] =
        &["f := fn (a := i32) -> i32 ( a )", "g := fn () -> i32 ( 1 )", "x := i64 5"];
    assert_eq!(parse_err_after(defs, "f(i32)"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "f(g)"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "f(«s»)"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "f(x)"), ParseError::NumberMayLose);

    assert_eq!(run_script("f := fn (a := i32) -> i32 ( a ), f(7)"), 7);
    assert_eq!(run_script("f := fn (a := i32) -> i32 ( a ), f(3 + 4)"), 7);
    assert_eq!(run_script("y := i32 2, f := fn (a := i32) -> i32 ( a ), f(y + 1)"), 3);
    assert_eq!(run_script("h := fn (a := dyad) -> i32 ( 1 ), h(i32)"), 1);
}

#[test]
fn a_literal_into_a_pointer_parameter_is_rejected() {
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "f := fn (p := @ mut i32) -> void ( p@ = 1 )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap();
    }
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new("f(0)", &mut store, &mut trie, &core, s);
    assert_eq!(p.parse_expression(), Err(ParseError::TypeMismatch));
}

/// Declare `point := type (x := pub mut i32, y := pub mut i32)` in the root scope.
fn declare_point(store: &mut Store, trie: &mut RegexTrie, core: &Core) {
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p =
        Parser::new("point := type (x := pub mut i32, y := pub mut i32)", store, trie, core, s);
    p.parse_expression().unwrap();
}

#[test]
fn record_instances_construct_read_and_write_fields_both_tiers() {
    let (mut store, mut trie, core) = new_core();
    declare_point(&mut store, &mut trie, &core);

    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn () -> i32 ( p := mut point(3, 4), p.x = p.x + 36, p.x + p.y + 2 )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // 3 + 36 = 39; 39 + 4 + 2 = 45.
    // SAFETY: `call`/`func` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` outlives the call; the artifact stays alive.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 45);
    assert_eq!(jit, interp);
}

#[test]
fn record_fields_lay_out_mixed_widths() {
    // u8, i64, i32 pack in declaration order at offsets 0, 1, 9.
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "cell := type (a := pub u8, b := pub i64, c := pub i32)",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap();
    }
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (n := i64) -> i64 ( q := cell(200, n, 7), q.b + i64(q.a) + i64(q.c) )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "f", test_binding(&mut store, core.binding_, func)) }
            .unwrap();
        let mut p = Parser::new("f(5000000000)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` outlives the call; the artifact stays alive.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, 5_000_000_207);
    assert_eq!(jit, interp);
}

#[test]
fn construction_and_field_access_are_checked() {
    let (mut store, mut trie, core) = new_core();
    declare_point(&mut store, &mut trie, &core);

    let mut check = |src: &str, expect: ParseError| {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
        assert_eq!(p.parse_expression(), Err(expect), "`{src}`");
    };
    check("point(1)", ParseError::CtorArity);
    check("point(1.5, 2)", ParseError::UncomputableLiteral);
    check("point(1, 2) + 1", no_sum());
    check("fn () -> i32 ( p := point(1, 2) )", ParseError::StatementAsValue);
    check(
        "( p := point(1, 2), p.z )",
        ParseError::Resolve(crate::parse::ResolveError::Unknown("z".into())),
    );
}

#[test]
fn assigning_into_a_comptime_binding_is_rejected() {
    assert_eq!(
        parse_err("( x := mut 5, x = 7 )"),
        ParseError::AssignToLiteral(Box::new("5".into()))
    );
    assert_eq!(
        parse_err("( x := mut (5/2), x = 7 )"),
        ParseError::AssignToLiteral(Box::new("5/2".into()))
    );
    assert_eq!(parse_err("( 5 = 7 )"), ParseError::AssignToLiteral(Box::new("5".into())));
}

#[test]
fn sequences_run_in_order_and_yield_the_trailing_expression() {
    diff_var_fn(NumType::I32, 0, "fn () -> i32 ( a = 10, a = a + 1, a + 1 )", 12);
}

#[test]
fn the_comma_is_an_optional_readability_separator() {
    diff_var_fn(NumType::I32, 0, "fn () -> i32 ( a = 10, a = a + 1, a + 1 )", 12);
}

#[test]
fn block_local_declarations_do_not_leak() {
    let (mut store, mut trie, core) = new_core();

    // Both lines are read in one section, as a session's are.
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    // SAFETY: the root scope is a scope node from the store.
    let section = unsafe { s.open_new(&mut store, core.scope) };
    let node = {
        let mut p = Parser::new("( x := i32 5, x + 1 )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `node` is the sequence just parsed.
    assert_eq!(unsafe { rt.run(node) }.unwrap(), 6);
    // SAFETY: same node; the sequence lowering yields its trailing value.
    let compiled = unsafe { compile_nullary_i32(&mut rt, &core.lower, node) }.unwrap();
    assert_eq!(unsafe { compiled.call(&mut rt) }.unwrap(), 6);

    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    s.push(section);
    let mut p = Parser::new("x", &mut store, &mut trie, &core, s);
    assert_eq!(
        p.parse_expression(),
        Err(crate::parse::ParseError::Resolve(crate::parse::ResolveError::OutOfScope("x".into())))
    );
}

#[test]
fn an_early_return_leaves_the_function_and_outside_one_is_refused() {
    assert_eq!(parse_err("( return 1, 2 )"), ParseError::ReturnOutsideFunction);
    diff_nullary_fn("fn () -> i32 ( k := i32 1, if (k == 1) (return 1), 2 )", 1);
    diff_typed_call("fn (n := i32) -> i32 ( if (n > 2) (return 7), n + 1 )", "f(5)", 7);
    diff_typed_call("fn (n := i32) -> i32 ( if (n > 2) (return 7), n + 1 )", "f(1)", 2);
    // The literal commits to the declared result, as the tail's does.
    diff_typed_call(
        "fn (n := i64) -> i64 ( if (n > 2) (return 5000000000), n )",
        "f(3)",
        5_000_000_000,
    );
    // Through a block bound to a name: the function is left, not the block.
    diff_typed_call(
        "fn (n := i32) -> i32 ( x := ( if (n == 0) (return 5), n ), x + 1 )",
        "f(0)",
        5,
    );
    assert_eq!(
        parse_err("fn (n := i32) -> i32 ( x := ( return 5 ), x + 1 )"),
        ParseError::StatementAsValue
    );
    assert_eq!(
        parse_err("fn (n := i32) -> type ( if (n > 2) (return 5), i32 )"),
        ParseError::BadDeclaredType
    );
}

#[test]
fn an_early_return_hands_on_a_held_or_made_value_only_under_own() {
    for body in [
        "p := try alloc 1 of i32 7, if (n > 2) (return p), &n",
        "( p := try alloc 1 of i32 7, if (n > 2) (return p) ), &n",
        "if (n > 2) (return try alloc 1 of i32 7), &n",
    ] {
        assert_eq!(
            parse_err(&format!("fn (n := i32) -> @i32! ( {body} )")),
            ParseError::HandsOnMade("(own @i32)!".into()),
            "{body}"
        );
    }
}

#[test]
fn a_tail_return_in_a_sequence_still_yields() {
    diff_nullary_fn("fn () -> i32 ( (1 + 1).free(), return 40 + 2 )", 42);
}

#[test]
fn adjacent_minus_is_subtraction() {
    // The literal regex is unsigned, so `a-1` lexes as `a`, `-`, `1`.
    diff_var_fn(NumType::I32, 43, "fn () -> i32 ( a-1 )", 42);
}

#[test]
fn negative_literals_via_prefix_minus() {
    diff_typed_call("fn (x := i32) -> i32 ( x )", "f(-1)", -1);
    diff_nullary_fn("fn () -> i32 ( i32(-5) )", -5);
    diff_nullary_fn("fn () -> i32 ( 0 - -3 )", 3);
}

#[test]
fn declaration_binds_a_name_to_a_value() {
    let (mut store, mut trie, core) = new_core();

    let decl = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("x := 5", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let bound = unsafe { declare::declared_of(decl) };
    unsafe {
        assert_eq!(dyad::ty(decl), core.declare_);
        assert_eq!(crate::binding::Binding::spelling(declare::binding_of(decl)), "x");
        assert_eq!(dyad::ty(bound), core.rational);
        assert_eq!(rational::mold_to(bound, NumType::I32), Some(5));
    }

    let x_ref = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("x", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    assert_eq!(unsafe { core.through(x_ref) }, bound);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `x_ref`/`decl` are valid nodes just parsed.
    unsafe {
        assert_eq!(rational::as_number(&core, x_ref, rt.run(x_ref).unwrap()), 5);
        assert_eq!(rt.run(decl).unwrap(), 0);
    }
    // SAFETY: `x_ref` is the binding of `x`.
    unsafe {
        assert!(
            !crate::identities::gate::name_has(&core, x_ref, core.pub_)
                && !crate::identities::gate::name_has(&core, x_ref, core.mut_)
        );
    }
}

/// The binding a use of `name` points at.
fn use_of(store: &mut Store, trie: &mut RegexTrie, core: &Core, name: &str) -> DyadPtr {
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new(name, store, trie, core, s);
    p.parse_expression().unwrap()
}

#[test]
fn a_type_read_reaches_roles_at_the_graph_level() {
    let (mut store, mut trie, core) = new_core();

    let mut s = ScopeStack::new();
    s.push(core.root_scope);

    let mut p = Parser::new("<.roles[0]", &mut store, &mut trie, &core, s);
    let role = p.parse_expression().unwrap();
    // SAFETY: `role` is the role-name string node the read just yielded.
    unsafe {
        assert_eq!(crate::identities::string::text(role), b"lhs");
    }
}

#[test]
fn pub_marks_the_names_binding() {
    let (mut store, mut trie, core) = new_core();

    let decl = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("x := pub 5", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    // SAFETY: `decl` is the declare node just parsed.
    unsafe {
        assert_eq!(dyad::ty(decl), core.declare_);
        let bound = declare::declared_of(decl);
        assert_eq!(dyad::ty(bound), core.rational);
        assert_eq!(rational::mold_to(bound, NumType::I32), Some(5));
    }
    let x_ref = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("x + 1", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `decl`/`x_ref` are valid nodes just parsed.
    unsafe {
        assert_eq!(rt.run(decl).unwrap(), 0);
        assert_eq!(rational::as_number(&core, x_ref, rt.run(x_ref).unwrap()), 6);
    }
    let x = use_of(&mut store, &mut trie, &core, "x");
    // SAFETY: `x` is the binding of `x`.
    unsafe {
        assert!(
            crate::identities::gate::name_has(&core, x, core.pub_)
                && !crate::identities::gate::name_has(&core, x, core.mut_)
        );
    }
}

#[test]
fn pub_gates_a_typed_declaration() {
    let (mut store, mut trie, core) = new_core();

    let decl = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("x := pub i32 5", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    // SAFETY: `decl` is the declare node just parsed.
    unsafe {
        assert_eq!(dyad::ty(decl), core.declare_);
    }
    let x = use_of(&mut store, &mut trie, &core, "x");
    // SAFETY: `x` is the binding of `x`.
    unsafe {
        assert!(crate::identities::gate::name_has(&core, x, core.pub_));
    }
}

#[test]
fn pub_gates_a_fn_declaration() {
    let (mut store, mut trie, core) = new_core();

    let decl = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "double := pub fn (x := i32) -> i32 ( x + x )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    // SAFETY: `decl` is the declare node just parsed; its binding is the fn.
    unsafe {
        assert_eq!(dyad::ty(decl), core.declare_);
        let f = declare::declared_of(decl);
        assert_eq!(mint::origin(dyad::ty(f)), core.fn_type);
    }
    let double = use_of(&mut store, &mut trie, &core, "double");
    // SAFETY: `double` is the binding of `double`.
    unsafe {
        assert!(crate::identities::gate::name_has(&core, double, core.pub_));
    }
}

#[test]
fn a_members_gates_are_one_gate_node_in_its_type_however_they_are_written() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new(
        "t := type (y := static i32 3, z := static mut i32 4, a := static pub mut i32 5, \
         b := pub static mut i32 6, v := pub mut i32, w := mut pub i32, u := i32)",
        &mut store,
        &mut trie,
        &core,
        s,
    );
    let decl = p.parse_expression().unwrap();
    // SAFETY: the type and the bindings of its members were just parsed.
    unsafe {
        let t = declare::declared_of(decl);
        let mut body = ScopeStack::new();
        body.push(crate::identities::meta::body_of(t));
        let y = body.resolve(&trie, "y").unwrap().binding;
        let z = body.resolve(&trie, "z").unwrap().binding;
        assert!(
            crate::identities::gate::name_has(&core, y, core.static_)
                && !crate::identities::gate::name_has(&core, y, core.mut_)
        );
        use crate::identities::gate::{is_node, name_has, set_of, under, word_of_name};
        assert!(name_has(&core, z, core.static_) && name_has(&core, z, core.mut_));
        assert_eq!(set_of(word_of_name(&core, z)).len(), 2);
        // The record's own word is the gate node, and a read of it gives the type under it.
        assert!(is_node(Binding::gated(z)));
        assert_eq!(Binding::read(z).dyad, core.i32_);
        assert_eq!(under(Binding::gated(z)), core.i32_);
        // One set of gate words is one gate mint, and one gate node over one type.
        let [a, b] = ["a", "b"].map(|name| body.resolve(&trie, name).unwrap().binding);
        let mut fields = ScopeStack::new();
        fields.push(crate::identities::meta::record_scope_of(t));
        let [v, w, u] = ["v", "w", "u"].map(|name| fields.resolve(&trie, name).unwrap().binding);
        assert_eq!(Binding::gated(a), Binding::gated(b));
        assert_ne!(Binding::gated(a), Binding::gated(z));
        // Fields lie at their own bytes, so only their words are one set.
        assert_eq!(set_of(word_of_name(&core, v)), set_of(word_of_name(&core, w)));
        assert_eq!(dyad::ty(Binding::gated(a)), dyad::ty(Binding::gated(b)));
        // A field with no attribute word written holds the `offset` its holder gave it alone.
        assert_eq!(set_of(word_of_name(&core, u)), [core.offset]);
        // Gating a gated type gives the node of the joined set over the type under it.
        use crate::identities::gate::{gated, of_words, over};
        let mut_ = of_words(&mut store, &core, &[core.mut_]).expect("minted");
        let mut_i32 = over(&mut store, &core, mut_, core.i32_).expect("minted");
        let again = gated(&mut store, &core, mut_, mut_i32).expect("minted");
        assert_eq!(again, mut_i32);
        let pub_ = of_words(&mut store, &core, &[core.pub_]).expect("minted");
        let both = gated(&mut store, &core, pub_, mut_i32).expect("minted");
        assert_eq!(under(both), core.i32_);
        assert_eq!(set_of(both).len(), 2);
    }
    assert_eq!(parse_err("f := fn (x := static i32) -> i32 ( x )"), ParseError::StaticMisplaced);
}

#[test]
fn a_static_name_at_top_level_is_one_place_for_the_run() {
    assert_eq!(run_script("n := static mut i32 0,\nn = n + 1,\nn = n + 1,\nn"), 2);
    assert_eq!(run_script("m := static mut hashmap i32 -> i32,\nm.set(2, 4),\nm[2]"), 4);
    // In a loop the line names one place across the passes, made once.
    assert_eq!(
        run_script(
            "t := mut i32 0,\nfor i in 0..5 ( k := static mut i32 0, k = k + 1, t = k ),\nt"
        ),
        5
    );
    assert_eq!(
        run_script(
            "j := mut i32 0, t := mut i32 0,\n\
             while j < 4 ( k := static mut i32 0, k = k + 1, t = k, j = j + 1 ),\nt"
        ),
        4
    );
    // An unmarked name in the same loop is made again on every pass.
    assert_eq!(
        run_script(
            "t := mut i32 0,\n\
             for i in 0..3 ( k := static mut i32 0, x := mut i32 0, k = k + 1, x = x + 1, t = t + k * 10 + x ),\nt"
        ),
        63
    );
    // Its value is made at the definition, so it reads names made before it.
    assert_eq!(
        run_script(
            "a := i32 7,\nt := mut i32 0,\nfor i in 0..3 ( k := static (a + 1), t = t + k ),\nt"
        ),
        24
    );
    assert_eq!(script_parse_err("for i in 0..3 ( k := static i, k )"), ParseError::OnceReadsUnmade);
    assert_eq!(
        script_parse_err("for i in 0..3 ( x := i32 1, k := static x, k )"),
        ParseError::OnceReadsUnmade
    );
    assert_eq!(
        script_parse_err("c := mut i32 1,\nif c == 1 ( x := i32 5, k := static x, k )"),
        ParseError::OnceReadsUnmade
    );
}

#[test]
fn a_static_name_in_a_function_is_one_place_across_its_calls() {
    let counter = "f := fn () -> i32 ( n := static mut i32 0, n = n + 1, n ),\n";
    assert_eq!(run_script(&format!("{counter}f().free(), f().free(), f()")), 3);
    assert_eq!(run_script(&format!("{counter}f.compile(), f().free(), f().free(), f()")), 3);
    // Each function owns its own place, whatever the name.
    assert_eq!(
        run_script(
            "f := fn () -> i32 ( n := static mut i32 0, n = n + 1, n ),\n\
             g := fn () -> i32 ( n := static mut i32 100, n = n + 1, n ),\n\
             f().free(), g().free(), f().free(), g() + f()"
        ),
        105
    );
    // A loop body inside the function names the function's place too.
    assert_eq!(
        run_script(
            "f := fn () -> i32 ( t := mut i32 0, for i in 0..3 ( n := static mut i32 0, n = n + 1, t = n ), t ),\n\
             f().free(), f()"
        ),
        6
    );
    // Without `mut` the name is not written, but a map behind it is.
    assert_eq!(
        run_script(
            "f := fn (k := i32, put := i32) -> i32 ( m := static mut hashmap i32 -> i32, if put == 1 ( m.set(k, k * k) ), m[k] ),\n\
             f(3, 1).free(), f(4, 1).free(), f(3, 0)"
        ),
        9
    );
    assert!(matches!(
        script_parse_err("f := fn () -> i32 ( n := static i32 0, n = 1, n )"),
        ParseError::NotMutable(_)
    ));
    assert_eq!(
        script_parse_err("f := fn (k := i32) -> i32 ( n := static k, n )"),
        ParseError::OnceReadsUnmade
    );
    assert_eq!(
        script_parse_err("f := fn () -> i32 ( x := i32 1, n := static x, n )"),
        ParseError::OnceReadsUnmade
    );
}

#[test]
fn a_name_is_written_only_if_declared_mut() {
    assert_eq!(run_script("x := mut i32 5,\nx = 6,\nx"), 6);
    assert_eq!(run_script("x := pub mut i32 5,\nx = 6,\nx"), 6);
    assert_eq!(
        parse_err_after(&["x := i32 5"], "x = 6"),
        ParseError::NotMutable(Box::new("x".into()))
    );
    assert_eq!(
        parse_err_after(&["x := i32"], "x = 6"),
        ParseError::NotMutable(Box::new("x".into()))
    );
    // The gates are met where `=` reads its place, before its right side is read.
    assert_eq!(
        parse_err_after(&["x := i32 5"], "x = nope"),
        ParseError::NotMutable(Box::new("x".into()))
    );
    // `immut` is no word, so the name it stands before is one nobody declared.
    assert_eq!(
        parse_err("immut x := i32 5"),
        ParseError::Resolve(crate::parse::ResolveError::Unknown("immut".into()))
    );
    // A gate word gates the value to its right, named or not.
    assert_eq!(run_script("mut 5"), 5);
    assert_eq!(run_script("f := fn (a := mut i32) -> i32 ( a = a + 1, a ),\nf(4)"), 5);
    assert_eq!(
        parse_err("f := fn (a := i32) -> i32 ( a = a + 1, a )"),
        ParseError::NotMutable(Box::new("a".into()))
    );
}

/// A type on a path is a namespace, so the gates of the field alone decide a write into it,
/// however the type is reached; over a value of a record the value's own gates still count
/// (›An access along a path needs every gate on the path to grant it‹ [[R122]]).
#[test]
fn a_write_into_a_field_of_type_needs_mut_on_that_field_alone() {
    let not_mut = |field: &str| ParseError::NotMutable(Box::new(field.into()));
    let writes = [("size_bytes", "8"), ("align_bytes", "8"), ("origin", "i64"), ("body", "?")];
    for (field, value) in writes {
        for (reach, before) in [
            ("i32", ""),
            ("i32.add", ""),
            ("t", "t := mut type i32, "),
            ("p.s", "p := type ( n := i32, s := static pub type i64 ), "),
            ("p.s", "p := type ( n := i32, s := static mut pub type i64 ), "),
        ] {
            let src = format!("{before}{reach}.{field} = {value}");
            assert_eq!(script_parse_err(&src), not_mut(field), "{src}");
        }
        let src = format!("w := fn (t := type) -> void ( t.{field} = {value} ), w(i32), 1");
        let refused = run_in_pass_result(&src).unwrap_err();
        assert!(format!("{refused:?}").contains(&format!("`{field}` is not `mut`")), "{refused:?}");
    }

    let one = "f := fn (a := i32) -> i32 ( a + 1 ), ";
    for (write, read) in [
        ("i32.add.translations.set(cr, f)", "i32.add"),
        ("i32.translations.set(cr, i32), i32.translations.set(cr, f)", "i32"),
        ("t := type i32, t.add.translations.set(cr, f)", "i32.add"),
        ("w := fn (t := type) -> void ( t.translations.set(cr, f) ), w(i64), w(i32)", "i64"),
        ("w := fn (t := type) -> void ( t.add.translations.set(cr, f) ), w(i32)", "i32.add"),
        ("p := type ( s := static pub type i64 ), p.s.translations.set(cr, f)", "i64"),
        ("p := type ( n := i32 ), p.translations.set(cr, f)", "p"),
    ] {
        let src = format!("{one}{write}, g := ({read}.translations)[cr], g(4)");
        assert_eq!(run_in_pass(&src), 5, "{src}");
    }
    assert_eq!(run_in_pass("if (i32.translations)[cr] == ? ( 1 ) else ( 2 )"), 1, "none added");

    let record = "ct := type ( m := pub mut hashmap i32 -> i32, n := pub mut i32 ), \
                  h := type ( c := static pub ct ), ";
    for (write, name) in [("h.c.m.set(1, 2)", "c"), ("h.c.n = 5", "c"), ("x := ct, x.n = 5", "x")] {
        let src = format!("{record}{write}");
        assert_eq!(script_parse_err(&src), not_mut(name), "{src}");
    }
}

#[test]
fn a_gate_word_reads_the_nearest_value_to_its_right() {
    // ›A gate word reads the nearest value to its right and gives it with its type gated‹ [[R102]]
    assert_eq!(run_script("pub 5"), 5);
    assert_eq!(run_script("x := mut i32 5,\nx = 6,\nx"), 6);
    assert_eq!(run_script("x := pub mut i32 5,\nx = 6,\nx"), 6);
    assert_eq!(run_script("a := i32 1,\nb := i32 2,\nx := mut (a + b),\nx = x + 1,\nx"), 4);
    assert_eq!(run_script("a := i32 1,\nb := i32 2,\nx := mut a + b,\nx"), 3);
    assert_eq!(
        script_parse_err("a := i32 1,\nb := i32 2,\nx := mut a + b,\nx = x + 1,\nx"),
        ParseError::NotMutable(Box::new("x".to_string()))
    );
    assert_eq!(run_script("x := mut i32,\nx = 4,\nx"), 4);
    assert_eq!(run_script("x := mut i32,\nx = 4,\nx"), 4);
    assert_eq!(run_script("f := fn (a := mut i32) -> i32 ( a = a + 1, a ),\nf(4)"), 5);
    // With nothing to its right the gate word stands as its own value, a type no place is
    // declared of yet.
    assert_eq!(parse_err("x := mut"), ParseError::NonNumericDeclaredType);
    assert_eq!(parse_err("mut x := i32 5"), ParseError::GateNeedsValue);
    assert_eq!(parse_err("x := mut (y := i32 1)"), ParseError::GateNeedsValue);
    assert_eq!(parse_err("mut print «a»"), ParseError::StatementAsValue);
    assert_eq!(parse_err("x := pub (y := i32 1, print «a»)"), ParseError::StatementAsValue);
    assert_eq!(parse_err("f := fn (a := pub i32) -> i32 ( a )"), ParseError::PubParameter);
    assert_eq!(parse_err("f := fn (a := static i32) -> i32 ( a )"), ParseError::StaticMisplaced);
    // A copy takes no gate: the name's gates are those written in its own declaration.
    assert_eq!(
        parse_err_after(&["x := mut i32 5", "y := x"], "y = 2"),
        ParseError::NotMutable(Box::new("y".into()))
    );
    assert_eq!(run_script("x := i32 5,\ny := mut x,\ny = 2,\nx + y"), 7);
}

/// A copy keeps of a value's attributes those whose own type says a copy keeps them, `own` alone
/// among the seed's, and drops the rest, wherever a copy is made: a name read, a path that reached
/// a field, a call, and a copy a word marks, on both tiers (›A type's attributes are one relation
/// node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]). A core whose `pub` says a
/// copy keeps it shows that the type decides, and that a kept attribute written again over the
/// copy adds nothing, the attributes being a set.
#[test]
fn a_copy_keeps_the_attributes_whose_own_type_says_so() {
    let (_store, _trie, core) = new_core();
    // SAFETY: each is an attribute word's identity from this core's store.
    unsafe {
        assert!(meta::copy_keeps(core.own_));
        for word in [core.pub_, core.mut_, core.static_, core.lossy, core.offset] {
            assert!(!meta::copy_keeps(word));
        }
    }
    // SAFETY: `pub` is an attribute word's identity, carrying its record.
    let keeps_pub: fn(&Core) = |core| unsafe { meta::mark_copy_keeps(core.pub_) };
    let tiers = |defs: &str, body: String| {
        let g = format!("{defs}g := fn () -> bool (\n{body}\n),\n");
        [format!("{defs}{body}"), format!("{g}g()"), format!("{g}g.compile(),\ng()")]
            .map(|s| &*s.leak())
    };
    let field = "pt := type ( a := pub mut i32, b := pub mut i32 ),\n";
    let copies = [
        ("", "x := pub mut i32 5,\ny := x", [0, 0], [1, 0]),
        (field, "v := pt (1, 5),\ny := v.b", [0, 0], [1, 0]),
        ("f := fn () -> pub mut i32 ( 5 ),\n", "y := f()", [0, 0], [1, 0]),
        ("", "x := pub i32 5,\ny := mut x", [0, 1], [1, 1]),
    ];
    for (defs, copy, dropped, kept) in copies {
        for (i, ask) in ["y is pub", "y is mut"].into_iter().enumerate() {
            let programs = tiers(defs, format!("{copy},\n{ask}"));
            assert_eq!(after_start(&programs), vec![Ok(dropped[i]); 3], "{copy}, {ask}");
            let changed = after_start_changed(Vec::new(), keeps_pub, &programs);
            assert_eq!(changed, Ok(vec![Ok(kept[i]); 3]), "{copy}, {ask}, `pub` kept");
        }
    }
    let again = ["x := pub i32 5,\ny := pub x,\ny"];
    assert_eq!(after_start(&again), vec![Ok(5)]);
    assert_eq!(after_start_changed(Vec::new(), keeps_pub, &again), Ok(vec![Ok(5)]));
}

/// A word the type holds already adds nothing, the attributes being a set (›A type's attributes
/// are one relation node, its type: `x := mut i32 5`; the binding holds none‹ [[R381]]); only two
/// bytes cannot be one.
#[test]
fn a_word_written_twice_is_written_once() {
    assert_eq!(run_script("x := pub pub 5,\nx"), 5);
    assert_eq!(run_script("x := mut mut i32 5,\nx = 6,\nx"), 6);
    assert_eq!(run_script("t := type mut i32,\nx := mut t 5,\nx = 7,\nx"), 7);
    assert_eq!(
        script_parse_err("pt := type ( a := offset 8 offset 16 i32 ),\n0"),
        ParseError::DoubleGate
    );
}

#[test]
fn redeclaration_in_the_same_scope_is_rejected() {
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("y := 1", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap();
    }
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new("y := 2", &mut store, &mut trie, &core, s);
    assert_eq!(
        p.parse_expression(),
        Err(crate::parse::ParseError::Resolve(crate::parse::ResolveError::Redeclared("y".into())))
    );
}

#[test]
fn interpreted_recursive_factorial() {
    let (mut store, mut trie, core) = new_core();

    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fact := fn (n := i32) -> i32 ( if (n < 1) (1) else (n * fact(n - 1)) )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap();
    }

    for (arg, expect) in [(0i64, 1i64), (1, 1), (5, 120)] {
        let call = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let src = format!("fact({arg})");
            let mut p = Parser::new(&src, &mut store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        let mut rt = Runtime::new(&core, &mut store);
        // SAFETY: `call` applies the bound `fact` to a literal.
        assert_eq!(unsafe { rt.run(call) }.unwrap(), expect, "fact({arg})");
    }
}

#[test]
fn compiled_recursive_factorial_matches_the_interpreter() {
    let (mut store, mut trie, core) = new_core();

    let fact = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fact := fn (n := i32) -> i32 ( if (n < 1) (1) else (n * fact(n - 1)) )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };
    // SAFETY: `fact` is the declare node just parsed.
    let fact = unsafe { declare::declared_of(fact) };

    let cases = [(0i64, 1i64), (1, 1), (5, 120), (7, 5040)];

    let mut rt = Runtime::new(&core, &mut store);
    for &(arg, expect) in &cases {
        let call = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let src = format!("fact({arg})");
            let mut p = Parser::new(&src, rt.store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        // SAFETY: `call` applies the bound `fact` to a literal.
        assert_eq!(unsafe { rt.run(call) }.unwrap(), expect, "interpreter fact({arg})");
    }

    // SAFETY: `fact` is the fn node just built and outlives every call.
    unsafe { compile_fn(&mut rt, &core.lower, fact) }.unwrap();
    // SAFETY: reading the installed bcode slot of the fn node.
    unsafe {
        let bcode = *(dyad::value(fact) as *const DyadPtr).add(FN_BCODE);
        assert!(!bcode.is_null(), "bcode installed");
    }

    for &(arg, expect) in &cases {
        let call = {
            let mut s = ScopeStack::new();
            s.push(core.root_scope);
            let src = format!("fact({arg})");
            let mut p = Parser::new(&src, rt.store, &mut trie, &core, s);
            p.parse_expression().unwrap()
        };
        // SAFETY: `_compiled` is alive; `call` applies the compiled `fact`.
        assert_eq!(unsafe { rt.run(call) }.unwrap(), expect, "jit fact({arg})");
    }
}

/// Parse `defs`, take the last as the recursive fn `name`, and assert every
/// case interpreted, then compiled. A local shared across activations would
/// make a write, recurse, read case disagree.
///
/// # Safety
/// `defs` must be valid definitions and `name` the last one's function.
unsafe fn assert_recursion_both_tiers(defs: &[&str], name: &str, cases: &[(i64, i64)]) {
    let (mut store, mut trie, core) = new_core();

    let mut last = std::ptr::null_mut();
    for def in defs {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(def, &mut store, &mut trie, &core, s);
        last = p.parse_expression().unwrap();
    }
    let f = declare::declared_of(last);

    let parse_call = |store: &mut Store, trie: &mut RegexTrie, arg: i64| {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let src = format!("{name}({arg})");
        let mut p = Parser::new(&src, store, trie, &core, s);
        p.parse_expression().unwrap()
    };

    let mut rt = Runtime::new(&core, &mut store);
    for &(arg, expect) in cases {
        let call = parse_call(rt.store, &mut trie, arg);
        assert_eq!(rt.run(call).unwrap(), expect, "interpreter {name}({arg})");
    }

    compile_fn(&mut rt, &core.lower, f).unwrap();
    for &(arg, expect) in cases {
        let call = parse_call(rt.store, &mut trie, arg);
        assert_eq!(rt.run(call).unwrap(), expect, "jit {name}({arg})");
    }
}

#[test]
fn recursion_with_a_local_is_per_activation_both_tiers() {
    // If `x` shared one blob across activations the inner calls would leave it 0.
    // SAFETY: a self-contained recursive definition and literal calls.
    unsafe {
        assert_recursion_both_tiers(
            &["f := fn (n := i32) -> i32 ( x := n, if (n < 1) (0) else (f(n - 1).free(), x) )"],
            "f",
            &[(0, 0), (1, 1), (3, 3), (5, 5)],
        );
    }
}

#[test]
fn recursion_takes_the_address_of_a_per_activation_local_both_tiers() {
    // A baked, shared address would read the innermost frame: 0.
    // SAFETY: as above; `&x`/`p@` over a per-call local.
    unsafe {
        assert_recursion_both_tiers(
            &["g := fn (n := i32) -> i32 ( x := n, p := &x, if (n < 1) (0) else (g(n - 1).free(), p@) )"],
            "g",
            &[(0, 0), (1, 1), (4, 4)],
        );
    }
}

#[test]
fn recursion_with_a_record_local_is_per_activation_both_tiers() {
    // SAFETY: `point` is defined first, then the recursive `h` uses it.
    unsafe {
        assert_recursion_both_tiers(
            &[
                "point := type ( x := pub i32, y := i32 )",
                "h := fn (n := i32) -> i32 ( pt := point(n, 0), if (n < 1) (0) else (h(n - 1).free(), pt.x) )",
            ],
            "h",
            &[(0, 0), (2, 2), (5, 5)],
        );
    }
}

#[test]
fn recursion_with_a_local_accumulator_both_tiers() {
    // SAFETY: a self-contained recursive definition and literal calls.
    unsafe {
        assert_recursion_both_tiers(
            &["fact := fn (n := i32) -> i32 ( acc := mut i32 1, if (n < 1) (acc) else (acc = n * fact(n - 1), acc) )"],
            "fact",
            &[(0, 1), (1, 1), (5, 120), (7, 5040)],
        );
    }
}

#[test]
fn recursion_with_a_typed_declaration_local_both_tiers() {
    // SAFETY: a self-contained recursive definition and literal calls.
    unsafe {
        assert_recursion_both_tiers(
            &["f := fn (n := i32) -> i32 ( a := mut i32, a = n, if (n < 1) (a) else (f(n - 1).free(), a) )"],
            "f",
            &[(0, 0), (1, 1), (5, 5)],
        );
    }
}

#[test]
fn a_nested_function_cannot_capture_an_outer_local() {
    assert_eq!(
        parse_err("outer := fn (a := i32) -> i32 ( x := a, inner := fn () -> i32 ( x ), inner() )"),
        ParseError::CapturedLocal,
    );
    assert_eq!(
        parse_err(
            "outer := fn (a := i32) -> i32 ( x := a, in2 := fn () -> i32 ( p := &x, p@ ), in2() )"
        ),
        ParseError::CapturedLocal,
    );
}

#[test]
fn a_nested_function_with_its_own_locals_runs() {
    // `inner(a)` passes the outer parameter by value, not a capture.
    let (mut store, mut trie, core) = new_core();
    {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "outer := fn (a := i32) -> i32 ( inner := fn (b := i32) -> i32 ( y := b, y + b ), inner(a) + 1 )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap();
    }
    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new("outer(5)", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call` applies the bound `outer` to a literal.
    assert_eq!(unsafe { rt.run(call) }.unwrap(), 11, "outer(5)");
}

#[test]
fn a_nested_function_cannot_capture_an_outer_parameter() {
    assert_eq!(
        parse_err("outer := fn (a := i32) -> i32 ( inner := fn () -> i32 ( a ), inner() )"),
        ParseError::CapturedLocal,
    );
    assert_eq!(
        parse_err("outer := fn (a := i32) -> i32 ( in2 := fn () -> i32 ( p := &a, p@ ), in2() )"),
        ParseError::CapturedLocal,
    );
}

/// Parse `defs` in order, then the error `src` fails with.
fn parse_err_after(defs: &[&str], src: &str) -> ParseError {
    let (mut store, mut trie, core) = new_core();
    for def in defs {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(def, &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap();
    }
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
    p.parse_expression().unwrap_err()
}

#[test]
fn assignment_converts_only_into_a_type_that_holds_the_value() {
    let defs = &["a := mut i64 1", "b := mut i32 2"];
    assert_eq!(parse_err_after(defs, "b = a"), ParseError::NumberMayLose);
    assert_eq!(run_script("a := mut i64 1, b := mut i32 -2, a = b, a"), -2);
}

#[test]
fn assignment_rejects_pointer_type_mismatches() {
    let defs = &["x := mut i32 7", "y := f64 2.5", "p := mut &x", "b := mut i32 2"];
    assert_eq!(parse_err_after(defs, "p = &y"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "p = b"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "b = p"), ParseError::TypeMismatch);
    assert_eq!(parse_err_after(defs, "p@ = y"), ParseError::NumberMayLose);
}

/// ›A pointer points at a gated type: `&a` of a `mut i32` is `@ mut i32`, and `mut` before a
/// pointer gates the pointer itself‹ [[R382]]: a pointer drops a gate of what it points at as it
/// lands, never gains one, and below that a gate is part of the pointer's type.
#[test]
fn a_pointer_lands_where_it_drops_a_gate_and_never_where_it_gains_one() {
    let defs = &[
        "a := mut i32 5",
        "b := i32 6",
        "pa := mut &a",
        "read := fn (p := @i32) -> i32 ( p@ )",
        "write := fn (p := @ mut i32) -> i32 ( p@ = 9, p@ )",
        "deep := fn (pp := @ mut @i32) -> i32 ( 1 )",
        "top := fn (pp := @ @ mut i32) -> i32 ( pp@@ = 7, 1 )",
    ];
    assert_eq!(parse_err_after(defs, "write(&b)"), ParseError::TypeMismatch);
    // Through a `@ mut @i32` made of `&pa`, an `@i32` could be stored where `pa`'s `@ mut i32`
    // is read and written through.
    assert_eq!(parse_err_after(defs, "deep(&pa)"), ParseError::TypeMismatch);
    let all = defs.join(", ");
    for compile in ["", "read.compile(), write.compile(), top.compile(), "] {
        let src = format!("{all}, {compile}read(&a) * 100 + write(&a) * 10 + top(&pa) + a");
        assert_eq!(run_script(&src), 5 * 100 + 9 * 10 + 1 + 7, "{src}");
    }
}

/// ›A pointer points at a gated type: `&a` of a `mut i32` is `@ mut i32`, and `mut` before a
/// pointer gates the pointer itself‹ [[R382]]: «A read-only pointer to a writable value is a
/// conversion of the pointer's type, `s := @i32 &a`»; a conversion gains no gate, and `==` tells
/// `@ mut i32` from `@i32`, while `:type` sees through the marks under the pointer (›`.` reads
/// the fields a value's type declares and `:type` its type, each with every mark seen through;
/// `.:` follows the graph one stored field at a time‹ [[R279]]).
#[test]
fn a_written_pointer_conversion_drops_a_gate_and_never_gains_one() {
    let a = "a := mut i32 5, ";
    assert_eq!(run_script(&format!("{a}s := @i32 &a, a = 7, s@")), 7);
    assert_eq!(run_script(&format!("{a}s := @i32 (&a), s@")), 5);
    assert_eq!(run_script(&format!("{a}p := &a, s := @i32 p, s@")), 5);
    assert_eq!(run_script(&format!("{a}s := mut @i32, s = @i32 &a, s@")), 5);
    assert_eq!(run_script(&format!("{a}s := @ mut i32 &a, s@ = 9, a")), 9);
    let typed = "s := @i32 &a, if (s:type == @i32) (1) else (0)";
    assert_eq!(run_script(&format!("{a}{typed}")), 1);
    let inner = "a := mut i32 5, s := @i32 &a, a = 8, s@";
    assert_eq!(run_script(&format!("f := fn () -> i32 ( {inner} ), f.compile(), f()")), 8);
    assert_eq!(
        script_parse_err(&format!("{a}s := @i32 &a, s@ = 6")),
        ParseError::PointeeNotMutable
    );
    assert_eq!(script_parse_err("b := i32 5, p := @ mut i32 &b"), ParseError::TypeMismatch);
    assert_eq!(script_parse_err("x := f64 2.5, p := @i32 &x"), ParseError::TypeMismatch);
    let q = "q := mut &a, if ";
    assert_eq!(run_script(&format!("{a}{q}(q:type == (@ mut i32)) (1) else (0)")), 0);
    assert_eq!(run_script(&format!("{a}{q}(q:type == (@i32)) (1) else (0)")), 1);
    assert_eq!(run_script("if ((@ mut i32) == (@i32)) (1) else (0)"), 0);
}

#[test]
fn assignment_accepts_a_matching_pointer_and_rewires() {
    let (mut store, mut trie, core) = new_core();
    let mut rt = Runtime::new(&core, &mut store);
    let mut result = 0;
    for line in ["x := i32 7", "y := i32 9", "p := mut &x", "p@", "p = &y", "p@"] {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(line, rt.store, &mut trie, &core, s);
        let node = p.parse_expression().unwrap();
        // SAFETY: `node` is the reduced dyad just parsed.
        result = unsafe { rt.run(node) }.unwrap();
    }
    assert_eq!(result, 9, "p@ after p = &y");
}

#[test]
fn compiled_function_calls_another_compiled_function() {
    let (mut store, mut trie, core) = new_core();

    let add = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(
            "fn (x := i32, y := i32) -> i32 ( x + y )",
            &mut store,
            &mut trie,
            &core,
            s,
        );
        p.parse_expression().unwrap()
    };

    let outer = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "add", test_binding(&mut store, core.binding_, add)) }
            .unwrap();
        let mut p = Parser::new("fn () -> i32 ( add(40, 2) )", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(outer);

    // Compile `add` first so `outer`'s call has a machine address to bake.
    // SAFETY: `add` is the fn node just built and outlives every call.
    unsafe { compile_fn(&mut Runtime::new(&core, &mut store), &core.lower, add) }.unwrap();

    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`outer`/`add` are valid nodes; `_compiled_add` is alive.
    let interp = unsafe { rt.run(call) }.unwrap();

    // SAFETY: `outer` is the fn node just built; both compiled artifacts are alive.
    unsafe { compile_fn(&mut rt, &core.lower, outer) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();

    assert_eq!(interp, 42);
    assert_eq!(jit, interp);
}

/// Declare `fn_src` as `f`, parse `call_src`, and diff the interpreter against the JIT; both must equal `expect`.
fn diff_typed_call(fn_src: &str, call_src: &str, expect: i64) {
    let (mut store, mut trie, core) = new_core();
    let func = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(fn_src, &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let call = {
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        unsafe { s.declare(&mut trie, "f", test_binding(&mut store, core.binding_, func)) }
            .unwrap();
        let mut p = Parser::new(call_src, &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func` are valid nodes just parsed.
    let interp = unsafe { rt.run(call) }.unwrap();
    // SAFETY: `func` is the fn node just built; the artifact outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    assert_eq!(interp, expect, "interpreter: {fn_src} / {call_src}");
    assert_eq!(jit, interp, "jit != interpreter: {fn_src} / {call_src}");
}

#[test]
fn integer_width_arithmetic_matches_between_tiers() {
    diff_typed_call(
        "fn (x := i64, y := i64) -> i64 ( x * y )",
        "f(100000, 100000)",
        10_000_000_000,
    );
    diff_typed_call("fn (x := i64, y := i64) -> i64 ( x + y )", "f(1000000, 2000000)", 3_000_000);
    diff_typed_call("fn (x := u8, y := u8) -> u8 ( x + y )", "f(200, 100)", 44);
    diff_typed_call("fn (x := i16, y := i16) -> i16 ( x - y )", "f(3, 10)", -7);
    diff_typed_call(
        "fn (x := u32, y := u32) -> u32 ( x + y )",
        "f(1000000000, 2000000000)",
        3_000_000_000,
    );
}

#[test]
fn signed_vs_unsigned_comparison_matches_between_tiers() {
    // 255 has no exact i8, so the i8 side takes it through `lossy`, which wraps it.
    diff_typed_call("fn (x := i8) -> i32 ( if (x < 1) (100) else (200) )", "f(i8 lossy 255)", 100);
    diff_typed_call("fn (x := u8) -> i32 ( if (x < 1) (100) else (200) )", "f(255)", 200);
}

/// What a place's binding says is asked at every read: two names over one offset read and write
/// the same bytes, and a name laid out anew, in a frame no call of its function holds, is the
/// checked error on both tiers (›A scope lays out its declarations; a use reaches the offset
/// through its binding‹ [[R294]]).
#[test]
fn a_place_is_where_its_binding_says_at_each_read() {
    use crate::run::RunError;
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, bytes) = place(&mut store, &core, core.i32_, &5i32.to_ne_bytes());
    let b = test_binding(&mut store, core.binding_, std::ptr::null_mut());
    // SAFETY: both bindings were just built into the store.
    unsafe {
        let over = Binding::read(a);
        Binding::lay_out(b, core.i32_, over.frame, over.offset);
        scopes.declare(&mut trie, "a", a).unwrap();
        scopes.declare(&mut trie, "b", b).unwrap();
    }
    let mut p = Parser::new("fn () -> i32 ( a = a + b, b )", &mut store, &mut trie, &core, scopes);
    let func = p.parse_expression().unwrap();
    let elsewhere = {
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new("fn (n := i32) -> i32 ( n )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: every node was built in `store`, which outlives the runs; `bytes` is four arena
    // bytes.
    unsafe {
        assert_eq!(rt.run(call), Ok(10));
        assert_eq!(*(bytes as *const i32), 10);
        // The frame of a function that is not the innermost call's, between two runs of one node.
        let over = Binding::read(a);
        Binding::lay_out(a, core.i32_, elsewhere, 0);
        assert_eq!(rt.run(call), Err(RunError::NoActivation));
        assert_eq!(
            compile_fn(&mut rt, &core.lower, func).err(),
            Some(crate::compile::CompileError::NoActivation)
        );
        Binding::lay_out(a, core.i32_, over.frame, over.offset);
        assert_eq!(rt.run(call), Ok(20));
        compile_fn(&mut rt, &core.lower, func).unwrap();
        assert_eq!(rt.run(call), Ok(40));
        assert_eq!(*(bytes as *const i32), 40);
    }
}

/// Diff a nullary fn between tiers, its body reading an enclosing variable `a` of
/// type `nt` initialised to the low bytes of `init`. Floats cannot ride the
/// argument path, so a float operand must be a stored variable.
fn diff_var_fn(nt: NumType, init: i64, fn_src: &str, expect: i64) {
    let (interp, jit) = var_fn_on_both_tiers(nt, init, fn_src);
    assert_eq!(interp, Ok(expect), "interpreter: {fn_src}");
    assert_eq!(jit, interp, "jit != interpreter: {fn_src}");
}

/// `fn_src` over a place `a` of type `nt` holding `init`, run interpreted, then compiled.
fn var_fn_on_both_tiers(
    nt: NumType,
    init: i64,
    fn_src: &str,
) -> (Result<i64, crate::run::RunError>, Result<i64, crate::run::RunError>) {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, _a_val) =
        place(&mut store, &core, core.numtypes[nt as usize], &init.to_ne_bytes()[..nt.bytes()]);
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();
    let func = {
        let mut p = Parser::new(fn_src, &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`a` are valid nodes just built in `store`.
    let interp = unsafe { rt.run(call) };
    // SAFETY: `func`/`a` live in `store`, which outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) };
    (interp, jit)
}

#[test]
fn f64_arithmetic_matches_between_tiers() {
    diff_var_fn(
        NumType::F64,
        2.5f64.to_bits() as i64,
        "fn () -> f64 ( a + 1.5 )",
        4.0f64.to_bits() as i64,
    );
    diff_var_fn(
        NumType::F64,
        2.5f64.to_bits() as i64,
        "fn () -> f64 ( a - 0.5 )",
        2.0f64.to_bits() as i64,
    );
}

#[test]
fn f32_arithmetic_matches_between_tiers() {
    // f32 bits ride the low 32 of the container, a different ABI path than f64.
    diff_var_fn(
        NumType::F32,
        i64::from(2.5f32.to_bits()),
        "fn () -> f32 ( a + 1.5 )",
        i64::from(4.0f32.to_bits()),
    );
}

#[test]
fn f64_comparison_matches_between_tiers() {
    diff_var_fn(
        NumType::F64,
        2.5f64.to_bits() as i64,
        "fn () -> i32 ( if (a < 3.0) (100) else (200) )",
        100,
    );
    diff_var_fn(
        NumType::F64,
        2.5f64.to_bits() as i64,
        "fn () -> i32 ( if (a < 2.0) (100) else (200) )",
        200,
    );
}

/// Parse `src` at expression scope and return the error it fails with.
fn parse_err(src: &str) -> ParseError {
    parses(src).unwrap_err()
}

fn parses(src: &str) -> Result<(), ParseError> {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
    p.parse_expression().map(|_| ())
}

#[test]
fn casts_between_integer_widths_match_between_tiers() {
    diff_typed_call("fn (x := i8) -> i32 ( i32(x) )", "f(i8 lossy 255)", -1);
    diff_typed_call("fn (x := i32) -> i8 ( i8 lossy (x) )", "f(300)", 44);
    diff_typed_call("fn (x := i8) -> u8 ( u8 lossy (x) )", "f(i8 lossy 255)", 255);
    diff_typed_call("fn (x := i32) -> i32 ( i32(x) )", "f(42)", 42);
    diff_var_fn(
        NumType::U32,
        3_000_000_000,
        "fn () -> i32 ( i32 lossy (a) )",
        3_000_000_000i64 - 4_294_967_296,
    );
    diff_var_fn(NumType::U64, 300, "fn () -> u8 ( u8 lossy (a) )", 44);
}

#[test]
fn casts_between_int_and_float_match_between_tiers() {
    diff_typed_call("fn (x := i32) -> f64 ( f64(x) )", "f(3)", 3.0f64.to_bits() as i64);
    let whole = "fn () -> i32 ( (i32 lossy (a)).value )";
    diff_var_fn(NumType::F64, 3.7f64.to_bits() as i64, whole, 3);
    diff_var_fn(NumType::F64, (-3.7f64).to_bits() as i64, whole, -3);
    diff_var_fn(
        NumType::F64,
        1.5f64.to_bits() as i64,
        "fn () -> f32 ( f32 lossy (a) )",
        i64::from(1.5f32.to_bits()),
    );
    diff_var_fn(
        NumType::F64,
        1e45f64.to_bits() as i64,
        "fn () -> f32 ( f32 lossy (a) )",
        i64::from(f32::INFINITY.to_bits()),
    );
}

#[test]
fn lossy_keeps_a_floats_whole_part_wrapped_exactly_on_both_tiers() {
    // Every value here has an exact whole part below 2^127, so `as i128` computes the
    // unwrapped integer independently of the seed.
    let two_63 = 9_223_372_036_854_775_808f64;
    let two_64 = 18_446_744_073_709_551_616f64;
    for f in [3000000000.0, 1e20, -1e20, 1e30, -1e30, two_63, -two_63, two_64 + 4096.0] {
        let whole = f as i128;
        for (ty, nt, expect) in [
            ("i32", NumType::I32, i64::from(whole as i32)),
            ("i64", NumType::I64, whole as i64),
            ("u64", NumType::U64, whole as u64 as i64),
        ] {
            let src = format!("fn () -> {ty} ( ({ty} lossy (a)).value )");
            let (interp, jit) = var_fn_on_both_tiers(NumType::F64, f.to_bits() as i64, &src);
            assert_eq!(interp, Ok(expect), "interpreter: {src} of {f:e} as {nt:?}");
            assert_eq!(jit, interp, "jit != interpreter: {src} of {f:e}");
        }
    }
    // Past 2^64 every f64 is a multiple of 2^64, so it wraps to zero.
    let wrapped = "fn () -> i64 ( (i64 lossy (a)).value )";
    diff_var_fn(NumType::F64, 1e300f64.to_bits() as i64, wrapped, 0);
}

/// ›A checked error is a fault: the task that hit it is cancelled‹ [[R141]]: the `T!` a float
/// converted into an integer type gives holds `err` where the float is no number or infinite.
#[test]
fn lossy_of_nan_or_an_infinity_into_an_integer_gives_err_on_both_tiers() {
    for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for ty in ["i32", "u8", "u64"] {
            diff_var_fn(
                NumType::F64,
                f.to_bits() as i64,
                &format!("fn () -> bool ( ({ty} lossy (a)) holds err )"),
                1,
            );
        }
    }
    let src = "fn () -> bool ( (i32 lossy (a)) holds err )";
    diff_var_fn(NumType::F32, i64::from(f32::NAN.to_bits()), src, 1);
    diff_var_fn(NumType::F64, 2.5f64.to_bits() as i64, src, 0);
}

#[test]
fn casts_fold_literal_operands() {
    diff_typed_call("fn () -> i32 ( i32(3) )", "f()", 3);
    diff_typed_call("fn () -> i32 ( i32 lossy (3.5) )", "f()", 3);
    diff_typed_call("fn () -> i32 ( i32 lossy -3.5 )", "f()", -3);
    diff_typed_call("fn () -> u8 ( u8 lossy 300 )", "f()", 44);
    diff_typed_call("fn () -> f64 ( f64(2) )", "f()", 2.0f64.to_bits() as i64);
    diff_typed_call("fn () -> f64 ( f64 1/2 )", "f()", 0.5f64.to_bits() as i64);
    diff_typed_call("fn () -> f64 ( f64 lossy 0.1 )", "f()", 0.1f64.to_bits() as i64);
    diff_typed_call("fn () -> f32 ( f32 lossy 0.1 )", "f()", i64::from(0.1f32.to_bits()));
}

#[test]
fn lossy_rounds_a_fraction_once_to_the_nearest_float_on_both_tiers() {
    let up = i64::from((1.0 + f32::EPSILON).to_bits());
    let near = 12009599006321324.0f64;
    for (body, expect) in [
        ("f32 lossy (1152921573326323713/1152921504606846976)", up),
        ("f32 lossy (1152921710765277183/1152921504606846976)", up),
        (
            "f32 lossy (-1152921573326323713/1152921504606846976)",
            i64::from((-1.0 - f32::EPSILON).to_bits()),
        ),
        ("f32 lossy (16777217/16777216)", i64::from(1.0f32.to_bits())),
        ("f64 lossy (36028797018963970/3)", near.to_bits() as i64),
        ("f64 lossy (-36028797018963970/3)", (-near).to_bits() as i64),
    ] {
        let ty = &body[..3];
        diff_typed_call(&format!("fn () -> {ty} ( {body} )"), "f()", expect);
    }
    let x = "x := rational_number 1152921573326323713/1152921504606846976, f32 lossy (x)";
    assert_eq!(run_script(x), up, "{x}");
}

#[test]
fn a_written_conversion_is_checked_as_an_unwritten_one() {
    for src in ["i32 (i64 4)", "i32 (f64 2.5)", "f32 (i32 1)", "i64 (f64 2.0)"] {
        assert_eq!(parse_err(src), ParseError::NumberMayLose, "{src}");
    }
    assert_eq!(parse_err("i32 (true)"), ParseError::TypeMismatch);
    for src in ["i32 (2.5)", "f64 0.1", "f64 (1/3)", "f32 16777217", "u8 (300)"] {
        assert_eq!(parse_err(src), ParseError::UncomputableLiteral, "{src}");
    }
    diff_nullary_fn("fn () -> i64 ( i64 (i32 3) )", 3);
    diff_nullary_fn("fn () -> f64 ( f64 16777217 )", 16777217.0f64.to_bits() as i64);
    diff_typed_call("fn (c := bool) -> i64 ( i64 (if c (i32 1) else (i64 2)) )", "f(true)", 1);
}

/// `lossy` is a gate word (›Gates are type nodes: `x := mut i32 5`; the record holds no gates‹
/// [[R381]]): written twice it gates a value once, it stands as its own value with nothing to its
/// right, and it lets a number type convert only a number with loss; a copy takes no gate.
#[test]
fn lossy_gates_a_value_once_and_converts_only_numbers() {
    assert_eq!(run_script("x := i32 lossy lossy (f64 2.5) catch 0,\nx"), 2);
    assert_eq!(script_parse_err("x := i32 lossy, 0"), ParseError::TypeMismatch);
    assert_eq!(parse_err("i32 lossy (true)"), ParseError::TypeMismatch);
    // `lossy`'s bracket is a value it builds, a block, never a conversion's argument list.
    assert_eq!(script_parse_err("i32 lossy (1, 2)"), ParseError::LineAfterValue);
    assert_eq!(script_parse_err("x := lossy (1, 2), 0"), ParseError::LineAfterValue);
    let copied = "y := lossy (f64 2.5), z := y, i32 z";
    assert_eq!(script_parse_err(copied), ParseError::NumberMayLose);
}

#[test]
fn number_types_take_the_value_to_their_right_rightmost_first_on_both_tiers() {
    for (src, want) in [
        ("fn () -> i64 ( i64 i32 5 )", 5),
        ("fn () -> i64 ( i64 i32 -5 )", -5),
        ("fn () -> i32 ( (i32 lossy f64 2.5).value )", 2),
        ("fn () -> i32 ( i32 lossy i64 5000000000 )", 705032704),
    ] {
        diff_nullary_fn(src, want);
    }
    diff_nullary_fn("fn () -> f64 ( f64 i32 5 )", 5.0f64.to_bits() as i64);
    diff_typed_call("fn (x := f64) -> i32 ( (i32 lossy f64 lossy (x)).value )", "f(2.5)", 2);
    diff_typed_call("fn (m := f64) -> i32 ( (i32 lossy (-m)).value )", "f(2.5)", -2);
    assert_eq!(run_script("i32 lossy rational_number 5"), 5);
    assert_eq!(run_script("i32 lossy rational_number rational_number 5"), 5);
    for src in ["i32 i64 5", "i32 f64 2.5", "f64 rational_number 5"] {
        assert_eq!(script_parse_err(src), ParseError::NumberMayLose, "{src}");
    }
}

#[test]
fn a_lossy_value_converts_where_a_comparison_or_an_operation_reads_it() {
    for (src, want) in [
        ("x := f64 2.5, if i32 2 == try i32 lossy (x) (1) else (0)", 1),
        ("x := f64 2.5, if i32 2 == try i32 lossy x (1) else (0)", 1),
        ("x := f64 2.5, if (try i32 lossy (x)) == i32 2 (1) else (0)", 1),
        ("x := f64 2.5, y := try i32 lossy (x) == i32 2, if y (1) else (0)", 1),
        ("x := mut f64 0.5, n := mut i32 0, while i32 3 > try i32 lossy (x) (x = x + 1, n = n + 1), n", 3),
        ("x := f64 2.5, i32 1 + try i32 lossy x", 3),
        ("x := f64 2.5, y := try i32 lossy x, y", 2),
        ("m := i64 4294967298, if i32 2 == i32 lossy m (1) else (0)", 1),
    ] {
        assert_eq!(run_script(src), want, "{src}");
    }
    diff_typed_call(
        "fn (x := f64) -> i32! ( if i32 2 == try i32 lossy (x) (1) else (0) )",
        "f(2.5).value",
        1,
    );
}

#[test]
fn a_number_type_takes_the_name_to_its_right() {
    diff_typed_call("fn (n := i32) -> i64 ( i64 n )", "f(4)", 4);
    diff_typed_call("fn (n := i32) -> i32 ( i32 n )", "f(-4)", -4);
    diff_typed_call("fn (n := i32) -> f64 ( f64 n )", "f(4)", 4.0f64.to_bits() as i64);
    diff_typed_call("fn (n := i32) -> i64 ( i64 n + i64 1 )", "f(4)", 5);
    diff_typed_call("fn (n := f64) -> i32 ( (i32 lossy n).value )", "f(2.5)", 2);
    assert_eq!(run_script("m := i32 3, x := try alloc 1 of i32 m, x@"), 3);
    assert_eq!(run_script("m := i32 3, y := mut i32 0, y = i32 m, y"), 3);
    assert_eq!(run_script("r := 3, i32 r"), 3);
    assert_eq!(run_script("r := rational_number 1/3, i32 lossy r"), 0);
    for src in ["m := i64 3, i32 m", "m := f64 3, i32 m", "r := rational_number 6, i32 r"] {
        assert_eq!(script_parse_err(src), ParseError::NumberMayLose, "{src}");
    }
    for src in ["m := i32 3, rational_number m", "m := i32 3, i32 true", "i32 «5»"] {
        assert_eq!(script_parse_err(src), ParseError::TypeMismatch, "{src}");
    }
}

#[test]
fn a_type_takes_the_value_built_at_discovery_before_it() {
    let pt = "pt := type (a := pub i32, b := i32), p := pt(7, 8)";
    for (src, want) in [
        (format!("{pt}, i32 p.a"), 7),
        (format!("{pt}, i32 lossy p.a"), 7),
        (format!("{pt}, i32 (p.a)"), 7),
        ("m := i32 3, q := &m, i32 q@".to_string(), 3),
        ("g := fn (a := i32) -> i32 ( a + 1 ), i32 g(3)".to_string(), 4),
        ("c := true, i64 (if c (i32 1) else (i64 2))".to_string(), 1),
    ] {
        assert_eq!(run_script(&src), want, "{src}");
    }
    assert_eq!(script_parse_err("x := i32 5, i32 (x):type"), ParseError::TypeMismatch);
}

#[test]
fn a_lossy_conversion_reads_its_bracket_as_a_written_one_does() {
    assert_eq!(run_script("x := i64 5, x == i64 (i32 5 or i32 6)"), 1);
    assert_eq!(run_script("x := i64 6, x == i64 lossy (i32 5 or i32 6)"), 1);
    assert_eq!(run_script("x := i32 7, x == i32 lossy (i64 4294967301 or i64 4294967302)"), 0);
}

#[test]
fn malformed_casts_are_rejected() {
    assert_eq!(parse_err("i32()"), ParseError::BadCast);
    assert_eq!(parse_err("i32(1, 2)"), ParseError::BadCast);
    assert_eq!(parse_err("i32(type ())"), ParseError::TypeMismatch);
}

#[test]
fn void_function_yields_unit_both_tiers() {
    diff_typed_call("fn () -> void ( (42).free() )", "f()", 0);
}

#[test]
fn void_function_runs_its_body_for_effect() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (a, a_val) = place(&mut store, &core, core.i32_, &41i32.to_ne_bytes());
    unsafe { scopes.declare(&mut trie, "a", a) }.unwrap();
    let func = {
        let mut p =
            Parser::new("fn () -> void ( a = a + 1 )", &mut store, &mut trie, &core, scopes);
        p.parse_expression().unwrap()
    };
    let call = store.alloc_leaf(func);
    let mut rt = Runtime::new(&core, &mut store);
    // SAFETY: `call`/`func`/`a` are valid nodes just built in `store`.
    let interp = unsafe { rt.run(call) }.unwrap();
    let interp_a = unsafe { std::ptr::read_unaligned(a_val as *const i32) };
    unsafe { std::ptr::write_unaligned(a_val as *mut i32, 41) };
    // SAFETY: `func`/`a` live in `store`, which outlives the call.
    unsafe { compile_fn(&mut rt, &core.lower, func) }.unwrap();
    let jit = unsafe { rt.run(call) }.unwrap();
    let jit_a = unsafe { std::ptr::read_unaligned(a_val as *const i32) };
    assert_eq!(interp, 0, "void yields unit (interpreted)");
    assert_eq!(jit, 0, "void yields unit (compiled)");
    assert_eq!(interp_a, 42, "body ran (interpreted)");
    assert_eq!(jit_a, 42, "body ran (compiled)");
}

#[test]
fn a_run_time_rational_operation_makes_no_node() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let src = "a := rational_number 1,\nb := rational_number 3,\nacc := mut rational_number 0,\n\
               for 0..100 ( acc = acc + a / b ),\nacc";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
    let root = p.parse_sequence().unwrap();
    let mut rt = p.into_runtime();
    let before = rt.store.len();
    // SAFETY: `root` is the sequence just parsed; a rational value is the address of its bytes.
    let (num, den) = unsafe {
        let bits = rt.run(root).unwrap();
        rational::read_at(bits as usize as *const u8)
    };
    assert_eq!((num, den), (100, 3));
    assert_eq!(rt.store.len(), before, "a rational operation allocates no node");
}

#[test]
fn both_literal_arithmetic_stays_rational() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let node = {
        let mut p = Parser::new("1 + 2", &mut store, &mut trie, &core, s);
        p.parse_expression().unwrap()
    };
    // SAFETY: `node` is the folded literal just parsed.
    unsafe { assert_eq!(dyad::ty(node), core.rational, "1 + 2 stays a rational literal") };
}

#[test]
fn comptime_rational_arithmetic_folds_exactly_and_commits_on_context() {
    diff_typed_call("fn () -> i64 ( i64(1000000 * 1000000) )", "f()", 1_000_000_000_000);
    diff_typed_call("fn () -> i64 ( 2000000000 + 2000000000 )", "f()", 4_000_000_000);
    diff_typed_call("fn () -> i64 ( 2000000000 * 2 )", "f()", 4_000_000_000);
    diff_typed_call("fn () -> i64 ( return 2000000000 + 2000000000 )", "f()", 4_000_000_000);
    diff_typed_call("fn () -> f64 ( f64(0.5 + 0.25) )", "f()", 0.75f64.to_bits() as i64);
}

#[test]
fn comptime_rational_comparison_folds() {
    // An i32 compare could not commit `3000000000`.
    diff_typed_call("fn () -> i32 ( if (3000000000 < 4000000000) (1) else (0) )", "f()", 1);
    diff_typed_call("fn () -> i32 ( if (5 > 3) (1) else (0) )", "f()", 1);
}

#[test]
fn a_comptime_rational_that_overflows_i64_is_rejected() {
    // The seed's rationals are i64 fractions.
    assert_eq!(parse_err("i64(10000000000 * 10000000000)"), no_exact_value());
}

#[test]
fn comptime_rational_commits_through_if_branches() {
    let fn_src = "fn (c := i32) -> i64 ( if (c < 1) (2000000000 + 2000000000) else (0) )";
    diff_typed_call(fn_src, "f(0)", 4_000_000_000);
    diff_typed_call(fn_src, "f(5)", 0);
    let fn_src = "fn (c := i32) -> i64 ( if (c < 1) (0) else (2000000000 + 2000000000) )";
    diff_typed_call(fn_src, "f(5)", 4_000_000_000);
}

#[test]
fn operands_meet_in_the_type_the_other_lies_inside() {
    diff_typed_call("fn (x := i32, y := i64) -> i64 ( x + y )", "f(2, 5000000000)", 5_000_000_002);
    diff_typed_call("fn (x := i64, y := u8) -> bool ( x < y )", "f(-1, 200)", 1);
    for src in
        ["fn (x := u64, y := i64) -> i64 ( x + y )", "fn (x := f32, y := i32) -> f32 ( x + y )"]
    {
        let (mut store, mut trie, core) = new_core();
        let mut s = ScopeStack::new();
        s.push(core.root_scope);
        let mut p = Parser::new(src, &mut store, &mut trie, &core, s);
        assert_eq!(p.parse_expression(), Err(crate::parse::ParseError::NumberMayLose), "{src}");
    }
}

#[test]
fn a_literal_that_does_not_fit_its_committed_type_is_rejected() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut p = Parser::new("fn (x := i32) -> i32 ( x + 1.5 )", &mut store, &mut trie, &core, s);
    assert_eq!(p.parse_expression(), Err(crate::parse::ParseError::UncomputableLiteral));
}

#[test]
fn plus_over_non_numeric_operands_is_unresolved() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);

    let mut p = Parser::new("type () + 1", &mut store, &mut trie, &core, scopes);
    assert_eq!(p.parse_expression(), Err(no_sum()));
}

#[test]
fn a_line_the_pass_ran_keeps_its_node_and_is_not_run_again() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    // The box read at `t 5` runs the block's first three lines while it is still being parsed.
    let src = "x := mut i32 0, bump := fn () -> void ( x = x + 1 ), \
               y := ( t := mut type, t = i32, bump(), z := t 5, z + x ), y + x";
    let mut p = Parser::new(src, &mut store, &mut trie, &core, scopes);
    let root = p.parse_sequence().unwrap();
    // SAFETY: `root` is the sequence just parsed; its third line declares `y` over the block.
    let call = unsafe {
        let items = crate::identities::array::items(*(dyad::value(root) as *const DyadPtr));
        let block = declare::rhs_of(items[2]);
        crate::identities::scope::exprs_of(block).unwrap()[2]
    };
    // SAFETY: `call` is the block's `bump()` line, a node in the store.
    let (ty, value) = unsafe {
        assert!(
            matches!(read::read_kind(&core, call), read::Read::Executable(read::Dispatch::Call(_))),
            "the line the pass ran is still the call as written"
        );
        (dyad::ty(call), dyad::value(call))
    };
    let mut rt = p.into_runtime();
    // SAFETY: `root` and `call` are nodes in the store the runtime owns.
    unsafe {
        assert_eq!(rt.run(root).unwrap(), 7, "bump() ran once");
        assert_eq!((dyad::ty(call), dyad::value(call)), (ty, value), "running changed nothing");
    }
}

/// A `q` whose `parse` runs `body` and then takes its bracket off the tape.
fn tape_line_q(body: &str) -> String {
    format!(
        "pt := type ( a := pub mut u64, b := pub mut u64 ), \
         q := type ( v := pub u64, parse_rank := static pub 61, parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = q, \
         {body}, tape.remove(1), tape.is_constructed[0] = true ) )"
    )
}

#[test]
fn a_tape_line_no_check_narrowed_is_checked_when_the_parse_runs_however_its_place_is_reached() {
    let constant = "holds no literal or constant of it";
    for body in [
        "n := mut u64 0, n = tape[1].dyads[0], tape[0].v = n",
        "n := mut u64, n = tape[1].dyads[0], tape[0].v = n",
        "r := mut pt, r.b = 0, r.a = tape[1].dyads[0], tape[0].v = r.a",
        "p := try alloc 1 of mut u64 0, p@ = tape[1].dyads[0], tape[0].v = p@",
        "n := mut u64 0, p := &n, p@ = tape[1].dyads[0], tape[0].v = n",
        "id := fn (k := u64) -> u64 ( k ), n := mut u64 0, n = id(tape[1].dyads[0]), \
         tape[0].v = n",
    ] {
        let q = tape_line_q(body);
        assert_eq!(run_script(&format!("{q}, 7")), 7, "{body}: the definition alone");
        assert_eq!(run_script(&format!("{q}, x := q [5], x.v")), 5, "{body}");
        assert_eq!(run_script(&format!("{q}, x := q [u8 7], x.v")), 7, "{body}");
        let compiled = format!("{q}, h := fn () -> u64 ( x := q [5], x.v ), h.compile(), h()");
        assert_eq!(run_script(&compiled), 5, "{body}: compiled");
        for line in ["«a»", "m", "1.5", "-1", "i32 7"] {
            let src = format!("{q}, m := u64 3, x := q [{line}], x.v");
            assert!(
                matches!(script_parse_err(&src), ParseError::ConstructorFailed(e) if e.contains(constant)),
                "{body}: q [{line}]"
            );
        }
    }
    // The whole cell, `q 5`, as a line of one.
    let q = tape_line_q("n := mut u64 0, n = tape[1], tape[0].v = n");
    assert_eq!(run_script(&format!("{q}, x := q 5, x.v")), 5);
    let compiled = format!("{q}, h := fn () -> u64 ( x := q 5, x.v ), h.compile(), h()");
    assert_eq!(run_script(&compiled), 5, "compiled");
    for cell in ["«a»", "m", "1.5"] {
        let src = format!("{q}, m := u64 3, x := q {cell}, x.v");
        assert!(
            matches!(script_parse_err(&src), ParseError::ConstructorFailed(e) if e.contains(constant)),
            "q {cell}"
        );
    }
}

#[test]
fn a_tape_line_no_check_narrowed_lands_by_the_type_of_its_place() {
    // A `bool` takes `true` and `false`, and no number lies inside it.
    for (place, read) in [("b := mut bool, b", "b"), ("p := try alloc 1 of mut bool ?, p@", "p@")] {
        let q = tape_line_q(&format!(
            "{place} = tape[1].dyads[0], if {read} ( tape[0].v = 1 ) else ( tape[0].v = 2 )"
        ));
        assert_eq!(run_script(&format!("{q}, x := q [true], x.v")), 1, "{place}");
        assert_eq!(run_script(&format!("{q}, x := q [false], x.v")), 2, "{place}");
        for line in ["1", "7"] {
            let src = format!("{q}, x := q [{line}]");
            assert!(
                matches!(script_parse_err(&src), ParseError::ConstructorFailed(e)
                    if e.contains("this is read as `bool`, but it holds no literal or constant")),
                "{place}: q [{line}]"
            );
        }
    }
    // The message names the type the place has, a pointer as it is written.
    for (field, named) in [("@u64", "@u64"), ("@bool", "@bool")] {
        let src = format!(
            "q := type ( p := {field}, parse_rank := static pub 61, parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = q, \
             tape[0].p = tape[1].dyads[0], r := tape[0].p, tape.remove(1), \
             tape.is_constructed[0] = true ) ), n := u64 3, x := q [&n]"
        );
        let want = format!("this is read as `{named}`, but it holds no literal or constant");
        assert!(
            matches!(script_parse_err(&src), ParseError::ConstructorFailed(e) if e.contains(&want)),
            "{field}"
        );
    }
    // A `rational_number` place and a pointer's are decided when the parse runs, as a number's is,
    // by name as through a pointer: a constant of the type is taken as it is, and a name is no
    // constant.
    for place in ["r := mut rational_number, r", "p := try alloc 1 of mut rational_number 0, p@"] {
        let q = tape_line_q(&format!("{place} = tape[1].dyads[0], tape[0].v = 1"));
        assert_eq!(run_script(&format!("{q}, x := q [1/2], x.v")), 1, "{place}");
        let src = format!("{q}, m := u64 3, x := q [m]");
        assert!(
            matches!(script_parse_err(&src), ParseError::ConstructorFailed(e)
                if e.contains("but it holds no literal or constant")),
            "{place}: q [m]"
        );
    }
    let q = tape_line_q("p := try alloc 1 of mut @u64 ?, p@ = tape[1].dyads[0], tape[0].v = 1");
    assert!(
        matches!(script_parse_err(&format!("{q}, n := u64 3, x := q [&n]")),
            ParseError::ConstructorFailed(e)
                if e.contains("this is read as `@u64`, but it holds no literal or constant")),
        "p@ of @u64"
    );
    // A `dyad` place takes a new copy of the line (›Reading a path runs nothing‹ [[R273]]): its
    // right side reads the line's, and a later write of the tape's own line leaves it as it was.
    let q = tape_line_q(
        "p := try alloc 1 of mut dyad ?, p@ = tape[1].dyads[0], tape[1].dyads[0].rhs = u8 9, \
         if p@.rhs:type == u8 ( tape[0].v = 1 ) else ( tape[0].v = 2 )",
    );
    let src = format!("{q}, x := q [a := u8 4], y := q [a := i32 4], x.v * 10 + y.v");
    assert_eq!(run_script(&src), 12, "p@ of dyad");
}

#[test]
fn a_tape_line_no_check_narrowed_is_checked_where_a_type_is_wanted_when_the_parse_runs() {
    let g = "g := fn (t := type) -> u64 ( if (t == i32) ( 1 ) else ( 2 ) ), ";
    let constant = "this is read as `type`, but it holds no literal or constant of it";
    // A line of a bracket cell, `q [i32]`, and the whole cell, `q i32`.
    for (line, write) in [("tape[1].dyads[0]", "q [{}]"), ("tape[1]", "q {}")] {
        for place in [
            format!("t := mut type, t = {line}, tape[0].v = g(t)"),
            format!("p := try alloc 1 of mut type ?, p@ = {line}, tape[0].v = g(p@)"),
            format!("n := mut u64 0, n = g({line}), tape[0].v = n"),
        ] {
            let q = format!("{g}{}", tape_line_q(&place));
            let at = |v: &str| write.replace("{}", v);
            assert_eq!(run_script(&format!("{q}, 7")), 7, "{place}: the definition alone");
            let both = format!("{q}, x := {}, y := {}, x.v * 10 + y.v", at("i32"), at("u8"));
            assert_eq!(run_script(&both), 12, "{place}");
            let compiled =
                format!("{q}, h := fn () -> u64 ( x := {}, x.v ), h.compile(), h()", at("i32"));
            assert_eq!(run_script(&compiled), 1, "{place}: compiled");
            for v in ["5", "«a»", "m"] {
                let src = format!("{q}, m := u64 3, x := {}, x.v", at(v));
                assert!(
                    matches!(script_parse_err(&src), ParseError::ConstructorFailed(e) if e.contains(constant)),
                    "{place}: {}",
                    at(v)
                );
            }
        }
    }
}

#[test]
fn a_tape_line_of_text_or_a_function_is_taken_by_a_place_of_its_type() {
    // While the parse runs, `=` and a call it runs take the constant the line holds.
    let start =
        "f := fn (x := i32) -> i32 ( x ), ap := fn (g := fn (x := i32) -> i32) -> i32 ( g(4) ), ";
    let constant = "but it holds no literal or constant of it";
    for (place, show) in [
        ("g := mut f, g = tape[1].dyads[0]", "g(4)"),
        ("p := try alloc 1 of mut (fn (x := i32) -> i32) ?, p@ = tape[1].dyads[0]", "ap(p@)"),
        ("n := mut i32 0, n = ap(tape[1].dyads[0])", "n"),
    ] {
        let q = format!(
            "{start}{}",
            tape_line_q(&format!("{place}, w := u64 lossy ({show}), tape[0].v = w"))
        );
        for (line, want) in [
            ("fn (x := i32) -> i32 ( x * 2 )", 8),
            // Another name for the parameter is the same type.
            ("fn (y := i32) -> i32 ( y * 3 )", 12),
        ] {
            assert_eq!(run_script(&format!("{q}, x := q [{line}], x.v")), want, "{place}: {line}");
        }
        for line in ["fn (x := i64) -> i64 ( x )", "5", "«a»", "i32"] {
            assert!(
                matches!(script_parse_err(&format!("{q}, x := q [{line}]")),
                    ParseError::ConstructorFailed(e) if e.contains(constant)),
                "{place}: q [{line}]"
            );
        }
    }
    for (place, show) in [
        ("s := mut «b», s = tape[1].dyads[0]", "s"),
        ("p := try alloc 1 of mut string «b», p@ = tape[1].dyads[0]", "p@"),
    ] {
        let q = tape_line_q(&format!("{place}, tape[0].v = 1"));
        assert_eq!(run_script(&format!("{q}, x := q [«a»], x.v")), 1, "{place}");
        let told = tape_line_q(&format!(
            "{place}, if (tape[1]:type == square_brackets) abort «got {{{show}}}»"
        ));
        assert!(
            matches!(script_parse_err(&format!("{told}, x := q [«a»]")),
                ParseError::ConstructorFailed(e) if e.contains("got a")),
            "{place}: the text it takes"
        );
        for line in ["5", "i32", "m"] {
            assert!(
                matches!(script_parse_err(&format!("{q}, m := «c», x := q [{line}]")),
                    ParseError::ConstructorFailed(e)
                        if e.contains(&format!("this is read as `string`, {constant}"))),
                "{place}: q [{line}]"
            );
        }
    }
    let q = tape_line_q("s := mut regex «b», s = tape[1].dyads[0], tape[0].v = 1");
    assert!(matches!(script_parse_err(&format!("{q}, x := q [5]")),
        ParseError::ConstructorFailed(e)
            if e.contains(&format!("this is read as `regex`, {constant}"))));
}

fn not_pub(name: &str) -> ParseError {
    ParseError::NotPub(Box::new(name.into()))
}

#[test]
fn a_field_is_read_from_outside_its_type_only_when_it_is_pub_both_tiers() {
    let pt = "pt := type ( x := pub i32, y := i32 )";
    for compile in ["", "f.compile(), "] {
        let read = |field: &str| {
            format!("{pt}, f := fn () -> i32 ( p := pt(1, 2), p.{field} ), {compile}f()")
        };
        assert_eq!(run_script(&read("x")), 1, "{compile}");
        assert_eq!(script_parse_err(&read("y")), not_pub("y"), "{compile}");
    }
    for (tail, want) in [("p.y", "y"), ("q := &p, q@.y", "y"), ("r := &p.y, 1", "y")] {
        assert_eq!(
            script_parse_err(&format!("{pt}, p := pt(1, 2), {tail}")),
            not_pub(want),
            "{tail}"
        );
    }
    // A write through `.` needs the read, and `mut` besides.
    assert_eq!(
        script_parse_err("pt := type ( x := mut i32 ), p := mut pt(1), p.x = 5, 1"),
        not_pub("x")
    );
    assert_eq!(run_script("pt := type ( x := pub mut i32 ), p := mut pt(1), p.x = 5, p.x"), 5);
}

#[test]
fn a_types_own_bodies_read_every_field_and_member() {
    assert_eq!(
        run_script(
            "pt := type ( x := i32, y := i32, sum := pub static fn () -> i32 ( x + y ) ), \
             p := pt(1, 2), p.sum()"
        ),
        3
    );
    assert_eq!(
        run_script(
            "mk := type ( tag := static i32 7, get := pub static fn () -> i32 ( tag ) ), mk.get()"
        ),
        7
    );
    // `run`, and a `parse` that writes its own type's fields through the tape.
    let inc = "inc := type ( a := i32, output_type := type, \
               twice := static fn () -> i32 ( a * 2 ), run := static pub fn () -> output_type ( twice() + 1 ), \
               parse_rank := static pub (*.parse_rank + 1), parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = inc, \
               tape[0].a = tape[-1], tape[0].output_type = i32, tape.is_constructed[0] = true, \
               tape.remove(-1) ) ), f := fn (y := i32) -> i32 ( y inc )";
    for compile in ["", "f.compile(), "] {
        assert_eq!(run_script(&format!("{inc}, {compile}f(5)")), 11, "{compile}");
    }
}

#[test]
fn a_static_member_is_read_through_its_type_or_a_value_only_when_it_is_pub() {
    assert_eq!(script_parse_err("mk := type ( tag := static i32 7 ), mk.tag"), not_pub("tag"));
    for gates in ["pub static", "static pub"] {
        assert_eq!(
            run_script(&format!("mk := type ( tag := {gates} i32 7 ), mk.tag")),
            7,
            "{gates}"
        );
    }
    let pt = |gate: &str| {
        format!("pt := type ( x := i32, s := {gate}static fn () -> i32 ( x ) ), p := pt(3), p.s()")
    };
    assert_eq!(script_parse_err(&pt("")), not_pub("s"));
    assert_eq!(run_script(&pt("pub ")), 3);
    // A function called through the type, a chooser as any other.
    let chooser = |gate: &str, call: &str| {
        format!(
            "p := type ( get_mint := {gate}static fn (l := type) -> type ( \
             place := type_mint.step(type_mint.step(0, p), l), m := mut type type_mint.kept(place), \
             if m != ? return m, m = type ( v := pub l ), type_mint.keep(place, m), m ) ), {call}"
        )
    };
    let twice = "p.get_mint(i32) == p.get_mint(i32)";
    for call in [twice.to_string(), format!("f := fn () -> bool ( {twice} ), f.compile(), f()")] {
        assert_eq!(script_parse_err(&chooser("", &call)), not_pub("get_mint"), "{call}");
        assert_eq!(run_script(&chooser("pub ", &call)), 1, "{call}");
    }
}

#[test]
fn a_kept_scopes_entries_are_read_from_outside_only_when_pub_both_tiers() {
    assert_eq!(script_parse_err("m := { a := i32 1 }, m.a"), not_pub("a"));
    for compile in ["", "f.compile(), "] {
        let src = format!("m := {{ a := pub i32 1 }}, f := fn () -> i32 ( m.a ), {compile}f()");
        assert_eq!(run_script(&src), 1, "{compile}");
    }
    // A `fn` entry reads its siblings bare, `pub` or not.
    let m = "m := { a := i32 1, f := pub fn () -> i32 ( a + 1 ) }";
    assert_eq!(run_script(&format!("{m}, m.f()")), 2);
    assert_eq!(script_parse_err(&format!("{m}, m.a")), not_pub("a"));
}

#[test]
fn a_hashmap_takes_only_the_pub_entries_of_a_scope() {
    assert_eq!(
        run_script("h := hashmap string -> i32 { a := pub 1, b := pub 2 }, h[«a»] + h[«b»]"),
        3
    );
    assert_eq!(
        script_parse_err("h := hashmap string -> i32 { a := pub 1, b := 2 }, 1"),
        not_pub("b")
    );
}

#[test]
fn a_parse_that_stamps_another_type_writes_only_its_pub_fields() {
    let src = |gate: &str, stamp: &str| {
        format!(
            "box := type ( v := {gate}i32, output_type := static type i32, run := static pub fn () -> output_type ( v + 1 ) ), \
             get := fn () -> type ( box ), \
             wrap := type ( parse_rank := static pub (*.parse_rank + 1), parse := static pub fn (tape := parsing_tape) -> void! ( \
             tape[0].type = {stamp}, tape[0].v = tape[-1], tape.is_constructed[0] = true, \
             tape.remove(-1) ) ), 4 wrap"
        )
    };
    for stamp in ["box", "get()"] {
        assert_eq!(script_parse_err(&src("", stamp)), not_pub("v"), "{stamp}");
        assert_eq!(run_script(&src("pub ", stamp)), 5, "{stamp}");
    }
}

#[test]
fn a_file_is_read_from_outside_only_by_its_pub_names() {
    let lib = "(logos file «tests/fixtures/lib_pub.logos»)";
    assert_eq!(run_script(&format!("{lib}.double(21)")), 42);
    assert_eq!(script_parse_err(&format!("{lib}.helper(1)")), not_pub("helper"));
}

/// [[R383]]'s place key: a held `type ( … )` reached again finds the mint of a build whose every
/// read that can change holds the value that build heard, which a `static` float shows, since
/// contents with a float find no mint; a reach whose reads differ from every build's is built and
/// kept by what it heard, even where the code it reads is another, and a type with a writable
/// `static` is new at every reach. A line with an effect runs at every reach, counted through a
/// `mut` counter. A test's build at every hit is compared with the mint it found.
#[test]
fn a_held_type_is_found_again_by_its_place_and_its_reads_that_can_change() {
    let k = "k := static pub f64 0.5";
    let bump = "c := mut i32 0, bump := fn () -> i32 ( c = c + 1, 1 )";
    let same = "same := fn (x := type, y := type) -> i32 ( if x == y ( 1 ) else ( 0 ) )";
    let cases = [
        (
            format!(
                "{same}, arr := fn (t := type) -> type ( type ( v := pub t, {k} ) ), \
                 a := type arr(i32), b := type arr(i32), c := type arr(f64), \
                 same(a, b) * 10 + same(a, c)"
            ),
            10,
        ),
        (
            format!(
                "{same}, arr := fn (t := type) -> type ( type ( v := pub t, \
                 n := static pub mut i32 0 ) ), a := type arr(i32), a.n = 7, b := type arr(i32), \
                 same(a, b) * 10 + b.n"
            ),
            0,
        ),
        // A parameter of the function the type is written in.
        (
            format!(
                "{same}, mk := fn (x := i32) -> type ( type ( n := static pub i32 x, {k} ) ), \
                 a := type mk(1), b := type mk(2), c := type mk(1), \
                 same(a, c) * 100 + b.n * 10 + c.n"
            ),
            121,
        ),
        // An operation a carried file writes in place of its native version.
        (
            format!(
                "{same}, mk := fn (x := i32) -> type ( type ( n := static pub i32 (x + 3), {k} ) ), \
                 a := type mk(1), b := type mk(2), c := type mk(1), \
                 same(a, c) * 100 + b.n * 10 + c.n"
            ),
            154,
        ),
        // A `mut` name, read in the type and through a call.
        (
            format!(
                "{same}, m := mut i32 1, mk := fn () -> type ( type ( n := static pub i32 m, {k} ) ), \
                 a := type mk(), m = 5, b := type mk(), m = 1, c := type mk(), \
                 same(a, c) * 100 + b.n * 10 + c.n"
            ),
            151,
        ),
        (
            format!(
                "{same}, m := mut i32 1, get := fn () -> i32 ( m ), \
                 mk := fn () -> type ( type ( n := static pub i32 get(), {k} ) ), \
                 a := type mk(), m = 5, b := type mk(), m = 1, c := type mk(), \
                 same(a, c) * 100 + b.n * 10 + c.n"
            ),
            151,
        ),
        // A writable `static` of another type.
        (
            format!(
                "{same}, o := type ( count := static pub mut i32 0 ), \
                 mk := fn () -> type ( type ( n := static pub i32 o.count, {k} ) ), \
                 a := type mk(), o.count = 5, b := type mk(), o.count = 0, c := type mk(), \
                 same(a, c) * 100 + b.n * 10 + c.n"
            ),
            150,
        ),
        // A loop variable.
        (
            format!(
                "{same}, a := mut type i32, b := mut type i32, s := mut i32 0, \
                 for j in 0..2 ( for i in 0..2 ( t := type ( v := static pub i32 i, {k} ), \
                 if j == 0 ( if i == 0 ( a = t ) else ( b = t ) ) \
                 else ( if i == 0 ( s = s * 10 + same(t, a) ) else ( s = s * 10 + same(t, b) ) ) ) ), \
                 s * 10 + same(a, b)"
            ),
            110,
        ),
        // A local of the function the type is written in.
        (
            format!(
                "{same}, mk := fn (x := i32) -> type ( y := i32 x * 2, \
                 type ( n := static pub i32 y, {k} ) ), \
                 a := type mk(3), b := type mk(10), c := type mk(3), same(a, c) * 100 + a.n + b.n"
            ),
            126,
        ),
        // A read that holds a type, and an `if` its value decides, read other names at another
        // value: each build is found by its own reads.
        (
            format!(
                "{same}, m1 := mut i32 1, m2 := mut i32 10, \
                 A := type ( h := static pub fn () -> i32 ( m1 ) ), \
                 B := type ( h := static pub fn () -> i32 ( m2 ) ), \
                 mk := fn (t := type) -> type ( type ( {k}, g := static pub i32 t.h() ) ), \
                 a := type mk(A), b := type mk(B), c := type mk(A), d := type mk(B), m2 = 20, \
                 e := type mk(B), same(a, c) * 1000 + same(b, d) * 100 + same(b, e) * 10 + e.g"
            ),
            1120,
        ),
        (
            format!(
                "{same}, m := mut i32 1, n := mut i32 5, mk := fn (t := type) -> type ( type ( \
                 {k}, g := static pub i32 if t == i32 ( m ) else ( n ) ) ), \
                 a := type mk(i32), b := type mk(f64), c := type mk(i32), d := type mk(f64), n = 6, \
                 e := type mk(f64), same(a, c) * 1000 + same(b, d) * 100 + same(b, e) * 10 + e.g"
            ),
            1106,
        ),
        // A line with an effect runs at every reach; what it reads joins the key, a function's
        // own writable `static` among them, and so does what it gives.
        (
            format!(
                "{same}, {bump}, mk := fn () -> type ( type ( {k}, g := static i32 bump() ) ), \
                 a := type mk(), c = 0, b := type mk(), same(a, b) * 10 + c"
            ),
            11,
        ),
        (
            format!(
                "{same}, {bump}, mk := fn () -> type ( type ( h := static fn () -> i32 ( bump() ), \
                 g := static pub i32 h(), {k} ) ), \
                 a := type mk(), c = 0, b := type mk(), same(a, b) * 10 + c"
            ),
            11,
        ),
        (format!("{bump}, for 0..3 ( t := type ( g := static i32 bump() ) ), c"), 3),
        (
            format!(
                "{same}, pick := fn () -> type ( k := static mut i32 0, k = 1 - k, \
                 if k == 1 ( i32 ) else ( f64 ) ), \
                 mk := fn () -> type ( type ( {k}, v := pub pick() ) ), \
                 a := type mk(), b := type mk(), c := type mk(), d := type mk(), \
                 same(a, c) * 100 + same(b, d) * 10 + same(a, b)"
            ),
            110,
        ),
        (
            format!(
                "{same}, pick := fn () -> type ( k := static mut i32 0, k = k + 1, \
                 if k % 2 == 1 ( i32 ) else ( f64 ) ), \
                 mk := fn () -> type ( type ( {k}, v := pub pick() ) ), \
                 a := type mk(), b := type mk(), c := type mk(), d := type mk(), \
                 same(a, c) * 100 + same(b, d) * 10 + same(a, b)"
            ),
            0,
        ),
        // A write into the function's own frame is no effect; a line parsed only where it runs is
        // known only then, so the type is built at every reach.
        (
            format!(
                "{same}, sq := fn (x := i32) -> i32 ( y := mut i32 0, y = x * x, y ), \
                 mk := fn () -> type ( type ( g := static pub i32 sq(3), {k} ) ), \
                 a := type mk(), b := type mk(), same(a, b) * 100 + b.g"
            ),
            109,
        ),
        (
            "n := mut i32 0, set := fn (a := dyad) -> i32 ( n = a, 1 ), \
             mk := fn () -> type ( type ( k := static pub i32 set(i32 4) ) ), \
             a := type mk(), n = 0, b := type mk(), n"
                .to_string(),
            4,
        ),
        // What a fixed pointer points at can change, so the type is built at every reach.
        (
            "v := mut i32 1, p := &v, mk := fn () -> type ( type ( n := static pub i32 p@ ) ), \
             a := type mk(), v = 5, b := type mk(), a.n * 10 + b.n"
                .to_string(),
            15,
        ),
        // A call of a member reads what that member's body reads, a bare call the innermost of its
        // spelling, and so does a call through a member or into a type a `static` names.
        (
            "m := mut i32 1, mk := fn () -> type ( type ( inner := static pub type ( \
             h := static pub fn () -> i32 ( m ) ), g := static pub i32 inner.h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            format!(
                "{bump}, mk := fn () -> type ( type ( inner := static pub type ( \
                 h := static pub fn () -> i32 ( bump() ) ), g := static pub i32 inner.h() ) ), \
                 a := type mk(), b := type mk(), c"
            ),
            2,
        ),
        (
            "m := mut i32 1, mk := fn () -> type ( type ( h := static pub fn () -> i32 ( 7 ), \
             inner := static pub type ( h := static pub fn () -> i32 ( m ), \
             g := static pub i32 h() ) ) ), \
             a := type mk(), m = 2, b := type mk(), a.inner.g * 10 + b.inner.g"
                .to_string(),
            12,
        ),
        // A member hides an outer name of its spelling in its type's code; a leading dot skips
        // it.
        (
            format!(
                "{same}, e := mut i32 9, mk := fn () -> type ( type ( e := static pub i32 4, \
                 g := static pub i32 e, {k} ) ), \
                 a := type mk(), e = 1, b := type mk(), same(a, b) * 10 + b.g"
            ),
            14,
        ),
        (
            format!(
                "{same}, h := mut i32 9, mk := fn () -> type ( type ( \
                 h := static pub fn () -> i32 ( 5 ), g := static pub i32 h(), {k} ) ), \
                 a := type mk(), h = 1, b := type mk(), same(a, b) * 10 + b.g"
            ),
            15,
        ),
        (
            format!(
                "{same}, e := mut i32 9, mk := fn () -> type ( type ( e := static pub i32 4, \
                 g := static pub i32 .e, {k} ) ), \
                 a := type mk(), e = 1, b := type mk(), same(a, b) * 10 + b.g"
            ),
            1,
        ),
        (
            format!(
                "{same}, m := mut i32 1, mk := fn () -> type ( type ( n := static pub mut i32 0, \
                 h := static pub fn () -> i32 ( n = m, n ), g := static pub i32 h() ) ), \
                 a := type mk(), m = 2, b := type mk(), m = 1, c := type mk(), \
                 same(a, c) * 100 + same(a, b) * 10 + b.g"
            ),
            2,
        ),
        (
            "m := mut i32 1, T := type ( h := static pub fn () -> i32 ( m ) ), \
             mk := fn () -> type ( type ( al := static pub type T, g := static pub i32 al.h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        // A called function with a line parsed only where it runs is known only then.
        (
            "n := mut i32 1, get := fn () -> i32 ( n ), \
             f := fn (a := dyad) -> i32 ( y := i32 a + get(), y ), \
             mk := fn () -> type ( type ( g := static pub i32 f(i32 4) ) ), \
             p := type mk(), n = 2, q := type mk(), p.g * 10 + q.g"
                .to_string(),
            56,
        ),
        (
            format!(
                "{bump}, cfg := type ( b := static pub fn () -> i32 ( bump() ) ), \
                 f := fn (a := dyad) -> i32 ( y := i32 a + cfg.b(), y ), \
                 mk := fn () -> type ( type ( g := static pub i32 f(i32 4) ) ), \
                 p := type mk(), q := type mk(), c"
            ),
            2,
        ),
        // A value whose type's `free` runs where it ends, in a called function.
        (
            "c := mut i32 0, w := type ( x := pub i32, free := static pub fn () -> void ( \
             c = c + 1 ) ), f := fn () -> i32 ( a := w(1), 5 ), \
             mk := fn () -> type ( type ( g := static pub i32 f() ) ), \
             p := type mk(), q := type mk(), c"
                .to_string(),
            2,
        ),
        // The address of a name that can change is another at another call.
        (
            "h := fn (d := i32) -> i32 ( y := mut i32 5, t := type ( p := static pub &y ), \
             y = y + d, t.p@ ), w := fn () -> i32 ( pad := i32 1, h(2) ), h(1) * 10 + w()"
                .to_string(),
            67,
        ),
        (
            "h := fn (d := i32) -> i32 ( y := mut i32 5, t := type ( p := static pub &y ), \
             t.p@ = 40 + d, y ), w := fn () -> i32 ( pad := i32 1, h(2) ), h(1) * 100 + w()"
                .to_string(),
            4142,
        ),
        // A fixed name that holds a map holds entries that can change.
        (
            "tab := mut hashmap i32 -> mut i32, tab.set(1, 10), \
             mk := fn () -> type ( type ( v := static pub i32 tab[1] ) ), \
             a := type mk(), tab[1] = 20, b := type mk(), a.v * 100 + b.v"
                .to_string(),
            1020,
        ),
        (
            "tab := mut hashmap i32 -> mut i32, tab.set(1, 10), get := fn () -> i32 ( tab[1] ), \
             mk := fn () -> type ( type ( v := static pub i32 get() ) ), \
             a := type mk(), tab[1] = 20, b := type mk(), a.v * 100 + b.v"
                .to_string(),
            1020,
        ),
        (
            "get := fn (t := hashmap i32 -> mut i32 ?) -> i32 ( t[1] ), \
             tab := mut hashmap i32 -> mut i32, tab.set(1, 10), \
             mk := fn () -> type ( type ( v := static pub i32 get(tab) ) ), \
             a := type mk(), tab[1] = 20, b := type mk(), a.v * 100 + b.v"
                .to_string(),
            1020,
        ),
        // A member read through a call, a bracket, or a name declared in the type's construction.
        (
            "m := mut i32 1, T := type ( x := pub i32, h := static pub fn () -> i32 ( m + x ) ), \
             mk := fn () -> type ( type ( g := static pub i32 T(10).h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 100 + b.g"
                .to_string(),
            1112,
        ),
        (
            "m := mut i32 1, T := type ( h := static pub fn () -> i32 ( m ) ), \
             mk := fn () -> type ( type ( g := static pub i32 (T).h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            format!(
                "{bump}, T := type ( h := static pub fn () -> i32 ( bump() ) ), \
                 mk := fn () -> type ( type ( g := static pub i32 (T).h() ) ), \
                 a := type mk(), b := type mk(), c"
            ),
            2,
        ),
        (
            "m := mut i32 1, T := type ( h := static pub fn () -> i32 ( m ) ), id := fn () -> type ( T ), \
             mk := fn () -> type ( type ( g := static pub i32 id().h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            "m := mut i32 1, T := type ( x := pub i32, h := static pub fn () -> i32 ( m + x ) ), \
             mko := fn () -> T ( T(10) ), \
             mk := fn () -> type ( type ( g := static pub i32 mko().h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 100 + b.g"
                .to_string(),
            1112,
        ),
        (
            "m := mut i32 1, mk := fn () -> type ( type ( inner := static pub type ( \
             k := static pub fn () -> i32 ( m ) ), g := static pub i32 (inner).k() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            "m := mut i32 1, mk := fn () -> type ( type ( \
             g := static pub i32 (type ( h := static pub fn () -> i32 ( m ) )).h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            "T := type ( k := static pub mut i32 1 ), id := fn () -> type ( T ), \
             mk := fn () -> type ( type ( g := static pub i32 id().k ) ), \
             a := type mk(), T.k = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            "T := type ( k := static pub mut i32 1, x := pub i32 ), \
             mk := fn () -> type ( type ( g := static pub i32 T(1).k ) ), \
             a := type mk(), T.k = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            "m := mut i32 1, T := type ( x := pub i32, h := static pub fn () -> i32 ( m + x ) ), \
             mk := fn () -> type ( type ( k := static pub fn () -> i32 ( o := T(1), o.h() ), \
             g := static pub i32 k() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            23,
        ),
        (
            "m := mut i32 1, T := type ( x := pub i32, h := static pub fn () -> i32 ( m + x ) ), \
             f := fn () -> i32 ( t := type ( g := static pub i32 T(10).h() ), t.g ), \
             mk := fn () -> type ( type ( o := static pub i32 f() ) ), \
             a := type mk(), m = 2, b := type mk(), a.o * 100 + b.o"
                .to_string(),
            1112,
        ),
        // A function or a type declared in the type's construction and called there.
        (
            "m := mut i32 1, mk := fn () -> type ( type ( h := static pub fn () -> i32 ( \
             k := fn () -> i32 ( m ), k() ), g := static pub i32 h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        (
            format!(
                "{bump}, mk := fn () -> type ( type ( h := static pub fn () -> i32 ( \
                 k := fn () -> i32 ( bump() ), k() ), g := static pub i32 h() ) ), \
                 a := type mk(), b := type mk(), c"
            ),
            2,
        ),
        (
            "m := mut i32 1, mk := fn () -> type ( type ( h := static pub fn () -> i32 ( \
             inner := type ( k := static pub fn () -> i32 ( m ) ), inner.k() ), \
             g := static pub i32 h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            12,
        ),
        // The address of what a bracket gives.
        (
            "h := fn (d := i32) -> i32 ( y := mut i32 5, t := type ( p := static pub &(y) ), \
             y = y + d, t.p@ ), w := fn () -> i32 ( pad := i32 1, h(2) ), h(1) * 10 + w()"
                .to_string(),
            67,
        ),
        (
            "h := fn (d := i32) -> i32 ( y := mut i32 5, t := type ( p := static pub &(y) ), \
             t.p@ = 40 + d, y ), w := fn () -> i32 ( pad := i32 1, h(2) ), h(1) * 100 + w()"
                .to_string(),
            4142,
        ),
        // A range after `for` with no loop variable is read.
        (
            "lo := mut i32 0, mk := fn () -> type ( type ( h := static pub fn () -> i32 ( \
             s := mut i32 0, for lo..3 ( s = 7 ), s ), g := static pub i32 h() ) ), \
             a := type mk(), lo = 5, b := type mk(), a.g * 10 + b.g"
                .to_string(),
            70,
        ),
        // A call that gives a record hands its callee's effect on.
        (
            "c := mut i32 0, P := type ( a := pub i32, b := pub i32 ), \
             f := fn () -> i32 ( k := fn () -> P ( c = c + 1, P(1, 2) ), r := k(), r.a ), \
             mk := fn () -> type ( type ( g := static pub i32 f() ) ), \
             a := type mk(), c = 0, b := type mk(), c"
                .to_string(),
            1,
        ),
    ];
    for (src, want) in cases {
        assert_eq!(run_in_pass(&src), want, "{src}");
    }
    // The functions a held type calls, compiled.
    let compiled = [
        (
            "c := mut i32 0, w := type ( x := pub i32, free := static pub fn () -> void ( \
             c = c + 1 ) ), f := fn () -> i32 ( a := w(1), 5 ), f.compile(), \
             mk := fn () -> type ( type ( g := static pub i32 f() ) ), \
             p := type mk(), q := type mk(), c",
            2,
        ),
        (
            "m := mut i32 1, T := type ( h := static pub fn () -> i32 ( m ) ), T.h.compile(), \
             mk := fn () -> type ( type ( al := static pub type T, g := static pub i32 al.h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g",
            12,
        ),
        (
            "m := mut i32 1, T := type ( h := static pub fn () -> i32 ( m ) ), T.h.compile(), \
             mk := fn () -> type ( type ( g := static pub i32 (T).h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 10 + b.g",
            12,
        ),
        (
            "m := mut i32 1, T := type ( x := pub i32, h := static pub fn () -> i32 ( m + x ) ), \
             T.h.compile(), mk := fn () -> type ( type ( g := static pub i32 T(10).h() ) ), \
             a := type mk(), m = 2, b := type mk(), a.g * 100 + b.g",
            1112,
        ),
        (
            "lo := mut i32 0, f := fn () -> i32 ( s := mut i32 0, for lo..3 ( s = 7 ), s ), \
             f.compile(), mk := fn () -> type ( type ( g := static pub i32 f() ) ), \
             a := type mk(), lo = 5, b := type mk(), a.g * 10 + b.g",
            70,
        ),
        (
            "c := mut i32 0, P := type ( a := pub i32, b := pub i32 ), \
             f := fn () -> i32 ( k := fn () -> P ( c = c + 1, P(1, 2) ), r := k(), r.a ), \
             f.compile(), mk := fn () -> type ( type ( g := static pub i32 f() ) ), \
             a := type mk(), c = 0, b := type mk(), c",
            1,
        ),
    ];
    for (src, want) in compiled {
        assert_eq!(run_in_pass(src), want, "{src}");
    }
}

/// A held `type ( … )` with a function written in it is keyed by its contents and the place its
/// bracket is written, by the seed's own `type` and by identities/type.logos's alike, so every
/// build of `mk`'s body is one type, and so is the type written inside it (›Every type is minted
/// by its contents through `type_mints`; the place a `type ( … )` is written gives it its
/// identity‹ [[R383]]).
#[test]
fn a_type_with_a_function_written_in_it_is_one_type_at_every_build_where_it_is_written() {
    let src = "same := fn (x := type, y := type) -> i32 ( if x == y ( 1 ) else ( 0 ) ),\n\
               mk := fn () -> type (\n    type (\n        \
               inner := static pub type ( h := static pub fn () -> i32 ( 1 ) ),\n        \
               g := static pub i32 inner.h()\n    )\n),\n\
               a := type mk(),\nb := type mk(),\n\
               same(mk(), mk()) * 100 + same(a.inner, b.inner) * 10 + same(a, b)";
    assert_eq!(run_in_pass(src), 111, "the seed's `type`");
    assert_eq!(after_start(&[src]), vec![Ok(111)], "type.logos's `type`");
}

/// A start file's `type` parse gives each field its byte as identities/type.logos does,
/// `tape[1].dyads[k].rhs = offset (at * 8) f.rhs`, `at` a `mut` local: the write lands in the
/// field's line, which the parse reads back before it writes `size_bytes`, and so does
/// identities/type.logos's (›Inside a type body, where a field starts is its `offset N` relation,
/// counted in bits: `a := offset 8 mut i32`‹ [[R385]], ›Reading a path runs nothing‹ [[R273]]).
#[test]
fn a_start_file_s_type_parse_writes_each_field_s_byte_into_its_line() {
    let written = |bits: &str, read: &str| {
        type_written_by(&format!(
            "    parse_rank := static pub f64 fn.parse_rank,\n    associativity := static pub right,\n    \
             parse := static pub fn (tape := parsing_tape) -> void! (\n        \
             if tape[1]:type == scope (\n            tape[0].type = type,\n            \
             at := mut u64 0,\n            for k in 0..tape[1].dyads.size (\n                \
             f := dyad tape[1].dyads[k],\n                \
             tape[1].dyads[k].rhs = offset {bits} f.rhs,\n                at = at + 4\n            ),\n            \
             if (dyad tape[1].dyads[1]).rhs is offset {read} (\n                \
             tape[0].size_bytes = at\n            ) else (\n                \
             tape[0].size_bytes = at + 1\n            ),\n            \
             tape[0].body = tape[1],\n            tape[0].align_bytes = 4\n        ),\n        \
             tape.is_constructed[0] = true,\n        tape.remove(1)\n    ),"
        ))
    };
    let declared = "pt := type ( a := pub i32, b := pub i32 ), ";
    let programs = [format!("{declared}pt.size_bytes"), format!("{declared}v := pt (3, 4), v.b")];
    let programs = programs.map(|p| &*p.leak());
    for (bits, read, gives) in [
        ("(at * 8)", "32", Ok(vec![Ok(8), Ok(4)])),
        ("32", "32", Ok(vec![Ok(8), Ok(4)])),
        ("(at * 8)", "0", Ok(vec![Ok(9), Ok(4)])),
    ] {
        assert_eq!(after_start_file(written(bits, read), &programs), gives, "{bits} {read}");
    }
    assert!(carried::TYPE.source.contains("tape[1].dyads[k].rhs = offset (at * 8) f.rhs"));
    assert_eq!(after_start(&programs), vec![Ok(8), Ok(4)]);
}

/// ›An `if` body needs no brackets‹ [[R265]]; ›A call stays a call in a condition, and `while`
/// reads as `if`‹ [[R266]].
#[test]
fn a_bare_arm_refused_at_its_first_word_gives_the_refusal_its_bracket_gives() {
    let raises = "error.empty := «e», f := fn (x := mut i32) -> i32! ( ";
    let leaves = "box := type ( ptr := pub mut own @ mut i32 ?, \
        free := static pub fn () -> void ( ptr.free() ), \
        take := pub static fn (c := bool) -> i32 ( x := move ptr@, ";
    let arms = [
        (raises, "if x == 0 ", "error.nope «a»", ", x ), 0"),
        (raises, "if x == 0 ( 1 ) else ", "error.nope «a»", " ), 0"),
        (raises, "while x == 0 ", "error.nope «a»", ", x ), 0"),
        (raises, "if true ", "error.nope «a»", ", x ), 0"),
        (leaves, "if c ", "return x", ", ptr = (alloc 1 of mut i32 0).value, x ) ), 0"),
    ];
    for (head, control, arm, tail) in arms {
        let bare = script_parse_err(&format!("{head}{control}{arm}{tail}"));
        let bracketed = script_parse_err(&format!("{head}{control}( {arm} ){tail}"));
        assert_ne!(bare, ParseError::Empty, "{control}{arm}");
        assert_eq!(bare, bracketed, "{control}{arm}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// a bracket is paired with its closer once, so the brackets nested in a held one are not walked
/// again each time a bracket around them is read.
#[test]
fn a_bracket_nested_in_held_ones_is_paired_once() {
    type Program = fn(usize) -> String;
    // Each nest with the tokens one level of it adds.
    let nests: [(&str, usize, Program); 4] = [
        ("type", 7, |n| {
            let s = (0..n).fold("b := pub mut i32".to_owned(), |s, _| {
                format!("k := pub static type ( {s} )")
            });
            format!("x := type ( {s} ), 1")
        }),
        ("union", 11, |n| {
            let s = (0..n).fold("a := mut i32".to_owned(), |s, _| {
                format!("a := mut union ( {s}, b := mut f64 )")
            });
            format!("x := type union ( {s}, b := mut f64 ), v := mut x, v.b = 1.5, 1")
        }),
        ("plain", 2, |n| format!("x := {}i32 1{}, x", "( ".repeat(n), " )".repeat(n))),
        ("fn", 13, |n| {
            let s = (1..=n)
                .rev()
                .fold("1".to_owned(), |s, k| format!("g{k} := fn () -> i32 ( {s} ), g{k}()"));
            format!("g0 := fn () -> i32 ( {s} ), g0()")
        }),
    ];
    on_work_stack(move || {
        let steps = || crate::parse::PAIRING_STEPS.with(|n| n.get());
        // The start files' brackets add the same steps at every depth, so the depths' difference is
        // what the nest walked: its tokens stepped over once.
        let grown: Vec<(&str, usize, usize)> = nests
            .into_iter()
            .map(|(nest, tokens, program)| {
                let [shallow, deep] = [50, 400].map(|n| {
                    let before = steps();
                    assert_eq!(run_in_pass(&program(n)), 1, "{nest} {n}");
                    steps() - before
                });
                (nest, tokens * (400 - 50), deep - shallow)
            })
            .collect();
        assert!(
            grown.iter().all(|&(_, tokens, steps)| steps <= tokens),
            "(nest, tokens added, steps added): {grown:?}"
        );
        let fns = nests[3].2(400);
        let compiled = format!("{}, g0.compile(), g0()", fns.trim_end_matches(", g0()"));
        assert_eq!(run_in_pass(&compiled), 1);
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// which open scope holds a place, and at which item of its exit list, is read, so a line that
/// gives or assigns a held name through a bracket costs the same after 400 held names as after 50.
#[test]
fn which_item_holds_a_place_is_read_not_searched() {
    type Lines = fn(usize) -> String;
    let doors: [(&str, Lines); 2] = [
        ("assign", |i| format!("p{i} := mut bag ({i}), (p{i}) = bag ({i}), ")),
        ("give", |i| format!("p{i} := bag ({i}), x{i} := (p{i}).n, ")),
    ];
    let places = [
        ("body", "f := fn () -> i32 ( ", "1 ), f()"),
        ("compiled body", "f := fn () -> i32 ( ", "1 ), f.compile(), f()"),
        ("top", "", "1"),
    ];
    on_work_stack(move || {
        let bag = "bag := type ( n := pub mut i32, free := static pub fn () -> void ( n = 0 ) ), ";
        let steps = || crate::parse::HOLD_STEPS.with(|n| n.get());
        // The start files hold the same names at every count, so the counts' difference is what
        // the added names cost: a few keys looked up in each open scope, where a search from the
        // first item steps over every name held before.
        let per_name = 8;
        let mut grown = Vec::new();
        for (door, lines) in doors {
            for (place, head, tail) in places {
                let [few, many] = [50, 400].map(|n| {
                    let lines: String = (0..n).map(lines).collect();
                    let before = steps();
                    assert_eq!(
                        run_in_pass(&format!("{bag}{head}{lines}{tail}")),
                        1,
                        "{door} {place} {n}"
                    );
                    steps() - before
                });
                grown.push((door, place, many - few));
            }
        }
        assert!(
            grown.iter().all(|&(_, _, steps)| steps <= per_name * (400 - 50)),
            "(door, place, steps added by 350 names): {grown:?}"
        );
    });
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// held line starts a run from the pairs its last run walked, and reads with them what a run that
/// walks it first reads: after a spelling declared between the two that crosses its bracket, when
/// reached from scopes that declare such a spelling or not, and when it declares such spellings in
/// a bracket of its own, which leave with it.
#[test]
fn a_held_line_reads_with_the_pairs_it_kept_as_with_none() {
    let f = "pick := fn (n := i32 ?) -> type ( if n > 0 (i64) else (i32) ), \
        f := fn (n := i32 ?) -> i64 ( u := type pick(n), x := u (2 + 3), i64 x )";
    let between = "lex «3)» := i64 40, b := f(1), b";
    assert_eq!(
        run_in_pass_result(&format!("{f}, a := f(1), {between}")),
        run_in_pass_result(&format!("{f}, {between}")),
    );
    let spelt = "b := ( lex «3)» := i64 40, f(1) )";
    for src in
        [format!("{f}, a := f(1), {spelt}, a + b"), format!("{f}, {spelt}, a := f(1), a + b")]
    {
        assert_eq!(run_in_pass(&src), 10, "{src}");
    }
    let read = "pick := fn (n := i32 ?) -> type ( if n > 0 (i64) else (i32) ), \
        lex «q)» := i64 7, lex «(r» := i64 5, \
        f := fn (n := i32 ?) -> i64 ( u := type pick(n), x := u ( q) + (r ), i64 x ), \
        a := f(1), b := f(1), a + b";
    assert_eq!(run_in_pass(read), 24);
    let own = "r := i64 1, q := i64 2, \
        pick := fn (n := i32 ?) -> type ( if n > 0 (i64) else (i32) ), \
        f := fn (n := i32 ?) -> i64 ( u := type pick(n), x := u ( ( \
            g := fn () -> i64 ( (r + q) ), lex «(r» := i64 5, lex «q)» := i64 7, g() \
        ) ), i64 x ), a := f(1), b := f(1), a + b";
    assert_eq!(run_in_pass(own), 6);
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// nest that declares a spelling before each inner bracket, met deeper in or not, is walked once.
#[test]
fn a_symbol_declared_in_a_bracket_lexes_again_only_the_tokens_it_cuts() {
    fn nest(n: usize, each: &str, inner: String) -> String {
        let s = (1..=n).rev().fold(inner, |s, k| format!("( lex «+{k}» := i32 1, {each}{s} )"));
        format!("x := {s}, x")
    }
    type Program = fn(usize) -> (String, i64);
    // Each nest with the steps one level of it adds: 8 tokens for `lex «+k» := i32 1,` and the
    // inner bracket's opener and closer; the tokens it writes besides, a `+k` among them walked
    // as `+` and `k` before it is declared; and one for each token a level's spelling cuts
    // otherwise, lexed again.
    let nests: [(&str, usize, Program); 4] = [
        ("plain", 8, |n| (nest(n, "", "i32 1".into()), 1)),
        ("a `+` at each level", 15, |n| (nest(n, "a := i32 1 + 1, ", "i32 1".into()), 1)),
        ("a `+1` at each level", 14, |n| (nest(n, "a := +1, ", "i32 1".into()), 1)),
        ("each `+k` innermost", 12, |n| {
            let line = (2..=n).fold("+1".to_owned(), |s, k| format!("{s} + +{k}"));
            (nest(n, "", line), n as i64)
        }),
    ];
    // A spelling of a written rank, met at each level, where it loses (›Every spelling has a
    // `lex_rank`; rank first, then length‹ [[R253]]).
    let rows = ["", "lex «1,» := type (lex_rank = -0.5), "];
    for (name, tokens, program) in nests {
        for above in rows {
            // Each run on a thread of its own, which counts its steps alone.
            let [shallow, deep] = [50, 400].map(|n| {
                let (src, value) = program(n);
                let src = format!("{above}{src}");
                on_work_stack(move || {
                    assert_eq!(run_in_pass(&src), value, "{src}");
                    crate::parse::PAIRING_STEPS.with(|n| n.get())
                })
            });
            let grown = deep - shallow;
            assert!(grown <= tokens * (400 - 50), "{name}, {above:?}: {shallow} then {deep} steps");
        }
        let (src, value) = program(50);
        let src = format!("{}f := fn () -> i32 ( {src} ), f.compile(), f()", rows[1]);
        assert_eq!(on_work_stack(move || run_in_pass(&src)), value, "{name}, compiled");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// rank written in a bracket walked before makes `q` win over `q+` (›Every spelling has a
/// `lex_rank`; rank first, then length‹ [[R253]]), so the `q+` deep in a nest there is lexed again
/// shorter, and the nest is still walked once.
#[test]
fn a_token_lexed_again_shorter_keeps_the_brackets_around_it() {
    let nest = |n: usize| format!("{}i32 ( q+2 ){}", "( ".repeat(n), " )".repeat(n));
    // The inner bracket's opener and closer.
    let tokens = 2;
    let [shallow, deep] = [50, 400].map(|n| {
        let src = format!(
            "lex «q+» := type, q := i32 1, w := ( q.:lex_rank = 1, x := {}, x ), w",
            nest(n)
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 3, "{src}");
            crate::parse::PAIRING_STEPS.with(|n| n.get())
        })
    });
    assert!(deep - shallow <= tokens * (400 - 50), "{shallow} then {deep} steps");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a fold asks of a function is kept, so the names asked of grow with the functions a `run`
/// reaches and not with the operations over literals that run it. Each run on a thread of its own.
#[test]
fn operations_over_literals_ask_each_function_their_run_reaches_once() {
    let chain: fn(usize) -> (String, String) = |k| {
        let rest = (1..k).map(|i| {
            format!(
                "step_{i} := fn (a := i32) -> i32 ( if a == 0 ( step_{}(a) ) else ( a ) ), ",
                i - 1
            )
        });
        let first = "step_0 := fn (a := i32) -> i32 ( a ), ".to_string();
        (first + &rest.collect::<String>(), format!("step_{}(lhs)", k - 1))
    };
    let apart: fn(usize) -> (String, String) = |k| {
        let functions = (0..k).map(|i| format!("step_{i} := fn (a := i32) -> i32 ( a ), "));
        let calls: Vec<String> = (0..k).map(|i| format!("step_{i}(lhs)")).collect();
        (functions.collect(), calls.join(" + "))
    };
    for (shape, program, gives) in [("chain", chain, false), ("apart", apart, true)] {
        let asked = |n: usize, k: usize| {
            let (functions, run) = program(k);
            let operations: String = (0..n).map(|i| format!("a{i} := 1 q 2, ")).collect();
            let src = format!(
                "{functions}plus := type ( lhs := pub i32, rhs := pub i32, \
                 output_type := static pub type i32, run := static pub fn () -> output_type ( {run} ) ), \
                 q := type ( parse_rank := static pub 50, \
                 parse := static pub fn (tape := parsing_tape) -> void! ( \
                 tape[0].type = plus, tape[0].lhs = tape[-1], tape[0].rhs = tape[1], \
                 tape.is_constructed[0] = true, tape.remove(1), tape.remove(-1) ) ), \
                 {operations}a{}",
                n - 1
            );
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), if gives { k as i64 } else { 1 }, "{src}");
                crate::parse::SAME_RUN_READS.with(|reads| reads.get())
            })
        };
        let (few, more) = (asked(50, 50), asked(50, 100));
        assert!(few >= 50, "{shape}: {few} names asked of 50 functions");
        assert!(more - few <= 2 * (100 - 50), "{shape}: {few} then {more}");
        assert_eq!(asked(200, 50), few, "{shape}: more operations");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// name declared in each of many brackets, under a spelling ranked off its default that starts as
/// the name does (›Every spelling has a `lex_rank`; rank first, then length‹ [[R253]]), visits the
/// kept starts it may cut, not every start that shares its first bytes. Each run on a thread of
/// its own.
#[test]
fn a_name_declared_in_each_bracket_visits_only_the_starts_it_may_cut() {
    struct Row {
        name: &'static str,
        /// The first byte of the spelling ranked off its default.
        first: char,
        bracket: fn(usize) -> String,
        /// What follows the brackets.
        after: String,
        /// The starts one bracket keeps, each visited again whenever the keys widen.
        starts: usize,
        /// The longest name, which the keys widen to hold.
        longest: usize,
        /// The starts of names in one bracket, each marked when first met and again once lexed
        /// again.
        named: usize,
        /// The names one bracket declares, each a change that visits, besides the starts it
        /// marks, the first key of each run of word bytes it steps over and the key that ends it.
        changes: usize,
    }
    let same: fn(usize) -> String = |_| "( xval := i32 1, y := xval + 1 ), ".into();
    let rows = [
        Row {
            name: "names sharing their first 20 bytes",
            first: 'c',
            bracket: |i| {
                format!("( configuration_value_{i} := i32 1, y := configuration_value_{i} + 1 ), ")
            },
            after: String::new(),
            starts: 11,
            longest: "configuration_value_400".len(),
            named: 2,
            changes: 1,
        },
        Row {
            name: "the same name",
            first: 'x',
            bracket: same,
            after: String::new(),
            starts: 11,
            longest: 4,
            named: 2,
            changes: 1,
        },
        Row {
            name: "a name that begins another",
            first: 'a',
            bracket: |_| "( a1 := i32 1, a12 := i32 2, y := a12 + a1 ), ".into(),
            after: String::new(),
            starts: 15,
            longest: 3,
            named: 4,
            changes: 2,
        },
        Row {
            name: "a name, and in each bracket another it begins",
            first: 'c',
            bracket: |i| format!("( cfg := i32 1, cfg_{i} := i32 2, y := cfg + cfg_{i} ), "),
            after: String::new(),
            starts: 15,
            longest: "cfg_400".len(),
            named: 4,
            changes: 2,
        },
        Row {
            name: "the same name, then names each a byte longer, up to 160",
            first: 'x',
            bracket: same,
            after: (17..=160).map(|len| format!("( {} := i32 1 ), ", "x".repeat(len))).collect(),
            starts: 11,
            longest: 160,
            named: 2,
            changes: 1,
        },
    ];
    // The keys start 16 bytes wide and at least double whenever a longer lead comes: at most
    // log₂ of the longest name over 16 times.
    let widenings =
        |longest: usize| (longest + 1).div_ceil(16).next_power_of_two().ilog2() as usize;
    type Place = (&'static str, fn(&str) -> String);
    let places: [Place; 2] = [
        ("at the top", |brackets| format!("{brackets}( 1 )")),
        ("in a compiled fn's body", |brackets| {
            format!("f := fn () -> i32 ( {brackets}( 1 ) ), f.compile(), f()")
        }),
    ];
    let mut grown = Vec::new();
    for row in &rows {
        let each = row.starts * widenings(row.longest) + 2 * row.named + 5 * row.changes;
        for (place, program) in places {
            let [shallow, deep] = [50, 400].map(|n| {
                let brackets: String = (1..=n).map(row.bracket).collect();
                let src = format!(
                    "lex «{}+» := type (lex_rank = -0.5), {}",
                    row.first,
                    program(&format!("{brackets}{}", row.after))
                );
                on_work_stack(move || {
                    assert_eq!(run_in_pass(&src), 1, "{src}");
                    crate::parse::CUT_VISITS.with(|n| n.get())
                })
            });
            grown.push((row.name, place, deep - shallow, each * (400 - 50)));
        }
    }
    assert!(
        grown.iter().all(|&(.., visited, bound)| visited <= bound),
        "(row, place, visits added, bound): {grown:#?}"
    );
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// rank written as a line runs, interpreted or compiled, tells the reader which spelling moved, so
/// a nest below it is still walked once. Each depth on a thread of its own.
#[test]
fn a_rank_written_as_a_line_runs_keeps_the_pairs_it_cannot_cut() {
    let nest = |n: usize| format!("{}i32 1{}", "( ".repeat(n), " )".repeat(n));
    // The inner bracket's opener and closer.
    let tokens = 2;
    let rows = [
        "",
        "q := i32 2, q.:lex_rank = 1, ",
        "f := fn () -> i32 ( q := i32 2, q.:lex_rank = 1, q ), f.compile(), y := f(), ",
    ];
    for above in rows {
        let [shallow, deep] = [50, 400].map(|n| {
            let src = format!("{above}x := {}, x", nest(n));
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                crate::parse::PAIRING_STEPS.with(|n| n.get())
            })
        });
        assert!(deep - shallow <= tokens * (400 - 50), "{above:?}: {shallow} then {deep} steps");
    }
}

/// The pairs kept for a text are that text's own: code a `macro` places is read in its own text,
/// so its brackets never take the closer of a bracket of the program that starts at the same byte.
/// The outer name's length moves the outer bracket over the bytes of the placed ones.
#[test]
fn code_a_macro_places_pairs_its_own_brackets() {
    for k in 1..=24 {
        let src = format!(
            "v{} := ( 1 ), t := type ( a := pub u8, macro if true ( inline «f := pub static fn (x := u8) -> u8 ( x )» ) ), t.f(3)",
            "x".repeat(k)
        );
        assert_eq!(run_in_pass(&src), 3, "{src}");
    }
}

/// ›Every name of a scope is seen from anywhere in it; written order counts in four cases only‹
/// [[R372]]: a symbol cuts the text below its declaration though a bracket around both was paired
/// before it was declared, and cuts it no more once it is moved.
#[test]
fn a_symbol_cuts_the_brackets_below_it_in_its_bracket() {
    let symbols = "lex «q)» := i32 7, lex «(r» := i32 5";
    let moved = "q := i32 1, r := i32 2, \
        w := ( b := move (r, a := move q), z := i32 ( q) + (r ), z ), w";
    let rows = [
        ("f := fn () -> i32 ( q) + (r ), f()", 12),
        ("f := fn () -> i32 ( q) + (r ), f.compile(), f()", 12),
        ("y := i32 ( if false ( q) + (r ) else ( 3 ) ), y", 3),
        ("f := fn () -> i32 ( if false ( q) + (r ) else ( 3 ) ), f.compile(), f()", 3),
        ("t := type ( v := static pub i32 ( q) + (r ) ), t.v", 12),
    ];
    for (lines, value) in rows {
        for src in [format!("x := ( {symbols}, {lines} ), x"), format!("{symbols}, {lines}")] {
            assert_eq!(run_in_pass(&src), value, "{src}");
        }
    }
    // In a block alone: the test's top level is the start's scope, whose names no `move` ends.
    let src = format!("x := ( {symbols}, {moved} ), x");
    assert_eq!(run_in_pass(&src), 3, "{src}");
}

/// ›Every spelling has a `lex_rank`; rank first, then length‹ [[R253]]: below a written rank, a
/// plain word declared in a bracket, or a rank written as a line runs, interpreted or compiled,
/// cuts the text below it though a bracket around both was paired before. A rank written back to
/// its default cuts a bracket paired while it stood off it, where no walk meets a rank off its
/// default to drop the pairs: the write on each tier tells the reader, the rank having gone up on
/// the other. Every rank the reader meets was marked by its write, so it never stops keeping
/// pairs. Each row on a thread of its own, which no row before it has met a rank on.
#[test]
fn a_written_rank_cuts_the_brackets_paired_before_it() {
    let ranked = "lex «q)» := type (lex_rank = -0.5), lex «p(» := type (lex_rank = -0.5)";
    let words = "q := i32 1, p := fn () -> i32 ( 2 )";
    let symbols = "lex «q)» := i32 7, lex «p(» := i32 5";
    let (up, back) = ("q.:lex_rank = 1, p.:lex_rank = 1", "q.:lex_rank = 0, p.:lex_rank = 0");
    let rows = [
        (format!("{ranked}, w := ( {words}, a := i32 ( q) + p( ), a ), w"), 3),
        (format!("{ranked}, f := fn () -> i32 ( {words}, ( q) + p( ) ), f()"), 3),
        (format!("{ranked}, f := fn () -> i32 ( {words}, ( q) + p( ) ), f.compile(), f()"), 3),
        (
            format!(
                "{ranked}, w := ( {words}, y := i32 ( if true ( ( q) + p( ) ) else ( 0 ) ), y ), w"
            ),
            3,
        ),
        (
            format!(
                "lex «q)» := type, lex «p(» := type, {words}, {up}, \
                 w := ( a := i32 ( q) + p( ), a ), w"
            ),
            3,
        ),
        (
            format!(
                "lex «q)» := type, lex «p(» := type, {words}, \
                 g := fn () -> void ( {up} ), g.compile(), g(), \
                 w := ( a := i32 ( q) + p( ), a ), w"
            ),
            3,
        ),
        (
            format!(
                "{symbols}, {words}, {up}, g := fn () -> void ( {back} ), g.compile(), \
                 w := ( g(), v := ( a := i32 ( q) + p( ), a ), v ), w"
            ),
            12,
        ),
        (
            format!(
                "{symbols}, {words}, f := fn () -> void ( {up} ), f.compile(), f(), \
                 w := ( {back}, v := ( a := i32 ( q) + p( ), a ), v ), w"
            ),
            12,
        ),
    ];
    for (src, value) in rows {
        let shown = src.clone();
        let (gave, kept) =
            on_work_stack(move || (run_in_pass(&src), crate::regex_trie::cut_changes().is_some()));
        assert_eq!(gave, value, "{shown}");
        assert!(kept, "{shown}: the reader met a rank no write marked");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// spelling declared again in each bracket of a nest, of the rank and role of the one it shadows,
/// cuts no text otherwise, so the nest is walked once: each level's starts once, and neither the
/// reader's visits nor the changes it is told grow with the depth. Each run on a thread of its own.
#[test]
fn a_spelling_declared_again_in_each_bracket_as_it_cuts_walks_the_nest_once() {
    // Each level's line, with the starts the level keeps: its tokens and its closer.
    let rows = [("lex «%» := i32 1, a := %, ", 12), ("lex «+k» := i32 1, a := i32 1 + 1, ", 15)];
    type Place = (&'static str, fn(&str) -> String);
    let places: [Place; 2] = [
        ("at the top", |nest| format!("x := {nest}, x")),
        ("in a compiled fn's body", |nest| {
            format!("f := fn () -> i32 ( x := {nest}, x ), f.compile(), f()")
        }),
    ];
    let levels = 400 - 50;
    for (line, starts) in rows {
        for (place, program) in places {
            let [shallow, deep] = [50, 400].map(|n| {
                let src =
                    program(&format!("{}i32 1{}", format!("( {line}").repeat(n), " )".repeat(n)));
                on_work_stack(move || {
                    assert_eq!(run_in_pass(&src), 1, "{src}");
                    (
                        crate::parse::PAIRING_STEPS.with(|n| n.get()),
                        crate::parse::CUT_VISITS.with(|n| n.get()),
                        crate::regex_trie::cut_changes(),
                    )
                })
            });
            let shown = format!("{line:?} {place}: {shallow:?} then {deep:?}");
            assert!(deep.0 - shallow.0 <= starts * levels, "steps, {shown}");
            assert!(deep.1 - shallow.1 <= levels, "visits, {shown}");
            assert_eq!(deep.2, shallow.2, "changes, {shown}");
        }
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: in a
/// nest of brackets that each declare a name, a closed bracket keeps where its value moves out and
/// what its lines give, so the visits of the drop walk, of the walk over what its lines make and of
/// the walk over its lines grow with the depth, not with its square, whether the innermost value is
/// a number, a value with a `free` or one its line ends. Each run on a thread of its own.
#[test]
fn a_nest_of_brackets_each_declaring_a_name_reads_each_bracket_once() {
    let bag = "bag := type ( n := pub mut i32 ?, free := static pub fn () -> void ( n = 0 ) )";
    // The innermost value, and what the program reads of the nest's.
    let rows = [("i32 1", "x"), ("bag(1)", "x.n"), ("bag(1).n + 0", "x")];
    type Place = (&'static str, fn(&str, &str, &str) -> String);
    let places: [Place; 2] = [
        ("at the top", |bag, nest, read| format!("{bag}, x := {nest}, {read}")),
        ("in a compiled fn's body", |bag, nest, read| {
            format!("{bag}, f := fn () -> i32 ( x := {nest}, {read} ), f.compile(), f()")
        }),
    ];
    let levels = 400 - 50;
    for (inner, read) in rows {
        for (place, program) in places {
            let [shallow, deep] = [50, 400].map(|n| {
                let nest = format!("{}{inner}{}", "( a := i32 1, ".repeat(n), " )".repeat(n));
                let src = program(bag, &nest, read);
                on_work_stack(move || {
                    assert_eq!(run_in_pass(&src), 1, "{src}");
                    (
                        super::drop_model::MOVED_OUT_VISITS.with(|n| n.get()),
                        super::drop_model::MAKES_VISITS.with(|n| n.get()),
                        super::flow::FLOW_VISITS.with(|n| n.get()),
                    )
                })
            });
            let shown = format!("{inner} {place}: {shallow:?} at 50 levels, then {deep:?} at 400");
            assert!(deep.0 - shallow.0 <= 64 * levels, "drop walk, {shown}");
            assert!(deep.1 - shallow.1 <= 64 * levels, "what lines make, {shown}");
            assert!(deep.2 - shallow.2 <= 64 * levels, "lines, {shown}");
        }
    }
}

/// ›A last value moves out‹ [[R66]]: a map a function only borrows is copied where the function
/// hands it on and nowhere after, so a name takes the copy it was handed, and a read that goes on
/// along the path copies none.
#[test]
fn a_map_a_function_hands_on_is_copied_once() {
    let made = |body: &str| {
        let src = format!(
            "h := type hashmap i32 -> i32, e := mut h, e.set(1, 1), a := array mut h [e], \
             same := fn (m := h) -> h ( m ), at_one := fn (m := h) -> i32 ( m[1] ), {body}"
        );
        let (mut store, mut trie, core) = new_core();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut p = Parser::new(&src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
        p.read_lines(crate::parse::LinesEnd::TextEnd).unwrap();
        assert_eq!(p.finish().unwrap().expect("the program gives a value").1, 1, "{src}");
        p.end_tail().unwrap();
        drop(p);
        store.sides().unwrap().tables.len()
    };
    let each = |read: &str| made(&format!("n := mut i32 0, for i in 0..9 ( n = {read} ), n"));
    assert_eq!(each("a[0][1]"), each("e[1]"), "a read in a loop");
    let before = made("e[1]");
    for (body, copies) in [
        ("a[0][1]", 0),
        ("at_one(e)", 0),
        ("at_one(a[0])", 1),
        ("at_one(same(e))", 1),
        ("x := e, x[1]", 1),
        ("x := a[0], x[1]", 1),
        ("x := same(e), x[1]", 1),
    ] {
        assert_eq!(made(body) - before, copies, "{body}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// `parse` that writes a side of each line of a bracket has what the lines make read off them in
/// step with the lines, not with the writes times the lines. Each run on a thread of its own.
#[test]
fn a_parse_that_writes_each_line_has_them_read_in_step_with_them() {
    let program = |lines: usize, call: &str| {
        let made: String =
            (0..lines).map(|i| format!("x{i} := bag({i}).n + 1, ")).collect::<Vec<_>>().concat();
        format!(
            "bag := type ( n := pub mut i32 ?, free := static pub fn () -> void ( n = 0 ) ), \
             s := type ( parse_rank := static pub fn.parse_rank, \
             associativity := static pub right, \
             parse := static pub fn (tape := parsing_tape) -> void! ( \
             for i in 0..{lines} ( tape[1].dyads[i].rhs = tape[1].dyads[0].rhs ), \
             tape[0] = tape[1], tape.is_constructed[0] = true, tape.remove(1) ) ), \
             f := fn () -> i32 ( s ( {made}x0 ) ), {call}f()"
        )
    };
    for call in ["", "f.compile(), "] {
        let [few, many] = [50, 400].map(|lines| {
            let src = program(lines, call);
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                super::drop_model::MAKES_VISITS.with(|n| n.get())
            })
        });
        assert!(many - few <= 64 * (400 - 50), "{call}: {few} visits at 50 lines, {many} at 400");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a line
/// that waits in a default is asked against the calls around the place its value is made, whatever
/// number of other places make one. Each run on a thread of its own.
#[test]
fn a_default_that_waits_is_asked_against_the_calls_around_its_place() {
    let program = |lines: usize| {
        let made: String =
            (0..lines).map(|i| format!("n{i} := kn(b, ( w := u, w.z )), ")).collect();
        format!(
            "bag := type ( x := pub mut i32, free := static pub fn () -> void ( x = 99 ) ), \
             b := mut bag (4), c := mut bag (5), \
             t := type ( y := pub mut i32, end := static pub fn () -> i32 ( c = bag (7), 1 ) ), \
             v := mut dyad (i32 1), v = t (1), g := fn (x := dyad) -> i32 ( x.end() ), \
             kn := fn (q := bag, n := i32) -> i32 ( q.x + n ), u := type ( z := pub i32 g(v) ), \
             {made}n0"
        )
    };
    let [few, many] = [10, 80].map(|lines| {
        let src = program(lines);
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 5, "{src}");
            crate::parse::USES_ASKED.with(|n| n.get())
        })
    });
    assert!(few > 0 && many <= 8 * few, "{few} uses asked at 10 lines, {many} at 80");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// default is asked once what it does, and lines of it that do the same are one thing it does, as
/// are defaults of one type that do the same, so a place that makes a value with them or reads a
/// field of it costs the same whatever number there is. Each run on a thread of its own.
#[test]
fn a_default_is_asked_once_what_it_does() {
    let program = |lines: usize, fields: usize, places: usize| {
        let lines = "m = m + k, m = g(o.s), m = g(a[0]), m = g(p@), \
                     q = bag (7), o.s = bag (7), a[0] = bag (7), "
            .repeat(lines);
        let default = format!("pub i32 (( m := mut i32 0, q := mut bag (0), {lines}1 ))");
        let defaults: String = (0..fields).map(|i| format!("z{i} := {default}, ")).collect();
        let bare = " + z0".repeat(places);
        let made: String = (0..places)
            .map(|i| format!("x{i} := t 3, s = ( w := t 3, 1 ), s = ( w := t, 1 ), s = v.z0, "))
            .collect();
        format!(
            "bag := type ( x := pub mut i32, free := static pub fn () -> void ( x = 99 ) ), \
             pt := type ( s := pub mut bag, free := static pub fn () -> void ( s.free() ) ), \
             o := mut pt, o.s = bag (2), a := mut vec mut bag [bag (3)], k := mut i32 1, \
             b := mut bag (4), p := &b, g := fn (q := bag) -> i32 ( q.x ), \
             t := type ( n := pub i32, {defaults}\
             get := static pub fn () -> i32 ( z0{bare} ), parse_rank := static pub 60, \
             parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = t, \
             tape[0].n = tape[1], tape.is_constructed[0] = true, tape.remove(1) ) ), \
             v := t 3, s := mut i32 0, {made}i32 1"
        )
    };
    let steps = |src: String| {
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 1, "{src}");
            super::default::DEFAULT_STEPS.with(|n| n.get())
        })
    };
    let [few, lines, fields] = [(2, 1), (12, 1), (2, 6)].map(|(lines, fields)| {
        let [once, often] = [1, 11].map(|places| steps(program(lines, fields, places)));
        often - once
    });
    assert!(few > 0);
    assert_eq!(few, lines, "ten more places, of a default of 14 lines and of one of 84");
    assert_eq!(few, fields, "ten more places, of a type of one such default and of one of six");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a chain of `else if` does is asked of each arm once, where a name at the top level takes its
/// value and where a field starts as it. Each run on a thread of its own.
#[test]
fn what_a_chain_of_else_if_does_is_asked_of_each_arm_once() {
    for place in ["w := {}, w", "t := type ( z := pub i32 ( {} ) ), w := t, w.z"] {
        let [few, many] = [50, 400].map(|arms| {
            let chain = format!("{}( i32 1 )", "if k == 0 ( i32 1 ) else ".repeat(arms));
            let src = format!("k := mut i32 1, {}", place.replace("{}", &chain));
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                super::drop_model::MOVED_OUT_VISITS.with(|n| n.get())
            })
        });
        let shown = format!("{place}: {few} visits at 50 arms, {many} at 400");
        assert!(many - few <= 128 * (400 - 50), "{shown}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// each arm of an `else if` chain gives is asked a bounded number of times where the arms make
/// values that own something, whoever takes the chain's value and whether an arm waits. Each run
/// on a thread of its own.
#[test]
fn what_a_chain_of_else_if_makes_is_asked_of_each_arm_once() {
    let start = "t := mut type i32, k := mut i32 1, \
                 bag := type ( n := pub mut i32, free := static pub fn () -> void ( n = 9 ) )";
    let given = "h := fn () -> bag ( {} ), z := h(), z.n";
    let default = "u := type ( z := pub {}, free := static pub fn () -> void ( z.free() ) ), \
                   v := u, v.z.n";
    let programs = [
        (given, "bag(i32 1)"),
        (given, "bag(t 1)"),
        ("z := mut {}, z.n", "bag(i32 1)"),
        (default, "bag(i32 1)"),
    ];
    for (place, arm) in programs {
        let [few, many] = [50, 400].map(|arms| {
            let chain =
                format!("{}( bag(i32 1) )", format!("if k == 0 ( {arm} ) else ").repeat(arms));
            let src = format!("{start}, {}", place.replace("{}", &chain));
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                super::drop_model::TEARDOWNS_ASKED.with(|n| n.get())
            })
        });
        let shown = format!("{place}, {arm}: {few} asked at 50 arms, {many} at 400");
        assert!(few > 0 && many - few <= 128 * (400 - 50), "{shown}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a type's defaults do is noted once for all the fields of that type. Each run on a thread of its
/// own.
#[test]
fn what_a_types_defaults_do_is_noted_once_for_its_fields() {
    let [few, many] = [10, 50].map(|fields| {
        let names: String = (0..50).map(|i| format!("k{i} := mut i32 1, ")).collect();
        let defaults: String = (0..50).map(|i| format!("a{i} := pub i32 k{i}, ")).collect();
        let fields: String = (0..fields).map(|i| format!("f{i} := pub t, ")).collect();
        let src = format!("{names}t := type ( {defaults}), u := type ( {fields}), v := u, v.f0.a0");
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 1, "{src}");
            super::default::DEFAULT_STEPS.with(|n| n.get())
        })
    });
    assert!(few > 0 && many - few <= 8 * (50 - 10), "{few} noted at 10 fields, {many} at 50");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a type's default does is told once to a default that makes values of it, whatever number, and
/// what stays inside a default is told to no code that runs it. Each run on a thread of its own.
#[test]
fn what_a_default_does_is_told_once_and_only_what_leaves_it() {
    let own = "m{} := mut i32 1, ";
    let ends = "b{} := mut bag (1), b{} = bag (2), ";
    let function = "g{} := fn () -> i32 ( m + 1 ), m = g{}(), ";
    let outside = "r{} := k{}, ";
    let made = "x{} := t0, ";
    let in_default = "u := type ( y := pub i32 (( {}1 )) ), w := u, w.y";
    let in_function = "f := fn () -> i32 ( {}1 ), f()";
    // A line that makes a value reads each name its default reads.
    let read_by_each = 16;
    let cases = [
        (own, made, in_default, 9),
        (own, made, in_function, 9),
        (own, "t{next} := type ( y := pub i32 (( a := t{}, a.y )) ), ", "{}w := t{last}, w.y", 9),
        (ends, made, in_default, 9),
        (function, made, in_default, 9),
        (function, made, in_function, 9),
        (outside, made, in_default, read_by_each),
    ];
    for (line, made, place, times_few) in cases {
        let [few, many] = [10, 80].map(|times| {
            let each = |text: &str| -> String {
                let nth = |i: usize| text.replace("{next}", &(i + 1).to_string());
                (0..times).map(|i| nth(i).replace("{}", &i.to_string())).collect()
            };
            let src = format!(
                "bag := type ( x := pub mut i32, free := static pub fn () -> void ( x = 9 ) ), \
                 {}t0 := type ( y := pub i32 (( m := mut i32 1, {}1 )) ), {}",
                each("k{} := mut i32 1, "),
                each(line),
                place.replace("{}", &each(made)).replace("{last}", &times.to_string()),
            );
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                super::default::DEFAULT_STEPS.with(|n| n.get())
            })
        });
        let shown = format!("{line}{made}{place}: {few} steps at 10, {many} at 80");
        assert!(few > 0 && many <= times_few * few, "{shown}");
    }
}

/// What this thread looked at so far for what the defaults of the values it made do: nodes of a
/// default, things one does, names and facts.
fn looked_at_for_defaults() -> usize {
    super::default::DEFAULT_STEPS.with(|n| n.get())
        + crate::parse::NAMES_CHECKED.with(|n| n.get())
        + crate::parse::FACT_STEPS.with(|n| n.get())
}

/// What is looked at ([`looked_at_for_defaults`]) to read what `program` gives for 20 and for 80 of
/// each thing, past what is for none of them. `program` is given what repeats a text, with its
/// number for each `{}`. Each run on a thread of its own.
fn looked_at(program: impl Fn(&dyn Fn(&str) -> String) -> String) -> [usize; 2] {
    let [none, few, many] = [0, 20, 80].map(|times| {
        let src = program(&|text| (0..times).map(|i| text.replace("{}", &i.to_string())).collect());
        on_work_stack(move || {
            assert_eq!(run_in_section(&src), 1, "{src}");
            looked_at_for_defaults()
        })
    });
    [few - none, many - none]
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: the
/// names that the functions a default calls read are joined once for all its values, whether the
/// functions only read or write too.
#[test]
fn what_the_functions_of_a_default_read_is_joined_once_for_its_values() {
    for place in ["{}", "f := fn () -> i32 ( {}1 ), z := f(), "] {
        for does in ["", "w = 1, "] {
            let [few, many] = looked_at(|each| {
                format!(
                    "w := mut i32 0, {}s := fn () -> i32 ( {}0 ), {}t := type ( y := pub i32 ({}1) ), \
                     {}v := t, v.y",
                    each("k{} := mut i32 0, "),
                    each("k{} + "),
                    each(&format!("g{{}} := fn () -> i32 ( {does}s() ), ")),
                    each("g{}() + "),
                    place.replace("{}", &each("x{} := t, ")),
                )
            });
            // Four times the values look at four times the names, and not through four times the
            // functions.
            assert!(few > 0 && many <= 10 * few, "{place} {does}: {few} for 20, {many} for 80");
        }
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// the defaults a node still holds do is joined once for all nodes that hold them all, and by
/// halves they share for nodes that each hold all but another one.
#[test]
fn what_the_defaults_a_node_holds_do_is_joined_once_for_its_type() {
    // A node made from `200` fills no field, and each other node one.
    for operand in ["200", "{}"] {
        for does in ["", "w = 1, "] {
            let [few, many] = looked_at(|each| {
                format!(
                    "w := mut i32 0, {}s := fn () -> i32 ( {}0 ), {}t := type ( n := pub i32, \
                     {}parse_rank := static pub 60, \
                     parse := static pub fn (tape := parsing_tape) -> void! ( tape[0].type = t, \
                     tape[0].n = tape[1], {}tape.is_constructed[0] = true, tape.remove(1) ) ), {}1",
                    each("k{} := mut i32 0, "),
                    each("k{} + "),
                    each(&format!("g{{}} := fn () -> i32 ( {does}s() ), ")),
                    each("y{} := pub mut i32 g{}(), "),
                    each("if tape[0].n == {} ( tape[0].y{} = i32 9 ), "),
                    each(&format!("x{{}} := t {operand}, ")),
                )
            });
            assert!(few > 0 && many <= 14 * few, "t {operand} {does}: {few} for 20, {many} for 80");
        }
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a default's function does is listed once for types that each make two of the one before, not once
/// for each path to it, and the store grows with the types. Each run on a thread of its own.
#[test]
fn what_a_default_does_is_listed_once_whatever_paths_lead_to_it() {
    for (does, default) in [
        ("s := static mut i32 1, s", "h()"),
        ("m", "h()"),
        ("m", "m"),
        ("m = 1, 1", "h()"),
        ("b = bag (2), 1", "h()"),
        ("g(& b), 1", "h()"),
    ] {
        let [none, few, many] = [0, 8, 16].map(|levels| {
            let types: String = (1..=levels)
                .map(|i| {
                    let makes = |w: &str| format!("{w} := pub i32 (( {w} := t{}, {w}.a ))", i - 1);
                    format!("t{i} := type ( {}, {} ), ", makes("a"), makes("b"))
                })
                .collect();
            let src = format!(
                "bag := type ( x := pub mut i32, free := static pub fn () -> void ( x = 9 ) ), \
                 b := mut bag (1), m := mut i32 1, g := fn (v := @ mut bag) -> void ( v@ = bag (3) ), \
                 h := fn () -> i32 ( {does} ), t0 := type ( a := pub i32 {default} ), {types}\
                 f := fn () -> i32 ( v := t{levels}, 1 ), i32 1"
            );
            on_work_stack(move || {
                let (value, bytes) = run_read(&src, true).unwrap();
                assert_eq!(value, 1, "{src}");
                [looked_at_for_defaults(), bytes]
            })
        });
        for (i, what) in ["steps", "bytes"].into_iter().enumerate() {
            let [few, many] = [few[i] - none[i], many[i] - none[i]];
            let shown = format!("{default}, {does}: {few} {what} for 8 types, {many} for 16");
            assert!(few > 0 && many <= 3 * few, "{shown}");
        }
    }
}

/// Defaults that only read names only read them together too, each once, so a value made with them
/// asks for nothing but those names.
#[test]
fn defaults_that_only_read_names_do_no_more_together() {
    use super::default::Outside;
    let (_store, _, core) = new_core();
    let [a, b] = [core.bool_, core.void_];
    let reads = |names: &[DyadPtr]| {
        std::rc::Rc::new(Outside { names: names.to_vec(), ..Outside::default() })
    };
    let both = Outside::of_all([reads(&[a]), reads(&[a, b])].into_iter());
    assert!(both.only_reads());
    assert_eq!(both.names, [a, b]);
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a field owns is asked without going over the other fields of its record, where a value of it is
/// made. Each run on a thread of its own.
#[test]
fn what_a_field_owns_is_asked_of_that_field_alone() {
    let bag = "bag := type ( x := pub i32, free := static pub fn () -> void ( ) )";
    for last in ["i32 1", "bag (1)", "mut dyad i32 1"] {
        let [few, many] = [50, 400].map(|names| {
            let each = |value: &str, name: &str| -> String {
                (0..names).map(|i| format!("{name}{i} := pub {value}, ")).collect()
            };
            let (plain, last) = (each("i32 1", "a"), each(last, "b"));
            let src = format!("{bag}, w := {{ {plain}{last}c := pub i32 1 }}, w.c");
            on_work_stack(move || {
                assert_eq!(run_in_pass(&src), 1, "{src}");
                super::drop_model::TEARDOWNS_ASKED.with(|n| n.get())
            })
        });
        let shown = format!("{last}: {few} asked at 50 names, {many} at 400");
        assert!(few > 0 && many - few <= 128 * (400 - 50), "{shown}");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: what
/// a type starts with is kept, so a chain of types that each hold two of the one before goes over
/// each type's fields once, whatever number of paths lead to it, and a pass of a loop over none.
/// Each run on a thread of its own.
#[test]
fn what_a_type_starts_with_is_read_off_its_fields_once() {
    let steps = |src: String| {
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 1, "{src}");
            super::start::START_STEPS.with(|n| n.get())
        })
    };
    for first in ["n := pub mut i32 7", "n := pub mut i32 7, k := pub mut i32"] {
        let chain = |levels: usize| {
            let types: String = (1..=levels)
                .map(|i| format!("t{i} := type ( a := pub mut t{0}, b := pub mut t{0} ), ", i - 1))
                .collect();
            format!("t0 := type ( {first} ), {types}")
        };
        let [few, many] = [8, 18].map(|levels| {
            steps(format!("{}f := fn () -> i32 ( v := mut t{levels}, 1 ), i32 1", chain(levels)))
        });
        assert!(many - few <= 2 * 10, "{first}: {few} steps for 8 types, {many} for 18");
        let [once, often] = [1, 100]
            .map(|passes| steps(format!("{}for 0..{passes} ( v := mut t3 ), i32 1", chain(3))));
        assert_eq!(once, often, "{first}: 1 pass, then 100");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: the
/// functions of a type that all reach each other are given what the others do in steps that grow
/// with the names of each, looked at once for each function that calls it, and no more often handed
/// on. Each run on a thread of its own.
#[test]
fn functions_that_all_reach_each_other_share_their_facts_once() {
    let steps = |calls: fn(usize, usize) -> [usize; 3], functions: usize| {
        let bodies: String = (0..functions)
            .map(|i| {
                let [first, second, third] = calls(i, functions);
                format!(
                    "f{i} := static pub fn (k := i32) -> i32 ( \
                     if k > 0 ( return f{first} (k - 1) ), if k > 1 ( return f{second} (k) ), \
                     if k > 2 ( return f{third} (k) ), x ), "
                )
            })
            .collect();
        let src = format!("t := type ( {bodies}x := pub i32 ), a := t (7), a.f3(i32 5)");
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 7, "{src}");
            crate::parse::FACT_STEPS.with(|steps| steps.get())
        })
    };
    let ring: fn(usize, usize) -> [usize; 3] = |i, n| [(i + 1) % n; 3];
    let all: fn(usize, usize) -> [usize; 3] = |i, n| [(i + 1) % n, 0, i / 2];
    let back: fn(usize, usize) -> [usize; 3] = |i, n| [(i + n - 1) % n, n - 1, (i + n) / 2];
    let chain: fn(usize, usize) -> [usize; 3] =
        |i, n| [(i + 1).min(n - 1), i.saturating_sub(1), n - 1];
    // By each shape, how many functions each calls; each is given the names of all.
    for (shape, calls, called) in
        [("ring", ring, 1), ("all", all, 3), ("back", back, 3), ("chain", chain, 3)]
    {
        for functions in [40, 80] {
            let steps = steps(calls, functions);
            assert!(steps >= functions, "{shape}: {steps} steps for {functions} functions");
            let most = 2 * called * functions * functions + 30 * functions;
            assert!(steps <= most, "{shape}: {steps} steps for {functions} functions");
        }
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]:
/// functions written inside each other are given what those they call do in steps that grow with
/// the names of each, looked at once for each call of it and once by the function around it. Each
/// run on a thread of its own.
#[test]
fn functions_inside_each_other_share_their_facts_once() {
    let steps = |calls: fn(usize, usize) -> Vec<usize>, functions: usize| {
        let inside = (1..=functions).rev().fold(String::new(), |inside, i| {
            let calls = calls(i, functions).into_iter();
            let calls: String =
                calls.map(|to| format!("if k > 2 ( return g{to}(k - 1) ), ")).collect();
            format!("g{i} := fn (k := i32) -> i32 ( {inside}{calls}a ), ")
        });
        let src = format!("a := mut i32 7, {inside}g1(i32 1)");
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 7, "{src}");
            crate::parse::FACT_STEPS.with(|steps| steps.get())
        })
    };
    // By each shape, what twice the functions may multiply the steps by: their calls times the
    // names of each.
    type Calls = fn(usize, usize) -> Vec<usize>;
    let shapes: [(&str, Calls, usize); 5] = [
        ("each the outermost", |_, _| vec![1], 2),
        ("each the one around it", |i, _| vec![(i - 1).max(1)], 4),
        ("each the one half-way out", |i, _| vec![(i / 2).max(1)], 4),
        ("the innermost all", |i, n| if i == n { (1..=n).collect() } else { vec![1] }, 4),
        ("each all around it", |i, _| (1..=i).collect(), 8),
    ];
    for (shape, calls, times) in shapes {
        let [few, many] = [20, 40].map(|functions| steps(calls, functions));
        assert!(few >= 20, "{shape}: {few} steps for 20 functions");
        let most = times * few + 40;
        assert!(many <= most, "{shape}: {few} steps for 20 functions, {many} for 40");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// function that makes one call many times is given what the function it calls does once, whether
/// that one is still being read (`c`) or waits for one that is (`d`). Each run on a thread of its
/// own.
#[test]
fn a_call_made_again_is_given_its_facts_once() {
    let steps = |callee: &str, calls: usize| {
        let names: String = (0..20).map(|i| format!("a{i} := mut i32 1, ")).collect();
        let reads = (0..20).map(|i| format!("a{i}")).collect::<Vec<_>>().join(" + ");
        let again = format!("if k > 2 ( return {callee}(k) ), ").repeat(calls);
        let src = format!(
            "{names}t := type ( x := pub i32, c := static pub fn (k := i32) -> i32 ( \
             if k > 0 ( return e(k - 1) ), {reads} ), \
             e := static pub fn (k := i32) -> i32 ( {again}7 ), \
             d := static pub fn (k := i32) -> i32 ( if k > 2 ( return c(k) ), 7 ) ), t.c(i32 1)"
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 7, "{src}");
            crate::parse::FACT_STEPS.with(|steps| steps.get())
        })
    };
    for callee in ["c", "d"] {
        let [few, many] = [10, 1000].map(|calls| steps(callee, calls));
        assert!(few >= 20, "{callee}: {few} steps for 10 calls");
        // Each call asks whether what it calls still waits: for its names, its effect and its use
        // of the value.
        assert!(many - few <= 3 * 990, "{callee}: {few} steps for 10 calls, {many} for 1000");
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// write into a place that owns nothing is no fact of the function it stands in, so its callers are
/// given no more than of a read. Each run on a thread of its own.
#[test]
fn a_write_that_ends_nothing_is_handed_to_no_caller() {
    let steps = |line: &str, count: usize| {
        let names: String = (0..count).map(|i| format!("a{i} := mut i32 1, ")).collect();
        let lines: String = (0..count).map(|i| line.replace('@', &format!("a{i}"))).collect();
        let src = format!(
            "{names}t := type ( x := pub i32, c := static pub fn (k := i32) -> i32 ( \
             if k > 0 ( return e(k - 1) ), {lines}7 ), \
             e := static pub fn (k := i32) -> i32 ( if k > 2 ( return c(k) ), 7 ) ), t.c(i32 1)"
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 7, "{src}");
            crate::parse::FACT_STEPS.with(|steps| steps.get())
        })
    };
    let [read, written] =
        ["if @ > 5 ( return 0 ), ", "@ = 5, "].map(|line| steps(line, 40) - steps(line, 20));
    assert!(read >= 20, "{read} steps");
    assert_eq!(read, written, "steps for 20 more names read, then written");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: of
/// functions that each call the next and the one before, each waits for the one before. What the
/// last one waits for is looked up along them all once, however often it is called after that.
/// Each run on a thread of its own.
#[test]
fn what_a_function_waits_for_is_looked_up_along_the_others_once() {
    let steps = |calls: usize| {
        let row: String = (0..80)
            .map(|i| {
                let next = (i + 1).min(79);
                let before = if i == 0 { "c".to_string() } else { format!("d{}", i - 1) };
                format!(
                    "d{i} := static pub fn (k := i32) -> i32 ( if k > 2 ( return d{next}(k) ), \
                     if k > 3 ( return {before}(k) ), 7 ), "
                )
            })
            .collect();
        let again = "if k > 2 ( return d79(k) ), ".repeat(calls);
        let src = format!(
            "t := type ( x := pub i32, c := static pub fn (k := i32) -> i32 ( \
             if k > 4 ( return d0(k) ), if k > 0 ( return e(k - 1) ), 7 ), {row}\
             e := static pub fn (k := i32) -> i32 ( {again}7 ) ), t.c(i32 1)"
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 7, "{src}");
            crate::parse::FACT_STEPS.with(|steps| steps.get())
        })
    };
    let [few, many] = [10, 1000].map(steps);
    assert!(few >= 80, "{few} steps for 10 calls");
    assert!(many - few <= 3 * 990, "{few} steps for 10 calls, {many} for 1000");
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// write through a chain of functions, each ending in a call of the one before, reads each body
/// once for what holds its place, and a write after it reads none again. Each run on a thread of
/// its own.
#[test]
fn a_write_through_a_chain_of_calls_reads_each_body_once() {
    let steps = |first: &str, ends: &str, functions: usize, writes: usize| {
        let chain: String = (1..=functions)
            .map(|i| {
                let ends = ends.replace("before", &format!("way{}", i - 1));
                format!("way{i} := fn (q := @mut p, c := bool) -> @mut p ( {ends} ), ")
            })
            .collect();
        let src = format!(
            "p := type ( x := pub mut i32 ), a := mut p (1), \
             way0 := fn (q := @mut p, c := bool) -> @mut p ( {first} ), {chain}\
             w := fn () -> void ( {}a.x = 1 ), a.x",
            format!("way{functions}(&a, true)@.x = 5, ").repeat(writes)
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 1, "{src}");
            super::read::UNHELD_STEPS.with(|n| n.get())
        })
    };
    for first in ["q", "way0(q, c)"] {
        for ends in ["before(q, c)", "if c ( before(q, c) ) else ( before(q, c) )"] {
            let [few, many] = [10, 40].map(|functions| steps(first, ends, functions, 1));
            assert!(many - few <= 8 * 30, "{first}, {ends}: {few} steps for 10, {many} for 40");
            let [near, far] =
                [10, 40].map(|functions| steps(first, ends, functions, 50)).map(|n| n / 50);
            assert!(far <= near + 8, "{first}, {ends}: {near} steps a write for 10, {far} for 40");
        }
    }
}

/// ›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]: a
/// list handed down a chain of functions, whose last makes it grow, is looked up once for each of
/// them, and a call on an element looks up where the element lies, not what the chain does. Each
/// run on a thread of its own.
#[test]
fn a_list_handed_down_a_chain_of_calls_is_looked_up_once_in_each() {
    let steps = |functions: usize, calls: usize| {
        let chain: String = (1..=functions)
            .map(|i| format!("g{i} := fn (v := mut vec mut p) -> i32 ( g{}(v) ), ", i - 1))
            .collect();
        let src = format!(
            "p := type ( x := pub mut i32, \
             put := static pub fn (f := fn () -> i32) -> void ( k := f(), x = k ) ), \
             a := mut vec mut p [mut p (1)], c := mut vec mut p [mut p (1)], \
             g0 := fn (v := mut vec mut p) -> i32 ( v.append(mut p (3)), 5 ), {chain}\
             five := fn () -> i32 ( 5 ), w := fn () -> i32 ( g{functions}(c) ), \
             {}a[0].x",
            "a[0].put(five), ".repeat(calls)
        );
        on_work_stack(move || {
            assert_eq!(run_in_pass(&src), 5, "{src}");
            super::read::UNHELD_STEPS.with(|n| n.get())
        })
    };
    let [few, many] = [10, 40].map(|functions| steps(functions, 1));
    assert!(many > few, "{few} steps for 10 functions, {many} for 40");
    assert!(many - few <= 8 * 30, "{few} steps for 10 functions, {many} for 40");
    let [once, often] = [1, 40].map(|calls| steps(40, calls));
    assert!(often - once <= 20 * 39, "{once} steps for 1 call, {often} for 40");
}

/// What a closed block keeps reads the same off a copy of its node made word for word, as
/// `p@ = tape[1].dyads[0]` copies a bracket at run, a kept "none" included.
#[test]
fn what_a_block_keeps_reads_the_same_off_a_copy_of_its_node() {
    let (mut store, _trie, core) = new_core();
    let empty = [std::ptr::null_mut(); scope::SLOTS];
    for (moved, value) in [(None, None), (Some(core.bool_), Some((core.i32_, Some(true))))] {
        let block = store.alloc_words(core.scope, &empty);
        // SAFETY: `block` is a scope node just made with all its slots; nothing reads what
        // the kept slots point at.
        unsafe {
            scope::keep_moved(block, moved);
            scope::keep_value(block, value);
            let words =
                std::slice::from_raw_parts(dyad::value(block) as *const DyadPtr, scope::SLOTS);
            let copy = store.alloc_words(core.scope, words);
            for node in [block, copy] {
                assert_eq!(scope::kept_moved(node), Some(moved));
                assert_eq!(scope::kept_value(node), Some(value));
            }
        }
    }
}

/// ›Every spelling has a `lex_rank`; rank first, then length‹ [[R253]]: a spelling declared again
/// in a bracket cuts the text below it by its own rank where the one it shadows has another, and a
/// rank written on it later, interpreted or compiled, cuts that text again, while outside the
/// bracket the shadowed one cuts as before. Each row on a thread of its own.
#[test]
fn a_spelling_declared_again_cuts_by_its_own_rank() {
    let symbols = "lex «%)» := i32 7, lex «$(» := i32 5";
    let words = "lex «%» := i32 1, lex «$» := fn () -> i32 ( 2 )";
    let up = "%.:lex_rank = 1, $.:lex_rank = 1";
    let sum = "v := ( a := i32 ( %) + $( ), a ), v";
    let after = "y := i32 ( %) + $( ), w * 100 + y";
    let rows = [
        (format!("{symbols}, {words}, w := ( {words}, {sum} ), w"), 12),
        (format!("{symbols}, {words}, {up}, w := ( {words}, {sum} ), w"), 12),
        (format!("{symbols}, {words}, w := ( {words}, {up}, {sum} ), {after}"), 312),
        (
            format!(
                "{symbols}, {words}, w := ( {words}, g := fn () -> void ( {up} ), g(), {sum} ), \
                 {after}"
            ),
            312,
        ),
        (
            format!(
                "{symbols}, {words}, \
                 w := ( {words}, g := fn () -> void ( {up} ), g.compile(), g(), {sum} ), {after}"
            ),
            312,
        ),
    ];
    for (lines, value) in rows {
        let src = format!("x := ( {lines} ), x");
        let shown = src.clone();
        assert_eq!(on_work_stack(move || run_in_pass(&src)), value, "{shown}");
    }
}

/// A spelling declared again in a bracket for a bracket or for the comment mark, which reads an
/// extent, tells the reader of the change whatever it shadows: the start it gives holds its role.
#[test]
fn a_bracket_or_extent_declared_again_is_logged() {
    let (mut store, mut trie, core) = new_core();
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let (opener, _) = core.brackets()[0];
    assert_eq!(scopes.resolve(&trie, "(").map(|r| r.identity), Ok(opener));
    assert_eq!(scopes.resolve(&trie, "#").map(|r| r.identity), Ok(core.hash_));
    // SAFETY: a scope minted in `store`, opened on the root.
    let scope = unsafe { scopes.open_new(&mut store, std::ptr::null_mut()) };
    let bracket = |id| core.is_bracket(id);
    let mut declared = |name: &str, id: DyadPtr| {
        let b = test_binding(&mut store, core.binding_, id);
        let before = crate::regex_trie::cut_changes();
        // SAFETY: `b` was just built into the store, `scope` is open.
        unsafe { scopes.declare_in_with_brackets(&mut trie, name, b, scope, &[], &bracket) }
            .unwrap();
        crate::regex_trie::cut_changes() != before
    };
    assert!(!declared("%", core.i32_), "a plain spelling");
    assert!(declared("(", opener), "a bracket");
    assert!(declared("#", core.hash_), "the comment mark");
}

/// What `body` gives, an `i64`, over a start that read `defs`: at a program's top, then in a
/// function, called as written and called compiled.
fn over_start_file(defs: &str, body: &str) -> Vec<Result<i64, String>> {
    let g = format!("g := fn () -> i64 (\n{body}\n),\n");
    let programs =
        [body.to_string(), format!("{g}g()"), format!("{g}g.compile(),\ng()")].map(|s| &*s.leak());
    let file = carried::File::plain("start.logos", defs.to_string().leak());
    after_start_file(file, &programs).expect("the file reads")
}

/// A file the start reads declares functions whose bodies are Rust functions of the seed, and each
/// gives the same answer wherever it is called from (›Foreign code is a declaration, and the C ABI
/// is the common language‹ [[R186]]).
#[test]
fn an_extern_function_runs_alike_at_the_top_and_on_both_tiers() {
    let defs = "digits := pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n\
                again := pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n\
                seven := pub extern «logos_test_seven» fn () -> i64,\n\
                half := pub extern «logos_test_half» fn (x := f64) -> f64,\n\
                fill := pub extern «logos_test_fill» fn (to := @mut i64, value := i64) -> void,\n\
                points := pub extern «logos_pointer_made_by_at» fn (t := type) -> bool,\n\
                doubled := pub fn (n := i64) -> i64 ( seven() * n * 2 ),\n\
                holder := pub type (\n    \
                n := pub i64,\n    \
                f := static pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n    \
                g := static pub fn (a := i64) -> i64 ( f(a, a, a) )\n\
                ),\n\
                box_of := pub fn (t := type) -> type ( type (\n    \
                v := pub t,\n    \
                f := static pub extern «logos_test_digits» fn (a := t, b := i64, c := t) -> i64\n\
                ) )";
    for (body, value) in [
        ("digits(4, 5, 6)", 456),
        ("digits(4, 5, 6) * 10 + seven()", 4567),
        ("again(1, 2, 3) + digits(1, 2, 3)", 246),
        ("if half(5.0) == 2.5 ( i64 1 ) else ( i64 0 )", 1),
        ("n := mut i64 0, fill(&n, 9), n", 9),
        ("if points(@i32) ( i64 1 ) else ( i64 0 )", 1),
        ("if points(i32) ( i64 1 ) else ( i64 0 )", 0),
        ("doubled(3)", 42),
        ("holder.f(7, 8, 9)", 789),
        ("v := holder(1), v.f(7, 8, 9)", 789),
        ("holder.g(5)", 555),
        ("v := holder(1), v.g(5)", 555),
        ("b := type box_of(i64), c := type box_of(i32), b.f(1, 2, 3) + c.f(4, 5, 6)", 579),
    ] {
        assert_eq!(over_start_file(defs, body), vec![Ok(value); 3], "{body}");
    }
    let compiled = over_start_file(defs, "digits.compile(), digits(3, 2, 1)");
    assert_eq!(compiled[0], Ok(321), "its body is machine code already");
}

/// A text read a word at a time gives the words `lex «…»` gives of it, and where nothing spells the
/// next one its error, and goes on to the end of the text (›`-` negates where a space stands before it and none after, or
/// no value stands to its left; any other `-` subtracts‹ [[R157]]).
#[test]
fn a_text_lexed_a_word_at_a_time_gives_the_words_lexed_from_it_whole() {
    let (mut store, trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let mut texts: Vec<String> = ["identities", "examples"]
        .iter()
        .flat_map(|dir| std::fs::read_dir(format!("{}/{dir}", env!("CARGO_MANIFEST_DIR"))).unwrap())
        .map(|file| file.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "logos"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    assert!(texts.len() > 10, "the files are read");
    let short = [
        "",
        "  ",
        " a ",
        "5 - 2",
        "5, -2",
        "5 -2",
        "5-2",
        "- 5",
        "a - -m",
        "a.b",
        "a .b",
        "a. b",
        "t.0.1",
        "t.0 -1",
        "x@ - 1",
        "x@ -1",
        "x@-1",
        "x@@ - 1",
        "x@@ -1",
        "x @ -1",
        "+ x@ -1",
        "+@ -1",
        "@ -1",
        "@ - 1",
        "@@ - 1",
        "(a) -1",
        "(a)-1",
        "(a)@ -1",
        "f(a) - 1",
        "f(a) -1",
        "[a] - 1",
        "a ?-m",
        "«s» - m",
        "«a {x + «{y}»} b» -1",
        "a # note\n -1",
        "a # note\n - 1",
        "æ - ø",
        "i32 -m",
        "1.5.a",
        "5mango",
        "a «",
        "a - «{»",
        "«a {b",
    ];
    texts.extend(short.map(String::from));
    let mut refused = Vec::new();
    for text in &texts {
        let whole = crate::parse::lex_fragment(&s, &trie, &mut store, &core, text);
        let number = store.listed.len() as u32;
        // SAFETY: `texts` stays as it is until the test ends.
        store.listed.push(unsafe { crate::parse::ListedText::new(text) });
        let (mut byte, mut words, mut unread) = (0, Vec::new(), Vec::new());
        while let Some((cell, why)) =
            crate::parse::lex_next(&s, &trie, &mut store, &core, number, byte).expect(text)
        {
            assert!(cell.end() as u32 > byte, "{text}");
            byte = cell.end() as u32;
            words.push(cell);
            unread.extend(why.map(|unread| unread.why));
        }
        let told = |c: &crate::parse::Cell| {
            let names = (!c.is_fresh(&core)).then(|| (c.identity(&core), c.binding(&core)));
            (c.start, c.spelling().to_string(), names)
        };
        match whole {
            Ok(tape) => {
                assert_eq!(unread, Vec::<String>::new(), "{text}");
                assert_eq!(words.len(), tape.cells().len(), "{text}");
                for (word, cell) in words.iter().zip(&tape.cells()) {
                    assert_eq!(told(word), told(cell), "{text}");
                }
            }
            Err(e) => {
                assert_eq!(unread.first(), Some(&crate::report::resolve_message(&e)), "{text}");
                refused.push(text);
            }
        }
    }
    assert_eq!(refused, ["t.0.1", "5mango", "a «", "a - «{»", "«a {b"]);
}

/// What a word is lexed by is kept with the text at the byte a word ended, so a byte no word ended
/// at has nothing to its left.
#[test]
fn a_byte_no_word_ended_at_has_nothing_to_its_left() {
    let (mut store, trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    // SAFETY: the text is a constant.
    store.listed.push(unsafe { crate::parse::ListedText::new("a - b") });
    let mut at = |byte| {
        let next = crate::parse::lex_next(&s, &trie, &mut store, &core, 0, byte);
        let (cell, _) = next.unwrap().unwrap();
        (cell.identity(&core), cell.end())
    };
    assert_eq!(at(1), (core.negate, 3));
    assert_eq!(at(0).1, 1);
    assert_eq!(at(1), (core.minus, 3));
    assert_eq!(at(2), (core.negate, 3));
}

/// `node` as text: an operation is `[lhs word rhs]`, and a scope `(a, b)`. `words` names the type
/// of each word the test declares.
///
/// # Safety
/// `node` must be a dyad that either parser made of those words.
unsafe fn graph_text(core: &Core, words: &[(DyadPtr, &str)], node: DyadPtr) -> String {
    use crate::reflect::{describe, Shape};
    let name = |ty: DyadPtr| words.iter().find(|(word, _)| *word == ty).map(|(_, name)| *name);
    let node = core.through(node);
    let ty = core.logos_of(node);
    if ty == core.scope {
        let lines = scope::exprs_of(node).unwrap_or(&[]).iter();
        let lines: Vec<_> = lines.map(|&line| graph_text(core, words, line)).collect();
        return format!("({})", lines.join(", "));
    }
    if let Some(word) = name(node) {
        return word.to_string();
    }
    let Some(word) = name(ty) else {
        return match describe(core, node) {
            Shape::Fraction => (dyad::value(node) as *const i64).read_unaligned().to_string(),
            shape => format!("{shape:?}"),
        };
    };
    let [first, second] = (dyad::value(node) as *const [DyadPtr; 2]).read_unaligned();
    if word != "lines" {
        let first = graph_text(core, words, first);
        return format!("[{first} {word} {}]", graph_text(core, words, second));
    }
    // A scope the driver written in Logos read, as `listed` gives it: a line, then the rest.
    let line = if first == core.void_ { String::new() } else { graph_text(core, words, first) };
    if second == core.void_ {
        return format!("({line})");
    }
    format!("({line}, {}", &graph_text(core, words, second)[1..])
}

/// What `read` makes of each of `lines`, read one after another in one session over a start that
/// read `files`, with what `read` keeps from line to line. The first line stands in a scope around
/// the others.
fn in_one_session<S: Default, T: Send + 'static>(
    files: Vec<carried::File>,
    lines: Vec<String>,
    setup: usize,
    mut read: impl FnMut(&mut S, &Core, usize, &mut Parser) -> Result<T, ParseError> + Send + 'static,
) -> Vec<Result<T, String>> {
    on_work_stack(move || {
        let (mut store, mut trie, core) = new_core();
        carried::read_after_start(&mut store, &mut trie, &core, &files).unwrap();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        // SAFETY: the open scope is the root, a scope node from the store.
        unsafe { scopes.open_new(&mut store, core.scope) };
        let (mut kept, mut places) = (S::default(), Default::default());
        let mut given = Vec::new();
        for (n, line) in lines.iter().enumerate() {
            let mut p = Parser::new(line, &mut store, &mut trie, &core, scopes)
                .with_places(std::mem::take(&mut places))
                .with_lower(&core.lower);
            let made = read(&mut kept, &core, n, &mut p);
            let freed = match made {
                Ok(_) => {
                    p.hand_exit();
                    Vec::new()
                }
                Err(_) => {
                    let freed = p.end_failed_earlier_holds();
                    p.exit_after_fault();
                    freed
                }
            };
            places = p.take_places();
            scopes = p.into_scopes();
            if made.is_ok() {
                scopes.commit();
            } else {
                scopes.rollback(&mut trie, &freed);
                scopes.truncate(3);
            }
            if n == 0 {
                // SAFETY: the session's scope is open.
                unsafe { scopes.open_new(&mut store, core.scope) };
            }
            let made = made.map_err(|e| match e {
                ParseError::Run(e) => crate::report::run_message(&e),
                e => crate::report::parse_message(&e),
            });
            if n < setup {
                made.unwrap_or_else(|e| panic!("line {n}: {e}"));
            } else {
                given.push(made);
            }
        }
        given
    })
}

/// The test's words that take the value on each side: the word, its `parse_rank`, how it groups,
/// what it asks of its sides, and how it reads the one to its right on the tape written in Logos.
const INFIX: [[&str; 5]; 13] = [
    ["^", "71", "right", "has_sides", "tape.index_of(1)"],
    ["*", "70", "left", "has_sides", "tape.index_of(1)"],
    ["+", "60", "left", "has_sides", "tape.index_of(1)"],
    ["onto", "60", "right", "has_sides", "tape.index_of(1)"],
    ["strict", "65", "left", "needs_sides", "tape.index_of(1)"],
    ["zero", "0", "left", "has_sides", "tape.index_of(1)"],
    ["least", "-5", "right", "has_sides", "tape.index_of(1)"],
    ["high", "80", "left", "has_sides", "tape.index_of(1)"],
    // Around the rank of `(`, from which a word is built as it is lexed.
    ["under", "89", "left", "has_sides", "tape.index_of(1)"],
    ["beside", "90", "left", "has_sides", "tape.index_of(1)"],
    ["soon", "94", "left", "has_sides", "tape.index_of(1)"],
    ["then", "94", "left", "has_sides", "try tape.next(0)"],
    ["also", "94", "left", "has_sides", "(tape.many(1))[0]"],
];

/// The test's words that take one or two values to their right, and refuse to stand without them: the
/// word, its `parse_rank`, the last value it takes, how far it reads before that on the tape built in
/// Rust, and how it finds `first` and `second` on the one written in Logos. One that takes a single value holds it twice, so it reads as an operation.
const PREFIX: [[&str; 5]; 8] = [
    ["neg", "75", "1", "1", "first := tape.index_of(1), second := first"],
    ["pair", "73", "2", "1", "first := tape.index_of(1), second := tape.index_of(2)"],
    ["twin", "94", "2", "2", "second := (tape.many(2))[0], first := tape.index_of(1)"],
    // At the rank of `import`, from which a read ahead builds the word it lexes.
    ["eager", "95", "1", "1", "first := tape.index_of(1), second := first"],
    [
        "views",
        "94",
        "2",
        "1",
        "one := try tape.new_view(1), two := try one.new_view(1),\n        \
         first := one.origin, second := two.origin",
    ],
    [
        "roams",
        "94",
        "1",
        "3",
        "far := tape.many(3), near := tape.many(1), first := near[0], second := first",
    ],
    [
        "builds",
        "94",
        "1",
        "1",
        "first := tape.index_of(1), second := first, read := parse_tape_view (tape.tape, first),\n        \
         if not (read.is_parsed(0)) ( try read.parse_word() )",
    ],
    // Reads on from its second value before it asks whether there is one.
    [
        "trusts",
        "94",
        "2",
        "1",
        "second := tape.index_of(2), first := tape.index_of(1), lines := tape.tape,\n        \
         past := lines@.get(second, 0), on := lines@.many(second, 1), back := lines@.index_of(second, -1),\n        \
         links := lines@.next_count(second) + lines@.prev_count(second)",
    ],
];

/// `open` and `read`, by which a test has identities/scope.logos read a text.
const SCOPE_WORDS: &str = include_str!("../../tests/fixtures/scope_words.logos");

/// The words of tests/fixtures/driver_words.logos, with those of [`INFIX`] and [`PREFIX`] in their
/// places.
fn driver_words() -> String {
    let word = |[word, rank, groups, sides, right]: [&str; 5]| {
        let is_name = word.chars().all(char::is_alphabetic);
        let (declared, named) = match is_name {
            true => (word.to_string(), word.to_string()),
            false => (format!("lex «{word}»"), format!("({word})")),
        };
        format!(
            "{declared} := type (
    lhs := pub mut dyad,
    rhs := pub mut dyad,
    parse_rank := static pub f64 {rank},
    associativity := static pub {groups},
    parse := static pub fn (tape := parsing_tape) -> void! (
        if (try {sides}((tape[-1]:type) != void, (tape[1]:type) != void)) (
            tape[0].type = {named},
            tape[0].lhs = tape[-1],
            tape[0].rhs = tape[1],
            tape.is_constructed[0] = true,
            tape.remove(1),
            tape.remove(-1)
        )
    ),
    parse_on := static pub fn (tape := parse_tape_view) -> void! (
        left := tape.index_of(-1),
        right := {right},
        if (try {sides}(left != parse_tape.VOID_INDEX, right != parse_tape.VOID_INDEX)) (
            word := named(lexed(«{word}»)),
            made := made_row(word, tape.tape@.get(left, 0), tape.tape@.get(right, 0)),
            try tape.set_dyad(made),
            try tape.tape@.set_parsed_at(tape.origin, true),
            try tape.tape@.remove(right),
            try tape.tape@.remove(left)
        )
    )
),\n"
        )
    };
    let prefix = |[word, rank, last, far, found]: [&str; 5]| {
        format!(
            "{word} := type (
    lhs := pub mut dyad,
    rhs := pub mut dyad,
    parse_rank := static pub f64 {rank},
    associativity := static pub right,
    parse := static pub fn (tape := parsing_tape) -> void! (
        far := (tape[{far}]:type) != void,
        if (try needs_sides((tape[1]:type) != void, (tape[{last}]:type) != void)) (
            tape[0].type = {word},
            tape[0].lhs = tape[1],
            tape[0].rhs = tape[{last}],
            tape.is_constructed[0] = true,
            for i in 0..{last} ( tape.remove(1) )
        )
    ),
    parse_on := static pub fn (tape := parse_tape_view) -> void! (
        {found},
        if (try needs_sides(first != parse_tape.VOID_INDEX, second != parse_tape.VOID_INDEX)) (
            word := named(lexed(«{word}»)),
            try tape.set_dyad(made_row(word, tape.tape@.get(first, 0), tape.tape@.get(second, 0))),
            try tape.tape@.set_parsed_at(tape.origin, true),
            try tape.tape@.remove(first),
            if second != first ( try tape.tape@.remove(second) )
        )
    )
),\n"
        )
    };
    let is_operation =
        INFIX.iter().map(|[word, ..]| *word).chain(PREFIX.iter().map(|[word, ..]| *word));
    let is_operation = is_operation
        .map(|word| format!("    if kind == named(lexed(«{word}»)) ( return true ),\n"))
        .collect::<String>();
    include_str!("../../tests/fixtures/driver_words.logos")
        .replace("# SCOPE WORDS\n", &format!("{},\n", SCOPE_WORDS.trim_end()))
        .replace("# INFIX WORDS\n", &INFIX.map(word).concat())
        .replace("# PREFIX WORDS\n", &PREFIX.map(prefix).concat())
        .replace(
            "# IS OPERATION\n",
            &format!(
                "is_operation := fn (kind := @dyad) -> bool (\n{is_operation}    return false\n),\n"
            ),
        )
}

/// What each of `texts` parses to, or its refusal: by the parser built in Rust, then by the driver
/// in identities/scope.logos, both over the test's words.
fn both_drivers(texts: &[&str]) -> Vec<[Result<String, String>; 2]> {
    let named: Vec<&str> = INFIX
        .iter()
        .map(|[word, ..]| *word)
        .chain(PREFIX.iter().map(|[word, ..]| *word))
        .chain(["shy", "look", "wipes", "plants", "sows", "by", "gone", "lines"])
        .collect();
    let read = 2 + named.len();
    let scope = include_str!("../../identities/scope.logos");
    let scope = scope.lines().filter(|line| !line.starts_with("import "));
    // The driver's own `+` is the language's, so the test's words stand in a scope inside.
    let mut lines = vec![scope.collect::<Vec<_>>().join("\n"), driver_words()];
    lines.extend(named.iter().map(|word| format!("lexed(«{word}»)")));
    for text in texts {
        lines.push(format!("1 + ({text})"));
        lines.push(format!("try listed(try read(«open {})»))", text.replace('(', "open ")));
    }
    let files = tape_files(
        "lexed := pub fn (text := string) -> @dyad (\n    \
            byte := mut u32 0,\n    \
            return lex_next(text_number(text), &byte, &void)\n\
         )",
    );
    let given = in_one_session(files, lines, read, move |words: &mut Vec<_>, core, n, p| {
        // The Rust parser's own graph is its line, which is never run. An operand keeps its bracket's
        // scope, where a whole line hands on what the bracket gives.
        let of_rust = n >= read && (n - read).is_multiple_of(2);
        let tail = p.read_lines(crate::parse::LinesEnd::TextEnd)?;
        let node = if of_rust {
            let (cell, _) = tail.expect("the text is a line");
            // SAFETY: the line is an `+` of the test's words, two dyads.
            unsafe { *(dyad::value(cell.node()) as *const DyadPtr).add(1) }
        } else {
            p.finish()?.map_or(0, |(_, bits)| bits) as DyadPtr
        };
        if (2..read).contains(&n) {
            // SAFETY: the lexer gave the word's binding.
            words.push((unsafe { core.through(node) }, named[n - 2]));
        }
        // SAFETY: the node is one of the words', and the store lives.
        Ok(if n >= read { unsafe { graph_text(core, words, node) } } else { String::new() })
    });
    given.as_chunks::<2>().0.to_vec()
}

/// The driver written in Logos builds the graph the parser built in Rust builds, and refuses what it
/// refuses (›The driver lexes a segment whole and builds it highest `parse_rank` first‹ [[R169]]).
#[test]
fn the_driver_written_in_logos_builds_what_the_rust_one_builds() {
    const BUILT: &[(&str, &str)] = &[
        ("1 + 2 * 3", "([1 + [2 * 3]])"),
        ("1 * 2 + 3", "([[1 * 2] + 3])"),
        ("1 + 2 + 3", "([[1 + 2] + 3])"),
        ("2 ^ 3 ^ 2", "([2 ^ [3 ^ 2]])"),
        ("(1 + 2) * 3", "([([1 + 2]) * 3])"),
        ("1 + 2, 3 * 4", "([1 + 2], [3 * 4])"),
        ("1 + 2, 3 * 4,", "([1 + 2], [3 * 4])"),
        ("1 + (2, 3 * 4) * 5", "([1 + [(2, [3 * 4]) * 5]])"),
        ("1 * (2 + 3, 4 * 5,)", "([1 * ([2 + 3], [4 * 5])])"),
        ("", "()"),
        ("()", "(())"),
        ("1 + ()", "([1 + ()])"),
        // Two words of one rank that group each their way.
        ("1 + 2 onto 3", "([1 + [2 onto 3]])"),
        ("1 onto 2 + 3", "([[1 onto 2] + 3])"),
        ("1 + 2 onto 3 + 4", "([[1 + [2 onto 3]] + 4])"),
        ("1 onto 2 onto 3", "([1 onto [2 onto 3]])"),
        ("1 high 2 ^ 3", "([[1 high 2] ^ 3])"),
        // A word that takes nothing, one that hands its place on, and one that takes itself off.
        ("shy", "(shy)"),
        ("1 + shy", "([1 + shy])"),
        ("+", "(+)"),
        ("2 by 3 + 4", "([[2 * 3] + 4])"),
        ("gone 1 + 2", "([1 + 2])"),
        ("1 + 2 gone", "([1 + 2])"),
        ("1 gone + 2", "([1 + 2])"),
        ("gone", "()"),
        ("early 1", "(1)"),
        ("early", "()"),
        ("1 erases 2", "(2)"),
        ("also beside 4", "([also beside 4])"),
        // The word read ahead takes a value the reader has passed, so the farther one is counted again.
        ("trusts 2 beside 3 5", "([[2 beside 3] trusts 5])"),
        ("twin 2 beside 3 5", "([[2 beside 3] twin 5])"),
        ("vaults 1 2 reaches 3 4", "(4)"),
        ("clears 1 2 reaches 3 4", "(4)"),
        ("vaults 1 2 adds 3 4", "(4)"),
        ("vaults 1 2 3 reaches 4", "(3)"),
        ("vaults 1 early 2 early 3 4", "(3)"),
        ("roams 8 beside (4)", "([[8 beside (4)] roams [8 beside (4)]])"),
        ("1 + 2 erases 3", "([1 + 3])"),
        // A word that ranks as high as `(` has its turn before the next is read, wherever another puts it.
        ("1 hastens 2", "([1 soon 2])"),
        ("1 hastens 2 soon 3", "([[1 soon 2] soon 3])"),
        // A built word stands as it is, also where its first value is a word with a `parse` of its own.
        ("pass by soon 3", "([by soon 3])"),
        ("pass by then 3", "([by then 3])"),
        ("pass by beside 3", "([by beside 3])"),
        ("pass gone soon 3", "([gone soon 3])"),
        ("by soon 3", "([by soon 3])"),
        ("pass 1 soon 3", "([1 soon 3])"),
        ("pass 3 soon by", "([3 soon by])"),
        ("4 roams adds 9", "([9 roams 9])"),
        ("1 2 plants soon 3", "([[1 soon plants] soon 3])"),
        ("1 2 sows soon 3", "([[1 soon sows] soon 3])"),
        ("1 lays shy", "(1)"),
        // A word that refuses to stand alone is asked once.
        ("neg 1", "([1 neg 1])"),
        ("(neg 1) + 2", "([([1 neg 1]) + 2])"),
        ("1 strict 2", "([1 strict 2])"),
        // To look at what follows is no change, though the look builds it.
        ("look + 2", "([look + 2])"),
        ("1 + look", "([1 + look])"),
        ("look, 2", "(look, 2)"),
        ("look early + 2", "([look + 2])"),
        ("pair look 2", "([look pair 2])"),
        ("pair look (2 + 3)", "([look pair ([2 + 3])])"),
        // Words that find what they take in other ways.
        ("pair 1 2", "([1 pair 2])"),
        ("twin 1 (2)", "([1 twin (2)])"),
        ("views 1 (2)", "([1 views (2)])"),
        ("roams (1) + 2", "([[(1) roams (1)] + 2])"),
        ("builds 1", "([1 builds 1])"),
        ("trusts 1 2", "([1 trusts 2])"),
        ("wipes 1 (2) 3", "(wipes)"),
        ("digs (1 + 2, 3)", "([1 + 2])"),
        ("1 soon eager 2", "([1 soon [2 eager 2]])"),
        // Every rank has its turn.
        ("1 zero 2", "([1 zero 2])"),
        ("1 least 2", "([1 least 2])"),
        ("1 least 2 zero 3 + 4", "([1 least [2 zero [3 + 4]]])"),
        // A bracket reaches a word as its scope, whatever the word's rank and however it reads it.
        ("1 under (2 + 3)", "([1 under ([2 + 3])])"),
        ("1 beside (2 + 3)", "([1 beside ([2 + 3])])"),
        ("1 soon (2 + 3)", "([1 soon ([2 + 3])])"),
        ("1 then (2 + 3)", "([1 then ([2 + 3])])"),
        ("1 also (2 + 3)", "([1 also ([2 + 3])])"),
        ("1 soon (2 soon (3, 4)) * 5", "([[1 soon ([2 soon (3, 4)])] * 5])"),
        ("(1) soon ()", "([(1) soon ()])"),
        ("1 soon 2 + 3", "([[1 soon 2] + 3])"),
        // What looks ahead reads past a word that takes itself off as it is lexed.
        ("1 soon early 2", "([1 soon 2])"),
        ("1 then early early 2", "([1 then 2])"),
        ("1 also early (2)", "([1 also (2)])"),
        // An unknown name as an operand is its word's to refuse.
        ("1 + nope", "([1 + Text])"),
        ("nope + 1", "([Text + 1])"),
    ];
    // A line that is a bracket of one line: Rust hands on what the bracket holds, and scope.logos the
    // bracket's scope.
    const BRACKETS: &[(&str, &str, &str)] = &[
        ("((1 + 2) * (3 + 4))", "([([1 + 2]) * ([3 + 4])])", "(([([1 + 2]) * ([3 + 4])]))"),
        ("(+)", "(+)", "((+))"),
        ("(1 soon ()), 3", "([1 soon ()], 3)", "(([1 soon ()]), 3)"),
        ("4, (1 soon ()), 3", "(4, [1 soon ()], 3)", "(4, ([1 soon ()]), 3)"),
    ];
    const UNFINISHED: &str = "the constructor of `stuck` edited the tape but left its own cell \
        unconstructed: place what it built and set `tape.is_constructed[0] = true`, hand the cell to \
        another identity, remove it, or set the flag on the untouched cell to stand as itself";
    const NEITHER: &str = "error.unfinished_word: a word's `parse` changed the tape and neither \
        finished its word nor handed it on";
    const REFUSED: &[(&str, &str, &str)] = &[
        ("1 +", RUST_SIDES, SIDES),
        ("+ 1", RUST_SIDES, SIDES),
        ("1 2 + 3", MORE, "error.unconstructed: expected one expression, found more"),
        ("sends sends 2", MORE, "error.unconstructed: expected one expression, found more"),
        ("1 yields twin 5 6", MORE, "error.unconstructed: expected one expression, found more"),
        ("1 + 2 3", MORE, "error.unconstructed: expected one expression, found more"),
        ("(1 + 2", OPEN, "error.not_closed: this bracket is never closed"),
        ("1 + (2, 3", OPEN, "error.not_closed: this bracket is never closed"),
        ("nope", "unknown name `nope`", "unknown name `nope`"),
        ("5mango", MANGO, "error.unreadable_word: 1:6: unknown name `5mango`"),
        ("1 + 5mango", MANGO, "error.unreadable_word: 1:10: unknown name `5mango`"),
        ("stuck 2", UNFINISHED, NEITHER),
        ("1 + stuck 2 3", UNFINISHED, NEITHER),
        ("neg", RUST_SIDES, SIDES),
        ("1 strict", RUST_SIDES, SIDES),
        ("strict", RUST_SIDES, SIDES),
        ("1 soon, 2", RUST_SIDES, SIDES),
        ("1 soon early", RUST_SIDES, SIDES),
        // What cannot be read ahead is the error, whatever the word that read it made of it.
        ("1 soon 5mango", MANGO, "error.unreadable_word: 1:13: unknown name `5mango`"),
        ("soon 5mango", MANGO, "error.unreadable_word: 1:11: unknown name `5mango`"),
        ("pass 5mango soon 3", MANGO, "error.unreadable_word: 1:11: unknown name `5mango`"),
        ("soon (1 +)", RUST_SIDES, SIDES),
        ("views (, 1 2) 2", MORE, "error.unconstructed: expected one expression, found more"),
        ("views (, 5mango) 2", MANGO, "error.unreadable_word: 1:19: unknown name `5mango`"),
        ("builds 5mango", MANGO, "error.unreadable_word: 1:13: unknown name `5mango`"),
        ("builds (, 1 2)", MORE, "error.unconstructed: expected one expression, found more"),
        ("twin 5mango 2", MANGO, "error.unreadable_word: 1:11: unknown name `5mango`"),
        ("digs (, 1 2) 2", MORE, "error.unconstructed: expected one expression, found more"),
        ("pair (, 1 2) 2", MORE, "error.unconstructed: expected one expression, found more"),
        ("trusts (, 1 2) 2", MORE, "error.unconstructed: expected one expression, found more"),
        ("trusts 5mango", MANGO, "error.unreadable_word: 1:13: unknown name `5mango`"),
        ("wipes (1 +) 2", RUST_SIDES, SIDES),
        ("roams (1 +) + (2)", RUST_SIDES, SIDES),
        ("1 soon eager (2 +)", RUST_SIDES, SIDES),
        ("trusts 1", RUST_SIDES, SIDES),
        ("1 then (2, 3", OPEN, "error.not_closed: this bracket is never closed"),
        ("1 also (stuck 2)", UNFINISHED, NEITHER),
        ("(1 soon ()", OPEN, "error.not_closed: this bracket is never closed"),
        ("1 soon (2 +)", RUST_SIDES, SIDES),
    ];
    const RUST_SIDES: &str =
        "this identity's constructor failed while parsing: error.operands: this \
        needs a value on each side";
    const SIDES: &str = "error.operands: this needs a value on each side";
    const MORE: &str = "expected one expression, found more";
    const OPEN: &str = "this bracket is never closed";
    const MANGO: &str = "unknown name `5mango`";

    let built =
        BUILT.iter().map(|&(text, graph)| (text, graph, graph)).chain(BRACKETS.iter().copied());
    let built = built.map(|(text, rust, logos)| (text, [Ok(rust.into()), Ok(logos.into())]));
    let refused =
        REFUSED.iter().map(|&(text, rust, logos)| (text, [Err(rust.into()), Err(logos.into())]));
    // A word that puts a number in its own place has handed it on. scope.logos goes on with what stands
    // there, and the parser built in Rust asks who marks it finished.
    let handed_on = ("pass 1", [Err(UNFINISHED.replace("`stuck`", "`pass`")), Ok("(1)".into())]);
    let (texts, expected): (Vec<_>, Vec<_>) = built.chain(refused).chain([handed_on]).unzip();
    let given = both_drivers(&texts);
    let wrong: Vec<_> = texts
        .iter()
        .zip(given.iter().zip(expected))
        .filter(|(_, (given, expected))| *given != expected)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// identities/scope.logos, printing the place of each word as it has its turn and a line for each place its
/// walks look at: with the walk of the file, then with that of tests/fixtures/whole_line_walk.logos, which
/// looks at the whole line for each turn.
fn traced_scopes() -> [String; 2] {
    let scope = include_str!("../../identities/scope.logos");
    let (before, walk) = scope.split_once("    # The word from `start` up to `end` whose").unwrap();
    let before = ["k", "turn"].iter().fold(before.to_string(), |before, place| {
        let turn = format!("word := parse_tape_view (lines, {place}),");
        assert_eq!(before.matches(&turn).count(), 1, "{turn}");
        before.replace(&turn, &format!("print «{place} {{{place}}}»,\n{turn}"))
    });
    [&format!("#{walk}"), include_str!("../../tests/fixtures/whole_line_walk.logos")].map(|walk| {
        let looks = ["if not (tape@.is_parsed_at(k))", "next := tape@.index_of(k, 1),"];
        let walk = looks.iter().fold(walk.to_string(), |walk, look| {
            assert_eq!(walk.matches(look).count(), 1, "{look}");
            walk.replace(look, &format!("print «look»,\n{look}"))
        });
        // The words of tests/fixtures/stretch_words.logos call both from outside.
        ["_build_to_end", "unparsed_highest_rank"].iter().fold(
            format!("{before}{walk}"),
            |scope, name| {
                let declared = format!("{name} := static ");
                assert_eq!(scope.matches(&declared).count(), 1, "{name}");
                scope.replace(&declared, &format!("{declared}pub "))
            },
        )
    })
}

/// The places whose words have their turn in each of `texts`, the refusal that ends them last, and how
/// many places were looked at for them, by the two of [`traced_scopes`] over the test's words.
fn turns_by_both(texts: &[String]) -> Vec<[(Vec<String>, usize); 2]> {
    let [file, whole] = traced_scopes().map(|scope| {
        let scope = scope.lines().filter(|line| !line.starts_with("import "));
        let mut lines = vec![scope.collect::<Vec<_>>().join("\n"), driver_words()];
        lines.push(include_str!("../../tests/fixtures/stretch_words.logos").to_string());
        lines.extend(texts.iter().map(|text| format!("try read(«open {text})»)")));
        let files = tape_files(
            "lexed := pub fn (text := string) -> @dyad (\n    \
                byte := mut u32 0,\n    \
                return lex_next(text_number(text), &byte, &void)\n\
             )",
        );
        in_one_session(files, lines, 3, |_: &mut (), _, n, p| {
            print::PRINTED.set(Some(Vec::new()));
            let given = p.read_lines(crate::parse::LinesEnd::TextEnd).and_then(|_| p.finish());
            let printed = String::from_utf8(print::PRINTED.take().expect("set above")).unwrap();
            let refusal = given.err().map(|e| match e {
                ParseError::Run(e) => crate::report::run_message(&e),
                e => crate::report::parse_message(&e),
            });
            assert!(n >= 3 || refusal.is_none(), "{refusal:?}");
            let (looks, turns): (Vec<_>, Vec<_>) =
                printed.lines().partition(|&line| line == "look");
            Ok((turns.into_iter().map(String::from).chain(refusal).collect(), looks.len()))
        })
    });
    let both = file.into_iter().zip(whole);
    both.map(|(file, whole)| [file.unwrap(), whole.unwrap()]).collect()
}

/// Each word has its turn where a look at the whole line would give it: the highest `parse_rank` first, and
/// associativity breaks ties (›The driver lexes a segment whole and builds it highest `parse_rank` first‹
/// [[R169]]), whatever a `parse` writes on the way.
#[test]
fn the_driver_written_in_logos_gives_each_word_its_turn_in_order() {
    // Two words of one rank that group each their way, at two ranks, in every order.
    let words = ["+", "onto", "strict", "shy"];
    let (mut lines, mut longest) = (vec![], vec![vec![]]);
    for _ in 0..3 {
        longest = longest
            .iter()
            .flat_map(|line: &Vec<_>| words.map(|word| [&line[..], &[word]].concat()))
            .collect();
        lines.extend(longest.clone());
    }
    let mut texts: Vec<_> = lines
        .iter()
        .map(|line| line.iter().fold("1".to_string(), |text, word| format!("{text} {word} 2")))
        .collect();
    let written = [
        "1 + 2 by 3 + 4 by 5",
        "1 by 2 by 3 ^ 4",
        "1 soon 2 by 3 soon 4 lays 5 + 6",
        "1 + gone gone + 2",
        "1 + 2 lays shy + 3",
        "1 + 2, 3 onto 4 by 5, 6 ^ 7 ^ 8",
        "pass by + 3 onto 4",
        "1 + pass 5mango + 2",
        "1 + stuck 2 + 3",
        "neg 1 + neg 2 by 3",
        "(shy) (shy) (shy) 1",
        "1 + 2 + (by) (shy) 3 * 4",
        "1 + open 2 + 3 onto 4) * 5 onto 6",
        // A turn that builds a stretch of its own, two deep, beside words whose turns go on after it.
        "1 by 2 by 3 drives 4 + 5 by 6",
        "1 by 2 drives 3 + 4 drives 5 by 6 onto 7",
        "1 drives 2 by 3 drives pass 5mango",
        "1 by 2 + 3 finishes 4 by 5 drives 6 + 7",
        "1 + finishes 2 finishes 3 ^ 4 + 5",
        // A word that comes before all that wait, written far from the one whose turn it is.
        "after_all 1 + 2 + 3",
        "1 by 2 drives before_all 3 + 4",
        "1 by 2 by 3 drives 4 before_all 5 + 6 drives 7 + 8",
    ];
    texts.extend(written.map(String::from));
    let given = turns_by_both(&texts);
    let wrong: Vec<_> =
        (texts.iter().zip(&given)).filter(|(_, [file, whole])| file.0 != whole.0).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What the turns of a line cost is in step with its words (›Reading a program takes time in step
/// with its size; no walk runs once per path‹ [[R170]]), and a look at the whole line for each is not.
#[test]
fn the_driver_written_in_logos_looks_at_each_word_a_bounded_number_of_times() {
    let lines: [(&str, &dyn Fn(usize) -> String); 7] = [
        ("one rank", &|n| format!("1{}", " + 1".repeat(n))),
        ("two ranks", &|n| format!("1{}", " * 2 + 3".repeat(n / 2))),
        ("groups right", &|n| format!("1{}", " ^ 2".repeat(n))),
        ("both groupings", &|n| format!("1{}", " + 2 onto 3".repeat(n / 2))),
        ("brackets that wake", &|n| format!("{}1", "(shy) ".repeat(n))),
        ("a lower word put in each time", &|n| format!("1{}", " by 2".repeat(n))),
        ("a higher word put in each time", &|n| "rises ".repeat(n)),
    ];
    let texts: Vec<_> = lines.iter().flat_map(|(_, line)| [line(10), line(20)]).collect();
    let given = turns_by_both(&texts);
    for ((name, _), at) in lines.iter().zip(given.as_chunks::<2>().0) {
        let [[small, small_whole], [large, large_whole]] = at;
        assert!(small.0.len() >= 10 && large.0.len() >= 20, "{name}: {large:?}");
        assert!(2 * large.1 < 5 * small.1, "{name}: {} looks, then {}", small.1, large.1);
        assert!(large_whole.1 > 3 * small_whole.1, "{name}: {} {}", small_whole.1, large_whole.1);
    }
}

/// The two functions the lexer is reached by from a file the start reads.
const LEXER: &str = "text_number := pub extern «logos_text_number» fn (text := string) -> u32,\n\
    lex_next := pub extern «logos_lex_next» fn (text := u32, byte := @mut u32, end := @dyad) -> @dyad";

/// A program reads a text a word at a time, on both tiers: each word moves the byte past itself, a
/// quote, a comment and a number each being one word, and the end of the text gives what stands
/// for it and leaves the byte (›An identity whose work is still done in Rust is written in Logos
/// and calls Rust over the C ABI‹ [[R410]]).
#[test]
fn a_program_reads_a_text_a_word_at_a_time_on_both_tiers() {
    let ends = |text: &str| {
        format!(
            "text := text_number({text}),\n\
             byte := mut u32 0,\n\
             end := here.scope,\n\
             seen := mut i64 0,\n\
             while lex_next(text, &byte, end) != end ( seen = seen * 100 + i64 (byte) ),\n\
             seen * 100 + i64 (byte)"
        )
    };
    for (text, seen) in [("«  »", 0), ("« a.b, 25 «x {y}» -2 #c»", 2_03_04_05_08_18_20_21_24_24)]
    {
        assert_eq!(over_start_file(LEXER, &ends(text)), vec![Ok(seen); 3], "{text}");
    }
    // Two texts are read side by side, and one text from two bytes.
    let two = "a := text_number(«x yy»), b := text_number(«zzz»), end := here.scope,\n\
               i := mut u32 0, j := mut u32 0, k := mut u32 0,\n\
               a1 := lex_next(a, &i, end), b1 := lex_next(b, &j, end),\n\
               a2 := lex_next(a, &i, end), a3 := lex_next(a, &k, end),\n\
               i64 (i) * 100 + i64 (j) * 10 + i64 (k)";
    assert_eq!(over_start_file(LEXER, two), vec![Ok(431); 3]);
}

/// The two files of the tape written in Logos, as the start reads them, `names` standing below the
/// second one's own.
fn tape_files(names: &str) -> Vec<carried::File> {
    let tape = include_str!("../../identities/parse_tape.logos").trim_end();
    vec![
        carried::File::plain(
            "identities/parse_node.logos",
            include_str!("../../identities/parse_node.logos"),
        ),
        carried::File {
            after: Some(parse_tape::read),
            ..carried::File::plain(
                "identities/parse_tape.logos",
                format!("{tape},\n{LEXER},\n{names}").leak(),
            )
        },
    ]
}

/// What a program gives, or its refusal, by the parser built in Rust, then by the driver in
/// identities/scope.logos.
struct BothRuns {
    given: [Result<String, String>; 2],
    /// What it printed, in order, the `free` of what it made included.
    printed: [String; 2],
    /// Of each line its scope holds, whether it is a comment.
    comments: [Vec<bool>; 2],
    /// How many of the program's words identities/scope.logos read itself, and how many it holds.
    words: (usize, usize),
    /// The words whose `parse`, still Rust's, read on in the program, and how many words each read.
    read_by: Vec<(String, usize)>,
    /// How many words Rust looked at ahead of identities/scope.logos, for the points in brackets.
    scanned: usize,
}

/// How many words `text` holds, a quote and a number each being one.
fn words_of(text: &str) -> usize {
    let (mut words, mut chars) = (0, text.chars().peekable());
    let is_part = |c: &char| c.is_alphanumeric() || *c == '_';
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        words += 1;
        if is_part(&c) {
            while chars.next_if(is_part).is_some() {}
        } else if "()[]{},".contains(c) {
        } else {
            while chars.next_if(|c| !is_part(c) && !" ()[]{},".contains(*c)).is_some() {}
        }
    }
    words
}

/// Runs each of `programs` as a line of its own by both parsers, over `files` and `scope`, the text of
/// identities/scope.logos. It reads itself what stands after an `open`, for the other parser a `(`.
fn run_by_both(
    files: Vec<carried::File>,
    scope: &str,
    programs: Vec<String>,
    mut each: impl FnMut(&str, &BothRuns) + Send + 'static,
) {
    let scope = scope.lines().filter(|line| !line.starts_with("import "));
    let session = [scope.collect::<Vec<_>>().join("\n"), SCOPE_WORDS.to_string()];
    on_work_stack(move || {
        let (mut store, mut trie, core) = new_core();
        carried::read_after_start(&mut store, &mut trie, &core, &files).unwrap();
        let mut scopes = ScopeStack::new();
        scopes.push(core.root_scope);
        let mut places = Default::default();
        let mut run = |line: &str, by_logos: bool, kept: bool| {
            print::PRINTED.set(Some(Vec::new()));
            // SAFETY: the open scope is the root, or a session's.
            unsafe { scopes.open_new(&mut store, core.scope) };
            let around = scopes.depth();
            let mut p =
                Parser::new(line, &mut store, &mut trie, &core, std::mem::take(&mut scopes))
                    .with_places(std::mem::take(&mut places))
                    .with_lower(&core.lower);
            let given = p.read_lines(crate::parse::LinesEnd::TextEnd).and_then(|_| p.finish());
            let mut comments = Vec::new();
            // SAFETY: the scope read last is a block of the pass that has just run.
            let given = given.and_then(|last| unsafe {
                let last = if by_logos {
                    let (block, refused) =
                        crate::parse::LAST_READ.take().expect("the text was read to its end");
                    match refused {
                        Some(e) => return Err(e),
                        None => Some((block, p.value_of(block)?)),
                    }
                } else {
                    last
                };
                let block = last.map(|(node, _)| node).filter(|&d| dyad::ty(d) == core.scope);
                let lines = block.and_then(|block| scope::exprs_of(block)).unwrap_or_default();
                comments.extend(lines.iter().map(|&d| numtype::is_comment_type(dyad::ty(d))));
                match last.filter(|&(node, _)| read::gives_value(&core, node).unwrap_or(false)) {
                    Some((node, bits)) => {
                        let ty = type_name(&core, read::output_type(&core, node));
                        let value = display_value(&core, node, bits).map_err(ParseError::Run)?;
                        Ok(format!("{value} : {ty}"))
                    }
                    None => Ok("nothing".to_string()),
                }
            });
            let given = given.map_err(|e| match e {
                ParseError::Run(e) => crate::report::run_message(&e),
                e => crate::report::parse_message(&e),
            });
            let freed = if given.is_ok() {
                p.hand_exit();
                Vec::new()
            } else {
                let freed = p.end_failed_earlier_holds();
                p.exit_after_fault();
                freed
            };
            places = p.take_places();
            scopes = p.into_scopes();
            if given.is_ok() {
                scopes.commit();
            } else {
                scopes.rollback(&mut trie, &freed);
            }
            if !kept {
                scopes.truncate(around - 1);
            }
            let words = store.listed.last().map_or(0, crate::parse::ListedText::words_read);
            let printed = print::PRINTED.take().expect("set above");
            (given, String::from_utf8(printed).expect("a program prints text"), comments, words)
        };
        for line in &session {
            run(line, false, true).0.unwrap();
        }
        for program in programs {
            let rust_text = program.replace("open ", "(");
            let (by_rust, rust_printed, rust_comments, _) =
                run(&format!("({rust_text})"), false, false);
            let text = format!("open {program})");
            crate::parse::WORDS_SCANNED.set(0);
            let (by_logos, logos_printed, logos_comments, read) =
                run(&format!("try read(«{text}»)"), true, false);
            let scanned = crate::parse::WORDS_SCANNED.get();
            let read_by = crate::parse::READ_BY.take().into_iter();
            let both = BothRuns {
                given: [by_rust, by_logos],
                printed: [rust_printed, logos_printed],
                comments: [rust_comments, logos_comments],
                words: (read, words_of(&text)),
                read_by: read_by.map(|(word, read)| (word, words_of(&read))).collect(),
                scanned,
            };
            each(&program, &both);
        }
    });
}

/// Both parsers over the identity files as they are, each program's outcome given to `each`.
fn over_identities(programs: Vec<String>, each: impl FnMut(&str, &BothRuns) + Send + 'static) {
    let names = "lexed := pub fn (text := string) -> @dyad (\n    \
                 byte := mut u32 0,\n    \
                 return lex_next(text_number(text), &byte, &void)\n\
              )";
    run_by_both(tape_files(names), include_str!("../../identities/scope.logos"), programs, each);
}

/// A word built in Rust runs from identities/scope.logos through the one `parse` all such words
/// share: the lines before it have run where it needs what they give, a value that ended reaches the
/// word after it, and an error leaves nothing behind for the next text (›An identity whose work
/// is still done in Rust is written in Logos and calls Rust over the C ABI‹ [[R410]]; ›The pass runs
/// only as far as it must, in order, and never twice‹ [[R288]]).
#[test]
fn the_driver_written_in_logos_runs_the_words_built_in_rust() {
    const RUNS: &[(&str, &str)] = &[
        ("n := mut u64 8, n = 64, t := type ( a := offset n pub i32 ), t.size_bytes", "12 : u64"),
        ("p := type ( a := pub i32, b := pub i32 ), v := p (7, 9), v.b - 1", "8 : i32"),
        (
            "p := type ( a := pub i32, b := pub i32 ), v := p (7, 9), \
             if v.a < v.b (v.b) else (v.a)",
            "9 : i32",
        ),
        ("x := i32 5, y := nosuch", "unknown name `nosuch`"),
        ("x := i32 5, x + 1", "6 : i32"),
        ("# before\nx := i32 5, # between\nx + # inside\n1 # after\n", "6 : i32"),
        ("x := mut i32 1, x = 2, x", "2 : i32"),
        ("(i32) 3", "3 : i32"),
        ("x := array i32 [1, 2], x[1]", "2 : i32"),
        ("g := fn (t := type) -> type ( t ), g(i32) 3", "3 : i32"),
        ("in_scope := fn () -> i32 ( 1 ), in_scope()", "1 : i32"),
        ("vec := 5, vec", "5 : type"),
        ("a := pub i32, pub i32", "pub i32 : type"),
        (
            "x := i32, x",
            "`x` is read before it is written: give it a value with `x = …` in the same block first",
        ),
    ];
    let programs = RUNS.iter().map(|&(program, _)| program.to_string()).collect();
    let mut given = RUNS.iter();
    over_identities(programs, move |program, both| {
        let (_, given) = given.next().unwrap();
        for by in &both.given {
            let (Ok(by) | Err(by)) = by;
            assert_eq!(by, given, "{program}");
        }
    });
}

/// Scopes inside each other are looked through once for a point where the parse needs a value, not
/// once from each scope around it (›Reading a program takes time in step with its size; no walk runs
/// once per path‹ [[R170]]).
#[test]
fn scopes_inside_each_other_are_looked_through_once() {
    const DEPTHS: [usize; 2] = [3, 12];
    let nested = |n: usize| format!("x := i32 1, {}x{}", "x + open ".repeat(n), ")".repeat(n));
    let (mut scanned, mut depths) = (Vec::new(), DEPTHS.into_iter());
    over_identities(DEPTHS.map(nested).to_vec(), move |program, both| {
        let depth = depths.next().unwrap();
        assert_eq!(both.given[1], Ok(format!("{} : i32", depth + 1)), "{program}");
        scanned.push(both.scanned);
        if let [few, many] = scanned[..] {
            // Each scope more is `x`, `+`, `open` and `)`.
            assert_eq!(many - few, 4 * (DEPTHS[1] - DEPTHS[0]), "{scanned:?}");
        }
    });
}

/// A comment is a line of the scope it stands in, before the line it leads and after any other
/// (›A scope's `dyads` fill as its lines complete, and hold everything‹ [[R272]]).
#[test]
fn a_comment_is_the_same_line_of_its_scope_by_both_parsers() {
    const LINES: &[(&str, &[bool])] = &[
        ("# a\n5 # b\n", &[true, false, true]),
        ("# a\nx := i32 5, # b\nx + # c\n1 # d\n", &[true, false, true, false, true, true]),
        // A word in Logos reads another text on the way: its comment is no line of this scope.
        (
            "w := type (\n    \
                 parse_rank := static pub f64 90,\n    \
                 parse := static pub fn (tape := parsing_tape) -> void! ( tape.remove(0) ),\n    \
                 parse_on := static pub fn (tape := parse_tape_view) -> void! (\n        \
                     if (lexed(«# b») != &void) ( try tape.tape@.remove(tape.origin) )\n    \
                 )\n\
             ),\nw 5 # a\n",
            &[false, false, true],
        ),
    ];
    let programs = LINES.iter().map(|&(program, _)| program.to_string()).collect();
    let mut expected = LINES.iter();
    over_identities(programs, move |program, both| {
        let (_, lines) = expected.next().unwrap();
        for by in &both.comments {
            assert_eq!(by, lines, "{program}: {:?}", both.given);
        }
    });
}

/// The programs of tests/fixtures/both_parsers.txt, each by both parsers.
#[test]
fn the_driver_written_in_logos_gives_what_the_rust_one_gives() {
    let mut expected = Vec::new();
    let mut group = ("=", "");
    for line in include_str!("../../tests/fixtures/both_parsers.txt").lines() {
        match line.split_at_checked(1) {
            None | Some(("#", _)) => {}
            Some((kind @ ("=" | "~" | "!" | "/" | "?"), says)) => group = (kind, says.trim()),
            Some(_) => expected.push((line, group)),
        }
    }
    let programs = expected.iter().map(|&(program, _)| program.to_string()).collect();
    let (mut expected, mut wrong) = (expected.into_iter(), Vec::new());
    let mut left = expected.len();
    over_identities(programs, move |program, both| {
        let BothRuns { given: [rust, logos], printed, words, read_by, .. } = both;
        let (_, (kind, says)) = expected.next().unwrap();
        let as_expected = match kind {
            "=" => rust == logos && printed[0] == printed[1],
            "~" => rust.is_ok() && logos.is_ok(),
            "?" => [rust, logos].iter().any(|given| given.as_deref() != Ok(says)),
            _ => {
                rust.is_ok() == (kind == "!") && logos.as_ref().is_err_and(|e| e.starts_with(says))
            }
        };
        if !as_expected {
            wrong.push(format!(
                "{program}\n  Rust {rust:?}\n  Logos {logos:?}, {words:?} words, {read_by:?}\n  \
                 printed {printed:?}"
            ));
        }
        left -= 1;
        assert!(left > 0 || wrong.is_empty(), "{}", wrong.join("\n"));
    });
}

/// The tape written in Logos gives the answers written in tests/fixtures/parse_tape_cases.logos
/// (›The tape is a cheap view with a movable center …‹ [[R250]]).
#[test]
fn the_tape_written_in_logos_answers_the_written_cases() {
    // A file names no category of another, so what raises each one stands in the tape's own.
    let raises = [
        "no_such_link",
        "not_a_position",
        "second_link",
        "second_start",
        "still_shared",
        "tape_index_not_valid",
        "unparsed",
    ]
    .map(|c| format!("{c} := pub fn () -> void! ( error.{c} «» )"))
    .join(",\n");
    let cases = include_str!("../../tests/fixtures/parse_tape_cases.logos");
    assert_eq!(after_start_files(tape_files(&raises), &[cases]), Ok(vec![Ok(20)]));
}

/// A line read on the tape written in Logos ends as its dyads in their order, what the tape refuses
/// names the dyads it is about, no read of a view leaves the line, and a view past its end stops the
/// program.
#[test]
fn the_tape_written_in_logos_reads_a_line_and_says_what_it_refuses() {
    // One link each way is what a tape takes that is not told otherwise.
    let started = "t := mut parse_tape,\n\
         at := mut node,\n\
         try at.set_position(text_number(«1 2 3 4»), 0),\n\
         try t.start(at),\n\
         first := t.first(),\n";
    let programs: &[(&str, Result<i64, &str>)] = &[
        // The fourth word is the last: what stands past it, and left of the first, is the `void` dyad.
        (
            "past := t.get(first, 4), left := t.get(first, -1), last := t.get(first, 3),\n\
             if (past@:type == void) and (left == past) and (last != past) ( i32 1 ) else ( i32 0 )",
            Ok(1),
        ),
        // The second word is put at the first's place too, and the third one ends the line of both.
        (
            "v := parse_tape_view (&t, first), second := try v.next(0),\n\
             u := parse_tape_view (&t, second), before := try u.prev(0), third := v.many(2),\n\
             word := t.get(second, 0),\n\
             try v.set_dyad(word),\n\
             kept := not (v.is_parsed(0)) and before == first and u.prev_count() == 1,\n\
             try t.set_parsed_at(first, true), try t.set_parsed_at(second, true),\n\
             try t.end_line(third[0]),\n\
             a := try t.at(0), b := try t.at(1), rest := try t.stop(),\n\
             if kept and a == word and b == word ( i32 lossy (rest.byte()) ) else ( i32 0 )",
            Ok(5),
        ),
        // The farthest step back leaves the line, and no index beside it ends a line.
        (
            "far := i32 -2147483648, v := parse_tape_view (&t, first),\n\
             a := t.many(first, far), b := v.many(far),\n\
             gone := t.index_of(first, far) == -1 and v.index_of(far) == -1,\n\
             if gone and a[0] == -1 and b[0] == -1 and not (t.ends_line_at(99) or t.ends_line_at(-1) or t.is_unread(99, 0)) (\n    \
                 i32 1\n\
             ) else ( i32 0 )",
            Ok(1),
        ),
        (
            "third := t.index_of(first, 2), n := try t.link(first, third), n",
            Err("second_link: cannot link 1 to 3, a dyad of this tape takes one next and one prev"),
        ),
        (
            "n := try t.next_at(first, 1), n",
            Err("no_such_link: dyad 1 has 1 nexts, so no next number 1"),
        ),
        (
            "v := parse_tape_view (&t, first), n := try v.next(1), n",
            Err("no_such_link: dyad 1 has 1 nexts, so no next number 1"),
        ),
        (
            "third := t.index_of(first, 2), try t.end_line(third), i32 0",
            Err("unparsed: dyad 1 is not parsed, or 3 is not on its path"),
        ),
        (
            "p := try t.stop(), i32 lossy (p.byte())",
            Err("unparsed: the last line has not ended"),
        ),
        (
            "d := try t.at(0), i32 0",
            Err("index_out_of_range: line 0 is asked for and 0 are finished"),
        ),
        (
            "try t.start(at), i32 0",
            Err("not_a_position: reading has started already, or it was given no position"),
        ),
        (
            "v := parse_tape_view (&t, first), w := try v.new_view(-1), w.origin",
            Err("view_outside_tape: Cannot make a view -1 dyads from origin 1"),
        ),
        // Two paths of one length meet at the fourth word, which `many` gives once, beside the third.
        (
            "t.multiple_links = true, second := t.index_of(first, 1),\n\
             a := try t.link(first, t.index_of(first, 2)), b := try t.link(second, t.index_of(second, 2)),\n\
             v := parse_tape_view (&t, a),\n\
             two_on := t.many(a, 2), same := v.many(2), i32 lossy (two_on.size * 10 + same.size)",
            Ok(22),
        ),
        (
            "gone := t.index_of(first, 1), try t.remove(gone),\n\
             t.next_count(-1) + t.prev_count(-1) + t.next_count(gone) + t.prev_count(gone)",
            Ok(0),
        ),
        // One path ends a step before the other, and counts as one `VOID_INDEX`.
        (
            "t.multiple_links = true,\n\
             a := try t.link(first, t.index_of(first, 2)), v := parse_tape_view (&t, a),\n\
             three_on := t.many(a, 3), same := v.many(3), i32 lossy (three_on.size * 10 + same.size)",
            Ok(22),
        ),
        // What a dyad leaves behind is a change at the one before it.
        (
            "second := t.index_of(first, 1), t.changed = second, try t.remove(second), t.changed - first",
            Ok(0),
        ),
        // A type is a word with a `parse`, a name of one too, and a name of any other value has none.
        (
            "byte := mut u32 0, of_type := lex_next(text_number(«i32»), &byte, &void),\n\
             byte = 0, of_value := lex_next(text_number(«true»), &byte, &void),\n\
             a := parse_tape_view.has_parse(&parse_tape), b := parse_tape_view.has_parse(of_type),\n\
             c := parse_tape_view.has_parse(of_value),\n\
             if a and b and not c ( i32 1 ) else ( i32 0 )",
            Ok(1),
        ),
        // Four steps on, both have ended.
        (
            "t.multiple_links = true,\n\
             a := try t.link(first, t.index_of(first, 2)), v := parse_tape_view (&t, a),\n\
             four_on := t.many(a, 4), same := v.many(4), i32 lossy (four_on.size * 10 + same.size)",
            Ok(11),
        ),
        // The third word leaves the tape, though its next has a second prev.
        (
            "t.multiple_links = true, second := t.index_of(first, 1), fourth := t.index_of(first, 3),\n\
             a := try t.link(first, fourth), try t.remove(t.index_of(second, 1)),\n\
             ends := t.many(a, 1),\n\
             if (t.index_of(second, 1)) == ends[1] and ends.size == 2 ( i32 1 ) else ( i32 0 )",
            Ok(1),
        ),
        // Three words wait on one position, which the first link puts at 12. One of them reads on
        // elsewhere, and the word read at 12 leads back to the other two.
        (
            "t.multiple_links = true, second := t.index_of(first, 1), third := t.index_of(first, 2),\n\
             a := try t.link(first, third + 1), b := try t.link(second, 12),\n\
             elsewhere := mut node, try elsewhere.set_position(text_number(«9»), 0),\n\
             try t.read_on(third, elsewhere),\n\
             word := try t.next_at(b, 1), p := try t.prev_at(word, 0), q := try t.prev_at(word, 1),\n\
             if (t.prev_count(word)) == 2 and p == b and q == a ( i32 1 ) else ( i32 0 )",
            Ok(1),
        ),
        // Each write to the line counts as one edit, so the driver sees a `parse` that did only this.
        (
            "t.multiple_links = true, second := t.index_of(first, 1), out := mut i32 0, seen := mut t.edits,\n\
             try t.set_parsed_at(second, true),\n\
             if t.edits == seen + 1 ( out = out + 1 ), seen = t.edits,\n\
             try t.set_dyad_at(second, t.get(first, 0)),\n\
             if t.edits == seen + 1 ( out = out + 10 ), seen = t.edits,\n\
             elsewhere := mut node, try elsewhere.set_position(text_number(«9»), 0),\n\
             try t.read_on(second, elsewhere),\n\
             if t.edits == seen + 1 ( out = out + 100 ), seen = t.edits,\n\
             a := try t.link(first, t.index_of(second, 1)),\n\
             if t.edits == seen + 1 ( out = out + 1000 ), out",
            Ok(1111),
        ),
        (
            "t.multiple_links = true, a := try t.link(first, t.index_of(first, 2)), try t.end_line(a), i32 0",
            Err("still_shared: dyad 7 has 2 nexts and 1 prevs"),
        ),
        (
            "n := try t.prev_at(t.index_of(first, 1), 1), n",
            Err("no_such_link: dyad 2 has 1 prevs, so no prev number 1"),
        ),
        (
            "n := try t.prev_at(t.index_of(first, 1), -1), n",
            Err("no_such_link: dyad 2 has 1 prevs, so no prev number -1"),
        ),
        ("if (t.is_parsed_at(99)) or (t.is_parsed_at(-1)) ( i32 0 ) else ( i32 1 )", Ok(1)),
        (
            "t.multiple_links = true, n := try t.link(first, 99), n",
            Err("tape_index_not_valid: cannot link 1 to 99, tape.size is 4"),
        ),
        // A node takes an index of 30 bits, and one that held a position is a hole with that one link.
        (
            "top := node.max_index, a := mut at, b := mut at, c := mut node,\n\
             try a.set_next(top), try b.set_prev(top), try c.set_position(u32 lossy (top), u32 lossy (top)),\n\
             next_alone := (a.is_hole()) and not (a.has_prev()) and (a.next()) == top,\n\
             prev_alone := (b.is_hole()) and not (b.has_next()) and (b.prev()) == top,\n\
             if next_alone and prev_alone and (c.text()) == (c.byte()) and (c.byte()) == u32 lossy (top) (\n    \
                 i32 1\n\
             ) else ( i32 0 )",
            Ok(1),
        ),
        ("a := mut at, try a.set_next(0), try a.set_prev(0), a.next() + a.prev()", Ok(0)),
        ("try at.set_next(-1), i32 0", Err("index_too_big: Cannot set next to -1")),
        ("try at.set_next(1073741824), i32 0", Err("index_too_big: Cannot set next to 1073741824")),
        ("try at.set_prev(-1), i32 0", Err("index_too_big: Cannot set prev to -1")),
        ("try at.set_prev(1073741824), i32 0", Err("index_too_big: Cannot set prev to 1073741824")),
        (
            "try at.set_position(1073741824, 0), i32 0",
            Err("index_too_big: Cannot set position to byte 0 of text 1073741824"),
        ),
        (
            "try at.set_position(0, 1073741824), i32 0",
            Err("index_too_big: Cannot set position to byte 1073741824 of text 0"),
        ),
    ];
    // `1 , 2`: from each side of the `,` each read of a view gives what stands past an end, however far it goes.
    let around = "t := mut parse_tape,\n\
        at := mut node,\n\
        try at.set_position(text_number(«1 , 2»), 0),\n\
        try t.start(at),\n\
        one := parse_tape_view (&t, t.first()), two := parse_tape_view (&t, t.index_of(t.first(), 2)),\n\
        out := mut i32 0,\n\
        for i in 1..4 (\n    \
            ahead := one.many(i), back := two.many(0 - i),\n    \
            out = out + one.index_of(i) + two.index_of(0 - i) + ahead[0] + back[0],\n    \
            if ahead.size != 1 or back.size != 1 ( out = 0 )\n\
        ),\n\
        out + (try one.next(0)) + (try two.prev(0))";
    let mut lines =
        vec!["i32 0".to_string(), format!("f := fn () -> i32! (\n{around}\n), try f()")];
    lines.extend(programs.iter().enumerate().map(|(n, (program, _))| {
        format!("f{n} := fn () -> i32! (\n{started}{program}\n), try f{n}()")
    }));
    let files = tape_files("none := pub i32 0");
    let given = in_one_session(files, lines, 1, |_: &mut (), _, _, p| {
        p.read_lines(crate::parse::LinesEnd::TextEnd)?;
        Ok(p.finish()?.map(|(_, bits)| bits))
    });
    assert_eq!(given[0], Ok(Some(-14)));
    let wanted = programs.iter().map(|(program, wanted)| {
        let wanted = wanted.map(Some).map_err(|message| match message.contains(": ") {
            true => format!("error.{message}"),
            false => message.to_string(),
        });
        (program, wanted)
    });
    let wrong: Vec<_> =
        wanted.zip(&given[1..]).filter(|((_, wanted), given)| wanted != *given).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}
/// A word is the address of its node, whose type `@` reads, on both tiers (›A `dyad ?` place is
/// transparent: a placeholder for a new node of any type‹ [[R293]]).
#[test]
fn a_word_s_type_is_read_through_its_address_on_both_tiers() {
    let defs = format!(
        "{LEXER},\n\
         is_type := pub fn (w := @dyad) -> i64 ( if (w@:type == type) ( i64 1 ) else ( i64 0 ) ),\n\
         is_scope := pub fn (w := @dyad) -> i64 ( if (w@:type == scope) ( i64 1 ) else ( i64 0 ) )"
    );
    let body = "text := text_number(«i32 25»), byte := mut u32 0, end := here.scope,\n\
                a := lex_next(text, &byte, end), b := lex_next(text, &byte, end),\n\
                c := lex_next(text, &byte, end),\n\
                is_type(a) * 100000 + is_type(b) * 10000 + is_type(c) * 1000\n\
                + is_scope(a) * 100 + is_scope(b) * 10 + is_scope(c)";
    assert_eq!(over_start_file(&defs, body), vec![Ok(100001); 3]);
}

/// What a word of the first text listed is refused with, which depends on the one ending at `byte`.
fn read_two_ways(byte: u32) -> String {
    format!(
        "the word that ends at byte {byte} of text 0 was read in two ways, and the word after it \
         depends on which is meant"
    )
}

/// Where a word of one text is read in two ways, the word after it is given only where it is the
/// same after both, on both tiers: a `-` right of a value subtracts, and right of a type
/// whose `parse` is written in Logos it negates (›`-` negates where a space stands before it and
/// none after, or no value stands to its left; any other `-` subtracts‹ [[R157]]).
#[test]
fn a_word_after_one_read_in_two_ways_is_never_guessed() {
    // `i` reads the text's first word, `j` the same word in `between`, and `i` goes on; `k` reads
    // as many words from the start. Where `i` and `k` end on one word, their three bytes.
    let gives = |text: &str, between: &str, words: usize| {
        let program = |compiled: &str| {
            let rest = |at: &str| -> String {
                (2..words).map(|n| format!("{at}{n} := word(&{at}),\n")).collect()
            };
            format!(
                "x := i32 5,\n\
                 text := text_number({text}),\n\
                 end := here.scope,\n\
                 word := fn (at := @mut u32) -> @dyad ( lex_next(text, at, end) ),\n\
                 {compiled}i := mut u32 0, j := mut u32 0, k := mut u32 0,\n\
                 first_i := word(&i),\n\
                 {between}{}last := word(&i),\n\
                 first_k := word(&k),\n\
                 {}if last == word(&k) ( i64 (i) * 100 + i64 (j) * 10 + i64 (k) ) else ( i64 0 )",
                rest("i"),
                rest("k"),
            )
        };
        let file = carried::File::plain("start.logos", LEXER);
        let programs = [program(""), program("word.compile(),\n")].map(|s| &*s.leak());
        after_start_file(file, &programs).expect("the file reads")
    };
    let as_a_type = "t := type (\n    \
                     x := static type (\n        \
                     parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true )\n    \
                     ),\n    \
                     inner := static pub lex_next(text, &j, end)\n\
                     ),\n";
    let depends = |byte| Err(read_two_ways(byte));
    let declared = "y := type (\n    \
                    parse := static pub fn (tape := parsing_tape) -> void! ( tape.is_constructed[0] = true )\n\
                    ),\n\
                    first_j := word(&j),\n";
    for (text, between, words, given) in [
        ("«x - 1»", as_a_type, 2, depends(1)),
        ("«y - 1»", declared, 2, depends(1)),
        ("«x -1»", as_a_type, 2, Ok(313)),
        ("«x + 1»", as_a_type, 2, Ok(313)),
        ("«x@ - 1»", as_a_type, 3, depends(2)),
        ("«x.@ - 1»", as_a_type, 4, depends(3)),
        ("«x - 1»", "", 2, Ok(303)),
        ("«x - 1»", "first_j := word(&j),\n", 2, Ok(313)),
    ] {
        assert_eq!(gives(text, between, words), vec![given; 2], "{text} {between}");
    }
}

/// One reader reads a word in two ways too: a tight word has nothing to its left for a reader that
/// starts at it, and what stands there for one that comes from the front.
#[test]
fn a_reader_that_starts_inside_a_text_and_then_at_its_front_reads_a_word_in_two_ways() {
    let reads = |at: u32, words: usize| -> String {
        let read = "w = lex_next(text, &i, end),\n".repeat(words);
        format!("i = {at},\n{read}")
    };
    let gives = |before: String| {
        let body = format!(
            "text := text_number(«x@ - 1»), other := text_number(«x@ - 1»), end := here.scope,\n\
             x := i32 5, i := mut u32 0, j := mut u32 0, w := mut end,\n\
             {before}a := w,\n\
             b2 := lex_next(other, &j, end), b1 := lex_next(other, &j, end),\n\
             b := lex_next(other, &j, end),\n\
             if a == b ( i64 (i) * 10 + i64 (j) ) else ( i64 0 )"
        );
        over_start_file(LEXER, &body)
    };
    assert_eq!(gives(reads(1, 1) + &reads(0, 3)), vec![Err(read_two_ways(2)); 3]);
    assert_eq!(gives(reads(0, 2) + &reads(1, 2)), vec![Ok(44); 3]);
    assert_eq!(gives(reads(1, 2)), vec![Ok(0); 3]);
}

/// Each call that lists a text runs, one inside a type made twice too, since a text's number is
/// its own.
#[test]
fn a_type_that_lists_a_text_is_made_anew_by_each_call() {
    let body = "make := fn () -> type (\n    \
                type (\n        \
                k := static pub text_number(«a b»),\n        \
                f := pub i32\n    \
                )\n\
                ),\n\
                a := i64 (make().k), b := i64 (make().k),\n\
                if make() == make() ( i64 -1 ) else ( a * 10 + b )";
    assert_eq!(over_start_file(LEXER, body), vec![Ok(1); 3]);
}

/// A text no call listed, and a byte where no word starts, stop the run with the reason, on both
/// tiers; at the end of a text and past it a program is given what stands for the end.
#[test]
fn a_byte_no_word_can_start_at_stops_the_run() {
    let at = |text: &str, byte: u32| {
        format!(
            "byte := mut u32 {byte}, end := here.scope, w := lex_next({text}, &byte, end),\n\
             if w == end ( i64 1 ) else ( i64 0 )"
        )
    };
    for (body, message) in [
        (at("7", 0), "no text has the number 7"),
        (at("text_number(«æ»)", 1), "byte 1 is inside a character, where no word starts"),
    ] {
        assert_eq!(over_start_file(LEXER, &body), vec![Err(message.to_string()); 3], "{body}");
    }
    assert_eq!(over_start_file(LEXER, &at("text_number(«a»)", 1)), vec![Ok(1); 3]);
    assert_eq!(over_start_file(LEXER, &at("text_number(«a»)", 9)), vec![Ok(1); 3]);
}

/// What a program that reads each of `texts` to its end is given, after the lines `before`: each word
/// with the byte after it, and last what stands for the end, the scope the words are looked up in;
/// as many times as `rounds` says. First with the reader interpreted, then compiled, each with how many
/// blocks the program leaves alive.
fn words_seen(before: &str, texts: &[&str], rounds: usize) -> [(Vec<String>, usize); 2] {
    let program = |compiled: &str| {
        let texts: Vec<String> = texts
            .iter()
            .enumerate()
            .map(|(n, text)| {
                let read = format!("read(text_{n}),\n").repeat(rounds);
                format!("text_{n} := text_number(«{text}»),\n{read}")
            })
            .collect();
        format!(
            "scope_here := here.scope,\n\
             {before}read := fn (text := u32) -> void (\n    \
             byte := mut u32 0,\n    \
             word := mut lex_next(text, &byte, scope_here),\n    \
             while word != scope_here (\n        \
             seen(word, byte, scope_here),\n        \
             word = lex_next(text, &byte, scope_here)\n    \
             ),\n    \
             seen(word, byte, scope_here)\n\
             ),\n\
             {compiled}{}1",
            texts.concat()
        )
    };
    let file: &str = format!(
        "{LEXER},\n\
         seen := pub extern «logos_test_seen» fn (word := @dyad, byte := u32, scope := @dyad) -> void"
    )
    .leak();
    [program(""), program("read.compile(),\n")].map(|src| {
        on_work_stack(move || {
            let (mut store, mut trie, core) = new_core();
            carried::read_text_after_start(&mut store, &mut trie, &core, file)
                .expect("the file reads");
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            // SAFETY: the open scope is the root, a scope node from the store.
            unsafe { scopes.open_new(&mut store, core.scope) };
            let mut p =
                Parser::new(&src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
            p.read_lines(crate::parse::LinesEnd::TextEnd).expect(&src);
            p.finish().and_then(|_| p.end_tail()).and_then(|()| p.exit()).expect(&src);
            let seen = extern_mod::tested::SEEN.take();
            (seen, p.into_runtime().live_allocs())
        })
    })
}

/// A word that cannot be read is given as the dyad that holds its error, with what the lexer says
/// of it, its place in the text and the scope it is looked up in, and the byte goes past it, so the
/// words after it are read, on both tiers (›A constructor meets a constructed cell as a value‹
/// [[R231]]).
#[test]
fn a_word_that_cannot_be_read_holds_its_error_and_the_next_is_read() {
    let nines = format!("a {} b", "9".repeat(50));
    let cases: &[(&str, &[&str])] = &[
        ("", &["0 end"]),
        ("a 2", &["1 unknown_name a", "3 number", "3 end"]),
        (
            "5mango a 2",
            &[
                "6 error.unreadable_word 1:1: unknown name ~5mango~",
                "8 unknown_name a",
                "10 number",
                "10 end",
            ],
        ),
        (
            "a 5mango x",
            &[
                "1 unknown_name a",
                "8 error.unreadable_word 1:3: unknown name ~5mango~",
                "10 x",
                "10 end",
            ],
        ),
        (
            "x 5mango",
            &["1 x", "8 error.unreadable_word 1:3: unknown name ~5mango~", "8 end"],
        ),
        (
            "5mango 6mango 5mango",
            &[
                "6 error.unreadable_word 1:1: unknown name ~5mango~",
                "13 error.unreadable_word 1:8: unknown name ~6mango~",
                "20 error.unreadable_word 1:15: unknown name ~5mango~",
                "20 end",
            ],
        ),
        // A quote that is never closed takes the rest of the text, the line after it too.
        (
            "x,\n\\«b,\nx",
            &[
                "1 x",
                "2 ,",
                "9 error.unreadable_word 2:1: this ~«~ has no ~»~: write ~\\«~ for one as text",
                "9 end",
            ],
        ),
        (
            "«a \\{b», x",
            &[
                "11 error.unreadable_word 1:4: this ~{~ has no ~}~: write ~\\{~ for a brace as text",
                "11 end",
            ],
        ),
        (
            "«æ»,\n  5mango,\nx",
            &[
                "6 string",
                "7 ,",
                "16 error.unreadable_word 2:3: unknown name ~5mango~",
                "17 ,",
                "19 x",
                "19 end",
            ],
        ),
        (
            &nines,
            &[
                "1 unknown_name a",
                "52 error.unreadable_word 1:3: this is not a valid literal",
                "54 unknown_name b",
                "54 end",
            ],
        ),
        // The word stands as a value to the word after it.
        (
            "5mango-2",
            &["6 error.unreadable_word 1:1: unknown name ~5mango~", "7 minus", "8 number", "8 end"],
        ),
        (
            "5mango -2",
            &["6 error.unreadable_word 1:1: unknown name ~5mango~", "8 negate", "9 number", "9 end"],
        ),
        (
            "5mango.x",
            &["6 error.unreadable_word 1:1: unknown name ~5mango~", "7 .", "8 x", "8 end"],
        ),
        // A spelling nothing declares can be read.
        ("1 +æ -2", &["1 number", "3 +", "5 unknown_name æ", "7 negate", "8 number", "8 end"]),
    ];
    let texts: Vec<&str> = cases.iter().map(|&(text, _)| text).collect();
    let expected: Vec<String> =
        cases.iter().flat_map(|(_, seen)| *seen).map(|line| line.replace('~', "`")).collect();
    for (seen, _) in words_seen("x := i32 5,\n", &texts, 1) {
        assert_eq!(seen, expected);
    }
}

/// Each word that cannot be read has one error, which a word read again gives again and nothing
/// frees while the program runs, on both tiers: the blocks alive at a program's end are one for
/// each such word, however many times the text is read (›An owning pointer is `own @T`‹ [[R68]]).
#[test]
fn a_text_read_again_makes_no_second_error_of_a_word_that_cannot_be_read() {
    let text = "5mango ".repeat(1000);
    let read = |rounds| words_seen("", &[&text], rounds);
    for ((none, before), ((once, one), (thrice, three))) in
        read(0).into_iter().zip(read(1).into_iter().zip(read(3)))
    {
        assert_eq!((none.len(), once.len(), thrice.len()), (0, 1001, 3003));
        assert_eq!(once[999], "6999 error.unreadable_word 1:6994: unknown name `5mango`");
        assert!(thrice.chunks(1001).all(|round| round == once));
        assert_eq!((one - before, three - before), (1000, 1000));
    }
}

/// What a word left the word after it is kept once, however many times the text is read, and two
/// that differ in one part alone are both kept (›Reading a program takes time in step with its
/// size; no walk runs once per path‹ [[R170]]).
#[test]
fn what_a_word_leaves_the_next_is_kept_once() {
    let (mut store, trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    // SAFETY: the text is a constant.
    store.listed.push(unsafe { crate::parse::ListedText::new("a.b 5mango - 1 «s»@ -2, c") });
    for _ in 0..100 {
        let mut byte = 0;
        while let Some((cell, _)) =
            crate::parse::lex_next(&s, &trie, &mut store, &core, 0, byte).unwrap()
        {
            byte = cell.end() as u32;
        }
        assert_eq!(byte, 27);
        assert_eq!(store.listed[0].most_answers(), 1);
    }
}

/// The stop names the text, and comes too where the two readings differ in what stands left of the
/// word alone, both a value.
#[test]
fn a_word_read_in_two_ways_stops_with_its_text_named() {
    let program = |before: &str| {
        format!(
            "x := i32 5,\n\
             {before}text := text_number(«x.. -1»), clean := text_number(«x.. -1»), end := here.scope,\n\
             i := mut u32 2, j := mut u32 0, k := mut u32 0, w := mut end, c := mut end,\n\
             w = lex_next(text, &i, end),\n\
             w = lex_next(text, &j, end), w = lex_next(text, &j, end), w = lex_next(text, &j, end),\n\
             c = lex_next(clean, &k, end), c = lex_next(clean, &k, end), c = lex_next(clean, &k, end),\n\
             if w == c ( i64 1 ) else ( i64 0 )"
        )
    };
    let stop = read_two_ways(3);
    assert_eq!(over_start_file(LEXER, &program("")), vec![Err(stop.clone()); 3]);
    let second = stop.replace("of text 0", "of text 1");
    assert_ne!(second, stop);
    assert_eq!(
        over_start_file(LEXER, &program("first := text_number(«»),\n")),
        vec![Err(second); 3]
    );
}

/// A quote, a comment and a plain number are the node their own parse makes, a spelling nothing
/// declares is its `unknown_name`, and any other word is the binding its declaration made, the
/// innermost one, a pattern a program declares among them (›Unknown spellings are two pattern
/// identities‹ [[R252]]).
#[test]
fn a_word_is_its_built_node_or_its_binding() {
    on_work_stack(|| {
        let word = |before: &str, text: &str| {
            let (mut store, mut trie, core) = new_core();
            carried::read_text_after_start(&mut store, &mut trie, &core, LEXER)
                .expect("the file reads");
            let src = format!(
                "{before}byte := mut u32 0, end := here.scope, lex_next(text_number({text}), &byte, end)"
            );
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            // SAFETY: the open scope is the root, a scope node from the store.
            unsafe { scopes.open_new(&mut store, core.scope) };
            let mut p =
                Parser::new(&src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
            p.read_lines(crate::parse::LinesEnd::TextEnd).unwrap();
            let (_, node) = p.finish().unwrap().expect("a word");
            let node = node as DyadPtr;
            // SAFETY: the word is a node from the store, which still lives.
            unsafe {
                let ty = dyad::ty(node);
                if ty == core.binding_ {
                    let b = Binding::read(node);
                    return format!("binding {}", if b.pattern { "of a pattern" } else { "" });
                }
                let text = |n| String::from_utf8(crate::identities::string::text(n).to_vec());
                match () {
                    () if ty == core.string_ => format!("string {}", text(node).unwrap()),
                    () if ty == core.comment_ => {
                        format!("comment {}", text(dyad::head(node).cast()).unwrap())
                    }
                    () if ty == core.unknown_name => format!("unknown {}", text(node).unwrap()),
                    () if ty == core.rational => "number".to_string(),
                    () => "something else".to_string(),
                }
            }
        };
        assert_eq!(word("", "«25 + 1»"), "number");
        assert_eq!(word("", "««a {x} b» c»"), "string a {x} b");
        assert_eq!(word("", "«# a note\n b»"), "comment a note");
        assert_eq!(word("", "«nothing_declares_this»"), "unknown nothing_declares_this");
        assert_eq!(word("", "«+»"), "binding ");
        assert_eq!(word("a := i32 5, ", "«a»"), "binding ");
        assert_eq!(word("regex «[0-9]+[kK]» := i32, ", "«25k»"), "binding of a pattern");
    });
}

/// A word is the binding the scopes open now give its spelling, though the same text gave another
/// before (›Name resolution: a bare name is the innermost declaration of its spelling, `name'n`
/// skips n declarations outward, and a spelling is declared again only in another scope‹
/// [[R335]]).
#[test]
fn a_word_is_the_innermost_binding_of_its_spelling() {
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    // SAFETY: the text is a constant.
    store.listed.push(unsafe { crate::parse::ListedText::new("a") });
    let mut declared = Vec::new();
    for value in [1i32, 2] {
        // SAFETY: each scope opened is a scope node from the store.
        unsafe { s.open_new(&mut store, core.scope) };
        let (binding, _) = place(&mut store, &core, core.i32_, &value.to_ne_bytes());
        // SAFETY: the binding was just built.
        unsafe { s.declare(&mut trie, "a", binding) }.unwrap();
        declared.push(binding);
    }
    for binding in declared.into_iter().rev() {
        let word = crate::parse::lex_next(&s, &trie, &mut store, &core, 0, 0).unwrap().unwrap().0;
        assert_eq!(word.binding(&core), binding);
        s.pop();
    }
    let word = crate::parse::lex_next(&s, &trie, &mut store, &core, 0, 0).unwrap().unwrap().0;
    assert!(word.is_fresh(&core));
}

/// A function with a Rust body written in a type or a `{ … }` has the signature written for it, and
/// is handed its value's word before the written arguments through every door (›`fn` is not a
/// primitive: `fn (…) -> T` is a function's type, and its body the value‹ [[R199]]).
#[test]
fn an_extern_member_is_handed_its_value_s_word_through_every_door() {
    let defs = "digits := pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n\
                words := pub extern «logos_test_words» fn (a := i64) -> i64,\n\
                holder := pub type (\n    \
                n := pub i64,\n    \
                f := static pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n    \
                words := static pub extern «logos_test_words» fn (a := i64) -> i64\n\
                ),\n\
                kept := pub { words := pub extern «logos_test_words» fn (a := i64) -> i64 },\n\
                through := pub fn (f := fn (a := i64, b := i64, c := i64) -> i64) -> i64 ( f(7, 8, 9) ),\n\
                count := pub fn (f := fn (a := i64) -> i64) -> i64 ( f(5) )";
    let place = "h := mut fn (a := i64, b := i64, c := i64) -> i64, h =";
    let counted = "h := mut fn (a := i64) -> i64, h =";
    let same = "fn (a := i64, b := i64, c := i64) -> i64";
    let through = "through(holder.f) + through(digits)";
    let count = "count(holder.words) * 100 + count(kept.words) * 10 + count(words)";
    for (body, value) in [
        (format!("{place} holder.f, h(7, 8, 9)"), 789),
        (format!("{place} holder.f, h = digits, h(7, 8, 9)"), 789),
        (through.into(), 2 * 789),
        ("v := holder(1), v.words(5) * 10 + holder.words(5)".into(), 22),
        ("kept.words(5) * 10 + words(5)".into(), 21),
        (format!("{counted} holder.words, a := h(5), h = words, a * 10 + h(5)"), 21),
        (format!("{counted} kept.words, h(5)"), 2),
        (count.into(), 221),
        (format!("s := holder.f:type == {same}, if s ( i64 1 ) else ( i64 0 )"), 1),
        ("if holder.f:type == digits:type ( i64 1 ) else ( i64 0 )".into(), 1),
        ("if kept.words:type == words:type ( i64 1 ) else ( i64 0 )".into(), 1),
        ("if holder.f:type == words:type ( i64 1 ) else ( i64 0 )".into(), 0),
    ] {
        assert_eq!(over_start_file(defs, &body), vec![Ok(value); 3], "{body}");
    }
    for (body, value) in [
        (format!("through.compile(), {through}"), 2 * 789),
        (format!("count.compile(), {count}"), 221),
    ] {
        assert_eq!(over_start_file(defs, &body)[0], Ok(value), "{body}");
    }
}

/// A function with a Rust body uses no field, so a value of another type calls it, and is not
/// handed to it (›A bare call of a `static` function works on the value the calling body is about‹
/// [[R238]]).
#[test]
fn an_extern_member_called_through_a_value_of_another_type_is_handed_no_value() {
    let defs = "holder := pub type (\n    \
                n := pub i64,\n    \
                f := static pub extern «logos_test_digits» fn (a := i64, b := i64, c := i64) -> i64,\n    \
                given := static pub extern «logos_test_given» fn () -> i64\n\
                ),\n\
                kept := pub { given := pub extern «logos_test_given» fn () -> i64 },\n\
                other := pub type (\n    \
                y := pub i64,\n    \
                f := static pub holder.f,\n    \
                given := static pub holder.given,\n    \
                entry := static pub kept.given\n\
                )";
    for (body, value) in [
        ("v := holder(1), v.given()", 1),
        ("holder.given()", 0),
        ("w := other(1), w.given()", 0),
        ("w := other(1), w.f(7, 8, 9)", 789),
        ("m := { y := pub i64 5, f := pub holder.f }, m.f(7, 8, 9)", 789),
        ("m := { y := pub i64 5, given := pub holder.given }, m.given()", 0),
        ("kept.given()", 1),
        ("w := other(1), w.entry()", 0),
        ("m := { y := pub i64 5, given := pub kept.given }, m.given()", 0),
    ] {
        assert_eq!(over_start_file(defs, body), vec![Ok(value); 3], "{body}");
    }
}

/// An error and a panic of the Rust function reach its caller as errors, whichever tier calls
/// (›Logos calls native code as black-box C-ABI calls; it does not host other languages‹
/// [[R138]]).
#[test]
fn an_extern_function_s_error_and_panic_never_cross_into_machine_code() {
    let defs = "breaks := pub extern «logos_test_panic» fn () -> i64,\n\
                refuses := pub extern «logos_test_refuse» fn () -> i64";
    let missing = crate::report::run_message(&crate::run::RunError::MissingKey);
    for (body, message) in [
        (
            "breaks() + 1",
            "the interpreter stopped inside compiled code: the tested function panics",
        ),
        ("refuses() + 1", &missing),
    ] {
        assert_eq!(over_start_file(defs, body), vec![Err(message.to_string()); 3], "{body}");
    }
}

/// What an `extern` line lacks is refused at that line, as the start reads it (›Foreign code is a
/// declaration, and the C ABI is the common language‹ [[R186]]).
#[test]
fn an_extern_line_that_reaches_no_rust_function_stops_the_start_at_the_line() {
    let takes_signature = "`extern «name»` is followed by the function's signature: write \
                           `extern «name» fn (…) -> T`";
    for (line, at, message) in [
        (
            "f := extern «logos_no_such» fn () -> i64",
            "2:13",
            "`extern «logos_no_such»` names no Rust function this seed exports",
        ),
        (
            "f := extern «» fn () -> i64",
            "2:13",
            "`extern «»` names no Rust function this seed exports",
        ),
        (
            "f := extern «logos_{1}» fn () -> i64",
            "2:13",
            "the name in `extern «…»` is written as plain text: the seed looks it up as it reads \
             the line",
        ),
        ("f := extern «logos_test_seven»", "2:31", takes_signature),
        ("f := extern «logos_test_seven» i64", "2:32", takes_signature),
        (
            "f := extern «logos_test_seven» fn () -> i64 ( 7 )",
            "2:45",
            "a function declared with `extern` has no body here: its body is the Rust function it \
             names",
        ),
        ("f := extern logos_test_seven", "2:13", "`extern` must be followed by a «…» quote"),
        (
            "f := extern «logos_test_seven» fn () -> i64, f := extern «logos_test_seven» fn () -> i64",
            "2:46",
            "`f` is already declared in this scope and still live; a scope declares a spelling once \
             (a name ended by `free f` may be declared again), and a scope inside this one may \
             declare it again",
        ),
        (
            "t := type ( run := static extern «logos_test_fill» fn () -> void )",
            "2:13",
            "the slot `run` works on a value of the type, which only a `fn` written in the slot's \
             own line takes: write the `fn` there, `run := static fn () -> output_type ( … )`, or \
             `-> void` for a type with no `output_type`",
        ),
    ] {
        let (mut store, mut trie, core) = new_core();
        let source = format!("before := i32 1,\n{line}").leak();
        let report = carried::read_text_after_start(&mut store, &mut trie, &core, source);
        let report = report.expect_err(line);
        let want = format!("identities/after_start.logos:{at}: error: {message}");
        assert_eq!(report.lines().next(), Some(&*want), "{line}");
    }
}

/// Only the files the start reads see `extern`: a program has no such name, one it declares itself
/// is its own, and a start file's private names stay its own too (›Effect identities are
/// fail-closed; pure computation is ambient‹ [[R89]]).
#[test]
fn a_program_sees_no_extern() {
    let file = || carried::File::plain("start.logos", "hidden := i32 1, shown := pub i32 2");
    let unknown = |name: &str| Err(format!("unknown name `{name}`"));
    let programs = [
        "f := extern «logos_test_seven» fn () -> i64, f()",
        "f := fn () -> i64 ( g := extern «logos_test_seven» fn () -> i64, g() ), f()",
        "hidden",
        "extern := i32 5, extern + shown",
    ];
    let gives = after_start_file(file(), &programs).expect("the file reads");
    assert_eq!(gives, [unknown("extern"), unknown("extern"), unknown("hidden"), Ok(7)]);
    let (mut store, mut trie, core) = new_core();
    let other = carried::File::plain("other.logos", "x := hidden");
    let report = carried::read_after_start(&mut store, &mut trie, &core, &[file(), other]);
    let report = report.expect_err("the name is the first file's own");
    assert!(report.starts_with("other.logos:1:6: error: unknown name `hidden`"), "{report}");
}

/// The bits a caller reads of a Rust function are the ones its row gives.
#[test]
fn an_extern_function_carries_the_effect_of_its_rust_code() {
    let (mut store, mut trie, core) = new_core();
    let source =
        "fill := pub extern «logos_test_fill» fn (to := @mut i64, value := i64) -> void,\n\
                  seven := pub extern «logos_test_seven» fn () -> i64";
    carried::read_text_after_start(&mut store, &mut trie, &core, source).expect("the file reads");
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    let effect = |name: &str| {
        let f = scopes.resolve(&trie, name).expect("the name is the root's").identity;
        // SAFETY: the name denotes the function just read.
        unsafe { crate::parse::fn_effect(f) }
    };
    assert_eq!((effect("fill"), effect("seven")), (crate::parse::EFFECT_RUNS, 0));
}

/// What `call` gives, an `i64`, over a start that read tests/fixtures/owned_map.logos and `made`,
/// which makes an empty map of `key`s and `value`s: with the function `g := g_text` and the map's
/// own interpreted, then compiled. A `bag` owns memory, and `freed` sums the `n` of each one freed.
fn over_owned_map(key: &str, value: &str, g: &str, call: &str) -> Vec<Result<i64, String>> {
    let defs = format!(
        "{map},\n\
         freed := pub mut i64 0,\n\
         bag := pub type (\n    \
         n := pub mut i64 ?,\n    \
         free := static pub fn () -> void ( freed = freed + n )\n\
         ),\n\
         map := pub type map_of({key}, {value}),\n\
         made := pub fn () -> map (\n    \
         v := mut map,\n    \
         p := (alloc 0 of mut map.entry ?).value,\n    \
         q := (alloc 0 of mut {value} ?).value,\n    \
         v.entries = move p,\n    \
         v.values = move q,\n    \
         v.size = 0,\n    \
         v.capacity = 0,\n    \
         move v\n\
         )",
        map = include_str!("../../tests/fixtures/owned_map.logos").trim_end(),
    );
    let compile = "map.slot.compile(),\nmap.at.compile(),\nmap.set.compile(),\ng.compile(),\n";
    let programs =
        [format!("g := {g},\n{call}"), format!("g := {g},\n{compile}{call}")].map(|s| &*s.leak());
    let file = carried::File::plain("start.logos", defs.leak());
    after_start_file(file, &programs).expect("the file reads")
}

/// A map written in Logos finds each type of key a `hashmap` takes: a text by what it says, a
/// `dyad` by the type and the value of its node, any other key by its bits (›An identity whose work
/// is still done in Rust is written in Logos and calls Rust over the C ABI‹ [[R410]]).
#[test]
fn a_map_written_in_logos_finds_every_type_of_key() {
    let mut rows: Vec<(&str, String, &str, i64)> = Vec::new();
    for (key, far) in [
        ("i8", "-1"),
        ("i16", "-1"),
        ("i32", "-1"),
        ("i64", "-1"),
        ("u8", "255"),
        ("u16", "65535"),
        ("u32", "4294967295"),
        ("u64", "9223372036854775807"),
    ] {
        let body = format!(
            "m := mut made(), m.set({far}, 1), m.set(0, 2), m.set({far}, 3), \
             if (m.slot(1) < 0) ( m.at({far}) * 100 + m.at(0) * 10 + i64 lossy (m.size) ) else ( 0 )"
        );
        rows.push((key, format!("fn () -> i64 ( {body} )"), "g()", 322));
    }
    let texts = "m := mut made(), m.set(«one», 1), m.set(«», 2), m.set(«one», 3), \
                 m.set(«longer than one word», 4), \
                 if (m.slot(«on») < 0) ( m.at(«one») * 100 + m.at(«») * 10 + m.at(«longer than one word») ) \
                 else ( 0 )";
    rows.push(("string", format!("fn () -> i64 ( {texts} )"), "g()", 324));
    let types = "m := mut made(), m.set(i32, 1), m.set(string, 2), m.set(i32, 3), \
                 if (m.slot(i64) < 0) ( m.at(i32) * 10 + m.at(string) ) else ( 0 )";
    rows.push(("type", format!("fn () -> i64 ( {types} )"), "g()", 32));
    let nodes = "m := mut made(), m.set(a, 1), m.set(b, 2), m.set(a, 3), \
                 if (m.slot(c) < 0) ( m.at(a) * 10 + m.at(b) ) else ( m.at(c) )";
    let nodes = format!("fn (a := dyad, b := dyad, c := dyad) -> i64 ( {nodes} )");
    for (call, value) in [
        ("g(1 + 2, 3 * 4, 5 + 2)", 32),
        ("g(1 + 2, 3 * 4, 1 + 2)", 3),
        ("g(i32 3, i64 3, u8 3)", 32),
        ("g(i32, string, i64)", 32),
        ("g(i32, string, i32)", 3),
        ("g(string, «a text», i32 1)", 32),
    ] {
        rows.push(("dyad", nodes.clone(), call, value));
    }
    let made =
        "m := mut made(), for i in 0..3 ( d := dyad (i64 i), m.set(d, i) ), i64 lossy (m.size)";
    rows.push(("dyad", format!("fn () -> i64 ( {made} )"), "g()", 3));
    let held = "m := mut made(), d := dyad (i64 5), m.set(d, 1), m.at(d)";
    rows.push(("dyad", format!("fn () -> i64 ( {held} )"), "g()", 1));
    for (key, g, call, value) in rows {
        assert_eq!(over_owned_map(key, "i64", &g, call), vec![Ok(value); 2], "{key}: {g}");
    }
}

/// Two `dyad` keys of a map written in Logos are one where their types and their values are the
/// same, the fields of a record each by what it holds, and a key that owns memory is refused
/// (›A declared hashmap is the empty map‹ [[R17]]).
#[test]
fn a_dyad_key_of_a_map_written_in_logos_is_its_type_and_its_value() {
    const ONE: i64 = 22;
    const TWO: i64 = 12;
    let given = "fn (a := dyad, b := dyad) -> i64 ( \
                     m := mut made(), m.set(a, 1), m.set(b, 2), m.at(a) * 10 + m.at(b) \
                 ),\n\
                 f1 := fn () -> i32 ( 1 ),\n\
                 f2 := fn () -> i32 ( 1 ),\n\
                 gap := type ( a := pub u8 ?, b := pub i64 ? ),\n\
                 named := type ( n := pub string ?, k := pub i32 ? ),\n\
                 typed := type ( t := pub type ? ),\n\
                 held := type ( d := pub mut dyad ? ),\n\
                 one_of := type union ( i := mut i32, f := mut f32, s := mut string ),\n\
                 five := fn () -> held ( p := dyad (i32 5), held (p) ),\n\
                 k1 := mut five(),\n\
                 k2 := mut five(),\n\
                 ring := type ( \
                     parse_rank := static pub fn.parse_rank, \
                     associativity := static pub right, \
                     parse := static pub fn (tape := parsing_tape) -> void! ( \
                         k1.d = tape[1], k2.d = tape[2], tape[0] = tape[1], \
                         tape.is_constructed[0] = true, tape.remove(1), tape.remove(1) \
                     ) \
                 ),\n\
                 same := fn () -> i64 ( \
                     p := dyad (i32 5), q := dyad (i32 5), g(held (p), held (q)) \
                 ),\n\
                 other := fn () -> i64 ( \
                     p := dyad (i32 5), q := dyad (u8 5), g(held (p), held (q)) \
                 ),\n\
                 owns := fn () -> i64 ( p := dyad (bag (1)), k := held (p), g(k, k) )";
    for (call, value) in [
        ("g(i32 5, i32 5)", ONE),
        ("g(i32 5, u8 5)", TWO),
        ("a := dyad (i32 5),\nb := dyad (i32 5),\ng(a, b)", ONE),
        ("g(f64 0.0, f64 0.0)", ONE),
        ("g(f64 0.0, f64 0.0 * f64 -1.0)", TWO),
        ("g(«ab», «ab»)", ONE),
        ("g(«ab», «ac»)", TWO),
        ("g(i32, i32)", ONE),
        ("g(i32, u8)", TWO),
        ("g(f1, f1)", ONE),
        ("g(f1, f2)", TWO),
        ("g(gap (1, 2), gap (1, 2))", ONE),
        ("g(gap (1, 2), gap (1, 3))", TWO),
        ("g(named («ab», 2), named («ab», 2))", ONE),
        ("g(named («ab», 2), named («ac», 2))", TWO),
        ("g(typed (i32), typed (i32))", ONE),
        ("g(typed (i32), typed (u8))", TWO),
        ("same()", ONE),
        ("other()", TWO),
        ("a := mut one_of,\na.s = «ab»,\nb := mut one_of,\nb.s = «ab»,\ng(a, b)", ONE),
        ("a := mut one_of,\na.i = 0,\nb := mut one_of,\nb.f = 0.0,\ng(a, b)", TWO),
        ("n := ring k1 k2,\ng(k1, k2)", ONE),
    ] {
        assert_eq!(over_owned_map("dyad", "i64", given, call), vec![Ok(value); 2], "{call}");
    }
    for call in [
        "k := bag (1),\ng(k, k)",
        "k := mut vec i32 [1, 2],\ng(k, k)",
        "k := mut hashmap i32 -> i32,\ng(k, k)",
        "k := (alloc 1 of mut i32 5).value,\ng(k, k)",
        "owns()",
    ] {
        for ran in over_owned_map("dyad", "i64", given, call) {
            let refused = ran.expect_err("a key no read finds again");
            assert!(refused.contains("this `dyad` key owns memory"), "{call}: {refused}");
        }
    }
}

/// A map written in Logos grows as `vec` does, and gives every key it was given and no other: keys
/// that start at one slot, the last of the block, and two keys of one hash included.
#[test]
fn a_map_written_in_logos_keeps_every_key_as_it_grows() {
    let missing = || Err("error.missing_key: the map holds no such key".to_string());
    for (body, gives) in [
        (
            "for i in 0..100 ( m.set(i, i * 2) ), s := mut i64 0, \
             for i in 0..100 ( if (m.at(i) == i * 2) ( s = s + 1 ) ), \
             s * 1000 + i64 lossy (m.capacity)",
            Ok(100_256),
        ),
        ("for i in 0..100 ( m.set(i, i) ), m.at(100)", missing()),
        ("m.at(0)", missing()),
        (
            "m.set(0, 1), m.set(9, 2), m.set(17, 3), \
             if (m.slot(21) < 0) ( m.slot(0) * 100 + m.slot(9) * 10 + m.slot(17) ) else ( -1 )",
            Ok(301),
        ),
        (
            "m.set(-7046029254386353131, 1), m.set(602011719280736711, 2), \
             m.at(-7046029254386353131) * 100 + m.at(602011719280736711) * 10 \
             + i64 lossy (m.size)",
            Ok(122),
        ),
    ] {
        let g = format!("fn () -> i64 ( m := mut made(), {body} )");
        assert_eq!(over_owned_map("i64", "i64", &g, "g()"), vec![gives; 2], "{body}");
    }
}

/// A map written in Logos says nothing of how it is copied, and neither of two copies sees what the
/// other is given (›Every type's copy is made from its fields, the same way for every type: a type
/// writes no copy of its own‹ [[R107]]), an empty map and one of values that own memory included.
#[test]
fn a_copied_map_written_in_logos_is_a_map_of_its_own() {
    let apart = "if (m.slot(3) < 0 and n.slot(2) < 0)";
    for (value, body, gives) in [
        (
            "i64",
            format!(
                "m.set(1, 4), n := mut m, m.set(1, 5), m.set(2, 6), n.set(1, 7), n.set(3, 8), \
                 {apart} ( m.at(1) * 1000 + m.at(2) * 100 + n.at(1) * 10 + n.at(3) ) else ( 0 )"
            ),
            5678,
        ),
        (
            "i64",
            format!(
                "n := mut m, m.set(2, 6), n.set(3, 8), \
                 {apart} ( m.at(2) * 10 + n.at(3) ) else ( 0 )"
            ),
            68,
        ),
        (
            "bag",
            format!(
                "a := bag (4), m.set(1, move a), n := mut m, b := bag (5), m.set(2, move b), \
                 c := bag (6), n.set(1, move c), d := bag (7), n.set(3, move d), {apart} ( \
                 (m.values + m.slot(1))@.n * 1000 + (m.values + m.slot(2))@.n * 100 \
                 + (n.values + n.slot(1))@.n * 10 + (n.values + n.slot(3))@.n ) else ( 0 )"
            ),
            4567,
        ),
    ] {
        let g = format!("fn () -> i64 ( m := mut made(), {body} )");
        assert_eq!(over_owned_map("i64", value, &g, "g()"), vec![Ok(gives); 2], "{body}");
    }
}

/// A map written in Logos frees each value it owns once: one it was given, one another was written
/// over, one it moved as it grew, and one of a copy. `set` is handed a value and keeps a copy of it,
/// so a value set once is freed twice.
#[test]
fn a_map_written_in_logos_frees_each_value_once() {
    let five = "for i in 0..5 ( b := bag (place), m.set(i, move b), place = place * 10 )";
    for (body, freed) in [
        ("m.size = 0".into(), 0),
        ("b := bag (1), m.set(1, move b)".into(), 2),
        ("b := bag (1), m.set(1, move b), c := bag (10), m.set(1, move c)".into(), 22),
        (five.into(), 22222),
        (format!("{five}, n := mut m"), 33333),
        (format!("{five}, n := mut m, b := bag (100000), n.set(0, move b)"), 233_333),
    ] {
        let g = format!("fn () -> void ( m := mut made(), place := mut i64 1, {body} )");
        assert_eq!(over_owned_map("i64", "bag", &g, "g(), freed"), vec![Ok(freed); 2], "{body}");
    }
}

/// The search of a block of entries reads a key's own bytes and no padding behind them, takes two
/// nodes of one text as one key, and says where it read no entry at all.
#[test]
fn a_block_of_entries_is_searched_by_a_key_s_own_bytes() {
    let (mut store, _trie, core) = new_core();
    let one = string::build_text(&mut store, core.string_, b"one text");
    let same = string::build_text(&mut store, core.string_, b"one text");
    let other = string::build_text(&mut store, core.string_, b"one texu");
    assert_ne!(one, same, "two nodes");
    let i8_ = core.numtypes[NumType::I8 as usize];
    let i64_ = core.numtypes[NumType::I64 as usize];
    let mut rt = Runtime::new(&core, &mut store);
    let mut hash = |t: DyadPtr, key: i64| {
        // SAFETY: `key` is a key of the type `t`.
        unsafe { entries::key_hash(&mut rt, &[t as i64, key]) }.expect("a hash")
    };
    assert_eq!(hash(i8_, -1), hash(i8_, 0xff), "a byte, however wide its word");
    assert_eq!(hash(core.string_, one as i64), hash(core.string_, same as i64), "one text");
    assert_ne!(hash(core.string_, one as i64), hash(core.string_, other as i64), "two texts");
    let (zero, byte) = (-7_046_029_254_386_353_131, hash(i8_, -1));
    assert_eq!(hash(i64_, zero), 1, "a hash of 0 would mark an empty slot");
    let text = hash(core.string_, one as i64);
    let mut slot = |block: &[[i64; 2]], t: DyadPtr, hash: i64, key: i64| {
        let at = if block.is_empty() { 0 } else { block.as_ptr() as i64 };
        let words = [at, 16, block.len() as i64, t as i64, hash, key];
        // SAFETY: `block` is entries of sixteen bytes, each a hash and a key of the type `t`.
        unsafe { entries::key_slot(&mut rt, &words) }.expect("a slot")
    };
    let padded = 0x5555_5555_5555_55ff;
    assert_eq!(slot(&[[byte, padded]], i8_, byte, -1), 0);
    assert_eq!(slot(&[[text, one as i64]], core.string_, text, same as i64), 0);
    assert_eq!(slot(&[[text, other as i64]], core.string_, text, same as i64), -2, "a full block");
    assert_eq!(slot(&[[5, 1], [0, 0], [0, 0], [5, 2]], i64_, 5, 2), -2, "stops at an empty slot");
    assert_eq!(slot(&[[0, 0], [5, 1], [5, 2], [0, 0]], i64_, 5, 2), 2);
    assert_eq!(slot(&[[7, 4], [0, 0], [3, 1], [7, 3]], i64_, 7, 4), 0, "round the end");
    assert_eq!(slot(&[[7, 4], [0, 0], [3, 1], [7, 3]], i64_, 7, 5), -2, "round the end");
    assert_eq!(slot(&[], i64_, 5, 2), -1, "no block");
}

/// A node is a relation node exactly where its type word is the one `relation`, also where the node
/// is null, has no type word, or is typed by a type with no record (›The dyad's read surface: two
/// fields, and the type answers the rest‹ [[R278]]).
#[test]
fn a_node_is_a_relation_node_exactly_where_its_type_is_relation() {
    use crate::identities::gate::{is_node, is_value, value_under};
    use crate::identities::meta::kind_of;
    let (mut store, mut trie, core) = new_core();
    let mut s = ScopeStack::new();
    s.push(core.root_scope);
    let source = "f := fn (a := i32) -> i32 ( a + 1 ),\nx := mut i32 5,\ny := mut f(x)";
    let mut p = Parser::new(source, &mut store, &mut trie, &core, s);
    p.parse_sequence().expect("the program reads");
    let null = std::ptr::null_mut();
    let untyped = store.alloc_leaf(null);
    let no_record = store.alloc_leaf(core.type_);
    let of_no_record = store.alloc_leaf(no_record);
    // SAFETY: every node is null or from the store.
    unsafe {
        for node in [null, untyped, no_record, of_no_record] {
            assert!(!is_node(node) && !is_value(node) && value_under(node) == node);
        }
        assert_eq!(kind_of(no_record), None);

        let (mut relations, mut marked, mut calls) = (0, 0, 0);
        for node in store.iter() {
            let ty = dyad::ty(node);
            assert_eq!(is_node(node), ty == core.relation, "{node:?}");
            let over = if ty.is_null() { null } else { dyad::ty(ty) };
            assert_eq!(is_value(node), !over.is_null() && over == core.relation, "{node:?}");
            relations += usize::from(is_node(node));
            marked += usize::from(is_value(node));
            calls += usize::from(!ty.is_null() && kind_of(ty).is_none());
        }
        assert!(relations > 0 && marked > 0 && calls > 0, "{relations} {marked} {calls}");
    }
}

/// A field's `?` node holds `[type, default]` and none of the operands of the type it stands for
/// (›A dyad is a type and a value: one block, the type word first, and its identity is its
/// address‹ [[R151]]), so a gate over a field's type word changes nothing about whether the type
/// builds: a hole of a type word of the start that builds with no gate, however its type is
/// written, builds under each gate too.
#[test]
fn a_hole_of_every_type_word_of_the_start_builds_under_every_gate() {
    let (built, refused) = on_work_stack(|| {
        let (mut store, mut trie, core) = new_core();
        let mut bindings = trie.declared_in(core.root_scope);
        bindings.sort_unstable();
        bindings.dedup();
        // SAFETY: each is a binding the start declared, in the store.
        let mut words: Vec<String> = unsafe {
            bindings
                .into_iter()
                .filter(|&binding| meta::kind_of(Binding::read(binding).dyad).is_some())
                .map(|binding| Binding::spelling(binding))
                .filter(|word| word.starts_with(|c: char| c.is_ascii_alphabetic()))
                .collect()
        };
        words.sort_unstable();
        words.dedup();
        let mut gives = |src: &str| -> Result<i64, String> {
            let mut scopes = ScopeStack::new();
            scopes.push(core.root_scope);
            // SAFETY: the open scope is the root, a scope node from the store.
            unsafe { scopes.open_new(&mut store, core.scope) };
            let mut p =
                Parser::new(src, &mut store, &mut trie, &core, scopes).with_lower(&core.lower);
            let given = p
                .read_lines(crate::parse::LinesEnd::TextEnd)
                .and_then(|_| p.finish())
                .and_then(|given| p.end_tail().map(|()| given))
                .map_err(|e| crate::report::parse_message(&e))?;
            let (node, bits) = given.ok_or("no value")?;
            // SAFETY: `node` is the line that gave the program its value, `bits` that value.
            Ok(unsafe { rational::as_number(&core, node, bits) })
        };
        let mut built = Vec::new();
        let mut refused = Vec::new();
        for word in &words {
            let holes = |gate: &str| {
                [
                    format!("pt := type ( e := {gate}{word} ? ), 1"),
                    format!("pt := type ( e := {gate}({word}) ? ), 1"),
                    format!("pt := type ( e := {gate}logos_v0_1_0.{word} ? ), 1"),
                    format!("w := type {word}, pt := type ( e := {gate}w ? ), 1"),
                ]
            };
            for (form, ungated) in holes("").iter().enumerate() {
                if gives(ungated) != Ok(1) {
                    continue;
                }
                built.push(word.clone());
                for gate in ["pub ", "mut ", "lossy ", "pub mut "] {
                    let gated = &holes(gate)[form];
                    let given = gives(gated);
                    if given != Ok(1) {
                        refused.push(format!("{gated}: {given:?}"));
                    }
                }
            }
        }
        (built, refused)
    });
    assert!(refused.is_empty(), "{}", refused.join("\n"));
    for word in ["fn", "if", "for", "while", "lex", "catch", "abort"] {
        assert!(built.iter().any(|built| built == word), "a hole of `{word}` builds");
    }
}
