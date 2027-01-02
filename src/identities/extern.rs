// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `extern «name» fn (…) -> T`: a function of that signature whose body is the Rust function the
//! seed exports as `name`, called as a compiled function is. Only the files the start reads see
//! the word. ›Foreign code is a declaration, and the C ABI is the common language‹ [[R186]]

use super::cranelift::translate;
use super::{callable, entries, fn_mod, lex, membership, meta, parse_tape, scope, Cx};
use crate::dyad::DyadPtr;
use crate::parse::{Assoc, EFFECT_RUNS, EFFECT_UNSEEN};
use crate::run::{interpret_step, Context, MachineFn};
use crate::store::Store;
use crate::Core;

/// A Rust function that `extern` reaches by `name`.
pub(crate) struct Exported {
    name: &'static str,
    pub(crate) entry: MachineFn,
    /// The [`EFFECT_RUNS`] and [`EFFECT_UNSEEN`] bits of the Rust code.
    pub(crate) effect: u64,
}

/// The row of `$work`, an `unsafe fn(&mut Runtime, &[i64]) -> Result<i64, RunError>`, whose error
/// or panic never crosses into machine code.
///
/// `$work` gets the words a call hands a compiled function, and gives 0 for `void`. Where the
/// function returns a record, the first word is the address of the result's place, which `$work`
/// fills and gives back. A `static` function's value is a word before the written arguments, and is
/// no value where the function is reached without one, so `$work` counts its arguments from the
/// last word and reads no value. Nothing checks the signature a file writes against the words
/// `$work` reads.
macro_rules! exported {
    ($name:literal, $work:path, $effect:expr) => {{
        unsafe extern "C" fn entry(ctx: *mut Context, argv: *const i64, argc: usize) -> i64 {
            // SAFETY: the caller hands its live context and the `argc` words at `argv`, which is
            // null where there are none.
            unsafe {
                interpret_step(ctx, |rt| {
                    let args = if argc == 0 { &[] } else { std::slice::from_raw_parts(argv, argc) };
                    $work(rt, args)
                })
            }
        }
        Exported { name: $name, entry, effect: $effect }
    }};
}

/// Every Rust function `extern` reaches.
const EXPORTED: &[Exported] = &[
    exported!("logos_pointer_made_by_at", membership::pointer_made_by_at, 0),
    exported!("logos_translate", translate::translate, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_fn_head", fn_mod::head, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_fn_signature", fn_mod::signature_over, 0),
    exported!("logos_fn_body", fn_mod::body, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_key_hash", entries::key_hash, 0),
    exported!("logos_key_slot", entries::key_slot, 0),
    exported!("logos_text_number", lex::text_number, EFFECT_RUNS),
    exported!("logos_lex_next", lex::next, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_scope_opens", parse_tape::scope_opens, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_scope_line", parse_tape::scope_line, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_side_word", parse_tape::side_word, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_scope_ends", parse_tape::scope_ends, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_scope_leaves", parse_tape::scope_leaves, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_parse_word", parse_tape::parse_word, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_stands", parse_tape::stands, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_holds", parse_tape::holds, EFFECT_RUNS | EFFECT_UNSEEN),
    exported!("logos_run_by", parse_tape::run_by, EFFECT_RUNS),
    exported!("logos_bracket_wakes", parse_tape::bracket_wakes, EFFECT_RUNS),
    #[cfg(test)]
    exported!("logos_test_digits", tested::digits, 0),
    #[cfg(test)]
    exported!("logos_test_seven", tested::seven, 0),
    #[cfg(test)]
    exported!("logos_test_words", tested::words, 0),
    #[cfg(test)]
    exported!("logos_test_given", tested::given, 0),
    #[cfg(test)]
    exported!("logos_test_half", tested::half, 0),
    #[cfg(test)]
    exported!("logos_test_fill", tested::fill, EFFECT_RUNS),
    #[cfg(test)]
    exported!("logos_test_panic", tested::panic, 0),
    #[cfg(test)]
    exported!("logos_test_refuse", tested::refuse, 0),
    #[cfg(test)]
    exported!("logos_test_seen", tested::seen, EFFECT_RUNS),
];

pub(crate) fn find(name: &str) -> Option<&'static Exported> {
    EXPORTED.iter().find(|e| e.name == name)
}

/// The machine code of a function whose body is the Rust function behind `entry`.
pub(crate) fn code(store: &mut Store, core: &Core, entry: MachineFn) -> DyadPtr {
    callable::mint(store, core.callable_, entry as usize, core.conv_container)
}

/// The word, and the scope that holds it alone, which only a file the start reads stands in
/// (›Effect identities are fail-closed; pure computation is ambient‹ [[R89]]).
pub(super) fn register(cx: &mut Cx, scope_ty: DyadPtr) -> (DyadPtr, DyadPtr) {
    let start_scope = scope::mint(cx.store, scope_ty, cx.root_scope, 1, 0);
    let record = meta::token_record(cx, meta::prec::IMPORT, Assoc::Left, &[]);
    let extern_ = cx.store.alloc_head(cx.type_, record);
    cx.declare_in(start_scope, "extern", extern_);
    cx.metas.insert(extern_, |p, _id, tape| p.construct_extern(tape));
    (extern_, start_scope)
}

/// What the tests' Logos files reach.
#[cfg(test)]
pub(super) mod tested {
    use super::super::{binding::Binding, error, string};
    use crate::dyad::{self, DyadPtr};
    use crate::run::{RunError, Runtime};

    thread_local! {
        /// What [`seen`] noted on this thread.
        pub(crate) static SEEN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// `(a := i64, b := i64, c := i64) -> i64`, each argument in a decimal place of its own.
    pub(super) unsafe fn digits(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        let [.., a, b, c] = args else { panic!("three words, got {}", args.len()) };
        Ok(a * 100 + b * 10 + c)
    }

    /// `() -> i64`.
    pub(super) unsafe fn seven(_: &mut Runtime, _: &[i64]) -> Result<i64, RunError> {
        Ok(7)
    }

    /// `(…) -> i64`, how many words the call hands it.
    pub(super) unsafe fn words(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        Ok(args.len() as i64)
    }

    /// `() -> i64`, 1 where the call hands it a value, 0 where the value's word is none.
    pub(super) unsafe fn given(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        Ok(i64::from(args.first().is_some_and(|&value| value != 0)))
    }

    /// `(x := f64) -> f64`.
    pub(super) unsafe fn half(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        let x = f64::from_bits(args[args.len() - 1] as u64);
        Ok((x / 2.0).to_bits() as i64)
    }

    /// `(to := @mut i64, value := i64) -> void`.
    ///
    /// # Safety
    /// The word before the last must be the address of a live `i64`.
    pub(super) unsafe fn fill(_: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        let [.., to, value] = args else { panic!("two words, got {}", args.len()) };
        *(*to as *mut i64) = *value;
        Ok(0)
    }

    /// `() -> i64`.
    pub(super) unsafe fn panic(_: &mut Runtime, _: &[i64]) -> Result<i64, RunError> {
        panic!("the tested function panics")
    }

    /// `() -> i64`.
    pub(super) unsafe fn refuse(_: &mut Runtime, _: &[i64]) -> Result<i64, RunError> {
        Err(RunError::MissingKey)
    }

    /// `(word := @dyad, byte := u32, scope := @dyad) -> void`: notes `byte` and what `word` is, one
    /// `lex_next` gave: for one that holds an error, whose location must be `scope`, the error's
    /// category and message, and `end` for the scope that stands for the end of a text.
    ///
    /// # Safety
    /// The first word must be the address of a node from the store.
    pub(super) unsafe fn seen(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
        let [.., word, byte, scope] = args else { panic!("three words, got {}", args.len()) };
        let word = *word as usize as DyadPtr;
        let (types, ty) = (rt.types(), dyad::ty(word));
        let what = if ty == types.error.get().value {
            let (category, message, at) = error::first_hop(rt, word)?.expect("an error has a hop");
            assert_eq!(at, *scope as usize as DyadPtr, "{message}");
            format!("{category} {message}")
        } else if ty == types.binding_ {
            match types.through(word) {
                id if id == types.minus => "minus".to_string(),
                id if id == types.negate => "negate".to_string(),
                _ => Binding::spelling(word),
            }
        } else if ty == types.unknown_name {
            format!("unknown_name {}", String::from_utf8_lossy(string::text(word)))
        } else {
            let known = [
                (types.rational, "number"),
                (types.string_, "string"),
                (types.comment_, "comment"),
            ];
            let named = known.iter().find(|(known, _)| *known == ty);
            named.map_or("end", |(_, name)| name).to_string()
        };
        SEEN.with_borrow_mut(|seen| seen.push(format!("{} {what}", *byte as u32)));
        Ok(0)
    }
}
