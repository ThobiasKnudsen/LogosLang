// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The operations the seed carries written in Logos, `+ * / %` in identities/arithmetic.logos:
//! read at its start, each taking its name from the native version the seed started with, which
//! then builds only what the files read before it wrote
//! (›A dependency cycle among core identities is broken with native versions first‹ [[R16]]).

use super::carried;
use crate::dyad::DyadPtr;
use crate::regex_trie::RegexTrie;
use crate::store::Store;
use crate::Core;

const FILE: &carried::File = &carried::ARITHMETIC;
/// The names the file declares in place of the native versions the seed started with.
const NAMES: [&str; 4] = ["+", "*", "/", "%"];

/// An operation written in Logos, and the native version whose name it took.
#[derive(Debug, Clone, Copy)]
pub struct Replaced {
    pub(crate) written: DyadPtr,
    pub(crate) native: DyadPtr,
}

/// Each name of the file with its native version, words only, so the core that holds them is
/// carried in the start graph as its other fields are.
pub type Written = [Replaced; NAMES.len()];

/// What a core holds until the file is read.
pub(super) const fn unread() -> Written {
    let null = std::ptr::null_mut();
    [Replaced { written: null, native: null }; NAMES.len()]
}

/// Takes the native versions out of the root before the file is read, so its `pub` names are set
/// there in their place, and keeps each with no operation written for it yet.
///
/// # Panics
/// Where the root holds no native version of a name the file declares: a defect of the seed.
pub(super) fn take_names(_: &mut Store, trie: &mut RegexTrie, core: &Core) {
    let natives = NAMES.map(|name| {
        trie.remove(&regex::escape(name), core.root_scope)
            .unwrap_or_else(|_| panic!("{}: the seed declares no `{name}`", FILE.path))
    });
    core.written.set(natives.map(|native| Replaced { written: std::ptr::null_mut(), native }));
}

/// Finds in `section`, the file's, the operation written for each native version.
///
/// # Errors
/// Where the file lacks one, what it lacks.
pub(super) fn read(
    _: &mut Store,
    trie: &mut RegexTrie,
    core: &Core,
    section: DyadPtr,
) -> Result<(), String> {
    let mut written = core.written.get();
    for (replaced, name) in written.iter_mut().zip(NAMES) {
        replaced.written = carried::name_in(trie, section, name)?.identity;
    }
    core.written.set(written);
    Ok(())
}
