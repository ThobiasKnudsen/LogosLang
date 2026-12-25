// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The interface Cranelift builds a function with, one to one, as the members of `cr`: one call of
//! Logos's for each of Cranelift's, on handles. Nothing is checked here; what Cranelift refuses it
//! refuses in its own words. ›Backends are identities, and lowering is keyed by them‹ [[R309]]

use cranelift_codegen::ir::{types, Opcode};

use super::{meta, Cx};
use crate::dyad::DyadPtr;
use crate::parse::Assoc;
use crate::run::MachineFn;

mod build;
mod instruction;
mod kinds;
mod open;
#[cfg(test)]
mod tests;
pub(crate) mod translate;
pub(crate) mod way_out;

pub(crate) use open::{guarded, State};

use build::Row;
use kinds::{entry, At, Written};

/// The name a program reads the backend through.
pub(crate) const NAME: &str = "cr";

/// The name a member's signature reads the Logos signature its call is given as.
pub(crate) const GIVEN: &str = kinds::GIVEN;

/// The backend's identity.
pub(super) fn register(cx: &mut Cx) -> DyadPtr {
    let record =
        meta::operand_record(cx, meta::TUPLE_TAG, meta::prec::INERT, Assoc::Left, &[], &[]);
    let id = cx.store.alloc_head(cx.type_, record);
    cx.declare(NAME, id);
    id
}

/// What a name under `cr` is, as Logos text to be read with `cr` in scope.
pub(crate) enum Member {
    /// A value or a type.
    Is(String),
    /// A function of the signature `text`, whose body is `entry`.
    Does { text: String, gives: String, entry: MachineFn },
}

impl Member {
    fn does(written: Written, entry: MachineFn) -> Member {
        let Written { takes, gives } = written;
        Member::Does { text: format!("fn ({takes}) -> {gives}"), gives, entry }
    }

    fn row(row: &Row) -> Member {
        let mut written = Written::default();
        (row.work)(At::Written(&mut written)).expect("writing a signature builds nothing");
        Member::does(written, row.entry)
    }
}

/// Whether the call `name` takes a Logos signature, or a function of one, as its first argument
/// beside Cranelift's own.
pub(crate) fn takes_logos(name: &str) -> bool {
    build::LOGOS.iter().any(|row| row.name == name)
}

/// What the name `name` is for a call whose first argument has a Logos signature.
pub(crate) fn member_of_logos(name: &str) -> Option<Member> {
    build::LOGOS.iter().find(|row| row.name == name).map(Member::row)
}

/// What `name` is in Cranelift, read from Cranelift's own names wherever it has them.
pub(crate) fn member(name: &str) -> Option<Member> {
    if kinds::is_handle(name) {
        return Some(Member::Is(kinds::HANDLE.to_string()));
    }
    if name == kinds::ABI_PARAM {
        return Some(Member::Is(kinds::ABI_PARAM_TYPE.to_string()));
    }
    if let Some(row) = build::ROWS.iter().find(|row| row.name == name) {
        return Some(Member::row(row));
    }
    if let Some(at) = Opcode::all().iter().position(|op| op.to_string() == name) {
        let written = instruction::signature(Opcode::all()[at]);
        return Some(Member::does(written, BUILDS[at / 16][at % 16]));
    }
    let mut types = kinds::every_type().chain([types::INVALID]);
    let ty = types.find(|&ty| kinds::constant(ty) == name)?;
    Some(Member::Is(format!("{NAME}.Type({})", ty.index())))
}

/// The entry that builds each instruction, by its place in `Opcode::all()`.
static BUILDS: [[MachineFn; 16]; 16] = {
    macro_rules! sixteen {
        ($high:literal: $($low:literal)*) => {
            [$(entry!(&|at| instruction::build(at, Opcode::all()[$high * 16 + $low]))),*]
        };
    }
    macro_rules! all {
        ($($high:literal)*) => {
            [$(sixteen!($high: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)),*]
        };
    }
    all!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
};
