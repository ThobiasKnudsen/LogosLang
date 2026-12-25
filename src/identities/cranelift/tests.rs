// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! `cr` as a program meets it: every instruction, every call that builds a function, and what
//! Cranelift refuses.

use super::*;
use crate::parse::{LinesEnd, Parser, ScopeStack};
use crate::regex_trie::RegexTrie;
use crate::report;
use crate::store::Store;
use crate::Core;

mod instructions;
mod programs;
mod translations;
mod values;

struct Fixture {
    store: Store,
    trie: RegexTrie,
    core: Core,
}

impl Fixture {
    fn new() -> Self {
        let (mut store, mut trie) = (Store::new(), RegexTrie::new());
        let core = Core::build(&mut store, &mut trie).expect("the start reads every carried file");
        Fixture { store, trie, core }
    }

    /// The last line of the program `src` and its value, run in the one pass as the command line
    /// runs it, in a scope of its own inside the root; or the message the program ends with.
    fn run(&mut self, src: &str) -> Result<(DyadPtr, i64), String> {
        let mut scopes = ScopeStack::new();
        scopes.push(self.core.root_scope);
        // SAFETY: the root scope is a scope node from the store.
        unsafe { scopes.open_new(&mut self.store, self.core.scope) };
        let mut p = Parser::new(src, &mut self.store, &mut self.trie, &self.core, scopes)
            .with_lower(&self.core.lower);
        let mut whole = || {
            p.read_lines(LinesEnd::TextEnd)?;
            let last = p.finish()?.expect("the program gives a value");
            p.end_tail()?;
            Ok(last)
        };
        whole().map_err(|e| report::parse_message(&e))
    }

    /// The number the program `src` gives.
    fn number(&mut self, src: &str) -> Result<i64, String> {
        let (node, bits) = self.run(src)?;
        // SAFETY: `node` is the line that gave the program its value, `bits` that value.
        Ok(unsafe { super::super::rational::as_number(&self.core, node, bits) })
    }

    /// The function the program `src` gives.
    fn function(&mut self, src: &str) -> Result<DyadPtr, String> {
        self.run(src).map(|(_, bits)| bits as usize as DyadPtr)
    }
}

/// A function that builds, its `body` after the lines every one of them starts with.
fn building(body: &str) -> String {
    format!(
        "fn () -> void (\n\
         b := cr.create_block(),\n\
         cr.append_block_params_for_function_params(b),\n\
         cr.switch_to_block(b),\n\
         p := cr.block_params(b),\n\
         {body}\n)"
    )
}
