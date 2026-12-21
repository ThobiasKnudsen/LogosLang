// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Every instruction, built one way: by its opcode, its format and its operands, one arm for each
//! of Cranelift's formats. Which instructions there are, whether one is written with a type first,
//! and what it gives is read from Cranelift's description of it.
//! ›Backends are identities, and lowering is keyed by them‹ [[R309]]

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee128, Ieee16, Ieee32, Ieee64, Imm64, Offset32};
use cranelift_codegen::ir::instructions::InstructionFormat as Format;
use cranelift_codegen::ir::{
    types, AtomicRmwOp, Block, BlockCall, ConstantData, DataFlowGraph, DynamicStackSlot,
    ExceptionTable, FuncRef, GlobalValue, Inst, InstBuilder, JumpTable, MemFlags, MemFlagsData,
    Opcode, SigRef, StackSlot, TrapCode, Type, Value, ValueList,
};
use cranelift_frontend::{FuncInstBuilder, FunctionBuilder};

use super::kinds::{Args, At, Form, Given, Kind, Passed, Written};
use super::open::{cannot, state};
use crate::run::{RunError, Runtime};

/// What an instruction gives the program.
enum Gives {
    Nothing,
    One,
    Several,
    /// A call's results are as many as its signature says, so it gives itself, for
    /// `cr.inst_results`.
    Itself,
}

impl Gives {
    fn of(op: Opcode) -> Gives {
        match op.constraints().num_fixed_results() {
            _ if op.is_call() && !op.is_terminator() => Gives::Itself,
            0 => Gives::Nothing,
            1 => Gives::One,
            _ => Gives::Several,
        }
    }

    fn form<'a>(&self, names: &'a [&'a str], takes: fn() -> Vec<String>) -> Form<'a> {
        match self {
            Gives::Nothing => Form::of::<()>(names, takes),
            Gives::One => Form::of::<Value>(names, takes),
            Gives::Several => Form::of::<Vec<Value>>(names, takes),
            Gives::Itself => Form::of::<Inst>(names, takes),
        }
    }

    /// # Safety
    /// `place` must be the one a call of [`Gives::form`] is handed.
    unsafe fn give(&self, rt: &mut Runtime, inst: Inst, place: i64) -> Result<i64, RunError> {
        let b = state(rt.store())?.builder()?;
        match self {
            Gives::Nothing => ().give(rt, place),
            Gives::One => b.func.dfg.first_result(inst).give(rt, place),
            Gives::Several => b.inst_results(inst).to_vec().give(rt, place),
            Gives::Itself => inst.give(rt, place),
        }
    }
}

/// Whether the type an instruction works on is written, as its first argument, where no operand
/// tells it.
pub(super) fn takes_type(op: Opcode) -> bool {
    let constraints = op.constraints();
    constraints.is_polymorphic() && !constraints.use_typevar_operand()
}

/// An instruction about to be built in the function the calls build.
struct New<'f> {
    b: &'f mut FunctionBuilder<'static>,
    op: Opcode,
    /// The type written before its operands.
    written: Option<Type>,
}

impl<'f> New<'f> {
    /// The builder, and the two things each format's method takes first: the opcode and the type
    /// it works on, the one written or else that of the operand `by`.
    fn on(self, by: Option<Value>) -> (FuncInstBuilder<'f, 'static>, Opcode, Type) {
        let polymorphic = self.op.constraints().is_polymorphic();
        let told = by.filter(|_| polymorphic).map(|v| self.b.func.dfg.value_type(v));
        (self.b.ins(), self.op, self.written.or(told).unwrap_or(types::INVALID))
    }

    fn graph(&mut self) -> &mut DataFlowGraph {
        &mut self.b.func.dfg
    }

    fn flags(&mut self, flags: MemFlagsData) -> MemFlags {
        self.graph().mem_flags.insert(flags).expect("a function holds its memory flags")
    }

    fn list(&mut self, values: &[Value]) -> ValueList {
        ValueList::from_slice(values, &mut self.graph().value_lists)
    }

    fn block_call(&mut self, block: Block, args: Vec<Passed>) -> BlockCall {
        let args: Vec<_> = args.into_iter().map(|arg| arg.0).collect();
        self.graph().block_call(block, &args)
    }
}

/// The instruction `op`, and the type it may be written with first.
struct Instruction<'a, 'r> {
    at: At<'a, 'r>,
    op: Opcode,
}

impl Instruction<'_, '_> {
    /// The instruction of `work`, whose operands are `names`.
    fn row<A: Args>(
        self,
        names: &[&str],
        work: impl Fn(New, A) -> Result<Inst, RunError>,
    ) -> Result<i64, RunError> {
        let Instruction { at, op } = self;
        let gives = Gives::of(op);
        let typed = takes_type(op);
        let takes = if typed { after_type::<A> } else { A::texts };
        let names: Vec<&str> =
            ["ty"].into_iter().filter(|_| typed).chain(names.iter().copied()).collect();
        // SAFETY: the words and the place are a call's of the form they stand beside.
        at.guarded(&gives.form(&names, takes), &|rt, words, place| unsafe {
            let (ty, words) = words.split_at(usize::from(typed));
            let written = ty.first().map(|&ty| <Type as Kind>::read(rt, ty)).transpose()?;
            let args = A::read(rt, words)?;
            let b = state(rt.store())?.builder()?;
            let inst = work(New { b, op, written }, args)?;
            gives.give(rt, inst, place)
        })
    }
}

/// The types of the operands `A` after the one written first.
fn after_type<A: Args>() -> Vec<String> {
    [<Type as Kind>::text()].into_iter().chain(A::texts()).collect()
}

/// The bytes of a constant, as many as it has.
fn bytes<const N: usize>(given: Vec<u8>) -> Result<[u8; N], RunError> {
    let size = given.len();
    given.try_into().map_err(|_| cannot(format!("the constant has {N} bytes, not {size}")))
}

/// The signature of `op`, as a call of it is written.
pub(super) fn signature(op: Opcode) -> Written {
    let mut written = Written::default();
    build(At::Written(&mut written), op).expect("writing a signature builds nothing");
    written
}

/// The instruction `op` in the innermost open function, its operands in the order Cranelift's own
/// builder takes them.
pub(super) fn build(at: At, op: Opcode) -> Result<i64, RunError> {
    let i = Instruction { at, op };
    match op.format() {
        Format::NullAry => i.row(&[], |n, ()| {
            let (i, op, ty) = n.on(None);
            Ok(i.NullAry(op, ty).0)
        }),
        Format::Unary => i.row(&["x"], |n, (x,): (Value,)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.Unary(op, ty, x).0)
        }),
        Format::UnaryImm => i.row(&["imm"], |n, (imm,): (i64,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryImm(op, ty, Imm64::new(imm)).0)
        }),
        Format::UnaryIeee16 => i.row(&["bytes"], |n, (given,): (Vec<u8>,)| {
            let imm = Ieee16::with_bits(u16::from_le_bytes(bytes(given)?));
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryIeee16(op, ty, imm).0)
        }),
        Format::UnaryIeee32 => i.row(&["imm"], |n, (imm,): (Ieee32,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryIeee32(op, ty, imm).0)
        }),
        Format::UnaryIeee64 => i.row(&["imm"], |n, (imm,): (Ieee64,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryIeee64(op, ty, imm).0)
        }),
        Format::UnaryConst => i.row(&["bytes"], |mut n, (given,): (Vec<u8>,)| {
            // `vconst` is written with its type, and `f128const` has one only.
            let data = match n.written {
                Some(_) => ConstantData::from(given),
                None => Ieee128::with_bits(u128::from_le_bytes(bytes(given)?)).into(),
            };
            let constant = n.graph().constants.insert(data);
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryConst(op, ty, constant).0)
        }),
        Format::UnaryGlobalValue => i.row(&["global"], |n, (global,): (GlobalValue,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.UnaryGlobalValue(op, ty, global).0)
        }),
        Format::Binary => i.row(&["x", "y"], |n, (x, y): (Value, Value)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.Binary(op, ty, x, y).0)
        }),
        Format::BinaryImm8 => i.row(&["x", "imm"], |n, (x, imm): (Value, u8)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.BinaryImm8(op, ty, imm, x).0)
        }),
        Format::Ternary => i.row(&["x", "y", "z"], |n, (x, y, z): (Value, Value, Value)| {
            // The first operand of `select` and its like is a condition.
            let (i, op, ty) = n.on(Some(y));
            Ok(i.Ternary(op, ty, x, y, z).0)
        }),
        Format::TernaryImm8 => i.row(&["x", "y", "imm"], |n, (x, y, imm): (Value, Value, u8)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.TernaryImm8(op, ty, imm, x, y).0)
        }),
        Format::MultiAry => i.row(&["args"], |mut n, (args,): (Vec<Value>,)| {
            let args = n.list(&args);
            let (i, op, ty) = n.on(None);
            Ok(i.MultiAry(op, ty, args).0)
        }),
        Format::Shuffle => {
            i.row(&["a", "b", "mask"], |mut n, (a, b, mask): (Value, Value, Vec<u8>)| {
                let mask = n.graph().immediates.push(ConstantData::from(mask));
                let (i, op, ty) = n.on(Some(a));
                Ok(i.Shuffle(op, ty, mask, a, b).0)
            })
        }
        Format::IntCompare => i.row(&["cond", "x", "y"], |n, (cond, x, y): (IntCC, _, _)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.IntCompare(op, ty, cond, x, y).0)
        }),
        Format::FloatCompare => i.row(&["cond", "x", "y"], |n, (cond, x, y): (FloatCC, _, _)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.FloatCompare(op, ty, cond, x, y).0)
        }),
        Format::Jump => i.row(&["block", "args"], |mut n, (block, args)| {
            let to = n.block_call(block, args);
            let (i, op, ty) = n.on(None);
            Ok(i.Jump(op, ty, to).0)
        }),
        Format::Brif => i.row(
            &["c", "block_then", "args_then", "block_else", "args_else"],
            |mut n, (c, yes, yes_args, no, no_args)| {
                let yes = n.block_call(yes, yes_args);
                let no = n.block_call(no, no_args);
                let (i, op, ty) = n.on(Some(c));
                Ok(i.Brif(op, ty, yes, no, c).0)
            },
        ),
        Format::BranchTable => i.row(&["x", "table"], |n, (x, table): (_, JumpTable)| {
            let (i, op, ty) = n.on(Some(x));
            Ok(i.BranchTable(op, ty, table, x).0)
        }),
        Format::Call => i.row(&["function", "args"], |mut n, (f, args): (FuncRef, Vec<Value>)| {
            let args = n.list(&args);
            let (i, op, ty) = n.on(None);
            Ok(i.Call(op, ty, f, args).0)
        }),
        Format::CallIndirect => i.row(
            &["signature", "callee", "args"],
            |mut n, (signature, callee, args): (SigRef, Value, Vec<Value>)| {
                let args = n.list(&[&[callee][..], &args].concat());
                let (i, op, ty) = n.on(Some(callee));
                Ok(i.CallIndirect(op, ty, signature, args).0)
            },
        ),
        Format::TryCall => i.row(
            &["function", "args", "table"],
            |mut n, (f, args, table): (FuncRef, Vec<Value>, ExceptionTable)| {
                let args = n.list(&args);
                let (i, op, ty) = n.on(None);
                Ok(i.TryCall(op, ty, f, table, args).0)
            },
        ),
        Format::TryCallIndirect => i.row(
            &["callee", "args", "table"],
            |mut n, (callee, args, table): (Value, Vec<Value>, ExceptionTable)| {
                let args = n.list(&[&[callee][..], &args].concat());
                let (i, op, ty) = n.on(Some(callee));
                Ok(i.TryCallIndirect(op, ty, table, args).0)
            },
        ),
        Format::FuncAddr => i.row(&["function"], |n, (f,): (FuncRef,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.FuncAddr(op, ty, f).0)
        }),
        Format::AtomicRmw => i.row(
            &["flags", "op", "p", "x"],
            |mut n, (flags, rmw, p, x): (MemFlagsData, AtomicRmwOp, Value, Value)| {
                let flags = n.flags(flags);
                let (i, op, ty) = n.on(Some(x));
                Ok(i.AtomicRmw(op, ty, flags, rmw, p, x).0)
            },
        ),
        Format::AtomicCas => i.row(
            &["flags", "p", "e", "x"],
            |mut n, (flags, p, e, x): (MemFlagsData, Value, Value, Value)| {
                let flags = n.flags(flags);
                let (i, op, ty) = n.on(Some(x));
                Ok(i.AtomicCas(op, ty, flags, p, e, x).0)
            },
        ),
        Format::Load => i.row(&["flags", "p", "offset"], |mut n, (flags, p, offset)| {
            let flags = n.flags(flags);
            let (i, op, ty) = n.on(Some(p));
            Ok(i.Load(op, ty, flags, Offset32::new(offset), p).0)
        }),
        Format::Store => i.row(&["flags", "x", "p", "offset"], |mut n, (flags, x, p, offset)| {
            let flags = n.flags(flags);
            let (i, op, ty) = n.on(Some(x));
            Ok(i.Store(op, ty, flags, Offset32::new(offset), x, p).0)
        }),
        Format::LoadNoOffset => i.row(&["flags", "p"], |mut n, (flags, p)| {
            let flags = n.flags(flags);
            let (i, op, ty) = n.on(Some(p));
            Ok(i.LoadNoOffset(op, ty, flags, p).0)
        }),
        Format::StoreNoOffset => i.row(&["flags", "x", "p"], |mut n, (flags, x, p)| {
            let flags = n.flags(flags);
            let (i, op, ty) = n.on(Some(x));
            Ok(i.StoreNoOffset(op, ty, flags, x, p).0)
        }),
        Format::StackLoad => i.row(&["slot", "offset"], |n, (slot, offset): (StackSlot, i32)| {
            let (i, op, ty) = n.on(None);
            Ok(i.StackLoad(op, ty, slot, Offset32::new(offset)).0)
        }),
        Format::StackStore => {
            i.row(&["x", "slot", "offset"], |n, (x, slot, offset): (Value, StackSlot, i32)| {
                let (i, op, ty) = n.on(Some(x));
                Ok(i.StackStore(op, ty, slot, Offset32::new(offset), x).0)
            })
        }
        Format::DynamicStackLoad => i.row(&["slot"], |n, (slot,): (DynamicStackSlot,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.DynamicStackLoad(op, ty, slot).0)
        }),
        Format::DynamicStackStore => {
            i.row(&["x", "slot"], |n, (x, slot): (Value, DynamicStackSlot)| {
                let (i, op, ty) = n.on(Some(x));
                Ok(i.DynamicStackStore(op, ty, slot, x).0)
            })
        }
        Format::Trap => i.row(&["code"], |n, (code,): (TrapCode,)| {
            let (i, op, ty) = n.on(None);
            Ok(i.Trap(op, ty, code).0)
        }),
        Format::CondTrap => i.row(&["c", "code"], |n, (c, code): (Value, TrapCode)| {
            let (i, op, ty) = n.on(Some(c));
            Ok(i.CondTrap(op, ty, code, c).0)
        }),
        Format::IntAddTrap => {
            i.row(&["x", "y", "code"], |n, (x, y, code): (Value, Value, TrapCode)| {
                let (i, op, ty) = n.on(Some(x));
                Ok(i.IntAddTrap(op, ty, code, x, y).0)
            })
        }
        Format::ExceptionHandlerAddress => {
            i.row(&["block", "index"], |n, (block, index): (Block, i64)| {
                let (i, op, ty) = n.on(None);
                Ok(i.ExceptionHandlerAddress(op, ty, block, Imm64::new(index)).0)
            })
        }
    }
}
