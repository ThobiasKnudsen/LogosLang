// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The parse of a type a program writes before a value that writes no conversion of its own,
//! `bool true`, `string «a»`: the value lands in it only where the type holds it exactly (›A type's
//! `parse` decides what converts into it; unwritten, a value converts only into a type that holds it
//! exactly‹ [[R155]]).

use crate::dyad::DyadPtr;
use crate::parse::{Constructed, ParseError, Parser, ParsingTape};

/// What the type `id` takes on its right (`Parser::type_operand`): `?` makes its valueless place,
/// a bracket gives the value it builds, and any other value lands as it stands. With nothing it
/// takes there, the type stands as its own value.
pub(super) fn exact(
    p: &mut Parser,
    id: DyadPtr,
    tape: &mut ParsingTape,
) -> Result<Constructed, ParseError> {
    let Some(operand) = p.type_operand(tape, 1)? else {
        return Ok(Constructed::Decline);
    };
    if p.takes_unknown(tape, &operand, id)? {
        return Ok(Constructed::Placed);
    }
    let value = p.as_operand(operand)?;
    let types = p.types();
    // SAFETY: `value` is a reduced dyad from the store and `id` the type node at the center.
    let node = unsafe { super::land(p.store(), types, value, id) }
        .map_err(|e| p.fail_at(operand.start, e))?;
    tape.remove(1);
    tape.place(node);
    Ok(Constructed::Placed)
}
