// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The hybrid regex-trie, the lexing name index. Literal prefixes ride a
//! byte-path; residual regex chunks are branches, matched separately so
//! lookup is true longest-match, a literal beating a regex at equal length.
//! Values are binding dyads the store owns; resolution policy is the parser's.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::collections::VecDeque;

use regex_automata::meta::{self, Regex};
use regex_automata::util::syntax;
use regex_automata::{Anchored, Input};

use crate::binding::Binding;
use crate::dyad::DyadPtr;

use crate::regex_splitting::{is_pure_literal, regex_splitting, Segment};
use crate::start_graph::{Carry, In, Out};

/// The byte reserved as the end-of-word marker; its child slot holds `None`.
const EOW: u8 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexTrieError {
    /// No entry matches the spelling.
    NodeNotFound,
    /// A residual regex segment failed to compile.
    BadPattern(String),
}

/// How many scopes a spelling scans for one before it keeps an index of them.
const SCAN: usize = 8;

#[cfg(test)]
thread_local! {
    /// How many scopes the lookups on this thread asked a spelling for, and bindings they got.
    pub(crate) static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One scope's `bindings` asked for, counted in [`WALKED`] under test.
fn walked(bindings: &[DyadPtr]) {
    #[cfg(test)]
    WALKED.with(|n| n.set(n.get() + 1 + bindings.len()));
    #[cfg(not(test))]
    let _ = bindings;
}

/// A set of bytes, one bit each.
#[derive(Clone, Copy)]
struct Bytes([u64; 4]);

impl Bytes {
    const ALL: Bytes = Bytes([u64::MAX; 4]);
    const NONE: Bytes = Bytes([0; 4]);

    fn insert(&mut self, b: u8) {
        self.0[usize::from(b >> 6)] |= 1 << (b & 63);
    }

    fn union(&mut self, other: Bytes) {
        for (word, more) in self.0.iter_mut().zip(other.0) {
            *word |= more;
        }
    }

    fn contains(&self, b: u8) -> bool {
        self.0[usize::from(b >> 6)] & (1 << (b & 63)) != 0
    }
}

/// What cuts text on this thread, the one every parse is on ([`crate::stack::on_work_stack`]).
struct Cuts {
    /// How many times a cut may have changed.
    changes: u64,
    /// The last changes, oldest first, the last of them the `changes`th.
    log: VecDeque<Change>,
    /// The bytes a spelling ranked off its default may start with.
    ranked: Bytes,
    /// A cut met a spelling ranked off its default that no write marked ([`ranked_met`]).
    blind: bool,
}

thread_local! {
    static CUTS: RefCell<Cuts> = const {
        RefCell::new(Cuts { changes: 0, log: VecDeque::new(), ranked: Bytes::NONE, blind: false })
    };
}

/// The stamp an answer about where text is cut is walked under, to ask [`changes_since`] with;
/// `None` once [`ranked_met`] met a rank no write marked, from when no answer stands.
pub fn cut_changes() -> Option<u64> {
    CUTS.with_borrow(|c| (!c.blind).then_some(c.changes))
}

/// Tells `each` every change since the stamp `walked`, oldest first; `false`, telling it none,
/// when the log no longer holds them all or no answer stands.
pub fn changes_since(walked: u64, each: impl FnMut(&Change)) -> bool {
    CUTS.with_borrow(|c| {
        let since = c.changes - walked;
        let held = !c.blind && since <= c.log.len() as u64;
        if held {
            c.log.range(c.log.len() - since as usize..).for_each(each);
        }
        held
    })
}

fn cut_changed(c: &mut Cuts, change: Change) {
    // A reader further behind than this walks again everything it kept.
    const HELD: usize = 4096;
    c.changes += 1;
    if c.log.len() == HELD {
        c.log.pop_front();
    }
    c.log.push_back(change);
}

/// A cut met a spelling ranked off its default, starting with `first`; where no write marked
/// `first` ([`rank_changed`]), from then on no answer stands.
pub fn ranked_met(first: u8) {
    CUTS.with_borrow_mut(|c| {
        if !c.ranked.contains(first) {
            c.blind = true;
        }
    });
}

/// The rank of the spelling written `spelling`, a pattern when `pattern`, or of one nothing told
/// when `None`, was written; `off_default` when it is not its default, and the spelling no fresh
/// one. Rank comes before length (›Every spelling has a `lex_rank`; rank first, then length‹
/// [[R253]]), so from then on a plain word starting where it may moves a cut as it is declared
/// or ends.
pub fn rank_changed(spelling: Option<&[u8]>, pattern: bool, off_default: bool) {
    let changes = spelling.map_or_else(|| vec![Change::anywhere()], |s| Change::of(s, pattern));
    CUTS.with_borrow_mut(|c| {
        if off_default {
            c.ranked.union(Change::first(&changes));
        }
        changes.into_iter().for_each(|change| cut_changed(c, change));
    });
}

/// A byte of a plain word: a match never ends between two of them.
pub fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether a match of `len` bytes at the start of `text` ends between two word characters, where
/// no declared spelling's match is a candidate (›Every spelling has a `lex_rank`; rank first,
/// then length‹ [[R253]]).
pub fn cuts_word(text: &[u8], len: usize) -> bool {
    len > 0 && text.get(len).is_some_and(|&b| is_word_byte(b)) && is_word_byte(text[len - 1])
}

/// Where a changed spelling may cut text otherwise: at a start whose text begins with `lead`,
/// with a match of `lead` alone when `whole`, and at every start when `lead` is empty.
pub struct Change {
    pub lead: Box<[u8]>,
    pub whole: bool,
}

impl Change {
    fn anywhere() -> Change {
        Change { lead: Box::default(), whole: false }
    }

    /// One for each path of a spelling written `spelling`, a pattern when `pattern`.
    fn of(spelling: &[u8], pattern: bool) -> Vec<Change> {
        match (pattern, std::str::from_utf8(spelling)) {
            (true, Ok(key)) => Change::along(&regex_splitting(key)),
            (true, Err(_)) => vec![Change::anywhere()],
            (false, _) => vec![Change { lead: spelling.into(), whole: true }],
        }
    }

    /// One for each of `paths`: a regex after the leading literal leaves open where a match
    /// ends, and one leading may start it anywhere.
    fn along(paths: &[Vec<Segment>]) -> Vec<Change> {
        let change = |path: &Vec<Segment>| {
            let lead = match path.first() {
                Some(seg) if seg.is_lit => seg.str.as_bytes(),
                _ => &[],
            };
            Change { lead: lead.into(), whole: path.len() == 1 && !lead.is_empty() }
        };
        paths.iter().map(change).collect()
    }

    /// The bytes a match after one of `changes` may start with.
    fn first(changes: &[Change]) -> Bytes {
        let mut first = Bytes::NONE;
        for change in changes {
            match change.lead.first() {
                Some(&b) => first.insert(b),
                None => return Bytes::ALL,
            }
        }
        first
    }
}

/// A spelling written `spelling`, a pattern when `pattern`, entered the trie, left it, ended or
/// came back: a symbol or a pattern changes where text is cut, a plain word only where a
/// spelling ranked off its default may start too (›Every name of a scope is seen from anywhere
/// in it; written order counts in four cases only‹ [[R372]], [`rank_changed`]).
pub fn spelling_changed(spelling: &[u8], pattern: bool) {
    logged(spelling, || Change::of(spelling, pattern));
}

/// [`spelling_changed`] for a spelling keyed `key`, along `paths`.
fn key_changed(key: &str, paths: &[Vec<Segment>]) {
    logged(key.as_bytes(), || Change::along(paths));
}

fn logged(spelling: &[u8], changes: impl FnOnce() -> Vec<Change>) {
    let plain = spelling.iter().copied().all(is_word_byte);
    CUTS.with_borrow_mut(|c| {
        if !plain || spelling.first().is_none_or(|&b| c.ranked.contains(b)) {
            changes().into_iter().for_each(|change| cut_changed(c, change));
        }
    });
}

/// A spelling whose path ends at a node, under the key it was inserted with;
/// every alternation path of one `insert` holds the same binding pointers.
#[derive(Debug)]
struct Spelling {
    key: String,
    /// Each scope that declares the spelling, with the bindings it declared in the order entered:
    /// a lookup asks the scopes open where it reads, never every scope that ever declared it
    /// (›Reading a program takes time in step with its size; no walk runs once per path‹ [[R170]]).
    scopes: Vec<(DyadPtr, Vec<DyadPtr>)>,
    /// Where each scope of `scopes` stands in it; empty while they are few enough to scan.
    at: HashMap<DyadPtr, usize, std::hash::BuildHasherDefault<WordHasher>>,
}

/// The hash of one word: the two halves of its product with an odd constant, folded.
/// Fixed, which is safe while its keys are addresses the seed made: no program picks one.
#[derive(Default)]
struct WordHasher(u64);

impl std::hash::Hasher for WordHasher {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_usize(b.into()));
    }

    fn write_usize(&mut self, word: usize) {
        let product = u128::from(self.0 ^ word as u64) * 0x9E37_79B9_7F4A_7C15;
        self.0 = (product as u64) ^ (product >> 64) as u64;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl Spelling {
    fn new(key: String, scopes: Vec<(DyadPtr, Vec<DyadPtr>)>) -> Self {
        let mut spelling = Spelling { key, scopes, at: HashMap::default() };
        spelling.index();
        spelling
    }

    fn index(&mut self) {
        if self.at.is_empty() && self.scopes.len() > SCAN {
            self.at = self.scopes.iter().enumerate().map(|(i, &(scope, _))| (scope, i)).collect();
        }
    }

    fn find(&self, scope: DyadPtr) -> Option<usize> {
        if self.at.is_empty() {
            self.scopes.iter().position(|&(s, _)| s == scope)
        } else {
            self.at.get(&scope).copied()
        }
    }

    fn in_scope(&self, scope: DyadPtr) -> &[DyadPtr] {
        let bindings = self.find(scope).map_or(&[][..], |i| &self.scopes[i].1);
        walked(bindings);
        bindings
    }

    fn push(&mut self, scope: DyadPtr, binding: DyadPtr) {
        match self.find(scope) {
            Some(i) => self.scopes[i].1.push(binding),
            None => {
                if !self.at.is_empty() {
                    self.at.insert(scope, self.scopes.len());
                }
                self.scopes.push((scope, vec![binding]));
                self.index();
            }
        }
    }

    /// `binding` taken out of `scope`'s bindings; true once the spelling holds none.
    fn remove(&mut self, scope: DyadPtr, binding: DyadPtr) -> bool {
        if let Some(i) = self.find(scope) {
            let bindings = &mut self.scopes[i].1;
            bindings.retain(|&r| r != binding);
            if bindings.is_empty() {
                self.scopes.swap_remove(i);
                if !self.at.is_empty() {
                    self.at.remove(&scope);
                    if let Some(&(moved, _)) = self.scopes.get(i) {
                        self.at.insert(moved, i);
                    }
                }
            }
        }
        self.scopes.is_empty()
    }
}

/// One spelling's bindings, by the scope that declares each.
#[derive(Debug, Clone, Copy)]
pub struct Declarations<'a>(&'a Spelling);

impl<'a> Declarations<'a> {
    /// The bindings `scope` declares, in the order entered.
    pub fn in_scope(self, scope: DyadPtr) -> &'a [DyadPtr] {
        self.0.in_scope(scope)
    }

    /// How many scopes declare the spelling.
    pub fn scope_count(self) -> usize {
        self.0.scopes.len()
    }

    /// Each scope that declares the spelling, with the bindings it declared, in no set order.
    pub fn by_scope(self) -> impl Iterator<Item = (DyadPtr, &'a [DyadPtr])> {
        self.0.scopes.iter().map(|(scope, bindings)| {
            walked(bindings);
            (*scope, &bindings[..])
        })
    }

    /// Every binding, scope by scope.
    #[cfg(test)]
    pub fn all(self) -> Vec<DyadPtr> {
        self.0.scopes.iter().flat_map(|(_, bindings)| bindings.iter().copied()).collect()
    }
}

/// One spelling's match: the parser picks among its bindings the one the open scopes hold.
#[derive(Debug)]
pub struct MatchResult<'a> {
    /// Bytes consumed from the start of the input.
    pub matched: usize,
    pub regex_key: &'a str,
    pub bindings: Declarations<'a>,
}

impl<'a> MatchResult<'a> {
    fn of(matched: usize, spelling: &'a Spelling) -> Self {
        MatchResult { matched, regex_key: &spelling.key, bindings: Declarations(spelling) }
    }
}

/// A regex branch, its matcher compiled when the branch is made, so a lookup only reads it.
struct RegexEntry {
    node: Box<RegexTrie>,
    pattern: String,
    matcher: Regex,
}

impl RegexEntry {
    /// Length of this branch's match starting at `pos`, which may be empty
    /// (`\b`, `x*`). The bytes before `pos` stay in view, so a `\b` at the
    /// chunk's start reads the char before it, as it does in the whole pattern.
    fn match_len(&self, hay: &[u8], pos: usize) -> Option<usize> {
        let input = Input::new(hay).range(pos..).anchored(Anchored::Yes);
        self.matcher.search(&input).map(|m| m.end() - pos)
    }
}

/// The chunk as `regex::bytes` builds a pattern: leftmost-first, over any bytes. Every search is
/// anchored at one place, where a prefilter never helps and the one-pass DFA only backs up the
/// lazy one, so neither is built: every start builds its patterns anew.
fn compile(pattern: &str) -> Result<Regex, RegexTrieError> {
    Regex::builder()
        .configure(meta::Config::new().utf8_empty(false).onepass(false).auto_prefilter(false))
        .syntax(syntax::Config::new().utf8(false))
        .build(pattern)
        .map_err(|err| RegexTrieError::BadPattern(format!("{pattern}: {err}")))
}

/// A node: `present` holds one bit per byte that has a slot, `below` how many of its bits are set
/// in the words before each word, and `children` those slots in byte order, so a byte's slot
/// stands after one slot per set bit below it. Byte 0 is the EOW sentinel, and its slot alone
/// holds `None`.
pub struct RegexTrie {
    present: [u64; 4],
    below: [u8; 4],
    children: Vec<Option<Box<RegexTrie>>>,
    /// The paths of several spellings can end at one node (`x|ab` and `ab|y`
    /// at `ab`), so each is kept, and found, under its own key.
    spellings: Vec<Spelling>,
    regexes: Vec<RegexEntry>,
}

impl Default for RegexTrie {
    fn default() -> Self {
        Self::new()
    }
}

/// A branch's regex is not carried: it compiles as the branch is read back.
impl Carry for RegexTrie {
    fn carry(&self, out: &mut Out) {
        let RegexTrie { present: _, below: _, children, spellings, regexes } = self;
        self.bytes().collect::<Vec<u8>>().carry(out);
        children.carry(out);
        out.usize(spellings.len());
        for Spelling { key, scopes, at: _ } in spellings {
            key.carry(out);
            scopes.carry(out);
        }
        out.usize(regexes.len());
        for RegexEntry { node, pattern, matcher: _ } in regexes {
            node.carry(out);
            pattern.carry(out);
        }
    }

    fn uncarry(inp: &mut In) -> Self {
        let mut node = RegexTrie::new();
        for byte in Vec::<u8>::uncarry(inp) {
            node.mark(byte);
        }
        node.children = Carry::uncarry(inp);
        let n = inp.usize();
        node.spellings = (0..n)
            .map(|_| {
                let key = Carry::uncarry(inp);
                Spelling::new(key, Carry::uncarry(inp))
            })
            .collect();
        let n = inp.usize();
        node.regexes = (0..n)
            .map(|_| {
                let node = Carry::uncarry(inp);
                let pattern: String = Carry::uncarry(inp);
                let matcher = compile(&pattern)
                    .expect("a carried branch's pattern compiled when it was made");
                RegexEntry { node, pattern, matcher }
            })
            .collect();
        node
    }
}

/// The word of a node's `present` that holds byte `c`'s bit, and that bit.
fn bit(c: u8) -> (usize, u64) {
    (usize::from(c >> 6), 1 << (c & 63))
}

impl RegexTrie {
    pub fn new() -> Self {
        RegexTrie {
            present: [0; 4],
            below: [0; 4],
            children: Vec::new(),
            spellings: Vec::new(),
            regexes: Vec::new(),
        }
    }

    fn has(&self, c: u8) -> bool {
        let (word, bit) = bit(c);
        self.present[word] & bit != 0
    }

    /// Each byte that has a slot, in byte order, so the n-th stands at slot n.
    fn bytes(&self) -> impl Iterator<Item = u8> + '_ {
        (0u8..).zip(self.present).flat_map(|(word, mut bits)| {
            std::iter::from_fn(move || {
                (bits != 0).then(|| {
                    let low = bits.trailing_zeros() as u8;
                    bits &= bits - 1;
                    word * 64 + low
                })
            })
        })
    }

    /// Each literal child with its byte, in byte order; the EOW slot holds none.
    fn lit_children(&self) -> impl Iterator<Item = (u8, &RegexTrie)> {
        self.bytes().zip(&self.children).filter_map(|(c, slot)| Some((c, slot.as_deref()?)))
    }

    /// Where byte `c`'s slot stands, or would stand, among the slots: the count of set bits below
    /// its bit.
    fn place(&self, c: u8) -> usize {
        let (word, bit) = bit(c);
        usize::from(self.below[word]) + (self.present[word] & (bit - 1)).count_ones() as usize
    }

    /// Where byte `c`, which has a slot, has it.
    fn at(&self, c: u8) -> usize {
        // Each byte of a long name but its last walks a node of one slot.
        if self.children.len() == 1 {
            0
        } else {
            self.place(c)
        }
    }

    /// Byte `c`'s slot, if it has one.
    fn slot(&self, c: u8) -> Option<&Option<Box<RegexTrie>>> {
        if !self.has(c) {
            return None;
        }
        // As `at`, without a bounds check on the walk.
        Some(match &self.children[..] {
            [only] => only,
            all => &all[self.place(c)],
        })
    }

    fn lit_child(&self, c: u8) -> Option<&RegexTrie> {
        self.slot(c)?.as_deref()
    }

    fn lit_child_mut(&mut self, c: u8) -> Option<&mut RegexTrie> {
        if !self.has(c) {
            return None;
        }
        let at = self.at(c);
        self.children[at].as_deref_mut()
    }

    /// Sets byte `c`'s bit, which was clear.
    fn mark(&mut self, c: u8) {
        let (word, bit) = bit(c);
        self.present[word] |= bit;
        for n in &mut self.below[word + 1..] {
            *n += 1;
        }
    }

    /// Gives byte `c`, which has no slot, one holding `child`; where it stands.
    fn open(&mut self, c: u8, child: Option<Box<RegexTrie>>) -> usize {
        let at = self.place(c);
        self.mark(c);
        self.children.insert(at, child);
        at
    }

    /// Takes byte `c`'s slot away, the slots after it closing up.
    fn close(&mut self, c: u8) {
        if self.has(c) {
            self.children.remove(self.at(c));
            let (word, bit) = bit(c);
            self.present[word] &= !bit;
            for n in &mut self.below[word + 1..] {
                *n -= 1;
            }
        }
    }

    /// End-of-word: the byte-0 slot exists and is null.
    fn check_eow(&self) -> bool {
        matches!(self.slot(EOW), Some(None))
    }

    /// The spellings a match of `matched` bytes ends at. A spelling is never
    /// empty, so a node reached having matched nothing ends none.
    fn ends_at(&self, matched: usize) -> &[Spelling] {
        if matched == 0 || !self.check_eow() {
            return &[];
        }
        &self.spellings
    }

    fn spelling(&self, key: &str) -> Option<&Spelling> {
        self.spellings.iter().find(|s| s.key == key)
    }

    /// Any literal child other than EOW, or any regex branch.
    fn has_children(&self) -> bool {
        self.lit_children().next().is_some() || !self.regexes.is_empty()
    }

    fn lit_child_or_create(&mut self, c: u8) -> &mut RegexTrie {
        debug_assert!(c != EOW, "byte 0 is reserved for the EOW sentinel");
        let at =
            if self.has(c) { self.at(c) } else { self.open(c, Some(Box::new(RegexTrie::new()))) };
        self.children[at].as_deref_mut().expect("only the EOW slot holds no child")
    }

    /// `matchers` holds each chunk of the key being inserted, compiled.
    fn regex_child_or_create(
        &mut self,
        pattern: &str,
        matchers: &HashMap<&str, Regex>,
    ) -> &mut RegexTrie {
        if let Some(i) = self.regexes.iter().position(|e| e.pattern == pattern) {
            return &mut self.regexes[i].node;
        }
        self.regexes.push(RegexEntry {
            node: Box::new(RegexTrie::new()),
            pattern: pattern.to_string(),
            matcher: matchers[pattern].clone(),
        });
        let last = self.regexes.len() - 1;
        &mut self.regexes[last].node
    }

    fn ensure_eow(&mut self) {
        if !self.has(EOW) {
            self.open(EOW, None);
        }
    }

    fn walk_create<'a>(
        node: &'a mut RegexTrie,
        path: &[Segment],
        matchers: &HashMap<&str, Regex>,
    ) -> &'a mut RegexTrie {
        let mut current = node;
        for seg in path {
            if seg.is_lit {
                for &c in seg.str.as_bytes() {
                    current = current.lit_child_or_create(c);
                }
            } else {
                current = current.regex_child_or_create(&seg.str, matchers);
            }
        }
        current
    }

    fn locate(&self, path: &[Segment]) -> Option<&RegexTrie> {
        let mut current = self;
        for seg in path {
            if seg.is_lit {
                for &c in seg.str.as_bytes() {
                    current = current.lit_child(c)?;
                }
            } else {
                let i = current.regexes.iter().position(|e| e.pattern == seg.str)?;
                current = &current.regexes[i].node;
            }
        }
        Some(current)
    }

    /// The bindings under exactly `key` as inserted: a declaration-time question,
    /// unlike [`get`](Self::get), which asks what a text lexes as.
    pub fn bindings_for_key(&self, key: &str) -> Option<Declarations<'_>> {
        let path = regex_splitting(key).into_iter().next()?;
        let node = self.locate(&path).filter(|n| n.check_eow())?;
        node.spelling(key).map(Declarations)
    }

    /// Every live binding `scope` declares, in no set order, one of several paths once for each.
    pub fn declared_in(&self, scope: DyadPtr) -> Vec<DyadPtr> {
        let mut found = Vec::new();
        let mut nodes = vec![self];
        while let Some(node) = nodes.pop() {
            let declared = node.spellings.iter().flat_map(|spelling| spelling.in_scope(scope));
            found.extend(declared.copied().filter(|&binding| is_live(binding)));
            nodes.extend(node.children.iter().flatten().map(Box::as_ref));
            nodes.extend(node.regexes.iter().map(|branch| &*branch.node));
        }
        found
    }

    /// Appends `binding` to the ones `scope` declares, the scope its record names. The
    /// no-shadowing rule is the parser's; the trie only stores. Every chunk of the key compiles
    /// before anything is stored, so a chunk that does not leaves the trie as it was.
    pub fn insert(
        &mut self,
        key: &str,
        scope: DyadPtr,
        binding: DyadPtr,
    ) -> Result<(), RegexTrieError> {
        self.store(key, scope, binding, true)
    }

    /// As [`insert`](Self::insert), logging no change: for a binding the caller knows cuts every
    /// text as the one it shadows does.
    pub fn insert_cutting_alike(
        &mut self,
        key: &str,
        scope: DyadPtr,
        binding: DyadPtr,
    ) -> Result<(), RegexTrieError> {
        self.store(key, scope, binding, false)
    }

    fn store(
        &mut self,
        key: &str,
        scope: DyadPtr,
        binding: DyadPtr,
        logged: bool,
    ) -> Result<(), RegexTrieError> {
        debug_assert!(!key.is_empty());
        if is_pure_literal(key) {
            if logged {
                spelling_changed(key.as_bytes(), false);
            }
            self.insert_literal_fast(key, scope, binding);
            return Ok(());
        }
        let paths = regex_splitting(key);
        let mut matchers = HashMap::new();
        for seg in paths.iter().flatten().filter(|seg| !seg.is_lit) {
            if let Entry::Vacant(slot) = matchers.entry(seg.str.as_str()) {
                slot.insert(compile(&seg.str)?);
            }
        }
        if logged {
            key_changed(key, &paths);
        }
        for path in &paths {
            let leaf = Self::walk_create(self, path, &matchers);
            leaf.ensure_eow();
            leaf.push_binding(key, scope, binding);
        }
        Ok(())
    }

    fn insert_literal_fast(&mut self, s: &str, scope: DyadPtr, binding: DyadPtr) {
        let mut current = self;
        for &c in s.as_bytes() {
            current = current.lit_child_or_create(c);
        }
        current.ensure_eow();
        current.push_binding(s, scope, binding);
    }

    fn push_binding(&mut self, key: &str, scope: DyadPtr, binding: DyadPtr) {
        match self.spellings.iter_mut().find(|s| s.key == key) {
            Some(s) => s.push(scope, binding),
            None => {
                self.spellings.push(Spelling::new(key.to_string(), vec![(scope, vec![binding])]))
            }
        }
    }

    /// Longest match at the start of `string`; a literal beats a regex of
    /// equal length, so a short keyword never blocks a longer identifier. Of
    /// several spellings ending at that node, the first inserted.
    pub fn get(&self, string: &str) -> Result<MatchResult<'_>, RegexTrieError> {
        debug_assert!(!string.is_empty());
        self.longest(string.as_bytes(), 0)
            .map(|(matched, spelling)| MatchResult::of(matched, spelling))
            .ok_or(RegexTrieError::NodeNotFound)
    }

    /// The literal child first, then each regex branch in insertion order; a
    /// candidate replaces the best only when strictly longer, so the literal
    /// path and earlier-declared regexes win ties.
    fn longest<'s>(&'s self, hay: &[u8], pos: usize) -> Option<(usize, &'s Spelling)> {
        let mut best = self.ends_at(pos).first().map(|spelling| (pos, spelling));
        if let Some(&c) = hay.get(pos).filter(|&&c| c != 0) {
            if let Some(child) = self.lit_child(c) {
                if let Some(cand) = child.longest(hay, pos + 1) {
                    if best.is_none_or(|(n, _)| cand.0 > n) {
                        best = Some(cand);
                    }
                }
            }
        }
        for entry in &self.regexes {
            if let Some(len) = entry.match_len(hay, pos) {
                if let Some(cand) = entry.node.longest(hay, pos + len) {
                    if best.is_none_or(|(n, _)| cand.0 > n) {
                        best = Some(cand);
                    }
                }
            }
        }
        best
    }

    /// Every match at the start of `string`, one per spelling, for ambiguity inspection.
    pub fn get_all_matches(&self, string: &str) -> Vec<MatchResult<'_>> {
        let bytes = string.as_bytes();
        let mut out: Vec<MatchResult<'_>> = Vec::new();
        let mut stack: Vec<(&RegexTrie, usize)> = Vec::new();
        let mut next = Some((self, 0));

        // The literal child is walked next, unless a regex branch matched: then it waits on the
        // stack below the branches.
        while let Some((current, pos)) = next.take().or_else(|| stack.pop()) {
            out.extend(current.ends_at(pos).iter().map(|spelling| MatchResult::of(pos, spelling)));
            next = bytes
                .get(pos)
                .filter(|&&c| c != 0)
                .and_then(|&c| current.lit_child(c))
                .map(|child| (child, pos + 1));
            for entry in &current.regexes {
                if let Some(len) = entry.match_len(bytes, pos) {
                    stack.extend(next.take());
                    stack.push((&entry.node, pos + len));
                }
            }
        }
        out
    }

    /// Remove the live binding declared in `scope` for `regex_key` and return
    /// the identity it denoted. A dead binding in the same scope stays, its
    /// range being what reflection reads; a leaf is pruned only when its last binding goes.
    pub fn remove(&mut self, regex_key: &str, scope: DyadPtr) -> Result<DyadPtr, RegexTrieError> {
        debug_assert!(!regex_key.is_empty());
        let paths = regex_splitting(regex_key);

        // Verify every path before mutating anything.
        let mut held: Option<DyadPtr> = None;
        for path in &paths {
            let live = self
                .locate(path)
                .filter(|n| n.check_eow())
                .and_then(|n| n.spelling(regex_key))
                .and_then(|s| s.in_scope(scope).iter().copied().find(|&r| is_live(r)));
            match (live, held) {
                (Some(r), None) => held = Some(r),
                (Some(r), Some(h)) if r == h => {}
                _ => return Err(RegexTrieError::NodeNotFound),
            }
        }
        let binding = held.ok_or(RegexTrieError::NodeNotFound)?;
        key_changed(regex_key, &paths);

        for path in &paths {
            let steps = flatten(path);
            Self::prune_remove(self, &steps, 0, regex_key, scope, binding);
        }

        // SAFETY: every stored pointer is a binding dyad.
        Ok(unsafe { Binding::read(binding).dyad })
    }

    /// Returns true when `node` became empty and the caller should drop the link to it.
    fn prune_remove(
        node: &mut RegexTrie,
        steps: &[Step],
        i: usize,
        key: &str,
        scope: DyadPtr,
        binding: DyadPtr,
    ) -> bool {
        if i == steps.len() {
            if let Some(at) = node.spellings.iter().position(|s| s.key == key) {
                if node.spellings[at].remove(scope, binding) {
                    node.spellings.remove(at);
                }
            }
            if node.spellings.is_empty() {
                node.close(EOW);
            }
            return !node.has_children() && node.spellings.is_empty() && !node.check_eow();
        }

        match &steps[i] {
            Step::Lit(c) => {
                let child_empty = match node.lit_child_mut(*c) {
                    Some(child) => Self::prune_remove(child, steps, i + 1, key, scope, binding),
                    None => return false,
                };
                if child_empty {
                    node.close(*c);
                }
            }
            Step::Regex(p) => match node.regexes.iter().position(|e| &e.pattern == p) {
                Some(ri) => {
                    let child = &mut node.regexes[ri].node;
                    let child_empty = Self::prune_remove(child, steps, i + 1, key, scope, binding);
                    if child_empty {
                        node.regexes.remove(ri);
                    }
                }
                None => return false,
            },
        }

        !node.has_children() && node.spellings.is_empty() && !node.check_eow()
    }

    /// The trie as text, literal chains compressed.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.dump_rec(0, &mut out);
        out
    }

    fn literal_chain(&self) -> (String, &RegexTrie) {
        let mut label = String::new();
        let mut curr = self;
        loop {
            let mut lits = curr.lit_children();
            let (Some((c, child)), None) = (lits.next(), lits.next()) else {
                break;
            };
            if !curr.regexes.is_empty() {
                break;
            }
            label.push(c as char);
            curr = child;
        }
        (label, curr)
    }

    fn indent(n: usize, out: &mut String) {
        for _ in 0..n * 4 {
            out.push(' ');
        }
    }

    fn dump_rec(&self, indent: usize, out: &mut String) {
        let (label, target) = self.literal_chain();
        if !label.is_empty() {
            Self::indent(indent, out);
            out.push_str(&format!("{label} (lit)"));
            if target.check_eow() && !target.has_children() {
                out.push_str(" (EOW)\n");
                return;
            }
            out.push('\n');
            target.dump_rec(indent + 1, out);
            return;
        }

        if self.check_eow() {
            Self::indent(indent, out);
            out.push_str("(EOW)\n");
        }
        self.dump_branches(indent, out);
    }

    fn dump_branches(&self, indent: usize, out: &mut String) {
        let mut rx: Vec<(&str, &RegexTrie)> =
            self.regexes.iter().map(|e| (e.pattern.as_str(), &*e.node)).collect();
        rx.sort_by(|a, b| a.0.cmp(b.0));
        for (rstr, rchild) in rx {
            Self::indent(indent + 1, out);
            out.push_str(&format!("{rstr} (regex)"));
            if rchild.check_eow() && !rchild.has_children() {
                out.push_str(" (EOW)\n");
            } else {
                out.push('\n');
                rchild.dump_rec(indent + 2, out);
            }
        }

        for (c, child) in self.lit_children() {
            let (lbl, target) = child.literal_chain();
            Self::indent(indent + 1, out);
            out.push_str(&format!("{}{} (lit)", c as char, lbl));
            if target.check_eow() && !target.has_children() {
                out.push_str(" (EOW)\n");
            } else {
                out.push('\n');
                target.dump_rec(indent + 2, out);
            }
        }
    }
}

enum Step {
    Lit(u8),
    Regex(String),
}

fn is_live(binding: DyadPtr) -> bool {
    // SAFETY: every pointer the trie stores is a binding dyad from the store.
    !unsafe { Binding::read(binding) }.is_dead()
}

fn flatten(path: &[Segment]) -> Vec<Step> {
    let mut v = Vec::new();
    for seg in path {
        if seg.is_lit {
            for &c in seg.str.as_bytes() {
                v.push(Step::Lit(c));
            }
        } else {
            v.push(Step::Regex(seg.str.clone()));
        }
    }
    v
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)] // a test reads the nodes it built a line above
mod tests {
    use super::*;
    /// A leaked block whose address is its id; serves as identity and as scope.
    fn dummy(tag: usize) -> DyadPtr {
        Box::into_raw(Box::new([std::ptr::null_mut::<u8>(), tag as *mut u8])) as DyadPtr
    }

    /// A leaked binding node in `scope` for `identity`: a null type word, then the record.
    #[repr(C)]
    struct Leaked(DyadPtr, Binding);

    fn rec(identity: DyadPtr, scope: DyadPtr) -> DyadPtr {
        let rec = Binding::new(identity, scope, std::ptr::null_mut());
        Box::into_raw(Box::new(Leaked(std::ptr::null_mut(), rec))) as DyadPtr
    }

    fn f(binding: DyadPtr) -> Binding {
        // SAFETY: only `rec`-built dyads are inserted in these tests.
        unsafe { Binding::read(binding) }
    }

    /// `binding` inserted under `key` in the scope its record names.
    fn insert(t: &mut RegexTrie, key: &str, binding: DyadPtr) {
        t.insert(key, f(binding).scope, binding).unwrap();
    }

    #[test]
    fn literal_longest_match() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (colon, colon_eq, eq, plus) = (dummy(1), dummy(2), dummy(3), dummy(4));
        insert(&mut t, ":", rec(colon, root));
        insert(&mut t, ":=", rec(colon_eq, root));
        insert(&mut t, "=", rec(eq, root));
        insert(&mut t, r"\+", rec(plus, root));

        let m = t.get(":=").unwrap();
        assert_eq!(m.matched, 2);
        assert_eq!(m.regex_key, ":=");
        assert_eq!(f(m.bindings.all()[0]).dyad, colon_eq);

        let m = t.get(":x").unwrap();
        assert_eq!(m.matched, 1);
        assert_eq!(f(m.bindings.all()[0]).dyad, colon);

        assert_eq!(f(t.get("=").unwrap().bindings.all()[0]).dyad, eq);
    }

    #[test]
    fn regex_branch_matches() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let num = dummy(1);
        insert(&mut t, "[0-9]+", rec(num, root));
        let m = t.get("123abc").unwrap();
        assert_eq!(m.matched, 3);
        assert_eq!(f(m.bindings.all()[0]).dyad, num);
    }

    #[test]
    fn literal_beats_regex_at_same_node() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (kw, ident) = (dummy(1), dummy(2));
        insert(&mut t, "if", rec(kw, root));
        insert(&mut t, "[a-z]+", rec(ident, root));

        assert_eq!(f(t.get("if").unwrap().bindings.all()[0]).dyad, kw);
        assert_eq!(f(t.get("foo").unwrap().bindings.all()[0]).dyad, ident);
    }

    #[test]
    fn unknown_input_is_not_found() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        insert(&mut t, "foo", rec(dummy(1), root));
        assert!(matches!(t.get("bar"), Err(RegexTrieError::NodeNotFound)));
    }

    #[test]
    fn same_spelling_two_scopes_are_both_stored() {
        let (outer, inner) = (dummy(100), dummy(101));
        let mut t = RegexTrie::new();
        let (id_outer, id_inner) = (dummy(1), dummy(2));
        insert(&mut t, "x", rec(id_outer, outer));
        insert(&mut t, "x", rec(id_inner, inner));

        let m = t.get("x").unwrap();
        assert_eq!(m.bindings.all().len(), 2);
        let ids: Vec<_> = m.bindings.all().into_iter().map(|c| f(c).dyad).collect();
        assert!(ids.contains(&id_outer) && ids.contains(&id_inner));
    }

    #[test]
    fn insert_then_use_in_same_pass() {
        // Declarations extend the lexer mid-parse.
        let root = dummy(100);
        let mut t = RegexTrie::new();
        insert(&mut t, "=", rec(dummy(1), root));
        assert!(t.get("widget").is_err());
        let widget = dummy(42);
        insert(&mut t, "widget", rec(widget, root));
        let m = t.get("widget = 1").unwrap();
        assert_eq!(m.matched, 6);
        assert_eq!(f(m.bindings.all()[0]).dyad, widget);
    }

    #[test]
    fn alternation_shares_one_context() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let d = dummy(7);
        insert(&mut t, "ab|cd", rec(d, root));
        assert_eq!(t.get("ab").unwrap().matched, 2);
        assert_eq!(f(t.get("ab").unwrap().bindings.all()[0]).dyad, d);
        assert_eq!(f(t.get("cd").unwrap().bindings.all()[0]).dyad, d);

        assert_eq!(t.remove("ab|cd", root).unwrap(), d);
        assert!(t.get("ab").is_err());
        assert!(t.get("cd").is_err());
    }

    #[test]
    fn remove_one_scope_keeps_the_other() {
        let (outer, inner) = (dummy(100), dummy(101));
        let mut t = RegexTrie::new();
        let (id_outer, id_inner) = (dummy(1), dummy(2));
        insert(&mut t, "x", rec(id_outer, outer));
        insert(&mut t, "x", rec(id_inner, inner));

        assert_eq!(t.remove("x", inner).unwrap(), id_inner);
        let m = t.get("x").unwrap();
        assert_eq!(m.bindings.all().len(), 1);
        assert_eq!(f(m.bindings.all()[0]).dyad, id_outer);
    }

    #[test]
    fn alternation_paths_share_one_binding_dyad() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (d, ender) = (dummy(7), dummy(8));
        insert(&mut t, "ab|cd", rec(d, root));
        let via_ab = t.get("ab").unwrap().bindings.all()[0];
        let via_cd = t.get("cd").unwrap().bindings.all()[0];
        assert_eq!(via_ab, via_cd, "one binding dyad, two paths");
        unsafe { Binding::set_end(via_ab, ender) };
        assert_eq!(f(t.get("cd").unwrap().bindings.all()[0]).end, ender);
    }

    #[test]
    fn remove_takes_only_the_live_context() {
        // A name ended and redeclared in one scope has a dead and a live binding there.
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (old, new, ender) = (dummy(1), dummy(2), dummy(9));
        let old_rec = rec(old, root);
        insert(&mut t, "x", old_rec);
        unsafe { Binding::set_end(old_rec, ender) };
        insert(&mut t, "x", rec(new, root));
        assert_eq!(t.get("x").unwrap().bindings.all().len(), 2);

        assert_eq!(t.remove("x", root).unwrap(), new);
        let m = t.get("x").unwrap();
        assert_eq!(m.bindings.all().len(), 1);
        assert_eq!(f(m.bindings.all()[0]).dyad, old);
        assert!(f(m.bindings.all()[0]).is_dead());
        assert_eq!(t.remove("x", root), Err(RegexTrieError::NodeNotFound));
    }

    #[test]
    fn remove_literal_then_gone() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (foo, foobar) = (dummy(1), dummy(2));
        insert(&mut t, "foo", rec(foo, root));
        insert(&mut t, "foobar", rec(foobar, root));
        assert_eq!(t.remove("foo", root).unwrap(), foo);
        assert!(t.get("foo").is_err());
        assert_eq!(f(t.get("foobar").unwrap().bindings.all()[0]).dyad, foobar);
    }

    #[test]
    fn remove_missing_is_error() {
        let root = dummy(100);
        let other = dummy(101);
        let mut t = RegexTrie::new();
        insert(&mut t, "foo", rec(dummy(1), root));
        assert_eq!(t.remove("bar", root), Err(RegexTrieError::NodeNotFound));
        assert_eq!(t.remove("foo", other), Err(RegexTrieError::NodeNotFound));
    }

    #[test]
    fn get_all_matches_finds_every_path() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (lit_a, ident) = (dummy(1), dummy(2));
        insert(&mut t, "a", rec(lit_a, root));
        insert(&mut t, "[a-z]+", rec(ident, root));

        let mut ms = t.get_all_matches("abc");
        ms.sort_by_key(|m| m.matched);
        assert_eq!(ms.len(), 2);
        assert_eq!(ms[0].matched, 1);
        assert_eq!(f(ms[0].bindings.all()[0]).dyad, lit_a);
        assert_eq!(ms[1].matched, 3);
        assert_eq!(f(ms[1].bindings.all()[0]).dyad, ident);
    }

    /// At each node, the regex branches matched last are walked first, and the literal child
    /// after them all.
    #[test]
    fn get_all_matches_walks_the_branches_before_the_literal_child() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (a, ab, a_rx, ident) = (dummy(1), dummy(2), dummy(3), dummy(4));
        insert(&mut t, "a", rec(a, root));
        insert(&mut t, "ab", rec(ab, root));
        insert(&mut t, "a[b-z]", rec(a_rx, root));
        insert(&mut t, "[a-z]+", rec(ident, root));

        let found: Vec<_> = t
            .get_all_matches("abc")
            .iter()
            .map(|m| (m.matched, f(m.bindings.all()[0]).dyad))
            .collect();
        assert_eq!(found, [(3, ident), (1, a), (2, a_rx), (2, ab)]);
    }

    #[test]
    fn longest_match_regex_beats_shorter_literal() {
        // "iffy" is the identifier, not the keyword "if" plus a stray "fy".
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (kw, ident) = (dummy(1), dummy(2));
        insert(&mut t, "if", rec(kw, root));
        insert(&mut t, "[a-z]+", rec(ident, root));

        let m = t.get("if").unwrap();
        assert_eq!(m.matched, 2);
        assert_eq!(f(m.bindings.all()[0]).dyad, kw);
        let m = t.get("iffy").unwrap();
        assert_eq!(m.matched, 4);
        assert_eq!(f(m.bindings.all()[0]).dyad, ident);
    }

    #[test]
    fn longest_match_across_sibling_regexes() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (short, long) = (dummy(1), dummy(2));
        insert(&mut t, "[a-z]", rec(short, root));
        insert(&mut t, "[a-z]+", rec(long, root));
        let m = t.get("abc").unwrap();
        assert_eq!(m.matched, 3);
        assert_eq!(f(m.bindings.all()[0]).dyad, long);
    }

    #[test]
    fn a_greedy_class_before_a_literal_gives_the_literal_back() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (ing, tens) = (dummy(1), dummy(2));
        insert(&mut t, "[a-z]+ing", rec(ing, root));
        insert(&mut t, "[0-9]+0", rec(tens, root));

        let m = t.get("running").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (7, ing));
        let m = t.get("ring").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (4, ing));
        assert!(matches!(t.get("ing"), Err(RegexTrieError::NodeNotFound)));
        let m = t.get("100").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, tens));

        assert_eq!(t.bindings_for_key("[a-z]+ing").map(|d| d.all().len()), Some(1));
        assert_eq!(t.remove("[a-z]+ing", root).unwrap(), ing);
        assert!(t.get("running").is_err());
    }

    #[test]
    fn a_literal_the_class_cannot_eat_stays_on_the_byte_path() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (a_b, xy, alnum) = (dummy(1), dummy(2), dummy(3));
        insert(&mut t, "a[0-9]+b", rec(a_b, root));
        insert(&mut t, "x+y", rec(xy, root));
        insert(&mut t, "[a-z]+[0-9]", rec(alnum, root));

        let m = t.get("a12b").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (4, a_b));
        let m = t.get("xxy").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, xy));
        let m = t.get("ab1").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, alnum));
        let m = t.get("a12c").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, alnum));
    }

    #[test]
    fn a_chunk_whose_preferred_match_is_short_gives_the_literal_back() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (abc, kx) = (dummy(1), dummy(2));
        insert(&mut t, "a*(ab)?c", rec(abc, root));
        insert(&mut t, "[0-9]+(?:[0-9]k)?x", rec(kx, root));

        let m = t.get("aabc").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (4, abc));
        let m = t.get("ac").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, abc));
        let m = t.get("12kx").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (4, kx));
        let m = t.get("12x").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, kx));
        assert!(matches!(t.get("1kx"), Err(RegexTrieError::NodeNotFound)));
    }

    #[test]
    fn a_chunk_reads_the_char_before_it() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (bound, inside, wide, dash) = (dummy(1), dummy(2), dummy(3), dummy(4));
        insert(&mut t, "q\\b[0-9]+", rec(bound, root));
        insert(&mut t, "r\\B[0-9]+", rec(inside, root));
        insert(&mut t, "ü\\B[0-9]+", rec(wide, root));
        insert(&mut t, "s-\\b[0-9]+", rec(dash, root));

        assert!(matches!(t.get("q1"), Err(RegexTrieError::NodeNotFound)));
        let m = t.get("r1").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, inside));
        let m = t.get("ü1").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, wide));
        let m = t.get("s-1").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, dash));
    }

    #[test]
    fn a_zero_width_chunk_lets_the_walk_go_on() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (start, word, end, never) = (dummy(1), dummy(2), dummy(3), dummy(4));
        insert(&mut t, "^ab", rec(start, root));
        insert(&mut t, "\\bfoo", rec(word, root));
        insert(&mut t, "bar\\b", rec(end, root));
        insert(&mut t, "c\\bd", rec(never, root));

        let m = t.get("ab").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, start));
        let m = t.get("foo").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, word));
        let m = t.get("bar").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, end));
        let m = t.get("bar+").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, end));
        assert!(matches!(t.get("barn"), Err(RegexTrieError::NodeNotFound)));
        assert!(matches!(t.get("cd"), Err(RegexTrieError::NodeNotFound)));
    }

    #[test]
    fn a_chunk_may_match_empty_where_the_pattern_does() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (digits_x, tail) = (dummy(1), dummy(2));
        insert(&mut t, "(?:[0-9]*)x", rec(digits_x, root));
        insert(&mut t, "cd(?:y*)", rec(tail, root));

        let m = t.get("x").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (1, digits_x));
        let m = t.get("12x").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (3, digits_x));
        let m = t.get("cd").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, tail));
        let m = t.get("cdyy").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (4, tail));
    }

    #[test]
    fn a_match_of_nothing_is_no_match() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let digits = dummy(1);
        insert(&mut t, "[0-9]*", rec(digits, root));

        let m = t.get("12").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, digits));
        assert!(matches!(t.get("x"), Err(RegexTrieError::NodeNotFound)));
        assert!(t.get_all_matches("x").is_empty());
        let ends: Vec<usize> = t.get_all_matches("12").iter().map(|m| m.matched).collect();
        assert_eq!(ends, [2]);

        assert_eq!(t.remove("[0-9]*", root).unwrap(), digits);
        assert!(t.get("12").is_err());
    }

    #[test]
    fn a_bad_pattern_is_refused_at_insert_and_stores_nothing() {
        // Lookaround is unsupported by the `regex` crate.
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let bad = rec(dummy(1), root);
        assert!(matches!(t.insert("ab(?=foo)", root, bad), Err(RegexTrieError::BadPattern(_))));
        assert!(t.bindings_for_key("ab(?=foo)").is_none());
        assert!(!t.has_children());
        assert!(matches!(t.get("abfoo"), Err(RegexTrieError::NodeNotFound)));
        // The whole parses, so `x` is a path of its own, while `\w{5000}` passes the engine's size
        // limit: neither path is stored.
        let big = r"x|\w{5000}";
        assert!(matches!(t.insert(big, root, bad), Err(RegexTrieError::BadPattern(_))));
        assert!(!t.has_children());
        assert!(matches!(t.get("x"), Err(RegexTrieError::NodeNotFound)));
    }

    #[test]
    fn records_for_key_answers_by_the_key_as_inserted() {
        let (root, inner) = (dummy(100), dummy(101));
        let mut t = RegexTrie::new();
        let (one, two, three) = (rec(dummy(1), root), rec(dummy(2), root), rec(dummy(3), inner));
        insert(&mut t, "ab", one);
        insert(&mut t, "a[0-9]", two);
        insert(&mut t, "a[0-9]", three);
        let all = |key: &str| t.bindings_for_key(key).map(Declarations::all);
        assert_eq!(all("ab"), Some(vec![one]));
        assert_eq!(all("a[0-9]"), Some(vec![two, three]));
        assert_eq!(all("a"), None);
        assert_eq!(all("a[0-9]x"), None);
        assert_eq!(all("[0-9]"), None);
        let declared = t.bindings_for_key("a[0-9]").unwrap();
        assert_eq!((declared.in_scope(root), declared.in_scope(inner)), (&[two][..], &[three][..]));
        assert!(declared.in_scope(dummy(102)).is_empty());
    }

    /// A spelling many scopes declare finds each scope's bindings by the scope, and keeps doing
    /// so as scopes leave it.
    #[test]
    fn a_spelling_finds_the_bindings_of_one_scope_among_many() {
        let scopes: Vec<DyadPtr> = (0..3 * SCAN).map(|i| dummy(100 + i)).collect();
        let mut t = RegexTrie::new();
        let recs: Vec<DyadPtr> = scopes.iter().map(|&s| rec(dummy(1), s)).collect();
        for &r in &recs {
            insert(&mut t, "x", r);
        }
        for (i, &s) in scopes.iter().enumerate().step_by(2) {
            assert_eq!(t.remove("x", s).unwrap(), f(recs[i]).dyad);
        }
        let declared = t.bindings_for_key("x").unwrap();
        for (i, &s) in scopes.iter().enumerate() {
            let kept: &[DyadPtr] = if i % 2 == 0 { &[] } else { &recs[i..=i] };
            assert_eq!(declared.in_scope(s), kept, "scope {i}");
        }
    }

    /// Addresses a fixed step apart, as an arena hands them out, spread over a table of twice as
    /// many buckets, which its low bits pick; an even spread fills about 3,200 of them.
    #[test]
    fn addresses_at_any_step_hash_apart() {
        for step in [8, 16, 48, 64, 4096] {
            let buckets: std::collections::HashSet<u64> = (0..4096)
                .map(|i| {
                    let mut hasher = WordHasher::default();
                    let scope: DyadPtr =
                        std::ptr::without_provenance_mut(0x7f3a_1c00_0010 + i * step);
                    std::hash::Hash::hash(&scope, &mut hasher);
                    std::hash::Hasher::finish(&hasher) % 8192
                })
                .collect();
            assert!(buckets.len() > 2800, "step {step} fills {} buckets", buckets.len());
        }
    }

    #[test]
    fn spellings_ending_at_one_node_are_each_found_by_their_own_key() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (xab, aby) = (dummy(1), dummy(2));
        let (xab_rec, aby_rec) = (rec(xab, root), rec(aby, root));
        insert(&mut t, "x|ab", xab_rec);
        insert(&mut t, "ab|y", aby_rec);

        let mut keys: Vec<&str> = t.get_all_matches("ab").iter().map(|m| m.regex_key).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["ab|y", "x|ab"]);
        assert_eq!(t.bindings_for_key("x|ab").map(Declarations::all), Some(vec![xab_rec]));
        assert_eq!(t.bindings_for_key("ab|y").map(Declarations::all), Some(vec![aby_rec]));

        assert_eq!(t.remove("ab|y", root).unwrap(), aby);
        assert!(t.get("y").is_err());
        assert!(t.bindings_for_key("ab|y").is_none());
        let m = t.get("ab").unwrap();
        assert_eq!((m.regex_key, f(m.bindings.all()[0]).dyad), ("x|ab", xab));
        assert_eq!(t.remove("x|ab", root).unwrap(), xab);
        assert!(t.get("ab").is_err());
    }

    #[test]
    fn a_whole_optional_pattern_is_removed_by_its_own_key() {
        let root = dummy(100);
        let mut t = RegexTrie::new();
        let (a, b) = (dummy(1), dummy(2));
        insert(&mut t, "a*", rec(a, root));
        insert(&mut t, "b*", rec(b, root));

        assert_eq!(t.remove("b*", root).unwrap(), b);
        assert!(t.get("bb").is_err());
        let m = t.get("aa").unwrap();
        assert_eq!((m.matched, f(m.bindings.all()[0]).dyad), (2, a));
    }

    /// The bytes on either side of each word's edge of `present`, and the EOW byte.
    const EDGES: [u8; 9] = [0, 1, 63, 64, 127, 128, 191, 192, 255];

    /// Every byte of `node` finds the child made for it, at the place of its rank among the
    /// bytes it has, and every other byte finds none.
    fn finds_each_child(node: &RegexTrie, made: &[(u8, *const RegexTrie)]) {
        let held: Vec<u8> = made.iter().map(|&(c, _)| c).collect();
        for (rank, &(c, child)) in made.iter().enumerate() {
            assert_eq!(node.place(c), rank, "byte {c}");
            let found = node.lit_child(c).map(|n| n as *const RegexTrie);
            assert_eq!(found, (c != EOW).then_some(child), "byte {c}");
        }
        for c in (0..=u8::MAX).filter(|c| !held.contains(c)) {
            assert!(node.lit_child(c).is_none(), "byte {c}");
        }
        assert_eq!(node.check_eow(), held.contains(&EOW));
        let lits: Vec<u8> = node.lit_children().map(|(c, _)| c).collect();
        assert_eq!(lits, held.iter().copied().filter(|&c| c != EOW).collect::<Vec<_>>());
        assert_eq!(node.bytes().collect::<Vec<_>>(), held);
    }

    /// A node's children stand in byte order behind its bitmap, whatever order they come in, and
    /// a byte's place is the count of set bits below it, across each word's edge, after each
    /// child is added and after each is taken away.
    #[test]
    fn a_node_finds_each_child_by_the_bits_below_its_byte() {
        let mut node = RegexTrie::new();
        let mut made: Vec<(u8, *const RegexTrie)> = Vec::new();
        for c in [128, 0, 192, 255, 1, 64, 191, 127, 63] {
            let child: *const RegexTrie = match c {
                EOW => {
                    node.ensure_eow();
                    std::ptr::null()
                }
                _ => node.lit_child_or_create(c),
            };
            made.insert(made.partition_point(|&(m, _)| m < c), (c, child));
            assert_eq!(node.children.len(), made.len());
            finds_each_child(&node, &made);
        }
        assert_eq!(made.iter().map(|&(c, _)| c).collect::<Vec<_>>(), EDGES);
        assert!(
            std::ptr::eq(node.lit_child_or_create(64), made[3].1),
            "a made byte makes none anew"
        );
        assert_eq!(node.children.len(), EDGES.len());

        for c in [64, 0, 192, 255, 1, 127, 191, 63, 128] {
            node.close(c);
            made.retain(|&(m, _)| m != c);
            assert_eq!(node.children.len(), made.len());
            finds_each_child(&node, &made);
        }
        assert_eq!((node.present, node.below), ([0; 4], [0; 4]));
        assert!(!node.has_children() && !node.check_eow());
    }
}
