// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Human-readable diagnostics: byte offsets become `file:line:col`, errors
//! become sentences, and the offending source line is shown with a caret.
//! All diagnostic text lives here; nothing prints a raw node address.

use crate::compile::CompileError;
use crate::parse::{Ends, EndsBy, ParseError, ResolveError, SlotKind};
use crate::regex_trie::RegexTrieError;
use crate::run::RunError;

/// The 1-based `(line, column)` of byte `offset`. Columns count characters, not
/// bytes; any offset is safe (past the end clamps, inside a multibyte character
/// counts that character).
pub fn line_col(source: &str, offset: usize) -> (usize, usize) {
    let found = line_col_from(source, Mark::START, offset);
    (found.line, found.col)
}

/// Byte `offset` of a text and its `line` and `col`, as [`line_col`] gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub offset: usize,
    pub line: usize,
    pub col: usize,
}

impl Mark {
    pub const START: Mark = Mark { offset: 0, line: 1, col: 1 };
}

/// [`line_col`] of `offset`, counted on from `from`, a mark in `source` found before: a reader
/// that asks for its places in order reads each byte once (›Reading a program takes time in step
/// with its size; no walk runs once per path‹ [[R170]]). A mark past `offset` counts from the start.
pub fn line_col_from(source: &str, from: Mark, offset: usize) -> Mark {
    let offset = offset.min(source.len());
    let from = if from.offset <= offset { from } else { Mark::START };
    let between = &source.as_bytes()[from.offset..offset];
    // A character is counted at its first byte, so a count may stop or resume inside one.
    let chars = |bytes: &[u8]| bytes.iter().filter(|&&b| b & 0xC0 != 0x80).count();
    match between.iter().rposition(|&b| b == b'\n') {
        Some(last) => Mark {
            offset,
            line: from.line + between.iter().filter(|&&b| b == b'\n').count(),
            col: 1 + chars(&between[last + 1..]),
        },
        None => Mark { offset, line: from.line, col: from.col + chars(between) },
    }
}

/// Where the first byte of a text being read was written, as a report names a place: the file,
/// `None` for the command line, and the line and column there. A held copy of a body or a line
/// is read from a text of its own, which starts where the author wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub file: Option<String>,
    pub line: usize,
    pub col: usize,
}

impl Origin {
    /// A text read from its start: a file's, or the command line's.
    pub fn start(file: Option<String>) -> Self {
        Origin { file, line: 1, col: 1 }
    }

    /// Where `place`, a mark in the text this is the origin of, was written.
    pub fn at(&self, place: Mark) -> Origin {
        let Mark { line, col, .. } = place;
        let col = if line == 1 { self.col + col - 1 } else { col };
        Origin { file: self.file.clone(), line: self.line + line - 1, col }
    }

    /// `file:line:col`, or `line:col` on the command line.
    pub fn place(&self) -> String {
        match &self.file {
            Some(file) => format!("{file}:{}:{}", self.line, self.col),
            None => format!("{}:{}", self.line, self.col),
        }
    }
}

/// `file:line:col: error: message`, the source line, and a caret under the
/// column. A tab in the line stays a tab in the pad, so the caret aligns
/// however tabs render.
pub fn render(file: &str, source: &str, offset: usize, message: &str) -> String {
    let (line, col) = line_col(source, offset);
    let text = source.lines().nth(line - 1).unwrap_or("");
    let pad: String =
        text.chars().take(col - 1).map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
    // A multi-line message heads the block with its first line and follows the
    // caret with the rest, so a nested rendering reads top down.
    let (first, rest) = match message.split_once('\n') {
        Some((first, rest)) => (first, Some(rest)),
        None => (message, None),
    };
    let mut out = format!("{file}:{line}:{col}: error: {first}\n  {text}\n  {pad}^");
    if let Some(rest) = rest {
        out.push('\n');
        out.push_str(rest);
    }
    out
}

/// `⊆` met two types neither the seed nor the rules settle, at a parse or at a run.
const UNSETTLED_INCLUSION: &str = "`⊆` answers only for a type and itself, between pointer \
     types, between function signatures, or between number types and `bool`; between other \
     types what each can hold is not settled yet";

pub fn parse_message(e: &ParseError) -> String {
    match e {
        ParseError::Resolve(r) => resolve_message(r),
        ParseError::MissingOperand => "an operator is missing an operand".into(),
        ParseError::Trailing => "expected one expression, found more".into(),
        ParseError::Empty => "nothing to evaluate here".into(),
        ParseError::BadLiteral => "this is not a valid literal".into(),
        ParseError::UnclosedBracket => "this bracket is never closed".into(),
        ParseError::StrayCloser(closer) => {
            format!("this `{closer}` closes nothing: no bracket is open here")
        }
        ParseError::ExpectedOpen => "expected a `(` here".into(),
        ParseError::ExpectedField => "expected a field name here".into(),
        ParseError::ExpectedArrow => "expected `->` before the return type".into(),
        ParseError::ExpectedReturnType => "expected a return type after `->`".into(),
        ParseError::UnsupportedOperands => {
            "this operator cannot compute over these operands".into()
        }
        ParseError::NonBoolCondition => "this condition must be a bool".into(),
        ParseError::MissingElse => {
            "an `if` used as a value needs an `else` branch".into()
        }
        ParseError::ArmGivesNothing => {
            "every arm of an `if` used as a value must give one, and this arm gives nothing \
             (a statement, a `return`, an `error` or an `abort` gives the `if` no value)"
                .into()
        }
        ParseError::ArmsDiffer => {
            "the arms of this `if`, or the lines that give this block its value, give different \
             types: convert them to one type, as in `if c (i64 (i32 1)) else (i64 2)`"
                .into()
        }
        ParseError::ArmsMakeAndBorrow => {
            "make a value in every arm, or borrow in every arm: one arm of this `if` or `catch`, \
             or one line that gives this block its value, makes its value and another borrows \
             one, so who owns it would be known only when it runs"
                .into()
        }
        ParseError::LineAfterValue => {
            "this line never runs: the line before it always gives its scope a value, which ends \
             the scope; a value nobody wants is thrown away with `.free()`, as in `f().free()`"
                .into()
        }
        ParseError::LineAfterLeave => {
            "this line never runs: the line before it always leaves, with a `return`, an `error` \
             or an `abort`"
                .into()
        }
        ParseError::VoidBodyGives => {
            "this line gives a value, and the lines of a `-> void` or `-> void!` function give \
             none; a value nobody wants is thrown away with `.free()`, as in `f().free()`"
                .into()
        }
        ParseError::KeptScopeGives => {
            "this line gives a value, and a `{ … }` gives the scope itself; a value nobody wants \
             is thrown away with `.free()`, as in `f().free()`"
                .into()
        }
        ParseError::DeferGives => {
            "this gives a value, and a `defer` gives none: it runs as its scope ends, and nothing \
             takes a value there; a value nobody wants is thrown away with `.free()`, as in \
             `defer f().free()`"
                .into()
        }
        ParseError::ReachesUnwritten(place) => format!(
            "this may reach the `?` at {place}, which stands in place of code not written yet, \
             so it cannot run until that code is written"
        ),
        ParseError::UnwrittenValue => {
            "only a `?` written in place of code gives this value, so its type is known only once \
             that code is written"
                .into()
        }
        ParseError::HeldGivenUnmoved => {
            "this block gives a name it holds, and its end frees that name: give it with `move`, \
             as in `if c (move a)`"
                .into()
        }
        ParseError::HeldTakenOnTheWay => {
            "a name a block holds moves out of it as the block's value here, and this line takes \
             the value on the way: name it first, as in `y := if c (a) else (b)`, or write `move`"
                .into()
        }
        ParseError::EndsWithoutValue => {
            "this can end without giving a value, and a value is needed here: an `if` without \
             `else` or a loop gives one only on some paths"
                .into()
        }
        ParseError::NonBoolOperands => "these operands must be bools".into(),
        ParseError::TypeMismatch => {
            "these types do not match: a value converts only into a type known to hold every value \
             of it"
                .into()
        }
        ParseError::NumberMayLose => {
            "these types do not match: a value converts only into a type known to hold every value \
             of it; a number that may lose part of itself converts into a number type with `lossy`, \
             as `i32 lossy (x)`"
                .into()
        }
        ParseError::PlaceOfDyad => {
            "these types do not match: this is the address of a place that holds a dyad, an \
             `@ own @dyad`, and an `@dyad` is the address of a dyad itself: write `@ own @dyad` for \
             what takes it, or `@ mut own @dyad` to write through it"
                .into()
        }
        ParseError::UncomputableLiteral => {
            "this literal has no exact value in the type it lands in; into a number type, `lossy` \
             converts it anyway, as `f64 lossy 0.1`"
                .into()
        }
        ParseError::LiteralArithmetic => {
            "this arithmetic on plain numbers has no value: a division by zero, or a result past \
             what a fraction of two i64s holds"
                .into()
        }
        ParseError::ReturnOutsideFunction => "`return` is written only inside a function".into(),
        ParseError::ReturnInDefer => {
            "a `defer` cannot leave its function: it runs as its scope ends, once the way out is \
             already chosen, so it holds no `return`"
                .into()
        }
        ParseError::ResultPlaceOfVoid => {
            "a `-> void` function gives no value, so `return` has no result here to read, write \
             or leave with"
                .into()
        }
        ParseError::ResultPlaceOfNode => {
            "`return` is read and written as the result only of a type whose values are not nodes \
             its `parse` builds, so far; leave with `return X` or the last line instead"
                .into()
        }
        ParseError::ResultPlaceInHeldLine => {
            "this line is read when it runs, and `return` is read and written as the result only \
             in a line read where it is written, so far"
                .into()
        }
        ParseError::ResultUnwritten => {
            "the result is read before it is written: write it first among the function's own \
             lines, `return.value = …` or `return.err = …` where it gives `T!`, `return = …` \
             where it gives any other type"
                .into()
        }
        ParseError::ResultWrittenGives => {
            "this body writes `return`, so it leaves only by `return` or a raise; no line of it \
             gives a value"
                .into()
        }
        ParseError::StatementAsValue => "this gives nothing, and a value is needed here".into(),
        ParseError::BadAssignTarget => "this is not an assignable place".into(),
        ParseError::UnheldTarget => {
            "this is not an assignable place: it lies in a value nothing holds, such as the copy a call hands back, so the write would be lost".into()
        }
        ParseError::LineTargetWritten => {
            "a parse cannot write this side: its line takes a place there".into()
        }
        ParseError::WrittenRhsNoOwnValue => {
            "a parse cannot write this declaration's right side: its name holds no value of its own"
                .into()
        }
        ParseError::WrittenRhsChangesHolding => {
            "a parse cannot write this declaration's right side: the written value changes what \
             the name's scope frees"
                .into()
        }
        ParseError::WrittenRhsValueless => {
            "a parse cannot write this declaration's right side: a written hole or type is taken \
             only where the line already declares that one"
                .into()
        }
        ParseError::WrittenRhsMadeOnce => {
            "a parse cannot write this declaration's right side yet: a `static` value is made \
             once, where its line is defined"
                .into()
        }
        ParseError::LineSideFrees => {
            "this side also frees the value its `=` displaces, and a parse cannot write it yet"
                .into()
        }
        ParseError::LineSideEnds => {
            "a parse cannot write this side yet: what the line frees on its way out was decided \
             for the sides it was read with"
                .into()
        }
        ParseError::LineSideUnchecked => {
            "a parse cannot write this side yet: its type, or the written value's, is known only \
             when the parse runs, so the write cannot be checked"
                .into()
        }
        ParseError::LineOfUntakenBracket => {
            "this parse wrote a line of a bracket it did not take".into()
        }
        ParseError::AssignToLiteral(lit) => format!(
            "`{lit}` is a literal with no storage: `x := {lit}` names the number \
             itself, so `=` has nothing to write into. Declare a type, as in \
             `x := mut i32 5`, to make a place"
        ),
        ParseError::GateNeedsValue => {
            "a gate word (`pub`, `mut`, `static`) gates the value to its right, so it stands right of `:=`: `x := mut i32 5`".into()
        }
        ParseError::DoubleGate => "this gate word already gates the value".into(),
        ParseError::GateBeforeLaterWord => {
            "a gate word takes the nearest value to its right, and a word built after it, such as `try`, `not` or a negating `-`, is none: put that word and its value in brackets, as `x := mut (try alloc 1 of i32 5)` or `mut (not a)`".into()
        }
        ParseError::PointeeNotMutable => {
            "this value is not `mut`: `a[0] = …` needs an `array mut T` or a `vec mut T`, `m[k] = …` a `hashmap K -> mut V` (or write `m.set(k, …)`), and `p@ = …` a pointer to a `mut` value, an `@ mut T`, as `&a` of `a := mut i32 5` or `try alloc 1 of mut i32 5` gives".into()
        }
        ParseError::DyadFieldNotMutable => {
            "an `@dyad` only reads the dyad it points at: `p@.f = …` writes a field of it where `p` is an `@mut dyad`, as `fn (p := @mut dyad)` or a field `name := pub @mut dyad` declares".into()
        }
        ParseError::DyadPointeeNotMutable => {
            "`p@ = …` writes a `dyad` only through the address of a place that holds one, which `&` gives of a `mut dyad` name and of a list's or an `alloc`'s cell: an `@dyad` is the address of a dyad itself, and a field and a `mut` parameter hold a node nothing ends yet, so write them by name, as `q = …` or `y.v = …`".into()
        }
        ParseError::MadeNotMutable => {
            "this value is not `mut`, and the function called on it writes it: give it a `mut` name of its own first, as `v := mut …`, or make it `mut` where it is made, as `mut T (…)` or a result `-> mut T`".into()
        }
        ParseError::Unwritten(name) => format!(
            "`{name}` is read before it is written: give it a value with `{name} = …` in the same block first"
        ),
        ParseError::NotMutable(name) => {
            format!("`{name}` is not `mut`: a name is written after its declaration only when declared `{name} := mut …`")
        }
        ParseError::LexOutsideScope(name) => format!(
            "`{name}.:lex_rank` is written only from the scope that declares `{name}` or a scope inside it"
        ),
        ParseError::ImportTakesFile => {
            "`import` reads the file it is given: write `import file «path»`".into()
        }
        ParseError::AddressNotPlain => {
            "a `file «…»` address is written as plain text: a file whose address is computed \
             while the program runs is read through the `fs` the command line hands down"
                .into()
        }
        ParseError::ExternNotPlain => {
            "the name in `extern «…»` is written as plain text: the seed looks it up as it reads \
             the line"
                .into()
        }
        ParseError::NoExported(name) => {
            format!("`extern «{name}»` names no Rust function this seed exports")
        }
        ParseError::ExternTakesSignature => {
            "`extern «name»` is followed by the function's signature: write \
             `extern «name» fn (…) -> T`"
                .into()
        }
        ParseError::ExternBody => {
            "a function declared with `extern` has no body here: its body is the Rust function \
             it names"
                .into()
        }
        ParseError::FileOutsideProject { path, root } => format!(
            "`file «{path}»` is outside this project's folder, {root}: a file reaches only files \
             inside its project's folder, and reads any other while the program runs, through the \
             `fs` the command line hands down"
        ),
        ParseError::NoPubName(name) => {
            format!("the file has no `pub` name `{name}`: only its `pub` names are read")
        }
        ParseError::NotPub(name) => format!(
            "`{name}` is not `pub`, so it is read only inside the scope it is declared in: write \
             `{name} := pub …` to read it from outside"
        ),
        ParseError::ExpectedPattern => "`regex` must be followed by a «…» pattern".into(),
        ParseError::ExpectedQuote(word) => format!("`{word}` must be followed by a «…» quote"),
        ParseError::ErrorNeedsCategory => {
            "an error needs a category: write `error.x «…»` over a category declared with \
             `error.x := «description»`, or `abort «…»` to stop the program"
                .into()
        }
        ParseError::UnknownCategory(name) => {
            format!("unknown category `{name}`: declare it with `{name} := «description»`")
        }
        ParseError::CategoryDeclared(name) => format!(
            "the category `{name}` is already declared in this scope: a scope declares a \
             category once, a scope inside this one may declare it again, and it lasts as long \
             as its scope"
        ),
        ParseError::CategoryApart(name) => {
            format!("a category's name is one word: write `{name}`, with no space inside it")
        }
        ParseError::CategoryAlone(name) => format!(
            "`{name}` is a category, a name with no value to read: raise it with \
             `{name} «message»`"
        ),
        ParseError::EmptySpelling => {
            "a declared spelling must not be empty: no text could ever lex as it".into()
        }
        ParseError::NotAName(spelling) => format!(
            "`{spelling}` cannot stand left of `:=`: a declaration's left side is a bare name, or a \
             spelling of other characters quoted as `lex «…»`"
        ),
        ParseError::StrayInterpolationClose => {
            "this `}` closes no `{`: write `\\}` to print a brace".into()
        }
        ParseError::HashmapShape => {
            "`hashmap` is followed by `K -> V`: a key type, `->`, a value type, each `type`, \
             `dyad`, `string` or an integer type, and the value type also a map, `hashmap K2 -> V2`, \
             or one with attributes, `mut V`"
                .into()
        }
        ParseError::ScopeKeysAreText => {
            "a `hashmap` that reads `{ … }` keys each entry by its name's spelling, so its key type \
             is `string`: `hashmap string -> V { … }`"
                .into()
        }
        ParseError::PatternIsNoKey(pattern) => format!(
            "`{pattern}` is a pattern, which stands for many spellings, so it is no key of the \
             `hashmap` that reads this `{{ … }}`"
        ),
        ParseError::InsertTakesTape => {
            "`insert` splices a tape: give it a `lex «…»` fragment or a parsing_tape value".into()
        }
        ParseError::CellLeftUnconstructed(name) => format!(
            "the constructor of `{name}` edited the tape but left its own cell unconstructed: \
             place what it built and set `tape.is_constructed[0] = true`, hand the cell to \
             another identity, remove it, or set the flag on the untouched cell to stand as itself"
        ),
        ParseError::BadPattern(why) => format!("this pattern does not compile: {why}"),
        ParseError::FileRead(detail) => format!("cannot read {detail}"),
        ParseError::ImportCycle(path) => format!(
            "reading `{path}` as Logos here closes a cycle: the graph of files reaching files \
             must be a DAG"
        ),
        ParseError::ImportFailed { path, rendered } => {
            format!("reading `{path}` as Logos failed:\n{rendered}")
        }
        ParseError::BadReflectRead => {
            "this read does not fit the node's type".into()
        }
        ParseError::NoMint => "this operation has no mint for these field types".into(),
        ParseError::ExpectedIndexBracket => {
            "expected `[index]` — element access is `[…]`, `(…)` is application".into()
        }
        ParseError::NoNodeYet => {
            "this name has no node yet: its bytes lie in its frame and its type on its binding, \
             so read `x.:dyad.type` or `x.:dyad.value`"
                .into()
        }
        ParseError::UnsettledInclusion => UNSETTLED_INCLUSION.into(),
        ParseError::CtorArity => {
            "this construction's argument count does not match the fields".into()
        }
        ParseError::ExpectedIn => "expected `in` after the loop variable".into(),
        ParseError::ExpectedRange => "expected a range like `0..10` here".into(),
        ParseError::BadStep => "a literal loop step must be positive".into(),
        ParseError::BadAddressOf => "`&` needs a variable to take the address of".into(),
        ParseError::BadCast => "a conversion takes exactly one value".into(),
        ParseError::BadDeclaredType => {
            "the declared or assigned type must be a type value"
                .into()
        }
        ParseError::DefaultUnheld => {
            "a field starts with the value on its line, and no field can hold this value".into()
        }
        ParseError::DefaultUnfit(unfit) => {
            use crate::parse::Unfit;
            match &**unfit {
                Unfit::OfCall(name) => format!(
                    "a field's default runs for each new value, also after the call that makes \
                     `{name}` has ended, so it may not use `{name}`"
                ),
                Unfit::Leaves => {
                    "a field's default may not leave with `try`, a raise or `return` yet: it runs \
                     in the function that makes the value, which may give no error"
                        .into()
                }
                Unfit::OfDyad => {
                    "a field's default may not be a `dyad` yet: the type would give the field the \
                     size of the value the `dyad` holds, not a `dyad`'s own"
                        .into()
                }
                Unfit::TypeAtRun => {
                    "a field's default may not be `type T` yet where `T` is known only when the \
                     program runs: each new value would hold the type `T` is now"
                        .into()
                }
                Unfit::EachRead(field) => format!(
                    "a field's default may not give a value that must be freed yet in a type with \
                     a `run` or a `parse` of its own: each read of `{field}` would make a new \
                     one, and nothing would free them"
                ),
                Unfit::TypedByRun { field, line, default } => format!(
                    "the type of `{field}` is needed here, where every value of the type gets its \
                     layout, but only a run of the default gives it, and the default runs for each \
                     new value: write its type `T` first, as in `{line} T {default}`; for a `T` with \
                     fields, give the value from a function, as in `make := fn () -> T ( … )` and \
                     `{line} make()`"
                ),
            }
        }
        ParseError::NameNeedsType => {
            "a name needs a type: write it, or `dyad ?` for one whose type changes".into()
        }
        ParseError::FieldNeedsType => {
            "a field needs a type: write it, write `dyad ?` for one whose type changes, or build \
             the mints in code written for them, as `array`'s parse does"
                .into()
        }
        ParseError::DyadTakesNode => {
            "a `dyad ?` place does not take this value yet: it takes a node, or a value of a type \
             whose value moves whole, which it holds in a new node; a field and a `mut` parameter \
             take only a node yet"
                .into()
        }
        ParseError::ContentsKeyTakesBody => {
            "`type_mint.contents_key` takes the place its key starts from and one read of a node \
             the tape holds, the type body a parse is handed, as in \
             `type_mint.contents_key(type_mint.step(0, t), tape[1])`"
                .into()
        }
        ParseError::NamedTakesLine => {
            "`type_mint.named` takes the mint a line's contents found and one read of a tape's \
             cell, the line itself, as in `type_mint.named(type_mint.kept(key), tape[0])`"
                .into()
        }
        ParseError::WaitingLineHolds { word, declares } => {
            let why = if *declares {
                "it would declare a name whose type is known only then"
            } else {
                "a `return`, `.free()` or `move` is checked where it is written; a `move` can be \
                 written on a line before, as `m := move c, z := t ( m )` for `z := t ( move c )`"
            };
            format!(
                "this part of the line needs a type known only when it runs, a `dyad` value's or \
                 a type a name or a call gives then, so it is parsed only when it runs, and it \
                 cannot hold `{word}`: {why}"
            )
        }
        ParseError::DyadReadEachPass => {
            "a `while` condition cannot read what a call that gives a `dyad` gives through a \
             bracket or a member yet: such a condition is held only where the call is written \
             bare, and parsing it here would run the call once more than the condition runs; \
             write the call bare, as `while i < g() (…)`, or give its value a name first"
                .into()
        }
        ParseError::RunsBeforeUnbuilt => {
            "the parse needs a value here (a box's, a call's for a type, the node a call that gives \
             a `dyad` gives, or what an import runs), so what its line runs before it runs first; \
             here something before it that runs cannot run first yet, such as what stands \
             before a branch; give the value a name on a line of its own first, as \
             `v := g(), k(h(), v + 1)`"
                .into()
        }
        ParseError::NonNumericDeclaredType => {
            "declarations of non-numeric types are not in the seed yet"
                .into()
        }
        ParseError::TypeBodyLine => {
            "a type body line declares a field (`x := i32`), a member (`y := static 3`) or a slot (`parse_rank := static 60`), or is prose".into()
        }
        ParseError::MacroOutsideTypeBody => {
            "`macro` stands only as a whole line of a type body yet, as in \
             `macro if growing ( inline «capacity := pub mut u64» )`"
                .into()
        }
        ParseError::MacroReadsUnmade => {
            "a `macro` runs while the pass builds what holds it, and this name has no value there \
             yet: a parameter or local of a function that has not been called, or a name of the \
             loop or branch around it"
                .into()
        }
        ParseError::InlineOutsideMacro => {
            "`inline` puts its code where the `macro` around it stands, and no `macro` is around it"
                .into()
        }
        ParseError::PlacedCodeFailed(rendered) => {
            format!("the code a `macro` placed here failed as lines of this type body:\n{rendered}")
        }
        ParseError::StaticMisplaced => {
            "`static` makes one place for a type or a function, `y := static 3`, never on a parameter, which each call fills".into()
        }
        ParseError::PubParameter => {
            "a parameter takes no `pub`: only its own function reads it".into()
        }
        ParseError::OnceReadsUnmade => {
            "a value made once, where it is written (`static`), cannot use a name that has no value there yet: a parameter or local of the function around it, or a name of the loop or branch around it".into()
        }
        ParseError::DeferInTypeBody => "a type body cannot own what needs a teardown".into(),
        ParseError::TypeKnownOnlyAtRun | ParseError::WaitsForRun(_) => {
            "which type this is is known only when the program runs, and this needs it now".into()
        }
        ParseError::NonOwningIntoOwning => {
            "this place owns what it holds, so what is assigned must own too (`alloc …`, or `move x`)"
                .into()
        }
        ParseError::BadDyadType => {
            "`dyad (v)` cannot make a node of this value's type yet: it takes a value whose \
             type's value moves whole (a number, a bool, a pointer, a rational, a record kept in \
             its bytes), a type whose nodes hold nothing, as in `dyad void`, or a type with \
             `type` written before it in the bracket, as in `dyad (type i32)` or \
             `dyad (type t)` for a name `t` that holds a type"
                .into()
        }
        ParseError::DyadTakesOneLine(lines) => format!(
            "`dyad` takes a bracket of one line, the value it makes a node of, and this bracket is \
             a scope of {lines} lines: write that value as one line, as in `dyad (mut i32 5)`"
        ),
        ParseError::RunPlaceNotData => {
            "this place's type is known only when its line runs, and a place is laid out then \
             only for a type whose value moves whole (a number, a bool, a pointer, a rational, a \
             record kept in its bytes)"
                .into()
        }
        ParseError::TooDeep => {
            format!("scopes nested too deep: the parse used up its {} stack", work_stack())
        }
        ParseError::TypeBodyFailed(msg) => {
            format!("a type body's own declaration failed at the definition: {msg}")
        }
        ParseError::NonComptimeRank => {
            "a parse_rank must be a number known when the type is defined".into()
        }
        ParseError::BadAssociativity => {
            "associativity is a `direction` known when the type is defined: `left` or `right`".into()
        }
        ParseError::SlotNotWhole(kind) => format!(
            "`static` gates only the value nearest it, so a slot's value is written in brackets: \
             `{}`",
            match kind {
                SlotKind::ParseRank => SlotKind::ParseRank.form().to_string(),
                kind => format!("{} := static (…)", kind.spelling()),
            }
        ),
        ParseError::SlotForm(kind) => format!("the slot `{}` is declared `{}`", kind.spelling(), kind.form()),
        ParseError::SlotFnElsewhere(kind) => format!(
            "the slot `{}` works on a value of the type, which only a `fn` written in the slot's own \
             line takes: write the `fn` there, `{}`",
            kind.spelling(),
            kind.form()
        ),
        ParseError::SlotCall(kind) => format!(
            "the seed cannot run this as the slot `{}`, which it {}: declare it `{}`",
            kind.spelling(),
            kind.call(),
            kind.form()
        ),
        ParseError::SlotUnplaced(name) => format!(
            "the field `{name}` belongs to a type that declares `read` or `write`, and is read here \
             off a value no name or pointer holds: the seed runs those slots only on a field of a \
             name or of a pointer's target"
        ),
        ParseError::SlotBehind(name) => format!(
            "the field `{name}` belongs to a type that declares `read` or `write` and keeps its \
             values behind a pointer, as a type that fills `free` does: the seed runs those slots \
             only on a type kept in its bytes"
        ),
        ParseError::SlotReadGoesOn(name) => format!(
            "`{name}` reads on past a field whose type's `read` gives `void!`, so that field reads \
             as `T!`: read the field first, with `try` or `catch`, and read on from its value"
        ),
        ParseError::SlotReadEnds(name) => format!(
            "the field `{name}` has an end, and its type's `read` gives `void!`: the seed does not \
             yet copy such a field into the `T!` its read gives"
        ),
        ParseError::SlotFilled(kind, value) => {
            let declared = match kind {
                SlotKind::ParseRank | SlotKind::Associativity if !value.is_empty() => {
                    format!("{} := static {value}", kind.spelling())
                }
                kind => kind.form().to_string(),
            };
            format!(
                "a type declares each of its slots in its own body with `:=`, as a `static` member: \
                 `{declared}`"
            )
        }
        ParseError::RunArrow(true) => {
            "this type declares an `output_type`, so its `run` gives it: \
             `run := static fn () -> output_type ( … )`"
                .into()
        }
        ParseError::RunArrow(false) => {
            "this type declares no `output_type`, so its `run` gives nothing: \
             `run := static fn () -> void ( … )`"
                .into()
        }
        ParseError::FreeIsNoPlace => {
            "`free` frees a value, `x.free()`, and is no place to write; a type declares its own as \
             `free := static fn () -> void ( … )`"
                .into()
        }
        ParseError::TeardownUse => {
            "here `free` is the type's own `free`, which does not end a value, so its teardown \
             would run again where the value's scope ends: write `x.free()`, which ends `x`"
                .into()
        }
        ParseError::NoSuchField(name) => {
            format!("no field `{name}` is declared above in the type body")
        }
        ParseError::WordAsField(name) => format!(
            "no field `{name}` is declared above in the type body: `{name}` is a word the finder \
             `:` finds with, `tape[0]:{name}`"
        ),
        ParseError::NotAField(name) => format!("this value's type has no field `{name}`"),
        ParseError::NumberIsNoWord(number) => format!(
            "`:{number}` finds nothing: `{number}` is a number, and a number is no word; `:` finds \
             only with the built-in words `type`, `gives`, `attributes` and `value` yet"
        ),
        ParseError::BindingReaderNotBuilt => {
            "`::`, the binding reader, is not built yet: `x::type` reads as `:` with the word `:`"
                .into()
        }
        ParseError::NotAWord(name) => {
            format!(
                "`:{name}` finds nothing: `:` finds only with the built-in words `type`, `gives`, \
                 `attributes` and `value` yet"
            )
        }
        ParseError::NothingFound(word) => format!("the word `{word}` finds nothing on this value"),
        ParseError::ValueNotBuilt => "the word `value` is not built yet: it finds nothing on any value"
            .into(),
        ParseError::BareFieldInParse(name) => format!(
            "a parse writes and reads a field of its node through its cell, `tape[0].{name}`, never bare"
        ),
        ParseError::FieldWithoutValue(name) => format!(
            "`{name}` is a field, one per value of its type, and this line is about no value of that type: read it through one, `v.{name}`"
        ),
        ParseError::StampOutsideParse => {
            "`tape[0].type = T` starts a node only in a parse, on its own cell `tape[0]`".into()
        }
        ParseError::StampNeedsType => {
            "`tape[0].type = T` takes a type: a type's name, or a call that gives one".into()
        }
        ParseError::StaticFnNeedsValue { name, member } => {
            let through = if *member {
                format!("`v.{name}(…)`")
            } else {
                "by the member that holds it".to_string()
            };
            format!(
                "`{name}` works on a value of its type: call it through one, {through}, or bare in that type's `run`, `free` or `static` functions; any other call has no value, so it takes only a function known to use no field"
            )
        }
        ParseError::FlagTakesBool => {
            "`tape.is_constructed[k] = …` takes a bool, `true` or `false`".into()
        }
        ParseError::RunTypeApplied => {
            "the call form of a type with a `run` is not in the seed: only its `parse` fills a node's fields and output, so write the node through the type's own spelling".into()
        }
        ParseError::FnBodyFailed { name, rendered } => {
            format!("the body of `{name}`, a function used here, could not be built:\n{rendered}")
        }
        ParseError::RunBodyFailed { name, rendered } => {
            format!("the run body of `{name}` could not be constructed for these field types:\n{rendered}")
        }
        ParseError::NotInCranelift(name) => format!("Cranelift has no `{name}`"),
        ParseError::PerNodeThroughType(name) => format!(
            "`{name}` is a place in each node, not stored with the type: read it through a node"
        ),
        ParseError::LexRankDeclared => {
            "lex_rank is the rank of the name the type is the value of, not a member of the type: \
             write `lex_rank = …`"
                .into()
        }
        ParseError::LexRankNeedsName => {
            "lex_rank is the name's: write it in a declaration, `x := type (lex_rank = …)`, \
             or on the name, `x.:lex_rank = …`"
                .into()
        }
        ParseError::ConstructorFailed(msg) => {
            format!("this identity's constructor failed while parsing: {msg}")
        }
        ParseError::Run(e) => format!("run error: {}", run_message(e)),
        ParseError::NonComptimeTypeCall => {
            "a `-> type` call must be evaluable at parse time; \
             its arguments must be comptime-known"
                .into()
        }
        ParseError::CapturedLocal => {
            "a nested function cannot use an outer function's local or parameter \
             (no closures yet); pass it in as the nested function's own parameter"
                .into()
        }
        ParseError::UnboundOwningValue => {
            "an owning value must be bound to a name, which is where its `free` \
             attaches; bind it first (`a := alloc …`) and pass the name"
                .into()
        }
        ParseError::AddressOfHeld => {
            "this hands out the address of a name its scope holds, whose end frees the value \
             under the address; hand out the name itself, which moves out"
                .into()
        }
        ParseError::MoveOfUnownedPath => {
            "moving out of a field or cell that owns nothing is not in the seed yet; a name \
             moves whatever it holds"
                .into()
        }
        ParseError::UnfollowedPath => {
            "this field is reached through a pointer, an element, a value no name holds, a name \
             that borrows it or a `static` function's own value, so nothing here can end it: \
             `move` and `.free()` take a field through the name that holds it, `move x.p`"
                .into()
        }
        ParseError::EndThroughBorrow => {
            "this cell is reached through something that only borrows it, a pointer `&` made, a \
             copy of its owner or a parameter without `own`, so nothing here can end it: `move` \
             and `.free()` take a cell through the pointer that owns it"
                .into()
        }
        ParseError::BlockKeptAfterMove(field) => format!(
            "this moves an element out of the block `{field}` holds, which a type's own code does \
             only to give that whole block up: write `{field} = …` after it, in this block or one \
             around it"
        ),
        ParseError::ExitKeepsBlock(field) => format!(
            "this leaves the function after an element is moved out of the block `{field}` holds \
             and before `{field} = …` gives that block up, which a type's own code moves out of \
             only to give up whole: write `{field} = …` before leaving"
        ),
        ParseError::LoopExitKeepsBlock(field) => format!(
            "on the loop's next pass this leaves the function after an element is moved out of \
             the block `{field}` holds below it, and before `{field} = …` gives that block up, \
             which a type's own code moves out of only to give up whole: write `{field} = …` in \
             the loop after the move"
        ),
        ParseError::BlockMoveInDefer(field) => format!(
            "this moves an element out of the block `{field}` holds inside a `defer`, which runs \
             as its scope ends: write `{field} = …` after it in the same `defer`, since a write \
             outside the `defer` does not count as giving the block up there yet"
        ),
        ParseError::EndUnderFree(spelled) => {
            let (path, holder) = &**spelled;
            format!(
                "the type of `{holder}` declares its own `free`, which frees `{path}` with \
                 the rest of `{holder}`: `move` and `.free()` cannot take `{path}` out alone; \
                 free `{holder}` whole"
            )
        }
        ParseError::MoveOfBorrow => {
            "this name borrows what it holds, so it cannot move it; only its owner can".into()
        }
        ParseError::FreeOfBorrow => {
            "this name borrows what it holds, so it cannot free it; only its owner can".into()
        }
        ParseError::BareArmEnd => {
            "`.free()` ends this name in an arm without brackets, which the parse cannot keep to \
             the arm yet: write this arm in brackets, as in `if c (a.free()) else ( … )`"
                .into()
        }
        ParseError::DefaultFreeRead => {
            "the default `free` of a type that declares none is not a value in the seed yet; \
             `x.free()` runs it"
                .into()
        }
        ParseError::OwnNeedsPointer => {
            "`own` stands only before a pointer, `own @T ?`, `-> own @T` or `@ own @T`; a value of \
             any other type is owned with no word written, where its type fills `free`"
                .into()
        }
        ParseError::OwnOutsideType => {
            "`own` marks a hole, `own @T ?`, a function's result, `-> own @T`, or what a pointer \
             points at, `@ own @T`; `move x` moves a value"
                .into()
        }
        ParseError::HandsOnMade(owning) => {
            format!("this function hands on a value it made: write `-> {owning}`")
        }
        ParseError::HandsOnMadeNamed(owning) => format!(
            "this function hands on a value it made, and `own` stands only right before a \
             pointer, which its result does not write out: write it out, `-> {owning}`, `T` the \
             type it points to"
        ),
        ParseError::OwnResultBorrows => {
            "this function hands on a borrow, but its result says `-> own`, which hands on a \
             value made here; make or move the value, or write the result without `own`"
                .into()
        }
        ParseError::RunReturnBorrows => {
            "this `return` hands on a borrow, but this `run` hands on the value it makes as its \
             last value, and every `return` must do the same; make or move the value, or hand on \
             only borrows, the last value too"
                .into()
        }
        ParseError::ReceivedFunctionLeaves => {
            "this hands on a function a parameter received, but that function is a borrow of \
             the call it was handed to and cannot leave it; call it here and hand on what it \
             gives"
                .into()
        }
        ParseError::ReadEndsFirst { read, place, holder: None } => format!(
            "this writes into `{place}` a function that reads `{read}`, but `{read}` ends before \
             `{place}` does; declare `{place}` where `{read}` is, or call the function here"
        ),
        ParseError::ReadEndsFirst { read, place, holder: Some(holder) } => format!(
            "this writes into `{place}` a function that reads `{read}`, and a call through \
             `{holder}` may run what `{place}` holds, but `{read}` ends before `{holder}` does; \
             declare `{holder}` where `{read}` is, or call the function here"
        ),
        ParseError::DeadThroughPlace(t) => {
            let function = t.function.as_ref().map_or("a function".into(), |f| format!("`{f}`"));
            let (place, at, read) = (&t.place, &t.at, &t.read);
            format!(
                "`{place}` may hold {function}, written into it at {at}, which reads `{read}`, and \
                 `{read}` is dead here: it was moved or freed above"
            )
        }
        ParseError::EndsInUse(e) if e.by == EndsBy::Write => {
            let may = match e.does {
                Ends::Grows => "the `free` this write runs may grow what holds the place it writes",
                Ends::Replaces | Ends::Inside => {
                    "the `free` this write runs may replace or free what holds the place it writes"
                }
                Ends::Unknown => {
                    "what the `free` this write runs does is not known here, and it may grow what \
                     holds the place it writes"
                }
                Ends::Dyad => {
                    "this write ends a `dyad`, and the `free` of what that holds may grow what holds \
                     the place it writes"
                }
            };
            format!(
                "{may}, which the path finds once, by a pointer or a call that does more than find \
                 it: write the place by a path from its name that only finds it, as `xs[i]` does"
            )
        }
        ParseError::EndsInUse(e) => {
            let called = &e.called;
            let function = match (e.function.as_str(), e.by) {
                (name, EndsBy::Argument) if name.is_empty() || name.contains('\n') => {
                    "a later argument".into()
                }
                ("", _) => format!("the function handed to `{called}`"),
                (name, _) => format!("`{name}`"),
            };
            let value = match &e.value {
                Some(value) => format!("`{value}`"),
                None if e.works_on => format!("the value `{called}` works on"),
                None => format!("the value `{called}` was handed"),
            };
            let (place, kept) = match &e.place {
                _ if e.itself => (value.clone(), "it".into()),
                Some(place) => (format!("`{place}`"), value),
                None => (format!("what holds {value}"), "it".into()),
            };
            let in_use = match e.itself {
                true => format!("while `{called}` uses it"),
                false => format!("while {kept} is in use"),
            };
            let ends = if e.itself { "replace or free" } else { "grow" };
            let it = if function.starts_with('`') { function.clone() } else { "it".into() };
            let function = match e.line.as_deref() {
                Some(line) if line.contains('\n') => "this line".into(),
                Some(line) => format!("`{line}`"),
                None => function,
            };
            let may = match e.does {
                Ends::Grows => format!("{function} may grow {place} {in_use}"),
                Ends::Replaces => format!("{function} may replace or free {place} {in_use}"),
                Ends::Inside => format!(
                    "{function} may replace or free something {place} owns {in_use}"
                ),
                Ends::Unknown => format!(
                    "what {function} does is not known here, and it may {ends} {place} {in_use}"
                ),
                Ends::Dyad => format!(
                    "{function} ends a `dyad`, and the `free` of what that holds may {ends} \
                     {place} {in_use}"
                ),
            };
            let again = if e.kept_pointer { "take the pointer again and " } else { "" };
            let after = if e.kept_pointer { ", and take the pointer again after that" } else { "" };
            let instead = match e.by {
                EndsBy::Argument => format!(
                    "run {it} on a line before and hand `{called}` what it gives{after}"
                ),
                EndsBy::Handed { kept: true } => {
                    format!("call {it} first and keep what it gives, then {again}write")
                }
                EndsBy::Called if e.does == Ends::Dyad => format!(
                    "call `{called}` on a value with a name of its own, then {again}write it back"
                ),
                EndsBy::Handed { .. } => {
                    format!("call {it} before `{called}` is called, or after it{after}")
                }
                EndsBy::Called | EndsBy::Write => {
                    format!("do that before `{called}` is called, or after it{after}")
                }
            };
            format!("{may}: {instead}")
        }
        ParseError::FieldsNeedFree(fields) => {
            let named = fields.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ");
            let (which, own, it) = match fields.len() {
                1 => ("field", "owns what it holds", "it"),
                _ => ("fields", "own what they hold", "they"),
            };
            format!(
                "the {which} {named} {own}, so {it} must be freed by the type's own `free`, \
                 `free := static fn () -> void ( … )`, which this type body does not declare"
            )
        }
        ParseError::StartOverOwner(names) => {
            let (under, over) = &**names;
            format!(
                "each new value writes `{over}` over `{under}`, whose default owns something, and \
                 nothing would free that: let the two share no bytes, or let a new value start \
                 with only one of them"
            )
        }
        ParseError::KeptEntry(name) => format!(
            "`{name}` cannot be kept in this `{{ … }}`'s value: the seed keeps a name whose value \
             moves whole into a field, as a number, a string, a map, a record or a pointer does"
        ),
        ParseError::KeptReadEnded { name, reader } => format!(
            "`{reader}` reads the names written above it from this `{{ … }}`'s value, so they \
             must last to its `}}`, and `{name}` ends before it"
        ),
        ParseError::OwnParameterNotInSeed => {
            "an `own` parameter, which takes its argument's ownership, is not in the seed yet".into()
        }
        ParseError::UnionNeedsMembers => {
            "a union is written with its members, each a name and a type: \
             `union ( a := i32, b := f64 )`"
                .into()
        }
        ParseError::UnionTooManyMembers => format!(
            "a union holds one of at most {} members",
            crate::identities::union::MOST_MEMBERS
        ),
        ParseError::UnionLine => {
            "a union's line is a member, a name and a type, `a := i32`: a union has no `static` \
             member, fills no slot, and a member has no default"
                .into()
        }
        ParseError::UnionMemberPub => {
            "every member of a union is read from outside it, so a member takes no `pub`; `mut` \
             still lets it be written from outside"
                .into()
        }
        ParseError::UnionMemberOffset => {
            "a union lays its members out at one byte, after its tag, so a member takes no `offset`"
                .into()
        }
        ParseError::UnionMemberTag => {
            "a union's own first line is `tag`, the byte that says which member it holds, so no \
             member is named `tag`"
                .into()
        }
        ParseError::HoldsNeedsUnion => {
            "`holds` asks a union which member it holds, and this value is no union".into()
        }
        ParseError::FallibleNeedsType => {
            "`!` makes a type that holds a value or an error, `i32!`, and what stands to its left \
             is no type"
                .into()
        }
        ParseError::TryNeedsFallible => {
            "`try` passes on the error of a value that holds a value or an error, `T!`, and this \
             value is no `T!`"
                .into()
        }
        ParseError::TryOutsideFallible => {
            "`try` passes an error on to the caller, so it is written inside a function that gives \
             a value or an error, `-> i32!`, or at the top level, which hands it to the command \
             line"
                .into()
        }
        ParseError::UnwrittenWholeNumber(place) => format!(
            "a float may be no number (NaN) or infinite, so its conversion into `{place}` gives \
             a value or an error, `{place}!`, which this place cannot hold: write the conversion \
             before this value and pass its error on, `try {place} …`"
        ),
        ParseError::ErrorInDefer => {
            "a `defer` runs as its scope ends, where nobody receives an error, so it holds no raise \
             and no `try`; `abort «…»` stops the program"
                .into()
        }
        ParseError::FallibleUnread => {
            "this gives a value or an error, a `T!`, and nothing reads it: an error must be \
             handled, passed on with `try`, as in `x := try f()`, handled on the spot with \
             `catch`, as in `x := f() catch 0`, or read with `if`, as in \
             `r := f(), if r holds err ( … )`"
                .into()
        }
        ParseError::FallibleNameUnread(name) => format!(
            "`{name}` holds a value or an error, a `T!`, and nothing reads it: an error must be \
             handled, passed on with `try`, as in `x := try {name}`, handled on the spot with \
             `catch`, as in `x := {name} catch 0`, or read with `if`, as in \
             `if {name} holds err ( … )`"
        ),
        ParseError::FreeOfFallible => {
            "`.free()` throws away a value nobody wants, and a `T!` may hold an error, which must be \
             handled: passed on with `try`, as in `x := try f()`, handled on the spot with \
             `catch`, as in `x := f() catch 0`, or read with `if`, as in \
             `r := f(), if r holds err ( … )`"
                .into()
        }
        ParseError::CatchNeedsFallible => {
            "`catch` handles a value or an error, a `T!`, and the value on its left is none, so \
             it has no error to handle"
                .into()
        }
        ParseError::CatchInsideExpression => {
            "`catch` takes the whole expression on its left, and this word takes the `T!` first, \
             before `catch` could handle it; a `catch` over a `T!` inside a larger expression is \
             not built yet: put the `catch` right after the `T!`, in brackets, as in \
             `a + (half(b) catch 0)`"
                .into()
        }
        ParseError::CatchArmGivesNothing => {
            "a `catch` arm gives the value its `T!` would have given, or leaves, by a `return`, \
             a raise or an `abort`, and on some path this one does neither"
                .into()
        }
        ParseError::HoldsNeedsMember => {
            "`holds` is followed by the name of a member of the union: `v holds a`".into()
        }
        ParseError::NotAMember(named) => {
            let (name, members) = &**named;
            let members = members.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ");
            format!("`{name}` is no member of this union, whose members are {members}")
        }
        ParseError::IsNotTaken => {
            "nothing to the right of `is` checks the left side: in `x is c`, `c`'s own parse sees \
             `is` on its left and checks, as `mut` does in `x is mut` and `number` in `t is number`"
                .into()
        }
        ParseError::UnionApplied => {
            "a union holds one member, so it is not made from values in a row: declare an empty \
             place and write the member, `v := mut num, v.a = …`"
                .into()
        }
        ParseError::OffsetForm => {
            "`offset` takes a number of bits, then the value it marks: `a := offset 32 mut i32`; a \
             number worked out by a sum stands in brackets: `a := offset (8 + 8) mut i32`"
                .into()
        }
        ParseError::OffsetBits => {
            "the number of bits `offset` takes is a `u64`, such as `32`, or a name holding one, \
             such as `n` after `n := u64 32`"
                .into()
        }
        ParseError::OffsetBitsAtRun => {
            "this number is known only when the program runs, and `offset` over a value needs it \
             now: such a number marks a type, `a := offset n pub i32`, and a value takes one \
             known where the line is read, such as `32`"
                .into()
        }
        ParseError::OffsetInsideByte(bits) => format!(
            "`offset` counts bits, and {bits} bits are no whole number of bytes, where alone a \
             field starts today: write a multiple of 8, as `offset 8` for the second byte"
        ),
        ParseError::LayoutTooFar => format!(
            "a value of this type ends past byte {}, the store's whole room, which no value outgrows",
            crate::store::ARENA_CAP
        ),
        ParseError::UnionMemberUnkept(name) => format!(
            "`{name}` cannot be a member of a union: the seed keeps a member whose value moves \
             whole into a place, as a number, a string, a record or a pointer does"
        ),
        ParseError::MoveOfOuterName => {
            "move or free of a name declared outside this loop or function body, or this field's \
             default: the next pass, call or value would find it dead; move or free it outside, \
             or hand it in as a parameter"
                .into()
        }
        ParseError::MoveOfValue => {
            "`move` moves a value out of a place: a name, a field `p.f`, a dereference `p@` or \
             an element `a[k]`. No name holds this value, so there is nothing to move it out of: \
             bind it as it is, `b := f()` for `b := move (f())`"
                .into()
        }
        ParseError::FreeOfHole => {
            "a hole, `T ?`, holds no value yet, so `.free()` has nothing to run or free here".into()
        }
        ParseError::EndsPrimordialName(name) => format!(
            "`{name}` is a name the run starts with, which every imported file reads too, so \
             this program cannot end it: give it a name of your own, `t := {name}`, and end that"
        ),
        ParseError::VersionClosed(name) => format!(
            "`{name}` is built and closed: only the core files the start reads write its names, \
             each in lines of its own top level"
        ),
        ParseError::WrittenInPlaceNoNative(name) => format!(
            "a file the start reads writes in place only a type Rust laid out, and `{name}` is none"
        ),
        ParseError::NativeWrittenByBody(name) => format!(
            "`{name} = …` in a file the start reads takes a type body, `{name} = type ( … )`"
        ),
        ParseError::NativeLaidOut(name) => format!(
            "this body is written into a type whose values Rust lays out and runs, so it declares no \
             `{name}`"
        ),
        ParseError::TypeFieldsDiffer(d) => {
            let (name, at, width) = d.seed;
            let file = match &d.file {
                Some((spelled, file_at, file_width)) => {
                    format!("`{spelled}`, at byte {file_at}, {file_width} bytes")
                }
                None => "nothing".into(),
            };
            format!(
                "field {} of this `type` is {file}, where every type's record keeps `{name}`, at \
                 byte {at}, {width} bytes: this file's first fields of `type` and the seed's record \
                 must agree",
                d.k + 1
            )
        }
        ParseError::TypeFieldWritten(name) => format!(
            "this type is refused: its parse writes into `{name}` another node than the one the \
             seed takes there"
        ),
        ParseError::TypeNotBuilt => {
            "the `parse` that makes this type has not ended, so the type has no size yet: nothing \
             reads its `body`, `size_bytes` or `align_bytes` before that `parse` writes them, and \
             no slot or line of it is read, and no value of it made, before it ends"
                .into()
        }
        ParseError::TypeGivenUp => "the `parse` that stamped this type ended, or stamped another, \
                                    without building it, so it is `?`: it has no `body`, \
                                    `size_bytes` or `align_bytes`, no slot or member, and no value"
            .into(),
        ParseError::TypeFieldsUnwritten(left) => format!(
            "this type is refused: each `tape[0].type = type` makes a type with nothing in it, and \
             after the last one its parse ends before it writes {}; a parse that wants the bytes \
             `type` gives hands its bracket on instead, `tape[0] = tape[1]`, and is used as `type \
             mk ( … )`",
            left.join(", ")
        ),
        ParseError::TypeAlignedAtZero => {
            "this type is refused: its parse writes 0 into `align_bytes`, and no byte is a multiple \
             of 0"
                .into()
        }
        ParseError::FieldOfOwnType(field) => format!(
            "the field `{field}` holds a value of the type this body makes, so each value would hold \
             another inside it, without end: put `@` before the type, and `{field}` holds a pointer \
             to one"
        ),
        ParseError::TypeTooSmall(d) => format!(
            "this type is refused: its parse writes {} into `size_bytes`, where a place of it needs \
             at least {}",
            d.written, d.needs
        ),
        ParseError::SlotInBlock(kind) => format!(
            "the slot `{}` is declared in a bracket read as a block, where the seed builds no slot \
             yet: only the bracket right after `type` declares one",
            kind.spelling()
        ),
        ParseError::BodyInBraces => {
            "a type's body is written in `( … )`; a `{ … }` is a scope kept as a value".into()
        }
    }
}

pub(crate) fn resolve_message(e: &ResolveError) -> String {
    match e {
        ResolveError::Unknown(n) if n.is_empty() => "unknown name".into(),
        ResolveError::Unknown(n) => format!("unknown name `{n}`"),
        ResolveError::OutOfScope(n) => format!("`{n}` is not in scope here"),
        ResolveError::NothingOutward(n) => format!(
            "`.{n}` reads the declaration of `{n}` one scope further out than the innermost, \
             and none stands there"
        ),
        ResolveError::Redeclared(n) => format!(
            "`{n}` is already declared in this scope and still live; a scope declares a \
             spelling once (a name ended by `free {n}` may be declared again), and a scope \
             inside this one may declare it again"
        ),
        ResolveError::Dead(n) => format!("`{n}` is dead here: it was moved or freed above"),
        ResolveError::Unbuilt(n) => {
            format!("`{n}` is used inside its own declaration, before its value is built")
        }
        ResolveError::ReadAbove(n) => format!(
            "`{n}` is read above this line, in this scope, as the `{n}` further out, and the seed \
             does not yet let a name be read above its declaration: declare `{n}` above that \
             read, or give this one another name"
        ),
        ResolveError::Tied(_) => {
            "two spellings match here with the same lex_rank; give one of them a higher lex_rank"
                .into()
        }
        ResolveError::Unmatched { bracket: '{', .. } => {
            "this `{` has no `}`: write `\\{` for a brace as text".into()
        }
        ResolveError::Unmatched { bracket: '»', .. } => {
            "this `»` closes no `«`: a `{…}` in a quote is code".into()
        }
        ResolveError::Unmatched { .. } => "this `«` has no `»`: write `\\«` for one as text".into(),
        ResolveError::Index(RegexTrieError::NodeNotFound) => "unknown name".into(),
        ResolveError::Index(RegexTrieError::BadPattern(p)) => {
            format!("this name's pattern is invalid: {p}")
        }
    }
}

/// Message-only: nodes carry no source positions yet.
pub fn run_message(e: &RunError) -> String {
    match e {
        RunError::NotRunnable(_) => "this is not runnable".into(),
        RunError::NotAFunction(_) => "only a function can be compiled".into(),
        RunError::NoLeaf => "this node was built with no operation to run".into(),
        RunError::NoActivation => "a function's local was read outside any call".into(),
        RunError::Uninitialized => "a value here has no storage to read".into(),
        RunError::NoWholeRead => {
            "a record or hole is not read as one value; read a field or take its address"
                .into()
        }
        RunError::EndsWithParse(Some(name)) => format!(
            "`{name}` owns its value and is freed when this parse ends; write the line that makes \
             the value here, in place of `{name}`"
        ),
        RunError::EndsWithParse(None) => "this line makes a value out of this parse's own names, \
             which end with the parse; write here a line that makes it without reading them"
            .into(),
        RunError::Freezes(words) => {
            let (own, word) = &**words;
            let (ends, instead) = match own {
                Some(own) => (
                    format!("`{own}`"),
                    format!("write the line that makes the value here, in place of `{own}`"),
                ),
                None => (
                    "a value this line makes".into(),
                    "name the value on a line before this one, and use that name here".into(),
                ),
            };
            let word = word.as_ref().map_or("a word here".into(), |word| format!("`{word}`"));
            format!(
                "{ends} ends with this parse, so what reads it here runs now, once, and would \
                 keep what {word} gives now, which can change later; {instead}"
            )
        }
        RunError::NotText => "`lex` takes a string".into(),
        RunError::Output(why) => format!("print could not write to stdout: {why}"),
        RunError::Aborted(message) => message.to_string(),
        RunError::Unwritten(place) => {
            format!("the `?` at {place} is reached, and the code there is not written yet")
        }
        RunError::Raised(raised) => format!("{}: {}", raised.0, raised.1),
        RunError::NoTape => "there is no tape behind this receiver".into(),
        RunError::OffTape => "this index is off the tape".into(),
        RunError::MissingKey => {
            "the map holds no value at this key: `m.set(k, v)` adds one".into()
        }
        RunError::UnknownMap => {
            "this map is the unknown `?`, so no map stands here to read or write: write one \
             first, `m = hashmap K -> V`"
                .into()
        }
        RunError::KeyOwnsMemory => "this `dyad` key owns memory: the map keeps a copy of each key, \
                                    and the copy owns memory of its own, so no read would find it; \
                                    use a number, a text, a type or a record of these as the key"
            .into(),
        RunError::NoName => "this cell holds no name".into(),
        RunError::CellNotAType => {
            "this cell was checked to hold a type, but the tape changed since and it holds something else"
                .into()
        }
        RunError::NotAConstant(ty) => format!(
            "this is read as `{ty}`, but it holds no literal or constant of it: \
             while the parse runs, only a constant is read as its value"
        ),
        RunError::CellNotANode => {
            "this cell was checked against a type, but the tape changed since and it holds no value of it"
                .into()
        }
        RunError::NoFragment => "insert takes a tape fragment".into(),
        RunError::NotOneNode(n) => format!(
            "a type is compared with a piece of tape of one node, the identity it names; this \
             piece holds {n}"
        ),
        RunError::ConstructOffPass => "`tape.construct` builds nodes only on the tape a running \
                                       parse was handed, never on a `lex «…»` fragment"
            .into(),
        RunError::FnOffPass => "`fn` reads its parameters, then its body, only on the tape its \
                                running parse was handed"
            .into(),
        RunError::ConstructFrom(from) => format!(
            "`tape.construct(from, to)` builds the nodes right of the parse's own, so `from` is 1 \
             or more (here {from})"
        ),
        RunError::NoThis => "no value holds this field here".into(),
        RunError::FieldBeforeStamp => {
            "`tape[0]` still holds the type: `tape[0].type = T` makes it a new node first".into()
        }
        RunError::StampNotANodeType => "`tape[0].type = T` makes a new node of `type`, or of a \
                                        type written `type (…)` with a `run` or a `parse` of its \
                                        own, and of no other type yet"
            .into(),
        RunError::NoFieldNamed(name) => {
            format!("the type `tape[0]` was made a node of has no field `{name}`")
        }
        RunError::UnfilledField(i) => format!(
            "field {} of this node's type body was never written by its constructor",
            i + 1
        ),
        RunError::BadIndex(k) => format!("an index cannot be negative ({k})"),
        RunError::PastEnd { index, size } => {
            format!("index {index} is past the end ({size} items)")
        }
        RunError::NoSuchText(number) => format!("no text has the number {number}"),
        RunError::InsideCharacter(byte) => {
            format!("byte {byte} is inside a character, where no word starts")
        }
        RunError::ReadTwoWays { text, byte } => format!(
            "the word that ends at byte {byte} of text {text} was read in two ways, and the word \
             after it depends on which is meant"
        ),
        RunError::BadCount(n) => format!("an alloc count cannot be negative ({n})"),
        RunError::NotDerefable => "only a scalar or a pointer is read through a pointer".into(),
        RunError::NoLayout(_) => "this type has no field layout to construct".into(),
        RunError::EmptyScope => "a scope with nothing in it has no value".into(),
        RunError::NotAScope(_) => "this node is not a scope".into(),
        RunError::OutOfMemory => "the allocator refused this alloc".into(),
        RunError::NoDestructor(_) => "this place has no destructor to run".into(),
        RunError::NoWholeNumber => "a float that is not a number (NaN) or is infinite has no \
                                    whole number, so `lossy` cannot convert it into an integer \
                                    type"
            .into(),
        RunError::RationalArithmetic => {
            "this arithmetic on `rational_number` values has no value: a division by zero, or a \
             result past what a fraction of two i64s holds"
                .into()
        }
        RunError::ArityMismatch => "a call's argument count does not match its function".into(),
        RunError::CompilerUnavailable => {
            "compile() is not available here (parse-time evaluation runs without the compiler)"
                .into()
        }
        RunError::CompileFailed(msg) => format!("compile() failed: {msg}"),
        RunError::Faulted(msg) => format!("the interpreter stopped inside compiled code: {msg}"),
        RunError::Cranelift(msg) => format!("Cranelift: {msg}"),
        RunError::NotCallable(msg) => msg.to_string(),
        RunError::NoLexer => "`lex` can run only where the parser runs it".into(),
        RunError::NoParser => {
            "a `type (…)` in a body, and a line that reads a `dyad` value, are parsed when they \
             run, which needs the parser running"
                .into()
        }
        RunError::NoLogosScope => {
            "a word, a line or the end of a scope was handed to Rust outside a scope that \
             identities/scope.logos reads"
                .into()
        }
        RunError::MintFailed(rendered) => format!("building this `type (…)` failed:\n{rendered}"),
        RunError::InlineOutsideMacro => {
            "`inline` puts its code where the `macro` around it stands, and no `macro` is running \
             here"
                .into()
        }
        RunError::WaitFailed(rendered) => {
            format!(
                "a line that needs a type known only when it runs is parsed then, and here it \
                 failed:\n{rendered}"
            )
        }
        RunError::HeldValueThrown(rendered) => {
            format!(
                "a line that needs a type known only when it runs is parsed then, and the value \
                 it gave where it stands is refused:\n{rendered}"
            )
        }
        RunError::StoodTaken => {
            "a value the pass ran early was read again after its line ended it or a call took it"
                .into()
        }
        RunError::NotKept => "a value its line holds was read where no line holds it".into(),
        RunError::Lex(why) => format!("this text will not lex: {why}"),
        RunError::NoCaller => {
            "`caller` can be read only inside a constructor the parser runs".into()
        }
        RunError::CallerSpot => {
            "`caller` alone is not a value the seed reads; read `caller.scope`".into()
        }
        RunError::UnsettledInclusion => UNSETTLED_INCLUSION.into(),
        RunError::NullPointer => "this pointer holds nothing yet".into(),
        RunError::UnionHolds(members) => match &**members {
            (Some(held), read) => format!(
                "this union holds `{held}`, not `{read}`: a member is read only while the union \
                 holds it"
            ),
            (None, read) => format!(
                "this union holds no member yet, so `{read}` is not there to read: write a \
                 member first"
            ),
        },
        RunError::HeldNodeReplaced => {
            "this line was read for the type of what its `dyad` held, but by the time it reached \
             the `dyad` it held a node of another type"
                .into()
        }
        RunError::TypeMintUnread(path) => {
            let name = path.rsplit_once('/').map_or(*path, |(_, name)| name);
            format!(
                "this mints a type before {path} is read, and `type_mint` keeps every mint: \
                 import it at the top of this file, `import file «./{name}»,`"
            )
        }
        RunError::Parse(e) | RunError::OnTape(e) => parse_message(e),
        RunError::Return(_) => "`return` found no function to leave".into(),
        RunError::TooDeep => {
            format!(
                "nested too deep: the run used up its {} stack; is this recursion ending?",
                work_stack()
            )
        }
    }
}

fn work_stack() -> String {
    format!("{} MiB", crate::stack::WORK_STACK_BYTES / (1024 * 1024))
}

/// Message-only, as [`run_message`].
pub fn compile_message(e: &CompileError) -> String {
    match e {
        CompileError::NotLowerable(_) => "this cannot be compiled yet".into(),
        CompileError::ParsedAtRun => {
            "a line of this function is parsed only when it runs, since a type it needs is known \
             only then, and compiled code cannot parse: the function stays interpreted"
                .into()
        }
        CompileError::Uninitialized => "a value here has no storage to compile against".into(),
        CompileError::NoActivation => "a function's local is compiled outside any call".into(),
        CompileError::NotDerefable => "only a scalar or a pointer is read through a pointer".into(),
        CompileError::NoLayout(_) => "this type has no field layout to construct".into(),
        CompileError::EmptyScope => "a scope with nothing in it has no value".into(),
        CompileError::Internal(what) => format!("the seed broke its own rule: {what}"),
        CompileError::ArityMismatch => "a call's argument count does not match its function".into(),
        CompileError::Cranelift(msg) => format!("the backend rejected this: {msg}"),
        CompileError::TooDeep => {
            format!(
                "this body nests too deep to compile here: the compile used up its {} stack",
                work_stack()
            )
        }
        CompileError::Unwritten(place) => format!(
            "this function may reach the `?` at {place}, which stands in place of code not \
             written yet, so it cannot be built until that code is written"
        ),
        CompileError::Run(e) => run_message(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_col_is_one_based_and_counts_chars() {
        let src = "first\nsecond line\nthird";
        assert_eq!(line_col(src, 0), (1, 1));
        assert_eq!(line_col(src, 4), (1, 5));
        assert_eq!(line_col(src, 6), (2, 1));
        assert_eq!(line_col(src, 13), (2, 8));
        assert_eq!(line_col(src, src.len()), (3, 6));
        assert_eq!(line_col(src, 9999), (3, 6));
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        let src = "x := «a»\nzz";
        let off = src.find("»").unwrap();
        assert_eq!(line_col(src, off), (1, 8));
        assert_eq!(line_col(src, src.find('«').unwrap() + 1), (1, 7));
    }

    #[test]
    fn a_place_counted_on_from_any_mark_is_the_place_counted_from_the_start() {
        let src = "x := «a»\nyy «b», ? \n\n ?«»";
        for from in 0..=src.len() {
            let mark = line_col_from(src, Mark::START, from);
            for offset in 0..=src.len() + 1 {
                let (line, col) = line_col(src, offset);
                let found = line_col_from(src, mark, offset);
                assert_eq!((found.line, found.col), (line, col), "from {from} to {offset}");
            }
        }
    }

    #[test]
    fn render_shows_the_line_and_a_caret() {
        let src = "x := i32 40\nx + zz";
        let off = src.find("zz").unwrap();
        let got = render("f.logos", src, off, "unknown name");
        assert_eq!(got, "f.logos:2:5: error: unknown name\n  x + zz\n      ^");
    }

    #[test]
    fn render_preserves_tabs_in_the_caret_pad() {
        let src = "\tx + zz";
        let off = src.find("zz").unwrap();
        let got = render("f.logos", src, off, "unknown name");
        assert_eq!(got, "f.logos:1:6: error: unknown name\n  \tx + zz\n  \t    ^");
    }

    #[test]
    fn messages_never_print_node_addresses() {
        let msg = run_message(&RunError::NotRunnable(std::ptr::null_mut()));
        assert!(!msg.contains("0x"));
        let msg = compile_message(&CompileError::NotLowerable(std::ptr::null_mut()));
        assert!(!msg.contains("0x"));
    }
}
