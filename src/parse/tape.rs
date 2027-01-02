// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The parsing tape: the cells a segment is lexed into and constructed over, each a
//! dyad plus the facts of its appearance (DESIGN ›The scope's constructor is the driver‹).

use super::*;
use crate::dyad;
use crate::start_graph::{Carry, In, Out};

/// A node a path reached (›Reading a path runs nothing‹ [[R273]]), with the last scope item the
/// path went through and that item's scope, which answer the node's `.:start`, `.:end` and
/// `.:scope` (›A constructed node's scope, start and end are facts of the path it was reached by‹
/// [[R320]]); `item` and `scope` are null where the path went through no item, `item` alone where
/// the run picks which line of `scope` it goes through, and every field is null where no path
/// reached the node. `start` says what the path starts at, as
/// [`crate::identities::dyad_place::build_reached`] keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reached {
    pub node: DyadPtr,
    pub scope: DyadPtr,
    pub item: DyadPtr,
    pub start: DyadPtr,
}

impl Reached {
    pub const NONE: Reached = Reached {
        node: std::ptr::null_mut(),
        scope: std::ptr::null_mut(),
        item: std::ptr::null_mut(),
        start: std::ptr::null_mut(),
    };

    pub fn is_null(&self) -> bool {
        self.node.is_null()
    }

    pub fn item_picked_at_run(&self) -> bool {
        self.item.is_null() && !self.scope.is_null()
    }
}

/// One cell of the tape: a dyad pointer (a binding, or a node: the built one, or for a fresh
/// spelling an `unknown_name` holding it) plus the tape's own two facts, the flag and the
/// lexed spelling (DESIGN ›The scope's constructor is the driver‹).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// The binding or the node.
    dyad: DyadPtr,
    pub constructed: bool,
    /// The constructed cell is the group a `(` landed, so the identity to its left may claim it
    /// (`X (…)` is X's decision), also once the pass has run it and its node is the value it gave.
    pub bracket: bool,
    /// One past the closer of a bracket paired and not built: the word that takes it builds it
    /// (›Every identity has a `parse_rank`, and `(` works in two steps‹ [[R259]]).
    pub held: Option<usize>,
    /// The text `start..start + len` indexes; `None` for a cell nothing lexed.
    /// It must outlive every read of the cell.
    text: Option<std::ptr::NonNull<str>>,
    /// Byte offset of the spelling in its text (0 when never lexed).
    pub start: usize,
    /// Byte length of that spelling.
    pub len: usize,
    /// The bindings a field place was reached through, root first, an `array` node; null
    /// for a cell reached no such way. What a write into the place must be granted by.
    pub path: DyadPtr,
    /// The name and the field's binding a `v.f` over a name reached, or nulls: what a write
    /// into it fills, and the path a `move` or `free` of it ends where the read folded to the
    /// node the field's slot holds.
    pub target: (DyadPtr, DyadPtr),
    /// The name a field path `v.f.g` read by `.` alone starts at, null for any other cell: what
    /// a `move` or `free` of it ends a path under, when the reads stand on `v`'s value.
    pub root: DyadPtr,
    /// The valueless place `?` built, no declaration having taken it yet.
    pub hole: bool,
    /// The node a path reached, which the cell's value stands for.
    pub reached: Reached,
    /// The node the cell's expression stands for where the pass ran it and the value it gave
    /// stands in its place; null where nothing ran. What a read of the expression as a path reads
    /// (›Reading a path runs nothing‹ [[R273]]).
    pub ran: DyadPtr,
    /// The node the pass put in place of a `dyad` name where it runs the name's line, and the name;
    /// null where it put none. The cell is that read only while its value is still that node
    /// ([`Cell::held_name`]).
    pub read_name: (DyadPtr, DyadPtr),
}

impl Cell {
    const NO_NAME: (DyadPtr, DyadPtr) = (std::ptr::null_mut(), std::ptr::null_mut());

    const NO_FACTS: (DyadPtr, (DyadPtr, DyadPtr), DyadPtr, bool, Reached) = (
        std::ptr::null_mut(),
        (std::ptr::null_mut(), std::ptr::null_mut()),
        std::ptr::null_mut(),
        false,
        Reached::NONE,
    );

    fn facts_from(&mut self, from: &Cell) {
        self.path = from.path;
        self.target = from.target;
        self.root = from.root;
        self.hole = from.hole;
        self.reached = from.reached;
        self.ran = from.ran;
        self.read_name = from.read_name;
    }

    /// The cell placed over `dyad`, its facts cleared; placed over the node it already holds, as a
    /// woken cell's own constructor places it, it still stands for what it stood for
    /// ([`Cell::ran`]).
    pub(super) fn over(&mut self, dyad: DyadPtr) {
        let (path, target, root, hole, reached) = Self::NO_FACTS;
        let (ran, read_name) = if dyad == self.dyad {
            (self.ran, self.read_name)
        } else {
            (std::ptr::null_mut(), Self::NO_NAME)
        };
        self.dyad = dyad;
        self.constructed = true;
        self.bracket = false;
        self.held = None;
        self.path = path;
        self.target = target;
        self.root = root;
        self.hole = hole;
        self.reached = reached;
        self.ran = ran;
        self.read_name = read_name;
    }

    /// The node the cell's expression stands for, read as a path: the node the pass ran where it
    /// ran one, else [`Cell::read_node`].
    pub fn path_node(&self, types: &Core) -> DyadPtr {
        if self.ran.is_null() {
            self.read_node(types)
        } else {
            self.ran
        }
    }

    /// The `dyad` name whose node the pass put in its place, where the cell's value is still that
    /// node and not a node built over it since, such as a gate's.
    pub fn held_name(&self, types: &Core) -> Option<DyadPtr> {
        let (node, name) = self.read_name;
        (!name.is_null() && self.value(types) == node).then_some(name)
    }

    /// The cell of a word lexed on its own, which `node` stands for: built where that is no longer
    /// the dyad it was lexed as.
    pub(crate) fn standing_as(mut self, node: DyadPtr) -> Self {
        if node != self.dyad {
            self.over(node);
        }
        self
    }

    /// The cell over `group`, the node a `(` landed, with the facts of this cell, its line.
    pub(super) fn grouped(self, group: DyadPtr) -> Self {
        Cell { dyad: group, ..self }
    }

    /// This cell, an opener, once its bracket is built as `built`: over that node, with the facts of
    /// the line it stands for, where the opener stands.
    pub(super) fn bracket_over(mut self, built: &Cell) -> Self {
        self.over(built.dyad);
        self.bracket = true;
        self.facts_from(built);
        self
    }

    /// The cell a native or a reader writes `dyad` into, its facts kept.
    pub(crate) fn set_node(&mut self, dyad: DyadPtr) {
        self.dyad = dyad;
    }
}

impl Cell {
    /// # Safety
    /// `text` must outlive every read of the cell's spelling; `dyad` must be a
    /// dyad from the store.
    pub unsafe fn lexed(dyad: DyadPtr, text: &str, start: usize, len: usize) -> Self {
        let (path, target, root, hole, reached) = Self::NO_FACTS;
        Cell {
            dyad,
            constructed: false,
            bracket: false,
            held: None,
            text: Some(std::ptr::NonNull::from(text)),
            start,
            len,
            path,
            target,
            root,
            hole,
            reached,
            ran: std::ptr::null_mut(),
            read_name: Self::NO_NAME,
        }
    }

    /// # Safety
    /// `dyad` must be null or a dyad from the store.
    pub unsafe fn built(dyad: DyadPtr) -> Self {
        let (path, target, root, hole, reached) = Self::NO_FACTS;
        Cell {
            dyad,
            constructed: true,
            bracket: false,
            held: None,
            text: None,
            start: 0,
            len: 0,
            path,
            target,
            root,
            hole,
            reached,
            ran: std::ptr::null_mut(),
            read_name: Self::NO_NAME,
        }
    }

    /// The cell over `text`, which holds its spelling, and the bracket it holds, `shift` bytes
    /// before the text it was lexed from did; a cell nothing lexed stays as it is.
    ///
    /// # Safety
    /// `text` must outlive every read of the cell's spelling and hold it there.
    pub unsafe fn moved_to(mut self, text: &str, shift: usize) -> Self {
        if self.text.is_some() {
            self.text = Some(std::ptr::NonNull::from(text));
            self.start -= shift;
            self.held = self.held.map(|end| end - shift);
        }
        self
    }

    /// `tape.spelling[k]`: the empty text for a cell nothing lexed, so a
    /// constructor can test for a lexed cell with one read and no fault.
    pub fn spelling(&self) -> &str {
        match self.text {
            // SAFETY: `lexed` took a `&str` that outlives the cell.
            Some(p) => unsafe { p.as_ref() }.get(self.start..self.end()).unwrap_or(""),
            None => "",
        }
    }

    /// One past the cell's last byte.
    pub fn end(&self) -> usize {
        self.start + self.len
    }

    /// Where the cell stands in `text`, `start..end`, when it was lexed from `text`.
    pub(crate) fn span_in(&self, text: &str) -> Option<(usize, usize)> {
        let lexed = self.text.is_some_and(|p| std::ptr::eq(p.as_ptr(), text));
        lexed.then(|| (self.start, self.end()))
    }

    /// The binding or the node itself; for the group a `(` landed, the group, whose lines a
    /// taker of the bracket reads.
    pub fn node(&self) -> DyadPtr {
        self.dyad
    }

    /// Whether the cell holds a type written as a value ([`crate::identities::type_value`]), and not
    /// the type itself.
    pub fn holds_type(&self, types: &Core) -> bool {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        unsafe { crate::identities::type_value::holds_type(types, self.value(types)) }
    }

    /// What a reader of the cell's value takes, as the node gives it
    /// ([`crate::identities::scope::value_of`]).
    pub fn value(&self, types: &Core) -> DyadPtr {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        unsafe { crate::identities::scope::value_of(types, self.dyad) }
    }

    /// The node the cell's expression stands for, as `.` and `.:` read it: a bracket written here
    /// stands for what its value is read from, a path for the node it reached, any other cell for
    /// its node (›Reading a path runs nothing‹ [[R273]]).
    pub fn read_node(&self, types: &Core) -> DyadPtr {
        let node = if self.is_bracket() { self.value(types) } else { self.dyad };
        // SAFETY: a cell's dyad is null or a dyad from the store.
        unsafe { crate::identities::dyad_place::path_reached(types, node) }.unwrap_or(node)
    }

    /// The value's binding read through to its dyad, or a node itself.
    pub fn identity(&self, types: &Core) -> DyadPtr {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        unsafe { types.through(self.value(types)) }
    }

    /// Null when the cell holds no binding (a fresh spelling, a minted
    /// identity, a constructed node).
    pub fn binding(&self, types: &Core) -> DyadPtr {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        let bound = !self.dyad.is_null() && unsafe { dyad::ty(self.dyad) } == types.binding_;
        if !self.constructed && bound {
            self.dyad
        } else {
            std::ptr::null_mut()
        }
    }

    /// A lexed spelling nothing has declared: its node is an `unknown_name` holding it.
    pub fn is_fresh(&self, types: &Core) -> bool {
        // SAFETY: a cell's dyad is null or a dyad from the store.
        !self.constructed
            && !self.dyad.is_null()
            && unsafe { dyad::ty(self.dyad) } == types.unknown_name
    }

    /// Whether the spelling right after the cell is a member's name, read against what stands to
    /// the cell's left and never as a name in scope.
    pub fn reads_member(&self, types: &Core) -> bool {
        !self.constructed && types.reads_member(Some(self.identity(types)))
    }

    /// The finished group `(` leaves, which the identity to its left may
    /// claim; a *named* scope value is a binding, so `f s` is no call.
    pub fn is_bracket(&self) -> bool {
        self.constructed && self.bracket
    }
}

#[cfg(test)]
thread_local! {
    /// How many answers [`ParsingTape::may_give_type`] worked out on this thread.
    pub(crate) static TYPE_ANSWERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Clone, Copy)]
struct Node {
    cell: Cell,
    prev: Option<usize>,
    next: Option<usize>,
    /// A removed node stays in the arena, unlinked, so a handle to it can
    /// still say that its cell is gone.
    linked: bool,
    /// What [`ParsingTape::may_give_type`] last answered for this cell; `None` once the node
    /// is written.
    may_give_type: Option<bool>,
}

/// The working frontier of a scope: a doubly linked list of cells with a
/// movable center, `tape[0]` (DESIGN ›The scope's constructor is the driver‹).
/// Nodes live in an arena so handles stay valid across splices.
#[derive(Debug, Default)]
pub struct ParsingTape {
    nodes: Vec<Node>,
    pub(super) head: Option<usize>,
    tail: Option<usize>,
    /// `None` is the one-past-end position.
    pub(super) center: Option<usize>,
    len: usize,
    /// How many times the frontier was edited: what tells a decline from a
    /// constructor that edited the tape and left its own cell unconstructed.
    edits: u64,
    /// Lexed to its boundary: a read past the last cell finds nothing there
    /// (DESIGN ›The scope's constructor is the driver‹), so a return type's
    /// constructor does not reach the body bracket.
    pub(super) sealed: bool,
    /// The cells of the `{…}` scopes its quotes opened, lexed with them: no frontier holds
    /// them, a held body's construction reads them by position.
    pub(crate) inner: Vec<Cell>,
    /// Each removed cell, in the order removed, with where the cell after it started then, so
    /// with the source up to there, which holds what it was built from: what a constructor took.
    taken: Vec<(Cell, usize)>,
    /// The words that started a word standing at their side, to take it, the innermost last:
    /// each is being built, so no side of the word it started.
    takers: Vec<usize>,
    /// Where the text it was lexed from was written, for a held copy read later from that text.
    pub(crate) origin: Option<crate::report::Origin>,
    /// The segment the driver lexes onto the tape and builds there.
    pub(super) segment: Segment,
    /// What puts the cells back as they stood at [`Self::checkpoint`].
    checkpoint: Option<Checkpoint>,
}

/// The list as it stood at a checkpoint: its head, tail, center and length, how many nodes the
/// arena held, each of those nodes as it stood before each write since, oldest first, and where
/// the first cell a constructor reached since starts ([`ParsingTape::in_reach`]).
#[derive(Debug)]
struct Checkpoint {
    list: (Option<usize>, Option<usize>, Option<usize>, usize),
    arena: usize,
    written: Vec<(usize, Node)>,
    reached: std::cell::Cell<usize>,
}

/// A segment as the driver lexes and builds it on its tape, for a part of it that waits for the
/// run (›A type known only when the program runs still works; what needs it is parsed when its
/// line runs‹ [[R377]]).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Segment {
    /// How many constructors run on the tape now.
    pub(super) running: u32,
    /// Where its lexing began, with how many comments its line had lifted then.
    pub(super) from: Option<(usize, usize)>,
    /// It ends at a `,`, a closer or the end of the text, not where a right side read stops.
    pub(super) plain: bool,
    /// It is a whole line of a scope whose lines are its own.
    pub(super) line: bool,
    /// It is a whole line of a scope whose lines are parts of the line that takes the scope, so
    /// a part of it that waits for the run makes that line wait.
    pub(super) part: bool,
    /// Where its boundary stands, once lexed to it.
    pub(super) ends_at: Option<usize>,
    /// Where the last cell lexed onto it starts, before its boundary.
    pub(super) last_lexed: Option<usize>,
    /// Held for the run, through here.
    pub(super) held_to: Option<usize>,
}

impl ParsingTape {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn edits(&self) -> u64 {
        self.edits
    }

    /// Where the text it was lexed from was written, for a held copy read from that text.
    pub(crate) fn written_at(&self) -> crate::report::Origin {
        self.origin.clone().unwrap_or_else(|| crate::report::Origin::start(None))
    }

    /// How many cells have been removed so far, for [`Self::taken_since`].
    pub(super) fn taken_mark(&self) -> usize {
        self.taken.len()
    }

    /// The cells removed since `mark`, which no later call hands out again.
    pub(super) fn taken_since(&mut self, mark: usize) -> Vec<(Cell, usize)> {
        self.taken.split_off(mark.min(self.taken.len()))
    }

    /// From here the tape keeps what [`Self::back_to_checkpoint`] needs to put its cells back as
    /// they stand now, until that or [`Self::forget_checkpoint`]: each write keeps the node it
    /// writes, so putting back takes as long as the writes since did.
    pub(super) fn checkpoint(&mut self) {
        let list = (self.head, self.tail, self.center, self.len);
        let reached = std::cell::Cell::new(usize::MAX);
        self.checkpoint =
            Some(Checkpoint { list, arena: self.nodes.len(), written: Vec::new(), reached });
    }

    pub(super) fn forget_checkpoint(&mut self) {
        self.checkpoint = None;
    }

    /// Where the first cell the constructors reached since [`Self::checkpoint`] starts, each
    /// cell read or written through [`Self::in_reach`]: `usize::MAX` where none was.
    pub(super) fn reached(&self) -> usize {
        self.checkpoint.as_ref().map_or(usize::MAX, |c| c.reached.get())
    }

    /// The cells, and the center, as they stood at [`Self::checkpoint`]; a node made since is
    /// off the tape. The count of edits, the removed cells and the segment stay as they are.
    pub(super) fn back_to_checkpoint(&mut self) {
        let Some(Checkpoint { list, arena, written, .. }) = self.checkpoint.take() else {
            return;
        };
        for (k, node) in written.into_iter().rev() {
            self.nodes[k] = node;
        }
        for node in &mut self.nodes[arena..] {
            *node = Node { prev: None, next: None, linked: false, ..*node };
        }
        (self.head, self.tail, self.center, self.len) = list;
    }

    /// The node `k`, to be written: kept first where a checkpoint is open and it stood then.
    fn node_mut(&mut self, k: usize) -> &mut Node {
        if let Some(c) = self.checkpoint.as_mut().filter(|c| k < c.arena) {
            c.written.push((k, self.nodes[k]));
        }
        let node = &mut self.nodes[k];
        node.may_give_type = None;
        node
    }

    /// Whether the cell `handle` names may stand for a type known only when the program runs,
    /// as `answer` says of it; kept on the node, so it is asked again only once the node is
    /// written (›Reading a program takes time in step with its size; no walk runs once per
    /// path‹ [[R170]]).
    pub(super) fn may_give_type(
        &mut self,
        handle: usize,
        answer: impl FnOnce(&Cell) -> bool,
    ) -> bool {
        let node = &mut self.nodes[handle];
        *node.may_give_type.get_or_insert_with(|| {
            #[cfg(test)]
            TYPE_ANSWERS.with(|n| n.set(n.get() + 1));
            answer(&node.cell)
        })
    }

    /// The handle of the cell after the one `handle` names, which the tape may be written
    /// between: the first cell's with `None`.
    pub(super) fn handle_after(&self, handle: Option<usize>) -> Option<usize> {
        match handle {
            None => self.head,
            Some(n) => self.nodes[n].next,
        }
    }

    /// A read lexed on from a count of `edits`: what it lexed, and built as it lexed it, stood in
    /// the source already, so the frontier counts as untouched.
    pub(super) fn lexed_on(&mut self, edits: u64) {
        self.edits = edits;
    }

    /// `None` when the cell at `mark` has been removed since: how the driver
    /// judges a constructor's outcome on the construct's own cell, whatever
    /// the center is after the call.
    pub fn cell_at_mark(&self, mark: Option<usize>) -> Option<&Cell> {
        let n = mark?;
        self.nodes[n].linked.then(|| &self.nodes[n].cell)
    }

    /// A native's write of a cell's node, `tape[k] = …` or `tape[k].type = T`: the pointer; the
    /// flag and the spelling stay. `false` off the tape or past its reach.
    pub fn set_dyad(&mut self, offset: isize, dyad: DyadPtr) -> bool {
        let Some(n) = self.reach_node(offset) else {
            return false;
        };
        let c = &mut self.node_mut(n).cell;
        c.dyad = dyad;
        c.bracket = false;
        c.ran = std::ptr::null_mut();
        c.read_name = Cell::NO_NAME;
        self.edits += 1;
        true
    }

    /// `tape.construct`'s node, standing whole where the nodes it was built of began. `false`
    /// off the tape or past its reach.
    pub fn set_cell(&mut self, offset: isize, cell: Cell) -> bool {
        let Some(n) = self.reach_node(offset) else {
            return false;
        };
        self.node_mut(n).cell = cell;
        self.edits += 1;
        true
    }

    /// A native's `tape.is_constructed[k] = flag`. `false` off the tape or past its reach.
    pub fn set_constructed(&mut self, offset: isize, flag: bool) -> bool {
        let Some(n) = self.reach_node(offset) else {
            return false;
        };
        self.node_mut(n).cell.constructed = flag;
        self.edits += 1;
        true
    }

    /// The word at the center starts a word at its side, until [`Self::took`] is called with the
    /// handle this gives.
    pub(crate) fn taking(&mut self) -> Option<usize> {
        let n = self.center?;
        self.takers.push(n);
        Some(n)
    }

    /// The word it started, the innermost, is built: `handle` is what [`Self::taking`] gave.
    pub(crate) fn took(&mut self, handle: usize) {
        let ended = self.takers.pop();
        debug_assert_eq!(ended, Some(handle), "started words are built innermost first");
    }

    /// The cell at `offset` as the running constructor reaches it: a word that started it is
    /// being built, so it is no side of it, nor is any cell past it (›A `tape[k]` read past the
    /// lexed frontier lexes on demand for every constructor‹ [[R231]]).
    pub fn in_reach(&self, offset: isize) -> Option<&Cell> {
        self.reach_node(offset).map(|n| &self.nodes[n].cell)
    }

    fn reach_node(&self, offset: isize) -> Option<usize> {
        let step = offset.signum();
        let mut k = 0;
        while k != offset {
            k += step;
            if self.takers.contains(&self.node_at(k)?) {
                return None;
            }
        }
        let n = self.node_at(offset)?;
        if let Some(c) = &self.checkpoint {
            c.reached.set(c.reached.get().min(self.nodes[n].cell.start));
        }
        Some(n)
    }

    /// A tape over `cells`, center on the first.
    #[cfg(test)]
    pub fn from_cells(cells: Vec<Cell>) -> Self {
        let mut t = ParsingTape::new();
        for c in cells {
            t.push(c);
        }
        t.center = t.head;
        t
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Past the end (no center), negative offsets walk back from the tail.
    fn node_at(&self, offset: isize) -> Option<usize> {
        let (mut n, mut steps) = match self.center {
            Some(c) => (c, offset),
            None => {
                if offset >= 0 {
                    return None;
                }
                (self.tail?, offset + 1)
            }
        };
        while steps > 0 {
            n = self.nodes[n].next?;
            steps -= 1;
        }
        while steps < 0 {
            n = self.nodes[n].prev?;
            steps += 1;
        }
        Some(n)
    }

    fn node_abs(&self, i: usize) -> Option<usize> {
        let mut n = self.head?;
        for _ in 0..i {
            n = self.nodes[n].next?;
        }
        Some(n)
    }

    pub fn at(&self, offset: isize) -> Option<&Cell> {
        self.node_at(offset).map(|n| &self.nodes[n].cell)
    }

    pub fn at_mut(&mut self, offset: isize) -> Option<&mut Cell> {
        let n = self.node_at(offset)?;
        Some(&mut self.node_mut(n).cell)
    }

    /// The handle of the cell at `offset`, as `iter` hands them out.
    pub(crate) fn handle_at(&self, offset: isize) -> Option<usize> {
        self.node_at(offset)
    }

    /// `handle` is one `iter` handed out; the cell may have left the tape since.
    pub(crate) fn cell_of(&self, handle: usize) -> &Cell {
        &self.nodes[handle].cell
    }

    /// Where the cell after the one `handle` names starts, if one stands after it.
    pub(crate) fn next_start(&self, handle: usize) -> Option<usize> {
        self.nodes[handle].next.map(|n| self.nodes[n].cell.start)
    }

    /// Walks from the head: a loop over the tape uses `iter` instead.
    pub fn cell(&self, i: usize) -> Option<&Cell> {
        self.node_abs(i).map(|n| &self.nodes[n].cell)
    }

    /// Each cell with the handle of its node, which `center_on` takes: one
    /// walk of the list.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &Cell)> + '_ {
        std::iter::successors(self.head, move |&n| self.nodes[n].next)
            .map(move |n| (n, &self.nodes[n].cell))
    }

    /// The handle of the first bracket held unbuilt that starts before `before`.
    pub(crate) fn first_held(&self, before: usize) -> Option<usize> {
        self.iter().find(|(_, c)| c.held.is_some() && c.start < before).map(|(n, _)| n)
    }

    /// `handle` is one `iter` handed out for a cell still on the tape.
    pub(crate) fn center_on(&mut self, handle: usize) {
        debug_assert!(self.nodes[handle].linked, "a handle names a cell on the tape");
        self.center = Some(handle);
    }

    pub fn last(&self) -> Option<&Cell> {
        self.tail.map(|n| &self.nodes[n].cell)
    }

    /// The cells from the last to the first.
    pub(crate) fn iter_back(&self) -> impl Iterator<Item = &Cell> + '_ {
        std::iter::successors(self.tail, move |&n| self.nodes[n].prev)
            .map(move |n| &self.nodes[n].cell)
    }

    pub fn start_of(&self, i: usize) -> usize {
        self.cell(i).map(|c| c.start).unwrap_or(0)
    }

    /// The center's absolute index; `len` for the one-past-end position.
    pub fn cursor(&self) -> usize {
        let Some(c) = self.center else { return self.len };
        let mut i = 0;
        let mut n = self.head;
        while let Some(k) = n {
            if k == c {
                return i;
            }
            i += 1;
            n = self.nodes[k].next;
        }
        self.len
    }

    /// `i` at `len` or beyond puts the center past the end.
    pub fn set_cursor(&mut self, i: usize) {
        self.center = self.node_abs(i);
    }

    /// The re-centered view a constructor hands to another (`tape.recenter(k)`).
    pub fn recenter(&mut self, offset: isize) {
        self.center = self.node_at(offset);
    }

    pub fn is_constructed(&self, offset: isize) -> Option<bool> {
        self.at(offset).map(|c| c.constructed)
    }

    pub fn spelling(&self, offset: isize) -> Option<&str> {
        self.at(offset).map(Cell::spelling)
    }

    /// A copy of every cell in tape order: the snapshot `splice` takes, so a
    /// tape may be spliced into itself.
    pub fn cells(&self) -> Vec<Cell> {
        let mut out = Vec::with_capacity(self.len);
        let mut n = self.head;
        while let Some(k) = n {
            out.push(self.nodes[k].cell);
            n = self.nodes[k].next;
        }
        out
    }

    /// A held body's cells in source order, its scopes' among them: what its feed serves.
    pub fn held_cells(&self) -> Vec<Cell> {
        let mut out = self.cells();
        out.extend_from_slice(&self.inner);
        out.sort_by_key(|c| c.start);
        out
    }

    /// The center as a handle, to be put back after a lazy read moved it.
    pub fn mark(&self) -> Option<usize> {
        self.center
    }

    /// The center back on `mark`, or, once the segment is held for the run, on the cell that
    /// holds it ([`Self::hold_from`]).
    pub fn restore(&mut self, mark: Option<usize>) {
        self.center = match mark {
            Some(n) if !self.nodes[n].linked && self.segment.held_to.is_some() => self.tail,
            mark => mark,
        };
    }

    /// The tape holding `cell` in place of its cells that start at `at` or after it, the center on
    /// it: what they held is held for the run in `cell`, so no constructor took them. The cells
    /// before `at` stand as they are.
    pub(crate) fn hold_from(&mut self, at: usize, cell: Cell) {
        let first = self.iter().find(|(_, c)| c.start >= at).map(|(n, _)| n);
        let before = first.map_or(self.tail, |k| self.nodes[k].prev);
        let mut n = first;
        while let Some(k) = n {
            n = self.nodes[k].next;
            *self.node_mut(k) = Node {
                cell: self.nodes[k].cell,
                prev: None,
                next: None,
                linked: false,
                may_give_type: None,
            };
            self.len -= 1;
        }
        match before {
            Some(b) => self.node_mut(b).next = None,
            None => self.head = None,
        }
        (self.tail, self.center) = (before, before);
        self.takers.clear();
        self.push(cell);
    }

    fn alloc(&mut self, cell: Cell) -> usize {
        self.nodes.push(Node { cell, prev: None, next: None, linked: false, may_give_type: None });
        self.nodes.len() - 1
    }

    fn link_before(&mut self, at: Option<usize>, n: usize) {
        match at {
            Some(a) => {
                let p = self.nodes[a].prev;
                let node = self.node_mut(n);
                (node.prev, node.next) = (p, Some(a));
                self.node_mut(a).prev = Some(n);
                match p {
                    Some(p) => self.node_mut(p).next = Some(n),
                    None => self.head = Some(n),
                }
            }
            None => {
                let tail = self.tail;
                let node = self.node_mut(n);
                (node.prev, node.next) = (tail, None);
                match tail {
                    Some(t) => self.node_mut(t).next = Some(n),
                    None => self.head = Some(n),
                }
                self.tail = Some(n);
            }
        }
        self.node_mut(n).linked = true;
        self.len += 1;
        self.edits += 1;
    }

    /// The node an insertion at `offset` lands before: the head past the left
    /// end, the end (`None`) past the right end.
    fn anchor(&self, offset: isize) -> Option<usize> {
        if self.center.is_none() && offset >= 0 {
            return None;
        }
        match self.node_at(offset) {
            Some(a) => Some(a),
            None if offset < 0 => self.head,
            None => None,
        }
    }

    /// Lands before the cell at `offset`, so `insert(0, ..)` is just left of
    /// the center and `insert(1, ..)` just right; the center keeps its cell.
    pub fn insert(&mut self, offset: isize, cell: Cell) {
        self.splice(offset, vec![cell]);
    }

    /// `tape.insert(k, lex «…»)`: the cells keep their flags and spellings; on
    /// an empty tape the first becomes the center (DESIGN ›Text is the quote‹).
    pub fn splice(&mut self, offset: isize, cells: Vec<Cell>) {
        let empty = self.head.is_none();
        let at = self.anchor(offset);
        for cell in cells {
            let n = self.alloc(cell);
            self.link_before(at, n);
            if empty && self.center.is_none() {
                self.center = Some(n);
            }
        }
    }

    /// Removing the center moves it to the next cell (past the end if none).
    pub fn remove(&mut self, offset: isize) -> Option<Cell> {
        let n = self.node_at(offset)?;
        let Node { cell, prev, next, .. } = self.nodes[n];
        match prev {
            Some(p) => self.node_mut(p).next = next,
            None => self.head = next,
        }
        match next {
            Some(x) => self.node_mut(x).prev = prev,
            None => self.tail = prev,
        }
        if self.center == Some(n) {
            self.center = next;
        }
        let node = self.node_mut(n);
        (node.prev, node.next, node.linked) = (None, None, false);
        self.len -= 1;
        self.edits += 1;
        let until = next.map_or(usize::MAX, |x| self.nodes[x].cell.start);
        self.taken.push((cell, until));
        Some(cell)
    }

    /// Append `cell` and move the center to it: the driver's lex step.
    pub fn push(&mut self, cell: Cell) {
        let n = self.alloc(cell);
        self.link_before(None, n);
        self.center = Some(n);
    }

    /// `cell` stands first from now on, for a line some of whose words the tape was given: no edit
    /// of a constructor's. Gives its handle.
    pub(super) fn push_first(&mut self, cell: Cell) -> usize {
        let edits = self.edits;
        let n = self.alloc(cell);
        self.link_before(self.head, n);
        self.edits = edits;
        n
    }

    /// Whether the cell `handle` names stands on the tape.
    pub(super) fn holds(&self, handle: usize) -> bool {
        self.nodes[handle].linked
    }

    /// The center cell's text while unconstructed: how an atom constructor
    /// reaches its matched text.
    pub fn own_text(&self) -> Option<&str> {
        self.at(0).filter(|c| !c.constructed).map(Cell::spelling)
    }

    /// The edit nearly every constructor ends with (`tape[0] = dyad (…)`);
    /// the span stays.
    pub fn place(&mut self, dyad: DyadPtr) {
        self.at_mut(0).expect("the construct's cell is at the center").over(dyad);
        self.edits += 1;
    }

    pub fn place_bracket(&mut self, dyad: DyadPtr) {
        self.place(dyad);
        self.at_mut(0).expect("placed above").bracket = true;
    }

    /// The value `cell` stands at the center with the facts it was built with, its node the one a
    /// gate word gave over it.
    pub fn place_gated(&mut self, cell: Cell) {
        self.edits += 1;
        let center = self.at_mut(0).expect("the construct's cell is at the center");
        *center = cell;
        center.bracket = false;
    }

    /// The group a `(` landed, with the facts of the line it stands for.
    pub fn place_bracket_cell(&mut self, cell: Cell) {
        let center = self.at_mut(0).expect("the construct's cell is at the center");
        *center = center.bracket_over(&cell);
        self.edits += 1;
    }

    /// The cell `handle` names, which the pass ran, stands for the value its run gave: its span,
    /// its bracket and the node a path reached ([`Cell::reached`]) stay, it keeps the node its
    /// expression stands for ([`Cell::ran`]), and no constructor's edit is counted.
    pub(crate) fn stand_as_ran(&mut self, types: &Core, handle: usize, value: DyadPtr) {
        debug_assert!(self.nodes[handle].linked, "a handle names a cell on the tape");
        let cell = &mut self.node_mut(handle).cell;
        let (bracket, reached, ran) = (cell.bracket, cell.reached, cell.path_node(types));
        cell.over(value);
        cell.bracket = bracket;
        cell.reached = reached;
        cell.ran = ran;
    }

    /// What the path of the cell `handle` names runs ahead of its place has run, and `node` is the
    /// path over what it gave: the cell stays that place, reached as it was.
    pub(crate) fn path_ran(&mut self, types: &Core, handle: usize, node: DyadPtr) {
        debug_assert!(self.nodes[handle].linked, "a handle names a cell on the tape");
        let cell = &mut self.node_mut(handle).cell;
        cell.ran = cell.path_node(types);
        cell.dyad = node;
    }

    /// A constructor's splice of the `n` cells left of the center: they and the center become one
    /// constructed cell spanning them all.
    pub fn reduce_left(&mut self, n: isize, dyad: DyadPtr) {
        let first = self.at(-n).copied().expect("the cells a constructor takes stand on the tape");
        for _ in 0..n {
            self.remove(-1);
        }
        let cell = self.at_mut(0).expect("the center survives its neighbours");
        let end = cell.end();
        cell.over(dyad);
        cell.start = first.start;
        cell.len = end.saturating_sub(first.start);
    }

    /// The cell `handle` names stands unconstructed, for the driver's next turn, as a name holding
    /// its value does.
    pub(crate) fn wake(&mut self, handle: usize) {
        debug_assert!(self.nodes[handle].linked, "a handle names a cell on the tape");
        self.node_mut(handle).cell.constructed = false;
    }

    /// An infix constructor's splice: `tape[-1]`, the center and `tape[+1]`
    /// become one constructed cell spanning all three.
    pub fn reduce_here(&mut self, dyad: DyadPtr) {
        let (Some(left), Some(right)) = (self.at(-1).copied(), self.at(1).copied()) else {
            panic!("an infix reduces between two operands");
        };
        self.remove(-1);
        self.remove(1);
        let cell = self.at_mut(0).expect("the center survives its neighbours");
        cell.dyad = dyad;
        cell.constructed = true;
        cell.bracket = false;
        cell.start = left.start;
        cell.len = right.end().saturating_sub(left.start);
    }
}

impl Carry for Cell {
    fn carry(&self, out: &mut Out) {
        let Cell {
            dyad,
            constructed,
            bracket,
            held,
            text,
            start,
            len,
            path,
            target,
            root,
            hole,
            reached,
            ran,
            read_name,
        } = *self;
        dyad.carry(out);
        constructed.carry(out);
        bracket.carry(out);
        held.carry(out);
        text.carry(out);
        (start, len).carry(out);
        (path, target.0, target.1).carry(out);
        root.carry(out);
        hole.carry(out);
        (reached.node, reached.scope, reached.item).carry(out);
        reached.start.carry(out);
        (ran, read_name.0, read_name.1).carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let dyad = DyadPtr::uncarry(inp);
        let (constructed, bracket) = (bool::uncarry(inp), bool::uncarry(inp));
        let held = Option::<usize>::uncarry(inp);
        let text = Carry::uncarry(inp);
        let (start, len) = <(usize, usize)>::uncarry(inp);
        let (path, t0, t1) = <(DyadPtr, DyadPtr, DyadPtr)>::uncarry(inp);
        let root = DyadPtr::uncarry(inp);
        let hole = bool::uncarry(inp);
        let (node, scope, item) = <(DyadPtr, DyadPtr, DyadPtr)>::uncarry(inp);
        let reached = Reached { node, scope, item, start: DyadPtr::uncarry(inp) };
        let (ran, node, name) = <(DyadPtr, DyadPtr, DyadPtr)>::uncarry(inp);
        Cell {
            dyad,
            constructed,
            bracket,
            held,
            text,
            start,
            len,
            path,
            target: (t0, t1),
            root,
            hole,
            reached,
            ran,
            read_name: (node, name),
        }
    }
}

impl Carry for ParsingTape {
    fn carry(&self, out: &mut Out) {
        let ParsingTape {
            nodes,
            head,
            tail,
            center,
            len,
            edits,
            sealed,
            inner,
            taken,
            takers,
            origin,
            segment,
            checkpoint,
        } = self;
        debug_assert!(takers.is_empty(), "a tape is carried while no constructor runs on it");
        debug_assert!(segment.running == 0, "a tape is carried while no constructor runs on it");
        debug_assert!(checkpoint.is_none(), "a tape is carried while no constructor runs on it");
        out.usize(nodes.len());
        for &Node { cell, prev, next, linked, may_give_type: _ } in nodes {
            cell.carry(out);
            (prev, next, linked).carry(out);
        }
        (*head, *tail, *center).carry(out);
        (*len, *edits, *sealed).carry(out);
        inner.carry(out);
        taken.carry(out);
        origin.as_ref().map(|o| (o.file.clone(), o.line, o.col)).carry(out);
    }

    fn uncarry(inp: &mut In) -> Self {
        let n = inp.usize();
        let nodes = (0..n)
            .map(|_| {
                let cell = Cell::uncarry(inp);
                let (prev, next, linked) = Carry::uncarry(inp);
                Node { cell, prev, next, linked, may_give_type: None }
            })
            .collect();
        let (head, tail, center) = Carry::uncarry(inp);
        let (len, edits, sealed) = Carry::uncarry(inp);
        let inner = Carry::uncarry(inp);
        ParsingTape {
            nodes,
            head,
            tail,
            center,
            len,
            edits,
            sealed,
            inner,
            taken: Carry::uncarry(inp),
            takers: Vec::new(),
            origin: Option::<(Option<String>, usize, usize)>::uncarry(inp)
                .map(|(file, line, col)| crate::report::Origin { file, line, col }),
            segment: Segment::default(),
            checkpoint: None,
        }
    }
}
