// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Cranelift's own instructions, one to one, as members of the backend's identity: `cr.iadd(a, b)`
//! (›Backends are identities, and lowering is keyed by them‹ [[R309]]). Which there are, what each
//! takes and what it gives is read from Cranelift's description of it, never from a list here. The
//! machine code the interpreter jumps to is built by the piece of Rust the compiler builds with,
//! so no instruction's meaning is written in Rust.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::{Ieee32, Ieee64, Imm64};
use cranelift_codegen::ir::instructions::{InstructionFormat, ResolvedConstraint};
use cranelift_codegen::ir::{
    types, DataFlowGraph, InstBuilderBase, InstructionData, Opcode, Type, Value,
};
use cranelift_frontend::FunctionBuilder;

use super::callable::{self, Callables};
use super::numtype::{of_type_node, NumType};
use super::type_mint::{self, KeyPart};
use super::{array, meta, mint, operand_of, read, string, Cx, Operand};
use crate::compile::{self, CompileError, Lowerer};
use crate::dyad::{self, DyadPtr};
use crate::parse::{Assoc, Constructed, ParseError, Parser, ParsingTape};
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[cfg(test)]
mod tests;

/// The name a program reads the instructions through.
const NAME: &str = "cr";

/// An instruction's value operands, in Cranelift's order.
const ROLES: [&str; 3] = ["x", "y", "z"];

/// The backend's identity, and the constructor and run every instruction shares.
#[derive(Debug, Clone, Copy)]
pub struct Backend {
    id: DyadPtr,
    construct: DyadPtr,
    run: DyadPtr,
}

impl Backend {
    /// Whether `id` is the backend or one of its instructions, which build from what they are
    /// given alone.
    ///
    /// # Safety
    /// `id` must be a type node from the store.
    pub(crate) unsafe fn holds(&self, id: DyadPtr) -> bool {
        id == self.id || (meta::is_record_type(id) && meta::mint_of(id) == self.id)
    }
}

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> Backend {
    let record =
        meta::operand_record(cx, meta::TUPLE_TAG, meta::prec::INERT, Assoc::Left, &[], &[]);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(NAME, id);
    cx.lower.insert(id, lower);
    Backend {
        id,
        construct: callable::mint(
            cx.store,
            cs.callable,
            construct as *const () as usize,
            cs.seed_parse,
        ),
        run: callable::mint_native(cx.store, cs.callable, run, cs.seed_native),
    }
}

/// The instruction `name` read as a member of `of`: its identity, made the first time a program
/// names it; `None` where `of` is not the backend.
///
/// # Safety
/// `of` must be a dyad from the store.
pub(crate) unsafe fn member(
    store: &mut Store,
    types: &Core,
    of: DyadPtr,
    name: &str,
) -> Result<Option<DyadPtr>, ParseError> {
    let backend = types.cranelift;
    if of != backend.id {
        return Ok(None);
    }
    let Ok(op) = name.parse::<Opcode>() else {
        return Err(refused(format!("Cranelift has no instruction `{name}`")));
    };
    if let Some(why) = left_out(op) {
        return Err(refused(format!("no program can name `{NAME}.{name}` yet: {why}")));
    }
    let values = op.constraints().num_fixed_value_arguments();
    let key = [KeyPart::Name(name.to_string())];
    type_mint::mint_of_parts(store, types, backend.id, &key, |store| {
        let name = string::build_text(store, types.string_, name.as_bytes());
        let key = array::build(store, types.array_, &[name]);
        let record = meta::family_record(store, types.string_, backend.id, &ROLES[..values], key);
        let id = store.alloc_head(types.type_, record);
        meta::install_constructor(id, backend.construct);
        Ok(Some(id))
    })
    .map_err(ParseError::Run)
}

fn refused(why: String) -> ParseError {
    ParseError::Instruction(Box::new(why))
}

/// Why Cranelift's description of `op` keeps it from standing in a program yet; `None` for one
/// that stands.
fn left_out(op: Opcode) -> Option<String> {
    let results = op.constraints().num_fixed_results();
    Some(if op.can_trap() {
        "it can trap, which would end the program instead of giving a checked error".into()
    } else if op.is_terminator() || op.is_branch() || op.is_call() {
        "it moves the run to other code".into()
    } else if op.can_load() || op.can_store() {
        "it reads or writes memory".into()
    } else if op.other_side_effects() {
        "it does more than give a value".into()
    } else if results != 1 {
        format!("it gives {results} values, where a node gives one")
    } else if let Some(shape) = Shape::of(op) {
        let foreign = shape.foreign()?;
        format!("it works on `{foreign}`, and Logos has no such type")
    } else {
        format!("Cranelift builds it from parts no program can write (`{:?}`)", op.format())
    })
}

/// What a program writes between an instruction's brackets, in the order Cranelift's own builder
/// takes it: a condition code, the type it gives where no operand sets it, then its constant or
/// its values.
struct Shape {
    op: Opcode,
    codes: Vec<String>,
    names_type: bool,
    values: usize,
    /// The value whose type sets the instruction's.
    sets: Option<usize>,
}

impl Shape {
    /// `None` where no piece of Rust builds `op`'s format.
    fn of(op: Opcode) -> Option<Shape> {
        let constraints = op.constraints();
        let codes: Vec<String> = match op.format() {
            InstructionFormat::IntCompare => IntCC::all().iter().map(|c| c.to_string()).collect(),
            InstructionFormat::FloatCompare => {
                FloatCC::all().iter().map(|c| c.to_string()).collect()
            }
            _ => Vec::new(),
        };
        let values = constraints.num_fixed_value_arguments();
        let code = codes.first().map_or("", |c| c);
        let args = [0, 1, 2].map(Value::from_u32);
        let mut dfg = DataFlowGraph::new();
        let data = data(op, code, 0, &args, &mut dfg)?;
        let by_operand = constraints.use_typevar_operand();
        let set_by = by_operand.then(|| data.typevar_operand(&dfg.value_lists)).flatten();
        Some(Shape {
            op,
            codes,
            names_type: constraints.is_polymorphic() && !by_operand,
            values,
            sets: set_by.map(|v| v.as_u32() as usize),
        })
    }

    /// The types that can set the instruction's, as Logos has them; the one invalid type for an
    /// instruction that is the same over every operand.
    fn controls(&self) -> Vec<Type> {
        match self.op.constraints().ctrl_typeset() {
            Some(set) => {
                let mut held: Vec<Type> = number_types()
                    .map(NumType::cranelift_type)
                    .filter(|&t| set.contains(t))
                    .collect();
                held.dedup();
                held
            }
            None => vec![types::INVALID],
        }
    }

    /// The type the instruction gives under `control`.
    fn result(&self, control: Type) -> Type {
        self.op.constraints().result_type(0, control)
    }

    /// The number types that fit the value `i` under `control`.
    fn fits(&self, i: usize, control: Type) -> Vec<NumType> {
        let constraint = self.op.constraints().value_argument_constraint(i, control);
        number_types()
            .filter(|nt| match constraint {
                ResolvedConstraint::Bound(t) => nt.cranelift_type() == t,
                ResolvedConstraint::Free(set) => {
                    let t = nt.cranelift_type();
                    // A cast of bits keeps their number, which Cranelift's verifier asks beside
                    // the type sets.
                    let casts = self.op.format() == InstructionFormat::LoadNoOffset;
                    set.contains(t) && (!casts || t.bits() == control.bits())
                }
            })
            .collect()
    }

    /// Whether the value `i` always has the type that sets the instruction's.
    fn follows(&self, i: usize) -> bool {
        self.controls().into_iter().all(|control| {
            let constraint = self.op.constraints().value_argument_constraint(i, control);
            matches!(constraint, ResolvedConstraint::Bound(t) if t == control)
        })
    }

    /// The number types that fit the value `i` under any control.
    fn fits_ever(&self, i: usize) -> Vec<NumType> {
        let controls = self.controls();
        number_types()
            .filter(|nt| controls.iter().any(|&control| self.fits(i, control).contains(nt)))
            .collect()
    }

    fn works_under(&self, control: Type) -> bool {
        self.controls().contains(&control) && self.foreign_under(control).is_none()
    }

    /// A type the instruction takes or gives under `control` that Logos has no number type for.
    fn foreign_under(&self, control: Type) -> Option<Type> {
        let result = self.result(control);
        if named(result).is_none() {
            return Some(result);
        }
        (0..self.values).find(|&i| self.fits(i, control).is_empty()).map(|i| {
            match self.op.constraints().value_argument_constraint(i, control) {
                ResolvedConstraint::Bound(t) => t,
                ResolvedConstraint::Free(set) => set.example(),
            }
        })
    }

    /// A type that keeps the instruction from every number type Logos has; `None` where it works
    /// on one.
    fn foreign(&self) -> Option<Type> {
        let controls = self.controls();
        let Some(&first) = controls.first() else {
            return self.op.constraints().ctrl_typeset().map(|set| set.example());
        };
        if controls.iter().any(|&control| self.works_under(control)) {
            None
        } else {
            self.foreign_under(first)
        }
    }

    /// The instruction as a program writes it, for a message.
    fn example(&self) -> String {
        let common = [types::I32, types::F32].into_iter().chain(self.controls());
        let control = common.into_iter().find(|&t| self.works_under(t)).unwrap_or(types::INVALID);
        let mut words: Vec<String> = self.codes.iter().take(1).map(|c| format!("«{c}»")).collect();
        if self.names_type {
            words.extend(named(control).map(|nt| nt.spelling().to_string()));
        }
        if self.values == 0 {
            words.push("5".into());
        }
        for i in 0..self.values {
            let fits = self.fits(i, control);
            let typed = self.sets == Some(i) || !self.follows(i);
            let number = i + 2;
            words.push(match fits.first().filter(|_| typed) {
                Some(nt) => format!("{} {number}", nt.spelling()),
                None => number.to_string(),
            });
        }
        format!("{NAME}.{}({})", self.op, words.join(", "))
    }
}

fn number_types() -> impl Iterator<Item = NumType> {
    (NumType::I8 as u8..=NumType::F64 as u8).map(NumType::from_tag)
}

/// The number type Cranelift's type `t` is named as in Logos, the signed one for an integer.
fn named(t: Type) -> Option<NumType> {
    number_types().find(|nt| nt.cranelift_type() == t)
}

/// The instruction `op` over `args`, built from its name by its format alone: the one place that
/// knows what a format holds. `None` for a format with no arm, and for a code `op` does not take.
fn data(
    op: Opcode,
    code: &str,
    constant: i64,
    args: &[Value],
    dfg: &mut DataFlowGraph,
) -> Option<InstructionData> {
    let opcode = op;
    Some(match op.format() {
        InstructionFormat::Unary => InstructionData::Unary { opcode, arg: args[0] },
        InstructionFormat::Binary => InstructionData::Binary { opcode, args: [args[0], args[1]] },
        InstructionFormat::Ternary => {
            InstructionData::Ternary { opcode, args: [args[0], args[1], args[2]] }
        }
        InstructionFormat::IntCompare => {
            let cond: IntCC = code.parse().ok()?;
            InstructionData::IntCompare { opcode, cond, args: [args[0], args[1]] }
        }
        InstructionFormat::FloatCompare => {
            let cond: FloatCC = code.parse().ok()?;
            InstructionData::FloatCompare { opcode, cond, args: [args[0], args[1]] }
        }
        InstructionFormat::UnaryImm => {
            InstructionData::UnaryImm { opcode, imm: Imm64::new(constant) }
        }
        InstructionFormat::UnaryIeee32 => {
            InstructionData::UnaryIeee32 { opcode, imm: Ieee32::with_bits(constant as u32) }
        }
        InstructionFormat::UnaryIeee64 => {
            InstructionData::UnaryIeee64 { opcode, imm: Ieee64::with_bits(constant as u64) }
        }
        InstructionFormat::LoadNoOffset => {
            let flags = dfg.mem_flags.insert(compile::bitcast_flags()).ok()?;
            InstructionData::LoadNoOffset { opcode, flags, arg: args[0] }
        }
        _ => return None,
    })
}

/// One instruction with all that its machine code depends on but its values.
struct Instruction {
    op: Opcode,
    code: String,
    constant: i64,
    control: Type,
}

impl Instruction {
    /// The instruction the nodes of `mint` are, read back from its key as [`construct`] lays it.
    ///
    /// # Safety
    /// `mint` must be an instruction's mint from [`construct`].
    unsafe fn of(mint: DyadPtr) -> Instruction {
        let op = opcode_of(mint::origin(mint));
        let shape = Shape::of(op).expect("`member` names no instruction without a shape");
        let mut key = mint::key_of(mint).expect("an instruction's node is typed by a mint").iter();
        let mut next = || *key.next().expect("the key holds each part the shape names");
        let code = if shape.codes.is_empty() { String::new() } else { text(next()) };
        let named = shape.names_type.then(&mut next);
        let constant =
            if shape.values == 0 { dyad::value(next()).cast::<i64>().read_unaligned() } else { 0 };
        let by = named.or_else(|| shape.sets.map(|i| (0..=i).map(|_| next()).last()).flatten());
        let control = by.map_or(types::INVALID, |t| of_type_node(t).cranelift_type());
        Instruction { op, code, constant, control }
    }

    fn build(&self, b: &mut FunctionBuilder, args: &[Value]) -> Value {
        let data = data(self.op, &self.code, self.constant, args, &mut b.func.dfg)
            .expect("`construct` builds no instruction without a shape");
        let (inst, dfg) = b.ins().build(data, self.control);
        dfg.first_result(inst)
    }

    /// Whether Cranelift's x64 backend panics here instead of saying that it has no machine code:
    /// it turns a float into an integer of 32 or 64 bits, and into no narrower one.
    fn panics_over(&self, operands: &[NumType]) -> bool {
        self.control.is_int() && self.control.bits() < 32 && operands.iter().any(|nt| nt.is_float())
    }
}

/// # Safety
/// `node` must be a text node from the store.
unsafe fn text(node: DyadPtr) -> String {
    String::from_utf8_lossy(string::text(node)).into_owned()
}

/// The instruction `id` is, by the name its key holds.
///
/// # Safety
/// `id` must be an identity [`member`] made.
unsafe fn opcode_of(id: DyadPtr) -> Opcode {
    let key = mint::key_of(id).expect("an instruction is a mint of the backend");
    text(key[0]).parse().expect("`member` keys an instruction by Cranelift's name for it")
}

/// `cr.iadd(a, b)`: a node over the instruction's values, typed by the instruction's mint for all
/// else it is built from. Without a bracket to its right the instruction stands as itself.
fn construct(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    let bracket = p.read_arguments(tape, 1, Some(id))?;
    let Some(bracket) = bracket.filter(|c| c.is_bracket()) else {
        return Ok(Constructed::Decline);
    };
    // SAFETY: `bracket` holds the bracket's node, and `id` an identity `member` made.
    let (args, op) = unsafe { (p.args_of(bracket.node()), opcode_of(id)) };
    let shape = Shape::of(op).expect("`member` names no instruction without a shape");
    let at = bracket.start;
    let node = node(p, tape, at, id, &shape, &args).map_err(|e| match e {
        ParseError::Instruction(_) => p.fail_at(at, e),
        e => e,
    })?;
    tape.remove(1);
    tape.place(node);
    Ok(Constructed::Placed)
}

/// What one value between an instruction's brackets is, by its type.
enum Given {
    /// A plain number, which takes the type of a typed value beside it.
    Plain,
    Number(NumType),
    /// A value of the type named.
    Other(String),
}

/// The node `args`, whose bracket opens at `at`, write for the instruction `id`, each operand
/// checked against what Cranelift says fits there.
fn node(
    p: &mut Parser,
    tape: &mut ParsingTape,
    at: usize,
    id: DyadPtr,
    shape: &Shape,
    args: &[DyadPtr],
) -> Result<DyadPtr, ParseError> {
    let types = p.types();
    let name = format!("{NAME}.{}", shape.op);
    let before = usize::from(!shape.codes.is_empty()) + usize::from(shape.names_type);
    let takes = before + shape.values.max(1);
    if args.len() != takes {
        return Err(refused(format!(
            "`{name}` takes {takes} operand{}, as in `{}`, and is given {}",
            if takes == 1 { "" } else { "s" },
            shape.example(),
            args.len()
        )));
    }
    let (first, values) = args.split_at(before);
    let mut first = first.iter().copied();
    let mut parts = Vec::with_capacity(takes);
    let mut code = String::new();
    if !shape.codes.is_empty() {
        let given = first.next().expect("the code is counted above");
        // SAFETY: `given` is a reduced dyad from the store, a text node where its type is `string`.
        let written = unsafe { (dyad::ty(given) == types.string_).then(|| text(given)) };
        code = written.filter(|c| shape.codes.contains(c)).ok_or_else(|| {
            let codes: Vec<String> = shape.codes.iter().map(|c| format!("«{c}»")).collect();
            refused(format!(
                "the first operand of `{name}` is one of Cranelift's conditions, written as a \
                 text: {}",
                codes.join(", ")
            ))
        })?;
        parts.push(KeyPart::Name(code.clone()));
    }
    let mut named_type = None;
    if shape.names_type {
        let given = first.next().expect("the type is counted above");
        let fits: Vec<NumType> =
            number_types().filter(|nt| shape.works_under(nt.cranelift_type())).collect();
        let why = || refused(format!("`{name}` takes the type it gives first: {}", either(&fits)));
        let t = p.type_operand_now(given, at, why())?;
        let nt = number_types().find(|&nt| types.numtypes[nt as usize] == t);
        let nt = nt.filter(|nt| fits.contains(nt)).ok_or_else(why)?;
        parts.push(KeyPart::Node(types.numtypes[nt as usize]));
        named_type = Some(nt);
    }
    let mut constant = 0;
    if shape.values == 0 {
        let nt = named_type
            .or_else(|| named(shape.result(types::INVALID)))
            .expect("`member` names no instruction without a number type to give");
        let t = types.numtypes[nt as usize];
        // SAFETY: each is a reduced dyad from the store, and `t` a number type.
        let held = unsafe {
            let landed = super::land(p.store(), types, values[0], t)?;
            super::tape::constant_value(types, landed, t)
        };
        let held = held.map_err(|_| {
            refused(format!(
                "the constant of `{name}` stands in the instruction itself, so it is written as a \
                 number, as in `{}`",
                shape.example()
            ))
        })?;
        // Cranelift takes a constant's bits with none set above its type's width.
        constant = (held as u64 & (u64::MAX >> (64 - 8 * nt.bytes()))) as i64;
        parts.push(KeyPart::Word(constant as u64));
    }
    let mut words = Vec::with_capacity(shape.values);
    let mut given = Vec::with_capacity(shape.values);
    for &value in values.iter().take(shape.values) {
        let value = p.read_through_value(tape, 1, value)?;
        // SAFETY: `value` is a reduced dyad from the store.
        given.push(unsafe { given_as(types, value) }?);
        words.push(value);
    }
    let place = |i: usize| before + i + 1;
    let misfit = |i: usize, what: &str, fits: &[NumType]| {
        refused(format!(
            "operand {} of `{name}` has the type `{what}`, and only {} fits there",
            place(i),
            either(fits)
        ))
    };
    let untyped = |i: usize| {
        refused(format!(
            "operand {} of `{name}` is a plain number, and no operand beside it says which type \
             it takes: one needs a type, as in `{}`",
            place(i),
            shape.example()
        ))
    };
    let beside = shape.sets.into_iter().chain((0..shape.values).filter(|&i| shape.follows(i)));
    let beside = beside
        .filter_map(|i| match given[i] {
            Given::Number(nt) => Some((i, nt)),
            _ => None,
        })
        .next();
    let control = match (named_type, beside) {
        (Some(nt), _) => nt.cranelift_type(),
        (None, None) if shape.values == 0 => types::INVALID,
        (None, Some((i, nt))) => {
            let control = nt.cranelift_type();
            if !shape.controls().contains(&control) {
                return Err(misfit(i, nt.spelling(), &shape.fits_ever(i)));
            }
            control
        }
        (None, None) => {
            for (i, given) in given.iter().enumerate() {
                if let Given::Other(what) = given {
                    return Err(misfit(i, what, &shape.fits_ever(i)));
                }
            }
            return Err(untyped(shape.sets.unwrap_or(0)));
        }
    };
    let beside = beside.map(|(_, nt)| nt);
    let mut operands = Vec::with_capacity(shape.values);
    for (i, given) in given.iter().enumerate() {
        let fits = shape.fits(i, control);
        let nt = match given {
            Given::Number(nt) if fits.contains(nt) => *nt,
            Given::Number(nt) => return Err(misfit(i, nt.spelling(), &fits)),
            Given::Other(what) => return Err(misfit(i, what, &fits)),
            Given::Plain => beside.filter(|nt| fits.contains(nt)).ok_or_else(|| untyped(i))?,
        };
        let t = types.numtypes[nt as usize];
        // SAFETY: the value is a reduced dyad from the store, and `t` a number type.
        words[i] = unsafe { super::land(p.store(), types, words[i], t) }?;
        operands.push(nt);
        parts.push(KeyPart::Node(t));
    }
    let result = shape.result(control);
    let follows = shape.controls().into_iter().all(|control| shape.result(control) == control);
    let output = named_type.or(beside).filter(|_| follows).or_else(|| named(result));
    let Some(output) = output else {
        return Err(refused(format!("`{name}` gives `{result}` here, and Logos has no such type")));
    };
    let instruction = Instruction { op: shape.op, code, constant, control };
    // SAFETY: `id` is an identity `member` made, and each node of the key a number type.
    let mint = unsafe { mint_of(p.store(), types, id, &instruction, &parts, &operands, output) };
    let mint = mint.map_err(ParseError::Run)?.ok_or_else(|| {
        refused(format!(
            "Cranelift has no machine code of its own for `{name}` giving `{}` over {} on this \
             processor",
            output.spelling(),
            spelled(&operands).join(", ")
        ))
    })?;
    Ok(p.store().alloc_words(mint, &words))
}

/// What `value` is as an instruction's operand.
///
/// # Safety
/// `value` must be a reduced dyad from the store.
unsafe fn given_as(types: &Core, value: DyadPtr) -> Result<Given, ParseError> {
    if let Operand::Literal = operand_of(types, value) {
        return Ok(Given::Plain);
    }
    let t = read::value_type(types, value)?;
    Ok(if t == types.rational {
        Given::Plain
    } else if t.is_null() {
        Given::Other("?".into())
    } else if super::is_numtype_node(types, t) {
        Given::Number(of_type_node(t))
    } else {
        Given::Other(super::message_type_name(types, t))
    })
}

/// The instruction's mint for `parts`, which holds all its nodes share, its piece of machine code
/// last, compiled the first time; `None` where Cranelift has no machine code for it.
///
/// # Safety
/// `id` must be an identity [`member`] made, and each node of `parts` a number type.
unsafe fn mint_of(
    store: &mut Store,
    types: &Core,
    id: DyadPtr,
    instruction: &Instruction,
    parts: &[KeyPart],
    operands: &[NumType],
    output: NumType,
) -> Result<Option<DyadPtr>, RunError> {
    type_mint::mint_of_parts(store, types, id, parts, |store| {
        if instruction.panics_over(operands) {
            return Ok(None);
        }
        let piece = compile::piece(operands, output, |b, args| instruction.build(b, args))
            .map_err(|e| RunError::CompileFailed(Box::new(crate::report::compile_message(&e))))?;
        let Some(piece) = piece else { return Ok(None) };
        let mut key: Vec<DyadPtr> = Vec::with_capacity(parts.len() + 1);
        for part in parts {
            key.push(match part {
                KeyPart::Node(t) => *t,
                KeyPart::Name(code) => string::build_text(store, types.string_, code.as_bytes()),
                KeyPart::Word(bits) => {
                    store.alloc_blob(types.numtypes[NumType::I64 as usize], &bits.to_ne_bytes())
                }
            });
        }
        key.push(callable::mint(store, types.callable_, piece.entry(), types.conv_container));
        let key = array::build(store, types.array_, &key);
        let output = types.numtypes[output as usize];
        let record = meta::mint_record(store, id, output, types.cranelift.run, key);
        let mint = store.alloc_head(types.type_, record);
        store.install_artifact(mint, piece);
        Ok(Some(mint))
    })
}

fn spelled(of: &[NumType]) -> Vec<String> {
    of.iter().map(|nt| format!("`{}`", nt.spelling())).collect()
}

fn either(of: &[NumType]) -> String {
    let mut names = spelled(of);
    match names.pop() {
        Some(last) if !names.is_empty() => format!("{} or {last}", names.join(", ")),
        last => last.unwrap_or_default(),
    }
}

/// The instruction's own machine code over the values its operands give.
fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is one [`node`] built: its type holds the piece last in its key, live as long
    // as the store, and its words are the values the piece takes.
    unsafe {
        let mint = dyad::ty(node);
        let words = dyad::value(node) as *const DyadPtr;
        let mut args = [0; ROLES.len()];
        let args = &mut args[..meta::node_words_of(mint)];
        for (i, arg) in args.iter_mut().enumerate() {
            *arg = rt.run(*words.add(i))?;
        }
        let piece = *array::items(meta::mint_key_of(mint)).last().expect("the piece stands last");
        rt.call_compiled(callable::entry_of(piece) as *const u8, args)
    }
}

/// The one instruction, over the operands' values.
fn lower(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is one [`node`] built, its words its operands.
    unsafe {
        let mint = dyad::ty(node);
        let words = dyad::value(node) as *const DyadPtr;
        let mut args = Vec::with_capacity(ROLES.len());
        for i in 0..meta::node_words_of(mint) {
            args.push(lw.lower(*words.add(i))?);
        }
        Ok(Instruction::of(mint).build(lw.builder(), &args))
    }
}
