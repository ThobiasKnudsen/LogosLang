// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The scope stack and name resolution over it: the chain of enclosing scopes read off
//! the graph, with the O(1) open set (DESIGN ›Meta-navigation walks the graph‹); the trie is
//! only the name index.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    /// The spelling matched only a fresh-spelling pattern; only
    /// `ScopeStack::lex` ever answers `true`.
    pub fresh: bool,
    /// Bytes consumed from the start of the input.
    pub matched: usize,
    /// What a use of the name points at (DESIGN ›The dyad's read surface‹).
    pub binding: DyadPtr,
    /// The dyad a use of the name yields: the binding's, or the binding itself where it is
    /// the storage.
    pub identity: DyadPtr,
    /// The scope the winning declaration was made in: what a rebind that
    /// completes it must target.
    pub scope: DyadPtr,
}

/// What stands left of a token: what tells apart the two identities one spelling names in one
/// scope, the one that reads a value to its left and the one that does not (›`-` negates where a
/// space stands before it and none after, or no value stands to its left; any other `-`
/// subtracts‹ [[R157]]), and a leading `.` from a member read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// No value: the start, an opener, a `,`, an operator. A `.` here, a name right after it,
    /// skips one declaration of the name.
    Nothing,
    /// A value, the token right after it.
    Value,
    /// A value, then whitespace before the token.
    SpacedValue,
    /// A `.` that reads a member: the token is the member's name, which holds no `.` itself.
    Member,
}

impl Left {
    /// Whether the identity that reads no value to its left stands here, `after` being the byte
    /// right after the spelling: none to its left, or a space before it and none after.
    fn takes_none(self, after: Option<&u8>) -> bool {
        match self {
            Left::Nothing => true,
            Left::Value | Left::Member => false,
            Left::SpacedValue => !after.is_some_and(u8::is_ascii_whitespace),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// Not in the name index at all; carries the leading word at the position.
    Unknown(String),
    /// Known, but no declaration of it is in an open scope.
    OutOfScope(String),
    /// `.x`, where no declaration of `x` stands outward of the innermost one.
    NothingOutward(String),
    /// A declaration of the spelling is still live in the scope being declared into.
    Redeclared(String),
    /// Declared in an open scope but made dead by a `move` or `free`; only
    /// `:=` may follow (DESIGN ›Name resolution is scope-filtered‹).
    Dead(String),
    /// Declared, but its line has not run yet: its `:=` is still building its value.
    Unbuilt(String),
    /// A declaration below a use, in its scope, that read the spelling further out.
    ReadAbove(String),
    /// Two spellings of equal `lex_rank` match the same length: an
    /// inconsistency in the definitions, never a pick by declaration order.
    Tied,
    /// A token reading its own extent found a `«` or `{` the text ends inside, or a `»`
    /// inside a `{…}` that closes no `«`: `bracket` is that character, `at` bytes into the
    /// text the lookup was given.
    Unmatched { bracket: char, at: usize },
    /// The name index itself rejected the lookup.
    Index(RegexTrieError),
}

/// The reader's best guess at what the writer meant as one name: the leading
/// word run, or the first character.
fn unknown_spelling(text: &str) -> String {
    let word = text.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
    if word.is_empty() {
        text.chars().next().map(String::from).unwrap_or_default()
    } else {
        word.to_string()
    }
}

/// The section `scope` stands in: the scope of its chain just inside the outermost, each text being
/// read in a scope of its own there; none for an outermost scope, the root or a type's members.
///
/// # Safety
/// `scope` must be a scope node from the store.
unsafe fn section_of(scope: DyadPtr) -> Option<DyadPtr> {
    use crate::identities::scope::parent_of;
    // SAFETY: a scope's parent is null or a scope node from the store.
    unsafe {
        let mut at = scope;
        let mut parent = parent_of(at);
        if parent.is_null() {
            return None;
        }
        loop {
            let up = parent_of(parent);
            if up.is_null() {
                return Some(at);
            }
            (at, parent) = (parent, up);
        }
    }
}

/// The leading dots of `text` that skip declarations, read where no value stands to its left: one
/// `.` right before a name (›Name resolution: a bare name is the innermost declaration of its
/// spelling, each leading dot skips one more outward, and a spelling is declared again only in
/// another scope‹ [[R335]]). A run of dots stays what it lexes as, the range `..` first: stand-in
/// for Question 386.
fn skipping_dots(text: &str, left: Left) -> usize {
    let mut chars = text.chars();
    let dotted = chars.next() == Some('.') && chars.next().is_some_and(a_skip_reaches);
    usize::from(left == Left::Nothing && dotted)
}

/// Whether a read that skips declarations outward reaches a spelling that starts with `first`.
fn a_skip_reaches(first: char) -> bool {
    first.is_alphabetic() || first == '_'
}

/// One act on the name index since the last commit, undone newest-first by
/// rollback.
#[derive(Debug)]
enum Journal {
    /// Rollback removes the live entry.
    Declared { name: String, scope: DyadPtr },
    /// Rollback restores the `end` the binding had before.
    Ended { binding: DyadPtr, prev_end: DyadPtr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Start,
    End,
}

/// A range endpoint waiting for the body item that carries it: the entry holds
/// a provisional value until the declaring scope appends the finished item.
#[derive(Debug)]
struct Pending {
    /// Its own `scope` says which scope's next item settles it.
    binding: DyadPtr,
    endpoint: Endpoint,
}

/// A declaration whose `:=` is building its value.
#[derive(Debug)]
struct Building {
    binding: DyadPtr,
    /// Where its right side starts in the source; none for a field or a parameter, whose right
    /// side is the type of its place and names nothing.
    at: Option<usize>,
}

/// A bare name or a field path `name.f.g` a `move` or `free` is about to end, handed back so
/// the keyword's constructor can mark it dead with the node it built.
#[derive(Debug)]
pub(crate) struct Ended {
    pub(crate) binding: DyadPtr,
    /// The bindings of the fields the path goes through, the name's first; empty when the
    /// name itself ends.
    pub(crate) path: Vec<DyadPtr>,
}

impl Ended {
    pub(crate) fn name(binding: DyadPtr) -> Self {
        Ended { binding, path: Vec::new() }
    }

    /// The name itself, not a path under it.
    pub(crate) fn is_name(&self) -> bool {
        self.path.is_empty()
    }
}

/// The operand of a `move` or `free`.
#[derive(Debug)]
pub(crate) enum Taken {
    /// The node the place is reached through, and the name or the path under a name it ends.
    Place(DyadPtr, Option<Ended>),
    /// A value no name holds, and where it starts in the source.
    Value(DyadPtr, usize),
    /// A hole, `T ?` or `?`, which is neither, and where it starts.
    Hole(usize),
}

#[cfg(test)]
thread_local! {
    /// How many times a lookup on this thread asked which open scopes declare a spelling.
    pub(crate) static LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The open scopes: a cache over the parent link every scope node carries, each scope standing at
/// its own depth (›A scope node links only to its enclosing scope, spelled `back`‹ [[R315]]).
/// Resolution counts a spelling's live declarations innermost first.
#[derive(Debug)]
pub struct ScopeStack {
    /// Scope nodes from the store, the outermost first, each at the index its depth slot holds,
    /// or null where a scope of the chain is left out ([`Self::push_hole`]).
    pub(super) open: Vec<DyadPtr>,
    /// The REPL's undo log: a failed line rolls its declarations and dead
    /// marks back, so a typo never burns a name for the session.
    journal: Vec<Journal>,
    pending: Vec<Pending>,
    /// Per open scope, the uses inside it of each spelling read further out: stand-in for #356.
    read_outward: HashMap<DyadPtr, HashMap<String, OutwardRead>>,
    /// The declarations this parse is building the values of, innermost last; each binding says
    /// so itself ([`Binding::building`]), for every parse that meets it.
    building: Vec<Building>,
}

/// The uses inside an open scope that read one spelling from a scope further out.
#[derive(Debug, Clone, Copy)]
struct OutwardRead {
    /// Where the first such use stands.
    first: usize,
    /// Whether one stands anywhere else.
    elsewhere: bool,
    /// The record every such use read; null where they read more than one.
    record: DyadPtr,
}

impl Default for ScopeStack {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopeStack {
    pub fn new() -> Self {
        ScopeStack {
            open: Vec::new(),
            journal: Vec::new(),
            pending: Vec::new(),
            read_outward: HashMap::new(),
            building: Vec::new(),
        }
    }

    /// `binding`'s `:=` builds its value, whose right side starts at `at` (none for a field or a
    /// parameter), until [`Self::end_building`]: no read may take it meanwhile (›Every name of a
    /// scope is seen from anywhere in it; written order counts in four cases only‹ [[R372]]).
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; this writes its `building`.
    pub unsafe fn begin_building(&mut self, binding: DyadPtr, at: Option<usize>) {
        // SAFETY: `binding` is a binding dyad from the store (the caller's contract).
        unsafe { Binding::set_building(binding, true) };
        self.building.push(Building { binding, at });
    }

    /// How many declarations [`Self::begin_building`] opened are still building.
    pub fn building_depth(&self) -> usize {
        self.building.len()
    }

    /// The innermost declaration [`Self::begin_building`] opened has its value: a read may take it.
    pub fn end_building(&mut self) {
        if let Some(b) = self.building.pop() {
            // SAFETY: `begin_building`'s caller gave a binding dyad from the store.
            unsafe { Binding::set_building(b.binding, false) };
        }
    }

    /// The innermost declaration this parse is building whose right side is its value, with
    /// where that starts: the binding a `lex_rank = …` line writes and the name a type takes its
    /// identity from.
    pub fn filling(&self) -> Option<(DyadPtr, usize)> {
        self.building.iter().rev().find_map(|b| Some((b.binding, b.at?)))
    }

    /// `binding`, which `:=` is building, points at `node`, its value's own node, and a read takes
    /// it from now on (›An unknown spelling is a node of type `unknown_name`; `:=` makes the
    /// binding, and the node comes with the value‹ [[R251]]).
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; this writes its `dyad`.
    pub unsafe fn publish(&mut self, binding: DyadPtr, node: DyadPtr) {
        // SAFETY: `binding` is a binding dyad from the store (the caller's contract).
        unsafe {
            Binding::set_dyad(binding, node);
            Binding::set_building(binding, false);
        }
    }

    /// Opens `scope`, whose parent is the innermost open scope, or the scope a hole on top stands
    /// for, or none on an empty stack: the scopes of a parent chain, outermost first, stand each
    /// at its depth. A stack of one or two scopes that only resolves, such as a type's members,
    /// is searched outward and needs no chain ([`Self::levels`]).
    pub fn push(&mut self, scope: DyadPtr) {
        self.open.push(scope);
    }

    /// Stands for a scope of the chain that is not opened: a type's field scope, between its body
    /// and the scopes around, whose names a run body's parameters stand for.
    pub fn push_hole(&mut self) {
        self.open.push(std::ptr::null_mut());
    }

    /// Mints a scope inside the innermost open one, or an outermost one on an empty stack, and
    /// opens it: its parent link is that scope, so a walk up from a body constructed inside it
    /// reaches the root.
    ///
    /// # Safety
    /// The innermost open scope, if any, must be a scope node from the store.
    pub unsafe fn open_new(&mut self, store: &mut Store, scope_ty: DyadPtr) -> DyadPtr {
        // SAFETY: the caller's contract.
        let fence = unsafe { self.fence() };
        self.open_minted(store, scope_ty, fence)
    }

    /// As [`Self::open_new`], for a scope whose lines run again or later, a loop's or a
    /// function's: its fence is its own depth, so a `move` or `free` inside it of a name from
    /// further out is refused ([`Self::crosses_fence`]).
    pub fn open_fenced(&mut self, store: &mut Store, scope_ty: DyadPtr) -> DyadPtr {
        debug_assert!(!self.open.is_empty(), "the outermost scope runs once");
        self.open_minted(store, scope_ty, self.open.len())
    }

    fn open_minted(&mut self, store: &mut Store, scope_ty: DyadPtr, fence: usize) -> DyadPtr {
        let parent = self.current().unwrap_or(std::ptr::null_mut());
        debug_assert!(!parent.is_null() || self.open.is_empty(), "a scope opens on a hole");
        let depth = self.open.len();
        let scope = crate::identities::scope::mint(store, scope_ty, parent, depth, fence);
        self.push(scope);
        scope
    }

    /// Endpoints still pending for the scope can no longer settle and are
    /// dropped.
    pub fn pop(&mut self) -> Option<DyadPtr> {
        let s = self.open.pop()?;
        self.read_outward.remove(&s);
        // SAFETY: every pending binding is a binding dyad from the store.
        self.pending.retain(|p| unsafe { Binding::read(p.binding).scope } != s);
        Some(s)
    }

    /// The innermost open scope's fence, 0 on an empty stack.
    ///
    /// # Safety
    /// The innermost open scope, if any, must be a scope node from the store.
    unsafe fn fence(&self) -> usize {
        self.current().map_or(0, |s| {
            debug_assert!(!s.is_null(), "a hole is never the innermost scope");
            // SAFETY: the caller's contract.
            unsafe { crate::identities::scope::fence_of(s) }
        })
    }

    /// Whether `scope` is open further out than the nearest scope around here whose lines run
    /// again or later, so a `move` or `free` here of a name it holds is refused.
    ///
    /// # Safety
    /// As [`Self::position`], and as [`Self::open_new`].
    pub unsafe fn crosses_fence(&self, scope: DyadPtr) -> bool {
        // SAFETY: the caller's contract.
        unsafe { self.position(scope).is_some_and(|depth| depth < self.fence()) }
    }

    /// Whether a scope around here runs again or later.
    ///
    /// # Safety
    /// As [`Self::open_new`].
    pub unsafe fn in_fence(&self) -> bool {
        // SAFETY: the caller's contract.
        unsafe { self.fence() > 0 }
    }

    /// Where `scope` stands in `open`, its depth, when it is open.
    ///
    /// # Safety
    /// `scope` must be null or a scope node from the store.
    pub unsafe fn position(&self, scope: DyadPtr) -> Option<usize> {
        if scope.is_null() {
            return None;
        }
        // SAFETY: a scope node from the store (the caller's contract).
        let depth = unsafe { crate::identities::scope::depth_of(scope) };
        (self.open.get(depth) == Some(&scope)).then_some(depth)
    }

    pub fn current(&self) -> Option<DyadPtr> {
        self.open.last().copied()
    }

    /// # Safety
    /// As [`Self::position`].
    pub unsafe fn is_open(&self, scope: DyadPtr) -> bool {
        // SAFETY: the caller's contract.
        unsafe { self.position(scope) }.is_some()
    }

    /// The open scopes that declare `declared`'s spelling, innermost first and at most `want` of
    /// them, each as the bindings it declared. Where at least half the open scopes could declare
    /// it, the walk goes out from the innermost open scope and stops at the nearest declarations
    /// it needs; else the scopes that declare it are asked which of them are open. Either way a
    /// lookup visits at most twice the fewer of the two.
    fn levels<'t>(&self, declared: Declarations<'t>, want: usize) -> Vec<&'t [DyadPtr]> {
        #[cfg(test)]
        LOOKUPS.with(|n| n.set(n.get() + 1));
        self.levels_below(declared, want, self.open.len())
    }

    /// [`Self::levels`] among the open scopes shallower than depth `below`.
    fn levels_below<'t>(
        &self,
        declared: Declarations<'t>,
        want: usize,
        below: usize,
    ) -> Vec<&'t [DyadPtr]> {
        if 2 * declared.scope_count() < below {
            // SAFETY: the trie keys each binding by the scope node from the store that declares it.
            let at = |s| unsafe { self.position(s) }.filter(|&at| at < below);
            let mut open: Vec<(usize, &[DyadPtr])> =
                declared.by_scope().filter_map(|(s, b)| Some((at(s)?, b))).collect();
            open.sort_unstable_by_key(|&(at, _)| std::cmp::Reverse(at));
            open.into_iter().take(want).map(|(_, b)| b).collect()
        } else {
            let declaring = self.open[..below].iter().rev().map(|&s| declared.in_scope(s));
            declaring.filter(|b| !b.is_empty()).take(want).collect()
        }
    }

    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// The REPL's recovery after an error skipped the balancing pops.
    pub fn truncate(&mut self, depth: usize) {
        while self.open.len() > depth {
            self.pop();
        }
    }

    /// A kept line: the undo log goes, and an endpoint still pending is
    /// dropped (the REPL settles the line's first, at `close_item`).
    pub fn commit(&mut self) {
        self.journal.clear();
        self.pending.clear();
    }

    /// A declaration is removed by spelling *and* declaring scope, so outer
    /// declarations of the same spelling stay. The ends of `freed` stand: the line's run
    /// freed their values, which no rollback brings back.
    pub fn rollback(&mut self, trie: &mut RegexTrie, freed: &[DyadPtr]) {
        while let Some(act) = self.journal.pop() {
            match act {
                Journal::Declared { name, scope } => {
                    // A failed removal means the entry was already pruned.
                    let _ = trie.remove(&name, scope);
                }
                Journal::Ended { binding, .. } if freed.contains(&binding) => {}
                Journal::Ended { binding, prev_end } => {
                    // SAFETY: a journalled binding is a binding dyad from the store.
                    unsafe { Binding::set_end(binding, prev_end) };
                }
            }
        }
        self.pending.clear();
    }

    pub fn resolve(&self, trie: &RegexTrie, name: &str) -> Result<Resolved, ResolveError> {
        self.select(trie, name, false, Left::Value, true)
    }

    /// As `resolve`, for `spelling` as a cell holds it: a leading `.` skips one declaration, as
    /// it did where the cell was lexed.
    pub fn resolve_written(
        &self,
        trie: &RegexTrie,
        spelling: &str,
    ) -> Result<Resolved, ResolveError> {
        let left = if spelling.starts_with('.') { Left::Nothing } else { Left::Value };
        self.select(trie, spelling, false, left, true)
    }

    /// The declaration `name` names here, whether or not a read may take it yet: what a leading
    /// dot written before the name skips.
    pub fn declared(&self, trie: &RegexTrie, name: &str) -> Result<Resolved, ResolveError> {
        self.select_skipping(trie, name, false, Left::Value, 0, false)
    }

    /// `text` resolved where `left` stands left of it. With `fresh` the fresh-spelling patterns
    /// compete too: a spelling nothing declared answers with `fresh` set and the run's length.
    /// With `judged`, a declaration still building its value is no read here; without, it is
    /// the name the spelling stands for, as a body read only where it is built records it.
    pub fn resolve_after(
        &self,
        trie: &RegexTrie,
        text: &str,
        fresh: bool,
        left: Left,
        judged: bool,
    ) -> Result<Resolved, ResolveError> {
        self.select(trie, text, fresh, left, judged)
    }

    /// The one selection rule (DESIGN ›The scope's constructor is the driver‹):
    /// a match ending between two word characters is no candidate; of the
    /// rest, highest `lex_rank` first, longest match at equal rank. A spelling's declarations
    /// count innermost first, and each leading dot skips one ([`skipping_dots`]). Lexed, `.x`
    /// with no declaration that far out, or one still building its value, answers as a fresh
    /// spelling, so a body lexed before its own declarations exist finds them where it is built.
    fn select(
        &self,
        trie: &RegexTrie,
        text: &str,
        include_fresh: bool,
        left: Left,
        judged: bool,
    ) -> Result<Resolved, ResolveError> {
        let dots = skipping_dots(text, left);
        if dots == 0 {
            return self.select_skipping(trie, text, include_fresh, left, 0, judged);
        }
        let name = &text[dots..];
        let found = match self.select_skipping(trie, name, false, Left::Nothing, dots, judged) {
            Err(
                ResolveError::NothingOutward(_)
                | ResolveError::OutOfScope(_)
                | ResolveError::Unknown(_)
                | ResolveError::Unbuilt(_),
            ) if include_fresh => {
                let run = self.select_skipping(trie, name, true, Left::Nothing, 0, judged)?;
                Resolved { fresh: true, ..run }
            }
            found => found?,
        };
        Ok(Resolved { matched: found.matched + dots, ..found })
    }

    /// [`Self::select`] over `text` with no leading dot, the declaration `skip` levels outward of
    /// the innermost. With `judged`, one still building its value ([`Binding::building`]) is
    /// still the one chosen, at its own extent: lexed, it is a fresh spelling, which a `:=` may
    /// declare in a scope inside; read, it is refused.
    fn select_skipping(
        &self,
        trie: &RegexTrie,
        text: &str,
        include_fresh: bool,
        left: Left,
        skip: usize,
        judged: bool,
    ) -> Result<Resolved, ResolveError> {
        if text.is_empty() {
            return Err(ResolveError::Unknown(String::new()));
        }
        let matches = trie.get_all_matches(text);
        let bytes = text.as_bytes();
        // SAFETY: every pointer the trie stores is a binding dyad from the store.
        let fields = |r: DyadPtr| unsafe { Binding::read(r) };
        // One candidate per binding, at its longest match: an optional tail
        // reports every end, an alternation holds the binding on each path.
        let mut cands: Vec<(DyadPtr, usize, bool, bool)> = Vec::new();
        let mut why_none: Option<ResolveError> = None;
        // The matches no open scope declares, each at its length: out of scope only where the
        // text being read wrote one of them.
        let mut unopened: Vec<(Declarations, usize)> = Vec::new();
        for m in &matches {
            let cuts_word = crate::regex_trie::cuts_word(bytes, m.matched);
            let fresh = crate::identities::fresh::is_fresh_key(m.regex_key);
            let spans_path = left == Left::Member && bytes[..m.matched].contains(&b'.');
            if m.matched == 0 || cuts_word || spans_path || (fresh && !include_fresh) {
                continue;
            }
            // A declaration's range is its whole scope, so a dead one still holds its scope's
            // level, and gives way only to the declaration its scope makes again after it. The
            // levels are the open scopes that declare the spelling, innermost first, and `skip`
            // passes over as many. Two live in one scope are the spelling's two identities, and
            // what stands left of it picks one.
            let levels = self.levels(m.bindings, skip + 1);
            let level = levels.get(skip).copied();
            let twins: Vec<DyadPtr> = level
                .unwrap_or_default()
                .iter()
                .copied()
                .filter(|&r| !fields(r).is_dead())
                .collect();
            let binding = match twins[..] {
                [] => None,
                [one] => Some(one),
                _ => {
                    let takes_none = left.takes_none(bytes.get(m.matched));
                    let fits = |r: DyadPtr| {
                        // SAFETY: `r` is a binding dyad from the store, and the identity it names
                        // is null or a dyad from the store, which `takes_lhs` is given only when
                        // not null.
                        unsafe {
                            let id = fields(r).names(r);
                            !id.is_null() && crate::identities::meta::takes_lhs(id) != takes_none
                        }
                    };
                    twins.into_iter().max_by_key(|&r| fits(r))
                }
            };
            let Some(binding) = binding else {
                let spelling = text[..m.matched].to_string();
                if level.is_some() {
                    why_none = Some(ResolveError::Dead(spelling));
                } else if !levels.is_empty() {
                    why_none = Some(ResolveError::NothingOutward(spelling));
                } else {
                    unopened.push((m.bindings, m.matched));
                }
                continue;
            };
            let readable = !judged || !fields(binding).building;
            match cands.iter_mut().find(|(r, _, _, _)| *r == binding) {
                Some(e) => e.1 = e.1.max(m.matched),
                None => cands.push((binding, m.matched, fresh, readable)),
            }
        }
        let mut best: Option<(f64, usize, Resolved, bool)> = None;
        let mut tied = false;
        for (binding, matched, fresh, readable) in cands {
            let f = fields(binding);
            // Off its binding: a second name for one identity ranks on its own.
            let rank = f.lex_rank;
            if !fresh && rank != crate::binding::DEFAULT_LEX_RANK {
                crate::regex_trie::ranked_met(bytes[0]);
            }
            let better = match &best {
                None => true,
                Some((r, n, _, _)) => rank > *r || (rank == *r && matched > *n),
            };
            if better {
                // SAFETY: `binding` is a binding dyad from the store.
                let identity = unsafe { f.names(binding) };
                let r = Resolved { fresh, matched, binding, identity, scope: f.scope };
                best = Some((rank, matched, r, readable));
                tied = false;
            } else if matches!(&best, Some((r, n, _, _)) if rank == *r && matched == *n) {
                tied = true;
            }
        }
        match best {
            Some(_) if tied => Err(ResolveError::Tied),
            Some((_, _, r, false)) if include_fresh => {
                Ok(Resolved { fresh: true, identity: std::ptr::null_mut(), ..r })
            }
            Some((_, matched, _, false)) => Err(ResolveError::Unbuilt(text[..matched].to_string())),
            Some((_, _, r, true)) => Ok(r),
            None => Err(why_none
                .or_else(|| self.written_here(text, &unopened))
                .unwrap_or_else(|| ResolveError::Unknown(unknown_spelling(text)))),
        }
    }

    /// The first of `unopened` that a scope of the text being read declares, out of scope here;
    /// none where only another text declares them, a file the seed carries or one imported, as no
    /// name of a file reaches the text that reads it but its `pub` ones (›Importing is dropping
    /// the text there, wrapped in its own scope‹ [[R306]]).
    fn written_here(&self, text: &str, unopened: &[(Declarations, usize)]) -> Option<ResolveError> {
        if unopened.is_empty() {
            return None;
        }
        let open = self.open_sections();
        // SAFETY: the trie keys each binding by the scope node from the store that declares it.
        let here = |s| unsafe { section_of(s) }.is_some_and(|s| open.contains(&s));
        let (_, matched) =
            unopened.iter().find(|(declared, _)| declared.by_scope().any(|(s, _)| here(s)))?;
        Some(ResolveError::OutOfScope(text[..*matched].to_string()))
    }

    /// The sections the open scopes stand in, a hole standing in none.
    fn open_sections(&self) -> Vec<DyadPtr> {
        let mut sections = Vec::new();
        let mut last: Option<(DyadPtr, Option<DyadPtr>)> = None;
        for &scope in self.open.iter().filter(|s| !s.is_null()) {
            // SAFETY: every scope the stack holds but a hole is a scope node from the store.
            let parent = unsafe { crate::identities::scope::parent_of(scope) };
            let section = match last {
                // A scope opened inside the one below it stands in that one's section, or is one.
                Some((below, section)) if parent == below => section.or(Some(scope)),
                // SAFETY: as above.
                _ => unsafe { section_of(scope) },
            };
            last = Some((scope, section));
            if let Some(section) = section.filter(|s| !sections.contains(s)) {
                sections.push(section);
            }
        }
        sections
    }

    /// `name` declared in the innermost open scope, refused only where a declaration of it is
    /// still live in that scope (›Name resolution: a bare name is the innermost declaration of
    /// its spelling, each leading dot skips one more outward, and a spelling is declared again
    /// only in another scope‹ [[R335]]): a dead name is free to declare again, a fresh entry
    /// beside the dead one. `name` is the binding's spelling, entered under the key its record
    /// says.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; this writes its `scope`.
    pub unsafe fn declare(
        &mut self,
        trie: &mut RegexTrie,
        name: &str,
        binding: DyadPtr,
    ) -> Result<(), ResolveError> {
        let scope = self.current().expect("declare needs an open scope");
        // SAFETY: the caller's contract.
        unsafe { self.declare_in(trie, name, binding, scope, &[scope]) }
    }

    /// `declare` into `scope`, an open scope that need not be the innermost, refused where a
    /// declaration of `name` is still live in one of `siblings`, the scopes whose declarations
    /// are one scope's: a type body's fields and its own lines.
    ///
    /// # Safety
    /// As [`ScopeStack::declare`].
    pub unsafe fn declare_in(
        &mut self,
        trie: &mut RegexTrie,
        name: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        siblings: &[DyadPtr],
    ) -> Result<(), ResolveError> {
        // SAFETY: the caller's contract.
        unsafe { self.declare_in_with_brackets(trie, name, binding, scope, siblings, &|_| true) }
    }

    /// [`Self::declare_in`], where `bracket` says of an identity whether its token opens or
    /// closes a bracket: a binding that cuts every text as the one it shadows enters unlogged.
    ///
    /// # Safety
    /// As [`ScopeStack::declare`].
    pub unsafe fn declare_in_with_brackets(
        &mut self,
        trie: &mut RegexTrie,
        name: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        siblings: &[DyadPtr],
        bracket: &dyn Fn(DyadPtr) -> bool,
    ) -> Result<(), ResolveError> {
        // SAFETY: the caller's contract.
        unsafe {
            if self.live_in(trie, name, binding, siblings)?.is_some() {
                return Err(ResolveError::Redeclared(name.to_string()));
            }
            self.enter(trie, name, binding, scope, bracket)
        }
    }

    /// `binding` entered under `name` in `scope`, the checks passed; refused, nothing entered,
    /// where a chunk of its pattern does not compile.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, built for this name; this writes its
    /// `scope`. `scope` must be a scope node from the store.
    unsafe fn enter(
        &mut self,
        trie: &mut RegexTrie,
        name: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        bracket: &dyn Fn(DyadPtr) -> bool,
    ) -> Result<(), ResolveError> {
        debug_assert!(
            // SAFETY: the caller's contract.
            unsafe { self.position(scope) }.is_some(),
            "a name is declared into an open scope, which stands at its depth"
        );
        // SAFETY: the caller's contract.
        let key = unsafe { Binding::read(binding) }.key(name);
        // SAFETY: as above.
        let entered = if unsafe { self.cuts_alike(trie, name, &key, binding, scope, bracket) } {
            trie.insert_cutting_alike(&key, scope, binding)
        } else {
            trie.insert(&key, scope, binding)
        };
        entered.map_err(ResolveError::Index)?;
        // SAFETY: as above.
        unsafe { Binding::set_scope(binding, scope) };
        self.journal.push(Journal::Declared { name: key, scope });
        self.pending.push(Pending { binding, endpoint: Endpoint::Start });
        Ok(())
    }

    /// Whether `binding`, about to enter under `key` in `scope`, gives every token lexed where
    /// `scope` is open the length and bracket role the declaration it shadows gave (›Every
    /// spelling has a `lex_rank`; rank first, then length‹ [[R253]]): no dotted read reaches the
    /// spelling, `scope` declares it nowhere yet, the nearest open scope outward that declares it
    /// holds one live binding, of `binding`'s rank, and neither identity opens or closes a
    /// bracket or reads an extent. A `:=` binding enters before its value names an identity, and
    /// is given one later unlogged, so for it this rests on no `:=` value being a bracket or an
    /// extent reader.
    ///
    /// # Safety
    /// As [`Self::enter`].
    unsafe fn cuts_alike(
        &self,
        trie: &RegexTrie,
        name: &str,
        key: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        bracket: &dyn Fn(DyadPtr) -> bool,
    ) -> bool {
        // SAFETY: `binding` and every pointer the trie stores are binding dyads from the store.
        let fields = |r: DyadPtr| unsafe { Binding::read(r) };
        let plain = |r: DyadPtr| {
            // SAFETY: as above; the identity a binding names is null or a dyad from the store.
            let id = unsafe { fields(r).names(r) };
            // SAFETY: `id` is null or a dyad from the store, as above.
            let extent = unsafe { crate::identities::meta::extent_reader(id) };
            id.is_null() || !bracket(id) && extent.is_none()
        };
        let rec = fields(binding);
        let skipped = name.chars().next().is_none_or(a_skip_reaches);
        if rec.pattern || skipped {
            return false;
        }
        let Some(declared) = trie.bindings_for_key(key) else { return false };
        // SAFETY: the caller's contract.
        let Some(at) = (unsafe { self.position(scope) }) else { return false };
        if !declared.in_scope(scope).is_empty() {
            return false;
        }
        let Some(&level) = self.levels_below(declared, 1, at).first() else { return false };
        let mut live = level.iter().copied().filter(|&r| !fields(r).is_dead());
        let (Some(shadowed), None) = (live.next(), live.next()) else { return false };
        fields(shadowed).lex_rank == rec.lex_rank && plain(shadowed) && plain(binding)
    }

    /// `binding`, entered under `name` in the scope its record names, is entered in `scope`
    /// instead, its checks against its siblings passed already: a type body's line is declared
    /// before its value says whether it is a field or one of the type's own members.
    ///
    /// # Safety
    /// As [`ScopeStack::enter`], `binding` entered already.
    pub unsafe fn move_into(
        &mut self,
        trie: &mut RegexTrie,
        name: &str,
        binding: DyadPtr,
        scope: DyadPtr,
    ) {
        // SAFETY: the caller's contract.
        let record = unsafe { Binding::read(binding) };
        let key = record.key(name);
        let removed = trie.remove(&key, record.scope);
        debug_assert!(removed.is_ok(), "`move_into` moves a binding its scope has entered");
        // SAFETY: as above.
        unsafe { Binding::set_scope(binding, scope) };
        trie.insert(&key, scope, binding).expect("the key compiled when it was entered");
        self.journal.push(Journal::Declared { name: key, scope });
    }

    /// A use at `at`, written `written`, read `binding`: every open scope inside the one that
    /// declares it notes the spelling, since a declaration of it there, below the use, would be
    /// what the use reads: stand-in for #356. A use written with dots keeps no record, since a
    /// declaration of the same record there may be one more for its dots to skip.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub unsafe fn note_read(&mut self, written: &str, binding: DyadPtr, at: usize) {
        // SAFETY: the caller hands a binding dyad from the store, which names its scope's node.
        let Some(from) = (unsafe { self.position(Binding::read(binding).scope) }) else { return };
        let spelling = written.trim_start_matches('.');
        let record = if spelling.len() == written.len() {
            // SAFETY: as above.
            unsafe { Binding::origin_of(binding) }
        } else {
            std::ptr::null_mut()
        };
        // A hole notes reads as a scope does, unchecked on this hot walk: nothing is declared
        // into it, so nothing asks, and its pop drops them.
        for &inside in &self.open[from + 1..] {
            let reads = self.read_outward.entry(inside).or_default();
            match reads.get_mut(spelling) {
                Some(read) => {
                    read.elsewhere |= read.first != at;
                    if read.record != record {
                        read.record = std::ptr::null_mut();
                    }
                }
                None => {
                    let read = OutwardRead { first: at, elsewhere: false, record };
                    reads.insert(spelling.to_string(), read);
                }
            }
        }
    }

    /// Whether a declaration of `name` into `scope`, written at `at`, stands below a use in that
    /// scope that read the spelling further out, none of `siblings`, the scopes it is checked
    /// against as one, declaring it already: the seed sees a name only below its declaration, so
    /// the use would change what it reads: stand-in for #356. A declaration of the record every
    /// such use read, each written without a dot, gives them the same value; only the scope and
    /// the line its copy holds are its own.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store.
    pub unsafe fn read_above(
        &self,
        trie: &RegexTrie,
        name: &str,
        binding: DyadPtr,
        scope: DyadPtr,
        siblings: &[DyadPtr],
        at: usize,
    ) -> bool {
        let Some(&read) = self.read_outward.get(&scope).and_then(|r| r.get(name)) else {
            return false;
        };
        // SAFETY: the caller hands a binding dyad from the store.
        if unsafe { Binding::origin_of(binding) } == read.record {
            return false;
        }
        // SAFETY: as above.
        let key = unsafe { Binding::read(binding) }.key(name);
        let declared = trie
            .bindings_for_key(&key)
            .is_some_and(|d| siblings.iter().any(|&s| !d.in_scope(s).is_empty()));
        (read.first != at || read.elsewhere) && !declared
    }

    /// The live binding of one of `scopes` that a declaration of `name`, keyed as `binding`'s
    /// record says, would meet: one under that very key, or for a spelling that stands for
    /// itself, one that matches its whole text. A pattern meets only its own key: two patterns
    /// that can match the same length at equal rank are caught when text hits both (`Tied`),
    /// since deciding it here needs automaton intersection.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store, and each of `scopes` a scope node from it.
    pub unsafe fn live_in(
        &self,
        trie: &RegexTrie,
        name: &str,
        binding: DyadPtr,
        scopes: &[DyadPtr],
    ) -> Result<Option<DyadPtr>, ResolveError> {
        // SAFETY: `binding` and every pointer the trie stores are binding dyads from the store.
        let fields = |r: DyadPtr| unsafe { Binding::read(r) };
        let here = |declared: Declarations<'_>| {
            scopes
                .iter()
                // SAFETY: the caller's contract.
                .filter(|&&s| unsafe { self.is_open(s) })
                .flat_map(|&s| declared.in_scope(s))
                .copied()
                .find(|&r| !fields(r).is_dead())
        };
        let rec = fields(binding);
        let keyed = trie.bindings_for_key(&rec.key(name)).and_then(here);
        if keyed.is_some() || rec.pattern {
            return Ok(keyed);
        }
        let matches = trie.get_all_matches(name);
        Ok(matches
            .iter()
            .filter(|m| {
                m.matched == name.len() && !crate::identities::fresh::is_fresh_key(m.regex_key)
            })
            .find_map(|m| here(m.bindings)))
    }

    /// `node` is the provisional `end` until `settle_item` replaces it with
    /// the body item (DESIGN ›Memory and concurrency‹).
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; this writes its `end`.
    pub unsafe fn mark_dead(&mut self, binding: DyadPtr, node: DyadPtr) {
        // SAFETY: `binding` is a binding dyad the trie returned.
        let prev_end = unsafe { Binding::replace_end(binding, node) };
        self.journal.push(Journal::Ended { binding, prev_end });
        self.pending.push(Pending { binding, endpoint: Endpoint::End });
    }

    /// Where the ends written from here on begin, for [`ScopeStack::undo_ends`].
    pub fn ends_mark(&self) -> usize {
        self.journal.len()
    }

    /// The names of scopes still open, and the names `file_name` says a file declares, that a
    /// `move` or `free` ended since `mark` are live again, as rollback leaves them, and stay in
    /// the journal and the pending endpoints: the next arm of an `if` starts from the names as
    /// they stood when the `if` began (›A binding is live while its scope is open and it is not
    /// dead; it carries a range‹ [[R337]]). Returns each such name once, with the node that ended
    /// it.
    ///
    /// # Safety
    /// Every journalled binding must be a binding dyad from the store.
    pub unsafe fn undo_ends(
        &mut self,
        mark: usize,
        file_name: impl Fn(DyadPtr) -> bool,
    ) -> Vec<(DyadPtr, DyadPtr)> {
        let mut undone: Vec<(DyadPtr, DyadPtr)> = Vec::new();
        for act in self.journal[mark..].iter().rev() {
            let &Journal::Ended { binding, prev_end } = act else {
                continue;
            };
            // A file's name outlives the scope its copy stands in: stand-in for #692.
            // SAFETY: the caller's contract; a binding names its scope's node.
            if !unsafe { self.is_open(Binding::read(binding).scope) } && !file_name(binding) {
                continue;
            }
            // SAFETY: as above.
            let node = unsafe { Binding::replace_end(binding, prev_end) };
            if !undone.iter().any(|&(b, _)| b == binding) {
                undone.push((binding, node));
            }
        }
        undone
    }

    /// Every endpoint pending for `scope` now points at `item`, the line as a
    /// whole: a `move` inside an `if` body ends the outer name at the `if`
    /// (DESIGN ›Name resolution is scope-filtered‹).
    ///
    /// # Safety
    /// Every pending binding must be a binding dyad from the store; `item` is
    /// stored, never read.
    pub unsafe fn settle_item(&mut self, scope: DyadPtr, item: DyadPtr) {
        let mut i = 0;
        while i < self.pending.len() {
            let binding = self.pending[i].binding;
            // SAFETY: every pending binding is a binding dyad from the store.
            if unsafe { Binding::read(binding).scope } != scope {
                i += 1;
                continue;
            }
            let p = self.pending.swap_remove(i);
            // SAFETY: every pending binding is a binding dyad from the store.
            unsafe {
                match p.endpoint {
                    Endpoint::Start => Binding::set_start(binding, item),
                    Endpoint::End => Binding::set_end(binding, item),
                }
            }
        }
    }

    /// `item` is a complete line of the innermost scope: the names it declared
    /// or ended settle on it, and it joins the scope's `dyads`.
    ///
    /// # Safety
    /// As [`ScopeStack::settle_item`]; `array_ty` the `array` identity.
    pub unsafe fn close_item(&mut self, store: &mut Store, array_ty: DyadPtr, item: DyadPtr) {
        let scope = self.current().expect("a line closes inside an open scope");
        // SAFETY: the caller's contract.
        unsafe {
            self.settle_item(scope, item);
            crate::identities::scope::push_item(store, array_ty, scope, item);
        }
    }

    /// The name becomes another spelling of an existing identity (a type), so
    /// pointer-identity checks see the original; the binding's range, journal
    /// entry and pending endpoint are untouched.
    ///
    /// # Safety
    /// `binding` must be a binding dyad from the store; this writes its `dyad`.
    pub unsafe fn rebind(&mut self, binding: DyadPtr, identity: DyadPtr) {
        // SAFETY: `binding` is a binding dyad from the store.
        unsafe { Binding::set_dyad(binding, identity) };
    }
}
