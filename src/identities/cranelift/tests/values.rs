// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What each instruction over Logos's own numbers gives, called by the interpreter and from
//! machine code, against the same value worked out here in Rust.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::instructions::{InstructionFormat as Format, ResolvedConstraint};
use cranelift_codegen::ir::Type;

use super::super::super::numtype::NumType;
use super::*;
use crate::run::Runtime;

const NUMBERS: [NumType; 10] = [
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

/// The instructions these tests build that have no machine code over some of Logos's numbers,
/// each with the types it gives there.
#[cfg(target_arch = "x86_64")]
const NO_CODE: &[(&str, &str)] = &[
    ("blendv", "f32 f64 i16 i32 i64 i8 u16 u32 u64 u8"),
    ("fcvt_to_sint_sat", "i16 i8 u16 u8"),
    ("fcvt_to_uint_sat", "i16 i8 u16 u8"),
    ("iconcat", "i16 i32 i64"),
    ("x86_cvtt2dq", "i16 i32 i64 i8 u16 u32 u64 u8"),
];

impl Fixture {
    /// What the function `f` gives for each of `calls`, its operands' types and bits.
    fn given(&mut self, f: DyadPtr, calls: &[Vec<(NumType, u64)>]) -> Vec<i64> {
        let mut out = Vec::with_capacity(calls.len());
        for call in calls {
            let mut args = Vec::with_capacity(call.len());
            for &(nt, bits) in call {
                let bytes = &bits.to_ne_bytes()[..nt.bytes()];
                args.push(self.store.alloc_blob(self.core.numtypes[nt as usize], bytes));
            }
            let call = self.store.alloc_words(f, &args);
            let mut rt = Runtime::new(&self.core, &mut self.store);
            // SAFETY: `call` is a call of the function `f` over values of its parameters' types.
            out.push(unsafe { rt.run(call) }.expect("an instruction over values it has one for"));
        }
        out
    }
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

/// The type of Logos's that holds what an instruction over `t` has as `ty`.
fn held(t: NumType, ty: Type) -> Option<NumType> {
    match t.cranelift_type() == ty {
        true => Some(t),
        false => NUMBERS.into_iter().find(|nt| nt.cranelift_type() == ty),
    }
}

/// What `op` gives under the type of `t`, and each choice of its operands' types: where one may
/// have several, every one of them once. Nothing where Logos's numbers do not hold them all.
fn over(op: Opcode, t: NumType) -> Option<(NumType, Vec<Vec<NumType>>)> {
    let (constraints, control) = (op.constraints(), t.cranelift_type());
    if !constraints.ctrl_typeset()?.contains(control) {
        return None;
    }
    let gives = held(t, constraints.result_type(0, control))?;
    let mut fits = Vec::new();
    for i in 0..constraints.num_fixed_value_arguments() {
        let these: Vec<NumType> = match constraints.value_argument_constraint(i, control) {
            ResolvedConstraint::Bound(ty) => held(t, ty).into_iter().collect(),
            ResolvedConstraint::Free(set) => {
                NUMBERS.into_iter().filter(|nt| set.contains(nt.cranelift_type())).collect()
            }
        };
        if these.is_empty() {
            return None;
        }
        fits.push(these);
    }
    let most = fits.iter().map(Vec::len).max()?;
    Some((gives, (0..most).map(|k| fits.iter().map(|f| f[k % f.len()]).collect()).collect()))
}

/// The instructions on single numbers whose value follows from their operands alone, one value
/// from one or more. Those that take a lane's number are on vectors.
fn pure() -> impl Iterator<Item = Opcode> {
    Opcode::all().iter().copied().filter(|op| {
        let effects = op.can_load() || op.can_store() || op.can_trap() || op.other_side_effects();
        let goes = op.is_terminator() || op.is_call();
        let constraints = op.constraints();
        !effects
            && !goes
            && op.format() != Format::BinaryImm8
            && constraints.num_fixed_results() == 1
            && constraints.num_fixed_value_arguments() > 0
    })
}

/// The conditions `op` compares by, or one choice without any.
fn conditions(op: Opcode) -> Vec<String> {
    match op.format() {
        Format::IntCompare => IntCC::all().iter().map(IntCC::to_string).collect(),
        Format::FloatCompare => FloatCC::all().iter().map(FloatCC::to_string).collect(),
        _ => vec![String::new()],
    }
}

#[test]
fn each_instruction_gives_its_value_to_interpreted_and_compiled_code() {
    let mut fixture = Fixture::new();
    let mut wrong = Vec::new();
    let mut without: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    let choices = pure().flat_map(|op| NUMBERS.into_iter().map(move |t| (op, t)));
    for (op, t) in choices {
        let Some((gives, choices)) = over(op, t) else { continue };
        let name = op.to_string();
        for (operands, code) in
            choices.iter().flat_map(|of| conditions(op).into_iter().map(move |code| (of, code)))
        {
            // The constraints leave this out: a bit cast keeps the width.
            if op == Opcode::Bitcast && width(operands[0]) != width(gives) {
                continue;
            }
            let mut args = Vec::new();
            if instruction::takes_type(op) {
                args.push(format!("cr.{}", kinds::constant(t.cranelift_type())));
            }
            match op.format() {
                Format::IntCompare | Format::FloatCompare => args.push(format!("«{code}»")),
                Format::LoadNoOffset => args.push("«»".to_string()),
                _ => {}
            }
            args.extend((0..operands.len()).map(|i| format!("p[{i}]")));
            let names = ["a", "b", "c"];
            let typed: Vec<String> = operands
                .iter()
                .zip(names)
                .map(|(nt, name)| format!("{name} := {}", nt.spelling()))
                .collect();
            let shape = format!("fn ({}) -> {}", typed.join(", "), gives.spelling());
            let body = format!("cr.return(array cr.Value [cr.{op}({})])", args.join(", "));
            let src = format!(
                "f := cr.function({shape}, {}),\n\
                 g := {shape} ( f({}) ),\n\
                 g.compile()",
                building(&body),
                names[..operands.len()].join(", "),
            );
            let calls = calls(operands);
            let mut given = Vec::new();
            for which in ["f", "g"] {
                match fixture.function(&format!("{src},\n{which}")) {
                    Ok(f) => given.push(fixture.given(f, &calls)),
                    Err(why) => {
                        assert!(why.contains("Cranelift: "), "{src}: {why}");
                        break;
                    }
                }
            }
            let [interpreted, compiled] = &given[..] else {
                without.entry(name.clone()).or_default().insert(gives.spelling());
                continue;
            };
            for ((call, &interpreted), &compiled) in calls.iter().zip(interpreted).zip(compiled) {
                let right = expected(&name, &code, gives, call);
                let bits = |v: i64| v as u64 & mask(gives);
                let holds = same(gives, bits(interpreted), right)
                    && same(gives, bits(compiled), right)
                    && (interpreted == compiled || gives.is_float());
                if !holds {
                    wrong.push(format!(
                        "{op} {code} giving {gives:?} over {call:x?}: {right:x}, interpreted \
                         {interpreted:x}, compiled {compiled:x}"
                    ));
                }
            }
        }
    }
    let shown = wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
    assert!(wrong.is_empty(), "{} wrong:\n{shown}", wrong.len());
    let without: Vec<(String, String)> = without
        .into_iter()
        .map(|(name, types)| (name, types.into_iter().collect::<Vec<_>>().join(" ")))
        .collect();
    let known: Vec<(String, String)> =
        NO_CODE.iter().map(|(name, types)| (name.to_string(), types.to_string())).collect();
    assert_eq!(without, known, "the instructions Cranelift has no machine code for");
}

#[test]
fn a_constant_gives_the_number_written() {
    let mut fixture = Fixture::new();
    for nt in NUMBERS {
        let (name, ends) = match nt {
            NumType::F32 => ("f32const(".to_string(), ["0.5", "-2.75"].map(String::from)),
            NumType::F64 => ("f64const(".to_string(), ["0.5", "-1000000.125"].map(String::from)),
            _ => {
                let ty = kinds::constant(nt.cranelift_type());
                (format!("iconst(cr.{ty}, "), [0, mask(nt) >> 1].map(|v| v.to_string()))
            }
        };
        let t = nt.spelling();
        for number in ends {
            let body = format!("cr.return(array cr.Value [cr.{name}{number})])");
            let built = format!("cr.function(fn () -> {t}, {})", building(&body));
            let [given, right] = [built, format!("fn () -> {t} ( {t} {number} )")].map(|src| {
                let f = fixture.function(&src).unwrap_or_else(|why| panic!("{src}: {why}"));
                fixture.given(f, &[Vec::new()])
            });
            assert_eq!(given, right, "{name}{number})");
        }
    }
}
