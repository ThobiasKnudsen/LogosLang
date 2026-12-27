// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `lex «…»`: the lexer as an identity. The node `[text, op]` lexes the text
//! against the scopes open when it runs and yields the fragment's handle, a
//! `parsing_tape` value a constructor splices with `tape.insert(k, lex «…»)`.
//! DESIGN ›Text is the quote‹. Beside it, the lexer a word at a time, over a text of the list of
//! all texts, as `extern` reaches it.

use super::callable::{self, Callables};
use super::{meta, Cx};
use crate::dyad;
use crate::dyad::DyadPtr;
use crate::parse::ListedText;
use crate::run::{RunError, Runtime};
use crate::store::Store;
use crate::Core;

#[derive(Debug, Clone, Copy)]
pub struct LexIds {
    pub lex: DyadPtr,
    pub leaf: DyadPtr,
}

/// At the rank `regex` and `import` have: a word that consumes raw text to
/// its right at discovery.
pub(crate) fn register(cx: &mut Cx, cs: &Callables) -> LexIds {
    let record = meta::operand_record(
        cx,
        meta::TUPLE_TAG,
        meta::prec::IMPORT,
        crate::parse::Assoc::Left,
        &["text", "op", "output_type"],
        &["text"],
    );
    let lex = cx.store.alloc_head(cx.type_, record);
    cx.declare("lex", lex);
    cx.metas.insert(lex, |p, _id, tape| p.construct_lex(tape));
    let leaf = callable::mint_native(cx.store, cs.callable, run, cs.seed_native);
    LexIds { lex, leaf }
}

pub(crate) fn build(store: &mut Store, types: &Core, text: DyadPtr) -> DyadPtr {
    store.alloc_words(types.lex.lex, &[text, types.lex.leaf, types.tape.parsing_tape])
}

/// A `lex «…»` node is the one value a tape fragment has in the seed.
///
/// # Safety
/// `node` must be null or a valid dyad from the store.
pub(crate) unsafe fn is_fragment(types: &Core, node: DyadPtr) -> bool {
    let d = types.through(node);
    !d.is_null() && dyad::ty(d) == types.lex.lex
}

/// The text a `lex «…»` node quotes, read without lexing it; none for any other node.
///
/// # Safety
/// `node` must be a valid dyad from the store.
pub(crate) unsafe fn quoted<'a>(types: &Core, node: DyadPtr) -> Option<&'a [u8]> {
    if dyad::ty(node) != types.lex.lex {
        return None;
    }
    let text = *(dyad::value(node) as *const DyadPtr);
    (!text.is_null() && dyad::ty(text) == types.string_).then(|| super::string::text(text))
}

/// The text operand runs to a string node's address.
fn run(rt: &mut Runtime, node: DyadPtr) -> Result<i64, RunError> {
    // SAFETY: `node` is a `lex` node from the store; its text operand is a reduced dyad.
    unsafe {
        let ops = dyad::value(node) as *const DyadPtr;
        let text = rt.run(*ops)? as DyadPtr;
        let text = text_in(rt.types(), text)?;
        Ok(rt.lex(text)? as i64)
    }
}

/// The text `node` holds, which stays as it is while the store lives.
///
/// # Safety
/// `node` must be null or a dyad from the store.
unsafe fn text_in<'a>(types: &Core, node: DyadPtr) -> Result<&'a str, RunError> {
    if node.is_null() || dyad::ty(node) != types.string_ {
        return Err(RunError::NotText);
    }
    std::str::from_utf8(super::string::text(node)).map_err(|_| RunError::NotText)
}

/// `(text := string) -> u32`: the number `text` gets in the list of all texts, where it stays.
///
/// # Safety
/// The last of `args` must be null or a dyad from the store.
pub(super) unsafe fn text_number(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., text] = args else { panic!("one word, got {}", args.len()) };
    let text = ListedText::new(text_in(rt.types(), text as DyadPtr)?);
    let listed = &mut rt.store().listed;
    let number = u32::try_from(listed.len()).expect("the list of all texts is full");
    listed.push(text);
    Ok(i64::from(number))
}

/// `(text := u32, byte := @mut u32, end := @dyad) -> @dyad`: the node of the next word at or after
/// the byte `byte` holds of the text `text` numbers, `byte` moved past the word; where no word is
/// left, `end`, and `byte` stays. A word that cannot be read gives the dyad that holds its error,
/// and `byte` moves past it too.
///
/// # Safety
/// The word before the last must be null or the address of a live `u32`.
pub(super) unsafe fn next(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let &[.., text, byte, end] = args else { panic!("three words, got {}", args.len()) };
    let byte = byte as *mut u32;
    if byte.is_null() {
        return Err(RunError::NullPointer);
    }
    let Some((word, after)) = rt.lex_next(text as u32, byte.read_unaligned())? else {
        return Ok(end);
    };
    byte.write_unaligned(after);
    Ok(word as i64)
}
