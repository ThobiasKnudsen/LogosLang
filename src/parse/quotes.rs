// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The words that read the `«…»` to their right (`regex`, `lex`, `print`, `abort`, `error`, `file`,
//! `extern`), `here`, `caller`, and the two that read a file as Logos, `logos` and `import`.

use super::*;
use crate::dyad;
use crate::identities::drop_model::ExitItem;
use crate::identities::string::Piece;
use crate::identities::version;

/// Who receives an error a raise or a `try` hands on where it is written (›Target: errors are
/// values (`T!`), handled by `if`, passed on by `try`…‹ [[R140]]).
pub(super) enum Receiver {
    /// The caller of the innermost function, which gives the `T!` `output` whose `err` member is
    /// `err`.
    Caller { output: DyadPtr, err: DyadPtr },
    /// The command line, at the top level: it prints the error and stops the run.
    CommandLine,
    /// Nobody: the innermost function gives no `T!`.
    Nobody,
    /// Nobody: a `defer` runs as its scope ends, once the way out is chosen.
    Deferred,
}

/// A `try` lexed and not yet built, whose right side is the rest of its expression: where its word
/// starts, and the frame depth, the open scope and that scope's line it stands in.
pub(super) struct TryCover {
    start: usize,
    frames: usize,
    open: usize,
    line: usize,
    /// A `T!` on its right gave its value through it.
    took: bool,
}

/// The once-per-run registry of files read as Logos: a file loads once per run, every reader
/// sharing the one loaded section, and a path met again while its own load is in progress is a
/// cycle.
#[derive(Debug, Default)]
pub struct Imports {
    entries: HashMap<PathBuf, ImportState>,
    /// The section scope each loaded file's declarations landed in: a
    /// section's names live for the run, so a `pub` function's body may read
    /// a private sibling from anywhere (›Importing is dropping the text there, wrapped in its own
    /// scope‹ [[R306]]).
    pub(super) sections: HashSet<DyadPtr>,
}

#[derive(Debug)]
enum ImportState {
    /// Reading it as Logos again now is a cycle.
    Loading,
    /// `section` is the file's scope; `names` each name its lines declared, its spelling and its
    /// binding there, in declaration order.
    Loaded { section: DyadPtr, names: Vec<(String, DyadPtr)>, text: &'static str },
}

impl Imports {
    /// The text of every file loaded so far.
    pub fn sources(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.values().filter_map(|state| match state {
            ImportState::Loaded { text, .. } => Some(&text[..]),
            ImportState::Loading => None,
        })
    }

    /// The names the file whose scope `section` is declared; `None` for any other scope.
    pub(super) fn names_of(&self, section: DyadPtr) -> Option<&[(String, DyadPtr)]> {
        self.entries.values().find_map(|state| match state {
            ImportState::Loaded { section: s, names, .. } if *s == section => Some(&names[..]),
            _ => None,
        })
    }

    /// Whether `scope` is a file's section, whose names live for the run: one a `logos` or an
    /// `import` loaded, or one the start read a carried file into.
    ///
    /// # Safety
    /// `scope` must be null or a scope node from the store.
    pub(super) unsafe fn is_file_section(&self, types: &crate::Core, scope: DyadPtr) -> bool {
        // SAFETY: the caller's contract.
        self.sections.contains(&scope)
            || unsafe { crate::identities::carried::is_section(types, scope) }
    }

    /// Whether `binding` is a name a file declares, whose place the file keeps for the run,
    /// whatever scope an `import` set its copy in.
    pub(super) fn is_file_name(&self, types: &crate::Core, binding: DyadPtr) -> bool {
        // SAFETY: a non-null `binding` is a binding dyad from the store, and so is its origin,
        // whose scope is null or a scope node.
        !binding.is_null()
            && unsafe {
                self.is_file_section(types, Binding::read(Binding::origin_of(binding)).scope)
            }
    }
}

/// Each name the lines of a file read into `section` declared, its spelling and its binding there,
/// in declaration order; what the file writes inside the version's bracket is its own too.
///
/// # Safety
/// `section` must be the scope node a file's lines landed in, or a bracket of the version there.
pub(crate) unsafe fn declared_names(types: &Core, section: DyadPtr) -> Vec<(String, DyadPtr)> {
    let mut names = Vec::new();
    // SAFETY: as this function's; a declare line holds the binding it declared.
    unsafe {
        for &line in crate::identities::scope::exprs_of(section).unwrap_or(&[]) {
            if dyad::ty(line) == types.declare_ {
                let binding = crate::identities::declare::binding_of(line);
                names.push((Binding::spelling(binding), binding));
            } else if dyad::ty(line) == types.scope && version::is_bracket(types, line) {
                names.extend(declared_names(types, line));
            }
        }
    }
    names
}

/// A file a `file «…»` reached: its node, the path as written and where it is on this computer.
struct Reached {
    node: DyadPtr,
    path: String,
    canon: PathBuf,
}

impl<'a> Parser<'a> {
    pub(crate) fn construct_file(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let reached = self.reach_file()?;
        let file = self.reach(reached.node)?;
        tape.place(file);
        Ok(Constructed::Placed)
    }

    /// The `«…»` after `file`, an address written as plain text, and the file it names, read now
    /// (›`file «path»` and `url «address»` reach a file; `import` sets its `pub` names where it
    /// stands‹ [[R375]]): relative to the reading file's folder, and inside its project's folder
    /// wherever the reader is a file.
    fn reach_file(&mut self) -> Result<Reached, ParseError> {
        let (start, path) = self.plain_quote_after("file", ParseError::AddressNotPlain)?;
        let fail = |p: &mut Self, e: ParseError| {
            p.cx.pos = start;
            Err(e)
        };
        let joined = self.cx.dir.join(&path);
        if let Some(reading) = self.start {
            let Some((canon, source)) = reading.reach(&joined) else {
                let detail = format!("{}: the seed carries no such file", joined.display());
                return fail(self, ParseError::FileRead(detail));
            };
            let node =
                crate::identities::file::build(self.rt.store, self.types, &path, source.as_bytes());
            return Ok(Reached { node, path, canon });
        }
        let unread = |e: std::io::Error| ParseError::FileRead(format!("{}: {e}", joined.display()));
        let canon = match joined.canonicalize() {
            Ok(canon) => canon,
            Err(e) => return fail(self, unread(e)),
        };
        if let Some(root) = self.cx.root.as_ref().filter(|root| !canon.starts_with(root)) {
            let root = root.display().to_string();
            return fail(self, ParseError::FileOutsideProject { path, root });
        }
        let bytes = match std::fs::read(&canon) {
            Ok(bytes) => bytes,
            Err(e) => return fail(self, unread(e)),
        };
        let node = crate::identities::file::build(self.rt.store, self.types, &path, &bytes);
        Ok(Reached { node, path, canon })
    }

    pub(crate) fn construct_extern(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let (start, name) = self.plain_quote_after("extern", ParseError::ExternNotPlain)?;
        let Some(exported) = crate::identities::extern_mod::find(&name) else {
            return Err(self.fail_at(start, ParseError::NoExported(Box::new(name))));
        };
        // The declaration's binding where the function is its whole value, as for a `fn`.
        let pending = self.take_pending_binding();
        let node = if self.opens_value(tape) {
            self.parse_extern_fn(exported.entry, exported.effect, pending)
        } else {
            let node = self.parse_extern_fn(exported.entry, exported.effect, std::ptr::null_mut());
            self.restore_pending_binding(pending);
            node
        }?;
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The `file «…»` written after `logos` or `import`, read as Logos: the file reached, and the
    /// section it loaded into. Its address, the one thing it reads, is plain text, so it always
    /// runs in the pass, once per run, inside a body too; what stands before it runs first where
    /// the pass runs its line, and in a body only the lines before the body's.
    fn read_logos_after(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<(Reached, DyadPtr), ParseError> {
        let at = tape.at(0).map_or(self.cx.pos, |c| c.start);
        let file = self.types.file;
        let consumed = self.consume_token(file);
        debug_assert!(consumed, "`file` is the next word");
        let reached = self.reach_file()?;
        self.run_first(tape, at)?;
        let section = self.load_logos(&reached)?;
        Ok((reached, section))
    }

    /// `import file «…»`: the file read as Logos, its `pub` names set where the `import` stands,
    /// and `{type: import, value: [file, op]}` placed, whose run does nothing.
    pub(crate) fn construct_import(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        self.skip_whitespace();
        let start = self.cx.pos;
        if self.next_identity() != Some(self.types.file) {
            self.cx.pos = start;
            return Err(ParseError::ImportTakesFile);
        }
        let (file, section) = self.read_logos_after(tape)?;
        let names = self.imports.names_of(section).expect("a loaded section").to_vec();
        self.publish_pubs(&names)?;
        let types = self.types;
        let node = self.rt.store.alloc_words(types.import_, &[file.node, types.ops.import_]);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// `logos file «…»`: the file read as Logos and its scope given, reached as a node, so its
    /// `pub` names are read with `.`. `None` where `file` does not follow, or `logos` was not
    /// woken where it is written.
    pub(crate) fn construct_logos_file(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Option<DyadPtr>, ParseError> {
        let start = self.cx.pos;
        if !self.at_frontier(tape) || self.next_identity() != Some(self.types.file) {
            self.cx.pos = start;
            return Ok(None);
        }
        let (_, section) = self.read_logos_after(tape)?;
        Ok(Some(self.reach(section)?))
    }

    /// `.name` over a file's scope: its name `name` where the gate read lets it through, used as
    /// a name is; `None` where `node` is no file's scope. So only its `pub` names are reached
    /// (›`logos` and `import` load a Logos file; whoever reads it reaches only its `pub` names‹
    /// [[R303]]).
    pub(super) fn file_member(
        &self,
        node: DyadPtr,
        name: &str,
    ) -> Option<Result<DyadPtr, ParseError>> {
        let names = self.imports.names_of(node)?;
        let Some(&(_, binding)) = names.iter().find(|(spelling, _)| spelling == name) else {
            return Some(Err(ParseError::NoPubName(Box::new(name.to_string()))));
        };
        // SAFETY: `binding` is a binding dyad the file's pass built.
        Some(unsafe { self.read_gate(binding) }.map(|()| binding))
    }

    /// Read the `«…»` to the right at discovery and place a `regex` node
    /// holding the pattern's bytes (DESIGN ›The scope's constructor is the
    /// driver‹). Compiled here, so a bad pattern errors at its quote, since the trie compiles lazily.
    pub(crate) fn construct_regex(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        self.skip_whitespace();
        let source = self.cx.source;
        let start = self.cx.pos;
        if !source[start..].starts_with('«') {
            return Err(ParseError::ExpectedPattern);
        }
        let r = self.token_at(start, false)?;
        self.cx.pos += r.matched;
        let quote = self
            .construct_leaf(r.identity, start, r.matched)?
            .ok_or(ParseError::ExpectedPattern)?;
        // SAFETY: the leaf just built is a string node.
        let pattern = unsafe { crate::identities::string::text(quote) }.to_vec();
        let text = String::from_utf8_lossy(&pattern);
        let bad = if pattern.is_empty() {
            Some("a pattern must not be empty".to_string())
        } else {
            // The engine's report ends in its one-line reason; the lines
            // before repeat the pattern with a caret.
            regex::bytes::Regex::new(&format!("^(?:{text})")).err().map(|e| {
                e.to_string()
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches("error: ")
                    .to_string()
            })
        };
        if let Some(reason) = bad {
            self.cx.pos = start;
            return Err(ParseError::BadPattern(reason));
        }
        let node =
            crate::identities::string::build_text(self.rt.store, self.types.regex_, &pattern);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// Read the `«…»` to the right at discovery and place the node that lexes
    /// it when it runs (DESIGN ›Text is the quote‹): the cells are made at
    /// each run, against the scopes open then.
    pub(crate) fn construct_lex(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let quote = self.quote_after("lex")?;
        let node = crate::identities::lex::build(self.rt.store, self.types, quote);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    pub(crate) fn construct_print(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let parts = self.interpolated_quote("print")?;
        let node = crate::identities::print::build(self.rt.store, self.types, &parts);
        self.note_effect();
        tape.place(node);
        Ok(Constructed::Placed)
    }

    pub(crate) fn construct_abort(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        let parts = self.interpolated_quote("abort")?;
        let node = crate::identities::abort::build(self.rt.store, self.types, &parts);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// `inline «…»`, its quote read as `print` reads one: only inside a `macro`, whose place takes
    /// the text when it runs (›`macro x` runs `x` while the pass builds what holds it, and stands
    /// as its value; `inline «…»` reads its text as code in the place of the nearest `macro`‹
    /// [[R400]]).
    pub(crate) fn construct_inline(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        if !self.finds_right_side(tape) {
            return Ok(Constructed::Decline);
        }
        if self.cx.macros == 0 {
            let at = tape.at(0).map_or(self.cx.pos, |cell| cell.start);
            return Err(self.fail_at(at, ParseError::InlineOutsideMacro));
        }
        let parts = self.interpolated_quote("inline")?;
        let node = crate::identities::inline::build(self.rt.store, self.types, &parts);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// `error`'s own parse (›Error values are in v0.1.0; an error names a category, which is a
    /// scoped name‹ [[R143]]). A category is a name, the path `error.X` written as one word, so
    /// the lex reads it as it reads every name, wherever it is in reach, and wakes this parse on
    /// it: a `«message»` to its right raises it, and a `:=` declares it again, which only another
    /// scope may (›Name resolution: a bare name is the innermost declaration of its spelling,
    /// each leading dot skips one more outward, and a spelling is declared again only in another
    /// scope‹ [[R335]]). Where the lex read `error` alone, `.X :=
    /// «description»` declares the category, and `.X «message»` raises one declared since the
    /// text was lexed, which only a held body's own can be. Any other `.` is a read of `error`
    /// itself, left to `.`; anything else to its right names no category (›There is no bare
    /// `error «…»`; `abort «…»` stops the program; `alloc` returns `@T!`‹ [[R145]]).
    pub(crate) fn construct_error(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        // Its right side is read already, as where a path gave the word: nothing is left to raise.
        if !self.at_frontier(tape) {
            return Ok(self.error_value_type(tape));
        }
        let after = self.cx.pos;
        let cell = tape.at(0).copied();
        let (word, end) = cell.map_or((after, after), |cell| (cell.start, cell.end()));
        let lexed = cell.map_or(std::ptr::null_mut(), |cell| cell.binding(self.types));
        // SAFETY: a cell's binding is null or a binding dyad from the store.
        if unsafe { crate::identities::error::is_category(self.types, lexed) } {
            if self.quote_follows() {
                return self.raise(tape, lexed, word);
            }
            // SAFETY: as above, and not null.
            let name = unsafe { Binding::spelling(lexed) };
            if self.consume_token(self.types.declare_) {
                return self.declare_category(tape, &name, word);
            }
            self.cx.pos = word;
            return Err(ParseError::CategoryAlone(Box::new(name)));
        }
        if !self.consume_token(self.types.dot_) {
            if !self.finds_right_side(tape) || self.reads_result_type() {
                return Ok(self.error_value_type(tape));
            }
            self.cx.pos = word;
            return Err(ParseError::ErrorNeedsCategory);
        }
        if self.consume_token(self.types.declare_) {
            self.cx.pos = word;
            return Err(ParseError::ErrorNeedsCategory);
        }
        if let Some((at, len)) = self.lex_spelling() {
            let name = format!("error.{}", &self.cx.source[at..at + len]);
            let declares = self.consume_token(self.types.declare_);
            if declares || self.quote_follows() {
                // One word: a path written apart is no name the lex could read.
                if at != end + 1 {
                    self.cx.pos = word;
                    return Err(ParseError::CategoryApart(Box::new(name)));
                }
                if declares {
                    return self.declare_category(tape, &name, word);
                }
                let found = self.resolve_fresh(&name).ok().filter(|r| r.matched == name.len());
                // SAFETY: a resolved binding is a binding dyad from the store.
                return match found
                    .map(|r| r.binding)
                    .filter(|&b| unsafe { crate::identities::error::is_category(self.types, b) })
                {
                    Some(category) => self.raise(tape, category, word),
                    None => {
                        self.cx.pos = word;
                        Err(ParseError::UnknownCategory(Box::new(name)))
                    }
                };
            }
        }
        self.cx.pos = after;
        Ok(self.error_value_type(tape))
    }

    /// `error` with no category is the error value's type, `array hop` (›A raise is
    /// `error.X «message»`; the error value is an array with one element per hop‹ [[R144]]).
    fn error_value_type(&mut self, tape: &mut ParsingTape) -> Constructed {
        tape.place(self.types.error.get().value);
        Constructed::Placed
    }

    fn quote_follows(&mut self) -> bool {
        self.skip_whitespace();
        self.cx.source[self.cx.pos..].starts_with('«')
    }

    /// `error.X := «description»`: the category is a name of the open scope, entered as every
    /// name is, under its whole path, and one more name `error` goes by, so a lex of it wakes
    /// `error`'s parse. The line takes no gate word: its record is not offered to one.
    fn declare_category(
        &mut self,
        tape: &mut ParsingTape,
        name: &str,
        at: usize,
    ) -> Result<Constructed, ParseError> {
        let description = self.quote_after("error.X :=")?;
        let scope = self.cx.scopes.current().expect("a line stands in an open scope");
        let binding = self.mint_binding(self.types.error.get().error, scope, name.as_bytes());
        self.enter_binding(name, binding, at).map_err(|e| match e {
            ParseError::Resolve(ResolveError::Redeclared(name)) => {
                ParseError::CategoryDeclared(Box::new(name))
            }
            e => e,
        })?;
        let (store, types) = (&mut *self.rt.store, self.types);
        let node =
            crate::identities::declare::build(store, types, binding, description, description);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// `error.X «message»` over `category`, the record of a category in reach, its word at `at`.
    /// Inside a function that gives `T!` it fills the result's `err` with the error value it makes
    /// and leaves the function, as a `return` of that `T!` does (›Target: errors are values (`T!`),
    /// handled by `if`, passed on by `try`…‹ [[R140]]).
    fn raise(
        &mut self,
        tape: &mut ParsingTape,
        category: DyadPtr,
        at: usize,
    ) -> Result<Constructed, ParseError> {
        let receiver = self.receiver();
        if let Receiver::Deferred = receiver {
            return Err(self.fail_at(at, ParseError::ErrorInDefer));
        }
        let parts = self.interpolated_quote("error")?;
        let (store, types) = (&mut *self.rt.store, self.types);
        // A raise where the innermost function gives no `T!` stops the run: stand-in for #159.
        let Receiver::Caller { output, err } = receiver else {
            let node = crate::identities::error::build(store, types, &parts, category);
            tape.place(node);
            return Ok(Constructed::Placed);
        };
        let value = crate::identities::error::build_raised(store, types, &parts, category);
        // SAFETY: `err` is a member of the union `output`, and `value` gives its type.
        let filled =
            unsafe { crate::identities::union::build_fill(store, types, value, output, err) };
        let node =
            store.alloc_words(types.return_, &[filled, std::ptr::null_mut(), types.ops.return_]);
        // SAFETY: `node` is the `return` node just built.
        unsafe { self.note_return(node, at) }?;
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// Who receives an error a raise or a `try` hands on here.
    pub(super) fn receiver(&self) -> Receiver {
        let depth = self.cx.frames.len();
        if self.cx.deferring.last() == Some(&depth) {
            return Receiver::Deferred;
        }
        let Some(frame) = self.cx.frames.last() else {
            return Receiver::CommandLine;
        };
        // SAFETY: an open frame is a `fn` node, its signature written before its body parses,
        // and its result a type node from the store.
        unsafe {
            let written = *(dyad::value(frame.frame) as *const DyadPtr).add(super::FN_OUTPUT);
            let output = crate::identities::read::type_under(self.types, written);
            let members = output.and_then(|output| {
                crate::identities::union::fallible_members(self.types, output)
                    .map(|(_, err)| (output, err))
            });
            match members {
                Some((output, err)) => Receiver::Caller { output, err },
                None => Receiver::Nobody,
            }
        }
    }

    /// `try` and the value to its right, inside a function that gives a `T!` or at the top level:
    /// over a `T!`, its value, the error passed on; over a value a `T!` on its right gave its value
    /// to, that value (›Target: errors are values (`T!`), handled by `if`, passed on by `try`…‹
    /// [[R140]]). Over a part of its line held for the run, whether that gives a `T!` is known only
    /// then, so `try` waits with it (›A type known only when the program runs still works; what
    /// needs it is parsed when its line runs‹ [[R377]]), where something receives its error: that
    /// is known here, and the held line is built outside the `defer` or function it stands in.
    pub(crate) fn construct_try(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let at = tape.at(0).map_or(self.cx.pos, |c| c.start);
        let Some(&right) = tape.at(1) else {
            return Err(ParseError::MissingOperand);
        };
        let operand = self.take_right(tape);
        let took = self.close_try(at);
        let operand = operand?;
        let node = match self.fallible_parts(operand) {
            Some(fallible) => self.try_over(operand, fallible, at)?,
            None if took => operand,
            // SAFETY: `operand` is a reduced dyad from the store.
            None if unsafe {
                crate::identities::drop_model::hands_on_held(self.types, operand)
            } =>
            {
                self.try_receiver(at)?;
                return Err(self.known_at_run());
            }
            None => return Err(self.fail_at(right.start, ParseError::TryNeedsFallible)),
        };
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// Notes a `try` lexed at `start`: until it is built, a `T!` read on its right in its
    /// expression gives its value through it ([`Self::under_try`]).
    pub(super) fn open_try(&mut self, start: usize) {
        let open = self.cx.open.len() - 1;
        let line = self.cx.open[open].lines;
        let frames = self.cx.frames.len();
        self.cx.tries.push(TryCover { start, frames, open, line, took: false });
    }

    /// Ends the `try` lexed at `at`, its right side built: whether a `T!` there gave its value
    /// through it. A line read again lexed it again, and its newest note is the one built.
    fn close_try(&mut self, at: usize) -> bool {
        let took = self.cx.tries.iter().rev().find(|t| t.start == at).is_some_and(|t| t.took);
        self.cx.tries.retain(|t| t.start != at);
        took
    }

    /// `operand`, read at `at`, as the `try` whose right side holds it reads it: a `T!` gives its
    /// value, its error passed on; any other operand, or one on the right of no `try` in the same
    /// function and line, is itself (›Target: errors are values (`T!`), handled by `if`, passed on
    /// by `try`…‹ [[R140]]).
    pub(super) fn under_try(&mut self, operand: DyadPtr, at: usize) -> Result<DyadPtr, ParseError> {
        if self.cx.tries.is_empty() {
            return Ok(operand);
        }
        let frames = self.cx.frames.len();
        let open = &self.cx.open;
        let cover = self.cx.tries.iter().rposition(|t| {
            t.frames == frames
                && t.start < at
                && open.get(t.open).is_some_and(|s| s.lines == t.line)
        });
        let Some(i) = cover else { return Ok(operand) };
        let Some(fallible) = self.fallible_parts(operand) else { return Ok(operand) };
        let node = self.try_over(operand, fallible, self.cx.tries[i].start)?;
        self.cx.tries[i].took = true;
        Ok(node)
    }

    /// The `T!` `operand` gives, with its `value` and `err` members; `None` for any other operand.
    pub(super) fn fallible_parts(&self, operand: DyadPtr) -> Option<[DyadPtr; 3]> {
        let types = self.types;
        // SAFETY: `operand` is a reduced dyad, its output type null or a type node.
        unsafe {
            if types.is_hole(operand) {
                return None;
            }
            let fallible = crate::identities::read::output_type(types, operand);
            let (value, err) = crate::identities::union::fallible_members(types, fallible)?;
            Some([fallible, value, err])
        }
    }

    /// `try` over `operand`, of the `T!` whose members `fallible` names, its word at `at`: the
    /// operand's value, its error passed on to whoever receives one here.
    fn try_over(
        &mut self,
        operand: DyadPtr,
        fallible: [DyadPtr; 3],
        at: usize,
    ) -> Result<DyadPtr, ParseError> {
        let receiver = self.try_receiver(at)?;
        let types = self.types;
        let kept = self.line_keeps(operand);
        // SAFETY: `operand` gives `fallible`, whose members are `value` and `err`, and the
        // receiver's output is a `T!` with its `err` member.
        let (node, ret) = unsafe {
            let store = &mut *self.rt.store;
            crate::identities::try_mod::build(store, types, operand, fallible, receiver, kept)
        }
        .map_err(ParseError::Run)?;
        if let Some(ret) = ret {
            // SAFETY: `ret` is the `return` node just built.
            unsafe { self.note_return(ret, at) }?;
        }
        Ok(node)
    }

    /// The `T!` and its `err` member that receive the error a `try` at `at` passes on, `None` at
    /// the top level; refused where nothing receives one.
    fn try_receiver(&mut self, at: usize) -> Result<Option<(DyadPtr, DyadPtr)>, ParseError> {
        match self.receiver() {
            Receiver::Caller { output, err } => Ok(Some((output, err))),
            Receiver::CommandLine => Ok(None),
            Receiver::Nobody => Err(self.fail_at(at, ParseError::TryOutsideFallible)),
            Receiver::Deferred => Err(self.fail_at(at, ParseError::ErrorInDefer)),
        }
    }

    /// Whether `operand` is a value its line makes and holds, which runs once and is read again
    /// where the line holds it, rather than a place read where it is needed.
    pub(super) fn line_keeps(&self, operand: DyadPtr) -> bool {
        // SAFETY: `operand` is a reduced dyad from the store.
        self.line_made().contains(&unsafe { self.types.through(operand) })
    }

    /// The `«…»` to the right of `print`, `abort` or a raise, read into its parts: text runs, and
    /// each `{…}` read here as a scope inside the one the word appears in. The parts are parts of
    /// the line the word stands in, as an argument list's lines are of the call's line: a point
    /// in a later part where the pass needs a value runs the earlier ones first, and each then
    /// stands for the value it gave (›The pass runs only as far as it must, in order, and never
    /// twice‹ [[R288]]).
    fn interpolated_quote(&mut self, word: &'static str) -> Result<Vec<DyadPtr>, ParseError> {
        let (start, len) = self.quote_span_after(word)?;
        let quote = crate::identities::string::read(self.cx.source, start)
            .map_err(|e| self.lex_error(0, e))?;
        self.cx.open.push(OpenScope::quote());
        let read = self.read_parts(quote.pieces);
        let mut closed = self.cx.open.pop().expect("pushed above");
        if let Err(e) = read {
            self.end_after_fault(&closed);
            return Err(e);
        }
        self.hand_on_notes(&mut closed);
        self.hand_on_held(&mut closed);
        let mut parts = closed.quote.take().expect("a quote's scope holds its parts");
        if parts.is_empty() {
            parts.push(crate::identities::string::build_text(
                self.rt.store,
                self.types.string_,
                b"",
            ));
        }
        self.cx.pos = start + len;
        Ok(parts)
    }

    /// The pieces of a quote, read into the open quote's scope, each a line of it: a text run as
    /// itself, and a `{…}` as the scope it opens, which the pass runs first where a later part
    /// needs it to, as it does a line of its own.
    fn read_parts(&mut self, pieces: Vec<Piece>) -> Result<(), ParseError> {
        for piece in pieces {
            let part = match piece {
                Piece::Text(text) => {
                    crate::identities::string::build_text(self.rt.store, self.types.string_, &text)
                }
                Piece::Scope(inner) => {
                    let Some(part) = self.parse_within(inner.start, inner.end)? else {
                        continue;
                    };
                    // A line that waits gives the quote a `dyad`, since its type is known only when
                    // it runs; the line the quote stands in frees that node at its end.
                    // SAFETY: `part` is the reduced dyad just parsed.
                    if unsafe {
                        crate::identities::waiting::lands_in(self.types, part, self.types.dyad_)
                    } {
                        self.note_made(part).map_err(|e| self.fail_at(inner.start, e))?;
                    }
                    // SAFETY: as above.
                    if let Err(e) = unsafe { crate::identities::read::value_type(self.types, part) }
                    {
                        return Err(self.fail_at(inner.start, e));
                    }
                    if self.cx.runtime_depth == 0 && !self.cx.each_pass {
                        let open = self.cx.open.last_mut().expect("the quote's scope is open");
                        open.unrun.push(UnrunLine::new(part, open.lines));
                    }
                    part
                }
                Piece::StrayClose(at) => {
                    self.cx.pos = at;
                    return Err(ParseError::StrayInterpolationClose);
                }
            };
            let open = self.cx.open.last_mut().expect("the quote's scope is open");
            open.quote.as_mut().expect("the quote's scope holds its parts").push(part);
            // SAFETY: `part` is the part just read.
            unsafe { self.settle_line(part) };
        }
        Ok(())
    }

    /// A quote's `{…}`, a scope over its interior `from..to` (DESIGN ›`{ }` is text
    /// interpolation‹): its value, or none when it holds only prose and so adds no text. In a body
    /// lexed once its cells are the ones lexed with the quote; where the quote is read from the
    /// source they are lexed now. The source is cut at `to` so the scope ends there, and offsets
    /// stay those of the whole line.
    fn parse_within(&mut self, from: usize, to: usize) -> Result<Option<DyadPtr>, ParseError> {
        let whole = self.cx.source;
        self.cx.source = &whole[..to];
        self.cx.pos = from;
        // The line's scan read the quote as one token, so its interior is scanned on its own.
        let cuts = std::mem::take(&mut self.cx.cuts);
        let cuts_end = std::mem::replace(&mut self.cx.cuts_end, from);
        let parsed = self.parse_block(false, LinesEnd::TextEnd).map(|(scope, value)| {
            // SAFETY: `scope` is the scope node just built; its lines are reduced dyads.
            let lines = unsafe { crate::identities::scope::exprs_of(scope) }.unwrap_or_default();
            // SAFETY: as above.
            let prose =
                |&e: &DyadPtr| unsafe { crate::identities::numtype::is_comment_type(dyad::ty(e)) };
            (!lines.iter().all(prose)).then_some(value.value(self.types))
        });
        (self.cx.cuts, self.cx.cuts_end) = (cuts, cuts_end);
        self.cx.source = whole;
        parsed
    }

    /// The `«…»` string node to the right of a raw-text word, consumed at discovery.
    fn quote_after(&mut self, word: &'static str) -> Result<DyadPtr, ParseError> {
        let (start, len) = self.quote_span_after(word)?;
        self.construct_leaf(self.types.quote_, start, len)?.ok_or(ParseError::ExpectedQuote(word))
    }

    /// Where the `«…»` to the right of a raw-text word stands, consumed at discovery.
    fn quote_span_after(&mut self, word: &'static str) -> Result<(usize, usize), ParseError> {
        self.skip_whitespace();
        let source = self.cx.source;
        let start = self.cx.pos;
        if !source[start..].starts_with('«') {
            return Err(ParseError::ExpectedQuote(word));
        }
        let r = self.token_at(start, false)?;
        self.cx.pos += r.matched;
        Ok((start, r.matched))
    }

    /// Where the `«…»` to the right of a raw-text word starts, and its text, consumed at
    /// discovery; `computed` refuses one that holds a `{…}`.
    fn plain_quote_after(
        &mut self,
        word: &'static str,
        computed: ParseError,
    ) -> Result<(usize, String), ParseError> {
        let (start, _) = self.quote_span_after(word)?;
        let quote = crate::identities::string::read(self.cx.source, start)
            .map_err(|e| self.lex_error(0, e))?;
        if quote.pieces.iter().any(|piece| matches!(piece, Piece::Scope(_))) {
            return Err(self.fail_at(start, computed));
        }
        Ok((start, String::from_utf8_lossy(&quote.text(self.cx.source)).into_owned()))
    }

    /// The node placed at discovery carries the scope open at its appearance
    /// (DESIGN ›Meta-navigation‹): inside a constructor's body the definition
    /// site; the use site is `caller.scope`.
    pub(crate) fn construct_here(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let scope = self.cx.scopes.current().unwrap_or(std::ptr::null_mut());
        let node = crate::identities::here::build_here(self.rt.store, self.types, scope)
            .map_err(ParseError::Run)?;
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The node whose `.scope` reads the pass's position when a constructor
    /// runs it (DESIGN ›Meta-navigation‹).
    pub(crate) fn construct_caller(
        &mut self,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        let node = crate::identities::here::build_caller(self.rt.store, self.types);
        tape.place(node);
        Ok(Constructed::Placed)
    }

    /// The file read as Logos, its section given. On a first load the file runs in its own
    /// section, a fresh stack of the root plus a section scope, so it sees ambient names and what
    /// it reads itself only (›Importing is dropping the text there, wrapped in its own scope‹
    /// [[R306]]); a file the command line reads roots its project there, and every file read from
    /// it keeps that root.
    fn load_logos(&mut self, file: &Reached) -> Result<DyadPtr, ParseError> {
        let Reached { node, path, canon } = file;
        match self.imports.entries.get(canon) {
            Some(ImportState::Loading) => return Err(ParseError::ImportCycle(path.clone())),
            Some(ImportState::Loaded { section, .. }) => return Ok(*section),
            None => {}
        }
        if let Some(reading) = self.start {
            // A file the start reads is read by a parse of its own, as the start reads each.
            let outer = self.rt.store.swap_copies(None);
            let read = reading.import(self.rt.store, self.trie, self.types, canon, path);
            let left = self.rt.store.swap_copies(outer);
            debug_assert!(left.is_none(), "each constructor puts back the list of copies it found");
            let (section, text) = read?;
            // SAFETY: the start read the file's lines into `section`.
            let names = unsafe { declared_names(self.types, section) };
            let loaded = ImportState::Loaded { section, names, text };
            self.imports.entries.insert(canon.clone(), loaded);
            return Ok(section);
        }
        // SAFETY: `node` is the `file` node `reach_file` built.
        let text = std::str::from_utf8(unsafe { crate::identities::file::bytes(*node) })
            .map_err(|_| ParseError::FileRead(format!("{path}: it is not UTF-8 text")))?;
        if let Some((section, text)) = crate::identities::carried::section_of(self.types, text) {
            // SAFETY: the start read the carried file's lines into `section`.
            let names = unsafe { declared_names(self.types, section) };
            let loaded = ImportState::Loaded { section, names, text };
            self.imports.entries.insert(canon.clone(), loaded);
            return Ok(section);
        }
        // Sources are process-lived: every span and every later report
        // indexes into its file's text.
        let text: &'static str = Box::leak(text.to_owned().into_boxed_str());
        self.imports.entries.insert(canon.clone(), ImportState::Loading);

        // A fresh stack of the root (ambient names) plus a fresh scope node
        // the file's declarations land in.
        let root = *self.cx.scopes.open.first().expect("an import site has an open root scope");
        let mut nested = ScopeStack::new();
        nested.push(root);
        // SAFETY: the root scope is a scope node from the store.
        let section = unsafe { nested.open_new(self.rt.store, self.types.scope) };
        self.imports.sections.insert(section);

        let dir: PathBuf = canon.parent().map(Into::into).unwrap_or_else(|| PathBuf::from("."));
        let cx = Context {
            root: Some(self.cx.root.clone().unwrap_or_else(|| dir.clone())),
            dir,
            origin: crate::report::Origin::start(Some(path.clone())),
            building_at_read: self.building_here(),
            ..Context::nested(&self.cx, text, nested)
        };
        let g = self.enter(cx);
        // A file read as Logos shares its reader's bracket stack: the reader's scopes hold the
        // names it ends and its `static`s, and a reader line that gave its value means it never
        // runs. Its top level is a scope of its own, which lives as long as the program: what it
        // still holds at its end, and its `defer`s, join the program's exit.
        g.0.cx.open = std::mem::take(&mut g.0.outer.last_mut().expect("pushed by enter").open);
        g.0.cx.open.push(OpenScope::top_level());
        let inner = g.0.run_imported(section);
        let inner_pos = g.0.cx.pos;
        let top = g.0.cx.open.pop().expect("pushed above");
        if inner.is_err() {
            g.0.end_after_fault(&top);
        } else {
            g.0.hold_for_run(top);
        }
        g.0.outer.last_mut().expect("pushed by enter").open = std::mem::take(&mut g.0.cx.open);
        drop(g);

        match inner {
            Err(message) => {
                // Remove the Loading entry so a later attempt (a REPL retry)
                // reports the real failure, not a phantom cycle.
                self.imports.entries.remove(canon);
                Err(ParseError::ImportFailed {
                    path: path.clone(),
                    rendered: crate::report::render(path, text, inner_pos, &message),
                })
            }
            Ok(names) => {
                let loaded = ImportState::Loaded { section, names, text };
                self.imports.entries.insert(canon.clone(), loaded);
                Ok(section)
            }
        }
    }

    /// `closed`, whose names live as long as the program, read to its end: what it still holds, and
    /// its `defer`s, join the program's exit.
    fn hold_for_run(&mut self, closed: OpenScope) {
        let program = self.cx.open.first_mut().expect("the program's scope is open");
        let from = program.lines + 1;
        // A line that gave the scope a value ended it: what its later lines hold never was.
        let ran = closed.reached_lines();
        for item in closed.exit.into_iter().filter(|h| h.end.is_none() && h.held_at(ran)) {
            program.imported.insert(item.what);
            // SAFETY: the closed scope held the place, a dyad from the store.
            unsafe { program.exit.push(self.types, ExitItem { from, ..item }) };
        }
        program.held.extend(closed.held);
    }

    /// `version ( … )` at the center of `tape`, a line of a file the start reads: its lines read
    /// and run in a scope of their own in the file's, which its `pub` names outlive as the
    /// version's (›A version of Logos is a type, `logos_v0_1_0`: the core files write its fields
    /// inside `logos_v0_1_0 ( … )` …‹ [[R408]]).
    pub(crate) fn construct_version_bracket(
        &mut self,
        version: DyadPtr,
        tape: &mut ParsingTape,
    ) -> Result<Constructed, ParseError> {
        use crate::identities::{carried, scope};
        let word = *tape.at(0).expect("the version's own cell");
        if self.start.is_none() || self.cx.open.len() != 1 || !self.starts_line(tape) {
            let closed = ParseError::VersionClosed(Box::new(word.spelling().into()));
            return Err(self.fail_at(word.start, closed));
        }
        self.expect_open()?;
        let bracket = self.open_scope();
        // SAFETY: `bracket` is the scope node just made, `version` a type's.
        unsafe { scope::set_kept_as(bracket, version) };
        self.cx.open.push(OpenScope::block(bracket));
        let read = self
            .read_lines(LinesEnd::Closer)
            .and_then(|_| self.check_fallible_names_read())
            .and_then(|()| self.drain());
        self.cx.scopes.pop();
        let mut closed = self.cx.open.pop().expect("pushed above");
        if let Err(e) = read.and_then(|_| self.expect_close()) {
            self.end_after_fault(&closed);
            return Err(e);
        }
        self.hand_on_notes(&mut closed);
        self.hold_for_run(closed);
        // SAFETY: as above; its lines are read, and nothing else reads them yet.
        let names = unsafe {
            scope::dyads(self.rt.store, self.types.array_, bracket);
            scope::fill(self.types, bracket);
            declared_names(self.types, bracket)
        };
        carried::root_parser(self.rt.store, self.trie, self.types)
            .publish_pubs(&names)
            .map_err(|e| self.fail_at(word.start, e))?;
        tape.place(bracket);
        Ok(Constructed::Placed)
    }

    /// The nested pass over an imported file, whose lines land in `section`: the file read
    /// and run, then the (name, binding) pairs its lines declared, in declaration order. On
    /// failure the message is returned with `offset` at the stuck point.
    fn run_imported(&mut self, section: DyadPtr) -> Result<Vec<(String, DyadPtr)>, String> {
        let message = |e: ParseError| crate::report::parse_message(&e);
        // The file's pass is a program's: a copy its cells build is checked by their constructors,
        // and one its lines make as they run, none.
        let outer = self.rt.store.swap_copies(None);
        let read = self.read_lines(LinesEnd::TextEnd).and_then(|_| self.drain());
        let left = self.rt.store.swap_copies(outer);
        debug_assert!(left.is_none(), "each constructor puts back the list of copies it found");
        read.map_err(message)?;
        // SAFETY: `section` is the file's scope node, its lines read above.
        Ok(unsafe { declared_names(self.types, section) })
    }

    /// Sets where the parse stands each of `names`, a file's, that the gate read lets through: its
    /// `pub` names (›`file «path»` and `url «address»` reach a file; `import` sets its `pub` names
    /// where it stands‹ [[R375]]).
    pub(crate) fn publish_pubs(&mut self, names: &[(String, DyadPtr)]) -> Result<(), ParseError> {
        // SAFETY: each name is a binding dyad a file's pass built.
        let pubs: Vec<_> =
            names.iter().filter(|(_, b)| unsafe { self.read_gate(*b) }.is_ok()).cloned().collect();
        self.publish(&pubs)
    }

    /// Sets each of `pubs` where the parse stands, as a copy of the file's binding record that holds
    /// only its scope and line, so an end or a `lex_rank` written anywhere is the name's everywhere;
    /// one that [`Self::declaring_scopes`] hold already, or a live name for the same identity, is
    /// not set again (›Importing is dropping the text there, wrapped in its own scope‹ [[R306]]).
    pub(crate) fn publish(&mut self, pubs: &[(String, DyadPtr)]) -> Result<(), ParseError> {
        // A collision is the import's: reported where the import stands.
        let at = self.cx.pos;
        let here = self.declaring_scopes();
        for (name, exported) in pubs {
            // SAFETY: `exported` is a binding dyad the file's pass built, and every binding the
            // trie or the scopes hand back is one from the store.
            let same = unsafe {
                let origin = Binding::origin_of(*exported);
                let key = Binding::read(*exported).key(name);
                let held = self.trie.bindings_for_key(&key).is_some_and(|declared| {
                    here.iter()
                        .flat_map(|&s| declared.in_scope(s))
                        .any(|&r| Binding::origin_of(r) == origin)
                });
                let names = |r: DyadPtr| Binding::read(r).names(r);
                let identity = names(*exported);
                held || self
                    .cx
                    .scopes
                    .live_in(self.trie, name, *exported, &here)
                    .ok()
                    .flatten()
                    .is_some_and(|r| names(r) == identity)
            };
            if same {
                continue;
            }
            // SAFETY: as above.
            let binding =
                unsafe { Binding::copy_of(self.rt.store, self.types.binding_, *exported) };
            self.enter_binding(name, binding, at)?;
        }
        Ok(())
    }
}
