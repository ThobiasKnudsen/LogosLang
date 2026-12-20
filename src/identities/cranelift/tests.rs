// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Which of Cranelift's instructions stand, and what each gives on both tiers, against the same
//! value worked out here in Rust.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::compile::compile_fn;
use crate::parse::{LinesEnd, ScopeStack};
use crate::regex_trie::RegexTrie;
use crate::store::Store;

/// Every instruction of the Cranelift the seed is built with, under why no program can name it
/// yet, or under nothing where it stands.
const LISTED: &[(&str, &str)] = &[
    (
        "",
        "band band_not bitcast bitrev bitselect blendv bmask bnot bor bor_not bswap bxor \
         bxor_not ceil cls clz ctz f32const f64const fabs fadd fcmp fcopysign fcvt_from_sint \
         fcvt_from_uint fcvt_to_sint_sat fcvt_to_uint_sat fdemote fdiv floor fma fmax fmin \
         fmul fneg fpromote fsub iabs iadd icmp iconcat iconst imul ineg ireduce ishl isub \
         nearest popcnt rotl rotr select select_spectre_guard sextend smax smin smulhi sqrt \
         sshr trunc uextend umax umin umulhi ushr x86_cvtt2dq",
    ),
    (
        "it reads or writes memory",
        "atomic_cas atomic_load atomic_rmw atomic_store debugtrap dynamic_stack_load \
         dynamic_stack_store istore16 istore32 istore8 load sload16 sload16x4 sload32 \
         sload32x2 sload8 sload8x8 stack_load stack_store store uload16 uload16x4 uload32 \
         uload32x2 uload8 uload8x8",
    ),
    (
        "it works on `i32x2`, and Logos has no such type",
        "avg_round sadd_sat scalar_to_vector snarrow splat ssub_sat uadd_sat unarrow usub_sat \
         uunarrow vall_true vany_true vhigh_bits",
    ),
    (
        "it gives 2 values, where a node gives one",
        "isplit sadd_overflow sadd_overflow_cin smul_overflow ssub_overflow ssub_overflow_bin \
         uadd_overflow uadd_overflow_cin umul_overflow usub_overflow usub_overflow_bin",
    ),
    (
        "it moves the run to other code",
        "br_table brif call call_indirect jump return return_call return_call_indirect \
         stack_switch try_call try_call_indirect",
    ),
    (
        "it can trap, which would end the program instead of giving a checked error",
        "fcvt_to_sint fcvt_to_uint sdiv srem trap trapnz trapz uadd_overflow_trap udiv urem",
    ),
    (
        "it works on `i8x2`, and Logos has no such type",
        "iadd_pairwise swiden_high swiden_low uwiden_high uwiden_low",
    ),
    ("it does more than give a value", "fence get_pinned_reg sequence_point set_pinned_reg"),
    (
        "Cranelift builds it from parts no program can write (`NullAry`)",
        "get_frame_pointer get_return_address get_stack_pointer",
    ),
    (
        "Cranelift builds it from parts no program can write (`UnaryGlobalValue`)",
        "global_value symbol_value tls_value",
    ),
    (
        "Cranelift builds it from parts no program can write (`BinaryImm8`)",
        "extract_vector extractlane",
    ),
    ("Cranelift builds it from parts no program can write (`UnaryConst`)", "f128const vconst"),
    ("it works on `i8x16`, and Logos has no such type", "swizzle x86_pshufb"),
    ("it works on `i8x4`, and Logos has no such type", "sqmul_round_sat x86_pmulhrsw"),
    (
        "Cranelift builds it from parts no program can write (`DynamicStackLoad`)",
        "dynamic_stack_addr",
    ),
    (
        "Cranelift builds it from parts no program can write (`ExceptionHandlerAddress`)",
        "get_exception_handler_address",
    ),
    ("Cranelift builds it from parts no program can write (`FuncAddr`)", "func_addr"),
    ("Cranelift builds it from parts no program can write (`Shuffle`)", "shuffle"),
    ("Cranelift builds it from parts no program can write (`StackLoad`)", "stack_addr"),
    ("Cranelift builds it from parts no program can write (`TernaryImm8`)", "insertlane"),
    ("Cranelift builds it from parts no program can write (`UnaryIeee16`)", "f16const"),
    ("it gives 0 values, where a node gives one", "nop"),
    ("it works on `f32x4`, and Logos has no such type", "fvdemote"),
    ("it works on `f64x2`, and Logos has no such type", "fvpromote_low"),
    ("it works on `i16x8`, and Logos has no such type", "x86_pmaddubsw"),
];

/// The instructions that stand and have no machine code of their own on any type Logos has.
const NO_CODE: &[&str] = &["blendv", "iconcat", "x86_cvtt2dq"];

struct Fixture {
    store: Store,
    trie: RegexTrie,
    core: Core,
}

impl Fixture {
    fn new() -> Self {
        let (mut store, mut trie) = (Store::new(), RegexTrie::new());
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        Fixture { store, trie, core }
    }

    /// A scope of its own for one program, inside the root.
    fn scopes(&mut self) -> ScopeStack {
        let mut scopes = ScopeStack::new();
        scopes.push(self.core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(&mut self.store, self.core.scope) };
        scopes
    }

    /// The one expression `src` is.
    fn expression(&mut self, src: &str) -> Result<DyadPtr, ParseError> {
        let scopes = self.scopes();
        Parser::new(src, &mut self.store, &mut self.trie, &self.core, scopes).parse_expression()
    }

    /// The value the program `src` gives, run in the one pass as the command line runs it.
    fn value(&mut self, src: &str) -> Result<i64, ParseError> {
        let scopes = self.scopes();
        let mut p = Parser::new(src, &mut self.store, &mut self.trie, &self.core, scopes)
            .with_lower(&self.core.lower);
        p.read_lines(LinesEnd::TextEnd)?;
        let (node, bits) = p.finish()?.expect("the program gives a value");
        // SAFETY: `node` is the line that gave the program its value, `bits` that value.
        let value = unsafe { super::super::rational::as_number(&self.core, node, bits) };
        p.end_tail()?;
        Ok(value)
    }

    /// What the function `f` gives for each of `calls`, its operands' types and bits.
    fn given(&mut self, f: DyadPtr, calls: &[Vec<(NumType, u64)>]) -> Vec<i64> {
        let mut out = Vec::with_capacity(calls.len());
        for call in calls {
            let mut args = Vec::with_capacity(call.len());
            for &(nt, bits) in call {
                let bytes = &bits.to_ne_bytes()[..nt.bytes()];
                args.push(self.store.alloc_blob(self.core.numtypes[nt as usize], bytes));
            }
            let call = match args.is_empty() {
                true => self.store.alloc_leaf(f),
                false => self.store.alloc_words(f, &args),
            };
            let mut rt = Runtime::new(&self.core, &mut self.store);
            // SAFETY: `call` is a call of the function `f` over values of its parameters' types.
            out.push(unsafe { rt.run(call) }.expect("no instruction that stands can fail"));
        }
        out
    }

    fn compile(&mut self, f: DyadPtr) {
        // SAFETY: `f` is a function just parsed, and lives as long as the store.
        unsafe { compile_fn(&mut self.store, &self.core.lower, &self.core, f) }.unwrap();
    }
}

#[test]
fn each_instruction_of_cranelift_stands_or_says_why_not() {
    let mut listed: BTreeMap<&str, &str> = BTreeMap::new();
    for (why, names) in LISTED {
        listed.extend(names.split_whitespace().map(|name| (name, *why)));
    }
    let mut changed = Vec::new();
    for &op in Opcode::all() {
        let (name, why) = (op.to_string(), left_out(op).unwrap_or_default());
        match listed.remove(name.as_str()) {
            Some(was) if was == why => {}
            Some(was) => changed.push(format!("`{name}` was «{was}» and is «{why}»")),
            None => changed.push(format!("`{name}` is new: «{why}»")),
        }
    }
    changed.extend(listed.keys().map(|name| format!("`{name}` is gone")));
    assert!(changed.is_empty(), "Cranelift's instructions changed:\n{}", changed.join("\n"));
}

fn width(nt: NumType) -> u32 {
    8 * nt.bytes() as u32
}

fn mask(nt: NumType) -> u64 {
    u64::MAX >> (64 - width(nt))
}

fn signed(nt: NumType, bits: u64) -> i128 {
    let above = 128 - width(nt);
    ((bits as i128) << above) >> above
}

/// The bits of `nt` worth trying: its ends, the values around zero, and for a float the values
/// that order or round in a way of their own.
fn edges(nt: NumType) -> Vec<u64> {
    let floats = [0.0, -0.0, 0.5, -2.5, 3.0, 300.75, -5e9, f64::INFINITY, f64::NEG_INFINITY];
    match nt {
        NumType::F32 => floats
            .iter()
            .map(|&v| v as f32)
            .chain([f32::MAX, f32::from_bits(1), f32::NAN])
            .map(|v| u64::from(v.to_bits()))
            .collect(),
        NumType::F64 => floats
            .into_iter()
            .chain([f64::MAX, f64::from_bits(1), f64::NAN])
            .map(f64::to_bits)
            .collect(),
        _ => {
            let all = mask(nt);
            vec![0, 1, 5, 0x5a5a_5a5a_5a5a_5a5a & all, all >> 1, (all >> 1) + 1, all - 2, all]
        }
    }
}

/// Every choice of one of `edges` for each operand.
fn calls(operands: &[NumType]) -> Vec<Vec<(NumType, u64)>> {
    operands.iter().fold(vec![Vec::new()], |calls, &nt| {
        let with = |call: &Vec<(NumType, u64)>| {
            let call = call.clone();
            edges(nt).into_iter().map(move |bits| [call.clone(), vec![(nt, bits)]].concat())
        };
        calls.iter().flat_map(with).collect()
    })
}

/// What an instruction over floats gives as a float of its own type; `None` for another one.
macro_rules! over_floats {
    ($name:ident, $float:ident, $bits:ident) => {
        fn $name(op: &str, given: &[u64]) -> Option<u64> {
            let v = |i: usize| $float::from_bits(given[i] as $bits);
            let nan = |i: usize, j: usize| v(i).is_nan() || v(j).is_nan();
            let least =
                |i: usize, j: usize| v(i) < v(j) || (v(i) == v(j) && v(i).is_sign_negative());
            let given = match op {
                "fadd" => v(0) + v(1),
                "fsub" => v(0) - v(1),
                "fmul" => v(0) * v(1),
                "fdiv" => v(0) / v(1),
                "fma" => v(0).mul_add(v(1), v(2)),
                "fmin" | "fmax" if nan(0, 1) => $float::NAN,
                "fmin" => v(usize::from(!least(0, 1))),
                "fmax" => v(usize::from(least(0, 1))),
                "fcopysign" => v(0).copysign(v(1)),
                "sqrt" => v(0).sqrt(),
                "fneg" => -v(0),
                "fabs" => v(0).abs(),
                "ceil" => v(0).ceil(),
                "floor" => v(0).floor(),
                "trunc" => v(0).trunc(),
                "nearest" => v(0).round_ties_even(),
                _ => return None,
            };
            Some(u64::from(given.to_bits()))
        }
    };
}

over_floats!(over_f32, f32, u32);
over_floats!(over_f64, f64, u64);

fn float(nt: NumType, bits: u64) -> f64 {
    match nt {
        NumType::F32 => f64::from(f32::from_bits(bits as u32)),
        _ => f64::from_bits(bits),
    }
}

fn float_bits(nt: NumType, v: f64) -> u64 {
    match nt {
        NumType::F32 => u64::from((v as f32).to_bits()),
        _ => v.to_bits(),
    }
}

/// Whether two floats stand as `code` says, by how they order: no way where one is no number.
fn floats_stand(code: &str, order: Option<Ordering>) -> bool {
    use Ordering::{Equal, Greater, Less};
    match code {
        "ord" => order.is_some(),
        "uno" => order.is_none(),
        "eq" => order == Some(Equal),
        "ne" => order != Some(Equal),
        "one" => matches!(order, Some(Less | Greater)),
        "ueq" => matches!(order, None | Some(Equal)),
        "lt" => order == Some(Less),
        "le" => matches!(order, Some(Less | Equal)),
        "gt" => order == Some(Greater),
        "ge" => matches!(order, Some(Greater | Equal)),
        "ult" => matches!(order, None | Some(Less)),
        "ule" => matches!(order, None | Some(Less | Equal)),
        "ugt" => matches!(order, None | Some(Greater)),
        "uge" => matches!(order, None | Some(Greater | Equal)),
        _ => panic!("no meaning is written here for the condition `{code}` of `fcmp`"),
    }
}

fn integers_stand(code: &str, unsigned: Ordering, signed: Ordering) -> bool {
    match code {
        "eq" => unsigned.is_eq(),
        "ne" => unsigned.is_ne(),
        "ult" => unsigned.is_lt(),
        "ule" => unsigned.is_le(),
        "ugt" => unsigned.is_gt(),
        "uge" => unsigned.is_ge(),
        "slt" => signed.is_lt(),
        "sle" => signed.is_le(),
        "sgt" => signed.is_gt(),
        "sge" => signed.is_ge(),
        _ => panic!("no meaning is written here for the condition `{code}` of `icmp`"),
    }
}

/// The bits `op` gives in `gives` for `call`, worked out without Cranelift.
fn expected(op: &str, code: &str, gives: NumType, call: &[(NumType, u64)]) -> u64 {
    let of = call[0].0;
    let given: Vec<u64> = call.iter().map(|&(_, bits)| bits).collect();
    let over = match of {
        NumType::F32 => over_f32(op, &given),
        NumType::F64 => over_f64(op, &given),
        _ => None,
    };
    if let Some(bits) = over {
        return bits;
    }
    let w = width(of);
    let u = |i: usize| given[i];
    let s = |i: usize| signed(call[i].0, given[i]);
    let by = || u(1) % u64::from(w);
    let wide = |i: usize| u128::from(given[i]);
    let saturated = |signed: bool| {
        let v = float(of, u(0));
        match (gives.bytes(), signed) {
            (4, false) => v as u32 as u64,
            (_, false) => v as u64,
            (4, true) => v as i32 as u64,
            (_, true) => v as i64 as u64,
        }
    };
    let bits = match op {
        "iadd" => u(0).wrapping_add(u(1)),
        "isub" => u(0).wrapping_sub(u(1)),
        "imul" => u(0).wrapping_mul(u(1)),
        "umulhi" => ((wide(0) * wide(1)) >> w) as u64,
        "smulhi" => ((s(0) * s(1)) >> w) as u64,
        "umin" => u(0).min(u(1)),
        "umax" => u(0).max(u(1)),
        "smin" => s(0).min(s(1)) as u64,
        "smax" => s(0).max(s(1)) as u64,
        "ineg" => u(0).wrapping_neg(),
        "iabs" => s(0).unsigned_abs() as u64,
        "band" => u(0) & u(1),
        "bor" => u(0) | u(1),
        "bxor" => u(0) ^ u(1),
        "bnot" => !u(0),
        "band_not" => u(0) & !u(1),
        "bor_not" => u(0) | !u(1),
        "bxor_not" => u(0) ^ !u(1),
        "ishl" => u(0) << by(),
        "ushr" => u(0) >> by(),
        "sshr" => (s(0) >> by()) as u64,
        "rotl" => ((wide(0) << by()) | (wide(0) << by() >> w)) as u64,
        "rotr" => ((wide(0) >> by()) | (wide(0) << (u64::from(w) - by()))) as u64,
        "bitrev" => u(0).reverse_bits() >> (64 - w),
        "bswap" => u(0).swap_bytes() >> (64 - w),
        "clz" => u64::from(u(0).leading_zeros() - (64 - w)),
        "ctz" => u64::from(u(0).trailing_zeros().min(w)),
        "cls" => u64::from((s(0) ^ (s(0) >> 127)).leading_zeros() - (128 - w) - 1),
        "popcnt" => u64::from(u(0).count_ones()),
        "select" | "select_spectre_guard" => u(if u(0) != 0 { 1 } else { 2 }),
        "bitselect" => (u(0) & u(1)) | (!u(0) & u(2)),
        "icmp" => u64::from(integers_stand(code, u(0).cmp(&u(1)), s(0).cmp(&s(1)))),
        "fcmp" => {
            let order = float(of, u(0)).partial_cmp(&float(of, u(1)));
            u64::from(floats_stand(code, order))
        }
        "bmask" => u64::from(u(0) != 0).wrapping_neg(),
        "ireduce" | "uextend" | "bitcast" => u(0),
        "sextend" => s(0) as u64,
        "fpromote" | "fdemote" => float_bits(gives, float(of, u(0))),
        "fcvt_from_uint" if gives == NumType::F32 => u64::from((u(0) as f32).to_bits()),
        "fcvt_from_uint" => (u(0) as f64).to_bits(),
        "fcvt_from_sint" if gives == NumType::F32 => u64::from((s(0) as f32).to_bits()),
        "fcvt_from_sint" => (s(0) as f64).to_bits(),
        "fcvt_to_uint_sat" => saturated(false),
        "fcvt_to_sint_sat" => saturated(true),
        _ => panic!("no meaning is written here for `{op}`"),
    };
    bits & mask(gives)
}

/// The same value: the same bits, or two that are no number.
fn same(nt: NumType, a: u64, b: u64) -> bool {
    a == b || (nt.is_float() && float(nt, a).is_nan() && float(nt, b).is_nan())
}

#[test]
fn each_instruction_gives_the_same_value_on_both_tiers() {
    let mut fixture = Fixture::new();
    let mut wrong = Vec::new();
    let [mut ran, mut without, mut narrow] = [(); 3].map(|()| BTreeSet::new());
    for &op in Opcode::all().iter().filter(|&&op| left_out(op).is_none()) {
        let (name, shape) = (op.to_string(), Shape::of(op).expect("it stands"));
        if shape.values == 0 {
            continue;
        }
        let sets = number_types().filter(|t| shape.works_under(t.cranelift_type()));
        for t in sets {
            let fits: Vec<Vec<NumType>> = (0..shape.values)
                .map(|i| match shape.sets == Some(i) || shape.follows(i) {
                    true => vec![t],
                    false => shape.fits(i, t.cranelift_type()),
                })
                .collect();
            let gives = match shape.codes.is_empty() {
                true => t,
                false => NumType::I8,
            };
            let codes = match shape.codes.is_empty() {
                true => vec![String::new()],
                false => shape.codes.clone(),
            };
            for k in 0..fits.iter().map(Vec::len).max().unwrap_or(0) {
                let operands: Vec<NumType> = fits.iter().map(|f| f[k % f.len()]).collect();
                for code in &codes {
                    let names = ["a", "b", "c"];
                    let typed = operands.iter().zip(names);
                    let typed: Vec<String> =
                        typed.map(|(nt, n)| format!("{n} := {} ?", nt.spelling())).collect();
                    let mut words = Vec::new();
                    if !code.is_empty() {
                        words.push(format!("«{code}»"));
                    }
                    if shape.names_type {
                        words.push(t.spelling().to_string());
                    }
                    words.extend(names[..operands.len()].iter().map(|n| n.to_string()));
                    let src = format!(
                        "fn ({}) -> {} ( {NAME}.{name}({}) )",
                        typed.join(", "),
                        gives.spelling(),
                        words.join(", ")
                    );
                    let f = match fixture.expression(&src) {
                        Ok(f) => f,
                        Err(e) => {
                            let why = crate::report::parse_message(&e);
                            assert!(why.contains("no machine code of its own"), "{src}: {why}");
                            match operands[0].is_float() && gives.bytes() < 4 {
                                true => narrow.insert(name.clone()),
                                false => without.insert(name.clone()),
                            };
                            continue;
                        }
                    };
                    ran.insert(name.clone());
                    let calls = calls(&operands);
                    let interpreted = fixture.given(f, &calls);
                    fixture.compile(f);
                    let compiled = fixture.given(f, &calls);
                    for ((call, interpreted), compiled) in
                        calls.iter().zip(interpreted).zip(compiled)
                    {
                        let right = expected(&name, code, gives, call);
                        let bits = |v: i64| v as u64 & mask(gives);
                        let holds = same(gives, bits(interpreted), right)
                            && same(gives, bits(compiled), right)
                            && (interpreted == compiled || gives.is_float());
                        if !holds {
                            wrong.push(format!(
                                "{src} over {call:x?}: {right:x} interpreted {interpreted:x} \
                                 compiled {compiled:x}"
                            ));
                        }
                    }
                }
            }
        }
    }
    let shown = wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
    assert!(wrong.is_empty(), "{} wrong:\n{shown}", wrong.len());
    let without: Vec<&str> = without.iter().map(String::as_str).collect();
    assert_eq!(without, NO_CODE, "the instructions without machine code of their own");
    assert!(NO_CODE.iter().all(|&name| !ran.contains(name)));
    let narrow: Vec<&str> = narrow.iter().map(String::as_str).collect();
    assert_eq!(narrow, ["fcvt_to_sint_sat", "fcvt_to_uint_sat", "x86_cvtt2dq"]);
}

/// Where this fails, Cranelift gives the integer, and [`Instruction::panics_over`] can go.
#[cfg(target_arch = "x86_64")]
#[test]
fn cranelift_still_panics_where_a_float_becomes_a_narrow_integer() {
    for op in [Opcode::FcvtToSintSat, Opcode::FcvtToUintSat] {
        for (from, to) in
            [NumType::F32, NumType::F64].map(|f| [(f, NumType::I8), (f, NumType::I16)]).concat()
        {
            let control = to.cranelift_type();
            let instruction = Instruction { op, code: String::new(), constant: 0, control };
            assert!(instruction.panics_over(&[from]));
            let made = std::panic::catch_unwind(|| {
                compile::piece(&[from], to, |b, args| instruction.build(b, args)).is_ok()
            });
            assert!(made.is_err(), "`{op}` from {from:?} to {to:?}");
        }
    }
}

#[test]
fn a_constant_gives_the_number_written_in_every_type() {
    let mut fixture = Fixture::new();
    for nt in number_types() {
        let (ends, name) = match nt {
            NumType::F32 => (vec!["0.5".into(), "-2.75".into()], "f32const("),
            NumType::F64 => (vec!["0.5".into(), "-1000000.125".into()], "f64const("),
            _ => {
                let all = mask(nt);
                let ends = match nt.is_signed_int() {
                    true => [-((all >> 1) as i128) - 1, (all >> 1) as i128],
                    false => [0, all as i128],
                };
                // A number a program writes has at most the digits of the largest `i64`.
                let most = i128::from(i64::MAX);
                (ends.map(|v| v.clamp(-most, most).to_string()).to_vec(), "iconst(")
            }
        };
        let t = nt.spelling();
        let named = if nt.is_float() { String::new() } else { format!("{t}, ") };
        for number in ends {
            let by_name = format!("fn () -> {t} ( {NAME}.{name}{named}{number}) )");
            let written = format!("fn () -> {t} ( {t} ({number}) )");
            let [f, plain] = [&by_name, &written].map(|src| match fixture.expression(src) {
                Ok(f) => f,
                Err(e) => panic!("{src}: {}", crate::report::parse_message(&e)),
            });
            let nothing = [Vec::new()];
            let right = fixture.given(plain, &nothing);
            assert_eq!(fixture.given(f, &nothing), right, "{by_name} interpreted");
            fixture.compile(f);
            assert_eq!(fixture.given(f, &nothing), right, "{by_name} compiled");
        }
    }
}

/// Programs that each give 5, written with `cr` for the backend's name.
fn each_gives_five(programs: &[&str]) {
    let mut fixture = Fixture::new();
    for program in programs {
        let src = program.replace("cr", NAME);
        match fixture.value(&src) {
            Ok(value) => assert_eq!(value, 5, "{src}"),
            Err(e) => panic!("{src}: {}", crate::report::parse_message(&e)),
        }
    }
}

#[test]
fn an_operand_takes_the_type_beside_it_and_either_sign_fits() {
    each_gives_five(&[
        "cr.iadd(i32 2, 3)",
        "cr.iadd(2, i32 3)",
        "cr.iadd(u32 2, i32 3)",
        "cr.iadd(i32 2, cr.iadd(i32 1, 2))",
        "a := i32 2, cr.iadd(a, 3)",
        "a := mut i32 2, a = cr.iadd(a, 3), a",
        "cr.ishl(i32 5, u8 32)",
        "f := fn (a := i32 ?, b := i32 ?) -> i32 ( cr.iadd(a, b) ), f.compile(), f(2, 3)",
        "t := (if cr.iadd == cr.iadd ( 5 ) else ( 0 )), t",
    ]);
}

#[test]
fn an_operand_whose_type_the_run_gives_is_read_when_its_line_runs() {
    each_gives_five(&[
        "f := fn (d := dyad ?) -> i32 ( cr.iadd(d, 1) ), f(i32 4)",
        "f := fn (d := dyad ?) -> i32 ( return cr.iadd(d, 1) ), f(i32 4)",
        "f := fn (d := dyad ?) -> i32 ( x := cr.iadd(d, 1), x ), f(i32 4)",
        "f := fn (d := dyad ?) -> i32 ( 1 + cr.iadd(d, 1) ), f(i32 3)",
        "f := fn (d := dyad ?) -> i32 ( cr.iadd(cr.iadd(d, 1), 1) ), f(i32 3)",
        "f := fn (t := type ?) -> i32 ( cr.iadd(t 1, i32 4) ), f(i32)",
        "f := fn (d := dyad ?) -> u32 ( cr.iadd(d, 1) ), f(u32 4)",
    ]);
}

#[test]
fn a_programs_own_name_hides_the_backends() {
    each_gives_five(&[
        "cr := 5, cr",
        "cr := mut i32 4, cr = cr + 1, cr",
        "cr := fn (a := i32 ?) -> i32 ( a + 1 ), cr(4)",
        "f := fn () -> i32 ( cr := i32 5, cr ), f()",
        "f := fn (cr := i32 ?) -> i32 ( cr ), f(5)",
        "f := fn (cr := i32 ?) -> i32 ( cr + 1 ), f.compile(), f(4)",
        "p := type ( cr := pub i32 ? ), q := p(5), q.cr",
        "p := type ( iadd := pub i32 ? ), cr := p(5), cr.iadd",
        "cr2 := 5, cr2",
        "acr := 5, acr",
    ]);
}

#[test]
fn what_does_not_fit_an_instruction_is_refused_by_name() {
    let mut fixture = Fixture::new();
    let integers = "`i8`, `i16`, `i32`, `i64`, `u8`, `u16`, `u32` or `u64`";
    let cases = [
        ("cr.nothing(1)", "Cranelift has no instruction `nothing`"),
        ("cr.sdiv(i32 4, 2)", "no program can name `cr.sdiv` yet: it can trap, which would end"),
        ("cr.load(i32 4)", "no program can name `cr.load` yet: it reads or writes memory"),
        ("cr.iadd(i32 2)", "takes 2 operands, as in `cr.iadd(i32 2, 3)`, and is given 1"),
        ("cr.ineg(i32 2, 3)", "takes 1 operand, as in `cr.ineg(i32 2)`, and is given 2"),
        ("cr.iadd(2, 3)", "one needs a type, as in `cr.iadd(i32 2, 3)`"),
        ("cr.uextend(i64, 3)", "operand 2 of `cr.uextend` is a plain number"),
        ("cr.iadd(i32 2, i64 3)", "operand 2 of `cr.iadd` has the type `i64`, and only `i32` or"),
        ("cr.iadd(true, true)", &format!("has the type `bool`, and only {integers} fits there")),
        ("cr.iadd(i32 2, «a»)", "operand 2 of `cr.iadd` has the type `string`"),
        ("cr.fadd(i32 2, f32 3)", "operand 1 of `cr.fadd` has the type `i32`, and only `f32` or"),
        ("cr.bswap(i8 3)", "operand 1 of `cr.bswap` has the type `i8`, and only `i16`"),
        ("cr.bitcast(f32, i64 3)", "operand 2 of `cr.bitcast` has the type `i64`"),
        ("cr.uextend(i8, i32 3)", "`cr.uextend` takes the type it gives first: `i16`, `i32`"),
        ("cr.iconst(f32, 3)", &format!("takes the type it gives first: {integers}")),
        (
            "cr.icmp(«slT», i32 2, 3)",
            "one of Cranelift's conditions, written as a text: «eq», «ne»",
        ),
        ("cr.icmp(1, i32 2, 3)", "one of Cranelift's conditions, written as a text: «eq», «ne»"),
        ("a := i32 3, cr.iconst(i32, a)", "it is written as a number, as in `cr.iconst(i32, 5)`"),
        ("cr.iconst(i8, 300)", "no exact value in the type it lands in"),
        ("cr.iadd(i32 2, 3.5)", "no exact value in the type it lands in"),
        ("cr.iconcat(i32 1, i32 2)", "no machine code of its own for `cr.iconcat` giving `i64`"),
        (
            "cr.fcvt_to_sint_sat(i8, f32 3)",
            "no machine code of its own for `cr.fcvt_to_sint_sat` giving `i8`",
        ),
        ("cr = 5", "`cr` is not `mut`"),
    ];
    for (program, says) in cases {
        let (src, says) = (program.replace("cr", NAME), says.replace("cr.", &format!("{NAME}.")));
        let why = match fixture.value(&src) {
            Ok(value) => panic!("{src} gives {value}"),
            Err(e) => crate::report::parse_message(&e),
        };
        assert!(why.contains(&says.replace("`cr`", &format!("`{NAME}`"))), "{src}: {why}");
    }
}
