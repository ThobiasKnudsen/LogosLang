// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! How the compiler asks a type for its translation: the entry its `translations` holds for `cr`,
//! a function from the parts of a node, each a `dyad`, to a `cr.Value`, which runs as the node is
//! lowered and writes into the function being compiled. ›Backends are identities, and lowering is
//! keyed by them‹ [[R309]]

use std::rc::Rc;

use cranelift_codegen::ir::Value;

use super::super::{array, copy, dyad_place, flow, fn_mod, hashmap, hole, meta, mint, read, this};
use super::kinds::{self, Given};
use super::open::{self, cannot, Writes};
use crate::binding::Binding;
use crate::compile::{return_kind, CompileError, Lowerer};
use crate::dyad::{self, DyadPtr};
use crate::run::{RunError, Runtime};
use crate::Core;

/// What translates a node: the function, and the type whose `translations` holds it, whose fields
/// its parameters name.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    f: DyadPtr,
    owner: DyadPtr,
}

/// The entry for a node of type `op`: its own, or else that of the instruction it names, whose
/// parts are the node's own.
///
/// # Safety
/// `op` must be a valid dyad from the store.
pub(crate) unsafe fn entry_of(types: &Core, op: DyadPtr) -> Option<Entry> {
    let own = |owner: DyadPtr| {
        let table = meta::translations_of(owner)?;
        // A map that is `?` holds no entry.
        let held = hashmap::entry(types, table, types.cranelift as i64).ok()??;
        Some(Entry { f: types.through(*held as DyadPtr), owner })
    };
    own(op).or_else(|| own(mint::instruction_of(op)?))
}

/// The value `entry` gives for `node`, written into the function `lw` lowers.
///
/// # Safety
/// `entry` must be what [`entry_of`] gave for `node`'s type.
pub(crate) unsafe fn by_entry(
    lw: &mut Lowerer,
    entry: Entry,
    node: DyadPtr,
) -> Result<Value, CompileError> {
    let rt = &mut *lw.runtime();
    let mut given = 0u32;
    let place = std::ptr::addr_of_mut!(given) as i64;
    let done = taken(lw, rt, entry).and_then(|parts| {
        let writes = Writes::Compiler((&raw mut *lw).cast());
        let nodes = dyad::value(node) as *const DyadPtr;
        let mut words = vec![place];
        words.extend(parts.iter().map(|&at| *nodes.add(at) as i64));
        open::within(rt, writes, |rt| rt.apply_values(entry.f, &words))?
    });
    // A part that cannot be compiled ends the compile, whatever the translation made of it.
    match (lw.take_failure(), done) {
        (Some(refused), _) => Err(refused),
        (None, Ok(_)) => checked(lw, node, Value::from_u32(given)),
        (None, Err(RunError::TooDeep)) => Err(CompileError::TooDeep),
        (None, Err(e)) => Err(CompileError::Run(Box::new(e))),
    }
}

/// `given`, once it is a value of the type that whatever reads `node` takes it for.
///
/// # Safety
/// As [`by_entry`].
unsafe fn checked(lw: &mut Lowerer, node: DyadPtr, given: Value) -> Result<Value, CompileError> {
    let is = lw.builder().func.dfg.value_type(given);
    let types = lw.types();
    match return_kind(types, flow::line_type(types, node)) {
        Ok(Some(nt)) if nt.cranelift_type() != is => {
            let of = nt.cranelift_type();
            let e = cannot(format!("a translation of an `{of}` gave an `{is}`"));
            Err(CompileError::Run(Box::new(e)))
        }
        _ => Ok(given),
    }
}

/// Why no translation stands for a node that gives a value on one path and goes on without one on
/// another, or whose every path leaves.
pub(crate) fn a_path_gives_none() -> CompileError {
    let why = "a translation gives a value whichever path runs, and a path of this node gives none";
    CompileError::Run(Box::new(cannot(why)))
}

/// Which word of a node each parameter of `entry` names, read once in a compile.
///
/// # Safety
/// As [`by_entry`].
unsafe fn taken(lw: &mut Lowerer, rt: &mut Runtime, entry: Entry) -> Result<Rc<[usize]>, RunError> {
    if let Some(parts) = lw.taken().get(&entry) {
        return Ok(parts.clone());
    }
    let types = rt.types();
    let Entry { f, owner } = entry;
    let parts = if meta::is_function(f) && !crate::parse::takes_value(f) {
        fn_mod::call_parts(types, f)
    } else {
        None
    };
    let value = kinds::value_type(rt)?;
    let Some((input, _)) =
        parts.filter(|&(_, output)| value.is_some() && read::type_under(types, output) == value)
    else {
        return Err(cannot("a translation is a function from a node's parts to a `cr.Value`"));
    };
    let mut taken = Vec::new();
    let names = array::items(meta::record_field_bindings_of(input));
    for (&name, &field) in names.iter().zip(array::items(meta::record_fields_of(input))) {
        let name = Binding::spelling(name);
        if hole::type_in(field) != types.dyad_ {
            return Err(cannot(format!(
                "a translation gets each part of a node as a `dyad`, and `{name}` is none"
            )));
        }
        let Some(at) = part(owner, &name) else {
            return Err(cannot(format!(
                "a translation names the parts of the nodes it translates, and `{name}` is none"
            )));
        };
        taken.push(at);
    }
    let taken: Rc<[usize]> = taken.into();
    lw.taken().insert(entry, taken.clone());
    Ok(taken)
}

/// Which word of a node of `owner` holds its field `name`; `None` where the type has no such
/// field, or lays its values out in bytes.
///
/// # Safety
/// `owner` must be a type node from the store.
unsafe fn part(owner: DyadPtr, name: &str) -> Option<usize> {
    match meta::kind_of(owner)? {
        meta::TUPLE_TAG | meta::LIST_TAG => crate::parse::role_index(owner, name),
        meta::RECORD_TAG if !this::is_plain(owner) => {
            let names = array::items(meta::record_field_bindings_of(owner));
            names.iter().position(|&b| Binding::spelling(b) == name)
        }
        _ => None,
    }
}

/// `(part := dyad) -> cr.Value`: `part` lowered into the function being compiled, for the
/// translation of the node it is a part of.
///
/// # Safety
/// The words must be those of a call of that signature.
pub(crate) unsafe fn translate(rt: &mut Runtime, args: &[i64]) -> Result<i64, RunError> {
    let [.., place, part] = *args else { panic!("two words, got {}", args.len()) };
    let Some(lowerer) = open::state(rt.store())?.compiler() else {
        return Err(cannot(
            "`translate` compiles a part of the node that a translation is asked for, and none is",
        ));
    };
    // The machine code holds addresses in `part`, and a node the translation made ends with it.
    let types: *const Core = rt.types();
    let mut part = part as DyadPtr;
    if dyad_place::made(rt.store(), part) {
        part = dyad_place::keep(rt, part, dyad_place::GivenBy::Place)?;
        // Each run gives a value of its own.
        part = copy::taken(rt.store(), &*types, part)?;
    }
    // SAFETY: the compiler waits in `by_entry` until the translation has run.
    let lw = &mut *lowerer;
    match lw.lower_under(rt, part) {
        Some(value) => value.give(rt, place),
        None => Err(cannot("a part of this node cannot be compiled")),
    }
}
