// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Operands: the reading rule a constructor takes its cells through, the left side of
//! `=`, a prefix word's operand, and the capture and liveness checks on a name's use.

use super::bodies::OpenFn;
use super::facts::Fact;
use super::in_use::Moves;
use super::*;
use crate::binding::ends_written;
use crate::dyad;
use crate::identities::default::{Outside, Use};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(test)]
thread_local! {
    /// How many times [`Parser::standing`] read a group's members on this thread.
    pub(crate) static GROUP_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many times this thread asked whether a name that code read elsewhere uses is live.
    pub(crate) static NAMES_CHECKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the functions written into each place of a signature read, gathered as the writes are
/// read: a call through the place uses all of it (›A call is a use of every outer name the
/// callee's body reads‹ [[R71]]). One per run, so the REPL hands it from line to line. Each place
/// keeps what the functions written into it read and the places it runs what they hold through;
/// every name that may reach a call through a place lies no deeper than any place that may come
/// to run what it holds, so a place that is open reaches only open names.
#[derive(Debug, Default)]
pub struct PlaceFunctions {
    held: HashMap<DyadPtr, Held>,
    edges: HashSet<(DyadPtr, DyadPtr, bool)>,
    /// Each place a call went through, with the read through it of a name that has ended, as
    /// they stood at the [`ends_written`] stamp given.
    ended: RefCell<HashMap<DyadPtr, (u64, Option<KeptRead>)>>,
}

/// A read a place keeps: the place, and where in its list.
type KeptRead = (DyadPtr, usize);

#[derive(Debug)]
struct Held {
    /// Each name holding bytes that a function written here reads, once.
    reads: Vec<HeldRead>,
    names: HashSet<DyadPtr>,
    /// The places whose functions this one may come to run: written into it whole, or read by a
    /// function written into it.
    sources: Vec<DyadPtr>,
    /// The places that may come to run what this one holds, each once: written with it whole,
    /// `g = h` (`true`), or with a function that reads it.
    holders: Vec<(DyadPtr, bool)>,
    /// The least depth of this place and of every place that may come to run what it holds, with
    /// the place at that depth.
    shallow: (usize, DyadPtr),
    /// The greatest depth of a name that may reach a call through it, with that name.
    deep: Option<(usize, DyadPtr)>,
    /// The first `?` written in place of code that one of them may reach; null for none.
    unknown: DyadPtr,
    /// A function a parameter received was written here, or into a place written here whole.
    received: bool,
}

impl Held {
    fn new(place: DyadPtr, depth: usize) -> Self {
        Held {
            reads: Vec::new(),
            names: HashSet::new(),
            sources: Vec::new(),
            holders: Vec::new(),
            shallow: (depth, place),
            deep: None,
            unknown: std::ptr::null_mut(),
            received: false,
        }
    }
}

/// A name a function written into a place reads, with where that function was written, for a
/// refusal to name.
#[derive(Debug, Clone)]
struct HeldRead {
    name: DyadPtr,
    place: Rc<str>,
    function: Option<Rc<str>>,
    at: Rc<str>,
}

/// The deeper of two names that may reach a call, `a` where they lie as deep.
fn deeper(a: Option<(usize, DyadPtr)>, b: Option<(usize, DyadPtr)>) -> Option<(usize, DyadPtr)> {
    match (a, b) {
        (Some((d, _)), Some((e, _))) if e > d => b,
        (None, _) => b,
        _ => a,
    }
}

impl PlaceFunctions {
    /// Whether a function a parameter received was written into `place`, or into a place written
    /// into it whole.
    pub(crate) fn received(&self, place: DyadPtr) -> bool {
        self.held.get(&place).is_some_and(|held| held.received)
    }

    fn holds(&self, place: DyadPtr, name: DyadPtr) -> bool {
        self.held.get(&place).is_some_and(|held| held.names.contains(&name))
    }

    fn holders(&self, place: DyadPtr) -> &[(DyadPtr, bool)] {
        self.held.get(&place).map_or(&[], |held| held.holders.as_slice())
    }

    fn entry(&mut self, place: DyadPtr) -> &mut Held {
        self.held.get_mut(&place).expect("a place is entered at its first write or link")
    }

    /// A name at `deep` may reach a call through `place`, and so through every place that may
    /// come to run what it holds.
    fn deepen(&mut self, place: DyadPtr, deep: Option<(usize, DyadPtr)>) {
        let Some((depth, _)) = deep else { return };
        let mut through = vec![place];
        while let Some(p) = through.pop() {
            let held = self.entry(p);
            if held.deep.is_some_and(|(d, _)| d >= depth) {
                continue;
            }
            held.deep = deep;
            through.extend(held.holders.iter().map(|&(holder, _)| holder));
        }
    }

    /// A place at `shallow` may come to run what `place` holds, and so what every place `place`
    /// runs what another holds through holds.
    fn shallow_to(&mut self, place: DyadPtr, shallow: (usize, DyadPtr)) {
        let mut through = vec![place];
        while let Some(p) = through.pop() {
            let held = self.entry(p);
            if held.shallow.0 <= shallow.0 {
                continue;
            }
            held.shallow = shallow;
            through.extend(held.sources.iter().copied());
        }
    }

    /// A read, through `place` or a place it runs what another holds through, of a name that is
    /// dead or has a path ended. Each answer stands until a name dies or lives again; one that
    /// finds none answers for every place its walk passed: stand-in for #1042.
    ///
    /// # Safety
    /// Every name a place keeps must be a binding dyad from the store.
    unsafe fn ended_read(&self, place: DyadPtr) -> Option<&HeldRead> {
        let stamp = ends_written();
        let mut known = self.ended.borrow_mut();
        let judged = |known: &HashMap<_, (u64, _)>, p| {
            known.get(&p).filter(|(at, _)| *at == stamp).map(|&(_, read)| read)
        };
        let found = match judged(&known, place) {
            Some(read) => read,
            None => {
                let (mut through, mut seen) = (vec![place], HashSet::from([place]));
                let mut found = None;
                while let Some(p) = through.pop() {
                    match judged(&known, p) {
                        Some(None) => continue,
                        Some(Some(read)) => {
                            found = Some(read);
                            break;
                        }
                        None => {}
                    }
                    let Some(held) = self.held.get(&p) else { continue };
                    // SAFETY: the caller's contract.
                    let ended =
                        |b| unsafe { Binding::read(b).is_dead() || Binding::has_ended_path(b) };
                    if let Some(i) = held.reads.iter().position(|r| ended(r.name)) {
                        found = Some((p, i));
                        break;
                    }
                    through.extend(held.sources.iter().copied().filter(|&s| seen.insert(s)));
                }
                if found.is_none() {
                    known.extend(seen.into_iter().map(|p| (p, (stamp, None))));
                } else {
                    known.insert(place, (stamp, found));
                }
                found
            }
        };
        found.map(|(p, i)| &self.held[&p].reads[i])
    }
}

/// What a point where the parse needs a value finds before it in its line, once the pass has
/// tried to run it first.
pub(super) enum Before {
    /// Everything before it has run.
    Ran,
    /// A part that runs and cannot run first yet stands in the line being parsed of the open
    /// scope at this depth, and nothing ran.
    Waits(usize),
}

/// Items of a line standing beside each other, which an operator not built yet may take
/// together: how many hold a group, how many run, how many do more when they run than read a
/// place, and how many groups do.
#[derive(Default, Clone, Copy)]
struct Beside {
    groups: usize,
    runs: usize,
    acts: usize,
    groups_acting: usize,
}

impl Beside {
    /// An item; one that acts runs.
    fn add(&mut self, group: bool, runs: bool, acts: bool) {
        self.groups += usize::from(group);
        self.runs += usize::from(runs);
        self.acts += usize::from(acts);
        self.groups_acting += usize::from(group && acts);
    }

    /// A group stands among them beside another item that runs, and one of the two acts: a place
    /// read once gives what it gives read once per member, unless something beside it acts.
    fn clash(&self) -> bool {
        let acting_beside_group = self.acts > 0
            && self.groups > 0
            && (self.acts, self.groups, self.groups_acting) != (1, 1, 1);
        acting_beside_group || (self.groups_acting > 0 && self.runs > 1)
    }
}

/// Who takes the operands [`Parser::operands`] reads, which decides what a side that is no value
/// is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taker {
    /// A built-in operation, which refuses it where it stands, saying why.
    Operation,
    /// `==` or `!=`, an operation that takes a side compared with `?` as it stands where that
    /// side's places hold `?` (›`?` is one value, the unknown; `key := T ?` declares without a
    /// value‹ [[R103]]), not read through.
    Equality,
    /// A parse written in Logos, handed it to decide itself (›A `tape[k]` read past the lexed
    /// frontier lexes on demand for every constructor‹ [[R231]]): a spelling no live name has as
    /// its `unknown_name` node, a side that gives nothing as the tape's `void` node.
    Parse,
    /// `is` asking an attribute of its left side, which it reads as a path and uses no value of
    /// (›`x is c` is membership‹ [[R281]], ›Reading a path runs nothing‹ [[R273]]): a side that
    /// gives nothing stands as the node it is.
    Path,
}

/// What a running constructor reads of a cell of its tape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TapeRead {
    /// The cell, `tape[k]`: a name in it read as every reader of an operand reads one.
    Cell,
    /// The node whose own type `tape[k]:type` is: the name read as for `Cell`, a `dyad` read
    /// through to the node it holds.
    Type,
    /// The type `type tape[k]` takes: the one the name names now, a `type` place read for what it
    /// holds ([`Parser::type_known_now`]).
    Named,
    /// The node whose type `tape[k]:gives` is what it gives: the cell, a bracket too, read as an
    /// operation reads its operand.
    Gives,
}

/// What a cell standing on the line being parsed, before a point where the parse needs a value,
/// runs there as (›The pass runs only as far as it must, in order, and never twice‹ [[R288]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// A read of a place that does not stand for its place ([`Parser::standing`]): it runs
    /// first, and stands for what the place holds, which the place keeps.
    Read,
    /// A node that runs, or a bracket's scope, which runs its lines: it runs first, and what it
    /// makes is its line's.
    Runs,
}

/// Whether a value of type `ty` has an end of its own kept where it lives, which a read hands on
/// rather than copies: a record whose body fills `free`, an owning pointer, a record holding
/// either. A `dyad`'s is the node it holds, known once the place is read.
///
/// # Safety
/// `ty` must be null or a valid dyad from the store.
unsafe fn ends_where_it_lives(types: &Core, ty: DyadPtr) -> bool {
    use crate::identities::drop_model::{teardown_of_type, Teardown};
    !matches!(teardown_of_type(types, ty), Teardown::Nothing | Teardown::Dyad)
}

impl<'a> Parser<'a> {
    /// `fn`'s constructor claims it so a recursive self-call inside the body
    /// resolves the published signature.
    pub(crate) fn take_pending_binding(&mut self) -> DyadPtr {
        std::mem::replace(&mut self.cx.pending_binding, std::ptr::null_mut())
    }

    /// `fn`'s constructor suppresses the handoff around a literal that does
    /// not open its expression, so a grouped literal deeper in the same
    /// declaration can still claim it.
    pub(crate) fn restore_pending_binding(&mut self, pending: DyadPtr) {
        self.cx.pending_binding = pending;
    }

    /// A reduced dyad, or a token that does not extend: a resolved operand, a bracket held for
    /// the word that takes it, or a fresh name in waiting. A pending extender token is not an
    /// operand.
    pub(crate) fn is_operand_cell(&self, cell: &Cell) -> bool {
        match cell {
            c if c.constructed || c.held.is_some() => true,
            // A resolved token is an operand only when nothing would construct
            // it and it is not a bare delimiter, which no operator takes.
            c => {
                let id = self.cell_identity(c);
                self.ctor_of(id).is_none() && !self.is_delimiter(id)
            }
        }
    }

    /// Whether a reader to the cell's left takes it as a built value: an operand that is no fresh
    /// name, or a value that stands unbuilt only to wake its type's parse, such as a call's result,
    /// which reaches the reader as a name holding it does (›A name of a type with an instances'
    /// `parse` wakes it, as the instance does, and so does any expression of the type‹ [[R230]],
    /// ›A `tape[k]` read past the lexed frontier lexes on demand for every constructor‹ [[R231]]).
    pub(crate) fn reads_built(&self, cell: &Cell) -> bool {
        let types = self.types;
        !cell.is_fresh(types)
            && (self.is_operand_cell(cell)
                || (cell.binding(types).is_null() && self.wakes(cell.value(types), true)))
    }

    /// An identity whose record is a parse-only token, of which no value exists: `)`, `,`, `->`,
    /// `else`, `in`, `..`, read by the constructs that spell them, and words such as `lossy`.
    /// Never an operand, and never a type.
    pub(super) fn is_delimiter(&self, id: DyadPtr) -> bool {
        // SAFETY: `id` is null or a resolved identity from the store.
        unsafe {
            !id.is_null()
                && crate::identities::meta::kind_of(id) == Some(crate::identities::meta::TOKEN_TAG)
        }
    }

    /// A comment `#` built: value rules read through it (›Text literals are plain values; `#`
    /// is the one comment constructor‹ [[R160]]).
    pub(super) fn is_comment_cell(&self, cell: &Cell) -> bool {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        cell.constructed
            && !cell.value(self.types).is_null()
            && unsafe { dyad::ty(cell.value(self.types)) } == self.types.comment_
    }

    /// Whether the side read now is one that `if`, `while` or `for` takes its first node from,
    /// building its arm after it: a condition, or a `for` range (›Every identity has a
    /// `parse_rank`, and `(` works in two steps‹ [[R259]]).
    pub(super) fn reads_first_node(&self) -> bool {
        matches!(self.cx.lex_mode, Some(RightSide::Condition | RightSide::Range))
    }

    /// Whether an `if` or `while` condition, or a `for` range, ends before `next` (DESIGN
    /// ›Expressions are self-delimiting‹): it is the first complete expression,
    /// so it ends once complete at a token that does not read to its left. It is
    /// complete when it ends in a value, or in identities that could still read
    /// a right side but stand right of a comparison, where they are the compared
    /// value; those still take a value word (`x == i32 1`), and a `(` there is
    /// the body. The identity left of a `(` decides whose it is (DESIGN ›`X (…)`
    /// is one spelling‹): a value with a constructor is applied to it, so
    /// `1 == f(x)` is complete only after the call, while a type is the compared value.
    /// A comment is read through, on the tape and next, so `# «a» true` is complete only at
    /// `true` and `5 * 2 # «c» == 10` only after `10`.
    /// `next` is `None` for a `(` a bracket reader peeks at unlexed.
    pub(super) fn condition_ends(&self, tape: &ParsingTape, next: Option<&Cell>) -> bool {
        let id = next.map_or(self.types.open_, |c| self.cell_identity(c));
        let open = id == self.types.open_;
        if id == self.types.hash_ || next.is_some_and(|c| self.is_comment_cell(c)) {
            return false;
        }
        if !open && next.is_some_and(|c| !c.constructed) && self.reads_left(id) {
            return false;
        }
        let cells: Vec<Cell> =
            tape.iter().map(|(_, c)| *c).filter(|c| !self.is_comment_cell(c)).collect();
        let Some(last) = cells.last() else { return false };
        // A member is its spelling, never the identity it spells: `x:type` ends a value;
        // stand-in for #500.
        let member = cells.len() > 1 && self.is_unbuilt_tight_read(&cells[cells.len() - 2]);
        if member || self.ends_value(last) {
            return true;
        }
        if open && self.applied_to_bracket(last) {
            return false;
        }
        // A type by its rank, stand-in for #286.
        let by_rank = |rank: f64| {
            use crate::identities::meta::prec;
            rank == prec::ONE_RANK || rank > prec::POINTER_TYPE
        };
        // The attribute words by a list, stand-in for #286.
        let attribute = |c: &Cell| {
            let id = self.cell_identity(c);
            self.is_gate_word(id) || id == self.types.offset
        };
        let readers = cells
            .iter()
            .rev()
            .take_while(|c| {
                let id = self.cell_identity(c);
                !c.constructed
                    && !self.ends_value(c)
                    && by_rank(self.precedence_of_cell(id))
                    && (!self.is_delimiter(id) || attribute(c))
            })
            .count();
        let Some(before) = cells.len().checked_sub(readers + 1).map(|k| cells[k]) else {
            return false;
        };
        // Right of `is` an attribute word takes nothing (›`x is c` is membership‹ [[R281]]).
        let asks = self.cell_identity(&before) == self.types.is_;
        if !asks && cells[cells.len() - readers..].iter().any(attribute) {
            return false;
        }
        readers > 0
            && !before.constructed
            && self.compares(self.cell_identity(&before))
            && (open || next.is_some_and(|c| !self.is_value_word(c, id)))
    }

    /// A value, not a type, that has a constructor: a fn value or an instance,
    /// which takes a `(` after it as its call.
    fn applied_to_bracket(&self, cell: &Cell) -> bool {
        let id = self.cell_identity(cell);
        // SAFETY: `id` is null or a resolved identity from the store.
        !cell.constructed
            && !id.is_null()
            && unsafe { dyad::ty(id) } != self.types.type_
            && self.ctor_of(id).is_some()
    }

    /// An infix ranked among the comparisons: its operands may be any value, types included, and
    /// a type standing right of it is a whole operand, where right of `+` it must still read its
    /// bracket. The rank is a stand-in for #500: whether the result is `bool` is known only once
    /// built.
    fn compares(&self, id: DyadPtr) -> bool {
        use crate::identities::meta::prec;
        self.ctor_of(id).is_some()
            && self.reads_left(id)
            && self.precedence_of_cell(id) == prec::COMPARE
    }

    /// An infix that reads a value on each side, `+` or `==`, whose operands `binary_operands`
    /// reads through. By its rank, stand-in for #286.
    pub(super) fn is_value_infix(&self, id: DyadPtr) -> bool {
        use crate::identities::meta::prec;
        let rank = self.precedence_of_cell(id);
        self.ctor_of(id).is_some()
            && self.reads_left(id)
            && !self.is_delimiter(id)
            && (prec::OR..=prec::MULTIPLICATIVE).contains(&rank)
    }

    /// Whether the word at the center finds a right side to consume (›`parse_rank` and
    /// `associativity` are data, and the only triggers‹ [[R215]]). Its rank says where that side
    /// is: a word built as it is discovered reads the source after it, so only at discovery with
    /// nothing lexed after it; a word of a later rank reads the cell to its right, or, with none
    /// lexed there yet, the token the lexer gives next. It finds none at a boundary, at an operator
    /// still to be built that reads to its left, or at a `(` that is the body of a complete `if` or
    /// `while` condition, and then declines, standing as its own value (›A constructor's outcome
    /// is read off its own node; no holding, no re-invocation‹ [[R261]]).
    pub(crate) fn finds_right_side(&mut self, tape: &ParsingTape) -> bool {
        use crate::identities::meta::prec;
        if self.precedence_of_cell(self.cx.reader) >= prec::OPEN {
            if !self.at_frontier(tape) {
                return false;
            }
        } else if tape.at(1).is_some() {
            return tape.in_reach(1).is_some_and(|cell| {
                cell.constructed
                    || cell.held.is_some()
                    || !self.is_left_reader(self.cell_identity(cell))
            });
        } else if tape.sealed {
            return false;
        }
        match self.peek_start() {
            None => false,
            Some(None) => true,
            Some(Some(id)) if id == self.types.open_ => {
                !(self.reads_first_node() && self.condition_ends(tape, None))
            }
            Some(Some(id)) => self.boundary_of(id).is_none() && !self.is_left_reader(id),
        }
    }

    /// Whether a word built as it is discovered may read the source after it: at discovery, with
    /// nothing lexed after it.
    pub(crate) fn at_frontier(&self, tape: &ParsingTape) -> bool {
        self.cx.discovering && tape.at(1).is_none()
    }

    /// An operator that reads to its left: one with a constructor whose record takes the value
    /// there.
    pub(super) fn is_left_reader(&self, id: DyadPtr) -> bool {
        self.ctor_of(id).is_some() && self.reads_left(id)
    }

    /// Whether a bracket reader takes the `(` at the cursor: a right side it finds that opens with
    /// its bracket.
    pub(crate) fn reads_own_bracket(&mut self, tape: &ParsingTape) -> bool {
        self.finds_right_side(tape) && self.at_open()
    }

    /// An operand, or `?`, which reads only to its left.
    fn ends_value(&self, cell: &Cell) -> bool {
        self.is_operand_cell(cell)
            || (!cell.constructed && self.cell_identity(cell) == self.types.unknown)
    }

    /// Whether `id` takes what stands to its left, as its record says: an infix operator's first
    /// operand or a token's first side (`..`, `.`, `in`) is `lhs`. A quote, a `(`, a gate word or
    /// `else` names none, so it starts what follows it. `None` for a type, whose `parse` written in
    /// Logos the record says nothing of.
    pub(super) fn takes_left(&self, id: DyadPtr) -> Option<bool> {
        use crate::identities::meta;
        // An operation written in Logos reads to its left as the native version whose name it
        // took: stand-in for #500.
        let id = self.types.native_of(id).unwrap_or(id);
        // SAFETY: `id` is null or a resolved identity; roles are read only off an operand or
        // token record.
        unsafe {
            let head = self.identity_head(id)?;
            (meta::kind_of(head) != Some(meta::RECORD_TAG)).then(|| meta::takes_lhs(head))
        }
    }

    /// [`Self::takes_left`], a type taken to read to its left where its first field is `lhs`:
    /// stand-in for #500.
    pub(super) fn reads_left(&self, id: DyadPtr) -> bool {
        use crate::identities::meta;
        self.takes_left(id).unwrap_or_else(|| {
            let id = self.types.native_of(id).unwrap_or(id);
            // SAFETY: `id` is null or a resolved identity, whose record is a type's where
            // `takes_left` gave nothing for it.
            unsafe {
                self.identity_head(id).is_some_and(|h| {
                    let fields = meta::record_fields_of(h);
                    let first = if fields.is_null() {
                        None
                    } else {
                        crate::identities::array::items(fields).first().copied()
                    };
                    let mut scope = ScopeStack::new();
                    scope.push(meta::record_scope_of(h));
                    first.is_some_and(|f| {
                        scope.resolve(self.trie, "lhs").is_ok_and(|r| r.identity == f)
                    })
                })
            }
        })
    }

    /// A literal, a plain name, a data type, or a gate word, which gates the value after it: what
    /// a type standing to its left may take as its value.
    fn is_value_word(&self, cell: &Cell, id: DyadPtr) -> bool {
        use crate::identities::meta;
        if cell.constructed || self.is_operand_cell(cell) || self.is_gate_word(id) {
            return true;
        }
        if self.precedence_of_cell(id) == meta::prec::LITERAL {
            return true;
        }
        // SAFETY: `id` is null or a resolved identity from the store.
        unsafe {
            self.identity_head(id).is_some_and(|h| {
                !matches!(
                    meta::kind_of(h),
                    Some(meta::TUPLE_TAG | meta::LIST_TAG | meta::TOKEN_TAG)
                )
            })
        }
    }

    /// A cell as a constructor's operand: [`Self::as_use`], a `dyad` name read for the node it
    /// holds where the pass runs its line ([`Self::held_read`]).
    pub(crate) fn as_operand(&mut self, cell: Cell) -> Result<DyadPtr, ParseError> {
        self.as_operand_named(cell).map(|(operand, _)| operand)
    }

    /// [`Self::as_operand`], and the `dyad` name it was read from where it is the node the name
    /// holds ([`Cell::held_name`]).
    pub(crate) fn as_operand_named(
        &mut self,
        cell: Cell,
    ) -> Result<(DyadPtr, Option<DyadPtr>), ParseError> {
        let operand = self.as_use(cell)?;
        Ok(match self.held_read(cell)? {
            Some(held) => (held, Some(operand)),
            None => (operand, None),
        })
    }

    /// What a read of the `dyad` name `cell` spells gives where the pass runs its line, the node
    /// it holds ([`Self::held_value`]), as a read of its value goes through it (›A `dyad ?` place
    /// is transparent: a placeholder for a new node of any type‹ [[R293]]); `None` for any other
    /// cell, and where the pass does not run the line.
    fn held_read(&mut self, cell: Cell) -> Result<Option<DyadPtr>, ParseError> {
        use crate::identities::read::{read_kind, Read};
        if cell.constructed {
            return Ok(None);
        }
        let place = cell.identity(self.types);
        // SAFETY: a lexed cell's identity is a resolved dyad from the store.
        if unsafe { read_kind(self.types, place) } != Read::Container(self.types.dyad_) {
            return Ok(None);
        }
        let Some(held) = self.held_value(place)? else { return Ok(None) };
        self.cx.each_pass_read |= self.cx.each_pass;
        self.note_read_now();
        // A binding read gives its name's value, so the binding the place holds stands as the node
        // it is: stand-in for #882.
        // SAFETY: `held` is a live node from the store.
        if unsafe { crate::dyad::ty(held) } == self.types.binding_ {
            let types = self.types;
            // SAFETY: as above.
            let reached = unsafe {
                let start = std::ptr::null_mut();
                crate::identities::dyad_place::build_reached(self.rt.store, types, held, start)
            };
            return Ok(Some(reached));
        }
        Ok(Some(held))
    }

    /// A cell as a use of what it spells, as `:`, `.`, `&` and an `=`'s target read it: a reduced
    /// dyad passes; a resolved token yields the name's binding (›The dyad's read surface: two
    /// fields, and the type answers the rest‹ [[R278]]); a fresh-name token re-resolves its span
    /// for the precise error.
    pub(crate) fn as_use(&mut self, cell: Cell) -> Result<DyadPtr, ParseError> {
        match cell {
            c if c.constructed => Ok(c.value(self.types)),
            c => {
                let (id, binding) = if c.is_fresh(self.types) {
                    match self.resolve_fresh(c.spelling()) {
                        Ok(r) => (r.identity, r.binding),
                        Err(e) => {
                            self.cx.pos = c.start;
                            return Err(ParseError::Resolve(e));
                        }
                    }
                } else {
                    (self.cell_identity(&c), c.binding(self.types))
                };
                // SAFETY: `id` is a resolved dyad from the store.
                unsafe { self.check_capture(id)? };
                self.check_made(binding)?;
                self.note_outer_read(binding);
                Ok(if binding.is_null() { id } else { binding })
            }
        }
    }

    /// Whether the next token is a tight read (`.:`, `.` or `:`) that takes a
    /// right-side reader's own cell before the reader wakes (DESIGN ›Text is
    /// the quote‹): the reader sleeps, and the read finds it at the boundary.
    pub(super) fn tight_read_takes(&mut self, id: DyadPtr) -> bool {
        if self.precedence_of_cell(id) != crate::identities::meta::prec::READER {
            return false;
        }
        matches!(self.peek_token(), Some((n, _)) if n == self.types.raw_read_ || self.types.reads_member(Some(n)))
    }

    /// `as_operand` read through the reading rule, for the constructors that
    /// inspect or bind the value itself rather than store a use of it.
    pub(crate) fn operand_dyad(&mut self, cell: Cell) -> Result<DyadPtr, ParseError> {
        let p = self.as_operand(cell)?;
        Ok(self.settled_dyad(p))
    }

    /// The operand `p` read through the reading rule, as [`Self::operand_dyad`] reads it.
    pub(crate) fn settled_dyad(&self, p: DyadPtr) -> DyadPtr {
        // SAFETY: `p` is a dyad from the store.
        let d = unsafe { self.types.through(p) };
        // A box the pass has already filled reads as what it holds; an
        // assignment's target does not come through here, so `a = f64` still writes the box.
        self.settled_type(d)
    }

    /// [`Self::as_operand`] as `.` and `.:` read their left: the node its expression stands for
    /// ([`Cell::read_node`]), not the value it gives, so a block a parse left stays that block.
    pub(crate) fn read_operand(&mut self, cell: Cell) -> Result<DyadPtr, ParseError> {
        if !cell.constructed {
            return self.as_use(cell);
        }
        Ok(cell.read_node(self.types))
    }

    /// `value` where `=` or a call lands it: a box the pass has filled with a type stands for that
    /// type, as `?` reads it (›A `type ?` place is a box, written any number of times‹ [[R291]]);
    /// a box holding any other node, and any other value, stands as it is.
    pub(crate) fn held_type_or(&self, value: DyadPtr) -> DyadPtr {
        // SAFETY: `value` is a reduced dyad from the store.
        let place = unsafe { self.types.through(value) };
        let held = self.settled_type(place);
        // SAFETY: `held` is `place` or the node the place holds now.
        match unsafe { crate::identities::type_identity_of(self.types, held) } {
            Some(t) if held != place => t,
            _ => value,
        }
    }

    /// `node`, a name or a value a constructor written in Logos places where a type is checked, as
    /// `=` and a parameter read the value they land: the value of a bracket
    /// ([`crate::identities::scope::value_of`]), and for a `dyad` box where its line runs the node
    /// or the type it holds (›A `dyad ?` place is transparent: a placeholder for a new node of any
    /// type‹ [[R293]]). A `type` box stands as it is, since the placed node runs after this.
    pub(super) fn read_to_land(&mut self, node: DyadPtr) -> Result<DyadPtr, ParseError> {
        // SAFETY: `node` is a reduced dyad from the store.
        let value = unsafe { crate::identities::scope::value_of(self.types, node) };
        // SAFETY: `value` is `node` or the line the block `node` stands for.
        if !unsafe { self.is_dyad_place(value) } {
            return Ok(value);
        }
        self.cx.each_pass_read |= self.cx.each_pass;
        self.note_read_now();
        let held = self.held_value(value)?.unwrap_or(value);
        Ok(self.held_type_or(held))
    }

    /// The type identity `operand` names, where a type is needed now: read as `?` reads the type
    /// to its left, so a box the pass has filled, `type` or `dyad`, names what it holds; a box
    /// read after a part of its line that cannot run first yet is refused there; a place
    /// or call whose type is known only at run is the checked error; anything else lands in `type`
    /// as `=` lands a value in a `type ?` place, so a value that is no type is refused
    /// (›A `type ?` place is a box, written any number of times‹ [[R291]]).
    pub(crate) fn type_known_now(&mut self, operand: DyadPtr) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        // SAFETY: `operand` is a reduced dyad from the store.
        let place = unsafe { types.through(operand) };
        if let Some(at) = self.unsettled_at(place) {
            return Err(self.fail_at(at, ParseError::RunsBeforeUnbuilt));
        }
        let read = self.settled_type(place);
        // A name with no node yet names no type.
        if read.is_null() {
            return Err(ParseError::BadDeclaredType);
        }
        // SAFETY: `read` is a reduced dyad from the store, and `type` a type node.
        unsafe {
            if crate::identities::dyad_place::known_only_at_run(types, read) {
                return Err(self.known_at_run());
            }
            let landed = crate::identities::land(self.rt.store, types, read, types.type_)?;
            crate::identities::type_identity_of(types, landed).ok_or_else(|| self.known_at_run())
        }
    }

    /// [`Self::type_known_now`] for a reader whose operand, written at `at`, must be a type: one
    /// that names no type is `refused` there, and one that names a type only running gives stays
    /// that refusal, so a body's line waits for the run.
    pub(crate) fn type_operand_now(
        &mut self,
        operand: DyadPtr,
        at: usize,
        refused: ParseError,
    ) -> Result<DyadPtr, ParseError> {
        match self.type_known_now(operand) {
            Ok(t) => Ok(t),
            Err(ParseError::TypeKnownOnlyAtRun) => {
                Err(self.fail_at(at, ParseError::TypeKnownOnlyAtRun))
            }
            Err(e) if e.type_given_by_running() => Err(e),
            Err(_) => Err(self.fail_at(at, refused)),
        }
    }

    /// Where the parse needs a type known only when the program runs: in a body the segment that
    /// needs it waits for the run (›A type known only when the program runs still works; what
    /// needs it is parsed when its line runs‹ [[R377]]); where nothing runs it later, the
    /// checked error.
    pub(super) fn known_at_run(&self) -> ParseError {
        if self.waits_here() {
            ParseError::WaitsForRun(None)
        } else {
            ParseError::TypeKnownOnlyAtRun
        }
    }

    /// `@`'s pointer, the cell to its left, a `dyad` read through to the node it gives as an
    /// infix's operand is ([`Self::read_through_value`]); `None` when `@` opens fresh.
    pub(crate) fn left_operand(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Option<DyadPtr>, ParseError> {
        match tape.at(-1) {
            Some(&cell) if self.is_operand_cell(&cell) => {
                let operand = self.as_operand(cell)?;
                self.read_through_value(tape, -1, operand).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// An infix construct's operands at reduction, each one that gives a value; `Ok(None)`
    /// when either side is structurally missing, so the caller declines and the driver
    /// shifts the token.
    pub(crate) fn binary_operands(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Option<(DyadPtr, DyadPtr)>, ParseError> {
        Ok(self.operands(tape, [-1, 1], Taker::Operation)?.map(|[lhs, rhs]| (lhs, rhs)))
    }

    /// [`Self::binary_operands`] as `==` and `!=` read them ([`Taker::Equality`]).
    pub(crate) fn equality_operands(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Option<(DyadPtr, DyadPtr)>, ParseError> {
        Ok(self.operands(tape, [-1, 1], Taker::Equality)?.map(|[lhs, rhs]| (lhs, rhs)))
    }

    /// `node`, an infix built over `sides`, what [`Self::binary_operands`] read of the cells at -1
    /// and 1 of `tape`, takes their place. Where it is the group of the two and the pass ran
    /// either, it stands for the group of what each stands for ([`Cell::ran`]), which an attribute
    /// asks of each member (›`and`/`or` on non-booleans build a group; every operator on a group
    /// applies to each member‹ [[R37]]).
    pub(crate) fn reduce_infix(
        &mut self,
        tape: &mut ParsingTape,
        node: DyadPtr,
        sides: (DyadPtr, DyadPtr),
    ) -> Result<(), ParseError> {
        let types = self.types;
        let ran = |k: isize| tape.at(k).map_or(std::ptr::null_mut(), |c| c.ran);
        let (l, r) = (ran(-1), ran(1));
        // SAFETY: `node` is a reduced dyad from the store.
        let group = unsafe { crate::identities::group::members(types, node) };
        let path = match group {
            Some((connective, a, b)) if (a, b) == sides && !(l.is_null() && r.is_null()) => {
                let path = |ran: DyadPtr, read: DyadPtr| if ran.is_null() { read } else { ran };
                let (a, b) = (path(l, sides.0), path(r, sides.1));
                crate::identities::group::join(self.rt.store, types, connective, a, b)?
            }
            _ => std::ptr::null_mut(),
        };
        tape.reduce_here(node);
        tape.at_mut(0).expect("the center survives its neighbours").ran = path;
        Ok(())
    }

    /// The side at `k` of `tape` read as a path ([`Taker::Path`]); `Ok(None)` where none stands
    /// within reach.
    pub(crate) fn path_at(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
    ) -> Result<Option<DyadPtr>, ParseError> {
        Ok(self.operands(tape, [k], Taker::Path)?.map(|[side]| side))
    }

    /// The operands at `ks` of `tape`, read as every operation reads what it takes, built in or
    /// written in Logos: each side a name live here (›A dead name takes nothing until `:=`
    /// redeclares it‹ [[R72]]) giving a value refused nowhere (`read::value_type`), and a `dyad`
    /// read through to the node it gives ([`Self::read_through_value`]). Where the pass runs the
    /// line, every side is checked before any is read through, so nothing runs before a side is
    /// refused. In a body nothing runs while a side is read, and a side whose type is known only
    /// when the program runs makes the operation wait, so each side is read before the next is
    /// built, and a wait leaves the parse as the operation found it. `Ok(None)` when a side is
    /// structurally missing.
    fn operands<const N: usize>(
        &mut self,
        tape: &mut ParsingTape,
        ks: [isize; N],
        taker: Taker,
    ) -> Result<Option<[DyadPtr; N]>, ParseError> {
        let together = if self.in_pass_order() { N.max(1) } else { 1 };
        // Known before any side is read, since in a body the other side is not built yet.
        let facing_unknown: [bool; N] = std::array::from_fn(|i| {
            taker == Taker::Equality
                && ks.iter().enumerate().any(|(j, &k)| j != i && self.is_unknown_at(tape, k))
        });
        let mut cells = Vec::with_capacity(N);
        let mut read = [std::ptr::null_mut(); N];
        let sides = ks.chunks(together).zip(facing_unknown.chunks(together));
        for ((sides, facing_unknown), out) in sides.zip(read.chunks_mut(together)) {
            if !self.read_sides(tape, sides, facing_unknown, taker, &mut cells, out)? {
                return Ok(None);
            }
        }
        // `==` and `!=` between sides that each stand for a node compare the nodes, so reading
        // them runs nothing (›Reading a path runs nothing‹ [[R273]]).
        if taker == Taker::Equality {
            let nodes: Option<Vec<fields::NodeSide>> =
                cells.iter().zip(read).map(|(cell, read)| self.node_side(cell, read)).collect();
            if let Some(nodes) = nodes {
                for (side, node) in read.iter_mut().zip(nodes) {
                    *side = match node {
                        fields::NodeSide::Bare(node) => self.node_view(node),
                        fields::NodeSide::Viewed(view) => view,
                    };
                }
                return Ok(Some(read));
            }
        }
        // A side the pass ran while a later side was read stands for the value its run gave.
        for i in 0..N.saturating_sub(1) {
            if let Some(ran) =
                tape.at(ks[i]).filter(|ran| ran.value(self.types) != cells[i].value(self.types))
            {
                read[i] = ran.value(self.types);
            }
        }
        Ok(Some(read))
    }

    /// Whether the cell at `k` of `tape` is `?` alone, built or still to be built.
    pub(super) fn is_unknown_at(&self, tape: &ParsingTape, k: isize) -> bool {
        tape.in_reach(k).is_some_and(|cell| {
            if cell.constructed {
                self.is_bare_unknown(cell)
            } else {
                self.cell_identity(cell) == self.types.unknown
            }
        })
    }

    /// The sides at `ks` of `tape`, read as [`Self::operands`] reads them, into `read`, their cells
    /// added to `cells`; a side `facing_unknown` marks whose places hold `?` stands as it is
    /// ([`Taker::Equality`]). `false` when a side is structurally missing.
    fn read_sides(
        &mut self,
        tape: &mut ParsingTape,
        ks: &[isize],
        facing_unknown: &[bool],
        taker: Taker,
        cells: &mut Vec<Cell>,
        read: &mut [DyadPtr],
    ) -> Result<bool, ParseError> {
        let types = self.types;
        let first = cells.len();
        for &k in ks {
            match self.side_at(tape, k)? {
                Some(cell) => cells.push(cell),
                None => return Ok(false),
            }
        }
        // A `T!` on the right of a `try` gives its value there, and the side stands for the read.
        let mut names = Vec::with_capacity(ks.len());
        for (cell, &k) in cells[first..].iter_mut().zip(ks) {
            let name = self.name_read(*cell, taker)?;
            let read = self.under_try(name, cell.start)?;
            if read != name {
                tape.at_mut(k).expect("a side stands at its offset").over(read);
                cell.over(read);
            }
            names.push(read);
        }
        // What each side is where it is known without reading it through: one `== ?` takes as it
        // stands (›`?` is one value, the unknown; `key := T` declares without a value, and
        // `key := T ?` is refused‹ [[R103]]), nothing where a parse reads a side giving none, and
        // the side itself where it is read as a path.
        let mut known = Vec::with_capacity(ks.len());
        for (i, (&name, cell)) in names.iter().zip(&cells[first..]).enumerate() {
            if let Some(stands) = facing_unknown[i].then(|| self.as_it_stands(cell)).flatten() {
                known.push(Some(stands));
                continue;
            }
            // A side whose last line waits for the run gives what that line gives then, in a
            // `dyad`, as a landing does (`identities::land`).
            // SAFETY: `name` is a reduced dyad from the store.
            unsafe { crate::identities::waiting::lands_in(types, name, types.dyad_) };
            // SAFETY: as above.
            known.push(match unsafe { crate::identities::read::value_type(types, name) } {
                Ok(t)
                    if facing_unknown[i]
                        // SAFETY: `t` is the type node a reduced dyad gives.
                        && unsafe { crate::identities::hole::tolerates_unknown(types, t) } =>
                {
                    Some(name)
                }
                // Reading a node a path reached through to its value leaves the marks on the node.
                // SAFETY: as above.
                Ok(_) if taker == Taker::Path && unsafe { self.reaches_marks(name) } => Some(name),
                Ok(_) => None,
                Err(e) if taker == Taker::Parse && crate::identities::read::gives_nothing(&e) => {
                    Some(types.tape.nothing)
                }
                Err(e) if taker == Taker::Path && crate::identities::read::gives_nothing(&e) => {
                    Some(name)
                }
                Err(e) => return Err(self.fail_at(cell.start, e)),
            });
        }
        for (i, &k) in ks.iter().enumerate() {
            read[i] = match known[i] {
                Some(known) => known,
                None => self.read_through_value(tape, k, names[i])?,
            };
        }
        Ok(true)
    }

    /// Whether `side` is a path to a node an attribute word marked.
    ///
    /// # Safety
    /// `side` must be a reduced dyad from the store.
    unsafe fn reaches_marks(&self, side: DyadPtr) -> bool {
        crate::identities::dyad_place::path_reached(self.types, side)
            .is_some_and(|node| crate::identities::gate::is_value(node))
    }

    /// The side `cell` as `== ?` takes it, where it is not read through: a `dyad` name stands as
    /// its place, and a node a path reached, or a name bound to one, as that node in a `dyad`
    /// ([`Self::node_of_cell`]), as `x.:dyad` gives it, so reading it runs nothing (›Reading a path
    /// runs nothing‹ [[R273]]).
    fn as_it_stands(&mut self, cell: &Cell) -> Option<DyadPtr> {
        // SAFETY: a cell's binding is null or a dyad from the store, and so is what it names.
        let place = unsafe {
            let place = self.types.through(cell.binding(self.types));
            self.is_dyad_place(place).then_some(place)
        };
        place.or_else(|| self.node_of_cell(cell).map(|node| self.node_view(node)))
    }

    /// The cell an operation takes at `k` of `tape`: a word there not built yet is started first
    /// and builds what it takes, and a bracket held there is built (›Every identity has a
    /// `parse_rank`, and `(` works in two steps‹ [[R259]]). `None` where no operand stands within
    /// reach.
    pub(crate) fn side_at(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
    ) -> Result<Option<Cell>, ParseError> {
        loop {
            if tape.in_reach(k).is_some() {
                self.take_held(tape, k)?;
            }
            let Some(&cell) = tape.in_reach(k) else { return Ok(None) };
            if self.is_operand_cell(&cell) {
                return Ok(Some(cell));
            }
            let id = self.cell_identity(&cell);
            let Some(construct) = self.ctor_of(id) else { return Ok(None) };
            let handle = tape.handle_at(k).expect("read above");
            let taker = tape.taking();
            tape.center_on(handle);
            let started = self.run_ctor(construct, id, tape, false);
            tape.restore(taker);
            if let Some(taker) = taker {
                tape.took(taker);
            }
            started?;
        }
    }

    /// The read of a name every reader of an operand makes ([`Self::as_operand`]), a dead one
    /// refused; a parse is handed a spelling no live name has as its `unknown_name` node
    /// (›Unknown spellings are two pattern identities‹ [[R252]]).
    fn name_read(&mut self, cell: Cell, taker: Taker) -> Result<DyadPtr, ParseError> {
        let unknown = taker == Taker::Parse
            && cell.is_fresh(self.types)
            && matches!(self.resolve_fresh(cell.spelling()), Err(e) if !matches!(e, ResolveError::Dead(_)));
        if unknown {
            return Ok(cell.node());
        }
        self.as_operand(cell)
    }

    /// What a running constructor reads at `k` of its tape: the tape's `void` node past its reach
    /// (›A `tape[k]` read past the lexed frontier lexes on demand for every constructor‹
    /// [[R231]]); `tape[k]:gives` by the whole read an operation makes of its operand, which
    /// builds an identity there still to be built first (›`:gives` finds the type a node gives
    /// when it runs, on any node; `:type` stays the node's own type‹ [[R387]]); otherwise a cell
    /// that is no operand, an identity still to be built, as it stands, and so a bracket, whose
    /// lines it reads, and any other cell as an operation takes its operand, `tape[k]` by its name
    /// read alone, `tape[k]:type` read through a `dyad` to the node it holds and `type tape[k]` for
    /// the type it names now.
    pub(crate) fn read_tape(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
        read: TapeRead,
    ) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let Some(cell) = tape.in_reach(k).copied() else { return Ok(types.tape.nothing) };
        // SAFETY: a lexed or built cell holds a dyad from the store.
        let bracket =
            unsafe { crate::identities::tape::bracket_kind(types, cell.node()) }.is_some();
        if read != TapeRead::Gives && (!self.is_operand_cell(&cell) || bracket) {
            return Ok(cell.node());
        }
        match read {
            TapeRead::Cell => self.name_read(cell, Taker::Parse),
            TapeRead::Type => {
                let name = self.name_read(cell, Taker::Parse)?;
                self.read_through_value(tape, k, name)
            }
            TapeRead::Named => {
                let name = self.name_read(cell, Taker::Parse)?;
                self.type_known_now(name)
            }
            TapeRead::Gives => Ok(self
                .operands(tape, [k], Taker::Parse)?
                .map_or(cell.value(self.types), |[operand]| operand)),
        }
    }

    /// `value`, the operand at `k` of `tape` whose type a gate word builds over: in a body, one
    /// whose node is known only when the program runs is read through as an operation reads its
    /// operand ([`Self::read_through_value`]), so its line waits for the run. Where the pass runs
    /// the line, it stands as it is, and the landing reads it when the line runs:
    /// stand-in for #452.
    pub(crate) fn read_for_its_type(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
        value: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        // SAFETY: `value` is a reduced dyad from the store.
        let at_run = unsafe { crate::identities::dyad_place::known_only_at_run(self.types, value) };
        if at_run && !self.in_pass_order() {
            return self.read_through_value(tape, k, value);
        }
        Ok(value)
    }

    /// `operand`, the cell at `k` of `tape`, read through when it gives a `dyad`,
    /// where its own type is read, as an infix's operand and by `.type`: the node it gives stands
    /// in its place (›A `dyad ?` place is transparent: a placeholder for a new node of any
    /// type‹ [[R293]]). Where that node's type is known where the operand is written, it is read
    /// at that type each time the line runs (`dyad_place::read_through`, which every landing in a
    /// typed place reads it by too). A `dyad` name, and an entry of a `{ … }` a field path
    /// reaches, is read for the node it holds once what stands before it has run
    /// ([`Self::held_now`]). Any other node whose node is known only at run, a call, a bracket or
    /// an element read whose index is, runs now, where the pass has reached its line (the top
    /// level, or a body's line parsed when it runs), after what stands before it
    /// ([`Self::run_before`]), and its cell stands for the node it gave, as a `dyad` name read
    /// there does. In a body, the read of either waits for the run ([`Self::known_at_run`]), and a
    /// `while` condition holding a call waits as a whole (`hold_condition`).
    pub(crate) fn read_through_value(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
        operand: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        self.read_through_from(tape, k, operand).map(|(node, _)| node)
    }

    /// [`Self::read_through_value`], and the `dyad` place that holds the node: `operand`, or the
    /// place its name or address led to. A type a place reached so holds stands for its own place.
    pub(super) fn read_through_from(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
        operand: DyadPtr,
    ) -> Result<(DyadPtr, DyadPtr), ParseError> {
        use crate::identities::{array, dyad_place, read};
        let types = self.types;
        let at = tape.at(k).map_or(self.cx.pos, |c| c.start);
        // SAFETY: `operand` is a reduced dyad from the store.
        unsafe {
            // An element read gives the address of a node only its run knows: stand-in for #970.
            let element = array::is_element_read(types, operand);
            if read::output_type(types, operand) != types.dyad_ && !element {
                return Ok((operand, operand));
            }
            let unknown = std::ptr::null_mut();
            let read = dyad_place::read_through(self.rt.store, types, operand, unknown, false);
            if let Some(node) = read {
                return Ok((node, operand));
            }
            if self.in_pass_order() && self.is_dyad_place(operand) {
                self.run_first(tape, at)?;
                let read = self.read_place(at, operand, operand)?;
                self.cx.each_pass_read |= self.cx.each_pass;
                self.note_read_now();
                return Ok(read);
            }
            let runs = matches!(read::read_kind(types, operand), read::Read::Executable(_));
            if !self.in_pass_order() {
                // A field of the parse's own node is a number only inside a check of its type,
                // and its line never waits (›A tape read checked against a number type reads as
                // that number‹ [[R229]]).
                let own_field = crate::identities::this::is_field_read(types, operand)
                    && crate::identities::this::is_fill(types, operand);
                let waits =
                    self.waits_here() && !own_field && (runs || self.is_dyad_place(operand));
                return if waits { Err(self.known_at_run()) } else { Ok((operand, operand)) };
            }
            if !runs {
                return Ok((operand, operand));
            }
        }
        // A condition the scan did not find holding the call is parsed again on every pass, so
        // this run would be one too many: stand-in for a scan that reads through a bracket and a
        // member's call.
        if self.cx.each_pass {
            return Err(self.fail_at(at, ParseError::DyadReadEachPass));
        }
        // SAFETY: as above.
        let node = unsafe { self.run_here(tape, at, operand)? };
        self.note_read_now();
        // SAFETY: what the run gave is a live node.
        let (node, place) = if unsafe { self.is_dyad_place(node) } {
            self.read_place(at, operand, node)?
        } else {
            (node, operand)
        };
        if let Some(handle) = tape.handle_at(k) {
            tape.stand_as_ran(self.types, handle, node);
            self.ran_through(tape, handle);
        }
        Ok((node, place))
    }

    /// What `place`, the `dyad` place `operand`, read at `at`, is or gave the address of, holds,
    /// and the place that holds it, `place` or the one it leads to ([`Self::last_place`]): a type
    /// held there stands for its own place. Where `operand` itself holds a type or nothing, it
    /// stands as its box; a place its name or address led to must have been written.
    fn read_place(
        &mut self,
        at: usize,
        operand: DyadPtr,
        place: DyadPtr,
    ) -> Result<(DyadPtr, DyadPtr), ParseError> {
        let last = self.last_place(place)?;
        if let Some(node) = self.held_value(last)? {
            return Ok((node, last));
        }
        if last == operand {
            return Ok((operand, operand));
        }
        if let Some(held) = self.node_in(last)? {
            return Ok((held, held));
        }
        // SAFETY: `last` is a reduced dyad, and an unwritten place is a name's.
        let error = unsafe {
            if self.is_unwritten(last) {
                let name = self.types.denoted(last).end;
                ParseError::Unwritten(Box::new(Binding::spelling(name)))
            } else {
                self.known_at_run()
            }
        };
        Err(self.fail_at(at, error))
    }

    /// The node just built at the center of `tape`, where it gives a type and the pass runs its
    /// line: what stands before it runs first, then the node, and the type it gave stands in its
    /// place, whatever the node is (›The pass runs only as far as it must, in
    /// order, and never twice‹ [[R288]]), so a reader takes it as a type known in the pass (›A
    /// type known only when the program runs still works; what needs it is parsed when its line
    /// runs‹ [[R377]]). `None`, nothing run, for a node that is a type or gives none, a bracket,
    /// whose lines ran where they were built, unless it is `kept` from a body, where they did not,
    /// a type taken as a value, a place ([`Self::takes_the_place`]), and where the pass does not
    /// run the line: a body, a `while` condition. On the line of a field's default, only one that
    /// names the field's type for what follows it, as in `mkt(3) 5`, runs here
    /// ([`Self::names_field_type`]), a bracket too, and a box, as in `a[1] 5`.
    pub(super) fn run_type_where_built(
        &mut self,
        tape: &mut ParsingTape,
        kept: bool,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let field = self.names_field_type();
        if !(field || self.in_pass_order()) || self.cx.each_pass {
            return Ok(None);
        }
        let Some(cell) = tape.at(0).copied() else { return Ok(None) };
        let node = cell.value(self.types);
        if !cell.constructed
            || (cell.bracket && !kept && !field)
            || cell.holds_type(self.types)
            || node.is_null()
        {
            return Ok(None);
        }
        let boxed = field && self.is_box(node);
        // SAFETY: a constructed cell holds a node from the store.
        if !boxed && !unsafe { self.runs_for_type(node) } {
            return Ok(None);
        }
        let prev = tape.at(-1).map(|c| self.cell_identity(c));
        // A bracket held right of a word is built with the cursor at its end, which stays there.
        let next = self.next_after(tape);
        if self.takes_the_place(prev, next) {
            return Ok(None);
        }
        if field && !self.is_field_type(tape, cell.start, next.map(|(n, _)| n)) {
            return Ok(None);
        }
        let value = if boxed {
            let Some(held) = self.held_field_type(node)? else { return Ok(None) };
            held
        } else {
            // SAFETY: `node` is a reduced dyad this parser built into its store.
            unsafe { self.note_run_now(node) };
            // SAFETY: as above.
            self.read_field_type(|p| unsafe { p.run_here(tape, cell.start, node) })?
        };
        let handle = tape.handle_at(0).expect("the built cell stands at the center");
        tape.stand_as_ran(self.types, handle, value);
        self.ran_through(tape, handle);
        Ok(Some(value))
    }

    /// Whether the built cell at the center of `tape` is a `type ?` place, such as the member
    /// `t.a`, which is then read as a name's box is where it is lexed ([`Self::read_type_box`]),
    /// so the type it holds may take the value after it (›A name of a type with an instances'
    /// `parse` wakes it, as the instance does, and so does any expression of the type‹ [[R230]]).
    /// Nothing runs first for a place that holds its type already and cannot change.
    pub(super) fn reads_built_box(&mut self, tape: &mut ParsingTape) -> Result<bool, ParseError> {
        use crate::identities::read::{read_kind, Read};
        if !self.in_pass_order() {
            return Ok(false);
        }
        let built = |c: &&Cell| c.constructed && !c.holds_type(self.types);
        let Some(cell) = tape.at(0).filter(built).copied() else { return Ok(false) };
        let place = cell.identity(self.types);
        // SAFETY: a constructed cell's dyad is null or a node from the store.
        if unsafe { read_kind(self.types, place) } != Read::Container(self.types.type_) {
            return Ok(false);
        }
        let root = self.path_of(&cell).first().copied().unwrap_or(place);
        // SAFETY: a path holds binding dyads, and `place` is a node from the store.
        let changes = unsafe { self.place_changes(root) };
        if changes || self.settled_type(place) == place {
            self.read_type_box(tape, place, cell.start)?;
        }
        if changes {
            self.note_read_now();
        }
        Ok(true)
    }

    /// Whether the operand between `prev` and `next`, the identity after it and where it is
    /// written, stands for its place, not for what it gives: what `=` writes, `&` points at,
    /// `.free()` and `move` end.
    pub(super) fn takes_the_place(
        &self,
        prev: Option<DyadPtr>,
        next: Option<(DyadPtr, usize)>,
    ) -> bool {
        let types = self.types;
        next.is_some_and(|(n, at)| n == types.assign || n == types.dot_ && self.calls_free_at(at))
            || prev.is_some_and(|p| {
                p == types.move_
                    || self.precedence_of_cell(p) == crate::identities::meta::prec::ADDRESS
            })
    }

    /// Whether the source at `at` is `.free()`, the call that ends the place before it.
    pub(super) fn calls_free_at(&self, at: usize) -> bool {
        let rest = self.cx.source.get(at..).and_then(|s| s.strip_prefix(".free"));
        rest.and_then(|r| r.trim_start().strip_prefix('('))
            .is_some_and(|r| r.trim_start().starts_with(')'))
    }

    /// A point at `at` where the parse needs a value: what stands before it runs first
    /// ([`Self::ran_first`]), or the point is refused, with nothing run, where something before
    /// it cannot.
    pub(super) fn run_first(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
    ) -> Result<(), ParseError> {
        match self.ran_first(tape, at)? {
            Before::Ran => Ok(()),
            Before::Waits(_) => Err(self.fail_at(at, ParseError::RunsBeforeUnbuilt)),
        }
    }

    /// `node`, written at `at` on the line being parsed, runs there, after what stands before it
    /// ([`Self::run_first`]), giving what stands for it ([`Self::run_early`]).
    ///
    /// # Safety
    /// `node` must be a reduced dyad this parser built into its store.
    pub(super) unsafe fn run_here(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
        node: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        self.run_first(tape, at)?;
        self.run_early(self.cx.open.len() - 1, at, node)
    }

    /// A `type ?` box, `id`, read at `at`: what stands before it runs first, as for every box
    /// read. Where a part of its line before it cannot run first, nothing runs, and until that
    /// line closes the box stands for itself, as in a body: read as a value it reads its place
    /// when the line runs, and a use of the type it holds is refused ([`Self::type_known_now`]).
    pub(super) fn read_type_box(
        &mut self,
        tape: &mut ParsingTape,
        id: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        if let Before::Waits(depth) = self.ran_first(tape, at)? {
            self.cx.open[depth].unsettled.push((id, at));
        }
        Ok(())
    }

    /// Where `place`, a `type ?` box, was last read after a part of its line that cannot run
    /// first, while that line is still being parsed: the type it holds there is known only once
    /// that part has run (›A `type ?` place is a box, written any number of times‹ [[R291]]).
    pub(super) fn unsettled_at(&self, place: DyadPtr) -> Option<usize> {
        let reads = self.cx.open[self.text_top()..].iter().flat_map(|o| &o.unsettled);
        reads.filter(|&&(read, _)| read == place).map(|&(_, at)| at).max()
    }

    /// What stands before `at` runs first ([`Self::run_before`]); where the line does not run in
    /// the pass, a `while` condition's or a body's, or places what stands there, only the lines
    /// before it do.
    pub(super) fn ran_first(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
    ) -> Result<Before, ParseError> {
        if !self.runs_line_first() {
            self.drain()?;
            return Ok(Before::Ran);
        }
        self.run_before(tape, at)
    }

    /// Everything parsed before `at` that has not run, run first, in order (›The pass runs only
    /// as far as it must, in order, and never twice‹ [[R288]]), in the text `at` stands in
    /// ([`Self::text_top`]): the lines before the one being parsed, then the part of it before
    /// `at`: the earlier lines of each argument list or `[…]`
    /// still open, the earlier parts of each quote still open, and what stands on `tape`, each
    /// of which then stands for the value its run gave. Nothing runs where that line holds
    /// something before `at` that runs and cannot run first: what stands before a branch a
    /// construct reads, a node whose operation is not built yet, or something beside a group
    /// ([`Self::runs_beside_group`]).
    pub(super) fn run_before(
        &mut self,
        tape: &mut ParsingTape,
        at: usize,
    ) -> Result<Before, ParseError> {
        self.read_line_before(tape)?;
        self.take_held_before(tape, at)?;
        let mut standing = self.standing_runs(tape, at);
        standing.retain(|&(handle, ..)| !self.ran_before(tape, handle));
        let groups = self.group_cells(tape, at);
        let spans = standing.iter().map(|&(_, from, to, _)| (from, to)).chain(groups);
        let spans: Vec<(usize, usize)> = spans.collect();
        let covered = |s: usize| spans.iter().any(|&(from, to)| from <= s && s < to);
        let top = self.text_top();
        let mut blocks = self.cx.open[top..].iter().map(|o| &o.runs);
        if let Some(d) = blocks.position(|runs| runs.iter().any(|&s| s < at && !covered(s))) {
            return Ok(Before::Waits(top + d));
        }
        if self.runs_beside_group(tape, at, &standing) {
            return Ok(Before::Waits(self.cx.open.len() - 1));
        }
        self.drain()?;
        let depth = self.cx.open.len() - 1;
        if !standing.is_empty() {
            self.note_read_now();
        }
        for (handle, from, _, what) in standing {
            let cell = *tape.cell_of(handle);
            let node = self.as_use(cell)?;
            // A `dyad` name's read gives the node it holds, which is no run of it.
            let value = match self.held_read(cell)? {
                Some(held) => held,
                // SAFETY: a standing cell holds a node this parser built into its store, or
                // names a binding the resolver found.
                None => unsafe { self.run_early(depth, from, node)? },
            };
            if what == Standing::Runs {
                self.check_end_reads(value).map_err(|e| self.fail_at(cell.start, e))?;
            }
            tape.stand_as_ran(self.types, handle, value);
            // A cell that has not had its turn keeps it where what it now stands for wakes, as a
            // name holding that does (›A name of a type with an instances' `parse` wakes it, as
            // the instance does, and so does any expression of the type‹ [[R230]]).
            if !cell.constructed && self.wakes(value, true) {
                tape.wake(handle);
            }
            self.ran_through(tape, handle);
        }
        self.line_ran_to(tape, at);
        Ok(Before::Ran)
    }

    /// The spans of the cells on `tape` before `at` that hold a group, each up to where the next
    /// cell starts.
    fn group_cells(&self, tape: &ParsingTape, at: usize) -> Vec<(usize, usize)> {
        let cells: Vec<Cell> = tape.iter().map(|(_, c)| *c).collect();
        let ends = cells.iter().skip(1).map(|c| c.start).chain(std::iter::once(usize::MAX));
        let spans = cells.iter().zip(ends).filter(|(c, _)| c.start < at && self.holds_group(c));
        spans.map(|(c, end)| (c.start, end)).collect()
    }

    /// Whether a group stands before `at` beside something else before it that runs: an operator
    /// not built yet may apply that to each member, so it cannot run first, once (›`and`/`or` on
    /// non-booleans build a group; every operator on a group applies to each member‹ [[R37]]).
    /// What each cell of `tape` runs as is in `standing` ([`Self::standing_runs`]); cells with a
    /// connective between them stand apart. The parts of an argument list, a `[…]` or a quote
    /// still open stand beside each other and beside all that the part being parsed holds, the
    /// earlier lines of a scope open inside it among that.
    fn runs_beside_group(
        &self,
        tape: &ParsingTape,
        at: usize,
        standing: &[(usize, usize, usize, Standing)],
    ) -> bool {
        let types = self.types;
        let item = |group: bool, what: Option<Standing>| {
            (group, what.is_some(), what == Some(Standing::Runs))
        };
        let mut stretch = Beside::default();
        let mut line = Beside::default();
        for (n, cell) in tape.iter().filter(|(_, c)| c.start < at) {
            if !cell.constructed && [types.and_, types.or_].contains(&self.cell_identity(cell)) {
                stretch = Beside::default();
                continue;
            }
            let what = standing.iter().find(|s| s.0 == n).map(|s| s.3);
            let (group, runs, acts) = item(self.holds_group(cell), what);
            stretch.add(group, runs, acts);
            if stretch.clash() {
                return true;
            }
            line.add(group, runs, acts);
        }
        let mut inside = (line.groups > 0, line.runs > 0, line.acts > 0);
        for open in self.cx.open[self.text_top()..].iter().rev() {
            // SAFETY: a scope's lines are reduced dyads this parser built into its store.
            let built = |line: DyadPtr| unsafe { Cell::built(line) };
            let line = |node: DyadPtr| {
                let cell = built(node);
                item(self.holds_group(&cell), self.standing(&cell, None, None, false))
            };
            if open.own_lines() {
                for (_, runs, acts) in open.unrun.iter().map(|u| line(u.node)) {
                    inside = (inside.0, inside.1 || runs, inside.2 || acts);
                }
                continue;
            }
            let mut parts = Beside::default();
            parts.add(inside.0, inside.1, inside.2);
            for (group, runs, acts) in open.parts().into_iter().map(line) {
                parts.add(group, runs, acts);
            }
            if parts.clash() {
                return true;
            }
            inside = (parts.groups > 0, parts.runs > 0, parts.acts > 0);
        }
        false
    }

    /// Whether `cell` holds a group, built on its line or held by a name.
    pub(super) fn holds_group(&self, cell: &Cell) -> bool {
        let node = if cell.constructed { cell.value(self.types) } else { cell.binding(self.types) };
        // SAFETY: a constructed cell holds a node from the store, and a binding the resolver
        // found is a binding dyad.
        !node.is_null() && unsafe { crate::identities::group::members(self.types, node) }.is_some()
    }

    /// The cells on `tape` before `at` that run before it ([`Self::standing`]), each with its
    /// handle, the source it spans, up to where the next cell starts, and what it runs as.
    fn standing_runs(
        &mut self,
        tape: &ParsingTape,
        at: usize,
    ) -> Vec<(usize, usize, usize, Standing)> {
        let cells: Vec<(usize, Cell)> = tape.iter().map(|(n, c)| (n, *c)).collect();
        let mut standing = Vec::new();
        for (i, &(n, cell)) in cells.iter().enumerate() {
            if cell.start >= at {
                break;
            }
            let prev = i.checked_sub(1).map(|p| self.cell_identity(&cells[p].1));
            let next = match cells.get(i + 1) {
                Some((_, c)) => Some((self.cell_identity(c), c.start)),
                None => self.next_identity().map(|n| (n, self.cx.pos)),
            };
            if let Some(what) = self.standing(&cell, prev, next, false) {
                let end = cells.get(i + 1).map_or(usize::MAX, |(_, c)| c.start);
                standing.push((n, cell.start, end, what));
            }
        }
        standing
    }

    /// What `cell`, standing between `prev` and `next` on the line being parsed, runs as before a
    /// point after it ([`Standing`]), `taken` where what it gives lands whole in a place that
    /// takes the node it reads ([`Self::lands_on_its_node`]); `None` where it runs with its line.
    /// That is a node whose operation is not built yet; what stands for a value the pass ran
    /// already, which gives that value when its line runs, so nothing runs twice (›The pass runs
    /// only as far as it must, in order, and never twice‹ [[R288]]); and a read of a place that
    /// stands for its place: one the word beside it takes as its place
    /// ([`Self::takes_the_place`]) or reads where it lives, what an element read reads in and what
    /// `holds` asks; one that lands whole in a place that takes the node itself
    /// ([`crate::identities::dyad_place::takes_the_node`]); one whose value ends where it lives
    /// ([`ends_where_it_lives`]), whose read hands on its place. An `=`'s target is not on the
    /// tape its right side is read on (`assign::read_place`). A group its line built runs as the
    /// most a member runs as, each member read on its own, once.
    fn standing(
        &self,
        cell: &Cell,
        prev: Option<DyadPtr>,
        next: Option<(DyadPtr, usize)>,
        taken: bool,
    ) -> Option<Standing> {
        use crate::identities::read::{output_type, read_kind, Dispatch, Read};
        let types = self.types;
        let node = if cell.constructed { cell.value(types) } else { cell.binding(types) };
        if node.is_null() {
            return None;
        }
        // SAFETY: a constructed cell holds a node from the store, and a binding the resolver
        // found is a binding dyad.
        if let Some((_, a, b)) = unsafe { self.group_built(node) } {
            if let Some(&kept) = self.group_standing.borrow().get(&(node, taken)) {
                return kept;
            }
            #[cfg(test)]
            GROUP_WALKS.with(|n| n.set(n.get() + 1));
            // SAFETY: a group's members are reduced dyads from the store.
            let cells = [a, b].map(|m| unsafe { Cell::built(m) });
            let members = cells.map(|c| self.standing(&c, None, None, taken));
            let what = if members.contains(&Some(Standing::Runs)) {
                Some(Standing::Runs)
            } else {
                members.into_iter().flatten().next()
            };
            self.group_standing.borrow_mut().insert((node, taken), what);
            return what;
        }
        // SAFETY: `node` is a node from the store or a binding dyad.
        if unsafe { crate::identities::ran::stands_ran(types, node) } {
            return None;
        }
        if self.reads_a_place(node) {
            // SAFETY: `node` reads a place, a binding dyad or a node from the store.
            let out = unsafe { output_type(types, node) };
            let in_place = self.takes_the_place(prev, next)
                || next.is_some_and(|(n, _)| n == types.open_sq_ || n == types.union.holds)
                || (taken && out == types.dyad_)
                // SAFETY: `out` is a type from the store, or null.
                || unsafe { ends_where_it_lives(types, out) };
            return (!in_place).then_some(Standing::Read);
        }
        // SAFETY: a constructed cell holds a node from the store, and a binding the resolver
        // found is a binding dyad.
        let runs = unsafe {
            dyad::ty(node) == types.scope
                || matches!(
                    read_kind(types, node),
                    Read::Executable(Dispatch::Call(_) | Dispatch::Leaf(_))
                )
        };
        runs.then_some(Standing::Runs)
    }

    /// Whether `node` reads a place, a name or a path through one, whatever the type it holds.
    fn reads_a_place(&self, node: DyadPtr) -> bool {
        // SAFETY: `node` is null, a node from the store or a binding dyad.
        !node.is_null() && unsafe { self.types.storage_type(node).is_some() }
    }

    /// `(connective, lhs, rhs)` where `node` is a group its line built, not a name that holds
    /// one.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    unsafe fn group_built(&self, node: DyadPtr) -> Option<(DyadPtr, DyadPtr, DyadPtr)> {
        if dyad::ty(node) == self.types.binding_ {
            return None;
        }
        crate::identities::group::members(self.types, node)
    }

    /// Whether a part of the line being parsed, a closed line of an argument list or `[…]`, runs
    /// before a call the pass runs after it: it holds a node that runs, or the line runs it.
    pub(super) fn runs_first(&self, depth: usize, part: &UnrunLine) -> bool {
        // SAFETY: a part is a reduced dyad this parser built into its store.
        let line = unsafe { Cell::built(part.node) };
        let taken = self.lands_on_its_node(depth, part);
        !part.runs.is_empty() || self.standing(&line, None, None, taken).is_some()
    }

    /// Whether `part`, a line of the bracket or quote open at `depth`, lands whole in a place that
    /// takes the node it gives itself ([`crate::identities::dyad_place::takes_the_node`]): a line
    /// of an argument list whose parameter or field is such a place, and any line of one whose
    /// call reads its callee only after the list, as a member call does, where that place is not
    /// known yet: stand-in for #712.
    fn lands_on_its_node(&self, depth: usize, part: &UnrunLine) -> bool {
        let open = &self.cx.open[depth];
        let callee = match open.arguments {
            None => return false,
            Some(None) => return true,
            Some(Some(callee)) => callee,
        };
        // SAFETY: an argument list's scope is the block `open_scope` minted, whose lines are
        // reduced dyads from the store, and its callee a resolved dyad.
        unsafe {
            let lines = open.scope.and_then(|s| crate::identities::scope::exprs_of(s));
            let mut values = lines.unwrap_or(&[]).iter().filter(|&&e| self.is_value_line(e));
            values.position(|&e| e == part.node).is_some_and(|i| self.takes_its_node(callee, i))
        }
    }

    /// Whether argument `i` of a call of `callee`, as written, lands in a place that takes the
    /// node it gives itself ([`crate::identities::dyad_place::takes_the_node`]): a field of a
    /// record type, or a parameter of a function, after the receiver a call hands a `static`
    /// function that works on a value.
    ///
    /// # Safety
    /// `callee` must be a resolved dyad from the store.
    unsafe fn takes_its_node(&self, callee: DyadPtr, i: usize) -> bool {
        use crate::identities::dyad_place::{takes_the_node, Holder};
        use crate::identities::{array, hole, meta, param_holder};
        let types = self.types;
        if let Some(ty) = self.identity_head(callee).filter(|&t| meta::is_record_type(t)) {
            let fields = array::items(meta::record_fields_of(ty));
            return fields
                .get(i)
                .is_some_and(|&f| takes_the_node(types, hole::type_in(f), Holder::Nobody));
        }
        let f = types.through(callee);
        let Some((input, _)) = crate::identities::fn_mod::call_parts(types, f) else {
            return false;
        };
        if !meta::is_record_type(input) {
            return false;
        }
        let at = i + usize::from(self.takes_this(f));
        let params = array::items(meta::record_fields_of(input));
        params
            .get(at)
            .is_some_and(|&p| takes_the_node(types, hole::type_in(p), param_holder(types, f, at)))
    }

    /// Line `line` of the bracket or quote open at `depth`, a part of the line being parsed, runs
    /// before what the pass needs at the cursor ([`Self::run_early`]), and the value it gave
    /// stands in its place, which the call that takes the bracket, or the word that reads the
    /// quote, reads. The value lives on in its place, so the call holds it or the line's end ends
    /// it (›Holding is decided at the binding site, parameters included‹ [[R61]]).
    ///
    /// # Safety
    /// `node` must be line `line` of the scope open at `depth`.
    pub(super) unsafe fn run_part(
        &mut self,
        depth: usize,
        line: usize,
        node: DyadPtr,
    ) -> Result<(), ParseError> {
        let value = self.run_early(depth, self.cx.pos, node)?;
        self.cx.open[depth].stand(line, value);
        Ok(())
    }

    /// `node`, a part of the line the scope open at `depth` is parsing, runs early, giving what
    /// stands for it ([`Self::ran_value`]); the line holds what else its run made
    /// ([`Self::run_held`]).
    ///
    /// # Safety
    /// `node` must be a reduced dyad this parser built into its store.
    unsafe fn run_early(
        &mut self,
        depth: usize,
        at: usize,
        node: DyadPtr,
    ) -> Result<DyadPtr, ParseError> {
        // SAFETY: the caller's contract.
        self.run_held(depth, node, |p| unsafe { p.ran_value(at, node) })
    }

    /// `run`, a run the pass makes of `node` before the line the scope open at `depth` is
    /// parsing runs: an early part of it or a `static` value (›The pass
    /// runs only as far as it must, in order, and never twice‹ [[R288]]). What the run makes that
    /// nothing takes, but for what `node` gives (each member's value of a group, each item's of a
    /// `[…]`), is the line's, which holds it to its end, last made first, as if the line had run
    /// it: each stands as a value the pass ran early (›Holding is decided at the binding site,
    /// parameters included‹ [[R61]]). A fault leaves the line, so what the run made ends before
    /// the fault shows.
    ///
    /// # Safety
    /// `node` must be a reduced dyad this parser built into its store.
    pub(super) unsafe fn run_held<T>(
        &mut self,
        depth: usize,
        node: DyadPtr,
        run: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        use crate::identities::drop_model::{end_line, makes};
        use crate::identities::{ran, read};
        let types = self.types;
        let mark = self.rt.line_mark();
        let open = &mut self.cx.open[depth];
        let from = open.stood.len();
        let outer = std::mem::replace(&mut open.stood_from, from);
        let plan = makes(types, node, true);
        self.rt.push_plan(&plan);
        let value = run(self);
        self.rt.pop_plan();
        self.cx.open[depth].stood_from = outer;
        let value = match value {
            Ok(value) => value,
            Err(fault) => {
                // SAFETY: what the run made since `mark`, still live. The fault stays the error
                // shown.
                let _ = end_line(&mut self.rt, mark, Ok(()));
                return Err(fault);
            }
        };
        let made: Vec<DyadPtr> = self
            .rt
            .take_line_values(mark)
            .into_iter()
            .map(|(made, word)| {
                let out = read::output_type(types, made);
                let stood = ran::build(self.rt.store, types, word, true, out);
                self.rt.stand(stood);
                stood
            })
            .collect();
        self.cx.open[depth].stood.splice(from..from, made);
        Ok(value)
    }

    /// The cell `handle` names ran: what its line had noted as running inside it, up to where the
    /// next cell starts, has run. A group stays noted, since what an operator not built yet
    /// applies to each member may stand in a scope opened after it ([`Self::run_before`]).
    fn ran_through(&mut self, tape: &ParsingTape, handle: usize) {
        let cell = *tape.cell_of(handle);
        let to = tape.next_start(handle).unwrap_or(usize::MAX);
        let group = self.holds_group(&cell);
        let open = self.cx.open.last_mut().expect("a line is read in an open scope");
        open.runs.retain(|&s| !(cell.start <= s && s < to));
        if group {
            open.runs.push(cell.start);
        }
    }

    /// What stands for `node` once the pass has run it here, holding what its run gave: a node
    /// it gave, a `dyad`'s, a type or text, on the store's copy of it ([`dyad_place::stable`]),
    /// which a node a place keeps, read or handed on, stays the place's, and one the run made,
    /// a `-> dyad` call's, is freed once copied; a read of a place that holds nothing yet, or a
    /// node that ends where it lives ([`ends_where_it_lives`]), as itself, which its line reads
    /// when it runs; a `[…]` as itself, each of its items that runs standing for the value it
    /// gave; a type written as a value as the row of what stands for that type; a group as the
    /// group of what stands for each member, each member that runs run
    /// once, in written order, so every operator over it applies to the values its members gave
    /// (›`and`/`or` on non-booleans build a group; every operator on a group applies to each
    /// member‹ [[R37]]); a value whose type keeps it in its bytes, in a new node of its type the
    /// store holds. Any other value, text a call gave among them, one with an end of its own, and
    /// one whose type `node` gives with marks, a name's, a field's or a call's, stands as a `ran`
    /// node of that type, marks and all, which gives what the run gave, so what reads it reads
    /// what read the node it ran (›A type's attributes are one relation node, its type: `x := mut
    /// i32 5`; the binding holds none‹ [[R381]]); what takes it, or the line's end, ends it
    /// (›Holding is decided at the binding site, parameters included‹ [[R61]]). A statement is
    /// refused at `at`, with nothing run.
    ///
    /// # Safety
    /// `node` must be a reduced dyad this parser built into its store.
    unsafe fn ran_value(&mut self, at: usize, node: DyadPtr) -> Result<DyadPtr, ParseError> {
        use crate::identities::drop_model::{teardown_of, teardown_of_type, Teardown};
        use crate::identities::read::{self, place_layout, Read};
        use crate::identities::{dyad_place, gate, ran, type_value};
        let types = self.types;
        if let Some(held) = type_value::held(types, node) {
            let stood = self.ran_value(at, held)?;
            return Ok(type_value::build(self.rt.store, types, stood));
        }
        if dyad::ty(node) == types.square_brackets {
            self.ran_items(at, node)?;
            return Ok(node);
        }
        if let Some((connective, a, b)) = self.group_built(node) {
            let mut members = [a, b];
            for member in &mut members {
                if self.standing(&Cell::built(*member), None, None, false).is_some() {
                    *member = self.ran_value(at, *member)?;
                }
            }
            let [a, b] = members;
            return crate::identities::group::join(self.rt.store, types, connective, a, b)
                .map_err(|e| self.fail_at(at, e));
        }
        let out = read::value_type(types, node).map_err(|e| self.fail_at(at, e))?;
        let ends = teardown_of(types, node) != Teardown::Nothing;
        let layout = place_layout(types, out).map(|(r, _)| r);
        let place = self.reads_a_place(node);
        if out == types.dyad_
            || out == types.type_
            || (place && matches!(layout, Some(Read::Container(_))))
        {
            let held = self.run_on_pass(node).map_err(ParseError::Run)? as usize as DyadPtr;
            if place && (held.is_null() || ends_where_it_lives(types, dyad::ty(held))) {
                return Ok(node);
            }
            if held.is_null() {
                return Err(self.fail_at(at, ParseError::Run(crate::run::RunError::NullPointer)));
            }
            if crate::identities::type_identity_of(types, held).is_some() {
                return Ok(held);
            }
            let by = dyad_place::given_by(types, node);
            let stood = dyad_place::stable(self.rt.store, types, held, by);
            if stood != held {
                self.kept.stands_for(stood, node);
            }
            if stood == held || !ends {
                return Ok(stood);
            }
            dyad_place::release(&mut self.rt, held as i64);
            // A value with an end of its own moved into the store's copy, which then stands as
            // one its line made.
            let ty = dyad::ty(stood);
            return match read::carry_of(types, ty) {
                Some(carry) if teardown_of_type(types, ty) != Teardown::Nothing => {
                    let word = dyad_place::value_in(
                        self.rt.store,
                        carry,
                        stood,
                        dyad_place::GivenBy::Place,
                    );
                    Ok(self.stand_ran(word, ty))
                }
                _ => Ok(stood),
            };
        }
        let marked = gate::marked_type(types, node);
        let given = if gate::is_node(marked) && gate::under(marked) == out { marked } else { out };
        let carry = read::carry_of(types, out);
        let (stood, word) = match (layout, carry) {
            (Some(Read::Container(_)), _) | (_, None) => {
                (None, self.run_on_pass(node).map_err(ParseError::Run)?)
            }
            (_, Some(carry)) => {
                let run = dyad_place::build_new_node(self.rt.store, types, node, out);
                let held = self.run_on_pass(run).map_err(ParseError::Run)? as usize as DyadPtr;
                let stood = dyad_place::take_over(&mut self.rt, held);
                (
                    Some(stood),
                    dyad_place::value_in(self.rt.store, carry, stood, dyad_place::GivenBy::Place),
                )
            }
        };
        let stood = match stood {
            Some(stood) if !ends && given == out => stood,
            _ if ends => self.stand_ran(word, given),
            _ => ran::build(self.rt.store, types, word, false, given),
        };
        self.kept.stands_for(stood, node);
        Ok(stood)
    }

    /// A `ran` node of `out` giving `word`, a value with an end of its own the pass ran early,
    /// which what takes it, or its line's end, ends.
    fn stand_ran(&mut self, word: i64, out: DyadPtr) -> DyadPtr {
        let ran = crate::identities::ran::build(self.rt.store, self.types, word, true, out);
        self.rt.stand(ran);
        self.cx.open.last_mut().expect("a line is read in an open scope").stood.push(ran);
        ran
    }

    /// Each item of the `[…]` `list` that runs runs, in order, and stands in its place for the
    /// value it gave, which the call that takes the list reads.
    ///
    /// # Safety
    /// `list` must be a closed `[…]` this parser built into its store.
    unsafe fn ran_items(&mut self, at: usize, list: DyadPtr) -> Result<(), ParseError> {
        use crate::identities::scope;
        let items = scope::exprs_of(list).map_or_else(Vec::new, <[_]>::to_vec);
        for (i, item) in items.into_iter().enumerate() {
            if self.item_runs(item) {
                let value = self.ran_value(at, item)?;
                scope::set_item(list, i, value);
            }
        }
        Ok(())
    }

    /// Whether `item`, a line of a closed `[…]`, holds something that runs.
    ///
    /// # Safety
    /// `item` must be a reduced dyad this parser built into its store.
    unsafe fn item_runs(&self, item: DyadPtr) -> bool {
        if dyad::ty(item) != self.types.square_brackets {
            return self.standing(&Cell::built(item), None, None, false).is_some();
        }
        let items = crate::identities::scope::exprs_of(item).unwrap_or(&[]);
        items.iter().any(|&i| self.item_runs(i))
    }

    /// `e` with its caret at `at`, for a constructor refusing an operand it read.
    pub(crate) fn fail_at(&mut self, at: usize, e: ParseError) -> ParseError {
        self.cx.pos = at;
        e
    }

    /// The operand of `move`/`free` at `k` of `tape`, taken off it: a place as the node it is
    /// reached through (`read::place_node`), never an `addr`, a value no name holds, or a hole. A
    /// bare name or a path `name.field` comes back with the `Ended` the caller hands to
    /// `mark_dead`; a name from outside a loop or `fn` body is refused, and so is one the run
    /// starts with. `moves` is `move`'s operand, which may be a cell of the block a type's own
    /// code holds ([`Self::own_block_field`]).
    pub(crate) fn place_operand_cell(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
        moves: bool,
    ) -> Result<Taken, ParseError> {
        self.take_held(tape, k)?;
        let Some(&cell) = tape.at(k) else {
            return Err(ParseError::MissingOperand);
        };
        // A name whose instances' `parse` woke it, or a built bracket of one line whose line is a
        // name, stands constructed and gives that name's binding as its value.
        let value = cell.value(self.types);
        // SAFETY: a cell's dyad is null or a dyad from the store.
        let woke = cell.constructed
            && !value.is_null()
            && unsafe { dyad::ty(value) } == self.types.binding_;
        // A bare field of the body's value reaches its place as a path does.
        // SAFETY: as above.
        let field = !cell.constructed
            && !value.is_null()
            && unsafe { crate::identities::this::is_field_read(self.types, value) };
        let taken = if cell.constructed && !woke || field {
            // SAFETY: as above.
            if unsafe { self.types.is_hole(value) } {
                Taken::Hole(cell.start)
            } else {
                // SAFETY: as above.
                match unsafe {
                    crate::identities::read::place_node(self.rt.store, self.types, value)
                }
                .map_err(ParseError::Run)?
                {
                    Some(place) => {
                        let ended = self.ended_path(place, &cell, moves)?;
                        // SAFETY: `place` is a reduced dyad from the store.
                        unsafe { crate::identities::slots::places_along(self.types, place) };
                        Taken::Place(place, ended)
                    }
                    // What an `@dyad` points at is no place, and something else owns it.
                    // SAFETY: as above.
                    None if unsafe {
                        crate::identities::dyad_place::pointed_through(self.types, value)
                    }
                    .is_some() =>
                    {
                        return Err(self.fail_at(cell.start, ParseError::EndThroughBorrow));
                    }
                    None => Taken::Value(value, cell.start),
                }
            }
        } else {
            // The name the lexer resolved, as every operand's is ([`Self::as_operand`]); a fresh
            // spelling is resolved again for the precise error, and a name read through to the
            // node it holds by its spelling.
            let lexed = if woke { value } else { cell.binding(self.types) };
            let (identity, binding, scope) = if lexed.is_null() {
                let resolved = if cell.is_fresh(self.types) {
                    self.resolve_fresh(cell.spelling())
                } else {
                    self.cx.scopes.resolve_written(self.trie, cell.spelling())
                };
                let r = match resolved {
                    Ok(r) => r,
                    Err(e) => {
                        self.cx.pos = cell.start;
                        return Err(ParseError::Resolve(e));
                    }
                };
                (r.identity, r.binding, r.scope)
            } else {
                // SAFETY: a woke cell's value and a lexed cell's binding are binding dyads.
                let b = unsafe { Binding::read(lexed) };
                // SAFETY: as above.
                (unsafe { b.names(lexed) }, lexed, b.scope)
            };
            if !woke && self.ctor_of(self.stands_for(binding, identity)).is_some() {
                return Err(ParseError::MissingOperand);
            }
            if identity == self.types.unknown {
                tape.remove(k);
                return Ok(Taken::Hole(cell.start));
            }
            // Every section reads the arche's names, an import included, so ending one
            // here would end it there, through whichever copy of its record it is read by:
            // stand-in for #35.
            let home = if binding.is_null() {
                scope
            } else {
                // SAFETY: a resolved binding is a binding dyad from the store, and so is its
                // origin.
                unsafe { Binding::read(Binding::origin_of(binding)) }.scope
            };
            // SAFETY: a binding's scope is null or a scope node from the store.
            let of_start = unsafe { crate::identities::carried::is_section(self.types, home) };
            if home == self.types.root_scope || of_start {
                self.cx.pos = cell.start;
                return Err(ParseError::EndsPrimordialName(Box::new(cell.spelling().into())));
            }
            // SAFETY: a resolved scope, and a lexed binding's, is the scope node from the store
            // that declares the name.
            if unsafe { self.ends_outer_name(scope, binding) } {
                self.cx.pos = cell.start;
                return Err(ParseError::MoveOfOuterName);
            }
            self.check_made(binding)?;
            self.note_outer_read(binding);
            Taken::Place(identity, Some(Ended::name(binding)))
        };
        if let Taken::Place(node, _) | Taken::Value(node, _) = taken {
            // SAFETY: `node` is a resolved dyad from the store.
            unsafe {
                self.check_capture(node)?;
            }
        }
        tape.remove(k);
        Ok(taken)
    }

    /// The field path `place` is, from a name through fields at any depth, which a `move` or
    /// `free` here ends as it would the bare name (DESIGN ›`move` and `free` take a field path
    /// too‹); `None` for a place that is no field, and for a field of the value a type's `free`
    /// or `parse` body works on. A field the parse cannot follow back to a name that holds it
    /// is refused where `cell`, the operand's, stands: through a pointer, an element, a value
    /// no name holds or a borrow, or of a `static` function's own value. A cell that holds a value
    /// with an end is refused where something it is reached through only borrows it, but for a
    /// move, `moves`, out of the block a type's own code holds.
    fn ended_path(
        &mut self,
        place: DyadPtr,
        cell: &Cell,
        moves: bool,
    ) -> Result<Option<Ended>, ParseError> {
        use crate::identities::drop_model::{
            cell_teardown, freeing_holder, is_owning_place, path_borrows,
        };
        use crate::identities::this::{field_path, FieldPath};
        let (at, held) = (cell.start, self.settled_type(cell.root));
        // SAFETY: `place` is a reduced dyad from the store.
        let owns = unsafe {
            self.is_owning_read(place)
                || is_owning_place(self.types, place)
                || cell_teardown(self.types, place).is_some()
        };
        // SAFETY: `place` is a reduced dyad from the store, the cell's root null or a binding.
        let (binding, path) = match unsafe { field_path(self.types, place, cell.root, held) } {
            // A field of a node the parse holds is read as the node its slot holds.
            FieldPath::NoField if !cell.target.0.is_null() => (cell.target.0, vec![cell.target.1]),
            FieldPath::NoField => {
                // Judged as written: a call's place lies in its callee, reached through a parameter.
                let own_block = moves && self.own_block_field(place).is_some();
                if owns && !own_block {
                    // SAFETY: the cell's dyad is a reduced dyad from the store.
                    if unsafe { self.reached_through_borrow(cell.value(self.types)) } {
                        return Err(self.fail_at(at, ParseError::EndThroughBorrow));
                    }
                }
                return Ok(None);
            }
            FieldPath::Unfollowed => return Err(self.fail_at(at, ParseError::UnfollowedPath)),
            FieldPath::From(binding, path) => (binding, path),
        };
        match self.own_value_borrowed(binding) {
            Some(false) => return Ok(None),
            Some(true) => return Err(self.fail_at(at, ParseError::UnfollowedPath)),
            None => {}
        }
        // SAFETY: `binding` and the path's fields are binding dyads from the store.
        unsafe {
            if self.ends_outer_name(Binding::read(binding).scope, binding) {
                return Err(self.fail_at(at, ParseError::MoveOfOuterName));
            }
            if owns && path_borrows(self.types, binding, &path) {
                return Err(self.fail_at(at, ParseError::UnfollowedPath));
            }
            if let Some(k) = freeing_holder(self.types, binding, &path) {
                let spelled = |n: usize| {
                    let steps = std::iter::once(binding).chain(path[..n].iter().copied());
                    steps.map(|b| Binding::spelling(b)).collect::<Vec<_>>().join(".")
                };
                let spelled = (spelled(path.len()), spelled(k));
                return Err(self.fail_at(at, ParseError::EndUnderFree(Box::new(spelled))));
            }
        }
        Ok(Some(Ended { binding, path }))
    }

    /// The field whose block `place` is a cell of, `(ptr + k)@` or `ptr@`, where `ptr` is a field
    /// declared `own @T` of the value the `static` function being read is about: the block only
    /// that type's own code moves out of (›Growing an array moves the bytes, as Rust does: the old
    /// block is freed without running the elements' `free`‹ [[R398]]). `None` for any other place.
    pub(crate) fn own_block_field(&self, place: DyadPtr) -> Option<DyadPtr> {
        use crate::identities::{binary::step_base, drop_model::is_owning_place, pointer, this};
        let def = self.about_value().filter(|d| !d.in_parse && !d.in_free)?;
        let types = self.types;
        // SAFETY: `place` is a reduced dyad from the store, and so is a dereference's pointer.
        unsafe {
            if dyad::ty(place) != types.deref_ || !pointer::field_of(place).is_null() {
                return None;
            }
            let base = step_base(types, pointer::deref_parts(place).0);
            let (into, field) = this::field_step(types, base)?;
            let owned = into == def.this_param && !field.is_null() && is_owning_place(types, base);
            owned.then_some(field)
        }
    }

    /// Whether `place` is `(ptr + size)@`, the cell just past the last element of the block of
    /// [`Self::own_block_field`], where `size` is the value's own field of that spelling: a write
    /// there fills it for the first time (›`vec T` is the growing array, a type of its own beside
    /// `array`, which never grows; the two merge into one definition once `macro` and `inline`
    /// are built‹ [[R401]]).
    pub(crate) fn is_slot_past_size(&self, place: DyadPtr) -> bool {
        use crate::identities::{binary::step_parts, pointer, this};
        let (Some(def), Some(_)) = (self.about_value(), self.own_block_field(place)) else {
            return false;
        };
        let types = self.types;
        // SAFETY: `place` is a dereference of the store, its pointer and the step's parts too.
        unsafe {
            let Some((base, k)) = step_parts(types, pointer::deref_parts(place).0) else {
                return false;
            };
            let direct =
                this::field_step(types, base).is_some_and(|(into, _)| into == def.this_param);
            direct
                && this::field_step(types, k).is_some_and(|(into, field)| {
                    into == def.this_param && !field.is_null() && Binding::spelling(field) == "size"
                })
        }
    }

    /// A move at `at` out of the block `field` holds, which the `static` function being read must
    /// give up after it by writing `field` ([`Self::note_receiver_write`]).
    pub(crate) fn note_block_move(&mut self, field: DyadPtr, at: usize) {
        let open = self.cx.scopes.open.clone();
        if let Some(def) = self.cx.definitions.last_mut() {
            def.moved_out.push((field, at, open));
        }
    }

    /// A `defer` whose body was read since `from`. It runs as its scope ends, which the move
    /// checks do not place among the lines around it, so a move in it that it does not give up
    /// itself is refused at the move.
    pub(super) fn check_defer_gives_up_blocks(&mut self, from: usize) -> Result<(), ParseError> {
        let Some(def) = self.cx.definitions.last() else {
            return Ok(());
        };
        let Some(&(field, at, _)) = def.moved_out.iter().find(|&&(_, at, _)| at >= from) else {
            return Ok(());
        };
        // SAFETY: a moved-out field is a field's binding dyad from the store.
        let spelled = unsafe { Binding::spelling(field) };
        Err(self.fail_at(at, ParseError::BlockMoveInDefer(Box::new(spelled))))
    }

    /// The `static` function just read ends with a move out of a block it kept: refused at the
    /// move.
    pub(super) fn check_blocks_given_up(&mut self) -> Result<(), ParseError> {
        let Some(def) = self.cx.definitions.last_mut() else {
            return Ok(());
        };
        let Some((field, at, _)) = def.moved_out.drain(..).next() else {
            return Ok(());
        };
        // SAFETY: a moved-out field is a field's binding dyad from the store.
        let spelled = unsafe { Binding::spelling(field) };
        Err(self.fail_at(at, ParseError::BlockKeptAfterMove(Box::new(spelled))))
    }

    /// A `return` at `at` that leaves the `static` function being read, not a function written
    /// inside it, while a move out of a block it holds still waits for the write that gives the
    /// block up: refused there.
    pub(super) fn check_exit_gives_up_blocks(&mut self, at: usize) -> Result<(), ParseError> {
        match self.block_move_waiting(0) {
            Some(field) => Err(self.fail_at(at, ParseError::ExitKeepsBlock(Box::new(field)))),
            None => Ok(()),
        }
    }

    /// A loop read since `from`, during which the function's exits from the `exits`th on were
    /// written: a move in it that still waits for the write giving its block up is followed on
    /// the next pass by each of those exits, so the first is refused, as one written after the
    /// move is.
    pub(super) fn check_exits_on_next_pass(
        &mut self,
        (from, exits): (usize, usize),
    ) -> Result<(), ParseError> {
        let frame = self.cx.frames.last();
        let Some(exit) = frame.and_then(|f| f.returns.get(exits..)?.first()).map(|r| r.at) else {
            return Ok(());
        };
        match self.block_move_waiting(from) {
            Some(field) => Err(self.fail_at(exit, ParseError::LoopExitKeepsBlock(Box::new(field)))),
            None => Ok(()),
        }
    }

    /// The spelling of the field whose block a move written at `from` or after left waiting for
    /// the write that gives it up, while the function being read is the `static` one that moved.
    fn block_move_waiting(&self, from: usize) -> Option<String> {
        let def = self.cx.definitions.last()?;
        let &(field, _, _) = def.moved_out.iter().find(|&&(_, at, _)| at >= from)?;
        if def.this_param.is_null() {
            return None;
        }
        let frame = self.cx.frames.last()?.frame;
        // SAFETY: the receiver is a binding dyad from the store, and so is a moved-out field.
        unsafe { (frame == Binding::read(def.this_param).frame).then(|| Binding::spelling(field)) }
    }

    /// Whether `place` is reached through something that only borrows it
    /// (`drop_model::only_borrows`): a cell through its pointer, past the steps `p + k`, and
    /// whatever that pointer is reached through in turn; a field path through its name and fields.
    ///
    /// # Safety
    /// `place` must be a reduced dyad from the store.
    unsafe fn reached_through_borrow(&self, place: DyadPtr) -> bool {
        use crate::identities::drop_model::{only_borrows, path_borrows};
        use crate::identities::this::{field_path, FieldPath};
        let types = self.types;
        if dyad::ty(place) == types.deref_ {
            let (pointer, _, _) = crate::identities::pointer::deref_parts(place);
            let pointer = crate::identities::binary::step_base(types, pointer);
            return only_borrows(types, pointer) || self.reached_through_borrow(pointer);
        }
        let null = std::ptr::null_mut();
        let FieldPath::From(name, path) = field_path(types, place, null, null) else {
            return false;
        };
        self.own_value_borrowed(name).unwrap_or_else(|| path_borrows(types, name, &path))
    }

    /// Whether the value the body being defined works on, when `name` is it, is borrowed there:
    /// a `static` function's own value is, the one a type's own `free` or `parse` body ends or
    /// builds is not. `None` for any other name.
    fn own_value_borrowed(&self, name: DyadPtr) -> Option<bool> {
        let def = self.cx.definitions.last().filter(|d| d.this_param == name)?;
        Some(!(def.in_parse || def.in_free))
    }

    /// The read a prefix word that takes its side whole makes (`return x`, `try x`, `alloc`'s
    /// count and value): its side as it stands, so a word there not built yet is built first, as
    /// `move p` in `return move p`.
    pub(crate) fn take_right(&mut self, tape: &mut ParsingTape) -> Result<DyadPtr, ParseError> {
        let Some(cell) = self.side_at(tape, 1)? else {
            return Err(ParseError::MissingOperand);
        };
        let node = self.as_operand(cell)?;
        tape.remove(1);
        Ok(node)
    }

    /// The read a prefix operation makes of its side (`not x`, a prefix `-`): read as an infix
    /// reads each of its sides ([`Self::operands`]).
    pub(crate) fn operand_right(&mut self, tape: &mut ParsingTape) -> Result<DyadPtr, ParseError> {
        let Some([operand]) = self.operands(tape, [1], Taker::Operation)? else {
            return Err(ParseError::MissingOperand);
        };
        tape.remove(1);
        Ok(operand)
    }

    /// What a type or a gate word at the center takes from its right, the cell at `k`: a built
    /// value or a bare name, what is built at discovery (`.`, `@`, a call) finished before it, a
    /// held `( … )`, built as it is taken, `?`, and a word of its own rank, built before it since
    /// each associates right. `None` where it stands alone: nothing there, a `[ … ]`, a list that
    /// only `array` takes as its own, or a word of a later rank still to be built (`+`, `not`, a
    /// negating `-`), which it does not start, so `i32 -m` is written `i32 (-m)` (›Every identity
    /// has a `parse_rank`, and `(` works in two steps‹ [[R259]]).
    pub(crate) fn type_operand(
        &mut self,
        tape: &mut ParsingTape,
        k: isize,
    ) -> Result<Option<Cell>, ParseError> {
        let list = tape
            .in_reach(k)
            .is_some_and(|c| c.held.is_some() && self.cell_identity(c) == self.types.open_sq_);
        if list {
            return Ok(None);
        }
        let Some(mut cell) = self.cell_at(tape, k)? else { return Ok(None) };
        if self.is_operand_cell(&cell) {
            return Ok(Some(cell));
        }
        if !self.reads_built(&cell) {
            return Ok(None);
        }
        // It stands unbuilt only to wake its type's parse, so its node is the value taken.
        cell.constructed = true;
        Ok(Some(cell))
    }

    /// Whether the cell right of the center is the unconstructed marker word `id`.
    pub(crate) fn marker_right(&self, tape: &ParsingTape, id: DyadPtr) -> bool {
        tape.at(1).is_some_and(|cell| !cell.constructed && self.cell_identity(cell) == id)
    }

    /// Reject a capture: a name of an enclosing function's frame, not the innermost open
    /// one. v1 has no closures; reading one would resolve against the wrong activation
    /// record at run time. A `static` initializer runs at the definition, where no call of
    /// the functions open around it is live.
    ///
    /// # Safety
    /// `node` must be a resolved dyad from the store.
    pub(super) unsafe fn check_capture(&self, node: DyadPtr) -> Result<(), ParseError> {
        let node = self.types.through(node);
        match self.types.frame_of(node) {
            Some((crate::binding::Frame::Call(f), _)) => self.reach_frame(f),
            _ => Ok(()),
        }
    }

    /// Whether the line being read reaches the frame of the function `f`: only from `f`'s own
    /// body, in a call of it, which a value made once at its definition is not.
    pub(super) fn reach_frame(&self, f: DyadPtr) -> Result<(), ParseError> {
        if let Some(at) = self.cx.once_at {
            if self.cx.frames[..at].iter().any(|open| open.frame == f) {
                return Err(ParseError::OnceReadsUnmade);
            }
        }
        if self.cx.frames.last().is_none_or(|open| open.frame != f) {
            return Err(ParseError::CapturedLocal);
        }
        Ok(())
    }

    /// Whether a `move` or `free` here of `binding`, which `scope` holds, ends a name declared
    /// outside the loop or function body around it, so the next pass or call would find it dead:
    /// a name of a scope opened before that body, or a file's name, whose place the file keeps
    /// for the run however an `import` in the body set it there: stand-in for #692. A field's
    /// default runs again for each new value, so any name but its own is such a name.
    ///
    /// # Safety
    /// `scope` must be null or a scope node from the store.
    pub(super) unsafe fn ends_outer_name(&self, scope: DyadPtr, binding: DyadPtr) -> bool {
        // SAFETY: the caller's contract; the parser opens only scope nodes from the store, and
        // its hole is never the innermost.
        unsafe {
            self.names_field_type()
                || self.cx.scopes.crosses_fence(scope)
                || self.imports.is_file_name(self.types, binding) && self.cx.scopes.in_fence()
        }
    }

    /// A value made once (`static`) runs at parse, where a name of the
    /// loop or branch around it has no value yet.
    pub(super) fn check_made(&self, binding: DyadPtr) -> Result<(), ParseError> {
        // A bare field of the body's value has no binding.
        if self.cx.once_at.is_none() || binding.is_null() {
            return Ok(());
        }
        // SAFETY: a non-null `binding` is the binding dyad the resolver returned for the name.
        if unsafe { Binding::read(binding) }.unmade {
            return Err(ParseError::OnceReadsUnmade);
        }
        Ok(())
    }

    /// The code being read reads `binding`: a held build's recording hears it, and the innermost
    /// open function lists it where it is an outer name.
    pub(super) fn note_outer_read(&mut self, binding: DyadPtr) {
        if let Some(read) = self.heard_read(binding) {
            self.note_fact(read);
        }
    }

    /// What [`Self::note_outer_read`] has yet to tell the innermost open function.
    fn heard_read(&mut self, binding: DyadPtr) -> Option<Fact> {
        if binding.is_null() {
            return None;
        }
        // SAFETY: a non-null binding came from the resolver or a function's list: a binding dyad.
        unsafe { self.hear_read(binding) };
        let (outer, owner) = self.read_of(binding);
        outer.then(|| {
            self.note_own_name(owner, binding);
            Fact::Name(binding)
        })
    }

    /// Whether `binding` is an outer name of the innermost open function, its scope lying below
    /// that one's parameter scope, and the open function that declares it, or null. A scope on no
    /// stack (a section's), and a file's name, lie below every function.
    fn read_of(&self, binding: DyadPtr) -> (bool, DyadPtr) {
        let nobody = std::ptr::null_mut();
        // The name of the held type being built stands for its node, no place of the call.
        if binding.is_null() || self.cx.frames.is_empty() || binding == self.cx.held_own.0 {
            return (false, nobody);
        }
        // SAFETY: a binding from the resolver or a list; its scope is null or a scope node.
        let depth = unsafe { self.cx.scopes.position(Binding::read(binding).scope) }.unwrap_or(0);
        let inside = self.cx.frames.partition_point(|frame| frame.below <= depth);
        // A file's name lies below every function, wherever its copy stands: stand-in for #692.
        if inside == 0 || self.imports.is_file_name(self.types, binding) {
            return (true, nobody);
        }
        let owner = &self.cx.frames[inside - 1];
        // One reopened for a held line stands for the functions around it too.
        let owner = if owner.below > 0 { owner.frame } else { nobody };
        (inside < self.cx.frames.len(), owner)
    }

    /// The code being read takes `facts` from `callee`, whose body reads the outer names `names`,
    /// so far or in all. The function that declares one is told here: a `run` body that reads it is
    /// read with no function around it open.
    fn take_facts(&mut self, callee: DyadPtr, names: impl Iterator<Item = DyadPtr>, facts: u8) {
        let mut given = Vec::new();
        for name in names {
            if self.done_there.own.contains(&name) {
                continue;
            }
            let (outer, owner) = self.read_of(name);
            self.note_own_name(owner, name);
            if outer {
                given.push(Fact::Name(name));
            }
        }
        if !self.await_facts(callee, facts) {
            self.note_facts(given);
        }
    }

    /// Where the scope `binding` was declared in stands on the open stack, `0` for a scope on no
    /// stack, a section's.
    fn scope_depth(&self, binding: DyadPtr) -> usize {
        // A file's name lies below every function, wherever its copy stands: stand-in for #692.
        if self.imports.is_file_name(self.types, binding) {
            return 0;
        }
        // SAFETY: a binding from the resolver or a list; its scope is null or a scope node.
        unsafe { self.cx.scopes.position(Binding::read(binding).scope) }.unwrap_or(0)
    }

    /// The code being read does what a caller of the innermost open function sees: that
    /// function's [`EFFECT_RUNS`].
    pub(crate) fn note_effect(&mut self) {
        self.note_effect_bits(EFFECT_RUNS);
    }

    /// The code being read does or reads what is known only when it runs: the innermost open
    /// function's [`EFFECT_UNSEEN`].
    pub(crate) fn note_unseen(&mut self) {
        self.note_effect_bits(EFFECT_UNSEEN);
        self.note_moves(Moves::UNKNOWN);
    }

    fn note_effect_bits(&mut self, bits: u64) {
        self.hear_effect(bits);
        self.note_fact(Fact::Effect(bits));
    }

    /// A node built here calls `callee` each time the code being read runs: what the callee does
    /// that a caller sees, or that is known only when it runs, so does that code, and a held
    /// build's recording folds the callee in. A body a parse or a constructor runs while the code
    /// is read is no such call. A call through a place runs a function known only when it runs.
    /// `hands` is what the node gives the callee's parameters.
    ///
    /// # Safety
    /// `callee` must be null or a dyad from the store, and a call in `hands` a call of it.
    pub(crate) unsafe fn note_call_effect(&mut self, callee: DyadPtr, hands: Hands) {
        let through_place = !callee.is_null()
            && crate::identities::fn_mod::place_signature(self.types, callee).is_some();
        let bits = if through_place { EFFECT_RUNS | EFFECT_UNSEEN } else { fn_effect(callee) };
        self.note_effect_bits(bits);
        if through_place && !self.is_own_function_place(callee) {
            self.note_moves(Moves::UNKNOWN);
        }
        let awaited = self.await_facts(callee, facts::EFFECT | facts::MOVES);
        self.note_moves_through(callee, hands, awaited);
        self.hear_call(callee);
    }

    /// An `=` writes `place`, as `=` read it: what a caller sees where the place lies outside the
    /// innermost open function's own frame, and, while a held build records, outside the type.
    pub(crate) fn note_place_write(&mut self, place: &Cell) {
        let owner = self.place_owner(place);
        // SAFETY: an owner is a binding dyad from the store.
        unsafe { self.hear_write(owner) };
        let own = match (owner, self.cx.frames.last()) {
            // SAFETY: as above.
            (Some(root), Some(frame)) => unsafe {
                Binding::read(root).storage(self.types)
                    == Some(crate::binding::Frame::Call(frame.frame))
            },
            _ => false,
        };
        if !own {
            self.note_fact(Fact::Effect(EFFECT_RUNS));
        }
    }

    /// The name whose bytes the place `=` writes lies in: the name itself, or the name a field of
    /// it is reached from by `.` alone and through no pointer; `None` for any other place.
    fn place_owner(&self, place: &Cell) -> Option<DyadPtr> {
        use crate::identities::{hole, numtype};
        let types = self.types;
        let root = if place.root.is_null() { place.value(self.types) } else { place.root };
        // SAFETY: a cell's dyad, root and path are null or dyads from the store, a path an
        // `array` of binding dyads.
        unsafe {
            if root.is_null() || dyad::ty(root) != types.binding_ {
                return None;
            }
            if place.root.is_null() {
                return Some(root);
            }
            if place.path.is_null() {
                return None;
            }
            let path = crate::identities::array::items(place.path);
            if path.first() != Some(&root) {
                return None;
            }
            let mut ty = types.type_of(root);
            for &field in path.iter().skip(1) {
                if ty.is_null() || numtype::is_pointer_type(ty) {
                    return None;
                }
                ty = hole::type_in(Binding::read(field).dyad);
            }
            Some(root)
        }
    }

    /// A call is a use of every outer name the callee's body reads (DESIGN
    /// ›`move` and `free` are static‹): each listed binding is checked as a bare
    /// use here would be, and joins the lists of the functions being parsed.
    ///
    /// # Safety
    /// `callee` must be null or a dyad from the store.
    pub(crate) unsafe fn check_call_reads(&mut self, callee: DyadPtr) -> Result<(), ParseError> {
        // SAFETY: as this function's.
        let (reads, unknown) = unsafe { self.checked_reads(callee) }?;
        // A line that runs now has not reached a `?` read later, and does not run again.
        let facts = if self.runs_now() { facts::NAMES } else { facts::READS };
        self.take_facts(callee, reads.iter().copied(), facts);
        if !unknown.is_null() {
            // SAFETY: a function's `FN_UNKNOWN`, and what a place keeps of one, is an
            // `unwritten` node.
            unsafe { self.note_unwritten(unknown) }?;
        }
        Ok(())
    }

    /// `written` is written into a place, or handed to a parameter, of a signature, so every call
    /// of it there has no value to work on (›A bare call of a `static` function works on the value
    /// the calling body is about‹ [[R238]]): a function that uses a field of its value is
    /// refused, named as `written` spells it, else as `place`.
    ///
    /// # Safety
    /// `written` must be a reduced dyad from the store.
    pub(crate) unsafe fn refuse_needs_value(
        &mut self,
        written: DyadPtr,
        place: &str,
    ) -> Result<(), ParseError> {
        let types = self.types;
        // SAFETY: as this function's.
        unsafe {
            let f = types.through(written);
            let uses = fn_receiver(f) != 0;
            if !self.takes_this(f) || !uses && !self.is_unfinished(f) {
                return Ok(());
            }
            let named = dyad::ty(written) == types.binding_;
            let name = if named { Binding::spelling(written) } else { place.into() };
            // The member itself, `t.k`, is reached through a value as `v.k`; an alias is not.
            let member = named && crate::identities::gate::name_has(types, written, types.static_);
            let refused = ParseError::StaticFnNeedsValue { name: Box::new(name), member };
            if uses {
                return Err(refused);
            }
            self.refuse_if_uses(f, RECEIVER_READS | RECEIVER_WRITES, refused)
        }
    }

    /// `value`, written at `at`, is written into `place`, a name of a signature: the write is a
    /// call of each function it hands over, checked as one, and refused where that function reads
    /// a name declared inside the scope of `place`, or of a place that may come to run what
    /// `place` holds, which ends first; what each reads stays in use for every later call through
    /// those places. A function a parameter received stays in its call, so only a place of the
    /// callee's own frame takes it, and only where every place written with it whole is one too.
    /// Nothing is kept of a write that is refused.
    ///
    /// # Safety
    /// `place` must be a binding dyad, and `value` a reduced dyad, from the store.
    pub(crate) unsafe fn note_function_write(
        &mut self,
        place: DyadPtr,
        value: DyadPtr,
        at: usize,
    ) -> Result<(), ParseError> {
        use crate::identities::{drop_model, fn_mod, gate};
        let types = self.types;
        // SAFETY: as this function's.
        if unsafe { fn_mod::place_signature(types, place) }.is_none() {
            return Ok(());
        }
        let places = &self.places;
        // SAFETY: as this function's.
        let received =
            unsafe { drop_model::hands_on_received(types, value, &|b| places.received(b)) };
        let mut takes_received = Vec::new();
        if received {
            let own = |p: DyadPtr| {
                self.cx.frames.last().is_some_and(|frame| {
                    // SAFETY: `place`, and each place written with one whole, is a binding dyad.
                    unsafe {
                        Binding::read(p).storage(types)
                            == Some(crate::binding::Frame::Call(frame.frame))
                    }
                })
            };
            let (mut through, mut seen) = (vec![place], HashSet::from([place]));
            while let Some(p) = through.pop() {
                if !own(p) {
                    return Err(ParseError::ReceivedFunctionLeaves);
                }
                // A place that holds one already passed this test with every place written with
                // it whole, and each of those holds it too.
                if self.places.received(p) {
                    continue;
                }
                takes_received.push(p);
                for &(holder, whole) in self.places.holders(p) {
                    if whole && seen.insert(holder) {
                        through.push(holder);
                    }
                }
            }
        }
        let mut leaves = Vec::new();
        // SAFETY: as this function's.
        unsafe { drop_model::handed_leaves(types, value, &mut leaves) };
        // SAFETY: as this function's.
        unsafe {
            if self.is_own_function_place(place) {
                self.note_handed_moves(value);
            }
        }
        let (shallow, near) = match self.places.held.get(&place) {
            Some(held) => held.shallow,
            None => (self.scope_depth(place), place),
        };
        // SAFETY: as this function's.
        let into: Rc<str> = unsafe { Binding::spelling(place) }.into();
        let at: Rc<str> = self.place_text(at).into();
        // SAFETY: a list, and a place's, holds binding dyads from the store.
        let no_place = |name: DyadPtr| unsafe {
            !Binding::read(name).is_storage() || gate::name_has(types, name, types.static_)
        };
        let ends_first = |read: DyadPtr| ParseError::ReadEndsFirst {
            // SAFETY: as above.
            read: unsafe { Binding::spelling(read) }.into(),
            place: into.to_string().into(),
            // SAFETY: a place is a binding dyad from the store.
            holder: (near != place).then(|| unsafe { Binding::spelling(near) }.into()),
        };
        // Each name the functions written here read that `place` takes, with its depth.
        let mut reads: Vec<(HeldRead, usize)> = Vec::new();
        let mut added: HashSet<DyadPtr> = HashSet::new();
        // Each place `place` comes to run what it holds through: written whole, or read.
        let mut sources: Vec<(DyadPtr, bool)> = Vec::new();
        let mut unknown: DyadPtr = std::ptr::null_mut();
        for written in leaves {
            // SAFETY: a leaf is a reduced dyad from the store.
            unsafe { self.refuse_needs_value(written, &into) }?;
            let leaf = types.through(written);
            // SAFETY: as above.
            let whole = leaf != place
                && dyad::ty(leaf) == types.binding_
                && unsafe { fn_mod::place_signature(types, leaf) }.is_some();
            // SAFETY: a leaf is a dyad from the store, a name's a binding dyad.
            let function = unsafe {
                (dyad::ty(written) == types.binding_).then(|| Binding::spelling(written).into())
            };
            // SAFETY: a leaf is a dyad from the store.
            let (own, first) = unsafe { self.checked_reads(leaf) }?;
            if unknown.is_null() {
                unknown = first;
            }
            self.take_facts(leaf, own.iter().copied(), facts::NAMES);
            if whole {
                sources.push((leaf, true));
            }
            for &name in own {
                // SAFETY: as above.
                if name != place && unsafe { fn_mod::place_signature(types, name) }.is_some() {
                    sources.push((name, false));
                }
                if no_place(name) || self.places.holds(place, name) || !added.insert(name) {
                    continue;
                }
                let depth = self.scope_depth(name);
                if depth > shallow {
                    return Err(ends_first(name));
                }
                let read = HeldRead {
                    name,
                    place: into.clone(),
                    function: function.clone(),
                    at: at.clone(),
                };
                reads.push((read, depth));
            }
        }
        for &(source, _) in &sources {
            let deep = self.places.held.get(&source).and_then(|held| held.deep);
            if let Some((_, read)) = deep.filter(|&(depth, _)| depth > shallow) {
                return Err(ends_first(read));
            }
        }
        let depths: Vec<usize> = sources.iter().map(|&(s, _)| self.scope_depth(s)).collect();
        let places = &mut self.places;
        let mut deep = None;
        let held = places.held.entry(place).or_insert_with(|| Held::new(place, shallow));
        for (read, depth) in reads {
            if held.names.insert(read.name) {
                deep = deeper(deep, Some((depth, read.name)));
                held.reads.push(read);
            }
        }
        for (source, _) in &sources {
            deep = deeper(deep, places.held.get(source).and_then(|held| held.deep));
        }
        for (&(source, whole), depth) in sources.iter().zip(depths) {
            if !places.edges.insert((source, place, whole)) {
                continue;
            }
            if !places.edges.contains(&(source, place, !whole)) {
                places.entry(place).sources.push(source);
            }
            let held = places.held.entry(source).or_insert_with(|| Held::new(source, depth));
            held.holders.push((place, whole));
            places.shallow_to(source, (shallow, near));
        }
        places.deepen(place, deep);
        for p in takes_received {
            places.entry(p).received = true;
        }
        let mut through = if unknown.is_null() { Vec::new() } else { vec![place] };
        while let Some(p) = through.pop() {
            let held = places.entry(p);
            if held.unknown.is_null() {
                held.unknown = unknown;
                through.extend(held.holders.iter().map(|&(holder, _)| holder));
            }
        }
        Ok(())
    }

    /// A body run here, while the code around it is read, a parse's or a constructor's, uses
    /// every outer name it reads here, each checked as [`Self::check_call_reads`] checks it; the
    /// functions being parsed do not read them when they run. It is refused where it may reach
    /// a `?` written in place of code.
    ///
    /// # Safety
    /// `f` must be null or a dyad from the store.
    pub(crate) unsafe fn check_reads_now(&mut self, f: DyadPtr) -> Result<(), ParseError> {
        // SAFETY: as this function's.
        unsafe { self.checked_reads(f) }?;
        // SAFETY: as this function's.
        unsafe { self.refuse_unwritten(f, &[]) }
    }

    /// The outer names `callee`'s body reads, each checked as a bare use here would be, with the
    /// first `?` written in place of code a call of it may reach; through each place it is or
    /// its body reads, every name that may reach a call through that place is checked too.
    ///
    /// # Safety
    /// `callee` must be null or a dyad from the store.
    unsafe fn checked_reads<'l>(
        &self,
        callee: DyadPtr,
    ) -> Result<(&'l [DyadPtr], DyadPtr), ParseError> {
        // SAFETY: as this function's.
        let (own, mut unknown) = unsafe { Self::own_reads(callee) };
        let outer = || own.iter().filter(|&name| !self.done_there.own.contains(name));
        for &binding in outer() {
            // SAFETY: a function's outer list holds binding dyads from the store.
            unsafe { self.check_live(binding) }?;
        }
        for &place in outer().chain([&callee]) {
            let Some(held) = self.places.held.get(&place) else { continue };
            if unknown.is_null() {
                unknown = held.unknown;
            }
            // Every name that may reach it lies in a scope its deepest one lies in.
            // SAFETY: a place keeps binding dyads from the store.
            if let Some((_, deepest)) = held.deep.filter(|&(_, b)| !unsafe { self.in_reach(b) }) {
                // SAFETY: as above.
                let name = unsafe { Binding::spelling(deepest) };
                return Err(ParseError::Resolve(ResolveError::OutOfScope(name)));
            }
            // SAFETY: as above.
            if let Some(r) = unsafe { self.places.ended_read(place) } {
                return Err(ParseError::DeadThroughPlace(Box::new(ThroughPlace {
                    place: r.place.to_string(),
                    function: r.function.as_deref().map(str::to_string),
                    at: r.at.to_string(),
                    // SAFETY: as above.
                    read: unsafe { Binding::spelling(r.name) },
                })));
            }
        }
        Ok((own, unknown))
    }

    /// Code that runs here and was read elsewhere uses `binding`, checked as a bare use here
    /// would be.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn check_live(&self, binding: DyadPtr) -> Result<(), ParseError> {
        #[cfg(test)]
        NAMES_CHECKED.with(|n| n.set(n.get() + 1));
        // SAFETY: as this function's.
        let name = || unsafe { Binding::spelling(binding) };
        // SAFETY: as this function's.
        if !unsafe { self.in_reach(binding) } {
            return Err(ParseError::Resolve(ResolveError::OutOfScope(name())));
        }
        // What was used is a name, not a path: a name with a path ended is refused whole.
        // SAFETY: as this function's.
        if unsafe { Binding::read(binding).is_dead() || Binding::has_ended_path(binding) } {
            return Err(ParseError::Resolve(ResolveError::Dead(name())));
        }
        Ok(())
    }

    /// The defaults of a value run here, each time `node` does: what they do is checked and noted as
    /// it would be written here, done by that run.
    ///
    /// # Safety
    /// `outside` must be an answer of [`crate::identities::default::outside`], or of several.
    pub(super) unsafe fn use_outside(
        &mut self,
        node: DyadPtr,
        outside: &Rc<Outside>,
    ) -> Result<(), ParseError> {
        let deeds = self.cx.lists.deeds();
        // SAFETY: as this function's.
        let used = unsafe { self.use_here(outside) };
        self.cx.lists.all_done_by(deeds, node);
        used
    }

    /// # Safety
    /// As [`Self::use_outside`].
    unsafe fn use_here(&mut self, outside: &Rc<Outside>) -> Result<(), ParseError> {
        let mut read = Vec::new();
        for &name in &outside.names {
            // SAFETY: as this function's.
            unsafe { self.check_live(name) }?;
            self.check_made(name)?;
            read.extend(self.heard_read(name));
        }
        self.note_facts(read);
        // A branch the pass drops runs nothing.
        if outside.only_reads() || self.cx.dropping > 0 {
            return Ok(());
        }
        // SAFETY: as this function's.
        unsafe {
            let f = self.joined(outside)?;
            self.check_call_reads(f)?;
            self.note_call_effect(f, Hands::Nothing);
        }
        Ok(())
    }

    /// The function that does what `outside` does but read its names, so that a value made with it
    /// asks what a call of one function asks, whatever number of others it calls (›Reading a
    /// program takes time in step with its size; no walk runs once per path‹ [[R170]]). It is made
    /// where a value is first made with it, and again once every function it calls has been read,
    /// where one had not.
    ///
    /// # Errors
    /// What refuses one of the things it does here.
    ///
    /// # Safety
    /// As [`Self::use_outside`].
    unsafe fn joined(&mut self, outside: &Rc<Outside>) -> Result<DyadPtr, ParseError> {
        let mut todo = vec![outside.clone()];
        while let Some(next) = todo.last().cloned() {
            let known = todo.len();
            // SAFETY: a joined function is a function node.
            let joined = |of: &Outside| unsafe {
                of.joined.get().is_some_and(|f| fn_built(f) || self.is_unfinished(f))
            };
            if !joined(&next) {
                todo.extend(next.parts.iter().filter(|part| !joined(part)).cloned());
                if todo.len() > known {
                    continue;
                }
                // SAFETY: as this function's.
                next.joined.set(Some(unsafe { self.join(&next) }?));
            }
            todo.pop();
        }
        Ok(outside.joined.get().expect("joined above"))
    }

    /// [`Self::joined`] of `outside`, whose `parts` are.
    ///
    /// # Errors
    /// As that function's.
    ///
    /// # Safety
    /// As that function's.
    unsafe fn join(&mut self, outside: &Rc<Outside>) -> Result<DyadPtr, ParseError> {
        let types = self.types;
        let parts = outside.parts.iter().map(|part| part.joined.get().expect("joined before"));
        let parts: Vec<DyadPtr> = parts.collect();
        let f = self.rt.store.alloc_words(types.fn_type, &[std::ptr::null_mut(); FN_SLOTS]);
        self.open_facts(f);
        self.cx.frames.push(OpenFn::over(f, self.cx.scopes.depth(), self.cx.open.len()));
        for &name in &outside.own {
            self.note_own_name(f, name);
        }
        let around = std::mem::replace(&mut self.done_there, outside.clone());
        // SAFETY: as this function's.
        let done = unsafe { self.do_each(&outside.uses, &parts) };
        self.done_there = around;
        self.cx.frames.pop();
        let read = self.unfinished.close(f);
        done?;
        // SAFETY: as this function's; `f` is the `FN_SLOTS`-word node made above.
        unsafe {
            self.write_facts(f, read);
            let called = outside.uses.iter().flat_map(|used| used.functions(types));
            let is_function = |&g: &DyadPtr| crate::identities::meta::is_function(g);
            let mut met = HashSet::new();
            let called = called.chain(parts).filter(is_function).filter(|&g| met.insert(g));
            let called: Vec<DyadPtr> = called.collect();
            if called.iter().all(|&g| self.is_read(g)) {
                let statics = called.iter().flat_map(|&g| fn_statics(g)).copied();
                let statics = statics.inspect(|_| crate::identities::default::count_steps(1));
                let statics: Vec<DyadPtr> = statics.filter(|&name| met.insert(name)).collect();
                let slots = dyad::value(f) as *mut DyadPtr;
                if !statics.is_empty() {
                    *slots.add(FN_STATICS) =
                        crate::identities::array::build(self.rt.store, types.array_, &statics);
                }
                // What runs is the default itself.
                *slots.add(FN_BODY) = types.void_;
            }
        }
        self.finish_facts(f)?;
        Ok(f)
    }

    /// The code being read does each of `uses`, and calls each of `parts`.
    ///
    /// # Safety
    /// `uses` must hold reduced dyads from the store, and `parts` function nodes.
    unsafe fn do_each(&mut self, uses: &[Use], parts: &[DyadPtr]) -> Result<(), ParseError> {
        for &used in uses {
            crate::identities::default::count_steps(1);
            match used {
                Use::Call(callee, hands) => {
                    self.check_called(callee)?;
                    self.note_call_effect(callee, hands);
                }
                Use::Handed(value) => {
                    self.check_called(self.types.through(value))?;
                    self.note_handed_moves(value);
                }
                Use::Makes(teardown) => self.check_end(teardown)?,
                Use::Ends(place, ty, field) => self.note_ended_in(place, ty, field),
                Use::Line => self.note_effect(),
                Use::Unseen => self.note_unseen(),
            }
        }
        for &part in parts {
            self.check_call_reads(part)?;
            self.note_call_effect(part, Hands::Nothing);
        }
        Ok(())
    }

    /// [`Self::check_call_reads`] of `callee`, for each code that comes to call the code being read
    /// too: what a place holds is asked of the place there.
    ///
    /// # Safety
    /// As that function's.
    unsafe fn check_called(&mut self, callee: DyadPtr) -> Result<(), ParseError> {
        self.check_call_reads(callee)?;
        if !callee.is_null() && dyad::ty(callee) == self.types.binding_ {
            self.note_outer_read(callee);
        }
        Ok(())
    }

    /// Whether the body of `f` has been read, or there is none to read.
    ///
    /// # Safety
    /// `f` must be a function node from the store.
    unsafe fn is_read(&self, f: DyadPtr) -> bool {
        fn_built(f) || !self.is_unfinished(f) && !self.waiting_fns.contains_key(&f)
    }

    /// Whether a use here may read `binding`: its scope is open, or it is no place of a scope.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    unsafe fn in_reach(&self, binding: DyadPtr) -> bool {
        // SAFETY: as this function's.
        let fields = unsafe { Binding::read(binding) };
        // A `static` name is one place for the run, reachable wherever its function is; a name
        // that holds no bytes is no place, and reads through its value wherever it is read.
        // SAFETY: as above.
        let is_static = unsafe {
            crate::identities::gate::name_has(self.types, binding, self.types.static_)
                || !fields.is_storage()
        };
        // A file's name is live wherever its copy was set: stand-in for #692.
        // SAFETY: as above; a binding's scope is a scope node from the store.
        let open = |scopes: &ScopeStack| unsafe { scopes.is_open(fields.scope) };
        is_static
            || open(&self.cx.scopes)
            || self.outer.iter().any(|c| open(&c.scopes))
            || self.imports.is_file_name(self.types, binding)
    }

    /// The outer names `callee`'s body reads, with the first `?` written in place of code it may
    /// reach; none for anything but a function.
    ///
    /// # Safety
    /// `callee` must be null or a dyad from the store.
    unsafe fn own_reads<'l>(callee: DyadPtr) -> (&'l [DyadPtr], DyadPtr) {
        // SAFETY: as this function's.
        if callee.is_null() || !unsafe { crate::identities::meta::is_function(callee) } {
            return (&[], std::ptr::null_mut());
        }
        // SAFETY: `callee` is a function node; its list holds binding dyads.
        unsafe { (fn_outer(callee), fn_unknown(callee)) }
    }

    /// The line being read makes a value once, at its definition: it runs in the pass, and no call of
    /// the innermost open function runs it.
    fn runs_now(&self) -> bool {
        self.cx.once_at == Some(self.cx.frames.len())
    }

    /// The line being read may reach `node`, a `?` written in place of code. Inside a function
    /// body every call of that function may reach it; where the line runs in the pass, at a
    /// program's or a file's top level or in a value made once at its definition, it is refused
    /// once the lines before it have run (›`undefined`, `?`, `@void` and `native`‹ [[R135]]).
    ///
    /// # Safety
    /// `node` must be an `unwritten` node from the store.
    pub(super) unsafe fn note_unwritten(&mut self, node: DyadPtr) -> Result<(), ParseError> {
        if !self.cx.frames.is_empty() && !self.runs_now() {
            self.note_fact(Fact::Unwritten(node));
            return Ok(());
        }
        // SAFETY: the caller's contract.
        Err(unsafe { self.reaches(node) })
    }

    /// A call of `callee` over `args` the pass runs now is refused where it may reach a `?`
    /// written in place of code, an argument's first, then its body's, once the lines before it
    /// have run.
    ///
    /// # Safety
    /// `callee` must be a resolved dyad from the store, and every `arg` a reduced dyad.
    pub(super) unsafe fn refuse_unwritten(
        &mut self,
        callee: DyadPtr,
        args: &[DyadPtr],
    ) -> Result<(), ParseError> {
        let types = self.types;
        // SAFETY: the caller's contract.
        let given = args
            .iter()
            .find_map(|&arg| unsafe { crate::identities::flow::first_unwritten(types, arg) });
        // SAFETY: as above.
        let node = given.unwrap_or_else(|| unsafe { fn_unknown(callee) });
        if node.is_null() {
            return Ok(());
        }
        // SAFETY: an argument's `?` and a function's `FN_UNKNOWN` are `unwritten` nodes.
        Err(unsafe { self.reaches(node) })
    }

    /// The refusal of the line being read, which may reach `node`, after the lines before it
    /// run; the line itself never runs.
    ///
    /// # Safety
    /// `node` must be an `unwritten` node from the store.
    unsafe fn reaches(&mut self, node: DyadPtr) -> ParseError {
        self.unpend_refused_line();
        let at = self.cx.pos;
        if let Err(e) = self.drain() {
            return e;
        }
        self.cx.pos = at;
        // SAFETY: the caller's contract.
        let place = unsafe { crate::identities::unwritten::place_of(node) };
        ParseError::ReachesUnwritten(Box::new(place))
    }
}
