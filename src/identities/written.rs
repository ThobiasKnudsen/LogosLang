// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The operations the files the seed carries write in Logos, such as `+ * / %` in
//! identities/arithmetic.logos: each takes its name from the native version the seed started with,
//! which then builds only what the files read before it wrote and what the seed hands it still
//! (›A dependency cycle among core identities is broken with native versions first‹ [[R16]]).

use super::carried::{self, File};
use crate::dyad::DyadPtr;
use crate::regex_trie::RegexTrie;
use crate::Core;

/// An operation written in Logos, and the native version whose name it took.
#[derive(Debug, Clone, Copy)]
pub struct Replaced {
    pub(crate) written: DyadPtr,
    pub(crate) native: DyadPtr,
}

/// A place for each operation over numbers, the first ones filled in the order the files that
/// write them are read, words only, so the core that holds them is carried in the start graph as
/// its other fields are.
pub type Written = [Replaced; super::instruction::MEMBERS.len()];

/// What a core holds until a file that writes an operation is read.
pub(super) const fn unread() -> Written {
    let null = std::ptr::null_mut();
    [Replaced { written: null, native: null }; super::instruction::MEMBERS.len()]
}

/// Takes the native version of each operation `file` writes out of the root before the file is
/// read, so its `pub` names are set there in their place, and keeps each with no operation written
/// for it yet, from the place returned on.
///
/// # Panics
/// Where the root holds no native version of a name the file writes: a defect of the seed.
pub(super) fn take(trie: &mut RegexTrie, core: &Core, file: &File) -> usize {
    let mut written = core.written.get();
    let first = written.iter().take_while(|r| !r.native.is_null()).count();
    for (i, name) in file.writes.iter().enumerate() {
        written[first + i].native = trie
            .remove(&regex::escape(name), core.root_scope)
            .unwrap_or_else(|_| panic!("{}: the seed declares no `{name}`", file.path));
    }
    core.written.set(written);
    first
}

/// Finds in `section`, the one `file` was read into, the operation written for each native
/// version [`take`] kept from the place `first` on.
///
/// # Errors
/// Where the file lacks one, what it lacks.
pub(super) fn find(
    trie: &RegexTrie,
    core: &Core,
    section: DyadPtr,
    file: &File,
    first: usize,
) -> Result<(), String> {
    let mut written = core.written.get();
    for (i, name) in file.writes.iter().enumerate() {
        written[first + i].written = carried::name_in(trie, section, name)?.identity;
    }
    core.written.set(written);
    Ok(())
}
