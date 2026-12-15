// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The spellings a bracket's own lines declare, in force from the `:=` that declares each to the
//! bracket's closer while its text is read and nothing of it is built (›A scope is read by the
//! `lexer` its lines find; …‹ [[R409]]).

use std::ops::Range;

use super::types::LEX_RANK;
use super::*;

/// The rank a type body's `lex_rank = …` line writes, as far as its text tells.
#[derive(Clone, Copy)]
pub(super) enum WrittenRank {
    Number(f64),
    /// Known only once the line is built.
    Computed,
}

/// A bracket whose text is being read.
#[derive(Default)]
pub(super) struct Level {
    /// The scope its spellings stand in, opened with the first.
    scope: Option<DyadPtr>,
    /// The key of each of its spellings, and its binding.
    spellings: Vec<(String, DyadPtr)>,
    line: Line,
    pub(super) rank: Option<WrittenRank>,
}

/// The line being read.
#[derive(Default)]
struct Line {
    /// The identity and the extent of its last two tokens, the nearer last.
    last: [Option<(DyadPtr, Range<usize>)>; 2],
    /// The binding of the spelling it declares.
    declares: Option<DyadPtr>,
    /// Where the value of its `lex_rank =` starts.
    rank_from: Option<usize>,
}

impl Parser<'_> {
    /// `r`, the token at `at`, read on the line of `level` it stands on.
    pub(super) fn read_in_line(&mut self, level: &mut Level, at: usize, r: &Resolved) {
        let types = self.types;
        let id = r.identity;
        if id == types.hash_ {
            return;
        }
        let source = self.cx.source;
        if id == types.sep_ || self.is_closer(id) {
            let line = std::mem::take(&mut level.line);
            if let (Some(from), [_, Some((_, last))]) = (line.rank_from, &line.last) {
                level.rank = Some(written_rank(&source[from..last.end]));
            }
            return;
        }
        let end = at + r.matched;
        let declares = r.binding == types.declare_binding;
        match &level.line.last {
            [Some((word, _)), Some((quote, text))]
                if declares
                    && *quote == types.quote_
                    && (*word == types.lex.lex || *word == types.regex_) =>
            {
                let (pattern, quote) = (*word == types.regex_, text.start);
                let text = crate::identities::string::read(source, quote).ok();
                let text = text.and_then(|text| String::from_utf8(text.text(source)).ok());
                level.line.declares = text.and_then(|text| self.foresee(level, pattern, &text));
            }
            [_, Some((_, word))] if declares && self.cx.pairs.name_cuts(&source[word.clone()]) => {
                let name = &source[word.clone()];
                self.foresee(level, false, name);
            }
            [None, Some((_, word))] if id == types.assign && source[word.clone()] == *LEX_RANK => {
                level.line.rank_from = Some(end);
            }
            _ => {}
        }
        level.line.last.rotate_left(1);
        level.line.last[1] = Some((id, at..end));
    }

    /// The bracket the line's last token opened is read, and its lines write `rank`: the rank of
    /// the spelling the line declares where the bracket is the body of a `type`. A computed one
    /// leaves the text after it read without the spelling.
    pub(super) fn rank_in_line(&mut self, level: &mut Level, rank: Option<WrittenRank>) {
        let (Some(binding), Some(rank)) = (level.line.declares, rank) else {
            return;
        };
        if !matches!(&level.line.last, [Some((word, _)), _] if *word == self.types.type_) {
            return;
        }
        match rank {
            // SAFETY: `binding` was minted by `foresee`, with its name.
            WrittenRank::Number(rank) => unsafe { Binding::foresee_lex_rank(binding, rank) },
            WrittenRank::Computed => {
                level.line.declares = None;
                if let Some(i) = level.spellings.iter().position(|&(_, b)| b == binding) {
                    let (key, _) = level.spellings.swap_remove(i);
                    self.forget(level.scope, &key);
                }
            }
        }
    }

    /// The spelling `text`, a pattern when `pattern`, in force for the rest of `level`; one that
    /// cannot be declared is left for the build to refuse.
    fn foresee(&mut self, level: &mut Level, pattern: bool, text: &str) -> Option<DyadPtr> {
        if text.is_empty() {
            return None;
        }
        let scope = *level.scope.get_or_insert_with(|| self.open_scope());
        let binding = self.mint_binding(std::ptr::null_mut(), scope, text.as_bytes());
        // SAFETY: `binding` was just minted.
        let key = unsafe {
            Binding::set_pattern(binding, pattern);
            Binding::set_building(binding, true);
            Binding::read(binding).key(text)
        };
        self.trie.insert_cutting_alike(&key, scope, binding).ok()?;
        level.spellings.push((key, binding));
        Some(binding)
    }

    /// The end of `level`'s text: its spellings cut no text after it.
    pub(super) fn leave(&mut self, level: &mut Level) {
        for (key, _) in std::mem::take(&mut level.spellings) {
            self.forget(level.scope, &key);
        }
        if level.scope.take().is_some() {
            self.cx.scopes.pop();
        }
    }

    fn forget(&mut self, scope: Option<DyadPtr>, key: &str) {
        let gone = scope.map(|scope| self.trie.remove_cutting_alike(key, scope));
        debug_assert!(matches!(gone, Some(Ok(_))), "{key} was entered in the level's scope");
    }
}

/// The rank `text` writes: a number is its own value, all else is built before it is known.
fn written_rank(text: &str) -> WrittenRank {
    let text = text.trim();
    let digits = text.strip_prefix('-').unwrap_or(text);
    let number = digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let rank = number.then(|| text.parse().ok()).flatten();
    rank.map_or(WrittenRank::Computed, WrittenRank::Number)
}
