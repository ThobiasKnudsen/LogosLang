// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The files written in Logos that the seed carries and reads at every start, before any program,
//! each as an imported file is read: in its own section under the root, its `pub` names set there.
//! An `import` of the same text gives the section the start read it into, since a file loads once
//! per run (›Importing is dropping the text there, wrapped in its own scope‹ [[R306]]).

use crate::dyad::DyadPtr;
use crate::parse::{declared_names, LinesEnd, Parser, Resolved, ScopeStack};
use crate::regex_trie::RegexTrie;
use crate::store::Store;
use crate::Core;

/// A file the seed carries: its path in the repository, which a report names, and its text.
pub(super) struct File {
    pub(super) path: &'static str,
    pub(super) source: &'static str,
}

pub(super) static TYPE_MINT: File = File {
    path: "identities/type_mint.logos",
    source: include_str!("../../identities/type_mint.logos"),
};
pub(super) static ARRAY: File =
    File { path: "identities/array.logos", source: include_str!("../../identities/array.logos") };
pub(super) static ERROR: File =
    File { path: "identities/error.logos", source: include_str!("../../identities/error.logos") };
pub(super) static COLLECTIONS: File = File {
    path: "identities/collections.logos",
    source: include_str!("../../identities/collections.logos"),
};
pub(super) static ARITHMETIC: File = File {
    path: "identities/arithmetic.logos",
    source: include_str!("../../identities/arithmetic.logos"),
};
pub(super) static VEC: File =
    File { path: "identities/vec.logos", source: include_str!("../../identities/vec.logos") };
pub(super) static TYPE: File =
    File { path: "identities/type.logos", source: include_str!("../../identities/type.logos") };

static FILES: [&File; 7] = [&TYPE_MINT, &ARRAY, &ERROR, &VEC, &COLLECTIONS, &ARITHMETIC, &TYPE];

/// Each file of [`FILES`]: its path and its text.
#[cfg(test)]
pub(crate) fn files() -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES.iter().map(|f| (f.path, f.source))
}

/// The section each file of [`FILES`] was read into, at its place there, then in a test build the
/// section of the one file the test reads after the start; null until it is read. Words only, so
/// the core that holds them is carried in the start graph as its other fields are.
pub type Sections = [DyadPtr; FILES.len() + cfg!(test) as usize];

/// The place in [`Sections`] of the file a test reads after the start.
#[cfg(test)]
const AFTER_START: usize = FILES.len();

/// What a core holds until the files are read.
pub(super) const fn unread() -> Sections {
    [std::ptr::null_mut(); FILES.len() + cfg!(test) as usize]
}

/// Reads `file`, one the seed carries, as the start reads it; returns its section.
///
/// # Panics
/// Where the file the seed was built with does not parse or run, or the root refuses one of its
/// `pub` names: a defect of the seed.
pub(super) fn read(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &mut Core,
    file: &'static File,
) -> DyadPtr {
    let at = FILES.iter().position(|&f| std::ptr::eq(f, file)).expect("a file the seed carries");
    read_at(store, trie, core, at, file).unwrap_or_else(|message| panic!("{message}"))
}

/// Reads `file` after the start as the start reads a file it carries, its section kept in the
/// place for such a file; the report of its first error.
///
/// # Panics
/// Where a file was read after the start already.
#[cfg(test)]
pub(super) fn read_after_start(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &mut Core,
    file: &File,
) -> Result<(), String> {
    assert!(core.carried[AFTER_START].is_null(), "one file is read after the start");
    read_at(store, trie, core, AFTER_START, file).map(|_| ())
}

/// Reads `source` after the start as [`read_after_start`] reads a file.
///
/// # Panics
/// As [`read_after_start`].
#[cfg(test)]
pub(crate) fn read_text_after_start(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &mut Core,
    source: &'static str,
) -> Result<(), String> {
    read_after_start(store, trie, core, &File { path: "after_start.logos", source })
}

/// Reads `file` into a section of its own under the root, kept at `at` in the core's sections so
/// its names live for the run, and gives the root its `pub` names, as an `import` there would;
/// returns the section, or the report of the first error, which names the line.
fn read_at(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &mut Core,
    at: usize,
    file: &File,
) -> Result<DyadPtr, String> {
    let mut scopes = ScopeStack::new();
    scopes.push(core.root_scope);
    // SAFETY: the root scope is a scope node from the store.
    let section = unsafe { scopes.open_new(store, core.scope) };
    core.carried[at] = section;
    let core = &*core;
    let mut p = Parser::new(file.source, store, trie, core, scopes).reading_start();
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
    Some((core.carried[at], FILES[at].source)).filter(|(section, _)| !section.is_null())
}

/// Whether `scope` is a section a file was read into as the start reads one.
pub(crate) fn is_section(core: &Core, scope: DyadPtr) -> bool {
    !scope.is_null() && core.carried.contains(&scope)
}

/// What `name` names in `scope`.
///
/// # Panics
/// Where `scope` declares no `name`: a defect of the file the seed was built with.
pub(super) fn name_in(trie: &RegexTrie, scope: DyadPtr, file: &File, name: &str) -> Resolved {
    let mut names = ScopeStack::new();
    names.push(scope);
    names.resolve(trie, name).unwrap_or_else(|_| panic!("{}: no `{name}`", file.path))
}

/// Gives the root `names`, each with the binding a carried file declared it by, whatever its gates.
///
/// # Panics
/// Where the root refuses a name: a defect of the seed.
pub(super) fn publish(
    store: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    file: &File,
    names: &[(String, DyadPtr)],
) {
    root_parser(store, trie, core)
        .publish(names)
        .unwrap_or_else(|e| panic!("{}: {}", file.path, crate::report::parse_message(&e)));
}

/// A parse that stands in the root and reads nothing, which sets names there.
fn root_parser<'a>(store: &'a mut Store, trie: &'a mut RegexTrie, core: &'a Core) -> Parser<'a> {
    let mut root = ScopeStack::new();
    root.push(core.root_scope);
    Parser::new("", store, trie, core, root)
}
