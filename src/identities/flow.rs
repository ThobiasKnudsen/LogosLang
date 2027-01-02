// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What a line gives the scope it stands in, read where the program is written and run when it
//! runs: ›A scope's value is what it evaluates to, and `return` is an optional early exit from the
//! enclosing function‹ [[R207]]. A scope gives the value of the first of its lines that gives
//! one, and a value passes out through a block, an `if`'s arm and a loop's body standing as a
//! line.

use cranelift_codegen::ir::Value;

use super::drop_model::Ends;
use super::{dyad_place, numtype, read, scope};
use crate::compile::{CompileError, Lowerer};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::ParseError;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

/// How a line ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flow {
    /// Some path through it gives its scope a value.
    pub gives: bool,
    /// Some path through it ends with no value and goes on to the next line.
    pub falls: bool,
    /// Some path through it ends at a `?` written in place of code, which stands for any code:
    /// it may give, go on or leave.
    pub unwritten: bool,
}

impl Flow {
    pub(crate) const STATEMENT: Flow = Flow { gives: false, falls: true, unwritten: false };
    pub(crate) const VALUE: Flow = Flow { gives: true, falls: false, unwritten: false };
    /// A `return`, a raise or an `abort`: every path leaves.
    pub(crate) const LEAVES: Flow = Flow { gives: false, falls: false, unwritten: false };
    const UNWRITTEN: Flow = Flow { gives: false, falls: false, unwritten: true };

    /// Every path ends the scope, so a line written after it never runs.
    pub(crate) fn ends_scope(self) -> bool {
        !self.falls && !self.unwritten
    }

    /// The scope's value where the scope is used as one: refused where a path gives none.
    fn as_value(self) -> Result<(), ParseError> {
        match self {
            Flow { gives: false, unwritten: false, .. } => Err(ParseError::StatementAsValue),
            Flow { falls: true, .. } => Err(ParseError::EndsWithoutValue),
            _ => Ok(()),
        }
    }
}

/// Told each slot of a node that gives the value as itself, in line order, once each.
pub(crate) trait Given {
    fn value(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError>;

    /// Told each slot that holds a `?` written in place of code whose value no place has taken
    /// yet, so it has no type.
    fn unwritten(&mut self, _slot: *mut DyadPtr) -> Result<(), ParseError> {
        Ok(())
    }

    /// Told a closed block in place of its lines, where it has been read before: whether what
    /// the block keeps serves, so the walk does not go into it.
    fn kept(&mut self, _block: DyadPtr) -> Result<bool, ParseError> {
        Ok(false)
    }

    /// Whether it writes over the nodes that give the value, or over what they give, so what a
    /// block it goes into keeps no longer holds.
    fn writes(&self) -> bool {
        false
    }
}

impl<F: FnMut(*mut DyadPtr) -> Result<(), ParseError>> Given for F {
    fn value(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
        self(slot)
    }
}

/// How `node` ends as a line of a scope.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn of(types: &Core, node: DyadPtr) -> Flow {
    let mut node = node;
    flow_of(types, &mut node, None).unwrap_or(Flow::STATEMENT)
}

/// How the node in `slot` ends as a line, `given` told every node that gives its value. A
/// name stands for a value, never for lines, so a value passes out only through the nodes
/// written there.
///
/// # Safety
/// `slot` must hold null or a reduced dyad from the store, and stay valid, as every slot below
/// it, while the walk runs.
pub(crate) unsafe fn walk(
    types: &Core,
    slot: *mut DyadPtr,
    given: &mut dyn Given,
) -> Result<Flow, ParseError> {
    flow_of(types, slot, Some(given))
}

/// Whether a node of type `ty` always leaves where it runs: a `return`, a raise or an `abort`.
fn leaves(types: &Core, ty: DyadPtr) -> bool {
    ty == types.return_ || super::error::ends_run(types, ty)
}

#[cfg(test)]
thread_local! {
    /// How many nodes [`flow_of`] read on this thread.
    pub(crate) static FLOW_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`walk`]; with no `given`, or one what the block keeps serves ([`Given::kept`]), a closed
/// block's lines are read once and kept, never walked again (›Reading a program takes time in step
/// with its size; no walk runs once per path‹ [[R170]]).
///
/// # Safety
/// As [`walk`].
unsafe fn flow_of(
    types: &Core,
    slot: *mut DyadPtr,
    mut given: Option<&mut dyn Given>,
) -> Result<Flow, ParseError> {
    #[cfg(test)]
    FLOW_VISITS.with(|n| n.set(n.get() + 1));
    let node = *slot;
    if node.is_null() || is_prose(types, node) {
        return Ok(Flow::STATEMENT);
    }
    let ty = dyad::ty(node);
    if ty == types.unwritten.unwritten {
        // Landed, it gives a value of its place's type, which a further place lands as any.
        if let Some(given) = given {
            match super::unwritten::landed_type(types, node) {
                Some(_) => given.value(slot)?,
                None => given.unwritten(slot)?,
            }
        }
        return Ok(Flow::UNWRITTEN);
    }
    if leaves(types, ty) {
        return Ok(Flow::LEAVES);
    }
    match passing(types, node) {
        Some(Passing::Lines) => {
            if let Some(kept) = scope::kept_flow(node) {
                let serves = match given.as_mut() {
                    None => true,
                    Some(given) => given.kept(node)?,
                };
                if serves {
                    return Ok(kept);
                }
            }
            // Where the block's value moves out is read again once a given wrote its lines.
            let writes = given.as_ref().is_some_and(|g| g.writes());
            let moved = writes && scope::kept_moved(node).is_some();
            if writes {
                scope::forget_kept(node);
            }
            // A line after a `?` is read as after any line that goes on; the block ends as the
            // last line of its run it reaches ends.
            let mut flow = Flow::STATEMENT;
            for line in scope::run_slots(node) {
                if !(*line).is_null() && is_prose(types, *line) {
                    continue;
                }
                let line =
                    flow_of(types, line, given.as_mut().map(|g| &mut **g as &mut dyn Given))?;
                flow = Flow { gives: flow.gives || line.gives, ..line };
                if line.ends_scope() {
                    break;
                }
            }
            scope::keep_flow(node, flow);
            if moved {
                super::drop_model::keep_moved(types, node);
            }
            Ok(flow)
        }
        Some(Passing::Arms(then, els)) => {
            let then = flow_of(types, then, given.as_mut().map(|g| &mut **g as &mut dyn Given))?;
            let els = match els {
                Some(els) => flow_of(types, els, given)?,
                None => Flow::STATEMENT,
            };
            Ok(Flow {
                gives: then.gives || els.gives,
                falls: then.falls || els.falls,
                unwritten: then.unwritten || els.unwritten,
            })
        }
        Some(Passing::Body(body)) => {
            let body = flow_of(types, body, given)?;
            Ok(Flow { gives: body.gives, ..Flow::STATEMENT })
        }
        None if read::returns_nothing(types, node) => Ok(Flow::STATEMENT),
        None => {
            if let Some(given) = given {
                given.value(slot)?;
            }
            Ok(Flow::VALUE)
        }
    }
}

/// Prose, and a `defer`, which runs at the scope's end: no line of the scope's run.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn is_prose(types: &Core, node: DyadPtr) -> bool {
    let ty = dyad::ty(node);
    numtype::is_comment_type(ty) || ty == types.defer_
}

/// Where a node a value passes out through holds what gives it.
enum Passing {
    /// A block's lines, [`scope::run_slots`].
    Lines,
    /// An `if`'s arms; `None` for an `else` it does not have.
    Arms(*mut DyadPtr, Option<*mut DyadPtr>),
    /// A loop's body, which may end without running.
    Body(*mut DyadPtr),
}

type RunGiven = unsafe fn(&mut Runtime, DyadPtr) -> Result<Option<i64>, RunError>;
type LowerGiven = unsafe fn(&mut Lowerer, DyadPtr) -> Result<(), CompileError>;

/// A type whose nodes a value passes out through: where a node holds what gives it, and how it
/// runs and lowers as a line, handing that value on.
struct Passer {
    shape: unsafe fn(DyadPtr) -> Passing,
    run: RunGiven,
    lower: LowerGiven,
}

fn passer(types: &Core, ty: DyadPtr) -> Option<Passer> {
    unsafe fn lines(_: DyadPtr) -> Passing {
        Passing::Lines
    }
    unsafe fn arms(node: DyadPtr) -> Passing {
        let (then, els) = super::if_mod::arm_slots(node);
        Passing::Arms(then, (!(*els).is_null()).then_some(els))
    }
    unsafe fn for_body(node: DyadPtr) -> Passing {
        Passing::Body((dyad::value(node) as *mut DyadPtr).add(super::for_mod::BODY))
    }
    unsafe fn while_body(node: DyadPtr) -> Passing {
        Passing::Body((dyad::value(node) as *mut DyadPtr).add(super::while_mod::BODY))
    }
    let (shape, run, lower): (unsafe fn(DyadPtr) -> Passing, RunGiven, LowerGiven) =
        if ty == types.scope {
            (lines, scope::run_given, scope::lower_given)
        } else if ty == types.if_ {
            (arms, super::if_mod::run_given, super::if_mod::lower_given)
        } else if ty == types.for_ {
            (for_body, super::for_mod::run_given, super::for_mod::lower_given)
        } else if ty == types.while_ {
            (while_body, super::while_mod::run_given, super::while_mod::lower_given)
        } else {
            return None;
        };
    Some(Passer { shape, run, lower })
}

/// Whether a value passes out through `node`, a block, an `if` or a loop, rather than `node`
/// giving its own.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn passes_value(types: &Core, node: DyadPtr) -> bool {
    passer(types, dyad::ty(node)).is_some()
}

/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn passing(types: &Core, node: DyadPtr) -> Option<Passing> {
    passer(types, dyad::ty(node)).map(|p| (p.shape)(node))
}

/// The lines of the block `node` a value passes out of, each with its number, up to the one that
/// ends the scope: each that gives on some path, and the one that ends it, as a `return`.
///
/// # Safety
/// `node` must be a scope node from the store, its lines reduced dyads.
pub(crate) unsafe fn giving_lines(types: &Core, node: DyadPtr) -> Vec<(usize, DyadPtr)> {
    let mut giving = Vec::new();
    for (i, line) in scope::lines_run(node).enumerate() {
        let flow = of(types, line);
        if flow.gives || flow.ends_scope() {
            giving.push((i, line));
        }
        if flow.ends_scope() {
            break;
        }
    }
    giving
}

/// The type of the value a block, an `if` or a `?` written in place of code gives where it is
/// used as one, or why it gives none: an `if` needs its `else` and each arm a value, and a block a
/// value on every path that does not leave. Every node that gives it gives one type, and every one
/// makes its value or every one borrows one, as `if` arms do (›`if` reads its own right side‹).
///
/// # Safety
/// `node` must be a scope, `if` or `unwritten` node from the store.
pub(crate) unsafe fn value_type(types: &Core, node: DyadPtr) -> Result<DyadPtr, ParseError> {
    value_read(types, node)?.settled()
}

/// Each part of what `value` gives that gives a `dyad`, beside one of a known type, read at that
/// type and refused when it runs where the node it gives is of another (›A type known only when
/// the program runs still works; what needs it is parsed when its line runs‹ [[R377]], ›`if` reads
/// its own right side‹ [[R264]]). Any other value stands as it is.
///
/// # Safety
/// `value` must be a reduced dyad from the store that nothing has run.
pub(crate) unsafe fn land_parts(
    store: &mut Store,
    types: &Core,
    value: DyadPtr,
) -> Result<(), ParseError> {
    if !passes_value(types, value) {
        return Ok(());
    }
    let (_, Some(ValueRead { ty, ends, unlanded: true })) = given_read(types, value)? else {
        return Ok(());
    };
    // Beside a pointer a part borrows, another may borrow any: who owns it says nothing there.
    let ty = if ends == Ends::Borrowed && numtype::is_pointer_type(ty) {
        super::pointer::make_pointer_type(store, types, numtype::gated_pointee_of(ty))
            .map_err(ParseError::Run)?
    } else {
        ty
    };
    let mut at = value;
    rewrite_given(types, &mut at, &mut |part| dyad_place::read_exactly(store, types, part, ty))?;
    super::drop_model::settle(store, types, &mut at)
}

/// A value as one walk reads it, each node it passes through read once, so a chain of `else if`
/// arms reads in time in step with its length (›Reading a program takes time in step with its
/// size; no walk runs once per path‹).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ValueRead {
    pub ty: DyadPtr,
    /// Who owns it, as [`super::drop_model::ends_of`] reads it.
    pub ends: Ends,
    /// Some part gives a `dyad` where another gives a `ty`, so until [`land_parts`] lands it what
    /// runs may give a node's address.
    pub unlanded: bool,
}

impl ValueRead {
    /// Its type, where every part gives that type and every one makes it or every one borrows it.
    fn settled(self) -> Result<DyadPtr, ParseError> {
        match self {
            ValueRead { unlanded: true, .. } => Err(ParseError::ArmsDiffer),
            ValueRead { ends: Ends::Differ, .. } => Err(ParseError::ArmsMakeAndBorrow),
            ValueRead { ty, .. } => Ok(ty),
        }
    }

    /// What two parts of one value, an `if`'s arms or a block's lines, give together: `None` where
    /// they are of two known types.
    ///
    /// # Safety
    /// Both must have been read from nodes of the store.
    unsafe fn joined(self, types: &Core, other: Self) -> Option<Self> {
        let unlanded = self.unlanded || other.unlanded;
        if super::same_type(self.ty, other.ty) {
            return Some(ValueRead { ends: self.ends.with(other.ends), unlanded, ..self });
        }
        let known = match (self.ty == types.dyad_, other.ty == types.dyad_) {
            (true, false) => other,
            (false, true) => self,
            _ => return None,
        };
        dyad_place::holds_values_of(types, known.ty)
            .then_some(ValueRead { unlanded: true, ..known })
    }
}

/// # Safety
/// As [`value_type`].
unsafe fn value_read(types: &Core, node: DyadPtr) -> Result<ValueRead, ParseError> {
    if dyad::ty(node) == types.if_ {
        let (then, els) = super::if_mod::arm_slots(node);
        if (*els).is_null() {
            return Err(ParseError::MissingElse);
        }
        // An arm that gives nothing makes the `if` give nothing, whichever arm it is, so a
        // sibling arm's two types are no use of a value. An arm only a `?` gives may give either.
        let mut arms = Vec::with_capacity(2);
        let mut unwritten = 0;
        for arm in [*then, *els] {
            match arm_read(types, arm) {
                Ok(v) => arms.push(v),
                Err(ParseError::StatementAsValue) => return Err(ParseError::ArmGivesNothing),
                Err(ParseError::UnwrittenValue) => unwritten += 1,
                Err(ParseError::ArmsDiffer) => {}
                Err(e) => return Err(e),
            }
        }
        return match (&arms[..], unwritten) {
            ([a, b], _) => a.joined(types, *b).ok_or(ParseError::ArmsDiffer),
            ([a], 1) => Ok(*a),
            ([], 2) => Err(ParseError::UnwrittenValue),
            _ => Err(ParseError::ArmsDiffer),
        };
    }
    let (flow, read) = given_read(types, node)?;
    flow.as_value()?;
    read.ok_or(ParseError::UnwrittenValue)
}

/// What a line gives where nothing lands it, at a program's or a file's top level: every node
/// that gives its value one type, made alike or borrowed alike, as a block's, and no `T!`,
/// whose error nothing would read.
///
/// # Safety
/// `line` must be a reduced dyad from the store.
pub(crate) unsafe fn check_line_value(
    store: &mut Store,
    types: &Core,
    line: DyadPtr,
) -> Result<(), ParseError> {
    land_parts(store, types, line)?;
    if let (_, Some(value)) = given_read(types, line)? {
        value.settled()?;
    }
    dropped(types, line)
}

/// `value` given where nothing reads it, or held where a read may never reach it: refused where
/// a node that gives it gives a `T!`, whose error must be handled (›Target: errors are values
/// (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]).
///
/// # Safety
/// `value` must be a reduced dyad from the store.
pub(crate) unsafe fn dropped(types: &Core, value: DyadPtr) -> Result<(), ParseError> {
    let mut value = value;
    walk(types, &mut value, &mut |slot: *mut DyadPtr| {
        let node = *slot;
        let ty = read::output_type(types, node);
        match !types.is_hole(node) && super::union::fallible_members(types, ty).is_some() {
            true => Err(ParseError::FallibleUnread),
            false => Ok(()),
        }
    })
    .map(|_| ())
}

/// How `node` ends as a line, and the value its nodes that give one give together, `None` where
/// none does.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn given_read(types: &Core, node: DyadPtr) -> Result<(Flow, Option<ValueRead>), ParseError> {
    let block = dyad::ty(node) == types.scope;
    if block {
        if let (Some(flow), Some(kept)) = (scope::kept_flow(node), scope::kept_value(node)) {
            return Ok((flow, kept));
        }
    }
    let mut reads = Reads { types, of: node, seen: None, differ: false };
    let mut at = node;
    let flow = walk(types, &mut at, &mut reads)?;
    if reads.differ {
        return Err(ParseError::ArmsDiffer);
    }
    if block && scope::kept_flow(node).is_some() {
        scope::keep_value(node, reads.seen);
    }
    Ok((flow, reads.seen))
}

/// [`given_read`] as it goes: the value the nodes read so far give together.
struct Reads<'a> {
    types: &'a Core,
    /// The node read, whose lines it goes into.
    of: DyadPtr,
    seen: Option<ValueRead>,
    differ: bool,
}

impl Reads<'_> {
    fn add(&mut self, leaf: ValueRead) {
        let Some(seen) = self.seen else {
            self.seen = Some(leaf);
            return;
        };
        // SAFETY: what a read gives is typed by a type node from the store.
        match unsafe { seen.joined(self.types, leaf) } {
            Some(both) => self.seen = Some(both),
            None => self.differ = true,
        }
    }
}

impl Given for Reads<'_> {
    fn value(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
        // SAFETY: the walk hands on only a slot that holds a reduced dyad from the store.
        let leaf = unsafe { arm_read(self.types, *slot) }?;
        self.add(leaf);
        Ok(())
    }

    /// A block read alone gives one value of one type, which then stands for its nodes, read in
    /// the same order: where it does not, its nodes are read here, one at a time, as before.
    fn kept(&mut self, block: DyadPtr) -> Result<bool, ParseError> {
        if block == self.of {
            return Ok(false);
        }
        // SAFETY: the walk hands on only a closed block from the store.
        match unsafe { given_read(self.types, block) } {
            Ok((_, Some(v))) => {
                self.add(v);
                Ok(true)
            }
            Ok((_, None)) => Ok(true),
            Err(_) => Ok(false),
        }
    }
}

/// A node that gives a value as itself, or an arm of an `if` used as a value, read as a value: a
/// `return`, a raise or an `abort` gives none.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn arm_read(types: &Core, node: DyadPtr) -> Result<ValueRead, ParseError> {
    if !node.is_null() && types.storage_type(node).is_none() {
        let ty = dyad::ty(node);
        if ty == types.if_ || ty == types.scope {
            return value_read(types, node);
        }
        if leaves(types, ty) {
            return Err(ParseError::StatementAsValue);
        }
        if ty == types.unwritten.unwritten {
            let ty =
                super::unwritten::landed_type(types, node).ok_or(ParseError::UnwrittenValue)?;
            return Ok(ValueRead { ty, ends: Ends::Neither, unlanded: false });
        }
    }
    let ty = read::value_type(types, node)?;
    Ok(ValueRead { ty, ends: super::drop_model::ends_of(types, node), unlanded: false })
}

/// The value of the node in `slot` lands in a place of type `ty`: each `?` written in place of
/// code it may end at, and that no place has taken yet, gives a value of `ty` (›`undefined`, `?`,
/// `@void` and `native`‹ [[R135]]).
///
/// # Safety
/// As [`walk`]; `ty` must be a type node.
pub(crate) unsafe fn land_unwritten(types: &Core, slot: *mut DyadPtr, ty: DyadPtr) {
    struct Lands(DyadPtr);
    impl Given for Lands {
        fn value(&mut self, _: *mut DyadPtr) -> Result<(), ParseError> {
            Ok(())
        }
        fn unwritten(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
            // SAFETY: the walk hands on only a slot that holds a node `unwritten::build` made.
            unsafe { super::unwritten::land(*slot, self.0) };
            Ok(())
        }
        fn writes(&self) -> bool {
            true
        }
    }
    let _ = walk(types, slot, &mut Lands(ty));
}

/// The first `?` written in place of code that `node`'s value may end at, landed or not.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn first_unwritten(types: &Core, node: DyadPtr) -> Option<DyadPtr> {
    struct First<'a>(&'a Core, Option<DyadPtr>);
    impl Given for First<'_> {
        fn value(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
            // SAFETY: the walk hands on only a slot that holds a reduced dyad from the store.
            if unsafe { dyad::ty(*slot) } == self.0.unwritten.unwritten {
                self.unwritten(slot)?;
            }
            Ok(())
        }
        fn unwritten(&mut self, slot: *mut DyadPtr) -> Result<(), ParseError> {
            // SAFETY: as above.
            self.1.get_or_insert(unsafe { *slot });
            Ok(())
        }
    }
    let mut first = First(types, None);
    let mut at = node;
    let _ = walk(types, &mut at, &mut first);
    first.1
}

/// Writes over each node that gives the value of the node in `slot` what `leaf` makes of it.
///
/// # Safety
/// As [`walk`].
pub(crate) unsafe fn rewrite_given(
    types: &Core,
    slot: *mut DyadPtr,
    leaf: &mut dyn FnMut(DyadPtr) -> Result<DyadPtr, ParseError>,
) -> Result<Flow, ParseError> {
    struct Rewrites<'a>(&'a mut dyn FnMut(DyadPtr) -> Result<DyadPtr, ParseError>);
    impl Given for Rewrites<'_> {
        fn value(&mut self, at: *mut DyadPtr) -> Result<(), ParseError> {
            // SAFETY: the walk hands on only a slot that holds a reduced dyad from the store.
            unsafe { *at = (self.0)(*at)? };
            Ok(())
        }
        fn writes(&self) -> bool {
            true
        }
    }
    walk(types, slot, &mut Rewrites(leaf))
}

/// The type of the value `node` gives as a line, on the paths that give one, `void` where none
/// does.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn line_type(types: &Core, node: DyadPtr) -> DyadPtr {
    if !passes_value(types, node) {
        return read::output_type(types, node);
    }
    match given_read(types, node) {
        Ok((_, Some(value))) => super::gate::under(value.ty),
        _ => types.void_,
    }
}

/// The first node that gives `node`'s value as itself, which the echo reads the value's type
/// from; `node` itself where none does.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn first_given(types: &Core, node: DyadPtr) -> DyadPtr {
    let mut first = None;
    let mut at = node;
    let _ = walk(types, &mut at, &mut |slot: *mut DyadPtr| {
        first.get_or_insert(*slot);
        Ok(())
    });
    first.unwrap_or(node)
}

/// Whether a `return` stands in a line of `node` that runs, or in one of its arms or bodies.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn holds_return(types: &Core, node: DyadPtr) -> bool {
    if node.is_null() {
        return false;
    }
    if dyad::ty(node) == types.return_ {
        return true;
    }
    match passing(types, node) {
        Some(Passing::Lines) => scope::lines_run(node).any(|line| holds_return(types, line)),
        Some(Passing::Arms(then, els)) => {
            holds_return(types, *then) || els.is_some_and(|els| holds_return(types, *els))
        }
        Some(Passing::Body(body)) => holds_return(types, *body),
        None => false,
    }
}

/// Runs `node` as a line: the value it gives its scope, `None` where it goes on without one.
/// A block, an `if` and a loop give what a line inside them gave; any other node its own value
/// where it has one.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
pub(crate) unsafe fn run_line(rt: &mut Runtime, node: DyadPtr) -> Result<Option<i64>, RunError> {
    let types = rt.types();
    if node.is_null() || is_prose(types, node) {
        return Ok(None);
    }
    match passer(types, dyad::ty(node)) {
        Some(p) => rt.run_given(node, p.run),
        None => {
            let gives = read::output_type(types, node) != types.void_;
            if !gives && dyad::ty(node) == types.waiting.line {
                return super::waiting::run_unlanded(rt, node);
            }
            rt.run(node).map(|v| gives.then_some(v))
        }
    }
}

/// `value`, which a translation gave for the whole of `node`, passes out where some path through
/// `node` gives one and none goes on to the next line, and is dropped where some path goes on and
/// none gives one. Any other node is refused: the value does not say which path ran.
///
/// # Safety
/// `node` must be a reduced dyad from the store.
unsafe fn give_translated(
    lw: &mut Lowerer,
    node: DyadPtr,
    value: Value,
) -> Result<(), CompileError> {
    match of(lw.types(), node) {
        Flow { gives: false, falls: true, .. } => Ok(()),
        Flow { gives: true, falls: false, .. } => lw.give(value),
        _ => Err(super::cranelift::translate::a_path_gives_none()),
    }
}

/// [`run_line`]'s lowering: the value `node` gives passes out to the innermost target. A block,
/// an `if` or a loop whose value a line holds to its end is not lowered, its value passing out.
///
/// # Safety
/// `node` must be null or a reduced dyad from the store.
pub(crate) unsafe fn lower_line(lw: &mut Lowerer, node: DyadPtr) -> Result<(), CompileError> {
    let types = lw.types();
    if node.is_null() || is_prose(types, node) {
        return Ok(());
    }
    match passer(types, dyad::ty(node)) {
        Some(_) if lw.planned(node) => Err(CompileError::NotLowerable(node)),
        Some(p) => lw.translated(
            node,
            |lw, value| give_translated(lw, node, value),
            |lw| (p.lower)(lw, node),
        ),
        None => {
            let gives = read::output_type(types, node) != types.void_;
            let value = lw.lower(node)?;
            if gives {
                lw.give(value)?;
            }
            Ok(())
        }
    }
}
