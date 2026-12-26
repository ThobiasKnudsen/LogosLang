// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The concrete machine operations, `add_i32`, `lt_f64`, `store_u8`, …: one
//! spelling-less `callable` leaf per (operation, machine type), minted from one
//! table-driven loop. A built-in operation's mint holds its leaf, `=`'s mint its store leaf,
//! and a node of a type that does not mint its own in its op slot, so run reads it and jumps.

use crate::dyad::{self, DyadPtr};
use crate::run::{RunError, RunFn, Runtime};

use super::assign::{put, take};
use super::callable::{self, Callables};
use super::numtype::{
    apply_arith, apply_compare, apply_negate, number_of, ArithOp, CmpOp, LogicOp, NumType, Number,
};
use super::read::{carry_of, Carry};
use super::{meta, mint, operands, Cx};

/// The parse-time resolver's table; the interpreter never consults it, each shim's type being
/// baked in.
#[derive(Clone, Copy, Debug)]
pub struct OpLeaves {
    /// `[ArithOp][NumType]`; null only for the unmintable float remainders.
    pub(crate) arith: [[DyadPtr; 10]; 5],
    /// `[ArithOp]` over any narrow number type, and the negation of one: the type is read from the
    /// node's.
    pub(crate) narrow_arith: [DyadPtr; 5],
    pub(crate) narrow_neg: DyadPtr,
    /// `[CmpOp][NumType]`.
    pub(crate) cmp: [[DyadPtr; 10]; 6],
    /// Negation, `[NumType]`.
    pub(crate) neg: [DyadPtr; 10],
    /// The leaves over rational values, interpreted only.
    pub(crate) rational_arith: [DyadPtr; 5],
    pub(crate) rational_cmp: [DyadPtr; 6],
    pub(crate) rational_neg: DyadPtr,
    /// `!=` and `==` of two types, which compare by reading.
    pub(crate) type_cmp: [DyadPtr; 2],
    /// `!=` and `==` of a value whose places hold `?` and a type, `?` among them.
    pub(crate) unknown_cmp: [DyadPtr; 2],
    /// `[NumType]`: the `=` of a word at that width.
    pub(crate) store: [DyadPtr; 10],
    /// The `=` of a value that is its bytes.
    pub(crate) store_bytes: DyadPtr,
    /// The `=` of a name's `lex_rank`.
    pub(crate) rank_write: DyadPtr,
    /// `[LogicOp]`, over two `bool`s.
    pub(crate) logic: [DyadPtr; 4],
    pub(crate) convert_: DyadPtr,
    /// The statement natives, one leaf each: control flow branches on graph structure.
    pub(crate) if_: DyadPtr,
    pub(crate) while_: DyadPtr,
    pub(crate) for_: DyadPtr,
    pub(crate) return_: DyadPtr,
    pub(crate) not_: DyadPtr,
    pub(crate) subset_: DyadPtr,
    pub(crate) marks_at_run_: DyadPtr,
    pub(crate) construct_: DyadPtr,
    pub(crate) deref_: DyadPtr,
    pub(crate) addr_: DyadPtr,
    pub(crate) scope_: DyadPtr,
    pub(crate) declare_: DyadPtr,
    pub(crate) compile_: DyadPtr,
    pub(crate) contents_key_: DyadPtr,
    pub(crate) named_: DyadPtr,
    pub(crate) alloc_: DyadPtr,
    /// Every owning pointer's stored destructor.
    pub(crate) teardown_: DyadPtr,
    pub(crate) move_: DyadPtr,
    pub(crate) free_: DyadPtr,
    /// A `free` over a name that holds its value: the teardown its scope's end would run.
    pub(crate) held_free_: DyadPtr,
    /// A `free` over a cell or field holding a node or a record's address: the slot emptied, then
    /// the end of what it held.
    pub(crate) instance_free_: DyadPtr,
    /// A `free` over an owning field: the block the field holds, freed.
    pub(crate) field_free_: DyadPtr,
    /// A `free` over a value no name holds: it runs, then it ends as the line's end would end it.
    pub(crate) value_release_: DyadPtr,
    /// A no-op; a scope's end runs the inner.
    pub(crate) defer_: DyadPtr,
    /// An `=`'s right side over a place that holds: built, then the displaced value freed.
    pub(crate) displace_: DyadPtr,
    /// A call's argument the call holds: it runs the value.
    pub(crate) hold_: DyadPtr,
    /// The copy of a value a place that holds takes.
    pub(crate) copy_: DyadPtr,
    pub(crate) import_: DyadPtr,
}

impl OpLeaves {
    pub(crate) fn arith_leaf(&self, op: ArithOp, nt: NumType) -> DyadPtr {
        self.arith[op as usize][nt as usize]
    }

    pub(crate) fn cmp_leaf(&self, op: CmpOp, nt: NumType) -> DyadPtr {
        self.cmp[op as usize][nt as usize]
    }

    pub(crate) fn logic_leaf(&self, op: LogicOp) -> DyadPtr {
        self.logic[op as usize]
    }

    pub(crate) fn rational_arith_leaf(&self, op: ArithOp) -> DyadPtr {
        self.rational_arith[op as usize]
    }

    pub(crate) fn rational_cmp_leaf(&self, op: CmpOp) -> DyadPtr {
        self.rational_cmp[op as usize]
    }

    /// The leaf of `==` over two types or two nodes, or of `!=`.
    pub(crate) fn type_cmp_leaf(&self, equal: bool) -> DyadPtr {
        self.type_cmp[usize::from(equal)]
    }

    /// Whether `leaf` is `==` over two types or two nodes, `false` for `!=`; `None` for any other
    /// leaf.
    pub(crate) fn type_cmp_of(&self, leaf: DyadPtr) -> Option<bool> {
        if leaf.is_null() {
            return None;
        }
        self.type_cmp.iter().position(|&l| l == leaf).map(|i| i == 1)
    }

    /// The leaf of `==` over a value whose places hold `?` and a type, or of `!=`.
    pub(crate) fn unknown_cmp_leaf(&self, equal: bool) -> DyadPtr {
        self.unknown_cmp[usize::from(equal)]
    }

    /// Whether `leaf` is `==` over a value whose places hold `?` and a type, `false` for `!=`;
    /// `None` for any other leaf.
    pub(crate) fn unknown_cmp_of(&self, leaf: DyadPtr) -> Option<bool> {
        if leaf.is_null() {
            return None;
        }
        self.unknown_cmp.iter().position(|&l| l == leaf).map(|i| i == 1)
    }

    /// Whether `leaf` compares two rational values.
    pub(crate) fn is_rational_cmp(&self, leaf: DyadPtr) -> bool {
        !leaf.is_null() && self.rational_cmp.contains(&leaf)
    }

    /// A step over rational values that gives one, sixteen bytes no node holds, which the
    /// compiler refuses.
    pub(crate) fn gives_rational(&self, leaf: DyadPtr) -> bool {
        leaf == self.rational_neg || self.rational_arith_op_of(leaf).is_some()
    }

    /// The op an arithmetic leaf over rationals stands for; `None` for any other leaf.
    pub(crate) fn rational_arith_op_of(&self, leaf: DyadPtr) -> Option<ArithOp> {
        if leaf.is_null() {
            return None;
        }
        self.rational_arith.iter().position(|&l| l == leaf).map(|i| ArithOp::from_tag(i as u8))
    }

    /// The `=` leaf that writes a whole value of a type moving as `carry`.
    pub(crate) fn put_leaf(&self, carry: Carry) -> DyadPtr {
        match carry {
            Carry::Word(nt) => self.store[nt as usize],
            Carry::Bytes(_) => self.store_bytes,
        }
    }
}

/// The concrete op never reads a type from the node; its type is this instantiation.
fn arith_run<const OP: u8, const NT: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node of a binary operator's mint, its two words its operands.
    unsafe {
        let (lhs, rhs) = operands(node);
        let l = rt.run(lhs)?;
        let r = rt.run(rhs)?;
        Ok(apply_arith(ArithOp::from_tag(OP), NumType::from_tag(NT), l, r))
    }
}

/// What a node of a narrow type's arithmetic gives back, read from the instruction it runs.
///
/// # Safety
/// `node` must be a node of an arithmetic operation's mint over a narrow number type.
pub(crate) unsafe fn narrow_given(node: DyadPtr) -> Number {
    let t = dyad::ty(node);
    number_of(meta::mint_output_of(mint::instruction_of(t).unwrap_or(t)))
}

fn narrow_arith_run<const OP: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `arith_run`, the mint a narrow type's.
    unsafe {
        let number = narrow_given(node);
        let (lhs, rhs) = operands(node);
        let l = rt.run(lhs)?;
        let r = rt.run(rhs)?;
        Ok(number.wrap(apply_arith(ArithOp::from_tag(OP), number.machine, l, r)))
    }
}

fn narrow_neg_run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `neg_run`, the mint a narrow type's.
    unsafe {
        let number = narrow_given(node);
        let v = rt.run(*(dyad::value(node) as *const DyadPtr))?;
        Ok(number.wrap(apply_negate(number.machine, v)))
    }
}

fn cmp_run<const OP: u8, const NT: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `arith_run`.
    unsafe {
        let (lhs, rhs) = operands(node);
        let l = rt.run(lhs)?;
        let r = rt.run(rhs)?;
        Ok(apply_compare(CmpOp::from_tag(OP), NumType::from_tag(NT), l, r))
    }
}

fn logic_run<const OP: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `arith_run`.
    unsafe {
        let (lhs, rhs) = operands(node);
        let l = rt.run(lhs)?;
        let r = rt.run(rhs)?;
        Ok(i64::from(LogicOp::from_tag(OP).apply(l != 0, r != 0)))
    }
}

/// The logic shims, `[LogicOp]`.
const LOGIC_SHIMS: [RunFn; 4] = [logic_run::<0>, logic_run::<1>, logic_run::<2>, logic_run::<3>];

fn type_cmp_run<const EQUAL: bool>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `arith_run`; each side gives a node's address, a type's or one a `dyad` holds.
    unsafe {
        let (lhs, rhs) = operands(node);
        let l = rt.run(lhs)? as usize as DyadPtr;
        let r = rt.run(rhs)? as usize as DyadPtr;
        Ok(i64::from(read_the_same_at_run(rt, l, r)? == EQUAL))
    }
}

/// [`crate::dyad::read_the_same`] where the program runs: a name laid out in a frame is read where
/// the runtime finds its bytes.
///
/// # Errors
/// `NoActivation` for a name of a call frame that is not the innermost call's.
///
/// # Safety
/// As [`crate::dyad::read_the_same`].
pub(crate) unsafe fn read_the_same_at_run(
    rt: &Runtime,
    l: DyadPtr,
    r: DyadPtr,
) -> Result<bool, RunError> {
    crate::dyad::read_the_same(rt.types(), l, r, |p| {
        rt.place_addr(p).map(<*mut u8>::cast_const).ok_or(RunError::NoActivation)
    })
}

/// [`crate::dyad::read_the_same`] for compiled code: `l_at` and `r_at` are where the bytes of the
/// names laid out in a frame that `l` and `r` are lie, as the compiled code found them, or null
/// for a side whose node is known only where it runs, read where the runtime finds its bytes.
///
/// # Safety
/// Called only by compiled code, with its context and `l` and `r` as
/// [`crate::dyad::read_the_same`] takes them.
pub(crate) unsafe extern "C" fn compiled_read_the_same(
    ctx: *mut crate::run::Context,
    l: DyadPtr,
    r: DyadPtr,
    l_at: *const u8,
    r_at: *const u8,
) -> i64 {
    // SAFETY: the caller's contract.
    crate::run::interpret_step(ctx, |rt| unsafe {
        let found = [(super::gate::under(l), l_at), (super::gate::under(r), r_at)];
        let same = crate::dyad::read_the_same(rt.types(), l, r, |p| {
            match found.iter().find(|&&(node, at)| node == p && !at.is_null()) {
                Some(&(_, at)) => Ok(at),
                None => rt.place_addr(p).map(<*mut u8>::cast_const).ok_or(RunError::NoActivation),
            }
        })?;
        Ok(i64::from(same))
    })
}

fn neg_run<const NT: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node of negation's mint, its one word its operand.
    unsafe {
        let v = rt.run(*(crate::dyad::value(node) as *const DyadPtr))?;
        Ok(apply_negate(NumType::from_tag(NT), v))
    }
}

fn store_run<const NT: u8>(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a node of one of `=`'s mints, `[lhs, rhs]`; `lhs` is a
    // typed variable whose storage the builder checked assignable.
    unsafe { put_into(rt, node, Carry::Word(NumType::from_tag(NT))) }
}

/// The `=` of a value that is its bytes: as many as a place of its type takes, copied.
fn store_bytes_run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: as `store_run`; the place's type moves as its bytes.
    unsafe {
        let types = rt.types();
        let carry = carry_of(types, super::read::output_type(types, operands(node).0))
            .ok_or(RunError::NoWholeRead)?;
        put_into(rt, node, carry)
    }
}

/// `[lhs, rhs]`: the right side taken, then put into the place on the left.
///
/// # Safety
/// `node` must be an assignment application over a place with an address whose type moves as
/// `carry`.
unsafe fn put_into(rt: &mut Runtime, node: DyadPtr, carry: Carry) -> Result<i64, RunError> {
    let (lhs, rhs) = operands(node);
    let taken = take(rt, carry, rhs)?;
    let slot = super::pointer::place_addr(rt, lhs)?;
    if slot.is_null() {
        return Err(RunError::Uninitialized);
    }
    put(carry, slot, taken);
    Ok(taken)
}

/// A function item coerces to the `RunFn` pointer in a const array.
macro_rules! shim_row {
    ($f:ident, $o:literal) => {
        [
            $f::<$o, 0>,
            $f::<$o, 1>,
            $f::<$o, 2>,
            $f::<$o, 3>,
            $f::<$o, 4>,
            $f::<$o, 5>,
            $f::<$o, 6>,
            $f::<$o, 7>,
            $f::<$o, 8>,
            $f::<$o, 9>,
        ]
    };
}

/// The arithmetic shims, `[ArithOp][NumType]`.
const ARITH_SHIMS: [[RunFn; 10]; 5] = [
    shim_row!(arith_run, 0),
    shim_row!(arith_run, 1),
    shim_row!(arith_run, 2),
    shim_row!(arith_run, 3),
    shim_row!(arith_run, 4),
];

/// The comparison shims, `[CmpOp][NumType]`.
const CMP_SHIMS: [[RunFn; 10]; 6] = [
    shim_row!(cmp_run, 0),
    shim_row!(cmp_run, 1),
    shim_row!(cmp_run, 2),
    shim_row!(cmp_run, 3),
    shim_row!(cmp_run, 4),
    shim_row!(cmp_run, 5),
];

/// The negation shims, `[NumType]`.
const NEG_SHIMS: [RunFn; 10] = [
    neg_run::<0>,
    neg_run::<1>,
    neg_run::<2>,
    neg_run::<3>,
    neg_run::<4>,
    neg_run::<5>,
    neg_run::<6>,
    neg_run::<7>,
    neg_run::<8>,
    neg_run::<9>,
];

/// The store shims, `[NumType]`.
const STORE_SHIMS: [RunFn; 10] = [
    store_run::<0>,
    store_run::<1>,
    store_run::<2>,
    store_run::<3>,
    store_run::<4>,
    store_run::<5>,
    store_run::<6>,
    store_run::<7>,
    store_run::<8>,
    store_run::<9>,
];

pub(super) fn register(cx: &mut Cx, cs: &Callables) -> OpLeaves {
    let mut arith = [[std::ptr::null_mut(); 10]; 5];
    for (o, row) in ARITH_SHIMS.iter().enumerate() {
        for (n, &shim) in row.iter().enumerate() {
            // Float remainder is rejected at parse; the leaf would be a lie.
            if o == ArithOp::Rem as usize && NumType::from_tag(n as u8).is_float() {
                continue;
            }
            arith[o][n] = callable::mint(cx.store, cs.callable, shim as usize, cs.seed_native);
        }
    }
    let narrow_arith = [
        narrow_arith_run::<0> as RunFn,
        narrow_arith_run::<1>,
        narrow_arith_run::<2>,
        narrow_arith_run::<3>,
        narrow_arith_run::<4>,
    ]
    .map(|run| callable::mint_native(cx.store, cs.callable, run, cs.seed_native));
    let narrow_neg = callable::mint_native(cx.store, cs.callable, narrow_neg_run, cs.seed_native);
    let mut cmp = [[std::ptr::null_mut(); 10]; 6];
    for (o, row) in CMP_SHIMS.iter().enumerate() {
        for (n, &shim) in row.iter().enumerate() {
            cmp[o][n] = callable::mint(cx.store, cs.callable, shim as usize, cs.seed_native);
        }
    }
    let neg =
        NEG_SHIMS.map(|shim| callable::mint(cx.store, cs.callable, shim as usize, cs.seed_native));
    let mut store = [std::ptr::null_mut(); 10];
    for (n, &shim) in STORE_SHIMS.iter().enumerate() {
        store[n] = callable::mint(cx.store, cs.callable, shim as usize, cs.seed_native);
    }
    let mut rational_arith = [std::ptr::null_mut(); 5];
    for (o, &run) in super::rational::ARITH_RUNS.iter().enumerate() {
        rational_arith[o] = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    }
    let mut rational_cmp = [std::ptr::null_mut(); 6];
    for (o, &run) in super::rational::CMP_RUNS.iter().enumerate() {
        rational_cmp[o] = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    }
    let rational_neg =
        callable::mint_native(cx.store, cs.callable, super::rational::NEG_RUN, cs.seed_native);
    let store_bytes = callable::mint_native(cx.store, cs.callable, store_bytes_run, cs.seed_native);
    let rank_write =
        callable::mint_native(cx.store, cs.callable, super::assign::run_rank_write, cs.seed_native);
    let type_cmp = [type_cmp_run::<false> as RunFn, type_cmp_run::<true>]
        .map(|run| callable::mint_native(cx.store, cs.callable, run, cs.seed_native));
    let unknown_cmp =
        [super::hole::unknown_cmp_run::<false> as RunFn, super::hole::unknown_cmp_run::<true>]
            .map(|run| callable::mint_native(cx.store, cs.callable, run, cs.seed_native));
    let logic =
        LOGIC_SHIMS.map(|run| callable::mint_native(cx.store, cs.callable, run, cs.seed_native));
    // The single-native leaves are minted by their own registrations.
    OpLeaves {
        arith,
        narrow_arith,
        narrow_neg,
        cmp,
        neg,
        rational_arith,
        rational_cmp,
        rational_neg,
        type_cmp,
        unknown_cmp,
        store,
        store_bytes,
        rank_write,
        logic,
        convert_: std::ptr::null_mut(),
        if_: std::ptr::null_mut(),
        while_: std::ptr::null_mut(),
        for_: std::ptr::null_mut(),
        return_: std::ptr::null_mut(),
        not_: std::ptr::null_mut(),
        subset_: std::ptr::null_mut(),
        marks_at_run_: std::ptr::null_mut(),
        construct_: std::ptr::null_mut(),
        deref_: std::ptr::null_mut(),
        addr_: std::ptr::null_mut(),
        scope_: std::ptr::null_mut(),
        declare_: std::ptr::null_mut(),
        compile_: std::ptr::null_mut(),
        contents_key_: std::ptr::null_mut(),
        named_: std::ptr::null_mut(),
        alloc_: std::ptr::null_mut(),
        held_free_: std::ptr::null_mut(),
        instance_free_: std::ptr::null_mut(),
        field_free_: std::ptr::null_mut(),
        value_release_: std::ptr::null_mut(),
        teardown_: std::ptr::null_mut(),
        move_: std::ptr::null_mut(),
        free_: std::ptr::null_mut(),
        defer_: std::ptr::null_mut(),
        displace_: std::ptr::null_mut(),
        hold_: std::ptr::null_mut(),
        copy_: std::ptr::null_mut(),
        import_: std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::Core;
    use crate::regex_trie::RegexTrie;
    use crate::store::Store;

    #[test]
    fn every_concrete_op_is_a_seed_native_callable() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");

        let mut seen = std::collections::HashSet::new();
        let all = core
            .ops
            .arith
            .iter()
            .flatten()
            .chain(core.ops.cmp.iter().flatten())
            .chain(core.ops.store.iter())
            .chain(core.ops.neg.iter());
        for (i, &leaf) in all.enumerate() {
            // The two float remainders are the only unminted slots.
            let is_float_rem = i == ArithOp::Rem as usize * 10 + NumType::F32 as usize
                || i == ArithOp::Rem as usize * 10 + NumType::F64 as usize;
            if is_float_rem {
                assert!(leaf.is_null(), "float remainder must not exist");
                continue;
            }
            // SAFETY: every minted leaf is a valid dyad from the store.
            unsafe {
                assert!(callable::is_callable(leaf));
                assert_eq!(callable::convention_of(leaf), core.conv_seed_native);
                assert_ne!(callable::entry_of(leaf), 0);
            }
            assert!(seen.insert(leaf), "leaves are distinct identities");
        }
        assert_eq!(seen.len(), 5 * 10 - 2 + 6 * 10 + 10 + 10);
    }

    /// `20 + 22` over `i32`, a node of `+`'s mint for `i32`.
    fn sum_node(store: &mut Store, core: &Core) -> DyadPtr {
        let lhs = store.alloc_blob(core.i32_, &20i32.to_ne_bytes());
        let rhs = store.alloc_blob(core.i32_, &22i32.to_ne_bytes());
        let key = [core.i32_, core.i32_];
        // SAFETY: `+` carries an operand record of two roles; the key's are type nodes from
        // `store`.
        unsafe { crate::identities::mint::node(store, core, core.plus, &key, &[lhs, rhs]) }
            .expect("`+` has a mint for two `i32`s")
    }

    #[test]
    fn the_mints_operation_dispatches_through_the_graph_alone() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let node = sum_node(&mut store, &core);

        let mut rt = Runtime::new(&core, &mut store);
        // SAFETY: the node and its operands were just built; the mint's leaf is a
        // minted seed-native callable.
        assert_eq!(unsafe { rt.run(node) }.unwrap(), 42);
    }

    #[test]
    fn a_leaf_entry_jumps_and_computes() {
        let mut store = Store::new();
        let mut trie = RegexTrie::new();
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        let node = sum_node(&mut store, &core);
        let leaf = core.ops.arith_leaf(ArithOp::Add, NumType::I32);

        let mut rt = Runtime::new(&core, &mut store);
        // SAFETY: the leaf was minted from a seed-native RunFn shim; the node's
        // operands are valid committed scalars.
        let got = unsafe {
            let entry: RunFn = std::mem::transmute(callable::entry_of(leaf));
            entry(&mut rt, node).unwrap()
        };
        assert_eq!(got, 42);
    }
}
