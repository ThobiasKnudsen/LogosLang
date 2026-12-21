// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Every instruction, each in a function of its own that Logos builds, written from Cranelift's
//! description of it: its format, and the types of what it takes and gives.

use std::collections::BTreeSet;

use cranelift_codegen::ir::instructions::{InstructionFormat as Format, ResolvedConstraint};
use cranelift_codegen::ir::Type;

use super::*;

/// The instructions of the Cranelift the seed is built with.
const INSTRUCTIONS: &str = "\
    atomic_cas atomic_load atomic_rmw atomic_store avg_round band band_not bitcast bitrev \
    bitselect blendv bmask bnot bor bor_not br_table brif bswap bxor bxor_not call call_indirect \
    ceil cls clz ctz debugtrap dynamic_stack_addr dynamic_stack_load dynamic_stack_store \
    extract_vector extractlane f128const f16const f32const f64const fabs fadd fcmp fcopysign \
    fcvt_from_sint fcvt_from_uint fcvt_to_sint fcvt_to_sint_sat fcvt_to_uint fcvt_to_uint_sat \
    fdemote fdiv fence floor fma fmax fmin fmul fneg fpromote fsub func_addr fvdemote \
    fvpromote_low get_exception_handler_address get_frame_pointer get_pinned_reg \
    get_return_address get_stack_pointer global_value iabs iadd iadd_pairwise icmp iconcat iconst \
    imul ineg insertlane ireduce ishl isplit istore16 istore32 istore8 isub jump load nearest nop \
    popcnt return return_call return_call_indirect rotl rotr sadd_overflow sadd_overflow_cin \
    sadd_sat scalar_to_vector sdiv select select_spectre_guard sequence_point set_pinned_reg \
    sextend shuffle sload16 sload16x4 sload32 sload32x2 sload8 sload8x8 smax smin smul_overflow \
    smulhi snarrow splat sqmul_round_sat sqrt srem sshr ssub_overflow ssub_overflow_bin ssub_sat \
    stack_addr stack_load stack_store stack_switch store swiden_high swiden_low swizzle \
    symbol_value tls_value trap trapnz trapz trunc try_call try_call_indirect uadd_overflow \
    uadd_overflow_cin uadd_overflow_trap uadd_sat udiv uextend uload16 uload16x4 uload32 \
    uload32x2 uload8 uload8x8 umax umin umul_overflow umulhi unarrow urem ushr usub_overflow \
    usub_overflow_bin usub_sat uunarrow uwiden_high uwiden_low vall_true vany_true vconst \
    vhigh_bits x86_cvtt2dq x86_pmaddubsw x86_pmulhrsw x86_pshufb";

/// The instructions Cranelift builds and gives no machine code for here, in its own words.
#[cfg(target_arch = "x86_64")]
const REFUSED: &[(&str, &str)] = &[
    ("dynamic_stack_load", NO_DYNAMIC_VECTOR),
    ("dynamic_stack_store", NO_DYNAMIC_VECTOR),
    ("extract_vector", NO_DYNAMIC_VECTOR),
    ("dynamic_stack_addr", NO_LOWERING),
    ("tls_value", NO_LOWERING),
    ("sadd_overflow_cin", NO_LOWERING),
    ("uadd_overflow_cin", NO_LOWERING),
    ("ssub_overflow_bin", NO_LOWERING),
    ("usub_overflow_bin", NO_LOWERING),
    ("uunarrow", NO_LOWERING),
];

#[cfg(target_arch = "x86_64")]
const NO_DYNAMIC_VECTOR: &str = "Unsupported feature: Unexpected SSA-value type: types::I8x16xN";

#[cfg(target_arch = "x86_64")]
const NO_LOWERING: &str = "Unsupported feature: should be implemented in ISLE";

#[test]
fn cranelift_has_the_instructions_these_tests_know() {
    let known: BTreeSet<String> = INSTRUCTIONS.split_whitespace().map(String::from).collect();
    let has: BTreeSet<String> = Opcode::all().iter().map(Opcode::to_string).collect();
    let new: Vec<_> = has.difference(&known).collect();
    let gone: Vec<_> = known.difference(&has).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "Cranelift has the new instructions {new:?} and no longer {gone:?}"
    );
    assert!(Opcode::all().len() <= BUILDS.len() * BUILDS[0].len(), "`BUILDS` is too small");
}

/// The types an instruction is tried under, those every machine has first.
const TRIED: [Type; 19] = [
    types::I64,
    types::I32,
    types::F64,
    types::F32,
    types::I8X16,
    types::I16X8,
    types::I32X4,
    types::I64X2,
    types::F32X4,
    types::F64X2,
    types::I8X8,
    types::I16X4,
    types::I8,
    types::I16,
    types::I128,
    types::F16,
    types::F128,
    types::I8X16XN,
    types::I32X4XN,
];

fn named(ty: Type) -> String {
    format!("cr.{}", kinds::constant(ty))
}

fn params(of: &[Type]) -> String {
    let one = |ty: &Type| format!("cr.AbiParam({}, «normal», «none»)", named(*ty));
    format!("array cr.AbiParam [{}]", of.iter().map(one).collect::<Vec<_>>().join(", "))
}

/// The program that builds a function of `op` alone under the type `ty`: its operands are the
/// function's parameters, and what it gives is what the function gives. Where an operand may have
/// one of several types it has the one `choice` counts, and no program is left once each has been
/// had.
fn alone(op: Opcode, ty: Type, choice: usize) -> Option<String> {
    let constraints = op.constraints();
    let mut most = 1;
    let mut takes = Vec::new();
    for i in 0..constraints.num_fixed_value_arguments() {
        takes.push(match constraints.value_argument_constraint(i, ty) {
            ResolvedConstraint::Bound(ty) => ty,
            ResolvedConstraint::Free(set) => {
                let fits: Vec<Type> = TRIED.into_iter().filter(|&ty| set.contains(ty)).collect();
                most = most.max(fits.len());
                fits[choice % fits.len()]
            }
        });
    }
    if choice >= most {
        return None;
    }
    let gives: Vec<Type> =
        (0..constraints.num_fixed_results()).map(|i| constraints.result_type(i, ty)).collect();

    let v = |i: usize| format!("p[{i}]");
    let text = |given: &str| given.to_string();
    let zeros = |n: u32| format!("array u8 [{}]", vec!["0"; n as usize].join(", "));
    let (empty, flags, trap) = (text("array cr.Value []"), text("«»"), text("«user1»"));
    let callee = text("cr.declare_func_in_func(callee)");
    let table = text(
        "cr.create_exception_table(cr.import_signature(shape), cr.block_call(next, array \
         cr.Value []), array cr.ExceptionTableItem [cr.Default(cr.block_call(next, array cr.Value \
         []))])",
    );
    let slot = text("cr.create_sized_stack_slot(«explicit_slot», 16, 4)");
    let dynamic = text(
        "cr.create_dynamic_stack_slot(«explicit_dynamic_slot», cr.make_dynamic_ty(cr.I8X16, \
         cr.create_global_value(cr.DynScaleTargetConst(cr.I8X16))))",
    );
    let mut args = match op.format() {
        Format::NullAry => vec![],
        Format::Unary => vec![v(0)],
        Format::UnaryImm => vec![text("5")],
        Format::UnaryIeee16 => vec![zeros(2)],
        Format::UnaryIeee32 | Format::UnaryIeee64 => vec![text("1.5")],
        Format::UnaryConst => vec![zeros(if ty == types::INVALID { 16 } else { ty.bytes() })],
        Format::UnaryGlobalValue => vec![text("cr.declare_data_in_func(data)")],
        Format::Binary => vec![v(0), v(1)],
        Format::BinaryImm8 => vec![v(0), text("0")],
        Format::Ternary => vec![v(0), v(1), v(2)],
        Format::TernaryImm8 => vec![v(0), v(1), text("0")],
        Format::MultiAry => vec![empty],
        Format::Shuffle => vec![v(0), v(1), zeros(16)],
        Format::IntCompare | Format::FloatCompare => vec![text("«eq»"), v(0), v(1)],
        Format::Jump => vec![text("next"), empty],
        Format::Brif => vec![v(0), text("next"), empty.clone(), text("next"), empty],
        Format::BranchTable => {
            let to = "cr.block_call(next, array cr.Value [])";
            vec![v(0), format!("cr.create_jump_table({to}, array cr.BlockCall [{to}])")]
        }
        Format::Call => vec![callee.clone(), empty],
        Format::CallIndirect => vec![text("cr.import_signature(shape)"), v(0), empty],
        Format::TryCall => vec![callee.clone(), empty, table.clone()],
        Format::TryCallIndirect => vec![v(0), empty, table.clone()],
        Format::FuncAddr => vec![callee.clone()],
        Format::AtomicRmw => vec![flags, text("«add»"), v(0), v(1)],
        Format::AtomicCas => vec![flags, v(0), v(1), v(2)],
        Format::Load => vec![flags, v(0), text("0")],
        Format::Store => vec![flags, v(0), v(1), text("0")],
        Format::LoadNoOffset => vec![flags, v(0)],
        Format::StoreNoOffset => vec![flags, v(0), v(1)],
        Format::StackLoad => vec![slot, text("0")],
        Format::StackStore => vec![v(0), slot, text("0")],
        Format::DynamicStackLoad => vec![dynamic],
        Format::DynamicStackStore => vec![v(0), dynamic],
        Format::Trap => vec![trap],
        Format::CondTrap => vec![v(0), trap],
        Format::IntAddTrap => vec![v(0), v(1), trap],
        Format::ExceptionHandlerAddress => vec![text("trying"), text("0")],
    };
    if instruction::takes_type(op) {
        args.insert(0, named(ty));
    }

    let mut lines = vec![text("next := cr.create_block()"), text("trying := cr.create_block()")];
    let built = format!("cr.{op}({})", args.join(", "));
    let given = match gives.len() {
        0 => text("array cr.Value []"),
        1 => text("array cr.Value [r]"),
        _ => text("r"),
    };
    lines.push(match gives.is_empty() {
        true if op.is_call() && !op.is_terminator() => format!("{built}.free()"),
        true => built,
        false => format!("r := {built}"),
    });
    if op.format() == Format::ExceptionHandlerAddress {
        lines.push(text("cr.jump(trying, array cr.Value [])"));
        lines.push(text("cr.switch_to_block(trying)"));
        lines.push(format!("cr.try_call({callee}, array cr.Value [], {table})"));
    } else if !op.is_terminator() {
        lines.push(text("cr.jump(next, array cr.Value [])"));
    }
    lines.push(text("cr.switch_to_block(next)"));
    lines.push(format!("cr.return({given})"));

    // Cranelift lets only a function of this convention end in a call.
    let convention = if op.is_call() && op.is_return() { "tail" } else { "system_v" };
    Some(format!(
        "shape := cr.make_signature(array cr.AbiParam [], array cr.AbiParam [], «{convention}»),\n\
         callee := cr.function(shape, {}),\n\
         data := cr.declare_data(false),\n\
         cr.define_data(data, array u8 [1, 2, 3, 4, 5, 6, 7, 8], 8),\n\
         cr.function(cr.make_signature({}, {}, «{convention}»), {}).free(),\n\
         1",
        building("cr.return(p)"),
        params(&takes),
        params(&gives),
        building(&lines.join(",\n")),
    ))
}

/// What Cranelift says of `op` under the first type it is tried with, where it compiles it under
/// none.
fn refusal(fixture: &mut Fixture, op: Opcode) -> Option<String> {
    // Their sets also hold types they are not for.
    let dynamic = [Opcode::ExtractVector, Opcode::DynamicStackLoad, Opcode::DynamicStackStore];
    let is_for = |ty: Type| ty.is_dynamic_vector() || !dynamic.contains(&op);
    let under: Vec<Type> = match op.constraints().ctrl_typeset() {
        Some(set) => TRIED.into_iter().filter(|&ty| set.contains(ty) && is_for(ty)).collect(),
        None => vec![types::INVALID],
    };
    let mut first = None;
    for ty in under {
        for src in (0..).map_while(|choice| alone(op, ty, choice)) {
            match fixture.number(&src) {
                Ok(_) => return None,
                Err(why) if !why.contains("Cranelift: ") => return Some(format!("{why}\n{src}")),
                Err(why) => {
                    first.get_or_insert(why);
                }
            }
        }
    }
    Some(first.unwrap_or_else(|| panic!("no type of `TRIED` fits `{op}`")))
}

#[test]
fn every_instruction_is_compiled_or_refused_in_cranelifts_own_words() {
    let mut fixture = Fixture::new();
    let mut changed = Vec::new();
    for &op in Opcode::all() {
        let name = op.to_string();
        let was = REFUSED.iter().find(|(refused, _)| *refused == name).map(|(_, why)| *why);
        match (refusal(&mut fixture, op), was) {
            (None, None) => {}
            (Some(why), Some(was)) if why.contains(&format!("Cranelift: {was}")) => {}
            (why, was) => changed.push(format!("`{name}` was {was:?} and is {why:?}")),
        }
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}
