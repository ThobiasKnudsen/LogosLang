// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What `translations` holds for a type: every instruction of every number type run by the
//! interpreter and as its entry compiles it, and what an entry of a program's own does.

use super::*;
use crate::dyad;
use crate::identities::numtype::{encode_from_i128, NumType};
use crate::identities::tests::on_work_stack;
use crate::parse::FN_BCODE;
use crate::run::Runtime;

const TYPES: [NumType; 10] = [
    NumType::I8,
    NumType::I16,
    NumType::I32,
    NumType::I64,
    NumType::U8,
    NumType::U16,
    NumType::U32,
    NumType::U64,
    NumType::F32,
    NumType::F64,
];

/// Each operator with the member of a number type that is its instruction.
const ARITHMETIC: [(&str, &str); 5] =
    [("+", "add"), ("-", "sub"), ("*", "mul"), ("/", "div"), ("%", "rem")];
const COMPARISONS: [(&str, &str); 6] =
    [("<", "lt"), ("<=", "le"), (">", "gt"), (">=", "ge"), ("==", "eq"), ("!=", "ne")];

/// The operators of [`ARITHMETIC`] and of [`COMPARISONS`] that `t` has: `%` over floats is no
/// operation.
fn groups(t: NumType) -> [Vec<(&'static str, &'static str)>; 2] {
    let arithmetic = ARITHMETIC.into_iter().filter(|&(op, _)| !(t.is_float() && op == "%"));
    [arithmetic.collect(), COMPARISONS.to_vec()]
}

/// The words of the values of `t` whose pairs reach every edge of an instruction.
fn edges(t: NumType) -> Vec<i64> {
    if t == NumType::F32 {
        let smallest = f32::from_bits(1);
        return [
            0.0,
            1.0,
            2.0,
            7.0,
            0.1,
            f32::MAX,
            f32::MIN_POSITIVE,
            smallest,
            f32::INFINITY,
            f32::NAN,
        ]
        .into_iter()
        .flat_map(|v: f32| [v, -v])
        .map(|v| i64::from(v.to_bits()))
        .collect();
    }
    if t == NumType::F64 {
        let smallest = f64::from_bits(1);
        return [
            0.0,
            1.0,
            2.0,
            7.0,
            0.1,
            f64::MAX,
            f64::MIN_POSITIVE,
            smallest,
            f64::INFINITY,
            f64::NAN,
        ]
        .into_iter()
        .flat_map(|v: f64| [v, -v])
        .map(|v| v.to_bits() as i64)
        .collect();
    }
    let bits = t.bytes() * 8;
    let (least, most) = if t.is_signed_int() {
        (-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1)
    } else {
        (0, (1_i128 << bits) - 1)
    };
    // The middle of the range is where a type without a sign and one with it part.
    let middle = most / 2;
    let mut values = vec![least, least + 1, middle, middle + 1, most - 1, most, 0, 1, 2, 7];
    if t.is_signed_int() {
        values.extend([-1, -2, -7]);
    }
    values.into_iter().map(|v| encode_from_i128(t, v)).collect()
}

/// Whether the words `a` and `b` of `t` are one value, any NaN beside any other.
fn same(t: NumType, a: i64, b: i64) -> bool {
    match t {
        NumType::F32 => {
            let nan = |w: i64| f32::from_bits(w as u32).is_nan();
            a == b || nan(a) && nan(b)
        }
        NumType::F64 => {
            let nan = |w: i64| f64::from_bits(w as u64).is_nan();
            a == b || nan(a) && nan(b)
        }
        _ => a == b,
    }
}

impl Fixture {
    /// What the function `f` gives for the words `args`.
    fn apply(&mut self, f: DyadPtr, args: &[i64]) -> i64 {
        let mut rt = Runtime::new(&self.core, &mut self.store);
        // SAFETY: `f` is a function a program gave, `args` a word for each of its number
        // parameters, and it gives a number.
        unsafe { rt.apply_values(f, args) }.expect("a number instruction stops no program")
    }
}

/// Where `a op b` over two values of `t`, compiled by the entry of the instruction `by`, gives
/// something else than interpreted.
fn parted(fixture: &mut Fixture, t: NumType, (op, member): (&str, &str), by: &str) -> Vec<String> {
    let name = t.spelling();
    let gives = if COMPARISONS.contains(&(op, member)) { "bool" } else { name };
    let f = format!("fn (a := {name}, b := {name}) -> {gives} ( a {op} b )");
    let interpreted = fixture.function(&f).expect("the function is read");
    let compiled = fixture
        .function(&format!(
            "own := ({name}.{member}.translations)[cr],\n\
             {name}.{member}.translations.set(cr, ({by}.translations)[cr]),\n\
             f := {f},\nf.compile(),\n{name}.{member}.translations.set(cr, own),\nf"
        ))
        .unwrap_or_else(|e| panic!("{f} by the entry of `{by}`: {e}"));
    // SAFETY: both are functions, whose fields stand in their value.
    let code = |f| unsafe { *(dyad::value(f) as *const DyadPtr).add(FN_BCODE) };
    assert!(code(interpreted).is_null() && !code(compiled).is_null(), "{f}: one runs each way");
    let edges = edges(t);
    let mut parted = Vec::new();
    for &a in &edges {
        for &b in &edges {
            let run = fixture.apply(interpreted, &[a, b]);
            let built = fixture.apply(compiled, &[a, b]);
            let of = if gives == "bool" { NumType::I32 } else { t };
            if !same(of, run, built) {
                parted.push(format!("{name}: {a:#x} {op} {b:#x} is {run:#x}, compiled {built:#x}"));
            }
        }
    }
    parted
}

#[test]
fn a_number_instruction_gives_the_same_interpreted_and_compiled() {
    let mut fixture = Fixture::new();
    let mut wrong = Vec::new();
    for t in TYPES {
        for op in groups(t).concat() {
            wrong.extend(parted(&mut fixture, t, op, &format!("{}.{}", t.spelling(), op.1)));
        }
    }
    assert!(wrong.is_empty(), "{} parted:\n{}", wrong.len(), wrong.join("\n"));
}

/// The comparison above finds an instruction translated as another: as any other of its group, or
/// as the same one of the type of its width with the other sign, where the sign decides.
#[test]
fn an_instruction_translated_as_its_neighbour_parts_from_the_interpreted_one() {
    let mut fixture = Fixture::new();
    let mut missed = Vec::new();
    for t in TYPES {
        let name = t.spelling();
        for group in groups(t) {
            for &op in &group {
                let others = group.iter().filter(|&&other| other != op);
                let mut neighbours: Vec<_> =
                    others.map(|(_, member)| format!("{name}.{member}")).collect();
                let signless = ["+", "-", "*", "==", "!="].contains(&op.0);
                if !t.is_float() && !signless {
                    let sign = if t.is_signed_int() { "u" } else { "i" };
                    neighbours.push(format!("{sign}{}.{}", &name[1..], op.1));
                }
                for by in neighbours {
                    if parted(&mut fixture, t, op, &by).is_empty() {
                        missed.push(format!("`{name}.{}` translated as `{by}`", op.1));
                    }
                }
            }
        }
    }
    assert!(missed.is_empty(), "the comparison misses:\n{}", missed.join("\n"));
}

/// ›Integer `/` and `%` are total and saturate; float `%` does not exist‹ [[R159]].
#[test]
fn a_signed_number_divided_by_zero_gives_the_end_of_its_type_on_its_own_side() {
    let mut fixture = Fixture::new();
    let mut wrong = Vec::new();
    for t in TYPES.into_iter().filter(|t| t.is_signed_int()) {
        let name = t.spelling();
        let most = (1_i128 << (t.bytes() * 8 - 1)) - 1;
        let least = -most - 1;
        for op in ["/", "%"] {
            let f = format!("f := fn (a := {name}, b := {name}) -> {name} ( a {op} b )");
            for (tier, compile) in [("interpreted", ""), ("compiled", "f.compile(),\n")] {
                let function = fixture
                    .function(&format!("{f},\n{compile}f"))
                    .unwrap_or_else(|e| panic!("{f}, {tier}: {e}"));
                // SAFETY: `function` is a function, whose fields stand in its value.
                let code = unsafe { *(dyad::value(function) as *const DyadPtr).add(FN_BCODE) };
                assert_eq!(code.is_null(), compile.is_empty(), "{f} is to run {tier}");
                for a in [least, -7, -1, 0, 1, 7, most] {
                    let right = if op == "/" && a < 0 { least } else { most };
                    let args = [encode_from_i128(t, a), encode_from_i128(t, 0)];
                    let given = fixture.apply(function, &args);
                    if given != encode_from_i128(t, right) {
                        wrong.push(format!("{name}, {tier}: {a} {op} 0 is {given}, not {right}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// What a program ends with that gives `i32.add` the entry `entry`, after the lines `before`,
/// compiles `a + b` and calls it with 1 and 2.
fn added_by(before: &str, entry: &str) -> Result<i64, String> {
    sum_by(before, entry, "a + b", "")
}

/// [`added_by`] of `sum`, a body over `a` and `b`, with the lines `between` run after the
/// compile and before the call.
fn sum_by(before: &str, entry: &str, sum: &str, between: &str) -> Result<i64, String> {
    Fixture::new().number(&format!(
        "{before}\ni32.add.translations.set(cr, {entry}),\n\
         f := fn (a := i32, b := i32) -> i32 ( {sum} ),\nf.compile(),\n{between}\nf(1, 2)"
    ))
}

#[test]
fn an_entry_of_a_program_s_own_is_what_its_type_compiles_to() {
    let entry = |body: &str| format!("fn (lhs := dyad, rhs := dyad) -> cr.Value ( {body} )");
    assert_eq!(added_by("", "(i32.add.translations)[cr]"), Ok(3));
    for (body, gives) in [
        ("cr.iconst(cr.I32, 42)", 42),
        ("cr.isub(translate(lhs), translate(rhs))", -1),
        ("cr.iadd(translate(rhs), translate(rhs))", 4),
    ] {
        assert_eq!(added_by(&format!("own := {},", entry(body)), "own"), Ok(gives), "{body}");
    }
    // A part is asked for by its name, in any order and only where it is wanted.
    assert_eq!(added_by("own := fn (rhs := dyad) -> cr.Value ( translate(rhs) ),", "own"), Ok(2));

    // The interpreter runs the instruction itself, and a function compiled before keeps its code.
    let kept = format!(
        "f := fn (a := i32, b := i32) -> i32 ( a + b ),\nf.compile(),\nown := {},\n\
         i32.add.translations.set(cr, own),\ng := fn (a := i32, b := i32) -> i32 ( a + b ),\n\
         h := fn (a := i32, b := i32) -> i32 ( a + b ),\nh.compile(),\n\
         f(1, 2) * 10000 + g(1, 2) * 100 + h(1, 2)",
        entry("cr.iconst(cr.I32, 42)")
    );
    assert_eq!(Fixture::new().number(&kept), Ok(30_342));
}

#[test]
fn a_type_s_own_entry_comes_before_its_instruction_s() {
    let given = "own := fn (lhs := dyad, rhs := dyad) -> cr.Value (\n\
                 cr.isub(translate(lhs), translate(rhs))\n),\n\
                 +.mint(i32, i32).translations.set(cr, own),\n\
                 f := fn (a := i32, b := i32) -> i32 ( a + b ),\nf.compile(),\nf(1, 2)";
    assert_eq!(Fixture::new().number(given), Ok(-1));
}

/// A node a program makes ends with its place, and the machine code reads its value after that.
#[test]
fn machine_code_reads_no_node_that_has_ended() {
    let own = |before: &str, body: &str| {
        format!("{before}own := fn (lhs := dyad, rhs := dyad) -> cr.Value ( {body} ),")
    };
    for (body, gives) in [
        ("translate(dyad (i32 7))", 7),
        ("translate(i32 7)", 7),
        ("translate(dyad (i32 7 + i32 1))", 8),
        ("d := dyad (i32 7), translate(d)", 7),
        ("n := mut i32 5, n = 6, translate(n)", 6),
        ("cr.sextend(cr.I32, translate(dyad (i8 -7)))", -7),
        ("cr.isub(translate(i32 7), translate(rhs))", 5),
        ("cr.isub(translate(dyad (i32 7)), translate(dyad (i32 9)))", -2),
    ] {
        assert_eq!(added_by(&own("", body), "own"), Ok(gives), "{body}");
    }
    let made = "h := fn (n := i32) -> cr.Value ( translate(dyad n) ),\n";
    assert_eq!(added_by(&own(made, "h(9)"), "own"), Ok(9));
    for body in ["translate(dyad lhs)", "x := dyad lhs, translate(x)", "x := lhs, translate(x)"] {
        assert_eq!(sum_by(&own("", body), "own", "7 + b", ""), Ok(7), "{body}");
    }

    let kept = own("d := mut dyad (i32 7),\n", "translate(d)");
    assert_eq!(sum_by(&kept, "own", "a + b", ""), Ok(7));
    assert_eq!(sum_by(&kept, "own", "a + b", "d = dyad (i32 9),"), Ok(7));
}

#[test]
fn an_entry_that_translates_nothing_ends_the_compile_with_why() {
    let refused = |before: &str, entry: &str, why: &str| {
        let ends = added_by(before, entry).expect_err("the compile is refused");
        assert!(ends.contains(why), "`{entry}` after `{before}`: {ends}");
    };
    let no_translation = "a translation is a function from a node's parts to a `cr.Value`";
    for entry in ["i32", "?", "i32.sub", "cr.Value"] {
        refused("", entry, no_translation);
    }
    for (own, why) in [
        ("fn (lhs := i32, rhs := i32) -> i32 ( 1 )", no_translation),
        (
            "fn (lhs := i32, rhs := dyad) -> cr.Value ( cr.iconst(cr.I32, 1) )",
            "a translation gets each part of a node as a `dyad`, and `lhs` is none",
        ),
        (
            "fn (left := dyad) -> cr.Value ( translate(left) )",
            "a translation names the parts of the nodes it translates, and `left` is none",
        ),
        (
            "fn (lhs := dyad) -> cr.Value ( cr.uextend(cr.I64, translate(lhs)) )",
            "a translation of an `i32` gave an `i64`",
        ),
        ("fn () -> cr.Value ( cr.Value (99) )", "Cranelift: "),
        (
            "fn (lhs := dyad) -> cr.Value ( v := translate(lhs), cr.finalize(), v )",
            "a translation writes into the function being compiled, which it cannot end",
        ),
        ("fn () -> cr.Value ( abort «no `+` here» )", "no `+` here"),
    ] {
        refused(&format!("own := {own},"), "own", why);
    }
    let no_node = "`translate` compiles a part of the node";
    let alone = Fixture::new().number("f := fn (a := dyad) -> cr.Value ( translate(a) ),\nf(3)");
    let ends = alone.expect_err("no node is being compiled");
    assert!(ends.contains(no_node), "{ends}");
    // In a function the entry builds itself, no node is being compiled either.
    let inner = "inner := fn () -> void (\n\
                 entry := cr.create_block(),\ncr.append_block_params_for_function_params(entry),\n\
                 cr.switch_to_block(entry),\ncr.seal_block(entry),\n\
                 v := translate(dyad (i32 1)),\n\
                 cr.return(array cr.Value [cr.iconst(cr.I32, 3)])\n),\n\
                 own := fn (lhs := dyad) -> cr.Value (\n\
                 h := cr.function(fn () -> i32, inner),\ntranslate(lhs)\n),";
    refused(inner, "own", no_node);
}

#[test]
fn an_entry_that_never_ends_runs_out_of_the_work_stack() {
    let ends = on_work_stack(|| {
        let endless = "own := fn (n := i32) -> cr.Value ( own(n + 1) ),\n\
                       first := fn () -> cr.Value ( own(1) ),";
        added_by(endless, "first").expect_err("the compile is refused")
    });
    assert!(ends.contains("too deep"), "{ends}");
}

/// A refused compile leaves the function as it was, and nothing of it to the next one.
#[test]
fn a_refused_translation_leaves_nothing_behind() {
    let mut fixture = Fixture::new();
    let given = "own := fn () -> cr.Value ( cr.Value (99) ),\n\
                 i32.add.translations.set(cr, own),\n\
                 f := fn (a := i32, b := i32) -> i32 ( a + b ),\nf.compile()";
    assert!(fixture.number(given).is_err());
    let after = "i32.add.translations.set(cr, (i64.add.translations)[cr]),\n\
                 f := fn (a := i32, b := i32) -> i32 ( a + b ),\nf.compile(),\nf(1, 2)";
    assert_eq!(fixture.number(after), Ok(3));
}

#[test]
fn a_type_of_a_program_s_own_is_compiled_by_its_entry() {
    let square = "sq := type (\n\
                  a := pub i32,\noutput_type := static type i32,\n\
                  run := static fn () -> output_type ( a * a ),\nparse_rank := static 70,\n\
                  parse := static fn (tape := parsing_tape) -> void! (\n\
                  tape[0].type = sq,\ntape[0].a = tape[1],\ntape.remove(1),\n\
                  tape.is_constructed[0] = true\n)\n),\n\
                  own := fn (a := dyad) -> cr.Value ( v := translate(a), cr.iadd(v, v) ),\n";
    let f = "f := fn (n := i32) -> i32 ( sq n + 1 ),\n";
    for (entry, gives) in [("", 50), ("sq.translations.set(cr, own),\n", 15)] {
        let src = format!("{square}{entry}{f}f.compile(),\nf(7)");
        assert_eq!(Fixture::new().number(&src), Ok(gives), "{entry}");
    }
}

/// One entry of two types reads each node by the fields of the type that holds the entry.
#[test]
fn an_entry_two_types_share_gets_the_parts_of_each() {
    let given = "own := fn (lhs := dyad, rhs := dyad) -> cr.Value (\n\
                 cr.isub(translate(lhs), translate(rhs))\n),\n\
                 sw := type (\n\
                 rhs := pub i32,\nlhs := pub i32,\noutput_type := static type i32,\n\
                 run := static fn () -> output_type ( lhs - rhs ),\nparse_rank := static 70,\n\
                 parse := static fn (tape := parsing_tape) -> void! (\n\
                 tape[0].type = sw,\ntape[0].lhs = tape[1],\ntape[0].rhs = tape[2],\n\
                 tape.remove(2),\ntape.remove(1),\ntape.is_constructed[0] = true\n)\n),\n\
                 sw.translations.set(cr, own),\ni32.sub.translations.set(cr, own),\n\
                 f := fn (a := i32, b := i32) -> i32 ( (a - b) * 100 + sw a b ),\n\
                 interpreted := f(1, 2),\nf.compile(),\ninterpreted * 1000 + f(1, 2)";
    assert_eq!(Fixture::new().number(given), Ok(-101_101));
}

/// `pt`, a record, and `sq`, whose `run` gives one.
const RECORD_TYPES: &str = "pt := type ( x := pub mut i32, y := pub mut i32 ),\n\
     sq := type (\n\
     a := pub i32,\noutput_type := static type pt,\n\
     run := static fn () -> output_type ( pt (a, a) ),\nparse_rank := static 70,\n\
     parse := static fn (tape := parsing_tape) -> void! (\n\
     tape[0].type = sq,\ntape[0].a = tape[1],\ntape.remove(1),\n\
     tape.is_constructed[0] = true\n)\n),\n";

/// What a program ends with that gives `ty` the entry `own` after the lines `before`, then runs
/// `f`, a function's text, and `read`, which calls it: interpreted, then compiled.
fn both_ways(before: &str, ty: &str, own: &str, f: &str, read: &str) -> [Result<i64, String>; 2] {
    ["", "f.compile(),\n"].map(|compile| {
        Fixture::new().number(&format!(
            "{before}own := {own},\n{ty}.translations.set(cr, own),\nf := {f},\n{compile}{read}"
        ))
    })
}

const ASKED: &str = "fn () -> cr.Value ( abort «asked» )";

/// That a compile of `f` asks for the entry of `ty`, which no run of `f` does.
fn asks(before: &str, ty: &str, f: &str, read: &str) {
    let [run, compiled] = both_ways(before, ty, ASKED, f, read);
    assert!(run.is_ok(), "{f} interpreted: {run:?}");
    let ends = compiled.expect_err(f);
    assert!(ends.contains("asked"), "{f}: {ends}");
}

/// A type whose value is a record is asked for its entry wherever its node stands, and the entry
/// gives the record by the address of its bytes.
#[test]
fn a_type_that_gives_a_record_is_compiled_by_its_entry() {
    let record = "fn () -> cr.Value ( translate(dyad (pt (8, 9))) )";
    for (f, read, run, built) in [
        ("fn (n := i32) -> pt ( sq n )", "v := f(3),\nv.x * 10 + v.y", 33, 89),
        ("fn (n := i32) -> pt ( return (sq n) )", "v := f(3),\nv.x * 10 + v.y", 33, 89),
        ("fn (n := i32) -> i32 ( w := sq n, w.x * 10 + w.y )", "f(3)", 33, 89),
        ("fn (n := i32) -> i32 ( w := mut pt (0, 0), w = sq n, w.x * 10 + w.y )", "f(3)", 33, 89),
        ("fn (n := i32) -> i32 ( g(sq n) )", "f(3)", 33, 89),
        ("fn (n := i32) -> i32 ( v := sq n, w := sq (n + 1), v.x * 10 + w.x )", "f(3)", 34, 88),
        (
            "fn (n := i32) -> pt ( if n > 0 ( sq n ) else ( pt (1, 2) ) )",
            "v := f(3),\nv.x * 10 + v.y",
            33,
            89,
        ),
    ] {
        let before = format!("{RECORD_TYPES}g := fn (p := pt) -> i32 ( p.x * 10 + p.y ),\n");
        assert_eq!(both_ways(&before, "sq", record, f, read), [Ok(run), Ok(built)], "{f}");
        asks(&before, "sq", f, read);
    }
}

/// A record translated as a part is the address of its bytes, whatever node gives it.
#[test]
fn a_part_that_is_a_record_is_translated_as_its_address() {
    let f = "fn (n := i32) -> pt ( sq n )";
    let read = "v := f(3),\nv.x * 10 + v.y";
    for (body, gives) in [
        ("translate(dyad (pt (8, 9)))", 89),
        ("translate(dyad kept)", 45),
        ("translate(dyad (given(6)))", 66),
        ("p := translate(dyad (pt (8, 9))), cr.store(«», cr.iconst(cr.I32, 1), p, 0), p", 19),
    ] {
        let before = format!(
            "{RECORD_TYPES}kept := pt (4, 5),\ngiven := fn (n := i32) -> pt ( pt (n, n) ),\n"
        );
        let own = format!("fn () -> cr.Value ( {body} )");
        assert_eq!(both_ways(&before, "sq", &own, f, read), [Ok(33), Ok(gives)], "{body}");
    }
}

/// The entry of a record type translates a node of that type. A name, a constant, a type's own
/// field and a construction are none, whatever record they give.
#[test]
fn a_record_type_s_entry_is_asked_for_its_nodes_alone() {
    let types = format!(
        "{RECORD_TYPES}pair := type ( p := pub mut i32, q := pub mut i32 ),\n\
         kept := pt (6, 7),\nholds := type ( at := static pub pt (4, 5) ),\n\
         of_sq := fn () -> cr.Value ( translate(dyad (pt (8, 9))) ),\n"
    );
    let before = format!("{types}sq.translations.set(cr, of_sq),\n");
    let own = "fn () -> cr.Value ( translate(dyad (pair (6, 7))) )";
    let read = "v := f(3),\nv.x * 10 + v.y";
    for (f, read, run, built) in [
        ("fn (n := i32) -> pt ( sq n )", read, 33, 67),
        ("fn (n := i32) -> pt ( return (sq n) )", read, 33, 67),
        ("fn (n := i32) -> i32 ( w := mut pt (0, 0), w = sq n, w.x * 10 + w.y )", "f(3)", 33, 67),
    ] {
        assert_eq!(both_ways(&before, "pt", own, f, read), [Ok(run), Ok(built)], "{f}");
        asks(&before, "pt", f, read);
    }
    for (f, read, gives) in [
        ("fn (p := pt) -> pt ( p )", "v := f(pt (2, 3)),\nv.x * 10 + v.y", 23),
        ("fn (p := pt) -> i32 ( w := p, w.x * 10 + w.y )", "f(pt (2, 3))", 23),
        ("fn (n := i32) -> pt ( kept )", read, 67),
        ("fn (n := i32) -> pt ( holds.at )", read, 45),
        ("fn (n := i32) -> pt ( pt (n, n + 1) )", read, 34),
        (
            "fn (n := i32) -> i32 ( w := mut pt (0, 0), w = pt (n, n + 1), w.x * 10 + w.y )",
            "f(3)",
            34,
        ),
    ] {
        assert_eq!(both_ways(&types, "pt", ASKED, f, read), [Ok(gives), Ok(gives)], "{f}");
    }
}

/// What passes a value on by its own lines is asked for its entry as any node is, as a line and
/// as the last one, a function's body included.
#[test]
fn a_type_of_lines_is_compiled_by_its_entry() {
    let forty_two = "fn () -> cr.Value ( cr.iconst(cr.I32, 42) )";
    for (ty, f, run, built) in [
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( 1 ) else ( 2 ) )", 1, 42),
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( 1 ) else ( return 2 ) )", 1, 42),
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( return 1 ), 5 )", 1, 5),
        ("for", "fn (n := i32) -> i32 ( s := mut i32 0, for i in 0..n ( s = s + 1 ), s )", 3, 0),
        ("for", "fn (n := i32) -> i32 ( for i in 0..n ( return 7 ), 5 )", 7, 5),
        ("while", "fn (n := i32) -> i32 ( while n > 0 ( return 7 ), 5 )", 7, 5),
        ("if", "fn (n := i32) -> i32 ( for i in 0..n if i == 1 ( return 7 ), 5 )", 7, 5),
        ("for", "fn (n := i32) -> i32 ( if n > 5 ( 1 ) else for i in 0..n ( return 7 ), 5 )", 7, 5),
        ("while", "fn (n := i32) -> i32 ( if n > 5 ( 1 ) else while n > 0 ( return 7 ), 5 )", 7, 5),
        ("scope", "fn (n := i32) -> i32 ( m := n + 1, m )", 4, 42),
        ("scope", "fn (n := i32) -> i32 ( k := n, ( m := k + 1, m ) )", 4, 42),
        ("scope", "fn (n := i32) -> i32 ( if n > 0 ( m := n + 1, m ) else ( 2 ) )", 4, 42),
    ] {
        assert_eq!(both_ways("", ty, forty_two, f, "f(3)"), [Ok(run), Ok(built)], "{f}");
        asks("", ty, f, "f(3)");
    }
    // A loop as the last line gives nothing, so what its entry gives is not read.
    for (ty, f) in [
        ("for", "fn (n := i32) -> void ( for i in 0..n ( c = c + 1 ) )"),
        ("while", "fn (n := i32) -> void ( while c < n ( c = c + 1 ) )"),
        ("if", "fn (n := i32) -> void ( if n > 0 ( c = 3 ) )"),
    ] {
        let counted = both_ways("c := mut i32 0,\n", ty, forty_two, f, "f(3),\nc");
        assert_eq!(counted, [Ok(3), Ok(0)], "{f}");
        asks("c := mut i32 0,\n", ty, f, "f(3),\nc");
    }
}

/// What an entry gives for lines has the width of what they give, whether or not a path leaves.
#[test]
fn a_value_an_entry_gives_for_lines_has_the_width_its_reader_takes() {
    let wide = "fn () -> cr.Value ( cr.iconst(cr.I64, 180388626474) )";
    for (ty, f, run) in [
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( 1 ) else ( 2 ) )", 1),
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( 1 ) else ( return 2 ) )", 1),
        ("if", "fn (n := i32) -> i32 ( if n > 9 ( return 1 ) else ( 2 ) )", 2),
        (
            "if",
            "fn (n := i32) -> i32 (\nw := mut pt (1, 2),\n\
             w.x = ( k := n, if k > 0 ( n ) else ( return 2 ) ),\nw.y\n)",
            2,
        ),
        ("scope", "fn (n := i32) -> i32 ( k := n, if k > 0 ( n ) else ( return 2 ) )", 3),
    ] {
        let [interpreted, compiled] = both_ways(RECORD_TYPES, ty, wide, f, "f(3)");
        assert_eq!(interpreted, Ok(run), "{f}");
        let ends = compiled.expect_err(f);
        assert!(ends.contains("a translation of an `i32` gave an `i64`"), "{f}: {ends}");
    }
}

/// An entry gives one value for the whole node, which says nothing of the paths that give none.
#[test]
fn an_entry_of_a_node_with_a_path_that_gives_none_is_refused_with_why() {
    let forty_two = "fn () -> cr.Value ( cr.iconst(cr.I32, 42) )";
    for (ty, f, run) in [
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( 1 ), 5 )", 1),
        ("for", "fn (n := i32) -> i32 ( for i in 0..n ( if i == 1 ( 9 ) ), 5 )", 9),
        ("while", "fn (n := i32) -> i32 ( while n > 0 ( 7 ), 5 )", 7),
        ("if", "fn (n := i32) -> i32 ( if n > 0 ( return 1 ) else ( return 2 ) )", 1),
        ("scope", "fn (n := i32) -> i32 ( k := n, return k )", 3),
    ] {
        let [interpreted, compiled] = both_ways("", ty, forty_two, f, "f(3)");
        assert_eq!(interpreted, Ok(run), "{f}");
        let ends = compiled.expect_err(f);
        assert!(ends.contains("a path of this node gives none"), "{f}: {ends}");
    }
}
