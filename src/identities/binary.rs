// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The infix operators over two operands, `+ - * / %`, `< > <= >= == !=` and `and or xor
//! implies`, and negation, which `-` spells too. Each node is `[mint, lhs, rhs]`, or negation's
//! `[mint, operand]`: the parse converts the operands until they meet, and each operator's chooser
//! makes its mint for their types, holding the output type and what it runs; comptime rationals and
//! two `bool` literals fold at parse instead.

use cranelift_codegen::ir::Value;

use super::numtype::{self, ArithOp, CmpOp, LogicOp, NumType};
use super::read::Read;
use super::{
    bool_mod, group, hole, instruction, is_numtype_node, meta, mint, rational, resolve_binary, Cx,
};
use crate::compile::{CompileError, LowerFn, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::{bool_literal_value, Assoc, ConstructFn, ParseError};
use crate::run::RunError;
use crate::store::Store;
use crate::Core;

#[derive(Clone, Copy)]
pub(super) enum Family {
    Arith(ArithOp),
    Cmp(CmpOp),
    Logic(LogicOp),
}

pub(super) struct BinaryIds {
    pub plus: DyadPtr,
    pub minus: DyadPtr,
    pub negate: DyadPtr,
    pub times: DyadPtr,
    pub div: DyadPtr,
    pub rem: DyadPtr,
    pub lt: DyadPtr,
    pub gt: DyadPtr,
    pub eq: DyadPtr,
    pub le: DyadPtr,
    pub ge: DyadPtr,
    pub ne: DyadPtr,
    pub and_: DyadPtr,
    pub or_: DyadPtr,
}

/// All left-associative but `implies`; the trie longest-matches `<=` over `<` and `==` over `=`.
/// The logic words stand in four steps, `implies` last (›Every identity has a `parse_rank`, and
/// `(` works in two steps‹ [[R259]]).
pub(super) fn register_all(cx: &mut Cx) -> BinaryIds {
    use meta::prec;
    use Assoc::{Left, Right};
    register(cx, "xor", prec::OR, Left, Family::Logic(LogicOp::Xor));
    register(cx, "implies", prec::IMPLIES, Right, Family::Logic(LogicOp::Implies));
    BinaryIds {
        plus: register(cx, "+", prec::ADDITIVE, Left, Family::Arith(ArithOp::Add)),
        minus: register(cx, "-", prec::ADDITIVE, Left, Family::Arith(ArithOp::Sub)),
        negate: register_negate(cx),
        times: register(cx, "*", prec::MULTIPLICATIVE, Left, Family::Arith(ArithOp::Mul)),
        div: register(cx, "/", prec::MULTIPLICATIVE, Left, Family::Arith(ArithOp::Div)),
        rem: register(cx, "%", prec::MULTIPLICATIVE, Left, Family::Arith(ArithOp::Rem)),
        lt: register(cx, "<", prec::COMPARE, Left, Family::Cmp(CmpOp::Lt)),
        gt: register(cx, ">", prec::COMPARE, Left, Family::Cmp(CmpOp::Gt)),
        eq: register(cx, "==", prec::COMPARE, Left, Family::Cmp(CmpOp::Eq)),
        le: register(cx, "<=", prec::COMPARE, Left, Family::Cmp(CmpOp::Le)),
        ge: register(cx, ">=", prec::COMPARE, Left, Family::Cmp(CmpOp::Ge)),
        ne: register(cx, "!=", prec::COMPARE, Left, Family::Cmp(CmpOp::Ne)),
        and_: register(cx, "and", prec::AND, Left, Family::Logic(LogicOp::And)),
        or_: register(cx, "or", prec::OR, Left, Family::Logic(LogicOp::Or)),
    }
}

fn register(cx: &mut Cx, spelling: &str, rank: f64, assoc: Assoc, family: Family) -> DyadPtr {
    let roles = &["lhs", "rhs"];
    let record = meta::operand_record(cx, meta::TUPLE_TAG, rank, assoc, roles, roles);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(spelling, id);
    let (construct, lower, choose) = shims(family);
    cx.metas.insert(id, construct);
    cx.lower.insert(id, lower);
    cx.choosers.insert(id, choose);
    if matches!(family, Family::Logic(_)) {
        // What takes a group takes the value of each member.
        // SAFETY: `id` carries the record built above, whose roles are `roles`.
        unsafe { meta::install_takes_when_taken(id, roles) };
    }
    id
}

/// Negation, a second identity of the spelling `-` beside subtraction, the lexer picking one by
/// what stands left of it, taking the value to its right (›`-` negates where a space stands
/// before it and none after, or no value stands to its left; any other `-` subtracts‹ [[R157]]).
fn register_negate(cx: &mut Cx) -> DyadPtr {
    let roles = &["operand"];
    let record =
        meta::operand_record(cx, meta::TUPLE_TAG, meta::prec::NEGATE, Assoc::Right, roles, roles);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare("-", id);
    cx.metas.insert(id, construct_negate);
    cx.lower.insert(id, lower_negate);
    cx.choosers.insert(id, choose_negate);
    id
}

const ARITH: u8 = 0;
const CMP: u8 = 1;
const LOGIC: u8 = 2;
const AND: u8 = LogicOp::And as u8;
const OR: u8 = LogicOp::Or as u8;
const XOR: u8 = LogicOp::Xor as u8;
const IMPLIES: u8 = LogicOp::Implies as u8;
const ADD: u8 = ArithOp::Add as u8;
const SUB: u8 = ArithOp::Sub as u8;
const MUL: u8 = ArithOp::Mul as u8;
const DIV: u8 = ArithOp::Div as u8;
const REM: u8 = ArithOp::Rem as u8;
const LT: u8 = CmpOp::Lt as u8;
const GT: u8 = CmpOp::Gt as u8;
const LE: u8 = CmpOp::Le as u8;
const GE: u8 = CmpOp::Ge as u8;
const EQ: u8 = CmpOp::Eq as u8;
const NE: u8 = CmpOp::Ne as u8;

/// A table entry is a plain fn pointer, so each (family, op) pair is its own function. The
/// arithmetic operators' instructions translate themselves, but for a narrow number type's.
fn shims(family: Family) -> (ConstructFn, LowerFn, mint::ChooseFn) {
    macro_rules! entry {
        (ARITH, $op:ident) => {
            entry!(ARITH, $op, binary_operands, lower_arith::<$op>)
        };
        (CMP, $op:ident, $operands:ident) => {
            entry!(CMP, $op, $operands, lower_compare::<$op>)
        };
        (LOGIC, $op:ident) => {
            entry!(LOGIC, $op, binary_operands, lower_logic::<$op>)
        };
        ($family:ident, $op:ident, $operands:ident, $lower:expr) => {
            (
                super::infix_construct!(build::<$family, $op>, $operands),
                $lower,
                choose::<$family, $op> as mint::ChooseFn,
            )
        };
    }
    match family {
        Family::Arith(ArithOp::Add) => entry!(ARITH, ADD),
        Family::Arith(ArithOp::Sub) => entry!(ARITH, SUB),
        Family::Arith(ArithOp::Mul) => entry!(ARITH, MUL),
        Family::Arith(ArithOp::Div) => entry!(ARITH, DIV),
        Family::Arith(ArithOp::Rem) => entry!(ARITH, REM),
        Family::Cmp(CmpOp::Lt) => entry!(CMP, LT, binary_operands),
        Family::Cmp(CmpOp::Gt) => entry!(CMP, GT, binary_operands),
        Family::Cmp(CmpOp::Le) => entry!(CMP, LE, binary_operands),
        Family::Cmp(CmpOp::Ge) => entry!(CMP, GE, binary_operands),
        Family::Cmp(CmpOp::Eq) => entry!(CMP, EQ, equality_operands),
        Family::Cmp(CmpOp::Ne) => entry!(CMP, NE, equality_operands),
        Family::Logic(LogicOp::And) => entry!(LOGIC, AND),
        Family::Logic(LogicOp::Or) => entry!(LOGIC, OR),
        Family::Logic(LogicOp::Xor) => entry!(LOGIC, XOR),
        Family::Logic(LogicOp::Implies) => entry!(LOGIC, IMPLIES),
    }
}

fn family_of<const FAMILY: u8, const OP: u8>() -> Family {
    match FAMILY {
        ARITH => Family::Arith(ArithOp::from_tag(OP)),
        CMP => Family::Cmp(CmpOp::from_tag(OP)),
        _ => Family::Logic(LogicOp::from_tag(OP)),
    }
}

fn build<const FAMILY: u8, const OP: u8>(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    // SAFETY: a constructor hands its builder reduced dyads from the store.
    unsafe { build_op(store, types, op, family_of::<FAMILY, OP>(), lhs, rhs) }
}

/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
unsafe fn build_op(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    family: Family,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    match family {
        Family::Arith(a) => {
            if let Some(folded) = rational::fold_arith(store, types, a, lhs, rhs)? {
                return Ok(folded);
            }
            if let Some(node) = pointer_step(store, types, op, a, lhs, rhs)? {
                return Ok(node);
            }
            if rational_operands(types, lhs, rhs)? {
                return node(store, types, op, lhs, rhs);
            }
            let [lhs, rhs] = resolve_binary(store, types, lhs, rhs)?;
            node(store, types, op, lhs, rhs)
        }
        Family::Cmp(c) => {
            if matches!(c, CmpOp::Eq | CmpOp::Ne) {
                if let Some(node) = build_unknown_compare(store, types, op, lhs, rhs)? {
                    return Ok(node);
                }
            }
            if let Some(v) = rational::compare_literals(types, c, lhs, rhs) {
                return Ok(bool_mod::literal_node(store, types.bool_, v));
            }
            if rational_operands(types, lhs, rhs)? {
                return node(store, types, op, lhs, rhs);
            }
            if matches!(c, CmpOp::Eq | CmpOp::Ne) {
                if let Some(node) = build_identity_compare(store, types, op, c, lhs, rhs)? {
                    return Ok(node);
                }
                let (lhs, rhs) = as_bools(store, types, lhs, rhs)?;
                // Two values of one type with a machine form, a `bool` among them, are equal
                // when their bits are.
                let t = super::read::output_type(types, lhs);
                let same = (t == super::read::output_type(types, rhs))
                    .then(|| super::read::place_layout(types, t))
                    .flatten();
                if let Some((Read::Scalar(_), _)) = same {
                    return node(store, types, op, lhs, rhs);
                }
            }
            let [lhs, rhs] = resolve_binary(store, types, lhs, rhs)?;
            node(store, types, op, lhs, rhs)
        }
        Family::Logic(l) => build_logic(store, types, op, l, lhs, rhs),
    }
}

/// Two `bool`s mint, and two literals fold; `and` and `or` over two non-booleans build a group,
/// the node `[lhs, rhs]` typed by the operation itself, which no chooser made (›`and`/`or` on
/// non-booleans build a group; every operator on a group applies to each member‹ [[R37]]).
///
/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
pub(super) unsafe fn build_logic(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    l: LogicOp,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let (lhs, rhs) = as_bools(store, types, lhs, rhs)?;
    let is_bool = |n: DyadPtr| super::read::output_type(types, n) == types.bool_;
    match (is_bool(lhs), is_bool(rhs)) {
        (true, true) => {}
        (false, false) if l.groups() => return Ok(store.alloc_words(op, &[lhs, rhs])),
        _ => return Err(ParseError::NonBoolOperands),
    }
    if let (Some(a), Some(b)) = (bool_literal_value(types, lhs), bool_literal_value(types, rhs)) {
        return Ok(bool_mod::literal_node(store, types.bool_, l.apply(a, b)));
    }
    node(store, types, op, lhs, rhs)
}

/// Two values of `bool` and `bool1`, each landed in `bool`; any other pair as it is.
///
/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
unsafe fn as_bools(
    store: &mut Store,
    types: &Core,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<(DyadPtr, DyadPtr), ParseError> {
    let is_bool = |n: DyadPtr| types.is_bool(super::read::output_type(types, n));
    if !is_bool(lhs) || !is_bool(rhs) {
        return Ok((lhs, rhs));
    }
    let lhs = super::land(store, types, lhs, types.bool_)?;
    Ok((lhs, super::land(store, types, rhs, types.bool_)?))
}

/// `[mint, lhs, rhs]`, the mint `op`'s chooser makes for the types its operands give.
///
/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
unsafe fn node(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    let key = [super::read::output_type(types, lhs), super::read::output_type(types, rhs)];
    mint::node(store, types, op, &key, &[lhs, rhs])
}

/// stand-in for #462
///
/// # Safety
/// `key` must hold type nodes from the store, or null.
unsafe fn choose<const FAMILY: u8, const OP: u8>(
    store: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<mint::Made>, RunError> {
    match family_of::<FAMILY, OP>() {
        Family::Arith(a) => choose_arith(store, types, a, key),
        Family::Cmp(c) => Ok(choose_compare(types, c, key)),
        Family::Logic(l) => {
            let &[a, b] = key else {
                return Ok(None);
            };
            Ok((a == types.bool_ && b == types.bool_)
                .then(|| mint::Made { output_type: types.bool_, op: types.ops.logic_leaf(l) }))
        }
    }
}

/// What `a`'s mint over the field types `key` gives back and runs: a number type over two of it,
/// with no float remainder, since no machine one exists; a run-time rational over two; a pointer
/// stepped by an `i64` count of bytes, giving the plain pointer to the same type (›A pointer
/// steps by whole cells‹); stand-in for #462.
///
/// # Safety
/// `key` must hold type nodes from the store, or null.
unsafe fn choose_arith(
    store: &mut Store,
    types: &Core,
    a: ArithOp,
    key: &[DyadPtr],
) -> Result<Option<mint::Made>, RunError> {
    let &[l, r] = key else {
        return Ok(None);
    };
    let step = numtype::is_pointer_type(l);
    let fits = if step {
        matches!(a, ArithOp::Add | ArithOp::Sub) && r == types.numtypes[NumType::I64 as usize]
    } else {
        l == r
    };
    if !fits {
        return Ok(None);
    }
    let Some(op) = instruction::of(types, r, instruction::arith(a)) else {
        return Ok(None);
    };
    let output_type = if step {
        super::pointer::make_pointer_type(store, types, numtype::gated_pointee_of(l))?
    } else {
        meta::mint_output_of(op)
    };
    Ok(Some(mint::Made { output_type, op }))
}

/// What `c`'s mint over the field types `key` runs, giving a `bool`: a comparison of two values
/// of one number type or of two run-time rationals; and for `==` and `!=`, of a value whose
/// places hold `?` (a map, a `dyad`) and a type, `?` among them, of two types or two `dyad`s by
/// reading, of a type and a one-node piece of tape by the identity that node names
/// (›What `lex` returns: a `parsing_tape` fragment‹ [[R242]]), of two values of one other machine
/// type (a `bool`), of two values read as the address of a node (a text) and of two
/// pointers; stand-in for #462.
///
/// # Safety
/// `key` must hold type nodes from the store, or null.
unsafe fn choose_compare(types: &Core, c: CmpOp, key: &[DyadPtr]) -> Option<mint::Made> {
    let &[l, r] = key else {
        return None;
    };
    let equality = matches!(c, CmpOp::Eq | CmpOp::Ne);
    let addressed = |t: DyadPtr| matches!(super::read::place_kind(types, t), Read::Container(_));
    let of = |t: DyadPtr| instruction::of(types, t, instruction::cmp(c));
    let numbers = if l == r { of(l) } else { None };
    let op = if equality && hole::compared_with_unknown(types, key).is_some() {
        types.ops.unknown_cmp_leaf(matches!(c, CmpOp::Eq))
    } else if let Some(op) = numbers {
        op
    } else if !equality {
        return None;
    } else if l == r && (l == types.type_ || l == types.dyad_) {
        types.ops.type_cmp_leaf(matches!(c, CmpOp::Eq))
    } else if let Some(piece_left) = type_and_piece(types, l, r) {
        types.tape.identity_cmp[usize::from(matches!(c, CmpOp::Eq))][usize::from(piece_left)]
    } else if let (true, Some((Read::Scalar(nt), _))) =
        (l == r, super::read::place_layout(types, l))
    {
        of(types.numtypes[nt as usize])?
    } else if (addressed(l) && addressed(r))
        || (numtype::is_pointer_type(l) && numtype::is_pointer_type(r))
    {
        of(types.numtypes[NumType::I64 as usize])?
    } else {
        return None;
    };
    Some(mint::Made { output_type: types.bool_, op })
}

/// Whether the types `l` and `r` are a type and a piece of tape, with the piece on the left.
fn type_and_piece(types: &Core, l: DyadPtr, r: DyadPtr) -> Option<bool> {
    let piece = types.tape.parsing_tape;
    match [l, r] {
        [t, p] if t == types.type_ && p == piece => Some(false),
        [p, t] if t == types.type_ && p == piece => Some(true),
        _ => None,
    }
}

/// `p + k` and `p - k` on an `@T` step k whole cells: the node is `[p, k * width]` under the
/// operator's mint for `@T` and `i64`, the scaling written into the graph as an `i64` product.
/// `None` when `lhs` is no pointer.
/// DESIGN ›A pointer steps by whole cells‹.
///
/// # Safety
/// `lhs`/`rhs` are reduced dyads from the store.
unsafe fn pointer_step(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    a: ArithOp,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    let super::Operand::Pointer(pointee) = super::operand_of(types, lhs) else {
        return Ok(None);
    };
    if !matches!(a, ArithOp::Add | ArithOp::Sub) {
        return Err(ParseError::UnsupportedOperands);
    }
    let (_, width) =
        super::read::place_layout(types, pointee).ok_or(ParseError::UnsupportedOperands)?;
    let i64_ty = types.numtypes[NumType::I64 as usize];
    let offset = match super::operand_of(types, rhs) {
        super::Operand::Literal => {
            let k = rational::mold_to(types.through(rhs), NumType::I64)
                .ok_or(ParseError::UncomputableLiteral)?;
            let bytes = k.checked_mul(width as i64).ok_or(ParseError::LiteralArithmetic)?;
            store.alloc_blob(i64_ty, &bytes.to_ne_bytes())
        }
        super::Operand::Concrete(t) if !numtype::of_type_node(t).is_float() => {
            // The step's own reading: an index of any integer type counts cells as an `i64`.
            let k = if t == i64_ty {
                rhs
            } else {
                super::convert::build_convert(store, types, rhs, t, i64_ty)
                    .map_err(ParseError::Run)?
            };
            let w = store.alloc_blob(i64_ty, &(width as i64).to_ne_bytes());
            node(store, types, types.times, k, w)?
        }
        _ => return Err(ParseError::UnsupportedOperands),
    };
    node(store, types, op, lhs, offset).map(Some)
}

/// The pointer the steps `p + k` and `p - k` start from, whose block holds every cell they
/// reach; `node` itself when it is no step.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn step_base(types: &Core, node: DyadPtr) -> DyadPtr {
    let node = types.through(node);
    let op = mint::origin(dyad::ty(node));
    if (op == types.plus || op == types.minus)
        && super::numtype::is_pointer_type(super::read::output_type(types, node))
    {
        return step_base(types, *(dyad::value(node) as *const DyadPtr));
    }
    node
}

/// The pointer and the index of the one step `p + k` that `node` is, `k` as written before
/// [`pointer_step`] counts it in bytes; `None` for any other node, `p - k` and a literal `k`
/// among them.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn step_parts(types: &Core, node: DyadPtr) -> Option<(DyadPtr, DyadPtr)> {
    let node = types.through(node);
    let operands = |n: DyadPtr| dyad::value(n) as *const DyadPtr;
    let is_op = |n: DyadPtr, op: DyadPtr| mint::origin(dyad::ty(n)) == op;
    if !is_op(node, types.plus)
        || !super::numtype::is_pointer_type(super::read::output_type(types, node))
    {
        return None;
    }
    let (pointer, bytes) = (*operands(node), *operands(node).add(1));
    if !is_op(bytes, types.times) {
        return None;
    }
    let k = *operands(bytes);
    let k = if is_op(k, types.convert) { *operands(k) } else { k };
    Some((pointer, k))
}

/// When either side is a rational value, the other must be one too or a literal; a
/// concrete number beside a rational is the mismatch. `false` when neither side is one.
///
/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
unsafe fn rational_operands(types: &Core, lhs: DyadPtr, rhs: DyadPtr) -> Result<bool, ParseError> {
    if !rational::is_rational_value(types, lhs) && !rational::is_rational_value(types, rhs) {
        return Ok(false);
    }
    let fits = |n: DyadPtr| {
        rational::is_rational_value(types, n)
            || matches!(super::operand_of(types, n), super::Operand::Literal)
    };
    for side in [lhs, rhs] {
        if !fits(side) {
            return Err(match super::operand_of(types, side) {
                super::Operand::Concrete(_) => ParseError::NumberMayLose,
                _ => ParseError::TypeMismatch,
            });
        }
    }
    Ok(true)
}

/// `x == ?` or `x != ?`, `?` on either side, where `x` is a side [`hole::compared_with_unknown`]
/// finds: a node of `op`'s mint for the two sides' types, which reads `x` as it stands; else
/// `None`.
///
/// # Safety
/// `lhs`/`rhs` must be reduced dyads from the store.
unsafe fn build_unknown_compare(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    let key = [super::read::output_type(types, lhs), super::read::output_type(types, rhs)];
    let unknown = match hole::compared_with_unknown(types, &key) {
        Some(0) => rhs,
        Some(_) => lhs,
        None => return Ok(None),
    };
    if !dyad::is_unknown(types, types.through(unknown)) {
        return Ok(None);
    }
    mint::node(store, types, op, &key, &[lhs, rhs]).map(Some)
}

/// Two identities compare by reading at parse, as two types do at run; two values that read as
/// node addresses, or two pointers, compare those addresses at run. `None` hands the numeric
/// rule the rest.
fn build_identity_compare(
    store: &mut Store,
    types: &Core,
    op: DyadPtr,
    c: CmpOp,
    lhs: DyadPtr,
    rhs: DyadPtr,
) -> Result<Option<DyadPtr>, ParseError> {
    // SAFETY: `lhs`/`rhs` are reduced dyads from the store.
    let (l, r) =
        unsafe { (super::read::read_kind(types, lhs), super::read::read_kind(types, rhs)) };
    if l == Read::Identity && r == Read::Identity {
        // SAFETY: as above.
        let same = unsafe {
            let (l, r) = (types.through(lhs), types.through(rhs));
            let (l, r) = (super::gate::under(l), super::gate::under(r));
            // No name is laid out in a frame while the parse folds two types.
            l == r
                || (dyad::ty(l) == types.type_
                    && dyad::read_the_same(types, l, r, |_| Err(())).unwrap_or(false))
        };
        let truth = if matches!(c, CmpOp::Eq) { same } else { !same };
        return Ok(Some(bool_mod::literal_node(store, types.bool_, truth)));
    }
    // The piece is taken as `insert` takes it, and anything else is left to the numeric rule.
    // SAFETY: as above.
    unsafe {
        let key = [super::read::output_type(types, lhs), super::read::output_type(types, rhs)];
        if let Some(piece_left) = type_and_piece(types, key[0], key[1]) {
            let (piece, ty) = if piece_left { (lhs, rhs) } else { (rhs, lhs) };
            let Some(piece) = super::tape::piece(store, types, piece).map_err(ParseError::Run)?
            else {
                return Ok(None);
            };
            let words = if piece_left { [piece, ty] } else { [ty, piece] };
            return mint::node(store, types, op, &key, &words).map(Some);
        }
    }
    // A tape cell compares as the identity it names, read at run as its `.type` is.
    // SAFETY: as above.
    let mut cell = |n: DyadPtr| unsafe {
        if dyad::ty(types.through(n)) == types.tape.slot {
            super::tape::build_cell_identity(store, types, types.through(n))
        } else {
            n
        }
    };
    let (lhs, rhs) = (cell(lhs), cell(rhs));
    let addressed = |n: DyadPtr, k: Read| {
        matches!(k, Read::Identity | Read::Container(_) | Read::Address | Read::Node)
            // SAFETY: as above.
            || unsafe { super::read::output_type(types, n) == types.type_ }
    };
    // SAFETY: as above.
    let pointer =
        |n: DyadPtr| unsafe { matches!(super::operand_of(types, n), super::Operand::Pointer(_)) };
    if (addressed(lhs, l) && addressed(rhs, r)) || (pointer(lhs) && pointer(rhs)) {
        // SAFETY: as above; a cell's identity read is built over a reduced dyad too.
        return unsafe { node(store, types, op, lhs, rhs) }.map(Some);
    }
    Ok(None)
}

/// The value to its right negated; a literal to the right folded it at discovery.
fn construct_negate(
    p: &mut crate::parse::Parser,
    id: DyadPtr,
    tape: &mut crate::parse::ParsingTape,
) -> Result<crate::parse::Constructed, ParseError> {
    let types = p.types();
    let operand = p.operand_right(tape)?;
    // SAFETY: `operand` is the reduced dyad to the right.
    let node = unsafe { build_negate(p.store(), types, id, operand) }?;
    // SAFETY: `node` was just built over a reduced dyad.
    let node = unsafe { rational::slotted(p, node) };
    tape.place(node);
    Ok(crate::parse::Constructed::Placed)
}

/// `[operand]` under negation's mint for the operand's type, which it gives back; a plain number
/// folds, and over a group each member is negated.
///
/// # Safety
/// `operand` must be a reduced dyad from the store.
unsafe fn build_negate(
    store: &mut Store,
    types: &Core,
    negate: DyadPtr,
    operand: DyadPtr,
) -> Result<DyadPtr, ParseError> {
    if let Some((connective, a, b)) = group::members(types, operand) {
        let a = build_negate(store, types, negate, a)?;
        let b = build_negate(store, types, negate, b)?;
        return group::join(store, types, connective, a, b);
    }
    if rational::is_rational_value(types, operand) {
        return mint::node(store, types, negate, &[types.rational], &[operand]);
    }
    match super::operand_of(types, operand) {
        super::Operand::Literal => {
            Ok(rational::negate(store, types.rational, types.through(operand)))
        }
        super::Operand::Concrete(t) => {
            let operand = super::land(store, types, operand, t)?;
            mint::node(store, types, negate, &[t], &[operand])
        }
        super::Operand::Pointer(_) | super::Operand::NonNumeric => {
            Err(ParseError::UnsupportedOperands)
        }
    }
}

/// What negation's mint over the field type `key` gives back, that type, and runs: the negation
/// of a number type or of a run-time rational; stand-in for #462.
///
/// # Safety
/// `key` must hold type nodes from the store, or null.
unsafe fn choose_negate(
    _: &mut Store,
    types: &Core,
    key: &[DyadPtr],
) -> Result<Option<mint::Made>, RunError> {
    let &[t] = key else {
        return Ok(None);
    };
    let op = if t == types.rational {
        types.ops.rational_neg
    } else if meta::is_narrow_number(t) {
        types.ops.narrow_neg
    } else if is_numtype_node(types, t) {
        types.ops.neg[numtype::of_type_node(t) as usize]
    } else {
        return Ok(None);
    };
    Ok(Some(mint::Made { output_type: t, op }))
}

fn lower_negate(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node of one of negation's mints, `[operand]`.
    unsafe { lw.lower_negate(node) }
}

fn lower_arith<const OP: u8>(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node of one of this operator's mints, `[lhs, rhs]`.
    unsafe { lw.lower_narrow_arith(node, ArithOp::from_tag(OP)) }
}

fn lower_compare<const OP: u8>(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node of one of this operator's mints, `[lhs, rhs]`.
    unsafe { lw.lower_compare(node, CmpOp::from_tag(OP)) }
}

fn lower_logic<const OP: u8>(lw: &mut Lowerer, node: DyadPtr) -> Result<Value, CompileError> {
    // SAFETY: `node` is a node of one of this operator's mints, `[lhs, rhs]`.
    unsafe { lw.lower_logic(node, LogicOp::from_tag(OP)) }
}
