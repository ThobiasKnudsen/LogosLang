// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `NumType`, the seed's numeric machine type, and the type-switched arithmetic,
//! comparison, cast, read and write helpers the concrete ops' shims share. A numeric
//! type node self-describes its `NumType` by the kind byte of its record, so the tag
//! rides the graph.

use cranelift_codegen::ir::types;

use crate::dyad::DyadPtr;

use super::Cx;
use crate::dyad;

/// `#[repr(u8)]` so the discriminant is the type node's tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NumType {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
}

impl NumType {
    pub(crate) fn from_tag(t: u8) -> NumType {
        use NumType::*;
        match t {
            0 => I8,
            1 => I16,
            2 => I32,
            3 => I64,
            4 => U8,
            5 => U16,
            6 => U32,
            7 => U64,
            8 => F32,
            9 => F64,
            _ => unreachable!("invalid NumType tag {t}"),
        }
    }

    pub(crate) fn spelling(self) -> &'static str {
        use NumType::*;
        match self {
            I8 => "i8",
            I16 => "i16",
            I32 => "i32",
            I64 => "i64",
            U8 => "u8",
            U16 => "u16",
            U32 => "u32",
            U64 => "u64",
            F32 => "f32",
            F64 => "f64",
        }
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self, NumType::F32 | NumType::F64)
    }

    pub(crate) fn is_signed_int(self) -> bool {
        matches!(self, NumType::I8 | NumType::I16 | NumType::I32 | NumType::I64)
    }

    pub(crate) fn bytes(self) -> usize {
        use NumType::*;
        match self {
            I8 | U8 => 1,
            I16 | U16 => 2,
            I32 | U32 | F32 => 4,
            I64 | U64 | F64 => 8,
        }
    }

    pub(crate) fn cranelift_type(self) -> types::Type {
        use NumType::*;
        match self {
            I8 | U8 => types::I8,
            I16 | U16 => types::I16,
            I32 | U32 => types::I32,
            I64 | U64 => types::I64,
            F32 => types::F32,
            F64 => types::F64,
        }
    }
}

/// A number type as its values are read: the machine type that carries a value, and how many of its
/// bits the value fills (›Types narrower than their bytes: `u30` is an unsigned integer of 30 bits,
/// `bool1` a `bool` of one bit, and a field of one takes only its bits‹ [[R416]]). The unused bits
/// are zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Number {
    pub(crate) machine: NumType,
    pub(crate) bits: u32,
}

impl From<NumType> for Number {
    fn from(machine: NumType) -> Number {
        Number { machine, bits: machine.bytes() as u32 * 8 }
    }
}

impl Number {
    /// The unsigned integer of `bits` bits, 1 to 64, in the smallest machine type that holds them.
    fn unsigned(bits: u32) -> Number {
        let machine = match bits {
            0..=8 => NumType::U8,
            9..=16 => NumType::U16,
            17..=32 => NumType::U32,
            _ => NumType::U64,
        };
        Number { machine, bits }
    }

    /// Whether a value leaves bits of its place unused.
    pub(crate) fn is_narrow(self) -> bool {
        self.bits != self.machine.bytes() as u32 * 8
    }

    /// The bits a value of a narrow type may set.
    pub(crate) fn mask(self) -> i64 {
        (u64::MAX >> (u64::BITS - self.bits)) as i64
    }

    /// `v`, a value of the machine type, as the type's own: the lowest bits of it.
    pub(crate) fn wrap(self, v: i64) -> i64 {
        if self.is_narrow() {
            v & self.mask()
        } else {
            v
        }
    }

    /// The binary digits of magnitude the type holds every value of: an integer's value bits, a
    /// float's significand.
    pub(crate) fn digits(self) -> usize {
        match self.machine {
            NumType::F32 => 24,
            NumType::F64 => 53,
            machine => self.bits as usize - usize::from(machine.is_signed_int()),
        }
    }
}

/// The number type at `type_node`, read as [`of_type_node`] reads it.
///
/// # Safety
/// As [`of_type_node`].
pub(crate) unsafe fn number_of(type_node: DyadPtr) -> Number {
    let machine = of_type_node(type_node);
    match super::meta::value_bits_of(super::gate::under(type_node)) {
        0 => machine.into(),
        bits => Number { machine, bits: u32::from(bits) },
    }
}

/// The number of bits `word` names a type by: `u` and a whole number from 1 to 64 with no
/// leading zero.
pub(crate) fn width_named(word: &str) -> Option<u32> {
    let digits = word.strip_prefix('u')?;
    if digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.starts_with('0') {
        return None;
    }
    digits.parse().ok().filter(|bits| (1..=64).contains(bits))
}

/// The unsigned integer of `bits` bits, made with its five instructions, which hand back a value
/// of it; every slot `carrier`, the machine type that carries it, has is its own too.
///
/// # Safety
/// `types` must be the core `store` holds, and `bits` a width no machine type has.
pub(crate) unsafe fn make_unsigned(
    store: &mut crate::store::Store,
    types: &crate::Core,
    bits: u32,
) -> DyadPtr {
    let number = Number::unsigned(bits);
    debug_assert!(number.is_narrow(), "a machine type's width names that type");
    let carrier = types.numtypes[number.machine as usize];
    let record = super::meta::narrow_number_record(store, number.machine as u8, bits as u8);
    let id = store.alloc_head(types.type_, record);
    super::meta::install_constructor(id, super::meta::constructor_of(carrier));
    super::instruction::make_narrow(store, types, id, carrier);
    id
}

pub(crate) fn register_type(cx: &mut Cx, spelling: &str, nt: NumType) -> DyadPtr {
    let record = super::meta::number_record(cx.store, nt as u8);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(spelling, id);
    cx.metas.insert(id, construct);
    id
}

/// Juxtaposition: the value to the right (`Parser::type_operand`) converts into this type as
/// any value lands in it, a value the gate word `lossy` gave losing what this type cannot hold;
/// `?` makes this type's valueless place; a bracket is the written conversion `i32(x)`; a group
/// converts member by member (›`and`/`or` on non-booleans build a group; every operator on a
/// group applies to each member‹ [[R37]]). With no value to the right the type stands as a
/// value, so `f(i32, 3)` passes the type.
fn construct(
    p: &mut crate::parse::Parser,
    id: DyadPtr,
    tape: &mut crate::parse::ParsingTape,
) -> Result<crate::parse::Constructed, crate::parse::ParseError> {
    let types = p.types();
    if !p.finds_right_side(tape) {
        return Ok(crate::parse::Constructed::Decline);
    }
    // A right side it does not take, `i32 -m`, is left to stand after it.
    let Some(operand) = p.type_operand(tape, 1)? else {
        return Ok(crate::parse::Constructed::Decline);
    };
    if p.takes_unknown(tape, &operand, id)? {
        return Ok(crate::parse::Constructed::Placed);
    }
    let node = if operand.is_bracket() {
        // `i32(x)`: the bracket is this type's to read, a conversion, never `(`'s call.
        // SAFETY: a bracket cell holds its node from the store.
        let args = unsafe { p.converted_of(operand.node()) };
        tape.remove(1);
        // SAFETY: `id` is this numeric type's node; `args` are reduced dyads.
        unsafe { p.build_conversion(id, &args, false) }?
    } else {
        let value = p.as_operand(operand)?;
        tape.remove(1);
        // SAFETY: `value` is a reduced dyad from the store; `id` is this numeric type's node.
        unsafe {
            if super::group::members(types, value).is_some() {
                p.build_conversion(id, &[value], false)
            } else {
                match p.checked_conversion(id, value, false)? {
                    Some(checked) => Ok(checked),
                    None => super::land(p.store(), types, value, id),
                }
            }
        }
        .map_err(|e| p.fail_at(operand.start, e))?
    };
    tape.place(node);
    Ok(crate::parse::Constructed::Placed)
}

/// One past every `NumType` discriminant, so a void type node is told apart by its tag alone.
pub(crate) const VOID_TAG: u8 = 10;

/// No lowering: `void` appears only as a `->` return type.
pub(crate) fn register_void(cx: &mut Cx) -> DyadPtr {
    let record = super::meta::record(cx.store, VOID_TAG, super::meta::prec::INERT);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare("void", id);
    id
}

/// # Safety
/// `type_node` must be null or a valid type node from the store.
pub(crate) unsafe fn is_void_type(type_node: DyadPtr) -> bool {
    if type_node.is_null() {
        return false;
    }
    let v = dyad::head(type_node);
    !v.is_null() && super::meta::kind_in(v) == VOID_TAG
}

pub(crate) const STRING_TAG: u8 = 11;

pub(crate) const COMMENT_TAG: u8 = 12;

/// # Safety
/// `type_node` must be null or a valid type node from the store.
pub(crate) unsafe fn is_comment_type(type_node: DyadPtr) -> bool {
    if type_node.is_null() {
        return false;
    }
    let v = dyad::head(type_node);
    !v.is_null() && super::meta::kind_in(v) == COMMENT_TAG
}

/// A pointer type's record carries its pointee as the payload.
pub(crate) const ADDR_TAG: u8 = 13;

/// # Safety
/// `type_node` must be null or a valid type node from the store.
pub(crate) unsafe fn is_pointer_type(type_node: DyadPtr) -> bool {
    if type_node.is_null() {
        return false;
    }
    let v = dyad::head(type_node);
    !v.is_null() && super::meta::kind_in(v) == ADDR_TAG
}

/// The type a pointer type points at, as its bytes are read: under its gates.
///
/// # Safety
/// `type_node` must be a pointer type node (`is_pointer_type`).
pub(crate) unsafe fn pointee_of(type_node: DyadPtr) -> DyadPtr {
    super::gate::under(gated_pointee_of(type_node))
}

/// The type a pointer type points at with its gates, what a write through it is judged by
/// (›A pointer points at a gated type: `&a` of a `mut i32` is `@ mut i32`, and `mut` before a
/// pointer gates the pointer itself‹ [[R382]]).
///
/// # Safety
/// As [`pointee_of`].
pub(crate) unsafe fn gated_pointee_of(type_node: DyadPtr) -> DyadPtr {
    let p = dyad::head(type_node).add(super::meta::PAYLOAD_OFF);
    std::ptr::read_unaligned(p as *const DyadPtr)
}

/// A numeric or pointer type; `void`, text, a record type, and a null type are not scalars.
///
/// # Safety
/// `type_node` must be null or a record-carrying type node from the store.
pub(crate) unsafe fn is_scalar_type(type_node: DyadPtr) -> bool {
    if type_node.is_null() {
        return false;
    }
    let v = dyad::head(type_node);
    if v.is_null() {
        return false;
    }
    let tag = super::meta::kind_in(v);
    tag < VOID_TAG || tag == ADDR_TAG
}

/// Into the `i64` container: sign or zero-extended per signedness, raw bits for floats.
///
/// # Safety
/// `type_node` is a valid type node; `slot` points at a value of that type's width.
pub(crate) unsafe fn read_scalar(type_node: DyadPtr, slot: *const u8) -> i64 {
    read_scalar_nt(of_type_node(type_node), slot)
}

/// # Safety
/// `slot` points at storage of `nt`'s width.
pub(crate) unsafe fn read_scalar_nt(nt: NumType, slot: *const u8) -> i64 {
    use std::ptr::read_unaligned as rd;
    use NumType::*;
    match nt {
        I8 => i64::from(rd(slot as *const i8)),
        I16 => i64::from(rd(slot as *const i16)),
        I32 => i64::from(rd(slot as *const i32)),
        I64 => rd(slot as *const i64),
        U8 => i64::from(rd(slot)),
        U16 => i64::from(rd(slot as *const u16)),
        U32 => i64::from(rd(slot as *const u32)),
        U64 => rd(slot as *const u64) as i64,
        F32 => i64::from(rd(slot as *const u32)),
        F64 => rd(slot as *const u64) as i64,
    }
}

/// # Safety
/// `type_node` is a valid type node; `slot` points at storage of that type's width.
pub(crate) unsafe fn write_scalar(type_node: DyadPtr, slot: *mut u8, bits: i64) {
    write_scalar_nt(of_type_node(type_node), slot, bits)
}

/// The form a concrete store op uses, its type baked at registration.
///
/// # Safety
/// `slot` points at storage of `nt`'s width.
pub(crate) unsafe fn write_scalar_nt(nt: NumType, slot: *mut u8, bits: i64) {
    use std::ptr::write_unaligned as wr;
    use NumType::*;
    match nt {
        I8 => wr(slot as *mut i8, bits as i8),
        I16 => wr(slot as *mut i16, bits as i16),
        I32 => wr(slot as *mut i32, bits as i32),
        I64 => wr(slot as *mut i64, bits),
        U8 => wr(slot, bits as u8),
        U16 => wr(slot as *mut u16, bits as u16),
        U32 => wr(slot as *mut u32, bits as u32),
        U64 => wr(slot as *mut u64, bits as u64),
        F32 => wr(slot as *mut u32, bits as u32),
        F64 => wr(slot as *mut u64, bits as u64),
    }
}

/// A pointer type reads and writes as its 8-byte address (`U64`), which gives every
/// width-driven path pointer behaviour. A relation node reads as the type it marks, as
/// [`super::is_numtype_node`] reads it.
///
/// # Safety
/// `type_node` must be a numeric or pointer type node, or a relation node over one.
pub(crate) unsafe fn of_type_node(type_node: DyadPtr) -> NumType {
    let tag = super::meta::kind_in(dyad::head(super::gate::under(type_node)));
    if tag == ADDR_TAG {
        return NumType::U64;
    }
    NumType::from_tag(tag)
}

/// Integer `Div`/`Rem` are total: a zero divisor yields the type's MAX, the signed
/// MIN/-1 overflow saturates to MAX, and MIN % -1 is 0. Float `Rem` is rejected at
/// parse (Cranelift has no float remainder).
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub(crate) enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl ArithOp {
    /// The concrete-op registration loop's index (a const generic cannot be an enum on stable
    /// Rust).
    pub(crate) fn from_tag(t: u8) -> ArithOp {
        use ArithOp::*;
        match t {
            0 => Add,
            1 => Sub,
            2 => Mul,
            3 => Div,
            4 => Rem,
            _ => unreachable!("invalid ArithOp tag {t}"),
        }
    }
}

/// The result is `bool`, an i32 0/1.
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub(crate) enum CmpOp {
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
}

impl CmpOp {
    pub(crate) fn from_tag(t: u8) -> CmpOp {
        use CmpOp::*;
        match t {
            0 => Lt,
            1 => Gt,
            2 => Le,
            3 => Ge,
            4 => Eq,
            5 => Ne,
            _ => unreachable!("invalid CmpOp tag {t}"),
        }
    }
}

/// The logic words over two `bool`s, both sides run (›`and` and `or` run both sides; `if` is the
/// one identity that skips‹ [[R156]]).
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub(crate) enum LogicOp {
    And,
    Or,
    Xor,
    Implies,
}

impl LogicOp {
    pub(crate) fn from_tag(t: u8) -> LogicOp {
        use LogicOp::*;
        match t {
            0 => And,
            1 => Or,
            2 => Xor,
            3 => Implies,
            _ => unreachable!("invalid LogicOp tag {t}"),
        }
    }

    pub(crate) fn apply(self, a: bool, b: bool) -> bool {
        match self {
            LogicOp::And => a && b,
            LogicOp::Or => a || b,
            LogicOp::Xor => a != b,
            LogicOp::Implies => !a || b,
        }
    }

    /// Over two non-booleans, `and` and `or` build a group (›`and`/`or` on non-booleans build a
    /// group; every operator on a group applies to each member‹ [[R37]]).
    pub(crate) fn groups(self) -> bool {
        matches!(self, LogicOp::And | LogicOp::Or)
    }
}

/// Wrapping semantics, matching the JIT.
pub(crate) fn apply_arith(op: ArithOp, logos: NumType, l: i64, r: i64) -> i64 {
    macro_rules! int {
        ($t:ty) => {{
            let (a, b) = (l as $t, r as $t);
            let v = match op {
                ArithOp::Add => a.wrapping_add(b),
                ArithOp::Sub => a.wrapping_sub(b),
                ArithOp::Mul => a.wrapping_mul(b),
                ArithOp::Div => match a.checked_div(b) {
                    Some(v) => v,
                    None if b == 0 && i128::from(a) < 0 => <$t>::MIN,
                    None => <$t>::MAX,
                },
                ArithOp::Rem => {
                    if b == 0 {
                        <$t>::MAX
                    } else {
                        a.checked_rem(b).unwrap_or(0)
                    }
                }
            };
            v as i64
        }};
    }
    macro_rules! float {
        ($t:ty, $from:path, $bits:ty) => {{
            let (a, b): ($t, $t) = ($from(l as $bits), $from(r as $bits));
            let v = match op {
                ArithOp::Add => a + b,
                ArithOp::Sub => a - b,
                ArithOp::Mul => a * b,
                ArithOp::Div => a / b,
                ArithOp::Rem => unreachable!("float % is rejected at parse"),
            };
            v.to_bits() as i64
        }};
    }
    use NumType::*;
    match logos {
        I8 => int!(i8),
        I16 => int!(i16),
        I32 => int!(i32),
        I64 => int!(i64),
        U8 => int!(u8),
        U16 => int!(u16),
        U32 => int!(u32),
        U64 => int!(u64),
        F32 => float!(f32, f32::from_bits, u32),
        F64 => float!(f64, f64::from_bits, u64),
    }
}

/// Negation, matching the JIT's `ineg` and `fneg`: an integer wraps as `0 - v` does, and a float
/// flips its sign, so the negation of `0.0` is `-0.0`.
pub(crate) fn apply_negate(logos: NumType, v: i64) -> i64 {
    match logos {
        NumType::F32 => (-f32::from_bits(v as u32)).to_bits() as i64,
        NumType::F64 => (-f64::from_bits(v as u64)).to_bits() as i64,
        _ => apply_arith(ArithOp::Sub, logos, 0, v),
    }
}

/// `None` where the sum does not fit: a `for` counter's step ends the loop there instead
/// of wrapping. A float sum always fits.
pub(crate) fn checked_add(number: Number, l: i64, r: i64) -> Option<i64> {
    let logos = number.machine;
    macro_rules! int {
        ($t:ty) => {
            (l as $t).checked_add(r as $t).map(|v| v as i64)
        };
    }
    use NumType::*;
    let sum = match logos {
        I8 => int!(i8),
        I16 => int!(i16),
        I32 => int!(i32),
        I64 => int!(i64),
        U8 => int!(u8),
        U16 => int!(u16),
        U32 => int!(u32),
        U64 => int!(u64),
        F32 | F64 => Some(apply_arith(ArithOp::Add, logos, l, r)),
    };
    sum.filter(|&v| number.wrap(v) == v)
}

pub(crate) fn apply_compare(op: CmpOp, logos: NumType, l: i64, r: i64) -> i64 {
    macro_rules! cmp {
        ($a:expr, $b:expr) => {{
            let (a, b) = ($a, $b);
            let v = match op {
                CmpOp::Lt => a < b,
                CmpOp::Gt => a > b,
                CmpOp::Le => a <= b,
                CmpOp::Ge => a >= b,
                CmpOp::Eq => a == b,
                CmpOp::Ne => a != b,
            };
            i64::from(v as i32)
        }};
    }
    use NumType::*;
    match logos {
        I8 => cmp!(l as i8, r as i8),
        I16 => cmp!(l as i16, r as i16),
        I32 => cmp!(l as i32, r as i32),
        I64 => cmp!(l, r),
        U8 => cmp!(l as u8, r as u8),
        U16 => cmp!(l as u16, r as u16),
        U32 => cmp!(l as u32, r as u32),
        U64 => cmp!(l as u64, r as u64),
        F32 => cmp!(f32::from_bits(l as u32), f32::from_bits(r as u32)),
        F64 => cmp!(f64::from_bits(l as u64), f64::from_bits(r as u64)),
    }
}

/// What a conversion gives: an integer wraps to an integer type's width and rounds to the
/// nearest value of a float type; a float rounds to the nearest value of a float type, infinity
/// past its largest, and keeps its whole part in an integer type, wrapped. `None` for NaN or an
/// infinity into an integer type, which have no whole part. The compiler's `emit_cast` must stay
/// bit-for-bit identical: the interpreter is the compiler's oracle.
pub(crate) fn apply_cast(from: NumType, to: impl Into<Number>, v: i64) -> Option<i64> {
    let to = to.into();
    machine_cast(from, to.machine, v).map(|v| to.wrap(v))
}

fn machine_cast(from: NumType, to: NumType, v: i64) -> Option<i64> {
    use NumType::*;
    if from.is_float() {
        let f = match from {
            F32 => f64::from(f32::from_bits(v as u32)),
            F64 => f64::from_bits(v as u64),
            _ => unreachable!("from is a float here"),
        };
        return encode_from_f64(to, f);
    }
    // Every integer width fits an i128 exactly.
    let i: i128 = match from {
        I8 => i128::from(v as i8),
        I16 => i128::from(v as i16),
        I32 => i128::from(v as i32),
        I64 => i128::from(v),
        U8 => i128::from(v as u8),
        U16 => i128::from(v as u16),
        U32 => i128::from(v as u32),
        U64 => i128::from(v as u64),
        _ => unreachable!("from is an int here"),
    };
    Some(encode_from_i128(to, i))
}

pub(crate) fn encode_from_i128(to: NumType, i: i128) -> i64 {
    use NumType::*;
    match to {
        I8 => i64::from(i as i8),
        I16 => i64::from(i as i16),
        I32 => i64::from(i as i32),
        I64 => i as i64,
        U8 => i64::from(i as u8),
        U16 => i64::from(i as u16),
        U32 => i64::from(i as u32),
        U64 => (i as u64) as i64,
        F32 => i64::from((i as f32).to_bits()),
        F64 => (i as f64).to_bits() as i64,
    }
}

const TWO_TO_64: f64 = 18_446_744_073_709_551_616.0;

fn encode_from_f64(to: NumType, f: f64) -> Option<i64> {
    match to {
        NumType::F32 => Some(i64::from((f as f32).to_bits())),
        NumType::F64 => Some(f.to_bits() as i64),
        _ if !f.is_finite() => None,
        _ => {
            // `%` on floats is exact, so the whole part wraps modulo 2^64 with nothing rounded.
            let m = (f.trunc().abs() % TWO_TO_64) as u64;
            let w = if f < 0.0 { m.wrapping_neg() } else { m };
            Some(encode_from_i128(to, i128::from(w as i64)))
        }
    }
}
