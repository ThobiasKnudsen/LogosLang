// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! The parser's checked errors; report.rs renders them.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Name resolution failed; the spelling is in the reason.
    Resolve(ResolveError),
    /// A Logos-written constructor failed while running; carries the
    /// rendered run error.
    ConstructorFailed(Box<String>),
    /// An item the pass ran failed (DESIGN ›Build and run are one
    /// self-directing pass‹).
    Run(crate::run::RunError),
    /// A line of a `type (…)` body that neither fills a slot, declares a
    /// field or member, nor is prose.
    TypeBodyLine,
    /// `macro` anywhere but as a whole line of a type body, the one place the seed builds it.
    MacroOutsideTypeBody,
    /// A `macro` read a name that holds no value where the pass runs it.
    MacroReadsUnmade,
    /// `inline` with no `macro` around it, whose place would take its code.
    InlineOutsideMacro,
    /// The code a `macro` placed in a type body failed as lines of the body; the rendered error,
    /// placed in that code.
    PlacedCodeFailed(Box<String>),
    /// `static` on a parameter or a union's member, which each value holds.
    StaticMisplaced,
    /// `pub` on a parameter, which only its function reads.
    PubParameter,
    /// A value made once at the definition (`static`) read a name that
    /// holds no value there: a parameter or local of the function around it, or a
    /// name declared in the loop or branch around it.
    OnceReadsUnmade,
    /// A field read bare inside a parse, where it goes through `tape[0]`.
    BareFieldInParse(Box<String>),
    /// A field named bare where the line is about no value of its type: the type body's own
    /// lines, or a type inside it.
    FieldWithoutValue(Box<String>),
    /// `tape[0].type = …` anywhere but on a parse's own cell.
    StampOutsideParse,
    /// `tape[0].type = T` for a `T` that gives no type.
    StampNeedsType,
    /// A `static` function that works on a value, called where no value is at hand: `name` as
    /// the call spells it, `member` when that is the name of the member holding it.
    StaticFnNeedsValue { name: Box<String>, member: bool },
    /// `free = …`: `free` frees a value, and is no place to write.
    FreeIsNoPlace,
    /// A type's `free` called, or given an operand, where it would not end the value it frees.
    /// stand-in for #384.
    TeardownUse,
    /// `t.x` where `x` is a place per node, not stored with the type.
    PerNodeThroughType(String),
    /// `cr.x` where Cranelift has no `x`.
    NotInCranelift(String),
    /// A binding in a type body inserted a teardown, which no scope exit runs.
    DeferInTypeBody,
    /// A type body's own declaration failed while running at the definition;
    /// carries the rendered run error.
    TypeBodyFailed(Box<String>),
    /// Scopes nested deeper than the parse's stack holds.
    TooDeep,
    /// The pass needed a type identity and found a place that will only hold
    /// one when the program runs (DESIGN ›A type is a comptime value‹).
    TypeKnownOnlyAtRun,
    /// In a body, the parse needs a type known only when the program runs: the segment it stands
    /// in waits for the run, which the constructor that segment's tape runs first takes up
    /// (`Parser::run_ctor`). With the place an `=` writes, read where it is written. Reported as
    /// [`Self::TypeKnownOnlyAtRun`] where nothing takes it up.
    WaitsForRun(Option<Box<Cell>>),
    /// A value that owns nothing, a `&` or a plain `@T`, landing in an owning place.
    NonOwningIntoOwning,
    /// `dyad (v)` for a `v` whose type's value does not move whole into a new node.
    BadDyadType,
    /// `dyad (…)` over a bracket of the given number of lines, where it takes one.
    DyadTakesOneLine(usize),
    /// `x := T ?` for a `T` known only when its line runs, whose value does not move whole into
    /// the new node laid out then.
    RunPlaceNotData,
    /// A `parse_rank` whose value is not a number known at the definition.
    NonComptimeRank,
    /// An `associativity` whose value is no `direction` known at the definition.
    BadAssociativity,
    /// `lex_rank = …` in a type body that is not a declaration's value: the
    /// rank is the name's, and here there is no name.
    LexRankNeedsName,
    /// `lex_rank := …` in a type body, where the name's rank is written `lex_rank = …`.
    LexRankDeclared,
    /// A rank or a side whose `static` gates only part of its value.
    SlotNotWhole(SlotKind),
    /// A slot declared with other gate words than its own.
    SlotForm(SlotKind),
    /// A slot that holds no `fn` written in its own line, so none that takes the value the slot
    /// works on.
    SlotFnElsewhere(SlotKind),
    /// A slot's `fn` that takes or gives something else than the seed hands it and reads.
    SlotCall(SlotKind),
    /// A field of a type that declares `read` or `write`, read off a value that is neither a
    /// name's place nor a dereference, so has no address the slot runs on.
    SlotUnplaced(Box<String>),
    /// A field of a type that declares `read` or `write` and keeps its values behind a pointer,
    /// as a type that fills `free` does, reached from outside the type.
    SlotBehind(Box<String>),
    /// A read that goes on, by a path or a bracket, past a field whose type's `read` gives
    /// `void!`; the member it goes on to, or the field itself where a bracket follows it.
    SlotReadGoesOn(Box<String>),
    /// A field whose type has an end, read from outside a type whose `read` gives `void!`.
    SlotReadEnds(Box<String>),
    /// A slot written `kind = …`, with the value written for a rank or a side, as its
    /// declaration shows it.
    SlotFilled(SlotKind, Box<String>),
    /// A `run` whose arrow disagrees with the type: `true` where the type declares an
    /// `output_type` and the arrow is `void`, `false` where it declares none.
    RunArrow(bool),
    /// A type with a `run` applied to arguments, `sq(3)`: only its `parse`
    /// fills a node's fields and output, so the call form builds no node.
    RunTypeApplied,
    /// A held run body could not be constructed for a field-type set; carries
    /// the type's spelling at the use and the failure rendered against the
    /// body's text.
    RunBodyFailed { name: String, rendered: String },
    /// The body of a type's function, built as the function is used from another text, failed;
    /// carries its name and the failure rendered against the text it is written in.
    FnBodyFailed { name: String, rendered: String },
    /// `tape[0].f` naming no field declared above; carries `f`.
    NoSuchField(Box<String>),
    /// `tape[0].w` in a parse, where `w` is a word `:` finds with on the cell; carries `w`.
    WordAsField(Box<String>),
    /// `v.f` over a value whose type lays out no fields; carries `f`.
    NotAField(Box<String>),
    /// `x:w` where `w` is a name but none of the built-in words, whether or not it has a member
    /// `of`; carries `w`.
    NotAWord(Box<String>),
    /// `x:5`: a number stands where `:` takes a word; carries the number's spelling.
    NumberIsNoWord(Box<String>),
    /// `x::w`, which reads as `:` with the word `:`: the binding reader `::` is not built yet.
    BindingReaderNotBuilt,
    /// `x:w` where the word `w` finds nothing on what `x` stands for; carries `w`.
    NothingFound(Box<String>),
    /// `x:value`: the seed does not find with the word `value` yet, on any value.
    ValueNotBuilt,
    /// `tape.is_constructed[k] = v` with a `v` that is no bool.
    FlagTakesBool,
    /// An operator lacked a reduced operand on one side.
    MissingOperand,
    /// The tape did not reduce to a single dyad (a dangling operator or operand).
    Trailing,
    /// The input held no expression.
    Empty,
    /// A numeric literal's digits did not parse.
    BadLiteral,
    /// An opener whose closer never came, or a mismatched one (`)` for `[`).
    UnclosedBracket,
    /// A closer where a scope's lines read to the end of the text; carries its spelling.
    StrayCloser(Box<String>),
    /// A construct that requires a `(` (a `record`/parameter list) was not
    /// followed by one.
    ExpectedOpen,
    /// A field list expected a field name where it found neither a name nor `)`.
    ExpectedField,
    /// A fn signature's parameter list was not followed by `->`.
    ExpectedArrow,
    /// A fn signature's `->` was not followed by a return type.
    ExpectedReturnType,
    /// An abstract operator could not resolve a concrete machine op for its
    /// operand types.
    UnsupportedOperands,
    /// An `if` or `while` condition was not a `bool`.
    NonBoolCondition,
    /// An `if` without an `else` where a value is required: with no false
    /// branch it yields unit.
    MissingElse,
    /// An arm of an `if` whose value is used gives nothing, as one ending in `return`, a raise
    /// or `abort`.
    ArmGivesNothing,
    /// The arms of an `if` whose value is used give different types, and no type
    /// written in front of it says which one it gives.
    ArmsDiffer,
    /// One arm of an `if` whose value is used makes its value and another borrows one: who
    /// owns it would show only when it runs.
    ArmsMakeAndBorrow,
    /// A line written after one that always gives its scope a value, which never runs.
    LineAfterValue,
    /// A line written after one that always leaves, a `return`, a raise or an `abort`, which
    /// never runs.
    LineAfterLeave,
    /// A line of a `-> void` function's body gives a value.
    VoidBodyGives,
    /// A line of a `{ … }` gives a value, where the scope itself is the value.
    KeptScopeGives,
    /// A `defer` gives a value, which nothing takes when its scope ends.
    DeferGives,
    /// A line the pass runs may reach a `?` written in place of code; where that `?` is written.
    ReachesUnwritten(Box<String>),
    /// A value is needed, and only a `?` written in place of code gives it, so its type is not
    /// known.
    UnwrittenValue,
    /// A value is needed, and some path ends without giving one: a block one of whose lines
    /// gives only on some paths, a loop.
    EndsWithoutValue,
    /// A line gives a name a block holds out of it, and a reader to its right takes the value on
    /// the way, so the name has moved where nothing hands it on.
    HeldTakenOnTheWay,
    /// A line gives a name its block holds as the block's value through a construct the seed
    /// does not move it out of, so the block's end would free it under the value.
    HeldGivenUnmoved,
    /// A logical operator applied to a non-`bool` operand.
    NonBoolOperands,
    /// A value lands in a type that is not its own and is not known to hold every value of it.
    TypeMismatch,
    /// A [`ParseError::TypeMismatch`] of a number into a number type, which `lossy` converts.
    NumberMayLose,
    /// A [`ParseError::TypeMismatch`] of the address of a place that holds a `dyad` into `@dyad`,
    /// which takes a dyad's own address.
    PlaceOfDyad,
    /// A number literal had no exact value in the type it was committed to.
    UncomputableLiteral,
    /// Arithmetic on plain numbers with no value: a division by zero, or past an `i64` fraction.
    LiteralArithmetic,
    /// A `return` with no function around it to leave.
    ReturnOutsideFunction,
    /// A `return` in a `defer`, at any depth.
    ReturnInDefer,
    /// `return` read as the result place in a `-> void` function.
    ResultPlaceOfVoid,
    /// `return` read as the result place of a type whose values are nodes its `parse` builds.
    ResultPlaceOfNode,
    /// `return` read as the result place in a line read when it runs.
    ResultPlaceInHeldLine,
    /// The result place read before a write fills it.
    ResultUnwritten,
    /// A line gives its value to a body that writes the result place.
    ResultWrittenGives,
    /// A node that gives nothing (a statement, a `-> void` call) stood where a value is
    /// required.
    StatementAsValue,
    /// An assignment target that is not a typed numeric variable: a comptime
    /// binding has no machine storage to write.
    BadAssignTarget,
    /// A write into a field, an element or a pointer's target that lies in a value nothing holds.
    UnheldTarget,
    /// A parse writes the slot where its line takes a place: what a `:=` or `=` line writes, what
    /// `for` counts in, what `&` points at, what `free` and `move` end.
    LineTargetWritten,
    /// A parse writes a value into the right side of a `:=` line whose name holds no bytes of its
    /// own: a type's name, a node's name, a second name of another name's bytes.
    WrittenRhsNoOwnValue,
    /// A parse writes into the right side of a `:=` line a value its name's scope frees where it
    /// did not before, or no longer frees where it did.
    WrittenRhsChangesHolding,
    /// A parse writes into the right side of a `:=` line a hole or a type other than the one the
    /// line declares.
    WrittenRhsValueless,
    /// A parse writes into the right side of a `static` line, whose value was made once where the
    /// line is defined.
    WrittenRhsMadeOnce,
    /// A parse writes the side of an `=` line that also frees the value the `=` displaces.
    LineSideFrees,
    /// A parse writes a side of a line that ended a held name, or a `return`'s value: what the
    /// line frees on its way out was decided for the sides it was read with.
    LineSideEnds,
    /// A parse writes a line's side where the side's type, or the written value's, is known only
    /// when the parse runs: stand-in for #885.
    LineSideUnchecked,
    /// A parse wrote a line of a bracket still on the tape when it ended.
    LineOfUntakenBracket,
    /// The target is a bare literal: `x := 5` binds the name to the number
    /// itself, so there is no storage for `x = 6` to write (DESIGN ›Numeric
    /// literals are uncommitted‹).
    /// Carries the literal's spelling.
    AssignToLiteral(Box<String>),
    /// A gate word (`pub`) where a line's name stands, left of `:=` or of a slot fill.
    GateNeedsValue,
    /// A value given an `offset` that has one already (`offset 8 offset 16 i32`).
    DoubleGate,
    /// A gate word before a word built after it, which it does not take (`mut try …`, `mut not a`).
    GateBeforeLaterWord,
    /// `x = …` on a name not declared `mut`; carries the name.
    NotMutable(Box<String>),
    /// `p@ = …` through a pointer whose target type is not `mut`, an `@i32`, or `a[0] = …` into
    /// the element of an `array i32`, which such a pointer reaches.
    PointeeNotMutable,
    /// `p@ = …` through a pointer to a `dyad` place that is not `mut`, or that holds no node of
    /// its own to end, or through an `@dyad`, which points at no place.
    DyadPointeeNotMutable,
    /// `p@.f = …` through an `@dyad` that is no `@mut dyad`.
    DyadFieldNotMutable,
    /// A `static` function that writes its value, called on one just made whose type is not `mut`.
    MadeNotMutable,
    /// `x.:lex_rank = …` written outside the scope that declares `x`; carries the name.
    LexOutsideScope(Box<String>),
    /// A read of a name declared `T ?` before a sibling write filled it; carries the name.
    Unwritten(Box<String>),
    /// An `import` was not followed by the `file «…»` it reads.
    ImportTakesFile,
    /// A `file «…»` address holding a `{…}`: an address computed when the program runs.
    AddressNotPlain,
    /// An `extern «…»` name holding a `{…}`.
    ExternNotPlain,
    /// An `extern «name»` where the seed exports no Rust function as `name`; carries the name.
    NoExported(Box<String>),
    /// An `extern «name»` was not followed by `fn (…) -> T`.
    ExternTakesSignature,
    /// A body written after `extern «name» fn (…) -> T`.
    ExternBody,
    /// A file read from inside a project names a file outside its project's folder.
    FileOutsideProject {
        /// The path as written.
        path: String,
        /// The project's folder.
        root: String,
    },
    /// `.name` over a file's scope where the file has no `pub` name `name`; carries the name.
    NoPubName(Box<String>),
    /// `.name` from outside the scope `name` is declared in, a file's, a type's or a `{ … }`'s,
    /// where it is no `pub` name; carries the name.
    NotPub(Box<String>),
    /// A `regex` was not followed by a `«…»` quote.
    ExpectedPattern,
    /// A `lex`, `print`, `abort`, `extern` or a category's `:=` was not followed by a `«…»` quote;
    /// carries the word.
    ExpectedQuote(&'static str),
    /// `error` with something to its right that names no category.
    ErrorNeedsCategory,
    /// A raise over a category no open scope declares; carries the category as written.
    UnknownCategory(Box<String>),
    /// `error.X :=` over a category in reach; carries the category.
    CategoryDeclared(Box<String>),
    /// A category standing where a value is read; carries the category.
    CategoryAlone(Box<String>),
    /// A category's path written with space inside it; carries the category.
    CategoryApart(Box<String>),
    /// `lex «» := …`: a spelling of no text, which no lex could ever match.
    EmptySpelling,
    /// `+ := …` or `.x := …`: left of `:=` stands neither a name nor a quoted spelling; carries
    /// what stands there.
    NotAName(Box<String>),
    /// A `}` in a `print` quote with no `{` before it.
    StrayInterpolationClose,
    /// `tape.insert(k, …)` was handed something that is not a tape: `insert`
    /// splices a tape into a tape (DESIGN ›Text is the quote‹).
    InsertTakesTape,
    /// `hashmap` not followed by `K -> V`, or a key or value type whose values are
    /// not one word read by value.
    HashmapShape,
    /// `hashmap K -> V { … }` with a key type other than `string`: each key is a name's spelling.
    ScopeKeysAreText,
    /// A pattern declared in the `{ … }` a `hashmap` reads, which stands for many spellings and so
    /// is no key; carries its pattern.
    PatternIsNoKey(Box<String>),
    /// A constructor edited the tape and returned with its own cell still
    /// unconstructed and still its own identity: neither a decline nor a
    /// construction. Carries the cell's spelling.
    CellLeftUnconstructed(Box<String>),
    /// The pattern a `regex «…»` quotes does not compile, or is empty;
    /// reported at the definition, since the index compiles a branch only on
    /// first lookup.
    BadPattern(String),
    /// A `file «…»` could not be read: the joined path and why.
    FileRead(String),
    /// The named file is already loading: the graph of files reaching files must be a DAG.
    ImportCycle(String),
    ImportFailed {
        /// The path as written after `file`.
        path: String,
        /// The fully rendered inner report (file:line:col, caret and all).
        rendered: String,
    },
    /// A reflection read that does not fit the node's type, an unknown member
    /// on a view, or a read whose honest answer is undefined (a null
    /// constructor slot).
    BadReflectRead,
    /// `op.mint(T, …)` over field types `op`'s chooser makes no mint for.
    NoMint,
    /// A collection member (`.roles`) without its `[index]`: the
    /// bare collection as a first-class value waits for the array type.
    ExpectedIndexBracket,
    /// `x.:dyad` handed on whole for a name whose bytes lie in a frame, with no node of their own.
    NoNodeYet,
    /// `⊆` over two different types that are not both integer types.
    UnsettledInclusion,
    /// A record construction's argument count did not match its field count.
    CtorArity,
    /// A `for` followed by a fresh spelling and then not by `in`: a fresh
    /// spelling can only be the loop variable.
    ExpectedIn,
    /// A `for`'s range was malformed: a missing `..`, or a range part that is
    /// not a primary (a bare full expression would consume the body's `(`).
    ExpectedRange,
    /// A `for`'s literal step was not positive: with the end-exclusive
    /// condition it could never terminate.
    BadStep,
    /// An `&` of something without storage to point at.
    BadAddressOf,
    /// A numeric conversion `T(value)` with not exactly one operand.
    BadCast,
    /// A declaration's type position, or a type variable's fill, held
    /// something that does not evaluate to a type.
    BadDeclaredType,
    /// A field's default that no place holds whole.
    DefaultUnheld,
    /// A field's default that no new value can run, or none may yet.
    DefaultUnfit(Box<Unfit>),
    /// A new name or parameter without its type: `x := ?`, `fn (a)`, `fn (a := ?)`.
    NameNeedsType,
    /// A field of a type without its type: `a := ?`, or `a` alone on its line.
    FieldNeedsType,
    /// A value lands in a `dyad ?` place that it can neither be held as nor moved whole into a
    /// new node: one that is no node where nothing holds the place, or one with an end of its own
    /// that a parameter would only borrow.
    DyadTakesNode,
    /// `type_mint.contents_key` given something other than a place and one read of a node the
    /// tape holds; stand-in for #668.
    ContentsKeyTakesBody,
    /// `type_mint.named` given something other than a type and one read of a tape's cell;
    /// stand-in for #902.
    NamedTakesLine,
    /// A part of a line that waits for the run to parse it holds `:=`, `return`, `free` or `move`,
    /// whose checks the parse makes where they are written; carries the word as written, and
    /// whether it declares.
    WaitingLineHolds { word: Box<String>, declares: bool },
    /// A `while` condition reads the node a call that gives a `dyad` gives where the scan that
    /// holds such a condition before it is parsed does not see it: through a bracket or a
    /// member's call.
    DyadReadEachPass,
    /// A point where the parse needs a value (a box read, a call for a type, a `-> dyad` call an
    /// operator reads, an import) stands after something its own line runs that the pass cannot
    /// run first: what stands before a branch, or a node whose operation is not built yet.
    RunsBeforeUnbuilt,
    /// A typed declaration of a non-numeric type: the declared-type storage
    /// for those is not in the seed yet.
    NonNumericDeclaredType,
    /// A `-> type` call could not be resolved at parse time: its arguments
    /// were not comptime-known, or it did not yield a type.
    NonComptimeTypeCall,
    /// A nested function reached a local or parameter of an enclosing
    /// function: a closure capture, which v1 does not support; it would read
    /// the wrong frame at run time.
    CapturedLocal,
    /// A value with an end passed to a call whose parameter cannot hold it
    /// (`drop_model::param_holds`), so nothing would end it.
    UnboundOwningValue,
    /// A scope's value or a `return` is `&x` of a name a scope it leaves holds: that
    /// scope's end frees the value under the address.
    AddressOfHeld,
    /// `move b` where `b` borrows the value with an end it names: only the owner can move it.
    MoveOfBorrow,
    /// `b.free()` where `b` borrows the value with an end it names: only the owner can free it.
    FreeOfBorrow,
    /// `x.free()` ending a name in an arm without brackets: stand-in for #544.
    BareArmEnd,
    /// `x.free` where `x`'s type declares no `free`, whose default is no value yet: stand-in for #602.
    DefaultFreeRead,
    /// `move p.f` or `move p@` of a field or cell that owns nothing. stand-in for #66
    MoveOfUnownedPath,
    /// `move` or `free` of a field the parse cannot follow back to a name that holds it:
    /// through a pointer, an element, a value no name holds or a borrow, or of a `static`
    /// function's own value.
    UnfollowedPath,
    /// `move` or `free` of a cell reached through something that only borrows it: a pointer
    /// `&` made, a copy of an owner or a parameter without `own`, or a name that borrows the node
    /// whose pointer reaches it.
    EndThroughBorrow,
    /// A `static` function moves an element out of the block its value's field, spelled here,
    /// holds, and does not then give the block up by writing that field.
    BlockKeptAfterMove(Box<String>),
    /// A `return`, a raise or a `try` written after such a move leaves that `static` function
    /// before the write that gives the block up; carries the field's spelling.
    ExitKeepsBlock(Box<String>),
    /// As [`Self::ExitKeepsBlock`], for an exit written earlier in a loop than the move, which
    /// leaves after it on the next pass.
    LoopExitKeepsBlock(Box<String>),
    /// Such a move written in a `defer` that does not give the block up itself; carries the field's
    /// spelling.
    BlockMoveInDefer(Box<String>),
    /// `move` or `free` of a field path under a holder whose type fills its own `free`, which
    /// frees the field with the rest: the path, then that holder, each spelled.
    EndUnderFree(Box<(String, String)>),
    /// `own` before a type that is no plain pointer.
    OwnNeedsPointer,
    /// `own` before a value, or before a type outside a type position: the word names a state, the
    /// act is `move`.
    OwnOutsideType,
    /// A function hands on a value made in it, as its last value or through a `return`, and its
    /// result, a pointer, lacks `own`: the result as it is written with `own`.
    HandsOnMade(String),
    /// As [`Self::HandsOnMade`], where the result does not write its pointer out, as through a
    /// name, so no `own` stands right before it: the result with its pointer written out, `@T`.
    HandsOnMadeNamed(String),
    /// A function whose result says `-> own @T` hands on a borrow, as its last value or through a
    /// `return`.
    OwnResultBorrows,
    /// A `return` in a type's `run` hands on a borrowed pointer, where the `run`'s last value is
    /// a pointer made there and so marks it to hand on what it makes.
    RunReturnBorrows,
    /// A function hands on, as its value or a `return`'s, a function one of its parameters
    /// received, which is a borrow of its call.
    ReceivedFunctionLeaves,
    /// A function written into the place `place` reads `read`, declared in a scope inside the
    /// place's own, or inside that of `holder`, a place a call through which may run what `place`
    /// holds; that scope ends first.
    ReadEndsFirst { read: Box<String>, place: Box<String>, holder: Option<Box<String>> },
    /// A call through a place may run a function written into it that reads a name dead here.
    DeadThroughPlace(Box<ThroughPlace>),
    /// A call works on a value in memory that it, or a function it is handed, may end meanwhile.
    EndsInUse(Box<EndsInUse>),
    /// A type body whose fields, named here, own what they hold, and no `free` to free it.
    FieldsNeedFree(Vec<String>),
    /// A field that each new value writes over one whose default owns something: that one's name,
    /// then the field's.
    StartOverOwner(Box<(String, String)>),
    /// A name of a `{ … }` whose value its scope's end runs a teardown for, or that does not
    /// move whole into a field; carries the name.
    KeptEntry(Box<String>),
    /// A name written above a `fn` of a `{ … }` that reads the value ends before the `}`, so the
    /// value lays out no field where the `fn` reads it.
    KeptReadEnded { name: Box<String>, reader: Box<String> },
    /// `own @T ?` on a parameter, which would consume the caller's argument.
    OwnParameterNotInSeed,
    /// `union` with no `( … )` after it, or with no member in it.
    UnionNeedsMembers,
    /// A union of more members than its tag tells apart.
    UnionTooManyMembers,
    /// A line of a `union ( … )` that is no member: a `static`, a slot fill or a default.
    UnionLine,
    /// `pub` before a union's member, which every scope reads.
    UnionMemberPub,
    /// `offset` in a union member's type, which the union lays out itself.
    UnionMemberOffset,
    /// A member named as the union's own line, `tag`.
    UnionMemberTag,
    /// A member of a union, named here, whose value does not move whole into a place.
    UnionMemberUnkept(Box<String>),
    /// A union type applied to values, as a type with fields is.
    UnionApplied,
    /// `offset` with no number and value after it.
    OffsetForm,
    /// `offset`'s number is no `u64`.
    OffsetBits,
    /// `offset` over a value, its number known only when the line runs.
    OffsetBitsAtRun,
    /// `offset`'s number, held here, starts a field inside a byte.
    OffsetInsideByte(u64),
    /// A type whose values would end past the store's whole room, which no value outgrows.
    LayoutTooFar,
    /// `holds` after a value that is no union.
    HoldsNeedsUnion,
    /// `!` after something that is no type.
    FallibleNeedsType,
    /// `try` before a value that gives no `T!`.
    TryNeedsFallible,
    /// `try` where the innermost function gives no `T!`.
    TryOutsideFallible,
    /// A float of a `lossy` type landing unwritten in an integer place, of the type named: the
    /// conversion gives `T!`, which the place does not hold.
    UnwrittenWholeNumber(Box<String>),
    /// A raise or a `try` in a `defer`, whose error nobody receives.
    ErrorInDefer,
    /// A `T!` given where nothing reads it: a line's value that nothing lands.
    FallibleUnread,
    /// `free` over a `T!`, which would throw its error away.
    FreeOfFallible,
    /// A name that holds a `T!` its scope closes without reading.
    FallibleNameUnread(Box<String>),
    /// `catch` over a value that is no `T!`.
    CatchNeedsFallible,
    /// `catch` after an expression whose `T!` a word built before `catch` takes.
    CatchInsideExpression,
    /// A `catch` arm with a path that neither gives a value nor leaves.
    CatchArmGivesNothing,
    /// `holds` with no member's name after it.
    HoldsNeedsMember,
    /// A name after `holds` that is no member of the union, and the union's members.
    NotAMember(Box<(String, Vec<String>)>),
    /// `is` before a value whose own parse did not take it.
    IsNotTaken,
    /// A `move` or `free` inside a loop or `fn` body names a place declared
    /// outside it: the loop would read a dead name on its next pass, and a
    /// function may own only what its parameters hand it (DESIGN ›`move` and `free` are
    /// static: the parse marks the name dead‹).
    MoveOfOuterName,
    /// `move` of a value no name holds: there is no place to move it out of.
    MoveOfValue,
    /// `free` of a hole, which holds no value.
    FreeOfHole,
    /// `move` or `free` of a name the run starts with (`i32`), which every section reads;
    /// carries the name.
    EndsPrimordialName(Box<String>),
    /// The version's bracket anywhere but in a line of a file the start reads; carries its name.
    VersionClosed(Box<String>),
    /// A file the start reads writes with `=` a name that holds no type Rust laid out; carries the
    /// name.
    WrittenInPlaceNoNative(Box<String>),
    /// `x = …` in a file the start reads, for a type Rust laid out, with a right side that is no
    /// type body; carries the name.
    NativeWrittenByBody(Box<String>),
    /// The body written for a type Rust laid out declares a field or a `run` of its own; carries
    /// the line's name.
    NativeLaidOut(Box<String>),
    /// The fields `type = type ( … )` declares first differ from those every record starts
    /// with.
    TypeFieldsDiffer(Box<FieldsDiffer>),
    /// A parse writes a node into one of the fields every record starts with that is not the one
    /// the seed takes there; carries the field's name.
    TypeFieldWritten(Box<String>),
    /// The `body`, `size_bytes` or `align_bytes` of a type read before the `parse` that makes it has
    /// written it, or a line of its body, a slot or a value of it before that `parse` has ended.
    TypeNotBuilt,
    /// A field, a member or a value of a type that the `parse` which stamped it left without building
    /// it.
    TypeGivenUp,
    /// A parse that stamps its node with `type` over a bracket ends and has left these unwritten
    /// since its last stamp: `body`, a field's `offset N`, `size_bytes`, `align_bytes`.
    TypeFieldsUnwritten(Vec<String>),
    /// A field of a type body, by its name, holds a value of the type the body makes.
    FieldOfOwnType(String),
    /// A parse writes 0 into the `align_bytes` of the type it makes.
    TypeAlignedAtZero,
    /// A parse writes a `size_bytes` its type's fields reach past.
    TypeTooSmall(Box<TooSmall>),
    /// A line of a block a Logos parse stamps a type over declares a slot.
    SlotInBlock(SlotKind),
    /// A Logos parse stamps a type over a `{ … }`.
    BodyInBraces,
}

/// What keeps the value on a field's line from being its default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    /// It uses this name, whose place ends with the call that makes it.
    OfCall(String),
    /// It gives a `dyad`, which the type's parse reads through to what the node holds.
    OfDyad,
    /// It is a type held as a value, `type T`, that only its own run gives, and the type's parse
    /// reads through to the type held now.
    TypeAtRun,
    /// It leaves the function that makes the value: a `try`, or a `return`.
    Leaves,
    /// It gives this field of a type with a `run` or a `parse` of its own something to own, and
    /// each read of the field gives it again.
    EachRead(String),
    /// Only its run gives its type, which is the field's: the field's name, its line as far as a
    /// type would stand, and the default as it stands after one.
    TypedByRun { field: String, line: String, default: String },
}

/// The `size_bytes` a parse writes, and the bytes a place of the type needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooSmall {
    pub written: u64,
    pub needs: u64,
}

/// A function written into `place` at `at`, spelled `function` where the write names it, and
/// the name it reads that is dead where the place is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThroughPlace {
    pub place: String,
    pub function: Option<String>,
    pub at: String,
    pub read: String,
}

/// How a function ends the memory a value lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    /// It gives the value that owns the memory another block.
    Grows,
    /// It frees a place the value lies in, or writes over it.
    Replaces,
    /// What it does is known only when it runs.
    Unknown,
    /// It ends a `dyad`, and with it what only the run knows.
    Dyad,
    /// It ends something the value itself owns.
    Inside,
}

/// Who ends the memory a value lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndsBy {
    /// The function called.
    Called,
    /// A function the call hands it; `kept` where the program can keep what that one gives and
    /// write it into the value.
    Handed { kept: bool },
    /// An argument the call takes after the value.
    Argument,
    /// A `free` that a write runs.
    Write,
}

/// The call of `called`, or the write, [`ParseError::EndsInUse`] refuses: the function that may
/// end the memory, spelled, or empty for one no name holds, or the argument that does; the line that
/// does it, where that was parsed only as it ran; whether the place it ends is the value's own;
/// whether the value is the one `called` works on; whether a pointer kept on the path points into
/// the memory; that place and the value the call uses, each as written, where they are written as a
/// path. Of a write, only what its `free` does is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndsInUse {
    pub does: Ends,
    pub itself: bool,
    pub works_on: bool,
    pub function: String,
    pub line: Option<String>,
    pub by: EndsBy,
    pub kept_pointer: bool,
    pub called: String,
    pub place: Option<String>,
    pub value: Option<String>,
}

/// Where the file's fields of `type` and the seed's record part: the `k`th field each lays out,
/// as its spelling, its byte and its width, `None` where the file declares fewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldsDiffer {
    pub k: usize,
    pub file: Option<(String, usize, usize)>,
    pub seed: (&'static str, usize, usize),
}

impl ParseError {
    /// A refusal from `Parser::type_known_now` of an operand that does name a type, which only
    /// running gives: the program's run, or that of a part of its line that cannot run first.
    pub(crate) fn type_given_by_running(&self) -> bool {
        matches!(
            self,
            ParseError::TypeKnownOnlyAtRun
                | ParseError::RunsBeforeUnbuilt
                | ParseError::WaitsForRun(_)
        )
    }

    /// This error met in the right side of an `=` into `place`: a wait for the run carries the
    /// place, which its line writes when it runs.
    pub(crate) fn written_into(self, place: &Cell) -> ParseError {
        match self {
            ParseError::WaitsForRun(None) => ParseError::WaitsForRun(Some(Box::new(*place))),
            e => e,
        }
    }

    /// This error where nothing can wait for the run: the checked refusal a wait stands for.
    pub(crate) fn refused_now(self) -> ParseError {
        match self {
            ParseError::WaitsForRun(_) => ParseError::TypeKnownOnlyAtRun,
            e => e,
        }
    }
}
