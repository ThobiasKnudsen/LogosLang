// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The files written in Logos that the seed carries and reads at every start, before any program,
//! each as an imported file is read: in its own section in the start's scope, its `pub` names set
//! in the root, a file it imports read first, once. An `import` of the same text gives the section
//! the start read it into, since a file loads once per run (›Importing is dropping the text there,
//! wrapped in its own scope‹ [[R306]]).

use std::cell::Cell;
use std::path::{Component, Path, PathBuf};

use super::meta;
use crate::dyad::DyadPtr;
use crate::parse::{declared_names, LinesEnd, ParseError, Parser, Resolved, ScopeStack};
use crate::regex_trie::RegexTrie;
use crate::store::Store;
use crate::Core;

/// What the seed takes from the section a carried file was read into; where the file lacks it,
/// what it lacks.
type After = fn(&mut Store, &mut RegexTrie, &Core, DyadPtr) -> Result<(), String>;

/// A file the seed carries: its path in the repository, which a report names and an `import`
/// reaches it by, its text, the operations it writes in place of their native versions, and what
/// the seed takes from it.
pub(super) struct File {
    pub(super) path: &'static str,
    pub(super) source: &'static str,
    pub(super) writes: &'static [&'static str],
    pub(super) after: Option<After>,
}

impl File {
    /// A file the seed reads and does nothing more around.
    pub(super) const fn plain(path: &'static str, source: &'static str) -> Self {
        File { path, source, writes: &[], after: None }
    }
}

pub(super) static TYPE_MINT: File = File {
    after: Some(super::type_mint::read),
    ..File::plain("identities/type_mint.logos", include_str!("../../identities/type_mint.logos"))
};
pub(super) static ARRAY: File =
    File::plain("identities/array.logos", include_str!("../../identities/array.logos"));
pub(super) static ERROR: File = File {
    after: Some(super::error::read),
    ..File::plain("identities/error.logos", include_str!("../../identities/error.logos"))
};
pub(super) static COLLECTIONS: File =
    File::plain("identities/collections.logos", include_str!("../../identities/collections.logos"));
pub(super) static ARITHMETIC: File = File {
    writes: &["+", "*", "/", "%"],
    ..File::plain("identities/arithmetic.logos", include_str!("../../identities/arithmetic.logos"))
};
pub(super) static VEC: File =
    File::plain("identities/vec.logos", include_str!("../../identities/vec.logos"));
pub(super) static TYPE: File =
    File::plain("identities/type.logos", include_str!("../../identities/type.logos"));
pub(super) static FN: File =
    File::plain("identities/fn.logos", include_str!("../../identities/fn.logos"));
pub(super) static CRANELIFT: File =
    File::plain("identities/cranelift.logos", include_str!("../../identities/cranelift.logos"));

/// Every file the seed carries, read in the order their imports give, and in this order where
/// they give none.
static FILES: [&File; 9] = [
    // stand-in for #1017
    &TYPE_MINT,
    // stand-in for #1016
    &ARRAY,
    // stand-in for #1020
    &ERROR,
    &VEC,
    &COLLECTIONS,
    &ARITHMETIC,
    &TYPE,
    &FN,
    &CRANELIFT,
];

/// Each file of [`FILES`]: its path and its text.
#[cfg(test)]
pub(crate) fn files() -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES.iter().map(|f| (f.path, f.source))
}

/// How many files a test reads after the start, each as the start reads one.
const AFTER_START_PLACES: usize = if cfg!(test) { 2 } else { 0 };

/// The section each file of [`FILES`] was read into, at its place there, then in a test build the
/// sections of the files the test reads after the start; null until it is read. Words only, so
/// the core that holds them is carried in the start graph as its other fields are.
pub type Sections = [Cell<DyadPtr>; FILES.len() + AFTER_START_PLACES];

/// The place in [`Sections`] of the first file a test reads after the start.
#[cfg(test)]
const AFTER_START: usize = FILES.len();

/// What a core holds until the files are read.
pub(super) const fn unread() -> Sections {
    [const { Cell::new(std::ptr::null_mut()) }; FILES.len() + AFTER_START_PLACES]
}

/// Reads every file the seed carries, as the start reads them.
///
/// # Errors
/// The report of the first file the start refuses: one the seed was built with that does not
/// parse or run, whose `pub` names the root refuses, or whose imports close a cycle.
pub(super) fn read_all(store: &mut Store, trie: &mut RegexTrie, core: &Core) -> Result<(), String> {
    Start::new(core, FILES.iter().copied().zip(0..).collect()).read_unread(store, trie, core)
}

/// Reads `files` after the start as the start reads the files it carries, each section kept in a
/// place for such a file; the report of the first error.
///
/// # Panics
/// Where files were read after the start already, or more than there are places for.
#[cfg(test)]
pub(super) fn read_after_start(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    files: &[File],
) -> Result<(), String> {
    let places = &core.carried[AFTER_START..];
    assert!(places.iter().all(|s| s.get().is_null()), "files are read after the start once");
    assert!(files.len() <= places.len(), "a test reads at most {} files", places.len());
    let mut list: Vec<(&File, usize)> = FILES.iter().copied().zip(0..).collect();
    list.extend(files.iter().zip(AFTER_START..));
    Start::new(core, list).read_unread(store, trie, core)
}

/// Reads `file` as the start reads a file it carries, listed before every one of them and in place
/// of the one at its path, on a core that has read none yet; the report of the first error.
///
/// # Panics
/// Where the core has read a file already.
#[cfg(test)]
pub(super) fn read_first(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    file: &File,
) -> Result<(), String> {
    assert!(core.carried.iter().all(|s| s.get().is_null()), "the start has read no file yet");
    let mut list = vec![(file, AFTER_START)];
    list.extend(FILES.iter().copied().zip(0..).filter(|(f, _)| f.path != file.path));
    Start::new(core, list).read_unread(store, trie, core)
}

/// Reads `source` after the start as [`read_after_start`] reads a file, one standing beside the
/// files the seed carries, so an `import` there reaches them.
///
/// # Panics
/// As [`read_after_start`].
#[cfg(test)]
pub(crate) fn read_text_after_start(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    source: &'static str,
) -> Result<(), String> {
    read_after_start(store, trie, core, &[File::plain("identities/after_start.logos", source)])
}

/// How far a start has read a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Unread,
    Reading,
    Read,
}

/// The files one start reads, each with the place of its section in the core's sections and how
/// far it is read: a file one of them imports is read there, first, and once.
pub(crate) struct Start<'f> {
    files: Vec<(&'f File, usize)>,
    marks: Vec<Cell<Mark>>,
}

impl<'f> Start<'f> {
    /// The start of `files`, each read already where the core holds its section.
    fn new(core: &Core, files: Vec<(&'f File, usize)>) -> Self {
        let mark = |at: usize| {
            if core.carried[at].get().is_null() {
                Mark::Unread
            } else {
                Mark::Read
            }
        };
        let marks = files.iter().map(|&(_, at)| Cell::new(mark(at))).collect();
        Start { files, marks }
    }

    /// Reads each file not read yet, in the order of the list where no import read it first.
    fn read_unread(
        &self,
        store: &mut Store,
        trie: &mut RegexTrie,
        core: &Core,
    ) -> Result<(), String> {
        for i in 0..self.files.len() {
            if self.marks[i].get() == Mark::Unread {
                self.read(store, trie, core, i)?;
            }
        }
        Ok(())
    }

    /// The path in the repository of the file at `path`, joined to the folder of the file that
    /// reaches it, with its text; `None` where the start reads no file there.
    pub(crate) fn reach(&self, path: &Path) -> Option<(PathBuf, &'static str)> {
        let path = lexical(path);
        let &(file, _) = self.files.iter().find(|(f, _)| Path::new(f.path) == path)?;
        Some((path, file.source))
    }

    /// The section of the file at `path`, a path [`Start::reach`] gave, with its text: read now
    /// where it is not yet, and refused where it is being read, which closes a cycle. `written` is
    /// the path as the `file «…»` wrote it, which a report names.
    pub(crate) fn import(
        &self,
        store: &mut Store,
        trie: &mut RegexTrie,
        core: &Core,
        path: &Path,
        written: &str,
    ) -> Result<(DyadPtr, &'static str), ParseError> {
        let i = self.files.iter().position(|(f, _)| Path::new(f.path) == path);
        let i = i.expect("a path the start reaches");
        let (file, at) = self.files[i];
        let section = match self.marks[i].get() {
            Mark::Read => core.carried[at].get(),
            Mark::Reading => return Err(ParseError::ImportCycle(written.to_owned())),
            Mark::Unread => self.read(store, trie, core, i).map_err(|rendered| {
                ParseError::ImportFailed { path: written.to_owned(), rendered }
            })?,
        };
        Ok((section, file.source))
    }

    /// Reads the file at `i` in the list, with what the seed does around it.
    fn read(
        &self,
        store: &mut Store,
        trie: &mut RegexTrie,
        core: &Core,
        i: usize,
    ) -> Result<DyadPtr, String> {
        let (file, at) = self.files[i];
        self.marks[i].set(Mark::Reading);
        let natives = super::written::take(trie, core, file);
        let section = read_at(store, trie, core, self, at, file)?;
        let lacking = |lacks: String| format!("{}: {lacks}", file.path);
        super::written::find(trie, core, section, file, natives).map_err(lacking)?;
        if let Some(after) = file.after {
            after(store, trie, core, section).map_err(lacking)?;
        }
        self.marks[i].set(Mark::Read);
        Ok(section)
    }
}

/// `path` with each `.` left out and each `..` taking off the folder before it, the file system
/// never asked: the start reads only the files the seed carries.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Reads `file` into a section of its own in the start's scope, kept at `at` in the core's sections
/// so its names live for the run, and gives the root its `pub` names, as an `import` there would;
/// returns the section, or the report of the first error, which names the line.
fn read_at(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    start: &Start,
    at: usize,
    file: &File,
) -> Result<DyadPtr, String> {
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    scopes.push(core.start_scope);
    // SAFETY: both scopes are scope nodes from the store, and so is the one opened in them.
    let section = unsafe {
        let section = scopes.open_new(store, core.scope);
        crate::identities::scope::mark_section(section);
        section
    };
    core.carried[at].set(section);
    let mut p = Parser::new(file.source, store, trie, core, scopes).reading_start(start, file.path);
    let read = p.read_lines(LinesEnd::TextEnd).and_then(|_| p.finish());
    if let Err(e) = read {
        let message = crate::report::parse_message(&e);
        return Err(crate::report::render(file.path, file.source, p.offset(), &message));
    }
    p.hand_exit();
    // SAFETY: `section` is the scope node the file's lines landed in.
    let names = unsafe { declared_names(core, section) };
    root_parser(store, trie, core)
        .publish_pubs(&names)
        .map_err(|e| format!("{}: {}", file.path, crate::report::parse_message(&e)))?;
    Ok(section)
}

/// The section the start read the carried file whose text is `text` into, with that text; `None`
/// for any other text, or before the start read it.
pub(crate) fn section_of(core: &Core, text: &str) -> Option<(DyadPtr, &'static str)> {
    let at = FILES.iter().position(|f| f.source == text)?;
    let section = core.carried[at].get();
    (!section.is_null()).then_some((section, FILES[at].source))
}

/// Whether `scope` is a section a file was read into as the start reads one, or a bracket of the
/// version there, whose names live as the section's do.
///
/// # Safety
/// `scope` must be null or a scope node from the store.
pub(crate) unsafe fn is_section(core: &Core, scope: DyadPtr) -> bool {
    // SAFETY: the caller's contract.
    !scope.is_null()
        && (core.carried.iter().any(|s| s.get() == scope)
            || unsafe { super::version::is_bracket(core, scope) })
}

/// What `name` names in `scope`, a part of a carried file.
///
/// # Errors
/// Where `scope` declares no `name`, what the file lacks.
pub(super) fn name_in(trie: &RegexTrie, scope: DyadPtr, name: &str) -> Result<Resolved, String> {
    let mut names = ScopeStack::new();
    names.push(scope);
    names.resolve(trie, name).map_err(|_| format!("declares no `{name}`, which the seed reads"))
}

/// The type `name` names in `scope`, a part of a carried file, and the scope its members are
/// declared in.
///
/// # Errors
/// Where `scope` declares no `name`, or `name` names no type with members, what the file lacks.
pub(super) fn type_in(
    trie: &RegexTrie,
    scope: DyadPtr,
    name: &str,
) -> Result<(DyadPtr, DyadPtr), String> {
    let t = name_in(trie, scope, name)?.identity;
    // SAFETY: `t` is the dyad a name of `scope` holds, and `body_of` reads only one with a record.
    let body = unsafe { meta::kind_of(t).map(|_| meta::body_of(t)) };
    match body {
        Some(body) if !body.is_null() => Ok((t, body)),
        _ => Err(format!("`{name}` is no type with members, and the seed reads its members")),
    }
}

/// The function `name` names in `scope`, a part of a carried file.
///
/// # Errors
/// Where `scope` declares no `name`, or `name` names no function, what the file lacks.
pub(super) fn function_in(trie: &RegexTrie, scope: DyadPtr, name: &str) -> Result<DyadPtr, String> {
    let f = name_in(trie, scope, name)?.identity;
    // SAFETY: `f` is the dyad a name of `scope` holds.
    if unsafe { meta::is_function(f) } {
        Ok(f)
    } else {
        Err(format!("`{name}` is no function, and the seed calls it"))
    }
}

/// Gives the root `names`, each with the binding a carried file declared it by, whatever its gates.
///
/// # Errors
/// Where the root refuses a name, why.
pub(super) fn publish(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    names: &[(String, DyadPtr)],
) -> Result<(), String> {
    root_parser(store, trie, core).publish(names).map_err(|e| crate::report::parse_message(&e))
}

/// A parse that stands in the root and reads nothing, which sets names there.
pub(crate) fn root_parser<'a>(
    store: &'a mut Store,
    trie: &'a mut RegexTrie,
    core: &'a Core,
) -> Parser<'a> {
    let mut root = ScopeStack::new();
    root.push(core.root_scope);
    Parser::new("", store, trie, core, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file the start reads that lacks what the seed takes from it stops the start, the report
    /// naming the file and what it lacks, as every other refusal of a carried file does
    /// (›Importing is dropping the text there, wrapped in its own scope‹ [[R306]]).
    #[test]
    fn a_file_the_start_reads_that_lacks_what_the_seed_takes_stops_it_naming_both() {
        for (source, want) in [
            ("x := i32 1", "declares no `type_mint`, which the seed reads"),
            (
                "type_mint := i32 1",
                "`type_mint` is no type with members, and the seed reads its members",
            ),
            (
                "type_mint := type ( step := static pub i32 1 )",
                "`step` is no function, and the seed calls it",
            ),
        ] {
            let mut store = Store::new();
            let mut trie = RegexTrie::new();
            let core =
                Core::build(&mut store, &mut trie).expect("the start reads every carried file");
            let file = File {
                after: Some(super::super::type_mint::read),
                ..File::plain("identities/after_start.logos", source)
            };
            let report = read_after_start(&mut store, &mut trie, &core, &[file]);
            assert_eq!(report, Err(format!("identities/after_start.logos: {want}")), "{source}");
        }
    }
}
