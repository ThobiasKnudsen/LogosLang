// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `compile`: lower a dyad tree to native code with Cranelift, `run`'s
//! sibling: one IR node per graph node, finalized to a callable `bcode`.
//! The interpreter is the oracle; compiled and interpreted results must agree.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    types, AbiParam, Block, Endianness, InstBuilder, MemFlagsData, StackSlot, StackSlotData,
    StackSlotKind, Value,
};
use cranelift_codegen::isa::TargetFrontendConfig;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};

use crate::binding::{Denoted, Frame, Storage};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::identities::cranelift::{guarded, translate};
use crate::identities::numtype::{is_void_type, of_type_node, CmpOp, LogicOp, NumType};
use crate::identities::read::{denoted_kind, Dispatch, Path, Read};
use crate::identities::start::Starts;
use crate::identities::{by_copy, mint, operand_of, operands, Operand};
use crate::parse::{
    fn_frame_size, EFFECT_ENDS, EFFECT_UNSEEN, FN_BCODE, FN_BODY, FN_OUTPUT, FN_RECEIVER,
};
use crate::run::{RunError, Runtime};
use crate::Core;

/// Emit the IR for a node and return the SSA value it computes, recursing on
/// operands via [`Lowerer::lower`].
pub type LowerFn = fn(&mut Lowerer, DyadPtr) -> Result<Value, CompileError>;

/// What the analysis pass records about a function's frame places. An offset
/// promotes to a register variable only when no use of any of its bytes is
/// anything but a scalar read or write of one type at that offset; a
/// materialized address pins it to memory.
#[derive(Default)]
pub(crate) struct PlaceStats {
    /// Each offset read or written as a scalar, with the Cranelift type it was used at.
    uses: HashSet<(usize, types::Type)>,
    /// Byte ranges `(offset, len)` whose address escaped; anything overlapping stays in memory.
    dirty: Vec<(usize, usize)>,
    /// A frame address of unknown extent escaped: promote nothing.
    kill: bool,
    /// The most values each line was given to end, by its node.
    held: HashMap<DyadPtr, usize>,
}

impl PlaceStats {
    fn record_use(&mut self, off: usize, ct: types::Type) {
        self.uses.insert((off, ct));
    }

    /// The uses whose bytes no other use and no escaped address shares, by their offsets.
    fn promotable(&self) -> Vec<(usize, types::Type)> {
        if self.kill {
            return Vec::new();
        }
        let used = self.uses.iter().map(|&(off, ct)| (off, ct.bytes() as usize, Some(ct)));
        let dirty = self.dirty.iter().filter(|(_, len)| *len > 0);
        let mut ranges: Vec<(usize, usize, Option<types::Type>)> =
            used.chain(dirty.map(|&(off, len)| (off, len, None))).collect();
        ranges.sort_unstable_by_key(|&(off, ..)| off);
        let mut out = Vec::new();
        // The end of the bytes the ranges before this one take.
        let mut taken = 0;
        for (i, &(off, len, ct)) in ranges.iter().enumerate() {
            let end = off + len;
            let alone = taken <= off && ranges.get(i + 1).is_none_or(|&(next, ..)| end <= next);
            taken = taken.max(end);
            out.extend(ct.filter(|_| alone).map(|ct| (off, ct)));
        }
        out
    }
}

/// Lowering rules keyed by operation identity.
pub type LowerTable = HashMap<DyadPtr, LowerFn>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    /// No lowering rule for this node's operation.
    NotLowerable(DyadPtr),
    /// A line parsed only when it runs, since a type its parse needs is known only then.
    ParsedAtRun,
    /// A null storage address; refused rather than baking a load from address 0.
    Uninitialized,
    /// A frame place compiled outside any call.
    NoActivation,
    /// A pointer whose pointee is neither scalar nor pointer.
    NotDerefable,
    /// A construction of a type with no field layout.
    NoLayout(DyadPtr),
    /// A sequence with no expression array, or no expression to yield.
    EmptyScope,
    /// A builder's invariant found broken: a seed bug, named.
    Internal(&'static str),
    /// A call's argument count differs from the callee's parameter count.
    ArityMismatch,
    /// Cranelift rejected the setup, function, or finalization.
    Cranelift(String),
    /// A body nested deeper than the compiling thread's stack holds.
    TooDeep,
    /// A body that may reach a `?` written in place of code; where that `?` is written.
    Unwritten(Box<String>),
    /// How a type's translation ended, or what Cranelift refused of what it wrote.
    Run(Box<RunError>),
}

/// One thing being lowered that ends values when a `return` or a fault leaves through it, read
/// from the list its run frees by as the interpreter unwinds it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Unwind<'a> {
    /// The scope `id` of [`Lowerer::scopes`] at its line `line`.
    Scope { id: usize, line: usize },
    /// An `if` arm's or condition's ends.
    Ends(&'a [DyadPtr]),
    /// An argument a call holds, passed as `this`; `first` marks the call's first, from which
    /// its arguments end as one.
    Held { arg: DyadPtr, this: Value, first: bool },
    /// A new record of `t`, whose first `made` fields are written.
    Making { record: Value, t: DyadPtr, made: usize },
    /// A node [`Lowerer::while_running`] lists inside `outer`.
    Listed { outer: Value },
    /// A line, holding the values it made that nothing took, from `last` of [`Lowerer::made`]
    /// down, which its end frees in that order (›A value's teardown runs where its life ends;
    /// the ending identity reads the type's `free` slot‹ [[R57]]).
    Line { last: Option<usize> },
}

/// What a `return` or a fault lowered now leaves through, outermost first. Each state of it is
/// numbered once, by the number of what lies outside its innermost entry and that entry, so a
/// step that can fault finds its exit without reading all that is open (›Reading a program
/// takes time in step with its size; no walk runs once per path‹ [[R170]]).
#[derive(Default)]
struct Open<'a> {
    entries: Vec<Unwind<'a>>,
    /// The number of `entries[..=j]`, for each `j` below its length.
    states: Vec<usize>,
    /// Each state's number by the number of what lies outside its innermost entry and that
    /// entry; 0 is nothing open.
    numbers: HashMap<(usize, Unwind<'a>), usize>,
}

#[cfg(test)]
thread_local! {
    /// How many open entries finding a fault exit read on this thread.
    pub(crate) static EXIT_ENTRIES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The most entries open where a fault exit was found on this thread.
    pub(crate) static MOST_OPEN_AT_EXIT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many instructions the bodies compiled on this thread hold.
    pub(crate) static INSTS_COMPILED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A scope lowered, by its [`Unwind::Scope`] id: its exit items, and what a fault leaving it
/// reads, which its pads and relays are filled from once its lines are lowered.
struct ScopeExits<'a> {
    items: &'a [DyadPtr],
    /// Where its entry stands in [`Lowerer::unwind`] while it is open.
    at: usize,
    /// Each item a fault may run, by its index in `items`.
    faulting: Vec<Option<AtFault>>,
    /// The items whose value a relay may read before their variable, by their first faulting
    /// line, last first.
    unsettled: Vec<(usize, usize)>,
    /// The places its items kept in registers took over in [`Lowerer::owners`], with who held
    /// them before.
    owned: Vec<(usize, Option<(usize, usize)>)>,
    /// Each line a fault leaves the scope at, with the block that fault enters, its pad.
    pads: Vec<(usize, Block)>,
}

/// An exit item as a fault leaving its scope runs it: at the scope's lines `lo..=hi`.
struct AtFault {
    lo: usize,
    hi: usize,
    /// The lowest `lo` of it and every item after it, which a fault runs before it.
    reach: usize,
    /// For a name kept in a register: its variable and frame offset.
    var: Option<(Variable, usize)>,
    /// Its variable's value once the line after `lo` started.
    settled: Option<Value>,
    /// The scope's lines that wrote its variable while a fault could still leave the scope.
    writes: Vec<usize>,
}

/// What a relay hands an item kept in a register for its teardown, in place of its variable,
/// which Cranelift would carry down every relay from every pad.
enum Settled {
    /// The value its variable held once the line after its first faulting line started.
    At(Value),
    /// That value, unless its last faulting line `line` wrote it and faulted: the value that
    /// line's pad stored at `off`.
    Unless { value: Value, line: usize, off: usize },
}

impl AtFault {
    /// What a relay hands it, `None` where its variable must be read: a line a fault reaching
    /// its relay left at may have written it before that line. `lines` are the pads' lines, in
    /// order.
    fn settled(&self, lines: &[usize]) -> Option<Settled> {
        let ((_, off), value) = (self.var?, self.settled?);
        let below = lines.partition_point(|&l| l <= self.hi);
        let top = lines[..below].last().copied().filter(|&l| l > self.lo)?;
        if self.writes.iter().any(|&w| self.lo < w && w < top) {
            return None;
        }
        if self.writes.contains(&top) {
            return Some(Settled::Unless { value, line: top, off });
        }
        Some(Settled::At(value))
    }
}

/// What was open from `at` on, with its states' numbers, for [`Open::restore`].
struct Kept<'a> {
    at: usize,
    entries: Vec<Unwind<'a>>,
    states: Vec<usize>,
}

impl<'a> std::ops::Deref for Open<'a> {
    type Target = [Unwind<'a>];
    fn deref(&self) -> &[Unwind<'a>] {
        &self.entries
    }
}

impl<'a> Open<'a> {
    fn push(&mut self, entry: Unwind<'a>) {
        self.entries.push(entry);
    }

    fn truncate(&mut self, len: usize) {
        self.entries.truncate(len);
        self.states.truncate(len);
    }

    fn split_off(&mut self, at: usize) -> Vec<Unwind<'a>> {
        self.states.truncate(at);
        self.entries.split_off(at)
    }

    fn set(&mut self, at: usize, entry: Unwind<'a>) {
        if entry != self.entries[at] {
            self.states.truncate(at);
        }
        self.entries[at] = entry;
    }

    /// The number of what is open.
    fn state(&mut self) -> usize {
        for at in self.states.len()..self.entries.len() {
            #[cfg(test)]
            EXIT_ENTRIES_READ.with(|n| n.set(n.get() + 1));
            let outside = at.checked_sub(1).map_or(0, |o| self.states[o]);
            let next = self.numbers.len() + 1;
            let key = (outside, self.entries[at]);
            self.states.push(*self.numbers.entry(key).or_insert(next));
        }
        self.states.last().copied().unwrap_or(0)
    }

    fn keep(&self, at: usize) -> Kept<'a> {
        let states = self.states.get(at..).unwrap_or_default().to_vec();
        Kept { at, entries: self.entries[at..].to_vec(), states }
    }

    /// What was open from `kept.at` on is open again, as it was when kept. What lies below
    /// `kept.at` must be as it was when kept, since the kept numbers count it.
    fn restore(&mut self, kept: Kept<'a>) {
        self.truncate(kept.at);
        self.entries.extend(kept.entries);
        if self.states.len() == kept.at {
            self.states.extend(kept.states);
        }
    }
}

/// The lowering context: a Cranelift function under construction, the rule
/// table, and the host pointer type. Rules use the typed helpers below; the builder itself is
/// for what a type's translation writes.
pub struct Lowerer<'a, 'f> {
    builder: &'a mut FunctionBuilder<'f>,
    lower: &'a LowerTable,
    /// What runs the translations; while one runs, the runtime it was handed.
    rt: *mut Runtime<'static>,
    /// Why a part that a running translation asked for was refused, told once it has ended.
    failed: Option<CompileError>,
    /// Which words of a node each translation asked for so far takes, in order.
    taken: HashMap<translate::Entry, Rc<[usize]>>,
    ptr_ty: types::Type,
    /// Plain flags: storage is only byte-aligned, so no alignment is assumed.
    flags: MemFlagsData,
    /// So a call can reference the function being defined, or a compiled callee's code.
    module: &'a mut dyn Module,
    /// So a self-call becomes a direct `call` the JIT patches to this function.
    func_id: FuncId,
    types: &'a Core,
    /// The function being compiled (null for a bare expression), so a call to
    /// it is recognized as recursion.
    self_fn: DyadPtr,
    /// This call's activation record: the parameters spilled on entry, then the
    /// frame-relative locals, at their parse-assigned offsets. `None` for an
    /// empty frame. The machine stack gives each activation its own copy.
    frame_slot: Option<StackSlot>,
    /// The analysis pass's stats; `None` on the real pass.
    collect: Option<&'a mut PlaceStats>,
    /// Offset → register variable and type; a promoted place never touches its
    /// frame memory. Empty on the analysis pass.
    promoted: &'a HashMap<usize, (Variable, types::Type)>,
    /// The declared result, `None` for `-> void`: what a `return` widens.
    ret: Option<NumType>,
    /// A record result's slot address, from the argument block, and its width.
    ret_dest: Option<(Value, usize)>,
    /// The run's context, this call's first argument, handed on to every call.
    ctx: Value,
    /// The run's fault count as this code last read it, at entry or at the fault it is leaving.
    faults_seen: Value,
    /// Where what this code lists stands in the context's list of those running, the outermost
    /// first, each made the first time it is needed: inside the nodes [`Self::while_running`]
    /// lists stands one call at most, listed once its arguments are taken.
    running_slots: Vec<StackSlot>,
    /// How many nodes [`Self::while_running`] lists around the code lowered now.
    listed: usize,
    unwind: Open<'a>,
    /// The fault exit made for each state of what is open, by its number.
    exits: HashMap<usize, Block>,
    /// Each scope lowered so far, by its [`Unwind::Scope`] id.
    scopes: Vec<ScopeExits<'a>>,
    /// Each frame place kept in a register that an open scope holds, by its offset: the
    /// scope's id and the place's index among its exit items.
    owners: HashMap<usize, (usize, usize)>,
    /// The nodes whose values the line being lowered holds to its end, one list per scope or
    /// `defer` line being lowered, innermost last.
    plans: Vec<Vec<DyadPtr>>,
    /// How many values each line holds at most, as the analysis pass counted them; empty there.
    held: &'a HashMap<DyadPtr, usize>,
    /// The lines being lowered, innermost last.
    lines: Vec<OpenLine>,
    /// Each value a line was given to end.
    made: Vec<Made>,
    /// Where a value given now goes, innermost last: each scope, `if` or loop lowered as a value.
    targets: Vec<Target>,
    /// What the path to a receiver being found ran before the other arguments, each by its node,
    /// which takes it instead of being lowered again.
    ahead: Vec<(DyadPtr, Ran)>,
}

/// What a node of a path gave when it was lowered ahead of the path's place
/// ([`crate::identities::read::path_of`]).
#[derive(Clone, Copy)]
pub(crate) enum Ran {
    Value(Value),
    /// The argument block of a finder's call, its receiver not found yet.
    Arguments(StackSlot),
}

/// A line being lowered, whose entry stands at `at` in [`Lowerer::unwind`], with a variable for
/// each value it may hold, 0 from its start until the value is made, so its end reads 0 where a
/// branch that makes one did not run. `used` of them hold one.
struct OpenLine {
    at: usize,
    vars: Vec<Variable>,
    used: usize,
}

/// One run of `node` whose value a line ends: the variable that holds it, and the value the same
/// line held before it, in [`Lowerer::made`].
#[derive(Clone, Copy)]
struct Made {
    node: DyadPtr,
    var: Variable,
    below: Option<usize>,
}

/// A scope, `if` or loop lowered as a value, which the values its lines, arms or body give pass
/// out to: `done` takes the value, `at` is how much of the unwind stack lies outside it.
#[derive(Clone, Copy)]
struct Target {
    at: usize,
    done: Block,
    ty: Option<types::Type>,
}

impl<'a, 'f> Lowerer<'a, 'f> {
    /// Dispatch to the node's lowering rule, asking the reading rule the same
    /// question `run` asks, in the same order.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub unsafe fn lower(&mut self, node: DyadPtr) -> Result<Value, CompileError> {
        if crate::stack::exhausted(crate::stack::limit()) {
            return Err(CompileError::TooDeep);
        }
        let at = self.types.denoted(node);
        if let Some(value) = self.ran_value(at.node) {
            return Ok(value);
        }
        let value = self.lower_node(at)?;
        let maker = crate::binding::maker(self.types, node);
        if self.plan_holds(maker) {
            self.hold_to_line_end(maker, value)?;
        }
        Ok(value)
    }

    /// Whether the line being lowered holds the value `node` gives to its end, which ends it.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub(crate) unsafe fn planned(&self, node: DyadPtr) -> bool {
        self.plan_holds(crate::binding::maker(self.types, node))
    }

    /// [`Self::planned`] of the node that makes the value.
    fn plan_holds(&self, node: DyadPtr) -> bool {
        self.plans.last().is_some_and(|plan| plan.contains(&node))
    }

    /// Lowers with `plan` as what the line being lowered holds to its end.
    pub(crate) fn with_plan<T>(
        &mut self,
        plan: Vec<DyadPtr>,
        lower: impl FnOnce(&mut Self) -> Result<T, CompileError>,
    ) -> Result<T, CompileError> {
        self.plans.push(plan);
        let lowered = lower(self);
        self.plans.pop();
        lowered
    }

    /// The value `node` gave last in a line being lowered, the innermost that holds one: read
    /// again there without lowering twice. `None` where no line holds one.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub(crate) unsafe fn kept_value(&mut self, node: DyadPtr) -> Option<Value> {
        let node = crate::binding::maker(self.types, node);
        let mut lines = self.unwind.iter().rev().filter_map(|u| match *u {
            Unwind::Line { last } => Some(last),
            _ => None,
        });
        let held = lines.find_map(|last| {
            std::iter::successors(last, |&k| self.made[k].below)
                .map(|k| self.made[k])
                .find(|made| made.node == node)
        })?;
        Some(self.builder.use_var(held.var))
    }

    /// The value planned `node` gave in this run of it, `value`, joins the innermost line's,
    /// which its end frees.
    fn hold_to_line_end(&mut self, node: DyadPtr, value: Value) -> Result<(), CompileError> {
        if self.builder.func.dfg.value_type(value) != types::I64 {
            return Err(CompileError::NotLowerable(node));
        }
        let Some((at, last)) = self.innermost_line() else {
            return Err(CompileError::Internal("a planned value is made outside every line"));
        };
        let Some(line) = self.lines.iter_mut().rev().find(|line| line.at == at) else {
            return Err(CompileError::Internal("an open line has no variables"));
        };
        if self.collect.is_some() {
            line.vars.push(self.builder.declare_var(types::I64));
        }
        let Some(&var) = line.vars.get(line.used) else {
            return Err(CompileError::Internal("a line holds more values than were counted"));
        };
        line.used += 1;
        self.builder.def_var(var, value);
        self.link_made(at, last, node, var);
        Ok(())
    }

    /// The value `node` gave, held in `var`, is the last the line at `at` holds, after `below`.
    fn link_made(&mut self, at: usize, below: Option<usize>, node: DyadPtr, var: Variable) {
        self.made.push(Made { node, var, below });
        self.unwind.set(at, Unwind::Line { last: Some(self.made.len() - 1) });
    }

    /// The line `node` starts, its variables 0 from here. Where its entry stands.
    fn open_line(&mut self, node: DyadPtr) -> usize {
        let at = self.unwind.len();
        self.unwind.push(Unwind::Line { last: None });
        let count = self.held.get(&node).copied().unwrap_or(0);
        let mut vars = Vec::with_capacity(count);
        if count > 0 {
            let zero = self.builder.ins().iconst(types::I64, 0);
            for _ in 0..count {
                let var = self.builder.declare_var(types::I64);
                self.builder.def_var(var, zero);
                vars.push(var);
            }
        }
        self.lines.push(OpenLine { at, vars, used: 0 });
        at
    }

    /// The line `node`, whose entry stands at `at`, is lowered: its end.
    ///
    /// # Safety
    /// As [`Self::end_to`].
    unsafe fn close_line(&mut self, node: DyadPtr, at: usize) -> Result<(), CompileError> {
        let used = self.lines.pop().map_or(0, |line| line.used);
        if let Some(stats) = self.collect.as_deref_mut().filter(|_| used > 0) {
            let most = stats.held.entry(node).or_default();
            *most = used.max(*most);
        }
        self.end_to(at)
    }

    /// Where the innermost open line stands in [`Self::unwind`], and the last value it holds.
    fn innermost_line(&self) -> Option<(usize, Option<usize>)> {
        self.unwind.iter().enumerate().rev().find_map(|(at, u)| match *u {
            Unwind::Line { last } => Some((at, last)),
            _ => None,
        })
    }

    /// [`Self::lower`] of a `node` whose value something else ends: the line lets go what the
    /// nodes of `path` give in this run, as [`crate::run::Runtime::take_made`], and still holds
    /// what they gave it before.
    ///
    /// # Safety
    /// As [`Self::lower`].
    pub(crate) unsafe fn lower_taken(
        &mut self,
        node: DyadPtr,
        path: &[DyadPtr],
    ) -> Result<Value, CompileError> {
        let mark = self.innermost_line().and_then(|(_, last)| last);
        let value = self.lower(node)?;
        let Some((at, last)) = self.innermost_line().filter(|&(_, last)| last != mark) else {
            return Ok(value);
        };
        let run: Vec<Made> = std::iter::successors(last, |&k| self.made[k].below)
            .take_while(|&k| Some(k) != mark)
            .map(|k| self.made[k])
            .collect();
        if !run.iter().any(|made| path.contains(&made.node)) {
            return Ok(value);
        }
        self.unwind.set(at, Unwind::Line { last: mark });
        for made in run.into_iter().rev().filter(|made| !path.contains(&made.node)) {
            let below = self.innermost_line().and_then(|(_, last)| last);
            self.link_made(at, below, made.node, made.var);
        }
        Ok(value)
    }

    /// Lower `node` as a line of its own: what it makes that nothing takes ends when it ends, or
    /// when a `return` or fault leaves it.
    ///
    /// # Safety
    /// As [`Self::lower`].
    pub(crate) unsafe fn lower_line(&mut self, node: DyadPtr) -> Result<Value, CompileError> {
        let at = self.open_line(node);
        let value = self.lower(node)?;
        self.close_line(node, at)?;
        Ok(value)
    }

    /// What `lower` lowers of `node`, as [`Self::lower_line`], the line holding what the nodes of
    /// `plan` give.
    ///
    /// # Safety
    /// As [`Self::lower`]; `plan` must be what [`crate::identities::drop_model::makes`] gives.
    pub(crate) unsafe fn lower_own_line<T>(
        &mut self,
        node: DyadPtr,
        plan: Vec<DyadPtr>,
        lower: impl FnOnce(&mut Self) -> Result<T, CompileError>,
    ) -> Result<T, CompileError> {
        self.with_plan(plan, |lw| {
            let at = lw.open_line(node);
            let lowered = lower(lw)?;
            // SAFETY: the caller's contract.
            unsafe { lw.close_line(node, at) }?;
            Ok(lowered)
        })
    }

    /// [`Self::lower`]'s dispatch, for a node read through its binding.
    ///
    /// # Safety
    /// As [`Self::lower`]; `at` must be what [`Core::denoted`] gives now.
    unsafe fn lower_node(&mut self, at: Denoted) -> Result<Value, CompileError> {
        self.translated(at.node, |_, value| Ok(value), |lw| lw.lower_run(at))
    }

    /// Lowers `node` by the entry its type has for the backend, whose value `take` hands on, or by
    /// `run` where its type has none (›Backends are identities, and lowering is keyed by them‹
    /// [[R309]]).
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store, read through its binding.
    pub(crate) unsafe fn translated<T>(
        &mut self,
        node: DyadPtr,
        take: impl FnOnce(&mut Self, Value) -> Result<T, CompileError>,
        run: impl FnOnce(&mut Self) -> Result<T, CompileError>,
    ) -> Result<T, CompileError> {
        match translate::entry_of(self.types, dyad::ty(node)) {
            Some(entry) => {
                let value = translate::by_entry(self, entry, node)?;
                take(self, value)
            }
            None => run(self),
        }
    }

    /// [`Self::lower_node`] of a node no entry translates.
    ///
    /// # Safety
    /// As [`Self::lower_node`].
    unsafe fn lower_run(&mut self, at: Denoted) -> Result<Value, CompileError> {
        let node = at.node;
        let op = dyad::ty(node);
        match denoted_kind(self.types, at) {
            Read::Executable(Dispatch::Call(f)) => self.lower_call_into(f, node, None),
            // A step that gives a rational is interpreted only.
            Read::Executable(Dispatch::Leaf(leaf)) if self.types.ops.gives_rational(leaf) => {
                Err(CompileError::NotLowerable(node))
            }
            // A mint is lowered by the rule of the type it is a mint of.
            Read::Executable(Dispatch::Leaf(_)) => {
                match self.lower.get(&mint::lowered_as(op)).copied() {
                    Some(f) => f(self, node),
                    None => Err(CompileError::NotLowerable(op)),
                }
            }
            Read::Executable(Dispatch::None) => Err(CompileError::NotLowerable(op)),
            Read::Unit => Ok(self.const_i32(0)),
            Read::Identity | Read::Node => Ok(self.node_addr(node)),
            // A view's value is the viewed node.
            Read::Address => Ok(self.node_addr(dyad::head(node).cast())),
            Read::Container(_) | Read::Behind(_) => self.read_at(at, types::I64),
            // A rational travels as the address of its sixteen bytes; only its steps refuse.
            Read::Rational => self.addr_at(at),
            Read::Scalar(nt) => self.read_at(at, nt.cranelift_type()),
            Read::Pointer(_) => self.read_at(at, NumType::U64.cranelift_type()),
            Read::Aggregate | Read::Opaque | Read::Undefined => Err(CompileError::NotLowerable(op)),
        }
    }

    pub fn const_i32(&mut self, v: i32) -> Value {
        self.builder.ins().iconst(types::I32, i64::from(v))
    }

    pub(crate) fn const_i64(&mut self, v: i64) -> Value {
        self.builder.ins().iconst(types::I64, v)
    }

    /// A node as machine code holds it, in the `i64` container: the one seam every
    /// node bake goes through. Baked, since nodes and the code baking them are both per-run.
    pub(crate) fn node_addr(&mut self, node: DyadPtr) -> Value {
        self.builder.ins().iconst(types::I64, node as i64)
    }

    /// The reading rule over an operand: a binding operand yields the dyad it names.
    ///
    /// # Safety
    /// `p` must be null or a valid dyad from the store.
    pub(crate) unsafe fn through(&self, p: DyadPtr) -> DyadPtr {
        self.types.through(p)
    }

    /// A place's address as an SSA pointer: the context's root base plus the offset for a
    /// program-frame place, `stack_addr(frame_slot, offset)` for a call-frame place. Taking
    /// the address pins the place to memory, so the analysis pass marks it dirty here.
    ///
    /// # Safety
    /// `node` must be a valid place node; a frame-relative one only appears in a
    /// function whose [`compile_body`] created a `frame_slot`.
    pub(crate) unsafe fn place_addr(&mut self, node: DyadPtr) -> Result<Value, CompileError> {
        self.addr_at(self.types.denoted(node))
    }

    /// [`Self::place_addr`] of a place already read through its binding.
    ///
    /// # Safety
    /// As [`Self::place_addr`]; `at` must be what [`Core::denoted`] gives now.
    pub(crate) unsafe fn addr_at(&mut self, at: Denoted) -> Result<Value, CompileError> {
        let own = at.storage.filter(lies_in_a_frame);
        if let (Some(stats), Some(place)) = (self.collect.as_deref_mut(), own) {
            if crate::identities::numtype::is_scalar_type(place.ty) {
                stats.dirty.push((place.offset, of_type_node(place.ty).bytes()));
            } else {
                // Unknown extent: promote nothing in this function.
                stats.kill = true;
            }
        }
        debug_assert!(
            own.is_none_or(|place| !self.promoted.contains_key(&place.offset)),
            "a promoted place's address must never be taken (the analysis pass keeps them apart)"
        );
        self.addr_at_raw(at)
    }

    /// Whether a place of `f`'s frame lies in this call's: the two instance one record.
    ///
    /// # Safety
    /// `f` must be a `fn` node from the store.
    unsafe fn is_own_frame(&self, f: DyadPtr) -> bool {
        !self.self_fn.is_null()
            && crate::run::frame_record(f) == crate::run::frame_record(self.self_fn)
    }

    /// [`Self::addr_at`] without the analysis bookkeeping; the one place the
    /// compiler decodes a place's frame.
    ///
    /// # Safety
    /// `at` must be what [`Core::denoted`] gives now.
    unsafe fn addr_at_raw(&mut self, at: Denoted) -> Result<Value, CompileError> {
        let Some(place) = at.storage else {
            // A literal's own bytes: an immediate, since literals and the code are both per-run.
            let bytes = dyad::value(at.end) as usize as i64;
            return Ok(self.builder.ins().iconst(self.ptr_ty, bytes));
        };
        match (place.frame, self.frame_slot) {
            (Frame::Root, _) => {
                let root = std::mem::offset_of!(crate::run::Context, root) as i64;
                let base = self.load_at(self.ptr_ty, self.ctx, root);
                Ok(self.builder.ins().iadd_imm(base, place.offset as i64))
            }
            (Frame::Call(f), Some(slot)) if self.is_own_frame(f) => {
                Ok(self.builder.ins().stack_addr(self.ptr_ty, slot, place.offset as i32))
            }
            // A place of another function's frame, or of none under this code: the checked
            // error the interpreter gives for the same shape, not a panic.
            (Frame::Call(_), _) => Err(CompileError::NoActivation),
        }
    }

    /// A promoted frame place reads its register variable; everything else
    /// loads from its address. The analysis pass records the use.
    ///
    /// # Safety
    /// `node` must be a valid place node holding a `ct`-typed scalar.
    pub(crate) unsafe fn read_place(
        &mut self,
        node: DyadPtr,
        ct: types::Type,
    ) -> Result<Value, CompileError> {
        self.read_at(self.types.denoted(node), ct)
    }

    /// [`Self::read_place`] of a place already read through its binding.
    ///
    /// # Safety
    /// As [`Self::read_place`]; `at` must be what [`Core::denoted`] gives now.
    unsafe fn read_at(&mut self, at: Denoted, ct: types::Type) -> Result<Value, CompileError> {
        if let Some(var) = self.register_at(at, ct) {
            return Ok(self.builder.use_var(var));
        }
        let addr = self.addr_at_raw(at)?;
        Ok(self.load_at(ct, addr, 0))
    }

    /// The register variable a promoted place is kept in; the analysis pass records the use of
    /// one that is not promoted.
    ///
    /// # Safety
    /// As [`Self::read_at`].
    unsafe fn register_at(&mut self, at: Denoted, ct: types::Type) -> Option<Variable> {
        let place = at.storage.filter(lies_in_a_frame)?;
        if let Some(&(var, vct)) = self.promoted.get(&place.offset) {
            debug_assert_eq!(vct, ct, "a promoted place is used at one type");
            return Some(var);
        }
        if let Some(stats) = self.collect.as_deref_mut() {
            stats.record_use(place.offset, ct);
        }
        None
    }

    /// The dual of [`Self::read_place`].
    ///
    /// # Safety
    /// As [`Self::read_place`].
    pub(crate) unsafe fn write_place(
        &mut self,
        node: DyadPtr,
        ct: types::Type,
        v: Value,
    ) -> Result<(), CompileError> {
        self.write_at(self.types.denoted(node), ct, v)
    }

    /// Writes zero into the `width` bytes from `byte` on of the place `node`, whose other bytes
    /// may still be kept in registers.
    ///
    /// # Safety
    /// As [`Self::place_addr`]; the bytes must lie in the place.
    pub(crate) unsafe fn clear_place(
        &mut self,
        node: DyadPtr,
        byte: usize,
        width: usize,
    ) -> Result<(), CompileError> {
        let at = self.types.denoted(node);
        for (ct, off) in pieces(width) {
            let storage = at.storage.map(|s| Storage { offset: s.offset + byte + off, ..s });
            let zero = self.builder.ins().iconst(ct, 0);
            self.write_at(Denoted { storage, ..at }, ct, zero)?;
        }
        Ok(())
    }

    /// [`Self::write_place`] of a place already read through its binding.
    ///
    /// # Safety
    /// As [`Self::read_at`].
    unsafe fn write_at(
        &mut self,
        at: Denoted,
        ct: types::Type,
        v: Value,
    ) -> Result<(), CompileError> {
        if let (Some(var), Some(place)) = (self.register_at(at, ct), at.storage) {
            self.builder.def_var(var, v);
            self.note_write(place.offset);
            return Ok(());
        }
        let addr = self.addr_at_raw(at)?;
        self.store_at(ct, addr, 0, v);
        Ok(())
    }

    /// The place at `off`, kept in a register, was written: at the line of the open scope that
    /// holds it, which a fault leaving the scope after it reads.
    fn note_write(&mut self, off: usize) {
        if let Some(&(id, k)) = self.owners.get(&off) {
            self.written(id, k);
        }
    }

    /// The item `k` of the scope `id` may be written at the line the scope stands at.
    fn written(&mut self, id: usize, k: usize) {
        let s = &mut self.scopes[id];
        let Some(&Unwind::Scope { id: open, line }) = self.unwind.get(s.at) else {
            return;
        };
        if open != id {
            return;
        }
        if let Some(Some(f)) = s.faulting.get_mut(k) {
            if f.writes.last() != Some(&line) {
                f.writes.push(line);
            }
        }
    }

    /// Lower the scope `node`'s lines as a value, as its run does: the value is the one the
    /// first of its lines that gives one gives, `None` for a scope of prose alone.
    ///
    /// # Safety
    /// `node` must be a closed scope node from the store.
    pub(crate) unsafe fn lower_scope(
        &mut self,
        node: DyadPtr,
    ) -> Result<Option<Value>, CompileError> {
        self.open_target();
        let lowered = self.lower_scope_given(node)?;
        let value = self.close_target();
        Ok(lowered.then_some(value))
    }

    /// Lower the scope `node`'s lines, then its end, as its run does: a line stands at its
    /// index, which a `return` in it ends the scope at, and a value a line gives passes out to
    /// the innermost target, ending the scope at that line (›A scope's value is what it
    /// evaluates to, and `return` is an optional early exit from the enclosing function‹
    /// [[R207]]). Whether a line was lowered, one of prose alone lowering nothing.
    ///
    /// # Safety
    /// As [`Self::lower_scope`].
    pub(crate) unsafe fn lower_scope_given(&mut self, node: DyadPtr) -> Result<bool, CompileError> {
        use crate::identities::flow;
        let at = self.unwind.len();
        let id = self.open_scope(crate::identities::scope::exit_items(node), at);
        self.unwind.push(Unwind::Scope { id, line: 0 });
        let mut made = crate::identities::drop_model::made_by_line(self.types, node);
        let mut lowered = false;
        let mut ended = false;
        let mut reached = 0;
        for (line, expr) in crate::identities::scope::lines_run(node).enumerate() {
            reached = line + 1;
            if flow::is_prose(self.types, expr) {
                continue;
            }
            self.unwind.set(at, Unwind::Scope { id, line });
            self.settle(id, line);
            lowered = true;
            let flow = flow::of(self.types, expr);
            self.with_plan(std::mem::take(&mut made[line]), |lw| {
                // SAFETY: `expr` is a line of the scope, a valid dyad from the store.
                unsafe {
                    if flow.gives {
                        lw.lower_line_given(expr)
                    } else {
                        lw.lower_line(expr).map(|_| ())
                    }
                }
            })?;
            if flow.ends_scope() {
                ended = true;
                break;
            }
        }
        // A scope that ended at a line has run its end on each way out of it.
        let ended = if ended {
            self.unwind.truncate(at);
            Ok(())
        } else {
            self.unwind.set(at, Unwind::Scope { id, line: reached });
            self.end_to(at)
        };
        let filled = ended.and_then(|()| self.fill_pads(id));
        self.close_scope(id);
        filled?;
        Ok(lowered)
    }

    /// The record of a scope whose exit items are `items` and whose entry stands at `at`, by
    /// its id: each item's faulting lines, and the places kept in registers it holds.
    ///
    /// # Safety
    /// `items` must be exit item nodes.
    unsafe fn open_scope(&mut self, items: &'a [DyadPtr], at: usize) -> usize {
        use crate::identities::drop_model;
        let id = self.scopes.len();
        let mut faulting: Vec<Option<AtFault>> = Vec::with_capacity(items.len());
        let mut owned = Vec::new();
        for (k, &node) in items.iter().enumerate() {
            let item = drop_model::exit_item_of(node);
            let Some(lines) = item.failing_lines(self.types) else {
                faulting.push(None);
                continue;
            };
            let var = if dyad::ty(item.what) == self.types.defer_ {
                None
            } else {
                let place = self.types.denoted(item.what).storage;
                place
                    .filter(lies_in_a_frame)
                    .and_then(|s| self.promoted.get(&s.offset).map(|&(var, _)| (var, s.offset)))
            };
            if let Some((_, off)) = var {
                let before = self.owners.insert(off, (id, k));
                match before {
                    // Writes from here on are this item's, so the earlier one reads its variable.
                    Some((outer, j)) if outer == id => {
                        if let Some(Some(f)) = faulting.get_mut(j) {
                            f.var = None;
                        }
                    }
                    // The scope holding it outside writes it at its line through this one.
                    Some((outer, j)) => self.written(outer, j),
                    None => {}
                }
                owned.push((off, before));
            }
            let (lo, hi) = (*lines.start(), *lines.end());
            faulting.push(Some(AtFault {
                lo,
                hi,
                reach: lo,
                var,
                settled: None,
                writes: Vec::new(),
            }));
        }
        // A relay reads the value an item's variable settled at only where every item after it
        // is made after it, and no `defer` after it may write it first.
        let mut reach = usize::MAX;
        let mut defer_after = false;
        let mut unsettled = Vec::new();
        for (k, f) in faulting.iter_mut().enumerate().rev() {
            let Some(f) = f else { continue };
            reach = reach.min(f.lo);
            f.reach = reach;
            if f.var.is_some() && reach == f.lo && !defer_after {
                unsettled.push((f.lo, k));
            }
            defer_after |= dyad::ty(drop_model::exit_item_of(items[k]).what) == self.types.defer_;
        }
        unsettled.sort_unstable_by(|a, b| b.cmp(a));
        self.scopes.push(ScopeExits { items, at, faulting, unsettled, owned, pads: Vec::new() });
        id
    }

    /// The scope `id` reaches its line `line`: each item whose first faulting line lies before
    /// it has settled at the value a relay may read.
    fn settle(&mut self, id: usize, line: usize) {
        let s = &mut self.scopes[id];
        while let Some(&(lo, k)) = s.unsettled.last() {
            if lo >= line {
                break;
            }
            s.unsettled.pop();
            if let Some(Some(f)) = s.faulting.get_mut(k) {
                f.settled = f.var.map(|(var, _)| self.builder.use_var(var));
            }
        }
    }

    /// The scope `id` is lowered: the places it holds go back to the scopes that held them.
    fn close_scope(&mut self, id: usize) {
        let s = &mut self.scopes[id];
        s.faulting = Vec::new();
        s.unsettled = Vec::new();
        for (off, before) in std::mem::take(&mut s.owned).into_iter().rev() {
            match before {
                Some(owner) => self.owners.insert(off, owner),
                None => self.owners.remove(&off),
            };
        }
    }

    /// Fills the pads of the scope `id`, whose lines are lowered and whose entry is closed. A
    /// fault at a line enters its pad, which ends the items first held there, then hands the
    /// line down a chain of relays from the last line, each ending the items it is the first
    /// below all items after them to reach, if held at that line, so items end last first as
    /// `scope::run_exit_after_fault` ends them, through one exit per scope (›Reading a program
    /// takes time in step with its size; no walk runs once per path‹ [[R170]]).
    ///
    /// # Safety
    /// The scope's items must be exit item nodes.
    unsafe fn fill_pads(&mut self, id: usize) -> Result<(), CompileError> {
        use crate::identities::drop_model;
        let mut pads = std::mem::take(&mut self.scopes[id].pads);
        if pads.is_empty() {
            return Ok(());
        }
        pads.sort_unstable_by_key(|&(line, _)| line);
        let lines: Vec<usize> = pads.iter().map(|&(line, _)| line).collect();
        let last = lines[lines.len() - 1];
        let items = self.scopes[id].items;
        let faulting = std::mem::take(&mut self.scopes[id].faulting);
        let mut at_pad: Vec<Vec<usize>> = vec![Vec::new(); pads.len()];
        let mut stores: Vec<Vec<(Variable, usize)>> = vec![Vec::new(); pads.len()];
        let mut at_relay: Vec<Vec<(usize, Option<Settled>)>> = Vec::new();
        at_relay.resize_with(pads.len(), Vec::new);
        for (k, f) in faulting.iter().enumerate().rev() {
            let Some(f) = f else { continue };
            if f.reach == f.lo {
                if let Ok(p) = lines.binary_search(&f.lo) {
                    at_pad[p].push(k);
                }
            }
            let r = lines.partition_point(|&l| l <= f.reach);
            if r == lines.len() || lines[r] > f.hi {
                continue;
            }
            let settled = f.settled(&lines);
            if let (Some(Settled::Unless { line, off, .. }), Some((var, _))) = (&settled, f.var) {
                if let Ok(p) = lines.binary_search(line) {
                    stores[p].push((var, *off));
                }
            }
            at_relay[r].push((k, settled));
        }
        let cont = self.builder.create_block();
        self.builder.ins().jump(cont, &[]);
        let first = self.builder.func.dfg.num_blocks();
        // A pad or relay goes on to the nearest relay at or below it that ends something.
        let mut relays: Vec<Option<Block>> = Vec::with_capacity(pads.len());
        let mut down: Vec<Option<usize>> = Vec::with_capacity(pads.len());
        for (r, ends) in at_relay.iter().enumerate() {
            let relay = (!ends.is_empty()).then(|| self.builder.create_block());
            if let Some(relay) = relay {
                self.builder.append_block_param(relay, types::I64);
            }
            let to = if relay.is_some() { Some(r) } else { r.checked_sub(1).and_then(|b| down[b]) };
            relays.push(relay);
            down.push(to);
        }
        let seen = self.faults_seen;
        let filled = (|| -> Result<(), CompileError> {
            for p in (0..pads.len()).rev() {
                let (line, pad) = pads[p];
                self.builder.seal_block(pad);
                self.builder.set_cold_block(pad);
                self.builder.switch_to_block(pad);
                for &(var, off) in &stores[p] {
                    let slot = self.frame_slot.ok_or(CompileError::NoActivation)?;
                    let v = self.builder.use_var(var);
                    self.builder.ins().stack_store(v, slot, off as i32);
                }
                self.faults_seen = self.faults_now();
                for &k in &at_pad[p] {
                    drop_model::exit_item_of(items[k]).lower(self)?;
                }
                let on = down[p].and_then(|r| relays[r]);
                let on =
                    on.map(|relay| (relay, self.builder.ins().iconst(types::I64, line as i64)));
                self.relay_on(on)?;
                let Some(relay) = relays[p] else { continue };
                self.builder.seal_block(relay);
                self.builder.switch_to_block(relay);
                let failed = self.builder.block_params(relay)[0];
                self.faults_seen = self.faults_now();
                for (k, settled) in &at_relay[p] {
                    let Some(f) = &faulting[*k] else {
                        return Err(CompileError::Internal("a relay ends an item no fault runs"));
                    };
                    // Every fault reaching this relay left at its line or after, at most `last`.
                    let mut held = None;
                    if f.hi < last {
                        let ult = IntCC::UnsignedLessThanOrEqual;
                        held = Some(self.builder.ins().icmp_imm(ult, failed, f.hi as i64));
                    }
                    if f.lo > line {
                        let uge = IntCC::UnsignedGreaterThanOrEqual;
                        let from = self.builder.ins().icmp_imm(uge, failed, f.lo as i64);
                        held = Some(held.map_or(from, |h| self.builder.ins().band(h, from)));
                    }
                    let join = held.map(|held| {
                        let (ends, join) =
                            (self.builder.create_block(), self.builder.create_block());
                        self.builder.ins().brif(held, ends, &[], join, &[]);
                        self.builder.seal_block(ends);
                        self.builder.switch_to_block(ends);
                        join
                    });
                    if let (Some(settled), Some((var, _))) = (settled, f.var) {
                        let v = match *settled {
                            Settled::At(value) => value,
                            Settled::Unless { value, line, off } => {
                                let slot = self.frame_slot.ok_or(CompileError::NoActivation)?;
                                let ty = self.builder.func.dfg.value_type(value);
                                let stored = self.builder.ins().stack_load(ty, slot, off as i32);
                                let at =
                                    self.builder.ins().icmp_imm(IntCC::Equal, failed, line as i64);
                                self.builder.ins().select(at, stored, value)
                            }
                        };
                        self.builder.def_var(var, v);
                    }
                    drop_model::exit_item_of(items[*k]).lower(self)?;
                    if let Some(join) = join {
                        self.builder.ins().jump(join, &[]);
                        self.builder.seal_block(join);
                        self.builder.switch_to_block(join);
                    }
                }
                let below = p.checked_sub(1).and_then(|b| down[b]).and_then(|r| relays[r]);
                self.relay_on(below.map(|relay| (relay, failed)))?;
            }
            Ok(())
        })();
        self.faults_seen = seen;
        filled?;
        // Every block made since is on a fault's way out, emitted after the code that runs.
        for block in first..self.builder.func.dfg.num_blocks() {
            self.builder.set_cold_block(Block::from_u32(block as u32));
        }
        self.builder.switch_to_block(cont);
        self.builder.seal_block(cont);
        Ok(())
    }

    /// The run's fault count, read now.
    fn faults_now(&mut self) -> Value {
        let faults_at = std::mem::offset_of!(crate::run::Context, faults) as i64;
        self.load_at(types::I64, self.ctx, faults_at)
    }

    /// A pad or relay goes on to the relay `on` gives, with the line that faulted, or with none
    /// left to the exit of what lies outside its scope.
    fn relay_on(&mut self, on: Option<(Block, Value)>) -> Result<(), CompileError> {
        match on {
            Some((relay, failed)) => {
                self.builder.ins().jump(relay, &[failed.into()]);
                Ok(())
            }
            None => self.fault_exit(&|b, exit| {
                b.ins().jump(exit, &[]);
            }),
        }
    }

    /// A target for the values lowered from here on to pass out to, until
    /// [`Self::close_target`].
    pub(crate) fn open_target(&mut self) {
        let done = self.builder.create_block();
        // The outermost target is the function body's, whose value is the function's result,
        // so a body every way out of which is a `return` still closes on a value of that type.
        let ty = match (self.ret_dest, self.ret) {
            _ if !self.targets.is_empty() => None,
            (Some(_), _) => Some(types::I64),
            (None, Some(nt)) => Some(nt.cranelift_type()),
            (None, None) => None,
        };
        if let Some(ty) = ty {
            self.builder.append_block_param(done, ty);
        }
        self.targets.push(Target { at: self.unwind.len(), done, ty });
    }

    /// The innermost target closes: the way that falls through it gives a zero, and the value
    /// is what each way gave, unit where none gave one.
    pub(crate) fn close_target(&mut self) -> Value {
        let target = self.targets.pop().expect("a target closes after it opens");
        match target.ty {
            Some(ty) => {
                let zero = self.zero_of(ty);
                self.builder.ins().jump(target.done, &[zero.into()]);
            }
            None => {
                self.builder.ins().jump(target.done, &[]);
            }
        }
        self.builder.seal_block(target.done);
        self.builder.switch_to_block(target.done);
        match target.ty {
            Some(_) => self.builder.block_params(target.done)[0],
            None => self.const_i32(0),
        }
    }

    /// `value` passes out to the innermost target, ending what is open inside it as a `return`
    /// ends what it leaves; what follows is unreachable.
    pub(crate) fn give(&mut self, value: Value) -> Result<(), CompileError> {
        let Some(target) = self.targets.last_mut() else {
            return Err(CompileError::Internal("a value is given outside every block"));
        };
        let ty = self.builder.func.dfg.value_type(value);
        match target.ty {
            None => {
                self.builder.append_block_param(target.done, ty);
                target.ty = Some(ty);
            }
            Some(had) if had != ty => {
                return Err(CompileError::Internal("the values one block gives lower differently"))
            }
            Some(_) => {}
        }
        let (at, done) = (target.at, target.done);
        let open = self.unwind.keep(at);
        // Each scope the value passes out of ends after the line that gave it, which completed.
        // SAFETY: what is open was opened by the lowering of scopes, arms, calls and lines.
        let left = unsafe { self.end_open(at, 1) };
        self.unwind.restore(open);
        left?;
        self.builder.ins().jump(done, &[value.into()]);
        let after = self.builder.create_block();
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
        Ok(())
    }

    /// Lower `node` where the value it gives passes out, as [`crate::identities::flow::run_line`]
    /// runs it.
    ///
    /// # Safety
    /// `node` must be null or a valid dyad from the store.
    pub(crate) unsafe fn lower_given(&mut self, node: DyadPtr) -> Result<(), CompileError> {
        if crate::stack::exhausted(crate::stack::limit()) {
            return Err(CompileError::TooDeep);
        }
        crate::identities::flow::lower_line(self, node)
    }

    /// [`Self::lower_given`] as a line of its own, as [`Self::lower_line`].
    ///
    /// # Safety
    /// As [`Self::lower_given`].
    unsafe fn lower_line_given(&mut self, node: DyadPtr) -> Result<(), CompileError> {
        let at = self.open_line(node);
        self.lower_given(node)?;
        self.close_line(node, at)
    }

    /// Ends what is open above `at`, innermost first: its own end, or a `return` leaving it, as
    /// `scope::run_exit` and the interpreter's unwinding do, or a fault leaving what is not a
    /// scope. Each is closed before its teardowns are lowered, so a fault among them leaves
    /// what lies outside it, skipping the rest of that end; a call's held arguments close
    /// together, so a fault in one's `free` skips the rest, as `drop_model::end_held_args` does,
    /// and a line's values together, as `drop_model::end_line` does.
    ///
    /// # Safety
    /// Every open scope's items must be exit item nodes and every end a held place.
    unsafe fn end_to(&mut self, at: usize) -> Result<(), CompileError> {
        self.end_open(at, 0)
    }

    /// [`Self::end_to`], each scope ended `past` lines after the line it stands at.
    ///
    /// # Safety
    /// As [`Self::end_to`].
    unsafe fn end_open(&mut self, at: usize, past: usize) -> Result<(), CompileError> {
        use crate::identities::drop_model;
        while self.unwind.len() > at {
            let k = self.unwind.len() - 1;
            match self.unwind[k] {
                Unwind::Scope { id, line } => {
                    self.unwind.truncate(k);
                    let items = self.scopes[id].items;
                    for &item in items.iter().rev() {
                        let item = drop_model::exit_item_of(item);
                        if item.held_at(line + past) {
                            item.lower(self)?;
                        }
                    }
                }
                Unwind::Ends(ends) => {
                    self.unwind.truncate(k);
                    for &place in ends.iter().rev() {
                        drop_model::lower_end_held(self, place)?;
                    }
                }
                Unwind::Held { .. } => {
                    let first = self.innermost(at);
                    for held in self.unwind.split_off(first).into_iter().rev() {
                        if let Unwind::Held { arg, this, .. } = held {
                            drop_model::lower_end_value(self, arg, this)?;
                        }
                    }
                }
                Unwind::Making { record, t, made } => {
                    self.unwind.truncate(k);
                    crate::identities::start::lower_unmake(self, record, t, made)?;
                }
                Unwind::Listed { outer } => {
                    self.unwind.truncate(k);
                    self.unlist_call(Some(outer));
                }
                Unwind::Line { mut last } => {
                    self.unwind.truncate(k);
                    while let Some(j) = last {
                        let Made { node, var, below } = self.made[j];
                        last = below;
                        let this = self.builder.use_var(var);
                        drop_model::lower_end_value(self, node, this)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Where the innermost thing open above `floor` starts: a call's held arguments are one,
    /// from the first it holds.
    fn innermost(&self, floor: usize) -> usize {
        let k = self.unwind.len() - 1;
        if !matches!(self.unwind[k], Unwind::Held { .. }) {
            return k;
        }
        (floor..=k)
            .rev()
            .find(|&j| matches!(self.unwind[j], Unwind::Held { first: true, .. }))
            .unwrap_or(floor)
    }

    /// After a step that can park a fault: when the run's fault count passed the one this code
    /// last saw, it leaves as a `return` leaves, every scope it stops having failed at its line
    /// and an end it stops in skipped (DESIGN ›A checked error is a fault: the task that hit it
    /// is cancelled‹ [[R141]]).
    fn leave_at_fault(&mut self) -> Result<(), CompileError> {
        let now = self.faults_now();
        let faulted = self.builder.ins().icmp(IntCC::NotEqual, now, self.faults_seen);
        let on = self.builder.create_block();
        self.fault_exit(&|b, exit| {
            b.ins().brif(faulted, exit, &[], on, &[]);
        })?;
        self.builder.seal_block(on);
        self.builder.switch_to_block(on);
        Ok(())
    }

    /// Ends the block with `branch` into the fault exit of what is open, made the first time:
    /// one exit per state of what is open, shared by every step that faults there and by the
    /// exits inside it, so each thing open is ended once on the way out, not once per step. A
    /// scope's exit is the pad of its line, which [`Self::fill_pads`] fills once its lines are
    /// lowered. Any other exit ends the innermost thing open through [`Self::end_to`], a fault
    /// there going straight to the exit of what lies outside it, then goes on to that exit;
    /// the exit with nothing open returns.
    fn fault_exit(
        &mut self,
        branch: &dyn Fn(&mut FunctionBuilder, Block),
    ) -> Result<(), CompileError> {
        #[cfg(test)]
        MOST_OPEN_AT_EXIT.with(|n| n.set(n.get().max(self.unwind.len())));
        let state = self.unwind.state();
        if let Some(&exit) = self.exits.get(&state) {
            branch(self.builder, exit);
            return Ok(());
        }
        let exit = self.builder.create_block();
        self.exits.insert(state, exit);
        branch(self.builder, exit);
        if let Some(&Unwind::Scope { id, line }) = self.unwind.last() {
            self.scopes[id].pads.push((line, exit));
            return Ok(());
        }
        self.builder.switch_to_block(exit);
        if self.unwind.is_empty() {
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().return_(&[zero]);
            return Ok(());
        }
        let now = self.faults_now();
        let seen = std::mem::replace(&mut self.faults_seen, now);
        let innermost = self.innermost(0);
        let open = self.unwind.keep(innermost);
        // SAFETY: what is open was opened by the lowering of exit items and held places.
        let left = unsafe { self.end_to(innermost) }.and_then(|()| {
            self.fault_exit(&|b, exit| {
                b.ins().jump(exit, &[]);
            })
        });
        self.unwind.restore(open);
        self.faults_seen = seen;
        left
    }

    /// The core handles, for an identity's lowering to reach the op-leaf table.
    pub(crate) fn types(&self) -> &Core {
        self.types
    }

    pub(crate) fn starts(&self) -> &Starts {
        // SAFETY: the runtime outlives the compile, and no translation runs while a rule reads.
        unsafe { &(*self.rt).store.starts }
    }

    pub(crate) fn runtime(&self) -> *mut Runtime<'static> {
        self.rt
    }

    /// The value of `node`, a record's as the address of its bytes, for a translation that `rt`
    /// runs; `None` where `node` is refused, which [`Self::take_failure`] then gives.
    ///
    /// # Safety
    /// As [`Self::lower`].
    pub(crate) unsafe fn lower_under(&mut self, rt: &mut Runtime, node: DyadPtr) -> Option<Value> {
        let outer = std::mem::replace(&mut self.rt, (rt as *mut Runtime).cast());
        let value = unpanicked(|| by_copy::lower_whole(self, node));
        self.rt = outer;
        value.map_err(|e| self.failed = Some(e)).ok()
    }

    pub(crate) fn builder(&mut self) -> &mut FunctionBuilder<'f> {
        self.builder
    }

    pub(crate) fn take_failure(&mut self) -> Option<CompileError> {
        self.failed.take()
    }

    pub(crate) fn taken(&mut self) -> &mut HashMap<translate::Entry, Rc<[usize]>> {
        &mut self.taken
    }

    pub(crate) fn load_at(&mut self, ct: types::Type, addr: Value, offset: i64) -> Value {
        self.builder.ins().load(ct, self.flags, addr, offset as i32)
    }

    /// Run `ok` unless `addr` is null; on null, park the null-pointer fault and leave. The
    /// arm's zero of `ct` stands where the merge needs a value and is never read.
    pub(crate) fn guard_non_null<F>(
        &mut self,
        addr: Value,
        ct: types::Type,
        ok: F,
    ) -> Result<Value, CompileError>
    where
        F: FnOnce(&mut Self) -> Result<Value, CompileError>,
    {
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let is_null = self.icmp(IntCC::Equal, addr, zero);
        self.branch(
            is_null,
            |s| {
                s.call_seed(crate::run::park_null_pointer as *const () as usize, &[])?;
                Ok(s.zero_of(ct))
            },
            ok,
        )
    }

    fn zero_of(&mut self, ct: types::Type) -> Value {
        match ct {
            types::F32 => self.builder.ins().f32const(0.0),
            types::F64 => self.builder.ins().f64const(0.0),
            _ => self.builder.ins().iconst(ct, 0),
        }
    }

    pub(crate) fn store_at(&mut self, ct: types::Type, addr: Value, offset: i64, v: Value) {
        debug_assert_eq!(
            self.builder.func.dfg.value_type(v),
            ct,
            "store-through's value must lower to the pointee's type"
        );
        self.builder.ins().store(self.flags, v, addr, offset as i32);
    }

    /// Copy `width` bytes from `src` to `dst`.
    pub(crate) fn copy_bytes(&mut self, dst: Value, src: Value, width: usize) {
        emit_copy(self.builder, self.module.target_config(), self.flags, dst, src, width);
    }

    /// Write `width` zero bytes `offset` past `dst`.
    pub(crate) fn zero_bytes(&mut self, dst: Value, offset: usize, width: usize) {
        emit_zero(self.builder, self.flags, dst, offset, width);
    }

    /// The address `offset` bytes past `addr`.
    pub(crate) fn offset_addr(&mut self, addr: Value, offset: i64) -> Value {
        if offset == 0 {
            addr
        } else {
            self.builder.ins().iadd_imm(addr, offset)
        }
    }

    /// `v` in its `i64` container, as an argument travels.
    pub(crate) fn widen(&mut self, v: Value, nt: NumType) -> Value {
        widen_to_i64(self.builder, v, nt)
    }

    /// `v`, the lowered value of `node`, in its `i64` container, as an argument travels and as
    /// the interpreter's run gives it.
    ///
    /// # Safety
    /// `node` must be a valid dyad from the store.
    pub(crate) unsafe fn container(&mut self, node: DyadPtr, v: Value) -> Value {
        // Already at the container's width: a type value or an address.
        if self.builder.func.dfg.value_type(v) == types::I64 {
            return v;
        }
        let nt = match operand_of(self.types, node) {
            Operand::Concrete(nt) => nt,
            // A pointer rides the container as its 8-byte address.
            Operand::Pointer(_) => NumType::U64,
            // A non-numeric value (a `bool`, a void call's unit) rides as the i32 unit; a plain
            // number lowers to its address, already an `i64`.
            Operand::Literal | Operand::NonNumeric => NumType::I32,
        };
        widen_to_i64(self.builder, v, nt)
    }

    /// The `nt` value an `i64` container holds, as a call's result is read.
    pub(crate) fn narrow(&mut self, v: Value, nt: NumType) -> Value {
        narrow_from_i64(self.builder, v, nt)
    }

    /// `width` bytes of this function's frame for a result nobody named: the compiled
    /// form of the interpreter's scratch, picked at compile time.
    pub(crate) fn scratch_slot(&mut self, width: usize) -> Value {
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (width as u32).next_multiple_of(8),
            3,
        ));
        self.builder.ins().stack_addr(self.ptr_ty, slot, 0)
    }

    /// The containers in a block on this frame, its address; null for none.
    pub(crate) fn spill(&mut self, containers: &[Value]) -> Value {
        if containers.is_empty() {
            return self.builder.ins().iconst(self.ptr_ty, 0);
        }
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (containers.len() * 8) as u32,
            3,
        ));
        for (i, &v) in containers.iter().enumerate() {
            self.builder.ins().stack_store(v, slot, (i * 8) as i32);
        }
        self.builder.ins().stack_addr(self.ptr_ty, slot, 0)
    }

    /// A call to the seed's `extern "C"` function at `entry`, the context first, then
    /// every argument and the result an `i64`: a step whose work is the store's, which
    /// machine code cannot allocate in. A fault it parks is left at once.
    pub(crate) fn call_seed(
        &mut self,
        entry: usize,
        args: &[Value],
    ) -> Result<Value, CompileError> {
        self.call_seed_listed(entry, args, None)
    }

    /// [`Self::call_seed`] for a call [`Self::list_call`] gave `outer` for.
    fn call_seed_listed(
        &mut self,
        entry: usize,
        args: &[Value],
        outer: Option<Value>,
    ) -> Result<Value, CompileError> {
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(self.ptr_ty));
        for _ in args {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let sigref = self.builder.import_signature(sig);
        let addr = self.builder.ins().iconst(self.ptr_ty, entry as i64);
        let all: Vec<Value> = std::iter::once(self.ctx).chain(args.iter().copied()).collect();
        let inst = self.builder.ins().call_indirect(sigref, addr, &all);
        let result = self.builder.inst_results(inst)[0];
        self.unlist_call(outer);
        self.leave_at_fault()?;
        Ok(result)
    }

    /// Lists `node`, a call of the function at `f` or one whose defaults run where that is null, among
    /// those running, as the interpreter does ([`crate::run::Running`]): what [`Self::unlist_call`]
    /// takes once it is done.
    fn list_call(&mut self, f: Value, node: DyadPtr) -> Value {
        use crate::run::{Context, Running};
        use std::mem::{offset_of, size_of};
        let innermost = offset_of!(Context, running) as i64;
        let outer = self.load_at(self.ptr_ty, self.ctx, innermost);
        let node = self.node_addr(node);
        let builder = &mut *self.builder;
        if self.running_slots.len() == self.listed {
            let size = size_of::<Running>() as u32;
            self.running_slots.push(builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                size,
                3,
            )));
        }
        let slot = self.running_slots[self.listed];
        self.builder.ins().stack_store(outer, slot, offset_of!(Running, outer) as i32);
        self.builder.ins().stack_store(f, slot, offset_of!(Running, f) as i32);
        self.builder.ins().stack_store(node, slot, offset_of!(Running, node) as i32);
        let listed = self.builder.ins().stack_addr(self.ptr_ty, slot, 0);
        self.builder.ins().store(self.flags, listed, self.ctx, innermost as i32);
        outer
    }

    /// What was listed inside `outer` is done, by a fault or not.
    fn unlist_call(&mut self, outer: Option<Value>) {
        if let Some(outer) = outer {
            let innermost = std::mem::offset_of!(crate::run::Context, running) as i32;
            self.builder.ins().store(self.flags, outer, self.ctx, innermost);
        }
    }

    /// Lowers `step`, which runs the defaults of `node`, as
    /// [`crate::run::Runtime::while_running`] runs them.
    pub(crate) fn while_running<T>(
        &mut self,
        node: DyadPtr,
        step: impl FnOnce(&mut Self) -> Result<T, CompileError>,
    ) -> Result<T, CompileError> {
        let nothing = self.const_i64(0);
        let outer = self.list_call(nothing, node);
        let at = self.unwind.len();
        self.unwind.push(Unwind::Listed { outer });
        self.listed += 1;
        let given = step(self)?;
        self.listed -= 1;
        self.unwind.truncate(at);
        self.unlist_call(Some(outer));
        Ok(given)
    }

    /// Kept for `not`, which lowers `not x` as `x == 0`.
    pub fn icmp_eq(&mut self, a: Value, b: Value) -> Value {
        self.icmp(IntCC::Equal, a, b)
    }

    /// Zero-extended to the `I32` bool (`icmp` yields a one-bit `I8`).
    fn icmp(&mut self, cc: IntCC, a: Value, b: Value) -> Value {
        let c = self.builder.ins().icmp(cc, a, b);
        self.builder.ins().uextend(types::I32, c)
    }

    fn fcmp(&mut self, cc: FloatCC, a: Value, b: Value) -> Value {
        let c = self.builder.ins().fcmp(cc, a, b);
        self.builder.ins().uextend(types::I32, c)
    }

    /// `ineg` or `fneg` at the operand's width.
    ///
    /// # Safety
    /// `node` must be a node of negation's mint over a number type, `[operand]`.
    pub(crate) unsafe fn lower_negate(&mut self, node: DyadPtr) -> Result<Value, CompileError> {
        let operand = *(dyad::value(node) as *const DyadPtr);
        let Operand::Concrete(nt) = operand_of(self.types, operand) else {
            return Err(CompileError::Internal("a resolved negation has a numeric operand"));
        };
        let v = self.lower(operand)?;
        Ok(if nt.is_float() { self.builder.ins().fneg(v) } else { self.builder.ins().ineg(v) })
    }

    /// A comparison of two types, of two rationals or with `?`; any other is translated by its
    /// instruction's type.
    ///
    /// # Safety
    /// `node` must be a node of a comparison's mint, `[lhs, rhs]`.
    pub(crate) unsafe fn lower_compare(
        &mut self,
        node: DyadPtr,
        op: CmpOp,
    ) -> Result<Value, CompileError> {
        let (lhs, rhs) = operands(node);
        let leaf = mint::operation_of(dyad::ty(node)).unwrap_or(std::ptr::null_mut());
        let unknown_cmp = self.types.ops.unknown_cmp_of(leaf);
        if let Some(equal) = self.types.ops.type_cmp_of(leaf).or(unknown_cmp) {
            let mut sides = [self.lower(lhs)?, self.lower(rhs)?];
            if unknown_cmp.is_some() {
                self.stand_for_unknown(node, &mut sides)?;
            }
            let at = [self.viewed_place(lhs)?, self.viewed_place(rhs)?];
            let entry = crate::identities::ops::compiled_read_the_same as *const () as usize;
            let same = self.call_seed(entry, &[sides[0], sides[1], at[0], at[1]])?;
            let zero = self.builder.ins().iconst(types::I64, 0);
            let cc = if equal { IntCC::NotEqual } else { IntCC::Equal };
            return Ok(self.icmp(cc, same, zero));
        }
        if self.types.ops.is_rational_cmp(leaf) {
            return self.lower_rational_compare(op, lhs, rhs);
        }
        Err(CompileError::NotLowerable(node))
    }

    /// `op` over two rationals, each side giving where its sixteen bytes lie: the left fraction is
    /// read before the right side runs, which may write the place it lies in.
    ///
    /// # Safety
    /// `lhs`/`rhs` must be the operands of a comparison of two rationals.
    unsafe fn lower_rational_compare(
        &mut self,
        op: CmpOp,
        lhs: DyadPtr,
        rhs: DyadPtr,
    ) -> Result<Value, CompileError> {
        use crate::identities::rational::{compiled_compare, compiled_read};
        let l = self.lower(lhs)?;
        let read = self.scratch_slot(16);
        self.call_seed(compiled_read as *const () as usize, &[l, read])?;
        let r = self.lower(rhs)?;
        let op = self.const_i64(op as i64);
        let holds = self.call_seed(compiled_compare as *const () as usize, &[op, read, r])?;
        Ok(self.builder.ins().ireduce(types::I32, holds))
    }

    /// Where the bytes of the name laid out in a frame that the `dyad` view `side` holds lie, as
    /// [`crate::identities::ops::compiled_read_the_same`] takes them; null for any other side.
    ///
    /// # Safety
    /// `side` must be a valid dyad from the store.
    unsafe fn viewed_place(&mut self, side: DyadPtr) -> Result<Value, CompileError> {
        if dyad::ty(side) == self.types.dyad_ {
            let at = self.types.denoted(dyad::head(side).cast());
            if at.storage.is_some() {
                return self.addr_at(at);
            }
        }
        Ok(self.builder.ins().iconst(self.ptr_ty, 0))
    }

    /// Of `sides`, the two lowered sides of `node`, the one whose places hold `?` made what the
    /// interpreter's leaf reads it as: a `dyad`'s node, `?` where it holds none. A map's compare
    /// is interpreted only.
    ///
    /// # Safety
    /// `node` must be a node of a comparison's mint whose leaf is `ops.unknown_cmp`.
    unsafe fn stand_for_unknown(
        &mut self,
        node: DyadPtr,
        sides: &mut [Value; 2],
    ) -> Result<(), CompileError> {
        use crate::identities::{hashmap, hole};
        let key = mint::key_of(dyad::ty(node)).unwrap_or_default();
        let at = hole::compared_with_unknown(self.types, key)
            .filter(|&at| !hashmap::is_hashmap(self.types, key[at]))
            .ok_or(CompileError::NotLowerable(node))?;
        let held = sides[at];
        let none = self.builder.ins().iconst(types::I64, 0);
        let unknown = self.builder.ins().iconst(types::I64, self.types.unknown as i64);
        let is_none = self.builder.ins().icmp(IntCC::Equal, held, none);
        sides[at] = self.builder.ins().select(is_none, unknown, held);
        Ok(())
    }

    /// Cast `v` from `from` to `to` as the interpreter's `apply_cast` does.
    pub(crate) fn emit_cast(
        &mut self,
        from: NumType,
        to: NumType,
        v: Value,
    ) -> Result<Value, CompileError> {
        let tct = to.cranelift_type();
        Ok(match (from.is_float(), to.is_float()) {
            // Same width is a no-op: signedness is the consumer's concern.
            (false, false) => {
                if to.bytes() == from.bytes() {
                    v
                } else if to.bytes() > from.bytes() {
                    if from.is_signed_int() {
                        self.builder.ins().sextend(tct, v)
                    } else {
                        self.builder.ins().uextend(tct, v)
                    }
                } else {
                    self.builder.ins().ireduce(tct, v)
                }
            }
            (false, true) => {
                if from.is_signed_int() {
                    self.builder.ins().fcvt_from_sint(tct, v)
                } else {
                    self.builder.ins().fcvt_from_uint(tct, v)
                }
            }
            // The wrap and the NaN fault are the interpreter's own function.
            (true, false) => {
                let bits = widen_to_i64(self.builder, v, from);
                let from_tag = self.builder.ins().iconst(types::I64, from as i64);
                let to_tag = self.builder.ins().iconst(types::I64, to as i64);
                let entry = crate::run::convert_float_to_int as *const () as usize;
                let whole = self.call_seed(entry, &[bits, from_tag, to_tag])?;
                narrow_from_i64(self.builder, whole, to)
            }
            (true, true) => {
                if to.bytes() > from.bytes() {
                    self.builder.ins().fpromote(tct, v)
                } else if to.bytes() < from.bytes() {
                    self.builder.ins().fdemote(tct, v)
                } else {
                    v
                }
            }
        })
    }

    /// A two-way branch on `cond`, each arm yielding a value of one agreed type,
    /// merged into one value; leaves the builder in the sealed merge block, so
    /// nesting composes. The shared spine of `if`, `and` and `or`.
    fn branch<T, E>(&mut self, cond: Value, then_arm: T, else_arm: E) -> Result<Value, CompileError>
    where
        T: FnOnce(&mut Self) -> Result<Value, CompileError>,
        E: FnOnce(&mut Self) -> Result<Value, CompileError>,
    {
        let then_b = self.builder.create_block();
        let else_b = self.builder.create_block();
        let merge_b = self.builder.create_block();

        self.builder.ins().brif(cond, then_b, &[], else_b, &[]);
        self.builder.seal_block(then_b);
        self.builder.seal_block(else_b);

        self.builder.switch_to_block(then_b);
        let then_v = then_arm(self)?;
        // The merge takes the arms' type, so `if` yields whatever width its branches do.
        let result =
            self.builder.append_block_param(merge_b, self.builder.func.dfg.value_type(then_v));
        self.builder.ins().jump(merge_b, &[then_v.into()]);

        self.builder.switch_to_block(else_b);
        let else_v = else_arm(self)?;
        self.builder.ins().jump(merge_b, &[else_v.into()]);

        self.builder.seal_block(merge_b);
        self.builder.switch_to_block(merge_b);
        Ok(result)
    }

    /// Each arm is lowered, then the places it frees at its end; the value an arm gives passes
    /// out to the innermost target, as the `if`'s run hands it on. A null arm runs nothing.
    ///
    /// # Safety
    /// `cond` and the arms must be null or valid dyads from the store, the ends held places.
    pub unsafe fn lower_if_given(
        &mut self,
        cond: DyadPtr,
        condition_ends: &'a [DyadPtr],
        [(then, then_ends), (els, else_ends)]: [(DyadPtr, &'a [DyadPtr]); 2],
    ) -> Result<(), CompileError> {
        let c = self.lower_condition(cond, condition_ends)?;
        let then_b = self.builder.create_block();
        let else_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.ins().brif(c, then_b, &[], else_b, &[]);
        self.builder.seal_block(then_b);
        self.builder.seal_block(else_b);
        for (block, arm, ends) in [(then_b, then, then_ends), (else_b, els, else_ends)] {
            self.builder.switch_to_block(block);
            self.lower_arm(arm, ends)?;
            self.builder.ins().jump(merge_b, &[]);
        }
        self.builder.seal_block(merge_b);
        self.builder.switch_to_block(merge_b);
        Ok(())
    }

    /// An `if`'s condition, which frees `ends` only when a `return` leaves it: the arms free
    /// them otherwise.
    ///
    /// # Safety
    /// `cond` must be a valid dyad from the store, `ends` held places.
    unsafe fn lower_condition(
        &mut self,
        cond: DyadPtr,
        ends: &'a [DyadPtr],
    ) -> Result<Value, CompileError> {
        let at = self.unwind.len();
        if !ends.is_empty() {
            self.unwind.push(Unwind::Ends(ends));
        }
        let c = self.lower(cond)?;
        self.unwind.truncate(at);
        Ok(c)
    }

    /// An arm and the places it frees at its end, or as a `return` leaves it or a value it gives
    /// passes out.
    ///
    /// # Safety
    /// `arm` must be null or a valid dyad from the store, `ends` held places.
    unsafe fn lower_arm(&mut self, arm: DyadPtr, ends: &'a [DyadPtr]) -> Result<(), CompileError> {
        let at = self.unwind.len();
        if !ends.is_empty() {
            self.unwind.push(Unwind::Ends(ends));
        }
        self.lower_given(arm)?;
        self.end_to(at)
    }

    /// `lower` lowered as a value: what it gives passes out to a target of its own, whose value
    /// is what was given, a zero where it fell through, unit where nothing could give.
    pub(crate) fn lower_as_value(
        &mut self,
        lower: impl FnOnce(&mut Self) -> Result<(), CompileError>,
    ) -> Result<Value, CompileError> {
        self.open_target();
        lower(self)?;
        Ok(self.close_target())
    }

    /// Lowers `step`, which runs again for as long as the word it gives is not 0; what it lowered
    /// last is reached by what follows.
    pub(crate) fn repeat(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<Value, CompileError>,
    ) -> Result<(), CompileError> {
        let again = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.ins().jump(again, &[]);
        self.builder.switch_to_block(again);
        let more = step(self)?;
        self.builder.ins().brif(more, again, &[], done, &[]);
        self.builder.seal_block(again);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        Ok(())
    }

    /// The header re-evaluates the condition, the body jumps back, and the header seals only
    /// after that back-edge exists; a value the body gives ends the loop and passes out to the
    /// innermost target.
    ///
    /// # Safety
    /// `cond`/`body` must be valid dyads from the store.
    pub unsafe fn lower_while(&mut self, cond: DyadPtr, body: DyadPtr) -> Result<(), CompileError> {
        let header = self.builder.create_block();
        let body_b = self.builder.create_block();
        let exit = self.builder.create_block();

        self.builder.ins().jump(header, &[]);
        self.builder.switch_to_block(header);
        let c = self.lower(cond)?;
        self.builder.ins().brif(c, body_b, &[], exit, &[]);
        self.builder.switch_to_block(body_b);
        self.builder.seal_block(body_b);
        self.lower_given(body)?;
        self.builder.ins().jump(header, &[]);
        self.builder.seal_block(header);
        self.builder.switch_to_block(exit);
        self.builder.seal_block(exit);
        Ok(())
    }

    /// The start goes into the counter, the end and step (default 1) are hoisted as SSA, a
    /// `step > 0` guard runs zero iterations otherwise, as interpreted; then read, compare
    /// `< end`, body, increment. A named counter is its binding's place; a nameless one
    /// (`var` null) is an SSA variable of this function. A value the body gives ends the loop
    /// and passes out to the innermost target.
    ///
    /// # Safety
    /// The parts must be valid dyads from the store; `step` may be null for the default.
    pub unsafe fn lower_for(
        &mut self,
        var: DyadPtr,
        start: DyadPtr,
        end: DyadPtr,
        step: DyadPtr,
        body: DyadPtr,
    ) -> Result<(), CompileError> {
        let Operand::Concrete(nt) = operand_of(self.types, start) else {
            return Err(CompileError::Internal("a loop's range is committed to one number type"));
        };
        let ct = nt.cranelift_type();
        let nameless = var.is_null().then(|| self.builder.declare_var(ct));

        let s = self.lower(start)?;
        self.write_counter(var, nameless, ct, s)?;
        let e = self.lower(end)?;
        let d = if !step.is_null() {
            self.lower(step)?
        } else if ct == types::F32 {
            self.builder.ins().f32const(1.0)
        } else if ct == types::F64 {
            self.builder.ins().f64const(1.0)
        } else {
            self.builder.ins().iconst(ct, 1)
        };

        let header = self.builder.create_block();
        let body_b = self.builder.create_block();
        let exit = self.builder.create_block();

        let pos = if nt.is_float() {
            let zero = if ct == types::F32 {
                self.builder.ins().f32const(0.0)
            } else {
                self.builder.ins().f64const(0.0)
            };
            self.fcmp(FloatCC::GreaterThan, d, zero)
        } else {
            let zero = self.builder.ins().iconst(ct, 0);
            let cc = if nt.is_signed_int() {
                IntCC::SignedGreaterThan
            } else {
                IntCC::UnsignedGreaterThan
            };
            self.icmp(cc, d, zero)
        };
        self.builder.ins().brif(pos, header, &[], exit, &[]);

        self.builder.switch_to_block(header);
        let v = self.read_counter(var, nameless, ct)?;
        let cond = if nt.is_float() {
            self.fcmp(FloatCC::LessThan, v, e)
        } else {
            let cc =
                if nt.is_signed_int() { IntCC::SignedLessThan } else { IntCC::UnsignedLessThan };
            self.icmp(cc, v, e)
        };
        self.builder.ins().brif(cond, body_b, &[], exit, &[]);

        self.builder.switch_to_block(body_b);
        self.builder.seal_block(body_b);
        self.lower_given(body)?;
        let v2 = self.read_counter(var, nameless, ct)?;
        let inc = if nt.is_float() {
            self.builder.ins().fadd(v2, d)
        } else {
            // A step past the counter's width ends the loop, as the
            // interpreter's checked add does.
            let (sum, overflow) = if nt.is_signed_int() {
                self.builder.ins().sadd_overflow(v2, d)
            } else {
                self.builder.ins().uadd_overflow(v2, d)
            };
            let step_b = self.builder.create_block();
            self.builder.ins().brif(overflow, exit, &[], step_b, &[]);
            self.builder.switch_to_block(step_b);
            self.builder.seal_block(step_b);
            sum
        };
        self.write_counter(var, nameless, ct, inc)?;
        self.builder.ins().jump(header, &[]);
        self.builder.seal_block(header);
        self.builder.switch_to_block(exit);
        self.builder.seal_block(exit);
        Ok(())
    }

    /// # Safety
    /// `var` must be null or a valid place node.
    unsafe fn read_counter(
        &mut self,
        var: DyadPtr,
        nameless: Option<Variable>,
        ct: types::Type,
    ) -> Result<Value, CompileError> {
        match nameless {
            Some(v) => Ok(self.builder.use_var(v)),
            None => self.read_place(var, ct),
        }
    }

    /// # Safety
    /// As [`Self::read_counter`].
    unsafe fn write_counter(
        &mut self,
        var: DyadPtr,
        nameless: Option<Variable>,
        ct: types::Type,
        value: Value,
    ) -> Result<(), CompileError> {
        match nameless {
            Some(v) => {
                self.builder.def_var(v, value);
                Ok(())
            }
            None => self.write_place(var, ct, value),
        }
    }

    /// `return X` leaves the function from wherever it stands, freeing `ends` last first, then
    /// what each scope, `if` and call it leaves ends as the `return` unwinds through it, and
    /// counting the call out as the epilogue does. What follows it is unreachable, so the
    /// value handed back to the enclosing lowering is a zero of `X`'s type.
    ///
    /// # Safety
    /// `value` must be a valid dyad from the store, `ends` held places.
    pub unsafe fn lower_return(
        &mut self,
        value: DyadPtr,
        ends: &[DyadPtr],
    ) -> Result<Value, CompileError> {
        let v = self.lower(value)?;
        for &place in ends.iter().rev() {
            crate::identities::drop_model::lower_end_held(self, place)?;
        }
        // The lowering after the jump still stands inside everything the `return` left.
        let open = self.unwind.keep(0);
        let left = self.end_to(0);
        self.unwind.restore(open);
        left?;
        let ret64 = match (self.ret_dest, self.ret) {
            (Some((dest, width)), _) => {
                self.copy_bytes(dest, v, width);
                dest
            }
            (None, Some(nt)) => widen_to_i64(self.builder, v, nt),
            (None, None) => self.builder.ins().iconst(types::I64, 0),
        };
        self.builder.ins().return_(&[ret64]);
        let after = self.builder.create_block();
        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
        Ok(match self.builder.func.dfg.value_type(v) {
            types::F32 => self.builder.ins().f32const(0.0),
            types::F64 => self.builder.ins().f64const(0.0),
            ty => self.builder.ins().iconst(ty, 0),
        })
    }

    /// Both sides run; a lowered `bool` is an `I32` `0` or `1`, so each bitwise operation is the
    /// logical one, and `a implies b` is `(a xor 1) or b`. A group, which no chooser made, has
    /// nothing to run.
    ///
    /// # Safety
    /// `node` must be a node of one of the logic words, `[lhs, rhs]`.
    pub(crate) unsafe fn lower_logic(
        &mut self,
        node: DyadPtr,
        op: LogicOp,
    ) -> Result<Value, CompileError> {
        if mint::operation_of(dyad::ty(node)).is_none() {
            return Err(CompileError::NotLowerable(node));
        }
        let (lhs, rhs) = operands(node);
        let a = self.lower(lhs)?;
        let b = self.lower(rhs)?;
        let ins = self.builder.ins();
        Ok(match op {
            LogicOp::And => ins.band(a, b),
            LogicOp::Or => ins.bor(a, b),
            LogicOp::Xor => ins.bxor(a, b),
            LogicOp::Implies => {
                let not_a = ins.bxor_imm(a, 1);
                self.builder.ins().bor(not_a, b)
            }
        })
    }

    /// A self-call is a direct `call` the JIT patches to this function; a callee
    /// with a `bcode` leaf is a `call_indirect` through the entry read from that
    /// leaf at the jump, or the interpreter when the entry is zero; a callee with
    /// no leaf is a jump into the interpreter. The argument block is
    /// laid out as the interpreter's: a record copied at its width, anything else
    /// widened into its container; `dest` is the slot a record result is copied
    /// into. The result narrows per the callee's return type. Compile order
    /// decides the call's shape, never whether it compiles. A call through a place reads the
    /// function the place holds at the jump, and its leaf with it.
    ///
    /// # Safety
    /// `callee` must be a `fn` node or a place of a signature, from the store, and `node` a node
    /// whose value is its null-terminated argument run; `dest` an address of the result's width.
    pub(crate) unsafe fn lower_call_into(
        &mut self,
        callee: DyadPtr,
        node: DyadPtr,
        dest: Option<Value>,
    ) -> Result<Value, CompileError> {
        let (_, output) = crate::identities::fn_mod::call_parts(self.types, callee)
            .ok_or(CompileError::NotLowerable(node))?;
        let ret = return_kind(self.types, output)?;
        let core = self.types;
        let args = crate::parse::null_terminated(dyad::value(node) as *const DyadPtr);
        if args.len() != by_copy::slots(core, callee).count() {
            return Err(CompileError::ArityMismatch);
        }
        let words = by_copy::words(core, callee);
        let dest = match by_copy::result_width(core, callee) {
            Some(_) => Some(dest.ok_or(CompileError::NotLowerable(node))?),
            None => None,
        };
        // A function a place holds may take the value it works on, which the place's signature
        // has no field for: the block keeps a word in front of the call's own for it.
        let front = usize::from(!crate::identities::meta::is_function(callee));
        // Each argument the call holds is ended at its end, or by a `return` in a later one.
        let held_from = self.unwind.len();
        let ran = self.ran_arguments(node);
        let argv = if front + words == 0 {
            self.builder.ins().iconst(self.ptr_ty, 0)
        } else {
            let slots: Vec<_> = by_copy::slots(core, callee).collect();
            let receiver = crate::identities::is_receiver(callee, 0);
            let given_ahead = ran.is_some();
            let block = ran.unwrap_or_else(|| self.argument_block(front + words));
            match dest {
                Some(dest) if front == 0 => {
                    self.builder.ins().stack_store(dest, block, 0);
                }
                // Through a place the word after the result's address is the value's, or the
                // result's where the held function takes none, and the call knows which at run.
                _ if front == 1 => {
                    let no_value = self.builder.ins().iconst(types::I64, 0);
                    let at = i32::from(dest.is_some()) * 8;
                    self.builder.ins().stack_store(no_value, block, at);
                }
                _ => {}
            }
            // A receiver that is a place is found last, as the interpreter finds it.
            let mut ahead = None;
            let in_turn = if given_ahead {
                0..usize::from(receiver)
            } else {
                if receiver && args.len() > 1 {
                    ahead = self.lower_ahead(args[0])?;
                }
                usize::from(ahead.is_some())..args.len()
            };
            let runs = crate::identities::run_body::runs(node);
            for i in in_turn {
                let arg = args[i];
                let lower = |lw: &mut Self| lw.lower_arg(&slots[i], arg, block, front);
                let held = || {
                    let t = dyad::ty(node);
                    crate::identities::start::read_outside(self.starts(), core, node, t, i)
                };
                let this = if runs && held().is_some_and(|held| !held.only_reads()) {
                    self.while_running(node, lower)?
                } else {
                    lower(self)?
                };
                if dyad::ty(arg) == core.hold_ {
                    let first = self.unwind.len() == held_from;
                    self.unwind.push(Unwind::Held { arg, this, first });
                }
            }
            if let Some(ahead) = ahead {
                self.with_ahead(&ahead, |lw| lw.lower_arg(&slots[0], args[0], block, front))?;
            }
            self.builder.ins().stack_addr(self.ptr_ty, block, (front * 8) as i32)
        };
        let argc = self.builder.ins().iconst(types::I64, words as i64);
        let ctx = self.ctx;
        // A waiting line may run under no other call: in the callee, or in a `free` it runs.
        let lists = crate::parse::fn_effect(callee) & (EFFECT_UNSEEN | EFFECT_ENDS) != 0;
        // Each call of machine code leaves at a fault it parked, as `call_seed` does.
        let r = if callee == self.self_fn {
            let f = self.node_addr(callee);
            let outer = lists.then(|| self.list_call(f, node));
            let fref = self.module.declare_func_in_func(self.func_id, &mut *self.builder.func);
            let inst = self.builder.ins().call(fref, &[ctx, argv, argc]);
            let r = self.builder.inst_results(inst)[0];
            self.unlist_call(outer);
            self.leave_at_fault()?;
            r
        } else if !crate::identities::meta::is_function(callee) {
            let fn_node = self.read_place(callee, types::I64)?;
            self.guard_non_null(fn_node, types::I64, |s| {
                let (argv, argc) = s.hand_value(fn_node, argv, argc, dest);
                let outer = Some(s.list_call(fn_node, node));
                let at = crate::dyad::PAYLOAD_OFFSET + (FN_BCODE * 8) as i64;
                let leaf = s.load_at(s.ptr_ty, fn_node, at);
                let zero = s.builder.ins().iconst(s.ptr_ty, 0);
                let has_leaf = s.icmp(IntCC::NotEqual, leaf, zero);
                let interpret = |s: &mut Self| s.interpret_call(fn_node, argc, argv, outer);
                s.branch(
                    has_leaf,
                    |s| {
                        let blob = s.builder.ins().iadd_imm(leaf, crate::dyad::PAYLOAD_OFFSET);
                        s.call_entry(blob, &[ctx, argv, argc], outer, interpret)
                    },
                    interpret,
                )
            })?
        } else {
            let fn_node = self.node_addr(callee);
            let outer = lists.then(|| self.list_call(fn_node, node));
            let interpret = |s: &mut Self| s.interpret_call(fn_node, argc, argv, outer);
            let bcode = *(dyad::value(callee) as *const DyadPtr).add(FN_BCODE);
            if bcode.is_null() {
                interpret(self)?
            } else {
                // Read at the jump, never baked: a recompile of the callee reaches
                // this caller, and a nulled entry sends it to the body-walk.
                let leaf = self.node_addr(bcode);
                let blob = self.builder.ins().iadd_imm(leaf, crate::dyad::PAYLOAD_OFFSET);
                self.call_entry(blob, &[ctx, argv, argc], outer, interpret)?
            }
        };
        self.end_to(held_from)?;
        Ok(match ret {
            Some(nt) => narrow_from_i64(self.builder, r, nt),
            None => self.const_i32(0),
        })
    }

    /// A stack slot for an argument block of `words` words.
    fn argument_block(&mut self, words: usize) -> StackSlot {
        self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (words * 8) as u32,
            3,
        ))
    }

    /// Lowers the argument `arg` into its `slot` of the argument block `block`, whose first
    /// `front` words are not the call's own: a record copied at its width, whose address there is
    /// given, anything else in its container, which is given.
    ///
    /// # Safety
    /// `slot` must be one of `block`'s and `arg` an argument of its type, from the store.
    unsafe fn lower_arg(
        &mut self,
        slot: &by_copy::Slot,
        arg: DyadPtr,
        block: StackSlot,
        front: usize,
    ) -> Result<Value, CompileError> {
        let at = ((front + slot.word) * 8) as i32;
        if let Some(width) = slot.width {
            let src = by_copy::lower_record_addr(self, arg)?;
            let dst = self.builder.ins().stack_addr(self.ptr_ty, block, at);
            self.copy_bytes(dst, src, width);
            return Ok(dst);
        }
        let v = self.lower(arg)?;
        let v = self.container(arg, v);
        self.builder.ins().stack_store(v, block, at);
        Ok(v)
    }

    /// Lowers what the path `receiver` runs before its place is found; `None`, and nothing
    /// lowered, where it is a value and no place.
    ///
    /// # Safety
    /// `receiver` must be a reduced dyad from the store.
    pub(crate) unsafe fn lower_ahead(
        &mut self,
        receiver: DyadPtr,
    ) -> Result<Option<Vec<(DyadPtr, Ran)>>, CompileError> {
        match self.path_of(receiver) {
            Some(path) => self.lower_steps(path.ahead).map(Some),
            None => Ok(None),
        }
    }

    /// # Safety
    /// As [`Self::lower_ahead`].
    unsafe fn path_of(&self, place: DyadPtr) -> Option<Path<crate::identities::read::Ahead>> {
        let ran = |node| {
            let node = self.types.through(node);
            self.ahead.iter().any(|(of, ran)| *of == node && matches!(ran, Ran::Value(_)))
        };
        let shows = |f| crate::parse::fn_effect(f) != 0;
        crate::identities::read::path_of(self.types, place, ran, shows)
    }

    /// [`crate::run::Runtime::run_steps`]' compiled half.
    ///
    /// # Safety
    /// `steps` must be what a path from the store runs before its place is found.
    unsafe fn lower_steps(
        &mut self,
        steps: Vec<crate::identities::read::Ahead>,
    ) -> Result<Vec<(DyadPtr, Ran)>, CompileError> {
        use crate::identities::read::Ahead;
        let mut ran = Vec::new();
        for step in steps {
            ran.push(match step {
                Ahead::Value(node) => (self.types.through(node), Ran::Value(self.lower(node)?)),
                Ahead::Arguments { call, finder } => {
                    if let Some(block) = self.ran_arguments(call) {
                        ran.push((call, Ran::Arguments(block)));
                        continue;
                    }
                    let args = crate::parse::null_terminated(dyad::value(call) as *const DyadPtr);
                    let given = by_copy::block(self.types, finder);
                    let block = self.argument_block(given.words);
                    let receivers = usize::from(given.receiver);
                    for (slot, &arg) in given.slots.iter().zip(args).skip(receivers) {
                        self.lower_arg(slot, arg, block, 0)?;
                    }
                    (call, Ran::Arguments(block))
                }
            });
        }
        Ok(ran)
    }

    /// [`crate::run::Runtime::run_path`]'s compiled half.
    ///
    /// # Safety
    /// As [`Self::lower_ahead`].
    pub(crate) unsafe fn lower_path(
        &mut self,
        place: DyadPtr,
    ) -> Result<Path<(DyadPtr, Ran)>, CompileError> {
        if let Some(path) = self.path_of(place) {
            return Ok(Path { ahead: self.lower_steps(path.ahead)?, once: path.once });
        }
        let value = crate::identities::scope::value_node(self.types, place);
        let ran = (self.types.through(value), Ran::Value(self.lower(value)?));
        Ok(Path { ahead: vec![ran], once: None })
    }

    /// [`crate::run::Runtime::run_once`]'s compiled half.
    ///
    /// # Safety
    /// `path` must come from [`Self::lower_path`].
    pub(crate) unsafe fn lower_once(
        &mut self,
        path: Path<(DyadPtr, Ran)>,
    ) -> Result<Vec<(DyadPtr, Ran)>, CompileError> {
        let Path { mut ahead, once } = path;
        if let Some((step, takes)) = once {
            let taken: Vec<_> = ahead.drain(takes).collect();
            // SAFETY: the step is a node of the path, from the store.
            let gave = self.with_ahead(&taken, |lw| unsafe { lw.lower(step) })?;
            ahead.push((self.types.through(step), Ran::Value(gave)));
        }
        Ok(ahead)
    }

    /// Lowers `find`, which finds the place whose path was lowered as `ahead`: each node of it takes
    /// what it gave then.
    pub(crate) fn with_ahead(
        &mut self,
        ahead: &[(DyadPtr, Ran)],
        find: impl FnOnce(&mut Self) -> Result<Value, CompileError>,
    ) -> Result<Value, CompileError> {
        let open = self.ahead.len();
        self.ahead.extend_from_slice(ahead);
        let found = find(self)?;
        debug_assert_eq!(self.ahead.len(), open, "a path's node was lowered twice");
        Ok(found)
    }

    /// Lowers `rest` while `value`, which gave `this`, is held by nothing yet: a fault in it ends
    /// that value.
    ///
    /// # Safety
    /// `value` must be a reduced dyad from the store whose value `this` is.
    pub(crate) unsafe fn holding(
        &mut self,
        value: DyadPtr,
        this: Value,
        rest: impl FnOnce(&mut Self) -> Result<Value, CompileError>,
    ) -> Result<Value, CompileError> {
        let at = self.unwind.len();
        self.unwind.push(Unwind::Held { arg: value, this, first: true });
        let given = rest(self)?;
        self.unwind.truncate(at);
        Ok(given)
    }

    /// Lowers each of `fields`, the writes of a new record of `t` at `record` in order, by `write`;
    /// a fault in one ends those before it.
    ///
    /// # Safety
    /// `t` must be the record type whose start `fields` are, and `record` a place for it.
    pub(crate) unsafe fn making<F>(
        &mut self,
        record: Value,
        t: DyadPtr,
        fields: &[F],
        write: impl Fn(&mut Self, &F) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        let at = self.unwind.len();
        for (made, field) in fields.iter().enumerate() {
            self.unwind.truncate(at);
            self.unwind.push(Unwind::Making { record, t, made });
            write(self, field)?;
        }
        self.unwind.truncate(at);
        Ok(())
    }

    /// The value `node` gave ahead, taken.
    fn ran_value(&mut self, node: DyadPtr) -> Option<Value> {
        let ran = |(of, ran): &(DyadPtr, Ran)| *of == node && matches!(ran, Ran::Value(_));
        let at = self.ahead.iter().position(ran)?;
        match self.ahead.remove(at).1 {
            Ran::Value(value) => Some(value),
            Ran::Arguments(_) => None,
        }
    }

    /// The argument block the finder's call `call` was given ahead, taken.
    fn ran_arguments(&mut self, call: DyadPtr) -> Option<StackSlot> {
        let ran = |(of, ran): &(DyadPtr, Ran)| *of == call && matches!(ran, Ran::Arguments(_));
        let at = self.ahead.iter().position(ran)?;
        match self.ahead.remove(at).1 {
            Ran::Arguments(block) => Some(block),
            Ran::Value(_) => None,
        }
    }

    /// The argument block and count a call through a place hands the function at `fn_node`:
    /// `argv` and `argc` as its signature lays them out, one word earlier and one longer where
    /// the function takes the value it works on ([`crate::parse::takes_value`]), its word
    /// holding no value, with the result's address `dest` stored first.
    fn hand_value(
        &mut self,
        fn_node: Value,
        argv: Value,
        argc: Value,
        dest: Option<Value>,
    ) -> (Value, Value) {
        let at = crate::dyad::PAYLOAD_OFFSET + (FN_RECEIVER * 8) as i64;
        let leaf = self.load_at(self.ptr_ty, fn_node, at);
        let takes = self.builder.ins().icmp_imm(IntCC::NotEqual, leaf, 0);
        let takes = self.builder.ins().uextend(types::I64, takes);
        let back = self.builder.ins().ishl_imm(takes, 3);
        let argv = self.builder.ins().isub(argv, back);
        let argc = self.builder.ins().iadd(argc, takes);
        if let Some(dest) = dest {
            self.builder.ins().store(self.flags, dest, argv, 0);
        }
        (argv, argc)
    }

    /// The function at `fn_node` run by the interpreter over the argument block; `outer` as
    /// [`Self::list_call`] gave it, where it listed the call.
    fn interpret_call(
        &mut self,
        fn_node: Value,
        argc: Value,
        argv: Value,
        outer: Option<Value>,
    ) -> Result<Value, CompileError> {
        let entry = match outer {
            Some(_) => crate::run::interpret_listed_call as *const () as usize,
            None => crate::run::interpret_call as *const () as usize,
        };
        self.call_seed_listed(entry, &[fn_node, argc, argv], outer)
    }

    /// A `call_indirect` with `args` through the entry the code blob at `blob` holds, or
    /// `interpret` when that entry is zero; `outer` as [`Self::interpret_call`] takes it.
    fn call_entry<I>(
        &mut self,
        blob: Value,
        args: &[Value; 3],
        outer: Option<Value>,
        interpret: I,
    ) -> Result<Value, CompileError>
    where
        I: FnOnce(&mut Self) -> Result<Value, CompileError>,
    {
        let entry_at = crate::identities::callable::ENTRY_OFF as i64;
        let entry = self.load_at(self.ptr_ty, blob, entry_at);
        let zero = self.builder.ins().iconst(self.ptr_ty, 0);
        let has_code = self.icmp(IntCC::NotEqual, entry, zero);
        self.branch(
            has_code,
            |s| {
                let mut sig = s.module.make_signature();
                sig.params.push(AbiParam::new(s.ptr_ty));
                sig.params.push(AbiParam::new(s.ptr_ty));
                sig.params.push(AbiParam::new(types::I64));
                sig.returns.push(AbiParam::new(types::I64));
                let sigref = s.builder.import_signature(sig);
                let inst = s.builder.ins().call_indirect(sigref, entry, args);
                let r = s.builder.inst_results(inst)[0];
                s.unlist_call(outer);
                s.leave_at_fault()?;
                Ok(r)
            },
            interpret,
        )
    }
}

/// A JIT-compiled function and the module owning its executable memory,
/// given back when the artifact drops.
pub struct Artifact {
    module: Option<JITModule>,
    ptr: *const u8,
}

impl Artifact {
    /// Call the compiled function with no arguments under `rt`; the raw `i64` container.
    ///
    /// # Safety
    /// The compiled function must be nullary and any host addresses it baked
    /// in must still be valid.
    pub unsafe fn call(&self, rt: &mut crate::run::Runtime) -> Result<i64, crate::run::RunError> {
        rt.call_compiled(self.ptr, &[])
    }
}

impl Drop for Artifact {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: the store drops an artifact only while no jump into machine
            // code is live, a test drops a nullary one after its calls, and nothing
            // jumps to `ptr` afterwards.
            unsafe { module.free_memory() };
        }
    }
}

/// Compile a function literal, install its machine code as a `callable` under
/// the `container-i64` convention in the node's `bcode` slot, and hand the
/// store the artifact: the entry stays valid until the store retires it.
///
/// # Safety
/// `fn_node` must be a valid function node from the store, and any storage its
/// body references must outlive every call of the installed code.
pub unsafe fn compile_fn(
    rt: &mut Runtime,
    lower: &LowerTable,
    fn_node: DyadPtr,
) -> Result<(), CompileError> {
    let Some(artifact) = compile_fn_body(rt, lower, fn_node)? else {
        return Ok(());
    };
    let types = rt.types();
    let bcode_slot = (dyad::value(fn_node) as *mut DyadPtr).add(FN_BCODE);
    if (*bcode_slot).is_null() {
        *bcode_slot =
            crate::identities::callable::mint(rt.store, types.callable_, 0, types.conv_container);
    }
    install(fn_node, artifact.ptr as usize);
    rt.store.install_artifact(fn_node, artifact);
    Ok(())
}

/// The entry goes into the leaf the `bcode` slot holds: every caller compiled so
/// far reads that leaf at the jump, so a recompile reaches them there.
///
/// # Safety
/// `fn_node` must be a fn node whose `bcode` slot holds a callable leaf.
unsafe fn install(fn_node: DyadPtr, entry: usize) {
    let leaf = *(dyad::value(fn_node) as *const DyadPtr).add(FN_BCODE);
    crate::identities::callable::install_entry(leaf, entry);
}

/// The shared work of [`compile_fn`] and [`compile_into`]: the body's machine
/// code, nothing minted or installed; `None` for a `native`, whose machine code is its
/// body. A compile is a build, so a body that may reach a `?` written in place of code
/// is refused (›`undefined`, `?`, `@void` and `native`‹ [[R135]]).
///
/// # Safety
/// As [`compile_fn`].
unsafe fn compile_fn_body(
    rt: &mut Runtime,
    lower: &LowerTable,
    fn_node: DyadPtr,
) -> Result<Option<Artifact>, CompileError> {
    let unknown = crate::parse::fn_unknown(fn_node);
    if !unknown.is_null() {
        let place = crate::identities::unwritten::place_of(unknown);
        return Err(CompileError::Unwritten(Box::new(place)));
    }
    let fields = dyad::value(fn_node) as *const DyadPtr;
    let body = *fields.add(FN_BODY);
    if body.is_null() {
        return Ok(None);
    }
    let ret = return_kind(rt.types(), *fields.add(FN_OUTPUT))?;
    compile_body(rt, lower, fn_node, body, ret).map(Some)
}

/// How the declared output travels in the container, as the interpreter's call carries it: not
/// at all for `void`, the word [`carry_of`](crate::identities::read::carry_of) gives for a
/// number, a pointer or a box, and the address of its bytes for a value carried by them.
///
/// # Safety
/// `out` must be a type node from the store.
pub(crate) unsafe fn return_kind(
    types: &Core,
    out: DyadPtr,
) -> Result<Option<NumType>, CompileError> {
    use crate::identities::read::{carry_of, type_under, Carry};
    if type_under(types, out).is_some_and(|t| is_void_type(t)) {
        return Ok(None);
    }
    match carry_of(types, out) {
        Some(Carry::Word(nt)) => Ok(Some(nt)),
        Some(Carry::Bytes(_)) => Ok(Some(NumType::I64)),
        None => Err(CompileError::NotLowerable(out)),
    }
}

/// `f.compile()`'s run half: compile the body and install the entry into the
/// function's `bcode` leaf, which is `code_leaf`, the callable the parser
/// pre-minted, when the function had none; the store takes the artifact and
/// retires the one before it.
///
/// # Safety
/// As [`compile_fn`]; `code_leaf` must be a callable value from the store.
pub(crate) unsafe fn compile_into(
    rt: &mut Runtime,
    lower: &LowerTable,
    fn_node: DyadPtr,
    code_leaf: DyadPtr,
) -> Result<(), CompileError> {
    let Some(artifact) = compile_fn_body(rt, lower, fn_node)? else {
        return Ok(());
    };
    let bcode_slot = (dyad::value(fn_node) as *mut DyadPtr).add(FN_BCODE);
    if (*bcode_slot).is_null() {
        *bcode_slot = code_leaf;
    }
    install(fn_node, artifact.ptr as usize);
    rt.store.install_artifact(fn_node, artifact);
    Ok(())
}

/// # Safety
/// See [`compile_body`].
pub unsafe fn compile_nullary_i32(
    rt: &mut Runtime,
    lower: &LowerTable,
    root: DyadPtr,
) -> Result<Artifact, CompileError> {
    // No self to recurse into; v1 bare expressions are i32 (or bool, physically i32).
    compile_body(rt, lower, std::ptr::null_mut(), root, Some(NumType::I32))
}

/// Compile `root` as the body of `self_fn`, each argument copied from the argument
/// block into the parameter's frame slot on entry, returning `ret` (`None` for
/// `-> void`, which yields unit).
///
/// # Safety
/// `root` must be a valid dyad tree from the store, and any variable storage its
/// leaves reference must outlive every call to the returned [`Artifact`] (the
/// addresses are baked into the code).
unsafe fn compile_body(
    rt: &mut Runtime,
    lower: &LowerTable,
    self_fn: DyadPtr,
    root: DyadPtr,
    ret: Option<NumType>,
) -> Result<Artifact, CompileError> {
    let depth = rt.depth();
    let compiled = unpanicked(|| {
        // Two passes: the first lowers into a discarded function, recording how
        // every frame place is used; the offsets used only as consistent scalars,
        // address never taken, promote to register variables on the real pass.
        // Nor does the discarded one start a line's variables at 0: how many a line needs is
        // what it counts.
        let mut stats = PlaceStats::default();
        let none = HashMap::new();
        build_pass(rt, lower, self_fn, root, ret, Some(&mut stats), &[], &none, false)?;
        let promote = stats.promotable();
        let held = &stats.held;
        let compiled = build_pass(rt, lower, self_fn, root, ret, None, &promote, held, true)?;
        Ok(compiled.expect("the finishing pass returns the artifact"))
    });
    compiled.inspect_err(|_| rt.back_to(depth))
}

/// What `work` gives, its panic a refusal: a translation may give what Cranelift ends the compile
/// over with a panic.
fn unpanicked<T>(work: impl FnOnce() -> Result<T, CompileError>) -> Result<T, CompileError> {
    guarded(work).unwrap_or_else(|panicked| Err(CompileError::Run(Box::new(panicked))))
}

/// The builder of a module for machine code of this computer's, with Cranelift's settings `also`
/// beside those every module has.
pub(crate) fn host_builder(
    also: &[(&str, &str)],
) -> Result<JITBuilder, Box<dyn std::error::Error>> {
    let mut flags = settings::builder();
    for (name, value) in
        [("use_colocated_libcalls", "false"), ("is_pic", "false")].iter().chain(also)
    {
        flags.set(name, value)?;
    }
    let isa = cranelift_native::builder()?.finish(settings::Flags::new(flags))?;
    Ok(JITBuilder::with_isa(isa, default_libcall_names()))
}

/// One pass of [`compile_body`]: analysis (`collect` set, `finish` false, the
/// function discarded) or the real build. `promote` lists the frame offsets to
/// place in register variables, with their types, `held` how many values each line holds.
///
/// # Safety
/// See [`compile_body`].
#[allow(clippy::too_many_arguments)]
unsafe fn build_pass(
    rt: &mut Runtime,
    lower: &LowerTable,
    self_fn: DyadPtr,
    root: DyadPtr,
    ret: Option<NumType>,
    mut collect: Option<&mut PlaceStats>,
    promote: &[(usize, types::Type)],
    held: &HashMap<DyadPtr, usize>,
    finish: bool,
) -> Result<Option<Artifact>, CompileError> {
    let types = rt.types();
    let mut module = JITModule::new(host_builder(&[]).map_err(cl)?);
    let ptr_ty = module.isa().pointer_type();
    let config = module.target_config();
    let mut ctx = module.make_context();
    // The one compiled signature, `(context, argv, argc) -> i64` (`crate::run::MachineFn`).
    ctx.func.signature.params.push(AbiParam::new(ptr_ty));
    ctx.func.signature.params.push(AbiParam::new(ptr_ty));
    ctx.func.signature.params.push(AbiParam::new(types::I64));
    ctx.func.signature.returns.push(AbiParam::new(types::I64));

    // Declared before the body lowers, so a self-call can reference its id.
    let func_id =
        module.declare_function("main", Linkage::Export, &ctx.func.signature).map_err(cl)?;

    let mut fctx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        // The stack guard's compiled half: the prologue has claimed this call's frame, and
        // under the run's limit the call parks the fault and leaves before its body runs.
        let run_ctx = builder.block_params(entry)[0];
        let limit_at = std::mem::offset_of!(crate::run::Context, stack_limit) as i32;
        let limit = builder.ins().load(ptr_ty, MemFlagsData::new(), run_ctx, limit_at);
        let sp = builder.ins().get_stack_pointer(ptr_ty);
        let over = builder.ins().icmp(IntCC::UnsignedLessThan, sp, limit);
        let fault = builder.create_block();
        let body_b = builder.create_block();
        builder.ins().brif(over, fault, &[], body_b, &[]);
        builder.switch_to_block(fault);
        builder.seal_block(fault);
        let mut park_sig = module.make_signature();
        park_sig.params.push(AbiParam::new(ptr_ty));
        park_sig.returns.push(AbiParam::new(types::I64));
        let park_sigref = builder.import_signature(park_sig);
        let park =
            builder.ins().iconst(ptr_ty, crate::run::park_too_deep as *const () as usize as i64);
        builder.ins().call_indirect(park_sigref, park, &[run_ctx]);
        let zero = builder.ins().iconst(types::I64, 0);
        builder.ins().return_(&[zero]);
        builder.switch_to_block(body_b);
        builder.seal_block(body_b);
        let faults_at = std::mem::offset_of!(crate::run::Context, faults) as i32;
        let faults_seen = builder.ins().load(types::I64, MemFlagsData::new(), run_ctx, faults_at);

        // The activation record, 8-byte aligned; one of no bytes still gives a local of a type
        // without fields its address.
        let frame_slot = (!self_fn.is_null()).then(|| {
            // Whole i64 words, so the zeroing below covers it.
            let size = (fn_frame_size(self_fn) as u32).next_multiple_of(8);
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                size,
                3,
            ));
            // Zeroed on entry as the interpreter zeroes its frame, so an
            // uninitialized declaration reads the same zero on both tiers.
            let zero = builder.ins().iconst(types::I64, 0);
            for off in (0..size).step_by(8) {
                builder.ins().stack_store(zero, slot, off as i32);
            }
            slot
        });

        // Promoted locals start at the zero of their type, the register form of
        // the zeroed frame; promoted parameters are defined from their arguments below.
        let slots: Vec<by_copy::Slot> =
            if self_fn.is_null() { Vec::new() } else { by_copy::slots(types, self_fn).collect() };
        let mut promoted: HashMap<usize, (Variable, types::Type)> = HashMap::new();
        for &(off, ct) in promote {
            let var = builder.declare_var(ct);
            promoted.insert(off, (var, ct));
            if slots.iter().any(|s| s.offset == off) {
                continue;
            }
            let zero = match ct {
                types::F32 => builder.ins().f32const(0.0),
                types::F64 => builder.ins().f64const(0.0),
                _ => builder.ins().iconst(ct, 0),
            };
            builder.def_var(var, zero);
        }

        // Each argument loads from `argv` and narrows to its declared scalar
        // type; a bare or type-valued parameter keeps the full container, and a
        // record is copied at its width into a slot that stays in memory.
        let argv = builder.block_params(entry)[1];
        let ret_dest = if self_fn.is_null() {
            None
        } else {
            by_copy::result_width(types, self_fn)
                .map(|width| (builder.ins().load(types::I64, MemFlagsData::new(), argv, 0), width))
        };
        for s in &slots {
            let (p, off) = (s.param, s.offset);
            let at = (s.word * 8) as i32;
            if let Some(width) = s.width {
                if let Some(stats) = collect.as_deref_mut() {
                    stats.dirty.push((off, width));
                }
                let slot = frame_slot.expect("parameters occupy the frame, so a frame slot exists");
                let dst = builder.ins().stack_addr(ptr_ty, slot, off as i32);
                let src = builder.ins().iadd_imm(argv, i64::from(at));
                emit_copy(&mut builder, config, MemFlagsData::new(), dst, src, width);
                continue;
            }
            let v = builder.ins().load(types::I64, MemFlagsData::new(), argv, at);
            let logos = crate::identities::hole::type_in(p);
            let scalar = crate::identities::numtype::is_scalar_type(logos);
            if let Some(&(var, _)) = promoted.get(&off) {
                let vn =
                    if scalar { narrow_from_i64(&mut builder, v, of_type_node(logos)) } else { v };
                builder.def_var(var, vn);
                continue;
            }
            let slot = frame_slot.expect("parameters occupy the frame, so a frame slot exists");
            if scalar {
                let vn = narrow_from_i64(&mut builder, v, of_type_node(logos));
                builder.ins().stack_store(vn, slot, off as i32);
            } else {
                let dst = builder.ins().stack_addr(ptr_ty, slot, off as i32);
                let src = builder.ins().iadd_imm(argv, i64::from(at));
                let width = s.own.min(size_of::<i64>());
                emit_copy(&mut builder, config, MemFlagsData::new(), dst, src, width);
            }
        }

        let value = {
            let mut lw = Lowerer {
                builder: &mut builder,
                lower,
                rt: (rt as *mut Runtime).cast(),
                failed: None,
                taken: HashMap::new(),
                ptr_ty,
                flags: MemFlagsData::new(),
                module: &mut module,
                func_id,
                types,
                self_fn,
                frame_slot,
                collect,
                promoted: &promoted,
                ret,
                ret_dest,
                ctx: run_ctx,
                faults_seen,
                running_slots: Vec::new(),
                listed: 0,
                unwind: Open::default(),
                exits: HashMap::new(),
                scopes: Vec::new(),
                owners: HashMap::new(),
                plans: Vec::new(),
                held,
                lines: Vec::new(),
                made: Vec::new(),
                targets: Vec::new(),
                ahead: Vec::new(),
            };
            // SAFETY: `root` is a valid dyad tree from the store, as [`compile_body`] requires.
            lw.lower_as_value(|lw| unsafe { lw.lower_given(root) })?
        };
        // The body's value widens back to the container, or is a record's address,
        // copied into the caller's slot; a `-> void` body ran for effect and returns unit.
        let ret64 = match (ret_dest, ret) {
            (Some((dest, width)), _) => {
                emit_copy(&mut builder, config, MemFlagsData::new(), dest, value, width);
                dest
            }
            (None, Some(nt)) => widen_to_i64(&mut builder, value, nt),
            (None, None) => builder.ins().iconst(types::I64, 0),
        };
        builder.ins().return_(&[ret64]);
        // A fault exit gains a jump from every step lowered after it, so it is sealed last.
        builder.seal_all_blocks();
        builder.finalize();
    }
    if !finish {
        // SAFETY: nothing was defined in this module, so no code points into it.
        unsafe { module.free_memory() };
        return Ok(None);
    }
    #[cfg(test)]
    INSTS_COMPILED.with(|n| {
        let layout = &ctx.func.layout;
        n.set(n.get() + layout.blocks().map(|b| layout.block_insts(b).count()).sum::<usize>());
    });
    module.define_function(func_id, &mut ctx).map_err(cl)?;
    module.clear_context(&mut ctx);
    module.finalize_definitions().map_err(cl)?;
    let ptr = module.get_finalized_function(func_id);

    Ok(Some(Artifact { module: Some(module), ptr }))
}

/// Whether `place` lies in a call's activation record, where its offset is what promotion keys on.
/// Whose call needs no asking here: [`Lowerer::addr_at_raw`] refuses a place of another function's
/// frame in the analysis pass, before any offset is promoted.
fn lies_in_a_frame(place: &Storage) -> bool {
    matches!(place.frame, Frame::Call(_))
}

/// The inverse of [`widen_to_i64`]: integers reduce to their width; floats
/// reinterpret the container's bits (`f64` the whole 64, `f32` the low 32).
pub(crate) fn narrow_from_i64(b: &mut FunctionBuilder, v: Value, nt: NumType) -> Value {
    match nt {
        NumType::F64 => b.ins().bitcast(types::F64, bitcast_flags(), v),
        NumType::F32 => {
            let bits = b.ins().ireduce(types::I32, v);
            b.ins().bitcast(types::F32, bitcast_flags(), bits)
        }
        _ => {
            let ct = nt.cranelift_type();
            if ct == types::I64 {
                v
            } else {
                b.ins().ireduce(ct, v)
            }
        }
    }
}

/// The most pieces [`emit_copy`] holds in registers: more would spill, which costs more than a
/// call of `memmove`.
const PIECES_HELD: usize = 14;

/// `width` bytes from `src` to `dst`, no alignment assumed. The two may share bytes, so every
/// load comes before the first store.
pub(crate) fn emit_copy(
    b: &mut FunctionBuilder,
    config: TargetFrontendConfig,
    flags: MemFlagsData,
    dst: Value,
    src: Value,
    width: usize,
) {
    if pieces(width).nth(PIECES_HELD).is_some() {
        let size = b.ins().iconst(config.pointer_type(), width as i64);
        b.call_memmove(config, dst, src, size);
        return;
    }
    let held: Vec<_> =
        pieces(width).map(|(ty, at)| (b.ins().load(ty, flags, src, at as i32), at)).collect();
    for (v, at) in held {
        b.ins().store(flags, v, dst, at as i32);
    }
}

/// `width` zero bytes `offset` past `dst`, widest stores first, no alignment assumed.
pub(crate) fn emit_zero(
    b: &mut FunctionBuilder,
    flags: MemFlagsData,
    dst: Value,
    offset: usize,
    width: usize,
) {
    for (ty, at) in pieces(width) {
        let zero = b.ins().iconst(ty, 0);
        b.ins().store(flags, zero, dst, (offset + at) as i32);
    }
}

/// The integers that cover `width` bytes, the widest first, each with its byte.
fn pieces(width: usize) -> impl Iterator<Item = (types::Type, usize)> {
    let mut end = 0;
    std::iter::from_fn(move || {
        let ty = [types::I64, types::I32, types::I16, types::I8]
            .into_iter()
            .find(|ty| ty.bytes() as usize <= width - end)?;
        end += ty.bytes() as usize;
        Some((ty, end - ty.bytes() as usize))
    })
}

/// Sign-extend signed integers, zero-extend unsigned, reinterpret float bits,
/// matching `read_scalar`.
pub(crate) fn widen_to_i64(b: &mut FunctionBuilder, v: Value, nt: NumType) -> Value {
    match nt {
        NumType::F64 => b.ins().bitcast(types::I64, bitcast_flags(), v),
        NumType::F32 => {
            let bits = b.ins().bitcast(types::I32, bitcast_flags(), v);
            b.ins().uextend(types::I64, bits)
        }
        _ if nt.cranelift_type() == types::I64 => v,
        _ if nt.is_signed_int() => b.ins().sextend(types::I64, v),
        _ => b.ins().uextend(types::I64, v),
    }
}

/// A same-size scalar reinterpret is byte-order independent, so a fixed
/// `Little` is correct on any host.
fn bitcast_flags() -> MemFlagsData {
    MemFlagsData::new().with_endianness(Endianness::Little)
}

fn cl<E: std::fmt::Display>(e: E) -> CompileError {
    CompileError::Cranelift(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::types::{F64, I16, I64, I8};
    use super::*;

    #[test]
    fn a_place_keeps_its_register_unless_something_else_uses_a_byte_of_it() {
        let registers = |uses: &[(usize, types::Type)], dirty: &[(usize, usize)]| {
            let mut stats = PlaceStats { dirty: dirty.to_vec(), ..PlaceStats::default() };
            uses.iter().for_each(|&(off, ct)| stats.record_use(off, ct));
            stats.promotable().iter().map(|&(off, _)| off).collect::<Vec<_>>()
        };
        let apart = [(0, I64), (8, I16), (10, I8), (16, F64), (0, I64)];
        assert_eq!(registers(&apart, &[]), [0, 8, 10, 16]);
        assert_eq!(registers(&apart, &[(10, 1), (24, 8), (4, 0)]), [0, 8, 16]);
        assert_eq!(registers(&apart, &[(4, 6)]), [10, 16]);
        assert_eq!(registers(&[(0, I64), (1, I8), (8, I8)], &[]), [8]);
        assert_eq!(registers(&[(0, I8), (0, I64), (6, I16), (8, I8)], &[]), [8]);
        // One long range reaches past the short one that follows it.
        assert_eq!(registers(&[(12, I8), (14, I8), (20, I8)], &[(0, 16), (2, 1)]), [20]);
    }
}
