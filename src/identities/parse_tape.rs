// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! What identities/parse_tape.logos reaches in Rust: the scope Rust keeps beside each one
//! identities/scope.logos reads, and the one `parse` every word built in Rust shares there.

use crate::dyad::DyadPtr;
use crate::parse::{Beside, LogosStep, Stands};
use crate::run::{RunError, Runtime};

/// Finds in `section`, identities/parse_tape.logos's, the `parse` every word built in Rust shares,
/// and what gives Rust the word before a place.
///
/// # Errors
/// Where the file declares no such functions, what it lacks.
#[cfg(test)]
pub(super) fn read(
    _: &mut crate::store::Store,
    trie: &mut crate::regex_trie::RegexTrie,
    core: &crate::Core,
    section: DyadPtr,
) -> Result<(), String> {
    core.parse_in_rust.set(super::carried::function_in(trie, section, "parse_in_rust")?);
    core.word_before.set(super::carried::function_in(trie, section, "_word_before")?);
    Ok(())
}

/// `(scope := @dyad, text := u32, byte := u32) -> void`: `scope` starts to read the text `text`
/// numbers at `byte`.
///
/// # Safety
/// `scope` must be a dyad from the store.
pub(super) unsafe fn scope_opens(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., scope, text, byte] = args else { panic!("three words, got {}", args.len()) };
    let step = LogosStep::Opens { scope: scope as DyadPtr, number: text as u32, byte: byte as u32 };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(step) }
}

/// `(line := @dyad) -> void`: the innermost scope has finished `line`, `&void` where
/// nothing is left of it.
///
/// # Safety
/// `line` must be a dyad from the store.
pub(super) unsafe fn scope_line(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., line] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Line(line as DyadPtr)) }
}

/// `(scope := @dyad) -> void`: `scope` has read its last line.
///
/// # Safety
/// `scope` must be a dyad from the store.
pub(super) unsafe fn scope_ends(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., scope] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Ends(scope as DyadPtr)) }
}

/// `(scope := @dyad) -> void`: `scope` is left, and ends here where an error kept it from its last
/// line.
///
/// # Safety
/// `scope` must be a dyad from the store.
pub(super) unsafe fn scope_leaves(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., scope] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Leaves(scope as DyadPtr)) }
}

/// `(word := @dyad, beside := @mut _beside) -> void`: runs the `parse` of `word` over the words
/// `beside` it, which it is given back what became of.
///
/// # Safety
/// `word` must be a dyad from the store, and `beside` null or the address of a live `_beside` of
/// such dyads.
pub(super) unsafe fn parse_word(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., word, beside] = args else { panic!("two words, got {}", args.len()) };
    let beside = beside as *mut Beside;
    if beside.is_null() {
        return Err(RunError::NullPointer);
    }
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Word { word: word as DyadPtr, beside }) }
}

/// `(stands := @mut _stands) -> void`: the next word of the line that the last `parse` left standing
/// for something else, written into `stands`.
///
/// # Safety
/// `stands` must be null or the address of a live `_stands`.
pub(super) unsafe fn stands(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., stands] = args else { panic!("one word, got {}", args.len()) };
    let stands = stands as *mut Stands;
    if stands.is_null() {
        return Err(RunError::NullPointer);
    }
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Stands(stands)) }
}

/// `(d := @dyad) -> bool`: whether `d` is no place of type `type` or `dyad` that holds nothing yet,
/// once the lines before it have run.
///
/// # Safety
/// `d` must be a dyad from the store.
pub(super) unsafe fn holds(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., d] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::Holds(d as DyadPtr)) }
}

/// `(d := @dyad) -> @dyad`: the type whose `parse` the word `d` runs, its value's type where that
/// fills one, and else `d`.
///
/// # Safety
/// `d` must be a dyad from the store.
pub(super) unsafe fn run_by(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., d] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::RunBy(d as DyadPtr)) }
}

/// `(d := @dyad) -> @dyad`: what the bracket `d` gives, where that is a type or a value whose type
/// fills `parse`, and else `&void`.
///
/// # Safety
/// `d` must be a dyad from the store.
pub(super) unsafe fn bracket_wakes(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., d] = args else { panic!("one word, got {}", args.len()) };
    // SAFETY: the caller's contract.
    unsafe { rt.logos_step(LogosStep::BracketWakes(d as DyadPtr)) }
}
