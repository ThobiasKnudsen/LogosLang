// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Lexing: one token at a time from the source or a held body's feed, and the token
//! cursor the constructors read with.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::*;
use crate::binding::{Denoted, Frame, Storage};
use crate::identities::dyad_place::{self, GivenBy};
use crate::regex_trie::Change;
use crate::report::{line_col_from, Mark, Origin};
use crate::run::{RunError, Runtime};

/// The `{…}` scopes a token opened, each the byte range of an interior.
pub type Opened = Vec<Range<usize>>;

/// What a token that reads its own extent read: its byte length, its spelling first, and
/// the scopes it opened, both from the token's start.
pub struct Extent {
    pub len: usize,
    pub scopes: Opened,
}

pub type ExtentFn = fn(&str) -> Result<Extent, ResolveError>;

#[cfg(test)]
thread_local! {
    /// How many tokens [`Parser::skip_bracket`] lexed on this thread, walking or lexing again.
    pub(crate) static PAIRING_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many entries of [`Pairs::index`] reading changed spellings visited on this thread,
    /// looking a lead up or keying the entries again.
    pub(crate) static CUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn visited(entries: usize) {
    CUT_VISITS.with(|n| n.set(n.get() + entries));
}

/// How much of the text at a start [`Pairs`] orders its starts by until a longer lead is read.
const WIDTH: usize = 16;

/// An entry of [`Pairs::index`]: the text from where a spelling is looked up, as much of it as
/// the index's width, that place, and the cut and start of the token it is looked up for.
type Lead<'a> = (&'a [u8], usize, usize, usize);

/// Each bracket of a text walked to its closer, with the start of every token its walk lexed, so
/// a changed spelling lexes again only the starts it may cut otherwise (›Reading a program takes
/// time in step with its size; no walk runs once per path‹ [[R170]]). Each is kept under its cut:
/// the length of the source read, which a quote's `{…}` cuts short.
pub(crate) struct Pairs<'a> {
    /// The whole text, every source read of which is a prefix.
    text: &'a [u8],
    /// The [`crate::regex_trie::cut_changes`] read so far.
    read: u64,
    /// How many times everything kept was dropped.
    dropped: u64,
    /// By cut, where the interior starts, and opener.
    kept: HashMap<(usize, usize, DyadPtr), Pair>,
    /// By cut and start.
    starts: BTreeMap<(usize, usize), Start>,
    /// Every start of `starts` but those of `unindexed` and `moved`, keyed at `width`.
    index: BTreeSet<Lead<'a>>,
    /// More than the longest lead read, so a key holds a lead and the byte after it.
    width: usize,
    /// The starts kept since the last change was read, indexed once one is.
    unindexed: Vec<(usize, usize)>,
    /// The starts a change read may cut otherwise, lexed again before a pair over them is given.
    moved: BTreeSet<(usize, usize)>,
}

#[derive(Clone, Copy)]
struct Pair {
    closer: usize,
    end: usize,
}

/// A token a walk lexed: its length, and its identity when it opens or closes a bracket.
#[derive(Clone, Copy, PartialEq)]
struct Start {
    len: usize,
    bracket: Option<DyadPtr>,
}

impl<'a> Pairs<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Pairs {
            text: text.as_bytes(),
            read: crate::regex_trie::cut_changes().unwrap_or(0),
            dropped: 0,
            kept: HashMap::new(),
            starts: BTreeMap::new(),
            index: BTreeSet::new(),
            width: WIDTH,
            unindexed: Vec::new(),
            moved: BTreeSet::new(),
        }
    }

    fn drop_all(&mut self) {
        self.kept.clear();
        self.starts.clear();
        self.index.clear();
        self.unindexed.clear();
        self.moved.clear();
        self.dropped += 1;
    }

    /// Keeps the start `at` as lexed now, so no change read before moves it.
    fn add(&mut self, cut: usize, at: usize, start: Start) {
        self.starts.insert((cut, at), start);
        self.unindexed.push((cut, at));
        self.moved.remove(&(cut, at));
    }

    fn remove(&mut self, cut: usize, at: usize) -> Option<Start> {
        let start = self.starts.remove(&(cut, at))?;
        self.unindex(cut, at);
        self.moved.remove(&(cut, at));
        Some(start)
    }

    fn unindex(&mut self, cut: usize, at: usize) {
        for lead in leads(self.text, cut, at, self.width) {
            self.index.remove(&lead);
        }
    }

    /// Marks each start a change since the last read may cut otherwise; `false` when no answer
    /// stands.
    fn read_changes(&mut self) -> bool {
        let Some(now) = crate::regex_trie::cut_changes() else {
            return false;
        };
        if now == self.read {
            return true;
        }
        for (cut, at) in std::mem::take(&mut self.unindexed) {
            if self.starts.contains_key(&(cut, at)) {
                self.index.extend(leads(self.text, cut, at, self.width));
            }
        }
        let mut anywhere = false;
        let held = crate::regex_trie::changes_since(self.read, |change| {
            if change.lead.is_empty() {
                anywhere = true;
            } else if !anywhere {
                self.mark(change);
            }
        });
        self.read = now;
        if !held || anywhere {
            self.drop_all();
        }
        true
    }

    /// Moves each start `change` may cut otherwise out of the index into `moved`, so a later
    /// change visits it again only once it is lexed again.
    fn mark(&mut self, change: &Change) {
        let need = change.lead.len() + 1;
        if need > self.width {
            self.width = need.next_power_of_two();
            let old = std::mem::take(&mut self.index);
            #[cfg(test)]
            visited(old.len());
            for (_, from, cut, at) in old {
                if from == at {
                    self.index.extend(leads(self.text, cut, at, self.width));
                }
            }
        }
        for (cut, at) in cut_by(&self.index, change) {
            self.unindex(cut, at);
            self.moved.insert((cut, at));
        }
    }
}

/// The [`Pairs`] of a line held for the run, kept with the line from one run to the next, so a
/// run starts from the pairs the last one walked and reads only the changes since.
pub(crate) struct KeptPairs(Pairs<'static>);

impl KeptPairs {
    /// `pairs`, kept when they were walked over `text`, the whole of it, and no cut changed since
    /// `began`, the stamp the run began under: a spelling declared in a scope the run opened leaves
    /// with it unlogged, so the next run would read starts lexed while it stood.
    ///
    /// # Safety
    /// `text` must live as long as the result.
    pub(crate) unsafe fn keep(
        pairs: Pairs<'_>,
        text: &str,
        began: Option<u64>,
    ) -> Option<KeptPairs> {
        if !std::ptr::eq(pairs.text, text.as_bytes())
            || began.is_none()
            || began != crate::regex_trie::cut_changes()
        {
            return None;
        }
        // SAFETY: `pairs` borrows only `text`, which the caller keeps alive as long as the result.
        Some(KeptPairs(unsafe { std::mem::transmute::<Pairs<'_>, Pairs<'static>>(pairs) }))
    }

    /// The pairs `kept` holds when they were walked over `text` and no more changes came since
    /// their last read than they hold starts, else none walked yet: a run reads no more changes than
    /// it has starts to mark, so it costs at most a constant times walking the line afresh.
    pub(crate) fn pairs_for(kept: Option<KeptPairs>, text: &str) -> Pairs<'_> {
        match kept {
            Some(KeptPairs(pairs))
                if std::ptr::eq(pairs.text, text.as_bytes())
                    && crate::regex_trie::cut_changes()
                        .is_some_and(|now| now - pairs.read <= pairs.starts.len() as u64) =>
            {
                pairs
            }
            _ => Pairs::new(text),
        }
    }
}

/// The index's entries for the start `at` of `text`, keyed by `width` bytes: a spelling is looked
/// up there, and past a dot that leads it, which the lookup may read past.
fn leads(text: &[u8], cut: usize, at: usize, width: usize) -> impl Iterator<Item = Lead<'_>> {
    let dotted = text.get(at) == Some(&b'.');
    [Some(at), dotted.then_some(at + 1)].into_iter().flatten().map(move |from| {
        let from = from.min(text.len());
        (&text[from..(from + width).min(text.len())], from, cut, at)
    })
}

/// The starts of `index`, keyed by more than `change`'s lead, where it may cut the text otherwise:
/// its lead begins the text the lookup reads there, and a match of the lead alone ends between no
/// two word characters. Each run of keys whose next byte goes on with such a word is stepped over.
fn cut_by(index: &BTreeSet<Lead>, change: &Change) -> Vec<(usize, usize)> {
    use crate::regex_trie::{cuts_word, is_word_byte};
    let lead = &*change.lead;
    let mut from = lead.to_vec();
    let mut cut = Vec::new();
    loop {
        let mut run = None;
        for &(key, _, c, at) in index.range((&*from, 0, 0, 0)..) {
            #[cfg(test)]
            visited(1);
            if !key.starts_with(lead) {
                break;
            }
            if change.whole && cuts_word(key, lead.len()) {
                run = Some(key[lead.len()]);
                break;
            }
            cut.push((c, at));
        }
        let Some(mut past) = run else {
            return cut;
        };
        while is_word_byte(past) {
            past += 1;
        }
        from.truncate(lead.len());
        from.push(past);
    }
}

/// The one door every lexer takes to the token at the start of `text`: the selection
/// rule's winner, its extent the trie's match unless its record says it reads its own
/// (DESIGN ›Unknown spellings are two pattern identities‹), with the scopes such a token
/// opened. With `fresh` the fresh-spelling patterns compete too, and `left` is what stands
/// left of `text`; `judged` as [`ScopeStack::resolve_after`] takes it.
pub(crate) fn token(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    text: &str,
    fresh: bool,
    left: Left,
    judged: bool,
) -> Result<(Resolved, Opened), ResolveError> {
    let mut r = scopes.resolve_after(trie, text, fresh, left, judged)?;
    // SAFETY: a resolved identity is null or a dyad from the store.
    let Some(read) = (unsafe { crate::identities::meta::extent_reader(r.identity) }) else {
        return Ok((r, Vec::new()));
    };
    let extent = read(text)?;
    r.matched = extent.len;
    Ok((r, extent.scopes))
}

/// The lex step the driver and `lex «…»` share: a fresh spelling lexes to a node of type
/// `unknown_name` holding it, built into `store`, the pattern's construction done at the
/// lex. The cell comes with the `{…}` scopes it opened, as ranges of `text`. `None` at the
/// end of the text; `text` must outlive the cell. `before` is the cells lexed left of it on
/// its tape, nearest first; `judged` as [`token`] takes it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lex_token<'c>(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    text: &str,
    pos: usize,
    before: impl IntoIterator<Item = &'c Cell>,
    judged: bool,
) -> Result<Option<(Cell, Opened)>, ResolveError> {
    let Some(start) = word_start(text, pos) else { return Ok(None) };
    let left = left_of(types, text, start, before, false);
    let read = token(scopes, trie, &text[start..], true, left, judged)?;
    Ok(Some(cell_of(store, types, text, start, read)))
}

/// Where the first word at or after the byte `pos` of `text` starts.
fn word_start(text: &str, pos: usize) -> Option<usize> {
    let rest = text.as_bytes().get(pos..)?;
    rest.iter().position(|b| !b.is_ascii_whitespace()).map(|skipped| pos + skipped)
}

/// What stands left of the token at `start` of `text`: `before` as [`lex_token`] takes it,
/// `beyond` as [`value_ends`] does.
fn left_of<'c>(
    types: &Core,
    text: &str,
    start: usize,
    before: impl IntoIterator<Item = &'c Cell>,
    beyond: bool,
) -> Left {
    let bytes = text.as_bytes();
    let mut before = before.into_iter().peekable();
    let after_dot = before.peek().is_some_and(|c| c.reads_member(types));
    if after_dot {
        Left::Member
    } else if bytes[start] == b'.' {
        let glued = start > 0 && !bytes[start - 1].is_ascii_whitespace();
        if glued && before.peek().is_some_and(|c| reads_member_of(types, c)) {
            Left::Value
        } else {
            Left::Nothing
        }
    } else if !value_ends(types, before, beyond) {
        Left::Nothing
    } else if start > 0 && bytes[start - 1].is_ascii_whitespace() {
        Left::SpacedValue
    } else {
        Left::Value
    }
}

/// The cell of what [`token`] read at `start` of `text`, with the `{…}` scopes it opened, as
/// [`lex_token`] gives them.
fn cell_of(
    store: &mut Store,
    types: &Core,
    text: &str,
    start: usize,
    (r, opened): (Resolved, Opened),
) -> (Cell, Opened) {
    let dyad = if r.fresh {
        crate::identities::fresh::node(store, types, &text[start..start + r.matched])
    } else {
        r.binding
    };
    // SAFETY: `text` outlives the cell (the caller's contract); `dyad` is the index's
    // binding or the node just built.
    let cell = unsafe { Cell::lexed(dyad, text, start, r.matched) };
    (cell, opened.into_iter().map(|s| start + s.start..start + s.end).collect())
}

/// Whether a value ends where `before` ends, the cells left of a token, nearest first: a built
/// cell, a held bracket, a closer, a literal, `?`, a name, a function or a type that takes a value
/// does; an opener, `,`, an operator, a prefix word or a type whose `parse` is written in Logos
/// does not, and a tight read leaves what stands left of it (`x@`), which `beyond` answers left
/// of the last cell. What tells apart the two identities `-` spells (›`-` negates where a space
/// stands before it and none after, or no value stands to its left; any other `-` subtracts‹
/// [[R157]]).
fn value_ends<'c>(types: &Core, before: impl IntoIterator<Item = &'c Cell>, beyond: bool) -> bool {
    use crate::identities::meta;
    for cell in before {
        let id = cell.identity(types);
        let closer = types.brackets().into_iter().any(|(_, close)| close == id);
        if cell.constructed || cell.held.is_some() || id == types.unknown || closer {
            return true;
        }
        // SAFETY: a lexed cell's identity is a dyad from the store; `kind_of` turns away one
        // that carries no record, and a record holds its rank and its constructor.
        let (kind, rank, parse) = unsafe {
            match (!id.is_null()).then(|| meta::kind_of(id)).flatten() {
                Some(kind) => (kind, meta::parse_rank_of(id), meta::written_parse_of(id)),
                None => return true,
            }
        };
        if rank == meta::prec::TIGHT {
            continue;
        }
        return match kind {
            meta::TUPLE_TAG | meta::LIST_TAG | meta::TOKEN_TAG => rank == meta::prec::LITERAL,
            meta::RECORD_TAG => parse.is_null(),
            _ => true,
        };
    }
    beyond
}

/// One text of the list of all texts (›A scope reads its code through a view of a text whose bytes
/// are never overwritten; changed code is a new text the view is pointed at, and the old view stays
/// its origin‹ [[R412]]), which [`lex_next`] reads a word at a time.
pub(crate) struct ListedText {
    text: *const str,
    /// What the words read that end at each byte leave the word after it, each answer once:
    /// stand-in for #1101.
    ended: HashMap<usize, Vec<Ended>>,
    /// The error of each word that cannot be read, by the word's start and the scope it was looked
    /// up in, which a word read again gives again. Nothing frees one, since a program holds the
    /// word through a pointer that owns nothing, as long as it runs (›An owning pointer is
    /// `own @T`‹ [[R68]]).
    unread: BTreeMap<(usize, DyadPtr), KeptError>,
    /// The cell of each word read, by the byte it ends at, for a `parse` in Rust that the driver
    /// written in Logos hands the word to.
    read: BTreeMap<usize, Cell>,
}

/// Where a word that cannot be read starts, what its error says, and the dyad that holds it.
struct KeptError {
    start: Mark,
    message: String,
    dyad: DyadPtr,
}

/// Why a word cannot be read, and the byte of its text where what is wrong stands.
pub(crate) struct Unread {
    pub(crate) at: usize,
    pub(crate) why: String,
}

/// What stands left of the word after a byte, and whether a value ends there, which a tight word
/// passes on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ended {
    left: Left,
    value: bool,
}

impl ListedText {
    /// # Safety
    /// No byte of `text` may be written or freed while the store that lists it lives.
    pub(crate) unsafe fn new(text: &str) -> Self {
        ListedText { text, ended: HashMap::new(), unread: BTreeMap::new(), read: BTreeMap::new() }
    }

    /// The text, which stays as it is while the store lives.
    pub(super) fn text<'a>(&self) -> &'a str {
        // SAFETY: `ListedText::new` was given a text that stays as it is while the store lives.
        unsafe { &*self.text }
    }

    /// `cell`, a word of this text, was read.
    pub(crate) fn note_read(&mut self, cell: Cell) {
        self.read.insert(cell.end(), cell);
    }

    /// How many words of it were read.
    #[cfg(test)]
    pub(crate) fn words_read(&self) -> usize {
        self.read.len()
    }

    /// The last word read that ends before `at`.
    pub(super) fn last_before(&self, at: usize) -> Option<Cell> {
        self.read.range(..at).next_back().map(|(_, cell)| *cell)
    }

    /// The words read that stand from the byte `from` up to `to`, in order.
    pub(super) fn between(
        &self,
        from: usize,
        to: usize,
    ) -> impl DoubleEndedIterator<Item = Cell> + '_ {
        let read = self.read.range(from.min(to)..=to).map(|(_, cell)| *cell);
        read.filter(move |cell| cell.start >= from)
    }

    /// The path of a word that has had its turn goes on at the byte `after`, where `stood` stands
    /// left.
    pub(super) fn goes_on(&mut self, types: &Core, stood: Option<&Cell>, after: usize) {
        let text = self.text();
        let Some(next) = word_start(text, after) else { return };
        let left = left_of(types, text, next, stood, false);
        let now = Ended { left, value: value_ends(types, stood, false) };
        let answers = self.ended.entry(after).or_default();
        if !answers.contains(&now) {
            answers.push(now);
        }
    }

    /// How many answers the byte with the most keeps.
    #[cfg(test)]
    pub(crate) fn most_answers(&self) -> usize {
        self.ended.values().map(Vec::len).max().unwrap_or(0)
    }
}

/// The next word at or after the byte `from` of the listed text `number`, as [`lex_fragment`]
/// lexes it from the whole text where `from` is the byte a word read before ended at; at any
/// other byte nothing stands left of it. `None` at the end of the text. The word that ends at
/// `from` may have been read in two ways, and nothing says which reading goes on here, so a word
/// that is not the same after each stops the run.
///
/// A word that cannot be read comes as a built cell with no dyad, whose end is where the next word
/// is read from, and why: it stands as a value to the word after it, so that its error is the only
/// one raised about it (›A constructor meets a constructed cell as a value‹ [[R231]]).
pub(crate) fn lex_next(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    number: u32,
    from: u32,
) -> Result<Option<(Cell, Option<Unread>)>, RunError> {
    let (at, pos) = (number as usize, from as usize);
    let listed = store.listed.get(at).ok_or(RunError::NoSuchText(number))?;
    // SAFETY: `ListedText::new` was given a text that stays as it is while the store lives.
    let text = unsafe { &*listed.text };
    if pos < text.len() && !text.is_char_boundary(pos) {
        return Err(RunError::InsideCharacter(from));
    }
    let Some(start) = word_start(text, pos) else { return Ok(None) };
    let nothing = || vec![Ended { left: Left::Nothing, value: false }];
    let ended = listed.ended.get(&pos).cloned().unwrap_or_else(nothing);
    let rest = &text[start..];
    let after = |e: &Ended| {
        token(scopes, trie, rest, true, e.left, true)
            .map_err(|why| (unread_len(rest, e.left, &why), why))
    };
    let read = after(&ended[0]);
    if ended[1..].iter().any(|e| after(e) != read) {
        return Err(RunError::ReadTwoWays { text: number, byte: from });
    }
    let (cell, unread) = match read {
        Ok(read) => (cell_of(store, types, text, start, read).0, None),
        Err((len, why)) => {
            // SAFETY: the dyad is null.
            let mut cell = unsafe { Cell::built(std::ptr::null_mut()) };
            (cell.start, cell.len) = (start, len);
            let at = match why {
                ResolveError::Unmatched { at, .. } => start + at,
                _ => start,
            };
            (cell, Some(Unread { at, why: crate::report::resolve_message(&why) }))
        }
    };
    if let Some(next) = word_start(text, cell.end()) {
        let answers = store.listed[at].ended.entry(cell.end()).or_default();
        for Ended { value, .. } in ended {
            let left = left_of(types, text, next, [&cell], value);
            let answer = Ended { left, value: value_ends(types, [&cell], value) };
            if !answers.contains(&answer) {
                answers.push(answer);
            }
        }
    }
    Ok(Some((cell, unread)))
}

/// How many bytes of `rest`, where `left` stands left of it, the word takes that `why` refuses:
/// what the lookup met, with the dot before it that skips a declaration, and all of `rest` where
/// the end of a quote is not known.
fn unread_len(rest: &str, left: Left, why: &ResolveError) -> usize {
    let dots = skipping_dots(rest, left);
    dots + match why {
        ResolveError::Unknown(met)
        | ResolveError::OutOfScope(met)
        | ResolveError::NothingOutward(met)
        | ResolveError::Redeclared(met)
        | ResolveError::Dead(met)
        | ResolveError::Unbuilt(met)
        | ResolveError::ReadAbove(met)
        | ResolveError::Tied(met) => met.len(),
        ResolveError::Unmatched { .. } => rest.len() - dots,
        ResolveError::Index(_) => unknown_spelling(&rest[dots..]).len(),
    }
}

/// The dyad that holds the error of a word that cannot be read, the one at the byte `start` of the
/// listed text `number`, looked up in `scope`, which the error gives as its location. Its message
/// is `unread`'s with the place before it, counted on from the last such word before this one.
pub(crate) fn unread_word(
    rt: &mut Runtime,
    number: u32,
    scope: DyadPtr,
    start: usize,
    unread: &Unread,
) -> Result<DyadPtr, RunError> {
    let at = number as usize;
    let listed = &rt.store().listed[at];
    // SAFETY: `ListedText::new` was given a text that stays as it is while the store lives.
    let text = unsafe { &*listed.text };
    let before = listed.unread.range(..(start + 1, std::ptr::null_mut())).next_back();
    let start_mark = line_col_from(text, before.map_or(Mark::START, |(_, kept)| kept.start), start);
    let place = Origin::start(None).at(line_col_from(text, start_mark, unread.at)).place();
    let message = format!("{place}: {}", unread.why);
    let word = (start, scope);
    if let Some(kept) = listed.unread.get(&word).filter(|kept| kept.message == message) {
        return Ok(kept.dyad);
    }
    let dyad = crate::identities::error::unreadable_word(rt, scope, &message)?;
    rt.store().listed[at].unread.insert(word, KeptError { start: start_mark, message, dyad });
    Ok(dyad)
}

/// Whether a `.` written right after `cell`, no space between, reads a member of what `cell`
/// stands for: of a name, a closed bracket, a type or an operation's identity, `*.parse_rank`.
/// After an opener or a `,`, as after a space, the `.` stands where no value does and skips one
/// declaration of the name after it (›Name resolution: a bare name is the innermost declaration
/// of its spelling, each leading dot skips one more outward, and a spelling is declared again
/// only in another scope‹ [[R335]]).
fn reads_member_of(types: &Core, cell: &Cell) -> bool {
    if cell.constructed || cell.held.is_some() {
        return true;
    }
    let id = cell.identity(types);
    id != types.sep_ && !types.brackets().into_iter().any(|(open, _)| open == id)
}

/// Every token of `text` as an unconstructed cell on a fresh tape centered on its first cell:
/// the fragment `insert` splices (›Text is the quote: `lex «…»` hands back the tape,
/// unconstructed‹ [[R241]]). The cells of the `{…}` scopes its quotes opened are lexed with
/// them, beside the frontier. `text` must outlive the fragment's reads.
pub fn lex_fragment(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    text: &str,
) -> Result<ParsingTape, ResolveError> {
    lex_tape(scopes, trie, store, types, text, (0, &[]), true)
}

/// As [`lex_fragment`], for a body or a line lexed once and read only where it is built: a name
/// still building its value lexes to its binding, which that read judges (›Every name of a scope
/// is seen from anywhere in it; written order counts in four cases only‹ [[R372]]). It is lexed
/// from `from`, after `before`, the cells that stand before there, nearest first.
pub(super) fn lex_held(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    text: &str,
    (from, before): (usize, &[Cell]),
) -> Result<ParsingTape, ResolveError> {
    lex_tape(scopes, trie, store, types, text, (from, before), false)
}

fn lex_tape(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    text: &str,
    (mut pos, before): (usize, &[Cell]),
    judged: bool,
) -> Result<ParsingTape, ResolveError> {
    let mut tape = ParsingTape::new();
    while let Some((cell, opened)) = {
        let left = tape.iter_back().chain(before);
        lex_token(scopes, trie, store, types, text, pos, left, judged)?
    } {
        tape.push(cell);
        pos = cell.end();
        lex_scopes(scopes, trie, store, types, text, opened, &mut tape.inner, judged)?;
    }
    tape.set_cursor(0);
    Ok(tape)
}

/// The cells of each scope, a scope inside one included; `text` is cut at the scope's end,
/// so its lexing stops there.
#[allow(clippy::too_many_arguments)]
fn lex_scopes(
    scopes: &ScopeStack,
    trie: &RegexTrie,
    store: &mut Store,
    types: &Core,
    text: &str,
    opened: Opened,
    into: &mut Vec<Cell>,
    judged: bool,
) -> Result<(), ResolveError> {
    for scope in opened {
        let mut pos = scope.start;
        let mut own: Vec<Cell> = Vec::new();
        let text_in = &text[..scope.end];
        while let Some((cell, deeper)) =
            lex_token(scopes, trie, store, types, text_in, pos, own.iter().rev(), judged)?
        {
            into.push(cell);
            own.push(cell);
            pos = cell.end();
            lex_scopes(scopes, trie, store, types, text, deeper, into, judged)?;
        }
    }
    Ok(())
}

/// The cells of a held run body being constructed, served by the cursor's
/// position in the body's text so a boundary's rewind re-exposes a cell as it
/// does a token; an undeclared spelling resolves at `base_depth` and above only.
pub(super) struct Feed {
    pub(super) cells: Vec<Cell>,
    pub(super) next: usize,
    pub(super) base_depth: usize,
    /// A held `type (…)` builds now, so its parse order is its run order.
    pub(super) in_run_order: bool,
}

impl<'a> Parser<'a> {
    /// The next token of the source as a tape cell with its offset, or `None`
    /// at the end; a spelling the trie does not know becomes a fresh-name
    /// cell, declared by a following `:=` or reported at the boundary. `tape` holds the
    /// cells lexed left of it.
    pub(super) fn lex_cell(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Option<(Cell, usize)>, ParseError> {
        let in_run_order = match &self.cx.feed {
            Some(feed) => feed.in_run_order,
            None => true,
        };
        let types = self.types;
        let before = tape.iter_back().next().copied();
        let cell = if self.cx.feed.is_some() {
            let Some(cell) = self.feed_take() else { return Ok(None) };
            cell
        } else {
            self.skip_whitespace();
            let source = self.cx.source;
            let start = self.cx.pos;
            // The scopes a quote opened are lexed by whoever builds them, from the source.
            let lexed = lex_token(
                &self.cx.scopes,
                self.trie,
                self.rt.store,
                self.types,
                source,
                start,
                tape.iter_back(),
                true,
            );
            let Some((cell, _)) = lexed.map_err(|e| self.lex_error(start, e))? else {
                return Ok(None);
            };
            self.cx.pos = cell.end();
            // A name still building its value is read nowhere in its declaration, though a scope
            // inside may declare its spelling again (›Every name of a scope is seen from anywhere
            // in it; written order counts in four cases only‹ [[R372]]).
            if cell.is_fresh(types) && !before.is_some_and(|c| c.reads_member(types)) {
                let prev = before.map(|c| self.cell_identity(&c));
                let named = self.cx.scopes.resolve_written(self.trie, cell.spelling());
                if let Err(e @ ResolveError::Unbuilt(_)) = named {
                    if !self.declares_next(prev) {
                        self.cx.pos = cell.start;
                        return Err(ParseError::Resolve(e));
                    }
                }
            }
            cell
        };
        let start = cell.start;
        let cell = self.word_lexed(cell, before, in_run_order.then_some(tape))?;
        Ok(Some((cell, start)))
    }

    /// `cell`, just lexed after `before` by either parser, the cursor behind it, as it stands
    /// there: its name is noted as read, and refused where it holds nothing yet, and a `try` covers
    /// what is lexed after it. Where parse order is run order, `tape` is the one it goes onto; a
    /// word that identities/scope.logos lexed runs what it needs at its turn.
    pub(super) fn word_lexed(
        &mut self,
        mut cell: Cell,
        before: Option<Cell>,
        tape: Option<&mut ParsingTape>,
    ) -> Result<Cell, ParseError> {
        let types = self.types;
        let prev = before.map(|c| self.cell_identity(&c));
        // A member's spelling, right of `.` or `:`, reads no declaration of the open scopes.
        if !before.is_some_and(|c| c.reads_member(types)) {
            self.note_read(&cell, prev);
            self.build_named(cell.identity(types))?;
        }
        if let Some(tape) = tape {
            self.read_where_lexed(tape, &mut cell)?;
        }
        if cell.constructed {
            return Ok(cell);
        }
        let start = cell.start;
        if !before.is_some_and(|c| self.is_unbuilt_tight_read(&c)) {
            if self.reads_result_place(&cell) {
                cell.set_node(self.result_place(start)?);
            } else {
                let next = self.peek_token().map(|(id, _)| id);
                let field = self.own_field(&cell, next);
                if field.is_err() {
                    self.cx.pos = start;
                }
                if field? {
                    // Left unbuilt, as a name is, so a value whose type has a parse wakes it:
                    // `items[1]`.
                    let name = cell.spelling().trim_start_matches('.');
                    cell.set_node(self.this_field(name, start)?);
                }
            }
        }
        self.check_unwritten(&cell)?;
        if self.cell_identity(&cell) == types.try_.try_ {
            self.open_try(start);
        }
        Ok(cell)
    }

    /// `cell`, lexed where parse order is run order, read as the pass reads it there. A place
    /// holding a node is read by the pass wherever it stands as an operand, and the read is
    /// honest only if everything parsed before it has run; so its cell is the point the pass runs
    /// to. A box, `type ?` or `dyad ?`, is read for the identity it holds, so the part of its own
    /// line before it runs first too (›The pass runs only as far as it must, in order, and never
    /// twice‹ [[R288]]). A `dyad` name keeps its binding: a reader of its value reads it through
    /// ([`Self::as_operand`]), and `.:` reads the binding, stand-in for #821 (›Four readers: `.` a
    /// field the value's type declares, its marks seen through; `:` a fact a word finds; `::` one
    /// field of a binding; `.:` one stored field, raw‹ [[R283]]).
    pub(super) fn read_where_lexed(
        &mut self,
        tape: &mut ParsingTape,
        cell: &mut Cell,
    ) -> Result<(), ParseError> {
        use crate::identities::read::{read_kind, Read};
        let (id, named) = (cell.identity(self.types), cell.binding(self.types));
        if self.deferred() {
            self.read_call_slot(cell, id);
            self.read_named_field_type(tape, cell)?;
        } else {
            // SAFETY: the binding the trie resolved, or the fresh spelling's node, is a dyad from
            // the store.
            let kind = unsafe { read_kind(self.types, id) };
            let dyad_box = kind == Read::Container(self.types.dyad_);
            let reads_type = if dyad_box {
                self.run_first(tape, cell.start)?;
                let held = self.settled_type(id);
                // SAFETY: `held` is `id` or the live node the box holds.
                unsafe { crate::identities::type_identity_of(self.types, held) }.is_some()
            } else if self.is_box(id) {
                self.read_type_box(tape, id, cell.start)?;
                true
            } else {
                if matches!(kind, Read::Container(t) if !t.is_null()) {
                    self.drain()?;
                }
                false
            };
            // SAFETY: as above.
            if reads_type && unsafe { self.place_changes(id) } {
                let named = self.names_type_next(tape, cell.start);
                self.note_type_read(named);
            }
            if !dyad_box {
                self.read_call_slot(cell, id);
            }
        }
        // The cell holds what the name holds now, so its dispatch reads no name.
        if cell.node() != named {
            self.note_outer_read(named);
        }
        Ok(())
    }

    /// `cell`, which spells `id`: the running call's slot is that call's value (›A type is a
    /// comptime value, resolved in the pass; what the pass decides is the elaboration, not the
    /// value‹ [[R290]]), so a use of it in the held body stands for the type it holds.
    fn read_call_slot(&self, cell: &mut Cell, id: DyadPtr) {
        // SAFETY: `id` is the binding the trie resolved, or the fresh spelling's node.
        if self.is_live_call_slot(unsafe { self.types.denoted(id) }) {
            let held = self.settled_type(id);
            if held != id {
                cell.set_node(held);
            }
        }
    }

    /// `cell`, which spells a box that gives a field's type ([`Self::is_field_type`]), stands for
    /// the type the box holds at the type's line.
    fn read_named_field_type(
        &mut self,
        tape: &ParsingTape,
        cell: &mut Cell,
    ) -> Result<(), ParseError> {
        let id = cell.identity(self.types);
        if !self.names_field_type() || !self.is_box(id) || !self.names_type_next(tape, cell.start) {
            return Ok(());
        }
        if let Some(held) = self.held_field_type(id)? {
            cell.set_node(held);
        }
        Ok(())
    }

    /// [`Self::is_field_type`] of the word at `at`, just read, which the cursor stands after.
    fn names_type_next(&mut self, tape: &ParsingTape, at: usize) -> bool {
        if !self.on_field_line() {
            return false;
        }
        let end = self.cx.pos;
        let next = self.next_identity();
        self.cx.pos = end;
        self.is_field_type(tape, at, next)
    }

    /// The type `place`, a box that gives a field's type, holds at the type's line, `None` where
    /// it holds none the pass can read.
    pub(super) fn held_field_type(
        &mut self,
        place: DyadPtr,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let held = self.read_field_type(|p| p.drain().map(|_| p.settled_type(place)))?;
        self.note_type_read(true);
        // SAFETY: a box holds a live node, and `place` is a resolved dyad from the store.
        let known = unsafe { crate::identities::type_identity_of(self.types, held) }.is_some();
        Ok((known && held != place).then_some(held))
    }

    /// Whether `id` names a box, a `type ?` or `dyad ?` place, read for the identity it holds
    /// (›A `type ?` place is a box, written any number of times‹ [[R291]]).
    pub(super) fn is_box(&self, id: DyadPtr) -> bool {
        // SAFETY: `id` is null or a resolved dyad from the store.
        unsafe { self.box_type(self.types.denoted(id)) }.is_some()
    }

    /// The type of the box `at` is, `type` or `dyad`; `None` for any other place, one whose value
    /// is a node's address included, such as an array's.
    ///
    /// # Safety
    /// `at` must be what [`crate::identities::Core::denoted`] gives now.
    unsafe fn box_type(&self, at: Denoted) -> Option<DyadPtr> {
        use crate::identities::read::{step_kind, Read};
        match step_kind(self.types, at) {
            Read::Container(t) if t == self.types.type_ || t == self.types.dyad_ => Some(t),
            _ => None,
        }
    }

    /// Whether `place` is a `dyad` place the pass reads where it runs its line: a name, or an
    /// entry of a `{ … }` reached by a field path from a name or from the value a body is about,
    /// so that reading it runs nothing but the read.
    ///
    /// # Safety
    /// `place` must be null or a reduced dyad from the store.
    pub(super) unsafe fn is_dyad_place(&self, place: DyadPtr) -> bool {
        use crate::identities::{read, this};
        let types = self.types;
        if types.is_storage(place) {
            return read::read_kind(types, place) == read::Read::Container(types.dyad_);
        }
        !place.is_null()
            && this::is_field_read(types, place)
            && read::output_type(types, place) == types.dyad_
            && this::reached_by_name(types, place)
    }

    /// What a read of `place`, a `dyad` place ([`Self::is_dyad_place`]), stands for where the
    /// pass runs its line, once everything before the read has run: the node it holds now (›A
    /// `dyad ?` place is transparent: a placeholder for a new node of any type‹ [[R293]]). A name
    /// and an entry of a `{ … }` read alike, the entry through the value it is reached by or
    /// named bare in a `fn` entry (›`{ … }` outside text is a scope kept as a value, read with
    /// `.`‹ [[R374]]). `None` where it holds nothing or a type, which is read by dispatching on
    /// it, the name staying the box (›A block settles its boxes as the top level does‹
    /// [[R295]]), and for any other operand.
    pub(super) fn held_now(&mut self, place: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let Some(held) = self.held_in(place)? else { return Ok(None) };
        // What is placed runs when the place may be gone, so it stands on a node of its own.
        if self.cx.placed_side.is_none() {
            return Ok(Some(self.stood_on(held, place)));
        }
        // SAFETY: `held` is the live node the place holds now.
        let kept = unsafe { dyad_place::keep(&mut self.rt, held, GivenBy::Place) }
            .map_err(ParseError::Run)?;
        if kept != held {
            self.kept.stands_for(kept, place);
        }
        Ok(Some(kept))
    }

    /// `held`, the live node the `dyad` place `place` holds, as a line stands on it.
    pub(super) fn stood_on(&mut self, held: DyadPtr, place: DyadPtr) -> DyadPtr {
        // SAFETY: `held` is a live node.
        let stood = unsafe { dyad_place::stable(self.rt.store, self.types, held, GivenBy::Place) };
        if stood != held {
            self.kept.stands_for(stood, place);
        }
        stood
    }

    /// The node `place` holds, as [`Self::held_now`] says, itself: a line may outlive it.
    pub(super) fn held_in(&mut self, place: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let types = self.types;
        let held = self.node_in(place)?;
        // SAFETY: a `dyad` place holds a live node.
        Ok(held.filter(|&n| unsafe { crate::identities::type_identity_of(types, n) }.is_none()))
    }

    /// The dyad the `dyad` place `place` holds now, a type too; `None` where it holds nothing, and
    /// for any other operand.
    pub(super) fn node_in(&mut self, place: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let types = self.types;
        // SAFETY: `place` is a reduced dyad from the store.
        if !self.in_pass_order() || !unsafe { self.is_dyad_place(place) } {
            return Ok(None);
        }
        // SAFETY: as above.
        let held = if unsafe { types.is_storage(place) } {
            self.settled_type(place)
        } else {
            // SAFETY: `place` is a field read reached by names alone, so running it runs only
            // reads, of the value the call running this line is about.
            unsafe { crate::identities::this::held(&mut self.rt, place) }
                .map_err(ParseError::Run)?
        };
        Ok((held != place).then_some(held))
    }

    /// Whether `place` is a name outside every function whose `dyad` place nothing has written.
    ///
    /// # Safety
    /// `place` must be null or a reduced dyad from the store.
    pub(super) unsafe fn is_unwritten(&self, place: DyadPtr) -> bool {
        match self.types.denoted(place).storage.map(|at| (at.frame, at.offset)) {
            Some((Frame::Root, offset)) => {
                let held = self.rt.store.arena_at(offset) as *const DyadPtr;
                std::ptr::read_unaligned(held).is_null()
            }
            _ => false,
        }
    }

    /// The `dyad` place a read of `place` ends at: `place`, or where it holds the name of another
    /// one, the place that name ends at. Names that lead back to one already read end there.
    pub(super) fn last_place(&mut self, place: DyadPtr) -> Result<DyadPtr, ParseError> {
        let (mut last, mut read) = (place, BTreeSet::from([place]));
        while let Some(held) = self.node_in(last)? {
            // SAFETY: a `dyad` place holds a live node.
            if !unsafe { self.is_dyad_place(held) } || !read.insert(held) {
                break;
            }
            last = held;
        }
        Ok(last)
    }

    /// [`Self::held_now`] as one value: a node whose reading would run code is the node itself, in
    /// a `dyad` ([`Self::node_view`]), so reading the place runs nothing (›Reading a path runs
    /// nothing‹ [[R273]]).
    pub(super) fn held_value(&mut self, place: DyadPtr) -> Result<Option<DyadPtr>, ParseError> {
        let Some(held) = self.held_now(place)? else { return Ok(None) };
        // SAFETY: `held` is a live node from the store.
        if unsafe { crate::identities::read::runs_when_read(self.types, held) } {
            return Ok(Some(self.node_view(held)));
        }
        Ok(Some(held))
    }

    /// Whether `at` is a slot of the call a held `type (…)` is being built in, which is live: a
    /// name of the innermost function open where the body was written, with no function opened
    /// since.
    fn is_live_call_slot(&self, at: Denoted) -> bool {
        let Some(Storage { frame: Frame::Call(f), .. }) = at.storage else {
            return false;
        };
        self.cx.held_depth > 0
            && self.cx.frames.len() == self.cx.held_depth
            && self.cx.frames.last().is_some_and(|open| open.frame == f)
            // A field read is reached through its record's name, and the value the call works on
            // through its fields.
            // SAFETY: the end of a walk that has storage is a binding or a field read.
            && unsafe {
                crate::dyad::ty(at.end) != self.types.binding_
                    || Binding::read(at.end).receiver.is_null()
            }
    }

    /// A box ([`Self::is_box`]) denotes what it holds, since lexing its
    /// cell first ran everything before it (DESIGN ›A type is a comptime
    /// value‹); in a deferred body, or a frame slot, the place denotes itself,
    /// except a slot of the call a held `type (…)` is being built in, which is live, and a
    /// program `type` box of a name nothing writes once its line has filled it, which holds that type
    /// from then on (›Every type is minted by its contents through `type_mints`; the place a
    /// `type ( … )` is written gives it its identity‹ [[R383]]); so does a box read after a part of
    /// its line that cannot run first yet. The name a held `type (…)` is declared as denotes the
    /// type being built there, in its own body (›A function in a type's body may build, take and
    /// give values of that type by the type's own name‹ [[R413]]).
    pub(super) fn settled_type(&self, id: DyadPtr) -> DyadPtr {
        if self.unsettled_at(id).is_some() {
            return id;
        }
        let deferred = self.deferred();
        // SAFETY: `id` is null or a resolved dyad from the store; the read is of a place this parser allocated, eight bytes wide.
        unsafe {
            let at = self.types.denoted(id);
            let (own_name, own_type) = self.cx.held_own;
            if !own_name.is_null() && at.end == own_name {
                return own_type;
            }
            let Some(ty) = self.box_type(at) else { return id };
            let kept_type = || {
                ty == self.types.type_
                    && crate::dyad::ty(at.end) == self.types.binding_
                    && !crate::identities::gate::name_has(self.types, at.end, self.types.mut_)
            };
            let addr = match at.storage.map(|place| (place.frame, place.offset)) {
                Some((Frame::Root, off)) if !deferred || kept_type() => self.rt.store.arena_at(off),
                Some((Frame::Call(_), _))
                    if (!deferred || kept_type()) && self.is_live_call_slot(at) =>
                {
                    match self.rt.place_addr(id) {
                        Some(addr) => addr,
                        None => return id,
                    }
                }
                _ => return id,
            };
            let held = std::ptr::read_unaligned(addr as *const DyadPtr);
            if held.is_null() {
                return id;
            }
            // A `type ?` box may hold only an identity; a `dyad ?` box holds anything.
            if ty == self.types.type_
                && crate::identities::type_identity_of(self.types, held).is_none()
            {
                return id;
            }
            held
        }
    }

    /// `Cell::identity` through `settled_type`, as [`Self::stands_for`] reads it: what the driver
    /// dispatches on.
    pub(crate) fn cell_identity(&self, cell: &Cell) -> DyadPtr {
        self.stands_for(cell.binding(self.types), self.settled_type(cell.identity(self.types)))
    }

    /// What a spelling the trie resolved to `binding`, holding `identity`, stands for in the parse:
    /// `identity`, except that only the `:=` written there is `:=`. A name that holds `:=` stands
    /// for its binding, which wakes no parse, so it is read as the value it holds. Every read that
    /// asks a resolved name for its constructor goes through this.
    pub(super) fn stands_for(&self, binding: DyadPtr, identity: DyadPtr) -> DyadPtr {
        let held = !binding.is_null() && binding != self.types.declare_binding;
        if held && identity == self.types.declare_ {
            binding
        } else {
            identity
        }
    }

    /// The held cell whose spelling starts at the cursor, if any, and ends within the source, which
    /// a parse cut short ends early as it does for the lexer; the running index is corrected
    /// either way, since a boundary rewinds the cursor.
    pub(super) fn feed_index(&mut self) -> Option<usize> {
        self.skip_whitespace();
        let (pos, end) = (self.cx.pos, self.cx.source.len());
        let feed = self.cx.feed.as_mut()?;
        while feed.next > 0 && feed.cells[feed.next - 1].start >= pos {
            feed.next -= 1;
        }
        while feed.next < feed.cells.len() && feed.cells[feed.next].start < pos {
            feed.next += 1;
        }
        let cell = feed.cells.get(feed.next)?;
        (cell.start == pos && cell.end() <= end).then_some(feed.next)
    }

    /// `spelling` as a cell holds it, a leading dot included. Under a held body's construction it
    /// is a declaration the body makes itself, at the feed's base depth and above, or, written
    /// with a dot, one further out that a declaration the body makes moves it to: a name declared
    /// after the body, in a scope it is written in, is not one it could see.
    pub(super) fn resolve_fresh(&self, spelling: &str) -> Result<Resolved, ResolveError> {
        let r = self.cx.scopes.resolve_written(self.trie, spelling)?;
        let Some(feed) = &self.cx.feed else { return Ok(r) };
        // SAFETY: a resolved binding's scope is the scope node from the store that declares it.
        let at = |r: &Resolved| unsafe { self.cx.scopes.position(r.scope) };
        let own = |r: &Resolved| at(r).is_some_and(|p| p >= feed.base_depth);
        let name = spelling.trim_start_matches('.');
        let moved = name.len() < spelling.len()
            && self.cx.scopes.declared(self.trie, name).is_ok_and(|r| own(&r));
        if own(&r) || moved {
            Ok(r)
        } else {
            Err(ResolveError::Unknown(spelling.to_string()))
        }
    }

    /// A held cell is resolved again where it is built, since the body declares its own names only
    /// then: a declaration of its spelling the body makes is the innermost there, and a leading dot
    /// counts it too ([`Self::resolve_fresh`]). Any other cell keeps what it lexed to where it was
    /// written, and an unresolved one stays as it was lexed, a fresh one for the boundary to
    /// report. One that names, here or where it was lexed, a declaration still building its value
    /// is the fresh spelling, as the lexer gives such a name.
    fn feed_resolve(&mut self, cell: &mut Cell) {
        let types = self.types;
        if cell.constructed || !cell.is_fresh(types) && cell.binding(types).is_null() {
            return;
        }
        let unbuilt = match self.resolve_fresh(cell.spelling()) {
            Ok(r) if r.matched == cell.len => {
                cell.set_node(r.binding);
                false
            }
            Err(ResolveError::Unbuilt(_)) => true,
            // SAFETY: a cell's binding is null or a binding dyad from the store.
            _ => unsafe { crate::binding::building(types, cell.binding(types)) },
        };
        if unbuilt && !cell.is_fresh(types) {
            cell.set_node(crate::identities::fresh::node(self.rt.store, types, cell.spelling()));
        }
    }

    /// Whether the spelling between `prev` and `next`, what stands on either side of it, is the
    /// name a declaration takes rather than a read: the left side of the `:=` written there, or
    /// the name `for` takes before `in` (›Name resolution: a bare name is the innermost
    /// declaration of its spelling, each leading dot skips one more outward, and a spelling is
    /// declared again only in another scope‹ [[R335]]).
    pub(super) fn takes_spelling(&self, prev: Option<DyadPtr>, next: Option<DyadPtr>) -> bool {
        let types = self.types;
        next == Some(types.declare_) || (prev == Some(types.for_) && next == Some(types.in_))
    }

    /// [`Self::takes_spelling`] for the spelling just lexed after `prev`; the cursor stays.
    pub(super) fn declares_next(&mut self, prev: Option<DyadPtr>) -> bool {
        let pos = self.cx.pos;
        let next = self.peek_token().map(|(next, _)| next);
        self.cx.pos = pos;
        self.takes_spelling(prev, next)
    }

    /// The name `cell` lexed to, after `prev`, is noted in every open scope inside the one that
    /// declares it ([`ScopeStack::note_read`]): stand-in for #356.
    pub(super) fn note_read(&mut self, cell: &Cell, prev: Option<DyadPtr>) {
        let binding = cell.binding(self.types);
        if binding.is_null() {
            return;
        }
        // The spelling a declaration takes again is no read of the one further out.
        if self.declares_next(prev) {
            return;
        }
        // SAFETY: a cell's binding is a binding dyad from the store.
        unsafe { self.cx.scopes.note_read(cell.spelling(), binding, cell.start) };
    }

    fn feed_take(&mut self) -> Option<Cell> {
        let i = self.feed_index()?;
        let mut cell = self.cx.feed.as_ref()?.cells[i];
        self.cx.feed.as_mut()?.next = i + 1;
        self.cx.pos = cell.end();
        self.feed_resolve(&mut cell);
        Some(cell)
    }

    fn feed_peek(&mut self) -> Option<(DyadPtr, usize)> {
        let i = self.feed_index()?;
        let mut cell = self.cx.feed.as_ref()?.cells[i];
        self.feed_resolve(&mut cell);
        if cell.is_fresh(self.types) {
            return None;
        }
        Some((self.stands_for(cell.binding(self.types), cell.identity(self.types)), cell.len))
    }

    /// [`token`] at `pos` in the source.
    pub(super) fn token_at(&mut self, pos: usize, fresh: bool) -> Result<Resolved, ParseError> {
        let source = self.cx.source;
        let left = self.left_in_source(pos);
        token(&self.cx.scopes, self.trie, &source[pos..], fresh, left, true)
            .map(|(r, _)| r)
            .map_err(|e| self.lex_error(pos, e))
    }

    /// What stands left of the token at `pos`, for a lookup in the source with no cells to ask:
    /// a `.` after a space, an opener, a `,` or nothing stands where no value does and skips one
    /// declaration of the name after it, as [`lex_token`] reads it (›Name resolution: a bare name
    /// is the innermost declaration of its spelling, each leading dot skips one more outward, and
    /// a spelling is declared again only in another scope‹ [[R335]]); any other token is read
    /// after a value.
    fn left_in_source(&self, pos: usize) -> Left {
        let bytes = self.cx.source.as_bytes();
        let before = pos.checked_sub(1).map(|p| bytes[p]);
        let spaced = before.is_some_and(|b| b.is_ascii_whitespace());
        if bytes.get(pos) != Some(&b'.') {
            return if spaced { Left::SpacedValue } else { Left::Value };
        }
        match before {
            Some(b) if !spaced && !matches!(b, b'(' | b'[' | b'{' | b',') => Left::Value,
            _ => Left::Nothing,
        }
    }

    /// A token that did not lex: an unclosed `«` or `{` is reported where it stands, `base`
    /// being where the failed lookup's text began.
    pub(super) fn lex_error(&mut self, base: usize, e: ResolveError) -> ParseError {
        if let ResolveError::Unmatched { at, .. } = e {
            self.cx.pos = base + at;
        }
        ParseError::Resolve(e)
    }

    /// Never past a `#`: the sequence parser peeks at a statement-level `#`
    /// itself.
    pub(super) fn skip_whitespace(&mut self) {
        let bytes = self.cx.source.as_bytes();
        while self.cx.pos < bytes.len() && bytes[self.cx.pos].is_ascii_whitespace() {
            self.cx.pos += 1;
        }
    }

    /// After a parse error, the stuck point `crate::report` renders; after a
    /// success, where consumption stopped, so a caller can check for trailing
    /// input.
    pub fn offset(&self) -> usize {
        self.cx.pos
    }

    /// `None` at end of input or when nothing resolves.
    pub(super) fn peek_token(&mut self) -> Option<(DyadPtr, usize)> {
        if self.cx.feed.is_some() {
            return self.feed_peek();
        }
        self.skip_whitespace();
        let source = self.cx.source;
        if self.cx.pos >= source.len() {
            return None;
        }
        let left = self.left_in_source(self.cx.pos);
        let (r, _) =
            token(&self.cx.scopes, self.trie, &source[self.cx.pos..], false, left, true).ok()?;
        Some((self.stands_for(r.binding, r.identity), r.matched))
    }

    /// The identity of the token after the cursor, `None` at the end or where nothing resolves.
    pub(super) fn next_identity(&mut self) -> Option<DyadPtr> {
        self.peek_token().map(|(id, _)| id)
    }

    /// The token at the cursor read as the start of what follows a word, no value to its left, so
    /// a `-` there negates: `None` at the end, `Some(None)` for a spelling no identity has.
    pub(super) fn peek_start(&mut self) -> Option<Option<DyadPtr>> {
        if self.cx.feed.is_some() {
            let i = self.feed_index()?;
            let mut cell = self.cx.feed.as_ref()?.cells[i];
            self.feed_resolve(&mut cell);
            let id = self.stands_for(cell.binding(self.types), cell.identity(self.types));
            return Some((!cell.is_fresh(self.types)).then_some(id));
        }
        self.skip_whitespace();
        let source = self.cx.source;
        let rest = source.get(self.cx.pos..).filter(|rest| !rest.is_empty())?;
        let resolved = token(&self.cx.scopes, self.trie, rest, true, Left::Nothing, true);
        Some(
            resolved
                .ok()
                .filter(|(r, _)| !r.fresh)
                .map(|(r, _)| self.stands_for(r.binding, r.identity)),
        )
    }

    pub(super) fn consume_token(&mut self, id: DyadPtr) -> bool {
        match self.peek_token() {
            Some((t, matched)) if t == id => {
                self.cx.pos += matched;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn expect_open(&mut self) -> Result<(), ParseError> {
        if self.consume_token(self.types.open_) {
            Ok(())
        } else {
            Err(ParseError::ExpectedOpen)
        }
    }

    pub(crate) fn at_open(&mut self) -> bool {
        matches!(self.peek_token(), Some((id, _)) if id == self.types.open_)
    }

    /// The `,` or `else` after an `if`'s bare branch, left to the enclosing scope and the `if`.
    pub(super) fn at_branch_end(&mut self) -> bool {
        matches!(self.peek_token(), Some((id, _)) if id == self.types.sep_ || id == self.types.else_)
    }

    pub(super) fn consume_separator(&mut self) -> bool {
        self.consume_token(self.types.sep_)
    }

    /// A closer ends the body, and [`Parser::take_closer`] checks it is its opener's.
    pub(super) fn at_close(&mut self) -> bool {
        matches!(self.peek_token(), Some((id, _)) if self.is_closer(id))
    }

    /// The closer that ends `opener`'s bracket, built, held or skipped alike (DESIGN ›Every
    /// identity has a `parse_rank`, and `(` works in two steps‹).
    fn closer_of(&self, opener: DyadPtr) -> Option<DyadPtr> {
        // What a test writes for a `(` that identities/scope.logos reads itself:
        // stand-in for #1270.
        #[cfg(test)]
        if self.cx.in_logos.as_deref().is_some_and(|word| word.opens(opener)) {
            return Some(self.types.close_);
        }
        self.types.brackets().into_iter().find(|&(open, _)| open == opener).map(|(_, close)| close)
    }

    pub(super) fn is_closer(&self, id: DyadPtr) -> bool {
        self.types.brackets().into_iter().any(|(_, close)| close == id)
    }

    pub(super) fn is_opener(&self, id: DyadPtr) -> bool {
        self.closer_of(id).is_some()
    }

    /// One spelling at the cursor, a declared name or a fresh run, never a
    /// bracket, the separator, a quote or the comment mark: a fresh name is
    /// not yet in the index, and a member resolves in its owner's scope, not here.
    pub(super) fn lex_spelling(&mut self) -> Option<(usize, usize)> {
        self.lex_spelling_fresh().map(|(start, len, _)| (start, len))
    }

    /// `lex_spelling` keeping whether the spelling is fresh: what a position
    /// that may hold a declaration or a use, `for`'s first cell, decides by.
    pub(super) fn lex_spelling_fresh(&mut self) -> Option<(usize, usize, bool)> {
        fn no_spelling(text: &str) -> bool {
            matches!(
                text.as_bytes().first(),
                Some(b'(' | b')' | b'[' | b']' | b'{' | b'}' | b',' | b'#') | None
            ) || text.starts_with('«')
        }
        if self.cx.feed.is_some() {
            let i = self.feed_index()?;
            if no_spelling(self.cx.feed.as_ref()?.cells[i].spelling()) {
                return None;
            }
            let cell = self.feed_take()?;
            return Some((cell.start, cell.len, cell.is_fresh(self.types)));
        }
        self.skip_whitespace();
        let source = self.cx.source;
        let start = self.cx.pos;
        let rest = source.get(start..)?;
        if no_spelling(rest) {
            return None;
        }
        let left = if self.cx.member_asleep { Left::Member } else { self.left_in_source(start) };
        let (r, _) = token(&self.cx.scopes, self.trie, rest, true, left, true).ok()?;
        self.cx.pos = start + r.matched;
        Some((start, r.matched, r.fresh))
    }

    pub(crate) fn expect_close(&mut self) -> Result<(), ParseError> {
        self.take_closer(self.types.open_)
    }

    /// Where every bracket ends, built or not: the closer of `opener` at the cursor is
    /// consumed; a closer of another bracket, or the end of the text, is `UnclosedBracket`
    /// with the cursor left on it.
    pub(super) fn take_closer(&mut self, opener: DyadPtr) -> Result<(), ParseError> {
        let closer = self.closer_of(opener);
        if self.cx.feed.is_some() {
            return if closer.is_some_and(|c| self.consume_token(c)) {
                Ok(())
            } else {
                Err(ParseError::UnclosedBracket)
            };
        }
        self.skip_whitespace();
        let source = self.cx.source;
        if self.cx.pos >= source.len() {
            return Err(ParseError::UnclosedBracket);
        }
        let start = self.cx.pos;
        let r = self.token_at(start, false)?;
        if Some(r.identity) == closer {
            self.cx.pos = start + r.matched;
            Ok(())
        } else {
            Err(ParseError::UnclosedBracket)
        }
    }

    /// The bracket `opener` opened just behind the cursor, read past its closer and built
    /// by nothing: token by token through the one door, a quote or a `#` comment being one
    /// token and an inner bracket read the same way. Gives where the closer stood.
    pub(super) fn skip_bracket(&mut self, opener: DyadPtr) -> Result<usize, ParseError> {
        // Past the whitespace, so a walk's own nested brackets are kept under the key their
        // readers look up.
        self.skip_whitespace();
        let from = self.cx.pos;
        if let Some(pair) = self.kept_pair(from, opener) {
            self.cx.pos = pair.end;
            return Ok(pair.closer);
        }
        self.check_stack()?;
        let walked = (crate::regex_trie::cut_changes(), self.cx.pairs.dropped);
        let mut chain = Vec::new();
        let closer = loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if at >= self.cx.source.len() {
                return Err(ParseError::UnclosedBracket);
            }
            let start = self.start_at(at)?;
            if walked.0.is_some() {
                chain.push((at, start));
            }
            let Some(id) = start.bracket else {
                self.cx.pos += start.len;
                continue;
            };
            if self.is_closer(id) {
                self.take_closer(opener)?;
                break at;
            }
            self.cx.pos += start.len;
            self.skip_bracket(id)?;
        };
        if walked.0.is_some() && walked == (crate::regex_trie::cut_changes(), self.cx.pairs.dropped)
        {
            let cut = self.cx.source.len();
            let pairs = &mut self.cx.pairs;
            for (at, start) in chain {
                pairs.add(cut, at, start);
            }
            pairs.kept.insert((cut, from, opener), Pair { closer, end: self.cx.pos });
        }
        Ok(closer)
    }

    /// The token at the cursor, read past with its bracket if it opens one; `false` at the end of
    /// a line.
    pub(super) fn skip_word(&mut self) -> Result<bool, ParseError> {
        let next = self.next_identity();
        if self.cx.pos >= self.cx.source.len()
            || next.is_some_and(|id| id == self.types.sep_ || self.is_closer(id))
        {
            return Ok(false);
        }
        let start = self.start_at(self.cx.pos)?;
        self.cx.pos += start.len;
        if let Some(id) = start.bracket {
            self.skip_bracket(id)?;
        }
        Ok(true)
    }

    /// The words from the cursor to the end of a line, each bracket as its opener and no comment
    /// among them; `None` for a spelling no identity has.
    pub(super) fn words_left(&mut self) -> Result<Vec<Option<DyadPtr>>, ParseError> {
        let mut words = Vec::new();
        loop {
            let word = self.next_identity();
            if !self.skip_word()? {
                return Ok(words);
            }
            if word != Some(self.types.hash_) {
                words.push(word);
            }
        }
    }

    /// The token at `at` as a walk keeps it.
    fn start_at(&mut self, at: usize) -> Result<Start, ParseError> {
        let r = self.token_at(at, true)?;
        #[cfg(test)]
        PAIRING_STEPS.with(|n| n.set(n.get() + 1));
        let id = r.identity;
        let bracket = self.types.is_bracket(id).then_some(id);
        Ok(Start { len: r.matched, bracket })
    }

    /// The pair kept for the bracket `opener` whose interior starts at `from`, each start in it a
    /// change may cut otherwise lexed again first.
    fn kept_pair(&mut self, from: usize, opener: DyadPtr) -> Option<Pair> {
        if !self.cx.pairs.read_changes() {
            return None;
        }
        let cut = self.cx.source.len();
        let pair = *self.cx.pairs.kept.get(&(cut, from, opener))?;
        let pos = self.cx.pos;
        while let Some(&(_, at)) = self.cx.pairs.moved.range((cut, from)..(cut, pair.end)).next() {
            if !self.lex_again(cut, at) {
                // A token that failed to lex may have moved the position to report it at.
                self.cx.pos = pos;
                self.cx.pairs.drop_all();
                return None;
            }
        }
        Some(pair)
    }

    /// Lexes the start `at` again, and the text after it until a start lexed before: `false` when
    /// a bracket's token is no longer what it was, which moves the pairs.
    fn lex_again(&mut self, cut: usize, at: usize) -> bool {
        self.cx.pairs.moved.remove(&(cut, at));
        let Some(&was) = self.cx.pairs.starts.get(&(cut, at)) else {
            return true;
        };
        let Ok(now) = self.start_at(at) else {
            return false;
        };
        self.cx.pairs.add(cut, at, now);
        if now == was {
            return true;
        }
        if was.bracket.is_some() || now.bracket.is_some() {
            return false;
        }
        let source = self.cx.source;
        let bytes = source.as_bytes();
        let past_space =
            |at: usize| at + bytes[at..].iter().take_while(|b| b.is_ascii_whitespace()).count();
        let (mut last, mut next) = (at, past_space(at + now.len));
        loop {
            let passed: Vec<usize> = self
                .cx
                .pairs
                .starts
                .range((cut, last + 1)..(cut, next))
                .map(|(&(_, p), _)| p)
                .collect();
            for p in passed {
                if self.cx.pairs.remove(cut, p).is_some_and(|s| s.bracket.is_some()) {
                    return false;
                }
            }
            if self.cx.pairs.starts.contains_key(&(cut, next)) {
                return true;
            }
            if next >= bytes.len() {
                return false;
            }
            let Ok(start) = self.start_at(next) else {
                return false;
            };
            if start.bracket.is_some() {
                return false;
            }
            self.cx.pairs.add(cut, next, start);
            (last, next) = (next, past_space(next + start.len));
        }
    }

    /// After a `( … )` held unbuilt, the `-> T ( … )` that continues it, read past and built by
    /// nothing: a function's return type and body, which its `fn` takes with its parameters. A
    /// return type takes no bracket, so the body is the first `(` after a lexeme of it, one
    /// standing first being part of it (›Inside a right-side read, a `(` after a node that is not
    /// yet an operand belongs to that node‹ [[R268]]). With no arrow the cursor stays where it
    /// stood; with no body before the segment ends, it stays there too unless the bracket is a
    /// `fn`'s `signature`, which then ends with its return type.
    pub(super) fn skip_return_and_body(&mut self, signature: bool) -> Result<(), ParseError> {
        let after = self.cx.pos;
        self.skip_whitespace();
        let at = self.cx.pos;
        let arrow = (at < self.cx.source.len())
            .then(|| self.token_at(at, true).ok())
            .flatten()
            .filter(|r| r.identity == self.types.arrow_);
        let Some(arrow) = arrow else {
            self.cx.pos = after;
            return Ok(());
        };
        self.cx.pos += arrow.matched;
        let mut typed = None;
        loop {
            self.skip_whitespace();
            let at = self.cx.pos;
            if at >= self.cx.source.len() {
                break;
            }
            let r = self.token_at(at, true)?;
            if r.identity == self.types.sep_ || self.is_closer(r.identity) {
                break;
            }
            self.cx.pos += r.matched;
            if r.identity == self.types.open_ && typed.is_some() {
                self.skip_bracket(r.identity)?;
                return Ok(());
            }
            if self.closer_of(r.identity).is_some() {
                self.skip_bracket(r.identity)?;
            }
            typed = Some(self.cx.pos);
        }
        self.cx.pos = typed.filter(|_| signature).unwrap_or(after);
        Ok(())
    }

    pub(super) fn consume_else(&mut self) -> bool {
        self.consume_token(self.types.else_)
    }

    pub(super) fn expect_arrow(&mut self) -> Result<(), ParseError> {
        if self.consume_token(self.types.arrow_) {
            Ok(())
        } else {
            Err(ParseError::ExpectedArrow)
        }
    }
}
