// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The calls that build a function around its instructions: `FunctionBuilder`'s own, those that
//! make what Cranelift passes whole, and those of its module that declare and define.
//! ›Backends are identities, and lowering is keyed by them‹ [[R309]]

use std::num::NonZeroU8;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::immediates::{Imm64, Offset32};
use cranelift_codegen::ir::instructions::BlockArg;
use cranelift_codegen::ir::{
    AbiParam, AliasRegion, AliasRegionData, ArgumentPurpose, Block, BlockCall,
    DynamicStackSlotData, DynamicType, DynamicTypeData, ExceptionTableData, ExceptionTableItem,
    ExceptionTag, ExtFuncData, GlobalValue, GlobalValueData, Inst, InstBuilder, JumpTableData,
    MemFlagsData, SigRef, Signature, SourceLoc, StackSlotData, StackSlotKind, Type, Value,
    ValueLabel,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::Variable;
use cranelift_module::{DataId, FuncId};

use super::kinds::{entry, At, Build, Function, Passed, Shape};
use super::open::{called_as, declare_logos, define, says, state};
use crate::run::{MachineFn, RunError};

/// A call that stands under `cr`.
pub(super) struct Row {
    pub(super) name: &'static str,
    pub(super) work: fn(At) -> Result<i64, RunError>,
    pub(super) entry: MachineFn,
}

/// A `row` builds in the innermost open function, a `state` asks the module too, and a `run` runs
/// Logos code (`At`'s methods).
macro_rules! rows {
    ($($way:ident $name:ident($($arg:ident: $ty:ty),*) |$on:ident| $work:expr;)*) => {
        &[$({
            fn work(at: At) -> Result<i64, RunError> {
                at.$way(&[$(stringify!($arg)),*], |$on, ($($arg,)*): ($($ty,)*)| $work)
            }
            Row {
                name: stringify!($name),
                work,
                entry: entry!(&work),
            }
        }),*]
    };
}

pub(super) static ROWS: &[Row] = rows! {
    row current_block() |b| b.current_block();
    row set_srcloc(srcloc: u32) |b| b.set_srcloc(SourceLoc::new(srcloc));
    row srcloc() |b| b.srcloc().bits();
    row create_block() |b| b.create_block();
    row set_cold_block(block: Block) |b| b.set_cold_block(block);
    row insert_block_after(block: Block, after: Block) |b| b.insert_block_after(block, after);
    row switch_to_block(block: Block) |b| b.switch_to_block(block);
    row seal_block(block: Block) |b| b.seal_block(block);
    row seal_all_blocks() |b| b.seal_all_blocks();
    row declare_var(ty: Type) |b| b.declare_var(ty);
    row declare_var_needs_stack_map(var: Variable) |b| b.declare_var_needs_stack_map(var);
    state try_use_var(var: Variable) |s| s.builder()?.try_use_var(var).map_err(says);
    row use_var(var: Variable) |b| b.use_var(var);
    state try_def_var(var: Variable, val: Value) |s| {
        s.builder()?.try_def_var(var, val).map_err(says)
    };
    row def_var(var: Variable, val: Value) |b| b.def_var(var, val);
    row set_val_label(val: Value, label: u32) |b| {
        b.set_val_label(val, ValueLabel::from_u32(label))
    };
    row declare_value_needs_stack_map(val: Value) |b| b.declare_value_needs_stack_map(val);
    row create_jump_table(def: BlockCall, table: Vec<BlockCall>) |b| {
        b.create_jump_table(JumpTableData::new(def, &table))
    };
    row create_sized_stack_slot(kind: StackSlotKind, size: u32, align_shift: u8) |b| {
        b.create_sized_stack_slot(StackSlotData::new(kind, size, align_shift))
    };
    row create_dynamic_stack_slot(kind: StackSlotKind, dyn_ty: DynamicType) |b| {
        b.create_dynamic_stack_slot(DynamicStackSlotData::new(kind, dyn_ty))
    };
    row import_signature(signature: Signature) |b| b.import_signature(signature);
    row import_function(name: String, signature: SigRef, colocated: bool, patchable: bool) |b| {
        let name = name.parse().expect("any text is a name");
        b.import_function(ExtFuncData { name, signature, colocated, patchable })
    };
    row create_global_value(data: GlobalValueData) |b| b.create_global_value(data);
    row ensure_inserted_block() |b| b.ensure_inserted_block();
    row append_block_params_for_function_params(block: Block) |b| {
        b.append_block_params_for_function_params(block)
    };
    row append_block_params_for_function_returns(block: Block) |b| {
        b.append_block_params_for_function_returns(block)
    };
    state finalize() |s| s.finalize();
    row block_params(block: Block) |b| b.block_params(block).to_vec();
    row signature(sigref: SigRef) |b| b.signature(sigref).cloned();
    row append_block_param(block: Block, ty: Type) |b| b.append_block_param(block, ty);
    row inst_results(inst: Inst) |b| b.inst_results(inst).to_vec();
    row change_jump_destination(inst: Inst, old_block: Block, new_block: Block) |b| {
        b.change_jump_destination(inst, old_block, new_block)
    };
    row is_unreachable() |b| b.is_unreachable();
    state call_memcpy(dest: Value, src: Value, size: Value) |s| {
        let config = s.config();
        s.builder()?.call_memcpy(config, dest, src, size);
        Ok(())
    };
    state emit_small_memory_copy(
        dest: Value, src: Value, size: u64, dest_align: u8, src_align: u8, non_overlapping: bool,
        flags: MemFlagsData
    ) |s| {
        let config = s.config();
        s.builder()?.emit_small_memory_copy(
            config, dest, src, size, dest_align, src_align, non_overlapping, flags,
        );
        Ok(())
    };
    state call_memset(buffer: Value, ch: Value, size: Value) |s| {
        let config = s.config();
        s.builder()?.call_memset(config, buffer, ch, size);
        Ok(())
    };
    state emit_small_memset(
        buffer: Value, ch: u8, size: u64, buffer_align: u8, flags: MemFlagsData
    ) |s| {
        let config = s.config();
        s.builder()?.emit_small_memset(config, buffer, ch, size, buffer_align, flags);
        Ok(())
    };
    state call_memmove(dest: Value, source: Value, size: Value) |s| {
        let config = s.config();
        s.builder()?.call_memmove(config, dest, source, size);
        Ok(())
    };
    state call_memcmp(left: Value, right: Value, size: Value) |s| {
        let config = s.config();
        Ok(s.builder()?.call_memcmp(config, left, right, size))
    };
    state emit_small_memory_compare(
        int_cc: IntCC, left: Value, right: Value, size: u64, left_align: NonZeroU8,
        right_align: NonZeroU8, flags: MemFlagsData
    ) |s| {
        let config = s.config();
        Ok(s.builder()?.emit_small_memory_compare(
            config, int_cc, left, right, size, left_align, right_align, flags,
        ))
    };

    row icmp_imm(cond: IntCC, x: Value, y: i64) |b| b.ins().icmp_imm(cond, x, y);
    row iadd_imm(x: Value, y: i64) |b| b.ins().iadd_imm(x, y);
    row imul_imm(x: Value, y: i64) |b| b.ins().imul_imm(x, y);
    row udiv_imm(x: Value, y: i64) |b| b.ins().udiv_imm(x, y);
    row sdiv_imm(x: Value, y: i64) |b| b.ins().sdiv_imm(x, y);
    row urem_imm(x: Value, y: i64) |b| b.ins().urem_imm(x, y);
    row srem_imm(x: Value, y: i64) |b| b.ins().srem_imm(x, y);
    row band_imm(x: Value, y: i64) |b| b.ins().band_imm(x, y);
    row bor_imm(x: Value, y: i64) |b| b.ins().bor_imm(x, y);
    row bxor_imm(x: Value, y: i64) |b| b.ins().bxor_imm(x, y);
    row rotl_imm(x: Value, y: i64) |b| b.ins().rotl_imm(x, y);
    row rotr_imm(x: Value, y: i64) |b| b.ins().rotr_imm(x, y);
    row ishl_imm(x: Value, y: i64) |b| b.ins().ishl_imm(x, y);
    row ushr_imm(x: Value, y: i64) |b| b.ins().ushr_imm(x, y);
    row sshr_imm(x: Value, y: i64) |b| b.ins().sshr_imm(x, y);

    row special_param(purpose: ArgumentPurpose) |b| b.func.special_param(purpose);
    row last_inst(block: Block) |b| b.func.layout.last_inst(block);
    row block_call(block: Block, args: Vec<Passed>) |b| {
        let args: Vec<_> = args.into_iter().map(|arg| arg.0).collect();
        b.func.dfg.block_call(block, &args)
    };
    row TryCallRet(index: u32) |_b| Passed(BlockArg::TryCallRet(index));
    row TryCallExn(index: u32) |_b| Passed(BlockArg::TryCallExn(index));
    row create_exception_table(
        signature: SigRef, normal_return: BlockCall, items: Vec<ExceptionTableItem>
    ) |b| {
        let table = ExceptionTableData::new(signature, normal_return, items);
        b.func.dfg.exception_tables.push(table)
    };
    row Tag(tag: u32, call: BlockCall) |_b| {
        ExceptionTableItem::Tag(ExceptionTag::from_u32(tag), call)
    };
    row Default(call: BlockCall) |_b| ExceptionTableItem::Default(call);
    row Context(context: Value) |_b| ExceptionTableItem::Context(context);
    row make_dynamic_ty(base_vector_ty: Type, dynamic_scale: GlobalValue) |b| {
        b.func.dfg.make_dynamic_ty(DynamicTypeData::new(base_vector_ty, dynamic_scale))
    };
    row insert_alias_region(user_id: u32, description: String) |b| {
        let region = AliasRegionData { user_id, description: description.into() };
        b.func.dfg.alias_regions.insert(region)
    };
    row with_alias_region(flags: MemFlagsData, region: AliasRegion) |_b| {
        flags.with_alias_region(Some(region))
    };
    row VMContext() |_b| GlobalValueData::VMContext;
    row Load(base: GlobalValue, offset: i32, global_type: Type, flags: MemFlagsData) |b| {
        let flags = b.func.dfg.mem_flags.insert(flags).expect("a function holds its memory flags");
        GlobalValueData::Load { base, offset: Offset32::new(offset), global_type, flags }
    };
    row IAddImm(base: GlobalValue, offset: i64, global_type: Type) |_b| {
        GlobalValueData::IAddImm { base, offset: Imm64::new(offset), global_type }
    };
    row Symbol(name: String, offset: i64, colocated: bool, tls: bool) |_b| {
        let name = name.parse().expect("any text is a name");
        GlobalValueData::Symbol { name, offset: Imm64::new(offset), colocated, tls }
    };
    row DynScaleTargetConst(vector_type: Type) |_b| {
        GlobalValueData::DynScaleTargetConst { vector_type }
    };

    state make_signature(params: Vec<AbiParam>, returns: Vec<AbiParam>, call_conv: CallConv) |_s| {
        Ok(Signature { params, returns, call_conv })
    };
    state declare_function(signature: Signature) |s| s.declare(&signature);
    run define_function(function: FuncId, build: Build) |rt| {
        // SAFETY: `build` is an argument of the type `Build` writes.
        unsafe { define(rt, function, build.0) }
    };
    run function(signature: Signature, build: Build) |rt| {
        // SAFETY: as in `define_function`.
        unsafe {
            let function = state(rt.store())?.declare(&signature)?;
            define(rt, function, build.0)?;
            Ok(function)
        }
    };
    state declare_func_in_func(function: FuncId) |s| s.refer(function);
    state declare_data(writable: bool) |s| s.declare_data(writable);
    state define_data(data: DataId, contents: Vec<u8>, align: u64) |s| {
        s.define_data(data, contents, align)
    };
    state declare_data_in_func(data: DataId) |s| s.refer_data(data);
};

/// The calls that take a Logos signature, or a function of one, for a `cr.Signature` or a
/// `cr.FuncId`.
pub(super) static LOGOS: &[Row] = rows! {
    run declare_function(signature: Shape) |rt| {
        // SAFETY: the parse reads this row for a signature alone (`takes_logos`).
        unsafe { declare_logos(rt, signature.0).map(Function) }
    };
    run define_function(function: Function, build: Build) |rt| {
        // SAFETY: as in `ROWS`, `function` one of the signature the parse read.
        unsafe {
            let id = called_as(rt, function.0)?;
            define(rt, id, build.0)
        }
    };
    run function(signature: Shape, build: Build) |rt| {
        // SAFETY: as in the two above.
        unsafe {
            let function = declare_logos(rt, signature.0)?;
            let id = called_as(rt, function)?;
            define(rt, id, build.0)?;
            Ok(Function(function))
        }
    };
    run declare_func_in_func(function: Function) |rt| {
        // SAFETY: as in `define_function`.
        unsafe {
            let id = called_as(rt, function.0)?;
            state(rt.store())?.refer(id)
        }
    };
};
