// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What Rust keeps beside a text that identities/scope.logos reads, for the words on it whose
//! `parse` is still Rust's: the scope each `(` opened, whose lines run before a point that needs
//! them, and the call that runs one such `parse` over the word and its neighbours (›An identity
//! whose work is still done in Rust is written in Logos and calls Rust over the C ABI‹ [[R410]]).

use super::*;
use crate::dyad;
use crate::run::RunError;

/// What identities/scope.logos asks of Rust.
#[derive(Clone, Copy)]
pub(crate) enum LogosStep {
    /// `scope` starts to read the listed text `number` at `byte`. It stands at `place` on the tape
    /// `lines`, before whose place `ran` all has run already.
    Opens { scope: DyadPtr, number: u32, byte: u32, lines: *mut (), place: i32, ran: *mut i32 },
    /// The innermost scope has finished `line`.
    Line(DyadPtr),
    /// `scope` has read its last line.
    Ends(DyadPtr),
    /// `scope` is left, whether or not it read its last line.
    Leaves(DyadPtr),
    /// `word` has its turn.
    Word { word: DyadPtr, beside: *mut Beside },
    /// Whether this dyad is no place of type `type` or `dyad` that holds nothing yet, once the
    /// lines before it have run.
    Holds(DyadPtr),
    /// What this dyad runs in its turn ([`Parser::run_by`]).
    RunBy(DyadPtr),
    /// What this dyad gives where it is a bracket whose value wakes a `parse`, else `void`.
    BracketWakes(DyadPtr),
    /// The next word of the line that stands for something else since the last `parse`.
    Stands(*mut Stands),
}

const NO_SCOPE: ParseError = ParseError::Run(RunError::NoLogosScope);

/// How many words on each side of its own a `parse` is handed.
const SIDE: usize = 2;

/// `_beside` of identities/parse_tape.logos, field for field: the words beside the one whose turn
/// it is, the nearer first and a dyad of type `void` where none stands, and what its `parse` made of them.
#[repr(C)]
pub(crate) struct Beside {
    left: [DyadPtr; SIDE],
    right: [DyadPtr; SIDE],
    /// Where the text goes on after them, -1 where the line has been read to its end. The `parse`
    /// moves it past what it read there.
    byte: i64,
    node: DyadPtr,
    /// Whether the word still stands on the tape, and whether it is parsed.
    stands: u64,
    parsed: u64,
    took_left: u64,
    took_right: u64,
    /// The tape in Logos, and the places on it of the word and of those right of it.
    lines: *mut (),
    place: i32,
    right_places: [i32; SIDE],
    /// Before which place all has run already.
    ran: i32,
    /// How many other words stand for something else now, each a [`Stands`].
    others: u64,
}

/// `_stands` of identities/parse_tape.logos, field for field: what the word at `place` stands for
/// now, and whether it is parsed.
#[repr(C)]
pub(crate) struct Stands {
    node: DyadPtr,
    place: i32,
    parsed: u32,
}

/// The word a `parse` runs for, or a scope opens at, on the line identities/scope.logos reads, for a
/// point where what stands before it runs first ([`Parser::run_before`]).
pub(super) struct WordOnLine {
    lines: *mut (),
    place: i32,
    ran: i32,
    /// The words beside it on its tape, the nearest left of it first, then those right of it.
    others: Vec<OnLine>,
    lefts: usize,
    /// Whether every word left of it that may still run stands on its tape.
    whole: bool,
    /// Where the line begins, until its brackets are looked through ([`Parser::cut_at`]).
    cuts_from: Option<usize>,
    words: Words,
}

impl WordOnLine {
    /// `others` as the field, the first `lefts` of them left of the word.
    fn new((lines, place, ran): (*mut (), i32, i32), others: Vec<OnLine>, lefts: usize) -> Self {
        let words = Words::default();
        WordOnLine { lines, place, ran, others, lefts, whole: false, cuts_from: None, words }
    }

    #[cfg(test)]
    pub(super) fn opens(&self, word: DyadPtr) -> bool {
        self.words.opener == Some(word)
    }
}

/// A word beside the one whose turn it is: its handle on the tape in Rust, its place on the one in
/// Logos once that is known, whether all it does ran before, and the cell it was given as.
struct OnLine {
    handle: usize,
    place: Option<i32>,
    ran: bool,
    given: Cell,
}

/// A text identities/scope.logos reads.
pub(super) struct LogosText<'a> {
    /// The parse of the text, `None` while a step of it runs; its scopes stand on those of the
    /// parse that runs the reader, so a word read there finds their names.
    cx: Option<Context<'a>>,
    /// The scopes open in it, innermost last.
    open: Vec<LogosScope>,
    /// The byte its words are checked up to ([`Parser::check_words`]).
    checked: usize,
    words: Words,
    /// What identities/scope.logos has still to write on its line, the last first.
    stands: Vec<Stands>,
}

/// The words of a [`LogosText`].
#[derive(Default)]
struct Words {
    /// Which listed text holds them.
    number: u32,
    /// Each node Rust built in it, and each scope read in it, with each place it stands at.
    built: HashMap<DyadPtr, Vec<BuiltCell>>,
    /// The word that starts the text's outermost scope, which starts every other one that
    /// identities/scope.logos reads itself: stand-in for #1270.
    #[cfg(test)]
    opener: Option<DyadPtr>,
}

impl Words {
    fn keep(&mut self, node: DyadPtr, built: BuiltCell) {
        let places = self.built.entry(node).or_default();
        places.retain(|other| other.cell.start != built.cell.start);
        places.push(built);
    }

    /// `node` as it was built, where `near` says how far from the place asked about a cell stands,
    /// `None` for one that cannot be meant.
    fn built(
        &mut self,
        node: DyadPtr,
        near: impl Fn(&Cell) -> Option<usize>,
    ) -> Option<&mut BuiltCell> {
        let far = |built: &&mut BuiltCell| near(&built.cell).unwrap_or(usize::MAX);
        self.built.get_mut(&node)?.iter_mut().min_by_key(far)
    }
}

/// A cell of a [`LogosText`] as Rust left it, for the word or the line that takes it.
struct BuiltCell {
    cell: Cell,
    /// What the bracket it closed held back for the line it stands in, as [`Context`] has it: a word
    /// whose `parse` is written in Logos takes a bracket as data, so nothing of it is refused there.
    held_back: Vec<(DyadPtr, usize, ParseError)>,
}

impl From<Cell> for BuiltCell {
    fn from(cell: Cell) -> Self {
        BuiltCell { cell, held_back: Vec::new() }
    }
}

/// An open scope of a [`LogosText`].
struct LogosScope {
    /// The dyad identities/scope.logos reads it into, and the scope node Rust keeps its lines in.
    scope: DyadPtr,
    block: DyadPtr,
    opener: Cell,
    line: LogosLine,
    tail: Option<Cell>,
}

/// The line a [`LogosScope`] reads.
struct LogosLine {
    /// Where its text begins, and what the parse held back before it.
    from: usize,
    held: (usize, usize),
    /// How many comments stand before its first word.
    leads: usize,
    /// Between which bytes the words stand that have not had their turn, by their identity: of
    /// several of one identity the driver picks the first, or the last where they group `right`.
    turns: HashMap<DyadPtr, (usize, usize)>,
    cuts_from: Option<usize>,
}

impl LogosLine {
    fn new(cx: &Context, from: usize) -> Self {
        let held = (cx.held_back.len(), cx.held_unknown.len());
        LogosLine { from, held, leads: 0, turns: HashMap::new(), cuts_from: Some(from) }
    }
}

/// Drives the parse of the text at the top of [`Parser::logos_texts`] as a sub-parse of the reader's,
/// in the program's frame, where its lines run: the reader's frames are set aside, and put back by
/// return or by unwinding.
struct TextHost<'p, 'a> {
    parser: &'p mut Parser<'a>,
    text: Option<LogosText<'a>>,
    frames: crate::run::SetAside,
}

impl<'p, 'a> TextHost<'p, 'a> {
    /// `None` where no text is being read.
    fn new(parser: &'p mut Parser<'a>) -> Option<Self> {
        let mut text = parser.logos_texts.pop()?;
        let mut cx = text.cx.take().expect("taken only while a step runs");
        std::mem::swap(&mut cx.scopes, &mut parser.cx.scopes);
        parser.outer.push(std::mem::replace(&mut parser.cx, cx));
        let frames = parser.rt.set_aside_frames(1);
        Some(TextHost { parser, text: Some(text), frames })
    }

    fn split(&mut self) -> (&mut Parser<'a>, &mut LogosText<'a>) {
        (self.parser, self.text.as_mut().expect("taken only by the drop"))
    }
}

impl Drop for TextHost<'_, '_> {
    fn drop(&mut self) {
        let parser = &mut *self.parser;
        parser.rt.restore_frames(&mut self.frames);
        let mut text = self.text.take().expect("set by `new`");
        let reader = parser.outer.pop().expect("pushed by `new`");
        let mut cx = std::mem::replace(&mut parser.cx, reader);
        std::mem::swap(&mut cx.scopes, &mut parser.cx.scopes);
        text.cx = Some(cx);
        parser.logos_texts.push(text);
    }
}

impl<'a> Parser<'a> {
    /// The runtime's way back into the parser running it: a step of identities/scope.logos.
    ///
    /// # Safety
    /// As `mint_host`; the nodes of `step` must be dyads from the store, and its `beside` a live
    /// [`Beside`] of such nodes.
    pub(super) unsafe fn logos_step_host(
        parser: *mut (),
        step: LogosStep,
    ) -> Result<i64, RunError> {
        let refused = |e: ParseError| RunError::Parse(Box::new(e));
        // SAFETY: the caller's contract.
        let done = unsafe {
            let p = &mut *parser.cast::<Self>();
            match step {
                LogosStep::Opens { scope, number, byte, lines, place, ran } => {
                    let mut on_line = (lines, place, ran.read_unaligned());
                    let others = p.open_in_logos(scope, number, byte as usize, &mut on_line);
                    ran.write_unaligned(on_line.2);
                    return others.map(|others| others as i64).map_err(refused);
                }
                LogosStep::Line(line) => p.in_text(|p, text| p.line_in_logos(text, line)),
                LogosStep::Ends(scope) => p.end_in_logos(scope),
                LogosStep::Leaves(scope) => {
                    p.leave_in_logos(scope);
                    Ok(())
                }
                LogosStep::Word { word, beside } => {
                    // A place in a Logos frame is no more aligned than its fields ask.
                    let mut words = beside.read_unaligned();
                    let ran = p.in_text(|p, text| p.word_in_logos(text, word, &mut words));
                    beside.write_unaligned(words);
                    ran
                }
                // A word is asked about outside a text too, as a tape alone is read.
                LogosStep::Holds(d) => {
                    let holds = match p.logos_texts.is_empty() {
                        true => Ok(p.holds_now(d)),
                        false => p.in_text(|p, _| {
                            if p.is_box(p.types.through(d)) {
                                p.drain()?;
                            }
                            Ok(p.holds_now(d))
                        }),
                    };
                    return holds.map(i64::from).map_err(refused);
                }
                LogosStep::RunBy(d) => {
                    let by = match p.logos_texts.is_empty() {
                        true => Ok(p.run_by(d)),
                        false => p.in_text(|p, _| Ok(p.run_by(d))),
                    };
                    return by.map(|by| by as i64).map_err(refused);
                }
                LogosStep::BracketWakes(d) => {
                    let value = p.in_text(|p, text| Ok(p.bracket_wakes(text, d)));
                    return value.map(|value| value as i64).map_err(refused);
                }
                LogosStep::Stands(stands) => {
                    let next = p.logos_texts.last_mut().and_then(|text| text.stands.pop());
                    next.map(|next| stands.write_unaligned(next)).ok_or(NO_SCOPE)
                }
            }
        };
        done.map(|()| 0).map_err(refused)
    }

    /// `f` in the parse of the text being read.
    fn in_text<R>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut LogosText<'a>) -> Result<R, ParseError>,
    ) -> Result<R, ParseError> {
        let mut host = TextHost::new(self).ok_or(NO_SCOPE)?;
        let (parser, text) = host.split();
        f(parser, text)
    }

    /// `scope` opens, once what stands left of it has run where a point inside it needs that. Gives
    /// how many words there stand for something else now, each a [`Stands`]. `on_line` holds the
    /// tape and the place `scope` stands at, and before which place all has run.
    ///
    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn open_in_logos(
        &mut self,
        scope: DyadPtr,
        number: u32,
        byte: usize,
        on_line: &mut (*mut (), i32, i32),
    ) -> Result<usize, ParseError> {
        if self.logos_texts.last().is_none_or(|text| text.words.number != number) {
            let listed = self.rt.store.listed.get(number as usize);
            let source: &'a str =
                listed.ok_or(ParseError::Run(RunError::NoSuchText(number)))?.text();
            let cx = Some(Context::nested(&self.cx, source, ScopeStack::new()));
            let words = Words { number, ..Words::default() };
            let (open, stands) = (Vec::new(), Vec::new());
            self.logos_texts.push(LogosText { cx, open, checked: byte, words, stands });
        }
        self.in_text(|p, text| {
            p.check_words(text)?;
            let opener = p.listed(&text.words).last_before(byte + 1).ok_or(NO_SCOPE)?;
            #[cfg(test)]
            if text.open.is_empty() {
                text.words.opener = Some(p.cell_identity(&opener));
            }
            if !text.open.is_empty() {
                p.cx.pos = byte;
                p.run_left_of_scope(text, opener, on_line)?;
            }
            let block = p.open_scope();
            p.cx.open.push(OpenScope::bracket(block));
            let line = LogosLine::new(&p.cx, byte);
            text.open.push(LogosScope { scope, block, opener, line, tail: None });
            Ok(text.stands.len())
        })
    }

    /// What stands left of the scope `opener` starts runs where the scope holds a point where the
    /// parse needs a value, as before a bracket Rust reads ([`Self::cut_at`]).
    fn run_left_of_scope(
        &mut self,
        text: &mut LogosText<'a>,
        opener: Cell,
        on_line: &mut (*mut (), i32, i32),
    ) -> Result<(), ParseError> {
        let mut tape = ParsingTape::new();
        tape.origin = Some(self.cx.origin.clone());
        tape.push(opener);
        let word = WordOnLine::new(*on_line, Vec::new(), 0);
        let word =
            self.on_its_line(text, &mut tape, word, |p, tape| p.cut_at(tape, opener.start))?;
        on_line.2 = word.ran;
        text.stands = self.stand_now(&mut text.words, &tape, &word.others);
        Ok(())
    }

    /// `f` over `tape`, which holds `word` and some of the words beside it on the innermost open
    /// scope's line.
    fn on_its_line(
        &mut self,
        text: &mut LogosText<'a>,
        tape: &mut ParsingTape,
        mut word: WordOnLine,
        f: impl FnOnce(&mut Self, &mut ParsingTape) -> Result<(), ParseError>,
    ) -> Result<WordOnLine, ParseError> {
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        (word.cuts_from, word.words) = (open.line.cuts_from, std::mem::take(&mut text.words));
        let outer = std::mem::replace(&mut self.cx.line_tape, std::ptr::from_ref(&*tape));
        let outer_word = self.cx.in_logos.replace(Box::new(word));
        let done = f(self, tape);
        self.cx.line_tape = outer;
        let word = std::mem::replace(&mut self.cx.in_logos, outer_word);
        let mut word = *word.expect("a reader puts back what it takes");
        (open.line.cuts_from, text.words) = (word.cuts_from, std::mem::take(&mut word.words));
        done.map(|()| word)
    }

    /// # Safety
    /// `line` must be a dyad from the store.
    unsafe fn line_in_logos(
        &mut self,
        text: &mut LogosText<'a>,
        line: DyadPtr,
    ) -> Result<(), ParseError> {
        self.check_words(text)?;
        let read_to = self.listed(&text.words).last_before(usize::MAX);
        let line = if line == self.types.void_ {
            // As the driver in Rust ends a line its words took whole.
            self.cx.open.last_mut().ok_or(NO_SCOPE)?.runs.clear();
            None
        } else {
            // SAFETY: the caller's contract.
            let cell = unsafe {
                let at = self.cx.pos;
                self.cell_in_logos(&mut text.words, line, at, |cell| at.checked_sub(cell.end()))
            };
            let cell = self.reduced(cell)?;
            // SAFETY: as above.
            unsafe { self.fill_if_sibling_write(cell.value(self.types)) };
            Some(cell)
        };
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        let prose = std::mem::take(&mut self.cx.open.last_mut().ok_or(NO_SCOPE)?.prose);
        // SAFETY: a comment is a node from the store.
        let mut prose = prose.into_iter().map(|d| unsafe { Cell::built(d) });
        let before: Vec<Cell> = prose.by_ref().take(open.line.leads).collect();
        let lines = before.into_iter().chain(line).chain(prose);
        for line in lines {
            self.pend_line(line.value(self.types));
            // SAFETY: as above.
            open.tail = unsafe { self.line_read(line, open.line.held, open.line.from) }?;
        }
        open.line = LogosLine::new(&self.cx, read_to.map_or(self.cx.pos, |ended| ended.end()));
        Ok(())
    }

    /// # Safety
    /// `scope` must be a dyad from the store.
    unsafe fn end_in_logos(&mut self, scope: DyadPtr) -> Result<(), ParseError> {
        let outermost = self.in_text(|p, text| {
            p.check_fallible_names_read()?;
            let open = text.open.pop().ok_or(NO_SCOPE)?;
            let held = p.cx.held_back.len();
            // SAFETY: `block` is the innermost open block, and `tail` its last line.
            let (_, cell) =
                unsafe { p.end_block(open.block, bodies::BlockValue::Used, true, open.tail) }?;
            let cell = open.opener.bracket_over(&cell);
            if !text.open.is_empty() {
                p.note_runs(&cell);
            }
            let held_back = p.cx.held_back.split_off(held);
            #[cfg(test)]
            if text.open.is_empty() {
                let refused = held_back.first().map(|(_, _, e)| e.clone());
                LAST_READ.set(Some((cell.node(), refused)));
            }
            text.words.keep(scope, BuiltCell { cell, held_back });
            Ok(text.open.is_empty())
        })?;
        if outermost {
            self.end_logos_text();
        }
        Ok(())
    }

    /// Every scope open in `scope`, and `scope` itself, is left where it is still open, by an
    /// error: what its lines made ends.
    fn leave_in_logos(&mut self, scope: DyadPtr) {
        let left = self.in_text(|p, text| {
            if let Some(at) = text.open.iter().position(|open| open.scope == scope) {
                for _ in text.open.drain(at..) {
                    p.leave_block();
                }
            }
            Ok(text.open.is_empty())
        });
        if left.unwrap_or(false) {
            self.end_logos_text();
        }
    }

    /// The text being read has no open scope left: what its lines still stand for goes to the line
    /// that read it.
    fn end_logos_text(&mut self) {
        if let Some(cx) = self.logos_texts.pop().and_then(|text| text.cx) {
            self.leave_context(cx);
        }
    }

    /// The comment `node`, just lexed in the listed text `number`, goes to the scope open there, so
    /// no word beside it meets it; `false` where none is open.
    pub(super) fn comment_in_logos(&mut self, number: u32, node: DyadPtr) -> bool {
        let text = self.logos_texts.last_mut().filter(|text| text.words.number == number);
        let Some(LogosText { cx: Some(cx), open, .. }) = text else { return false };
        let (Some(open), Some(scope)) = (open.last_mut(), cx.open.last_mut()) else { return false };
        scope.prose.push(node);
        let listed = &self.rt.store.listed[number as usize];
        if listed.between(open.line.from, usize::MAX).next().is_none() {
            open.line.leads = scope.prose.len();
        }
        true
    }

    /// Whether `d` is no place of type `type` or `dyad` that holds nothing now.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn holds_now(&self, d: DyadPtr) -> bool {
        // SAFETY: the caller's contract.
        let named = unsafe { self.types.through(d) };
        !self.is_box(named) || self.settled_type(named) != named
    }

    /// What the word `d` runs in its turn, as the driver built in Rust sees it: a function's
    /// signature, or the type of a value where that fills `parse`, and `d` for any other word.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn run_by(&self, d: DyadPtr) -> DyadPtr {
        let id = self.word_identity(d);
        // SAFETY: the caller's contract.
        unsafe {
            if self.identity_head(id).is_some() || self.ctor_of(id).is_none() {
                return d;
            }
            self.awake_type(id).or_else(|| self.signature_of(id)).unwrap_or(d)
        }
    }

    /// The value of `d`, a bracket nothing took, unbuilt again where it wakes a `parse`, as the end
    /// of a segment finds one in the driver built in Rust; `void` for any other dyad.
    ///
    /// # Safety
    /// `d` must be a dyad from the store.
    unsafe fn bracket_wakes(&mut self, text: &mut LogosText<'a>, d: DyadPtr) -> DyadPtr {
        let built = text.words.built(d, |cell| Some(cell.start));
        let bracket = built.map(|built| built.cell).filter(|cell| cell.bracket);
        let Some(mut cell) = bracket.filter(|cell| self.wakes(self.cell_identity(cell), true))
        else {
            return self.types.void_;
        };
        let value = cell.value(self.types);
        cell.set_node(value);
        cell.bracket = false;
        cell.constructed = false;
        text.words.keep(value, cell.into());
        value
    }

    /// What the driver dispatches on for the word `d`, as it stands on the tape.
    fn word_identity(&self, d: DyadPtr) -> DyadPtr {
        // SAFETY: `d` is a dyad from the store, and the source outlives the cell.
        self.cell_identity(&unsafe { Cell::lexed(d, self.cx.source, 0, 0) })
    }

    /// The `parse` of `word`, run over it and the words `beside` it on a tape of their own, which
    /// reads on in the text where it asks for more.
    ///
    /// # Safety
    /// `word` and the nodes of `beside` must be dyads from the store.
    unsafe fn word_in_logos(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
        beside: &mut Beside,
    ) -> Result<(), ParseError> {
        use crate::identities::meta::prec;
        self.check_words(text)?;
        let types = self.types;
        let id = self.word_identity(word);
        let construct = self.ctor_of(id).ok_or(ParseError::Run(RunError::NoParser))?;
        // SAFETY: the caller's contract.
        let stands = |d: &&DyadPtr| unsafe { dyad::ty(**d) } != types.void_;
        let near = |side: &[DyadPtr; SIDE]| side.iter().take_while(stands).count();
        let (lefts, rights) = (near(&beside.left), near(&beside.right));
        let reads_on = usize::try_from(beside.byte).ok();

        let own = self.own_word(text, word, id, reads_on.filter(|_| rights == 0))?;
        let mut tape = ParsingTape::new();
        tape.origin = Some(self.cx.origin.clone());
        let (mut given_left, mut at) = (Vec::new(), own.start);
        for &d in &beside.left[..lefts] {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_before(&mut text.words, d, at) };
            at = cell.start;
            given_left.push(cell);
        }
        for cell in given_left.into_iter().rev() {
            tape.push(cell);
        }
        tape.push(own);
        let center = tape.mark().expect("pushed above");
        let mut at = own.end();
        for &d in &beside.right[..rights] {
            // SAFETY: the caller's contract.
            let cell = unsafe { self.cell_after(&mut text.words, d, at) };
            at = cell.end();
            tape.push(cell);
        }
        tape.center_on(center);
        let given: Vec<OnLine> = tape
            .iter()
            .map(|(handle, cell)| OnLine { handle, place: None, ran: false, given: *cell })
            .collect();
        self.cx.pos = reads_on.unwrap_or_else(|| {
            let last = self.listed(&text.words).last_before(usize::MAX);
            last.map_or(at, |ended| ended.start)
        });

        if self.declared_name(&own, tape.at(1)) {
            // It waits as it was lexed for the `:=` that declares its spelling again.
            (beside.stands, beside.parsed) = (1, 1);
            return Ok(());
        }
        let discovery = self.precedence_of_cell(id) >= prec::OPEN;
        let mut others = given;
        let mut rights = others.split_off(lefts);
        rights.remove(0);
        others.reverse();
        for (right, place) in rights.iter_mut().zip(beside.right_places) {
            right.place = Some(place);
        }
        others.append(&mut rights);
        let on_line = WordOnLine::new((beside.lines, beside.place, beside.ran), others, lefts);
        let on_line = self.on_its_line(text, &mut tape, on_line, |p, tape| {
            if p.is_opener(id) {
                p.cut_at(tape, own.start)?;
            }
            p.run_ctor(construct, id, tape, discovery)
        })?;
        let WordOnLine { ran, others, lefts, .. } = on_line;

        beside.ran = ran;
        let gone = |side: &[OnLine]| side.iter().filter(|o| !tape.holds(o.handle)).count() as u64;
        beside.took_left = gone(&others[..lefts]);
        beside.took_right = gone(&others[lefts..]);
        // A word it read and left standing is read again where it stands.
        let given = |n| n == center || others.iter().any(|o| o.handle == n);
        let unread = tape.iter().find(|&(n, _)| !given(n)).map(|(_, c)| c.start);
        text.stands = self.stand_now(&mut text.words, &tape, &others);
        beside.others = text.stands.len() as u64;
        let after = unread.unwrap_or(self.cx.pos);
        let cell = tape.cell_at_mark(Some(center)).copied();
        beside.stands = u64::from(cell.is_some());
        if let Some(cell) = cell {
            beside.node = cell.node();
            beside.parsed = u64::from(cell.constructed);
            if cell.node() != word || cell.constructed {
                self.keep_standing(&mut text.words, own, cell);
            }
        }
        #[cfg(test)]
        if let Some(from) = reads_on {
            READ_BY.with_borrow_mut(|read| {
                let words = |from: usize, to| self.cx.source[from..to].to_string();
                read.push((words(own.start, own.end()), words(from.min(after), after)));
            });
        }
        if reads_on.is_some() {
            beside.byte = after as i64;
            let stood = cell.or_else(|| tape.at(-1).copied());
            let listed = &mut self.rt.store.listed[text.words.number as usize];
            listed.goes_on(types, stood.as_ref(), after);
        }
        Ok(())
    }

    /// The words identities/scope.logos has lexed since the last step are lexed as any other
    /// ([`Self::word_lexed`]).
    fn check_words(&mut self, text: &mut LogosText<'a>) -> Result<(), ParseError> {
        let listed = self.listed(&text.words);
        let before = listed.last_before(text.checked + 1);
        let words: Vec<Cell> = listed.between(text.checked, usize::MAX).collect();
        let Some(last) = words.last() else { return Ok(()) };
        text.checked = last.end();
        let at = self.cx.pos;
        let mut before = before;
        for cell in words {
            self.cx.pos = cell.end();
            self.word_lexed(cell, before.replace(cell), None)?;
        }
        self.cx.pos = at;
        Ok(())
    }

    fn listed(&self, words: &Words) -> &ListedText {
        &self.rt.store.listed[words.number as usize]
    }

    /// The other words of a line that a `parse` which ran on `tape` left standing for something
    /// else, each noted in `words` as it stands now.
    fn stand_now(
        &mut self,
        words: &mut Words,
        tape: &ParsingTape,
        others: &[OnLine],
    ) -> Vec<Stands> {
        let mut stand = Vec::new();
        for other in others.iter().filter(|o| tape.holds(o.handle)) {
            let (was, cell) = (other.given, *tape.cell_of(other.handle));
            let Some(place) = other.place else { continue };
            if (cell.node(), cell.constructed) == (was.node(), was.constructed) {
                continue;
            }
            self.keep_standing(words, was, cell);
            let parsed = u32::from(cell.constructed);
            stand.push(Stands { node: cell.node(), place, parsed });
        }
        stand
    }

    /// `cell`, which stands now where `was` did, for the word that takes it: in the place of the
    /// text's own word too, since another word of its node may stand unchanged elsewhere.
    fn keep_standing(&mut self, words: &mut Words, was: Cell, cell: Cell) {
        let listed = &mut self.rt.store.listed[words.number as usize];
        if listed.last_before(was.end() + 1) == Some(was) {
            listed.note_read(cell);
        }
        words.keep(cell.node(), cell.into());
    }

    /// Whether `tape` holds a word of a line identities/scope.logos reads, and those beside it.
    fn on_line(&self, tape: &ParsingTape) -> Option<&WordOnLine> {
        let line = std::ptr::eq(tape, self.cx.line_tape);
        self.cx.in_logos.as_deref().filter(|_| line)
    }

    /// The words that stand left of those on `tape` on the line identities/scope.logos reads, put
    /// before them, up to the first one before which all has run: that one too, for what stands
    /// beside it.
    pub(super) fn read_line_before(&mut self, tape: &mut ParsingTape) -> Result<(), ParseError> {
        if self.on_line(tape).is_none_or(|word| word.whole) {
            return Ok(());
        }
        let mut word = self.cx.in_logos.take().expect("seen above");
        let read = self.read_left_of(&mut word, tape);
        word.whole = read.is_ok();
        self.cx.in_logos = Some(word);
        read
    }

    fn read_left_of(
        &mut self,
        word: &mut WordOnLine,
        tape: &mut ParsingTape,
    ) -> Result<(), ParseError> {
        let word_before = self.types.word_before.get();
        let mut place = word.place;
        let mut at = tape.iter().next().map_or(0, |(_, cell)| cell.start);
        let mut k = 0;
        loop {
            let asked = [word.lines as i64, std::ptr::from_mut(&mut place) as i64];
            // SAFETY: `_word_before` of identities/parse_tape.logos takes the tape the word stands
            // on, live while its `parse` runs, and a place on it.
            let node = unsafe { self.hosted(|rt| rt.apply_values(word_before, &asked)) };
            let node = node.map_err(ParseError::Run)? as DyadPtr;
            // SAFETY: a word on the tape is a dyad from the store.
            if unsafe { dyad::ty(node) } == self.types.void_ {
                return Ok(());
            }
            if k == word.lefts {
                // SAFETY: as above.
                let given = unsafe { self.cell_before(&mut word.words, node, at) };
                at = given.start;
                let handle = tape.push_first(given);
                word.others.insert(k, OnLine { handle, place: None, ran: false, given });
                word.lefts += 1;
            }
            let ran = place < word.ran;
            (word.others[k].place, word.others[k].ran) = (Some(place), ran);
            k += 1;
            if ran && k >= word.lefts {
                return Ok(());
            }
        }
    }

    /// Whether the cell `handle` names on `tape` is one all of which ran at an earlier point.
    pub(super) fn ran_before(&self, tape: &ParsingTape, handle: usize) -> bool {
        self.on_line(tape).is_some_and(|w| w.others.iter().any(|o| o.handle == handle && o.ran))
    }

    /// Everything on `tape` before `at` has run, so no later point of the line asks for it again. A
    /// group is asked for each time, for what comes to stand beside it.
    pub(super) fn line_ran_to(&mut self, tape: &ParsingTape, at: usize) {
        let Some(word) = self.on_line(tape) else { return };
        let first = tape.iter().find(|(_, c)| c.start >= at || self.holds_group(c));
        let left = &word.others[..word.lefts];
        let other = first.and_then(|(n, _)| left.iter().find(|o| o.handle == n));
        let place = other.map_or(Some(word.place), |o| o.place);
        if let (Some(place), Some(word)) = (place, self.cx.in_logos.as_mut()) {
            word.ran = word.ran.max(place);
        }
    }

    /// The brackets of the line identities/scope.logos reads, looked through as the driver built in
    /// Rust does before a line ([`Self::note_cuts`]), once one of them is met.
    pub(super) fn note_cuts_in_logos(&mut self) {
        let Some(from) = self.cx.in_logos.as_mut().and_then(|word| word.cuts_from.take()) else {
            return;
        };
        let at = std::mem::replace(&mut self.cx.pos, from);
        self.note_cuts();
        self.cx.pos = at;
    }

    /// The cell of `word`, whose turn it is: the one that ends at `ends` where that is known, else
    /// the one of its identity `id` whose turn comes next on the line.
    fn own_word(
        &mut self,
        text: &mut LogosText<'a>,
        word: DyadPtr,
        id: DyadPtr,
        ends: Option<usize>,
    ) -> Result<Cell, ParseError> {
        let listed = self.listed(&text.words);
        let same = |cell: &Cell| cell.node() == word;
        let open = text.open.last_mut().ok_or(NO_SCOPE)?;
        let turn = open.line.turns.entry(id).or_insert((open.line.from, usize::MAX));
        let from_right = self.assoc_of_cell(id) == Assoc::Right;
        let mut words = listed.between(turn.0, turn.1);
        let found = if from_right { words.rfind(same) } else { words.find(same) };
        let Some(cell) = found else {
            let at = ends.unwrap_or(open.line.from);
            if let Some(built) = text.words.built(word, |cell| cell.start.checked_sub(at)) {
                return Ok(built.cell);
            }
            // Another word's `parse` put it here, so the text holds it nowhere.
            // SAFETY: `word` is a dyad from the store, and the source outlives the cell.
            return Ok(unsafe { Cell::lexed(word, self.cx.source, at, 0) });
        };
        *turn = if from_right { (turn.0, cell.start) } else { (cell.end(), turn.1) };
        Ok(cell)
    }

    /// The cell of `node`, which stands right before the byte `at`.
    ///
    /// # Safety
    /// `node` must be a dyad from the store.
    unsafe fn cell_before(&mut self, words: &mut Words, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(words).last_before(at + 1);
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe {
                self.cell_in_logos(words, node, at, |cell| at.checked_sub(cell.end()))
            },
        }
    }

    /// The cell of `node`, which stands right after the byte `at`.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_after(&mut self, words: &mut Words, node: DyadPtr, at: usize) -> Cell {
        let lexed = self.listed(words).between(at, usize::MAX).next();
        match lexed.filter(|cell| cell.node() == node) {
            Some(cell) => cell,
            // SAFETY: the caller's contract.
            None => unsafe {
                self.cell_in_logos(words, node, at, |cell| cell.start.checked_sub(at))
            },
        }
    }

    /// The cell of `node`, a node Rust built or a scope read in Logos where it is one, else one a
    /// `parse` written in Logos built, which stands at `at`; `near` is as [`Words::built`] takes it.
    ///
    /// # Safety
    /// As [`Self::cell_before`].
    unsafe fn cell_in_logos(
        &mut self,
        words: &mut Words,
        node: DyadPtr,
        at: usize,
        near: impl Fn(&Cell) -> Option<usize>,
    ) -> Cell {
        if let Some(built) = words.built(node, near) {
            self.cx.held_back.append(&mut built.held_back);
            return built.cell;
        }
        // SAFETY: the caller's contract.
        if unsafe { dyad::ty(node) } == self.types.unknown_name {
            // Each unknown name the text writes is a node of its own.
            let mut lexed = self.listed(words).between(0, usize::MAX);
            if let Some(cell) = lexed.rfind(|cell| cell.node() == node) {
                return cell;
            }
        }
        // SAFETY: as above, and the source outlives the cell.
        unsafe { Cell::lexed(node, self.cx.source, at, 0) }
    }
}

#[cfg(test)]
thread_local! {
    /// Each word of a text identities/scope.logos reads whose `parse`, still Rust's, read on in it,
    /// and what it read there.
    pub(crate) static READ_BY: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The scope node of the text identities/scope.logos last read to its end on this thread, with
    /// why it cannot run as a line of its own, where it cannot.
    pub(crate) static LAST_READ: std::cell::Cell<Option<(DyadPtr, Option<ParseError>)>> =
        const { std::cell::Cell::new(None) };
}
