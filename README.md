# LogosLang

Logos is a systems language built on one idea: the program, its types, its proofs, the compiler, and the rules of the language's own syntax all live in a single structure, the **Logic Graph**, which the language can read and rewrite. There is no line between "the language" and "what is written in it".

What you can download today is the **bootstrap seed**: a small Rust program that turns Logos source into the Logic Graph, interprets it, and compiles the functions you ask it to compile with Cranelift. It is the fixed starting point the rest of the language is being built on, in Logos. It is not the finished language. The design lives in the project's rules, the ruling document, which the maintainer keeps on a rules server; their last copy in this repository is [DESIGN.md at 51e2a15](https://github.com/ThobiasKnudsen/LogosLang/blob/51e2a15/DESIGN.md). This README is the short version.

## The idea in five points

1. **One block.** Every node in the graph is a *dyad*: one block whose first word is its type and whose value bytes follow. The type says how the value is read. Following type words always ends at `type`, whose type is itself.
2. **One evaluation rule.** To evaluate a dyad, read its type. If the type is a function, run it on the dyad's value. Otherwise the dyad is data. Operators, field access, and `if` are all functions. Operands arrive unevaluated, so `if` runs only the branch it takes without being a special form.
3. **The parser is in the graph.** Every operator, keyword, and type carries its own parse_rank and its own `constructor`, the code that consumes the tokens around it and builds the node. Defining a new operator is writing a type. There is no separate grammar file.
4. **One pass.** Source becomes graph one token at a time, and each expression runs as soon as it is built. Compile-time evaluation is ordinary interpretation that happens earlier: a function can return a type, and an `if` with a known condition drops the untaken branch before it is even parsed.
5. **Interpreted by default, compiled where you say.** Everything runs as a graph walk until you call `f.compile()`. Then the body is lowered to machine code and the next call jumps. The compiled function stays readable through the graph it came from. No build flags exist: the code decides what compiles.

## A tour of the syntax

Every snippet in this section runs on today's seed. Try them with `logos '…'` or in the REPL.

### Declare, assign, and the hole

```logos
x := i32 5,      # declare x: a type followed by a value
y := mut (x + 1),  # declare y: the type is read from the value; mut lets = write it
y = 7,
z := mut i32,    # declare with no value yet: a type with nothing after it
z = 9,
x + y + z        # 21
```

`:=` declares and `=` writes a name declared `mut`. Writing `=` to a name that was never declared, or to one declared without `mut`, is an error, so a typo cannot create a variable and a name is only ever changed where its declaration says so. A name cannot be declared twice while the first is alive: there is no shadowing. `:=` copies, so after `y := x` a write to `y` leaves `x` alone. Left of `:=` stands the name, nothing else, and right of it the value with the gate words that gate it, `mut` and `pub`: `x := i32 5` reads as "x is an i32 holding 5", and `x := mut i32` as "x is a writable i32 with nothing in it yet". A gate word takes the nearest value to its right, so a gated sum is written in brackets, `mut (x + 1)`. A copy takes none of them along: after `x := mut i32 5`, `y := x` is not `mut` and `y := mut x` is.

### The comma

Newlines are whitespace. The one separator is `,`, and it is required between two steps where the second uses a name the first declares. Between independent expressions it is optional. The same comma separates fields and arguments.

### Numbers

A plain number such as `3` is a `rational_number` until it lands in a number type, which converts it exactly: `x + 1` with `x` an `i32` is i32 addition, and `f64 0.1` is refused, since 0.1 has no exact `f64`. A value converts into another number type only when that type holds every value of its own, written (`i64 (x)`) or not: `i32 1 + i64 2` is i64 addition, and `i64 3 + f64 2.0` is refused. A conversion that may lose part of the value is written with `lossy`: `f64 lossy 0.1` is the nearest `f64`, and a float into an integer type gives a value or an error, `i32!`, since a float that is not a number (NaN) or is infinite has no whole number, so `try i32 lossy (f64 2.5)` is `2` and the error is `error.no_whole_number`. `-y` is negation. Integer division by zero does not crash and does not give zero: it saturates, to the type's largest value for a non-negative dividend and its smallest for a negative one, loud enough to notice.

### Functions and scopes

```logos
double := fn (x := i32) -> i32 ( x + x ),
double(21)                                    # 42
```

A parameter list is a record type, each parameter a field with a hole. The return type after `->` is mandatory, `-> void` when there is none. The body is a scope, and a scope's value is its last expression, so `return` is only written to leave early. Any `( … )` is a scope with a value:

```logos
x := ( a := i32 40, a + 2 ),   # x is 42
x
```

Recursion works, and so does compiling it:

```logos
fact := fn (n := i64) -> i64 ( if n <= 1 (1) else (n * fact(n - 1)) ),
fact.compile(),
fact(20)                       # 2432902008176640000
```

### Control flow

```logos
s := mut i32 0,
for i in 0..5 ( if i % 2 == 0 ( s = s + i ) ),
j := mut i32 0,
while j < 5 ( s = s + j, j = j + 1 ),
if s > 10 (s) else (0)         # 16
```

`if`, `while`, and `for` are functions that read their own right side. Bodies are always bracketed scopes. A condition can be any expression, bracketed or not.

### Records

```logos
point := type ( x := pub i32, y := pub i32 ),
p := point (3, 4),
p.x + p.y                      # 7
```

`type` is both the root of every type chain and the keyword that defines one. A type body describes one level: an unmarked member is a field of every value, a `static` one is stored once with the type and read as `point.member`, and the slots (`parse_rank`, `associativity`, `parse`, `run`, `free`) are `static` members the body declares like any other, `parse_rank := static pub 60`. A type with per-value fields is a record. A type whose members are all `static` is a namespace.

### Types are values

A function can return a type. The call runs during the pass, and the result is an ordinary type value that flows through `:=` and `==`:

```logos
pick := fn (i := i32) -> type ( if (i == 0) (i32) else (f64) ),
a := mut pick(1),              # a is an f64 with no value yet
a = 2.5,
pick(0) == i32                 # true
```

### Reflection

`.` reads the fields a value's type declares, and nothing else. `:` asks a word about a value: `x:type` is the type of what `x` holds, and `t:attributes` the marks a type `t` carries. `.:` follows the graph one stored field, raw, and on a name it reads the name's binding rather than its value: `x.:scope` the scope `x` was declared in, `x.:name` its spelling.

```logos
x := i32 5,
x:type == i32 and i32:type == type      # true: a type's type is the root
```

### Pointers and the heap

```logos
a := try alloc 1 of i32 40,                  # an owning pointer, or the error out of memory
b := move a,                                 # a is dead from this line on, b owns the memory
inner := ( c := try alloc 1 of i32 100, c@ ),  # c is freed when its scope closes
b@ + inner - 98                              # 42, then b is freed at program end
```

`@T` is a pointer type, `p@` dereferences, `&x` takes an address. Locals live on the stack and go away with their scope. Heap memory is explicit: `alloc n of T v` returns an owning pointer to `n` cells (`alloc n` to `n` bytes), or the error `error.out_of_memory` where it gets no memory, so it is written `try alloc …`, which passes the error on, and inserts a visible `defer x.free()` into the scope that owns it. Teardowns run last-in first-out at scope exit. `move` moves ownership by ending the old name at parse time, and `x.free()` runs the value's teardown and ends the name now; on a value with no teardown, `n.free()` only ends the name. A type whose body declares `free := static pub fn () -> void (…)` is torn down the same way: binding a new value of it (`a := array i32 [1, 2]`) inserts `defer a.free()`, `b := a` and `b = a` copy it deep, so each name owns and frees its own, `f(a)` borrows, and a function's last value moves out to the caller's name. An array of arrays owns its inner arrays and frees them with itself: `a := array array i32 [[1, 2], [3, 4]]` reads `a[1][0]` as 3, and a name in such a list puts a copy in, `array t [x]`, unless it is moved in, `array t [move x]`. A field owns its value when declared `own`, `items := mut own (array i32) ?`: the type's `free` must then `items.free()`, and `b.items[1]` reads the array through the field. Nothing is destroyed behind your back: every teardown is graph structure you can read. The borrow checker that will prove these uses safe is specified but not yet built, so pointers are unchecked today.

### Comments and strings

`# to end of line` is a comment. It is a real node in the graph, not thrown away, so documentation is a graph query rather than a scraping tool. A string is written `«like this»`, with `{expr}` interpolation inside. There is no I/O yet, so a string cannot be printed. A run prints its final value instead.

### Compile

```logos
sum_to := fn (n := i64) -> i64 (
    i := mut i64 0,
    s := mut i64 0,
    while i < n (
        s = s + i,
        i = i + 1
    ),
    s
),
sum_to.compile(),
sum_to(1000000)
```

Before `sum_to.compile()` the loop is a graph walk. After it, the same function is machine code. A compiled function may call one that is not compiled: the call jumps into the interpreter, and compiling the callee and then the caller again makes it a direct call. Compile order decides the call's shape, never whether it works.

### Import

```
logos import file «./lib.logos»                  # run a file top to bottom
logos 'import file «./lib.logos», double(21)'    # ...and call something it exposes
logos '(logos file «./lib.logos»).double(21)'    # ...or read that one name, with no import
```

A file is reached by `file` and its path written as text, relative to the folder of the file that reads it, so every file name is written the same way, `file «.hidden.logos»` too. `import` reads it as Logos and sets its `pub` names where the `import` stands; `logos file «…»` reads it the same way and gives its scope, whose `pub` names are read with `.`. There is no `main`: the top level is the program. A file read as Logos runs inside its own scope and sees only the built-in names and the files it reads itself, never its reader's, so it means the same thing wherever it is read. A file loads once per run, every reader sharing it, and a cycle is an error. A file exposes only the names it marks `pub`, spelled `name := pub …`; a name is written after its declaration only when declared `mut`, and `pub mut` does both. A file reaches only files inside its project's folder, the folder of the file the command line reads; the command line itself may name any path.

## Defining the language from inside

This is what the first public preview is built to show. An operator is a type that declares its slots: what its nodes hold and compute, where it binds, which way it associates, and how it parses.

```logos
^ := type (
    get_mint := static fn (l := type) -> type (    # builds the mint for a base of type l
        place := type_mint.step(type_mint.step(0, ^), l),  # the key: `^`, then the base's type
        mint := mut type type_mint.kept(place),    # `type` first holds the type, not a place of it
        if mint != ? return mint,                  # each mint is built once
        mint = type (
            lhs := pub l,                          # the operands: one field per cell consumed
            rhs := pub i32,
            output_type := static type l,          # the result follows the base's type
            run := static pub fn () -> output_type (  # what every node computes, its fields read bare
                r := mut output_type 1,
                for 0..rhs ( r = r * lhs ),
                r
            )
        ),
        type_mint.keep(place, mint),
        mint
    ),
    parse_rank := static pub (*.parse_rank + 1),   # binds tighter than *
    associativity := static pub right,
    parse := static pub fn (tape := parsing_tape) -> void! (  # runs at every appearance of ^
        tape[0].type = get_mint(tape[-1]:gives),   # its own cell becomes a node of the mint
        tape[0].lhs = tape[-1],                    # filled by name
        tape[0].rhs = tape[1],
        tape.is_constructed[0] = true,             # and marked done, by the constructor itself
        tape.remove(1),
        tape.remove(-1)
    )
),
f := fn (x := i32) -> i32 ( x ^ 3 + 1 ),
f.compile(),
f(2)
```

The parser hands every constructor the *parsing tape*, the cells around it: `tape[0]` is its own cell, negative offsets are to its left, positive to its right, and it may read, write, insert, and remove, and read the text a cell was lexed from, `tape.spelling[k]`. `tape[k]:type` is a cell's own type and `tape[k]:gives` the type it gives when it runs: for `(x + 2)` with `x` an `i32`, the mint of `+` and `i32`, and `^` mints by the second. Text is the quote: `lex «…»` is the lexer as an identity, handing back the text's cells unconstructed as a tape fragment, and `tape.insert(k, lex «* 2»)` splices them in with their spellings, so a constructor can write code as text and let the driver construct it. `tape[0].type = T` makes the constructor's own cell a new node of its type, whose fields it writes by name, `tape[0].lhs`, and once built the node runs and is never parsed again, while a value of the type that appears later, a name or a call's result, runs the same parse with that value as `tape[0]`, which is how `a[1]` reads an array; a write into a cell replaces the pointer and nothing more, and the constructor says when its cell is done with `tape.is_constructed[0] = true`. Precedence is one number per identity, so a new operator slots between any two existing ones by writing its number relative to theirs. `fn` is the shorthand for a type whose parse_rank, associativity, and constructor are the defaults of a call. Everything above runs today. A slot is a `static` function of its own form: `parse` takes the parsing tape as its parameter `tape`, and a member is a bare name in its own type's code, the innermost declaration of its spelling: `run`, `free` and the type's `static` functions read the fields of the value they work on bare, and `parse` reaches the type's `static` members bare, as `get_mint` above, while a node's fields go through `tape[0]`, and `run`'s body is lexed once where it is written and constructed once per mint `get_mint` builds, so `^` over i32 and over f64 is one definition. A type is minted by code written for it, a function as `get_mint` here, or the chooser's own `parse` as `array`'s in identities/array.logos, whose mint declares a `parse` of its own with a `tape` of its own, and one identity keeps every mint, `type_mint` in identities/type_mint.logos: a key is walked one `step` per argument from place 0, `kept` gives the mint kept at the place reached, or `?`, and `keep` keeps one there.

## What runs today, and what does not

The seed runs:

- the dyad cell, `type` as a value, the dyad view, and type comparison by identity;
- `:=`, `=`, `?`, juxtaposition, and `,`;
- integer, float, and boolean primitives with conversions, compile-time rationals, and rational places and operators in the interpreter;
- `if`, `while`, `for`, functions, scopes, recursion, and records;
- types defined with their own parse_rank, associativity, and a constructor written in Logos, run during the parse over the tape;
- functions returning `type`, dependent declarations, and comptime `if`;
- `alloc`, `move`, `free`, `defer`, `own` in a type, and raw pointers;
- `.compile()` with a deoptimizing JIT;
- `file «path»`, `import file «path»` and `logos file «path»`, the command line as source, and the REPL;
- `pub`, `mut` and `static`, written before the value they gate (`x := mut i32 5`) and kept in its type: a name is written after its declaration only where it says `mut`, and a write along a field path needs `mut` on every step. A write through a pointer needs a `mut` target, `@ mut i32`, and a write into an array a `mut` element, `array mut i32`.

Specified in the rules and not yet built:

- **The rest of the gates.** One read-or-write rule for visibility, borrowing, and reflection alike.
- **The borrow checker.** Many readers or one writer, checked per place, with lexical lifetimes.
- **The rest of the error values.** `T!`, `try` (one covers every `T!` on its right in its expression, `x := try half(a) + half(b)`), `error.X «…»` and `holds` work, and `alloc` and a float converted with `lossy` into an integer type give `T!`. A `T!` nothing reads is refused: a line's, `half(8), print «x»`, a name's, `r := half(8), print «x»`, and one thrown away with `.free()`, `half(8).free()`. `catch` handles a `T!` on the spot, `x := half(a) catch 0` or `x := half(a) catch ( return 0 )`, and its arm can name the error, `x := half(a) catch (e) ( print «{e[0].message}», 0 )`, but it does not yet handle a `T!` inside a larger expression (`1 + half(a) catch 0`). An index out of range, a missing key in a map and a power with no whole result still stop the run with one message.
- **The rewriting engine.** Equality saturation over the graph: one engine for compiler optimization, computer algebra, and your own rewrites, driven by cost functions.
- **Proofs as rewrite rules.** `conjecture ( a := i32, a + a == 2 * a ) proof ( … )`, checked by a small trusted core. A theorem is a rule with an accepted derivation, an axiom a rule a scope accepts without one.
- **Refinement types** with an SMT solver, plus pre- and postconditions.
- **The standard library, I/O, and foreign calls** over the C ABI.
- **Async tasks** on user-defined executors, with preemption at graph boundaries.
- **Arrays and strings as values you can index and print.**
- **Self-hosting.** Each `native` primitive is replaced by Logos source until the seed is only a bootstrap.

## Practical

### Install

Builds for macOS, Linux, and Windows are on the [downloads page](https://logoslang.dev/download/) and on [the releases page](https://github.com/ThobiasKnudsen/LogosLang/releases). Each archive unpacks to a `bin/logos` that runs in place. There is nothing to install.

### Run

```
logos import file «./file.logos»    # run a file
logos 'x := i32 5, x * 2'           # run one line of source
logos                               # start the REPL
logos --help
```

Everything after `logos` is one line of Logos source. There are no subcommands and no flags other than `--help`. A parse error prints `file:line:col` with a caret under the spot. Any error exits with status 1.

### The REPL

Each line is a line of the program, as the command line is: any number of items separated by `,`. A line that gives nothing, a declaration or a `print`, is silent and the session goes on. A line that gives a value shows it and ends the session, as a program ends with its value: `» x := i32 1, 5` shows `5` and exits. To look at a value and go on, write `print «{x + 1}»`. A line that fails leaves no trace: its declarations are rolled back, so the name is free to use again. Ctrl-D also ends the session; either end runs the session's pending teardowns.

### Build from source

```
cargo build --release                                   # target/release/logos
cargo test --release                                    # unit tests and the end-to-end CLI tests
cargo test                                              # the same in the debug profile, where debug_assert! fires
./target/release/logos import file «examples/answer.logos»     # 42
```

Stable Rust is enough. Cranelift is the one heavy dependency. The Rust toolchain is a build dependency, not a runtime one: the binary ships alone.

### Repository layout

- The ruling document is not in the tree: it is the rules on the maintainer's rules server, last copied here as `DESIGN.md` at 51e2a15. Where anything else disagrees with it, it wins.
- `language_sketch.logos` illustrates the rules in code, including parts not yet built.
- `identities/` holds Logos-source specs of the core identities the seed hand-builds: `dyad`, `type`, `fn`, `scope`, `array`, `(`, `proof`.
- `src/` is the seed: the parser, the runtime, the Cranelift lowering, reflection, the node store, the name index, and one file per built-in identity under `src/identities/`.
- `examples/` holds runnable programs, shipped in every release archive.
- `tests/` holds end-to-end tests of the binary and their fixtures.
- `docs/` holds the documentation, one complete tree per `vX.Y.Z`, rendered by the website.

### Versions

Versions are named `vX.Y.Z`. **v0.1.0** is the preview, the first public milestone, built to show the language defining an operator from inside itself. **v1.0.0** is the release and the stability promise, with the standard library and verification included. The seed is the Rust program that runs at every version until self-hosting replaces it, never a version itself. The newest tag today is v0.0.4, and v0.1.0 is in progress.

The docs shipped with v0.0.4 predate the vocabulary rulings of August and September 2026. Where they say *synolon*, *hyle*, or `logos` as the root type, read *dyad*, *value*, and `type`. Where they declare with `:`, read `:= T`.

### Releasing

Pushing a `vX.Y.Z` tag to `main` builds the archives, creates the GitHub Release, and freezes `docs/vX.Y.Z/`. **A tag is a one-way door.** A ruleset blocks deleting or moving any release tag, so a tag whose release workflow fails burns that version number for good, and the next attempt needs a strictly higher version. Run the gates locally before tagging, never to find out whether they pass:

```
cargo test --release
cargo test
bash .github/scripts/docs-check.sh validate
bash .github/scripts/docs-check.sh release vX.Y.Z   # the exact check the gate job runs
bash .github/scripts/docs-check.test.sh
bash .github/scripts/dco-check.test.sh
```

`main` is protected. It takes a pull request with the required checks, never a direct push.

## Performance

The same loop as in the *Compile* section, written the obvious way in each language, measured on one core of a Ryzen 7 5800U laptop (Linux, July 2026). A tight arithmetic loop is the worst case for any interpreter and the best case for optimizing compilers, so this is the widest the gaps get.

| Runner | ns per iteration | vs C |
|---|---|---|
| C, `gcc -O2` (auto-vectorized) | 0.47 | 1.0x |
| Rust, `rustc -O` (scalar loop) | 0.95 | 2.0x |
| **Logos, after `sum_to.compile()`** | **1.4** | **3.0x** |
| **Logos, interpreted** | **140** | **~300x** |
| Python 3.13 (CPython) | ~170 | ~360x |

The Rust row uses `std::hint::black_box`, because as literally written LLVM replaces the loop with the closed-form formula. Interpreted Logos sits in CPython's class while staying a graph walk over fully reflectable structure. One `.compile()` call puts the same function within about 1.5x of Rust's scalar code. The remaining gap is backend work, loop rotation and vectorization, not language overhead. Absolute numbers vary with hardware; the ratios are the point.

## Contributing

Contributions are welcome. Two rules carry weight and CI enforces both.

Every commit needs a `Signed-off-by` line naming its author, which `git commit -s`
writes for you. That line certifies the [Developer Certificate of Origin](./DCO): that
you wrote the change, or may submit somebody else's work under this license. It is the
lightweight alternative to a contributor agreement, and it is how the project can show,
commit by commit, that every line was given deliberately by someone entitled to give it.
Run `git config core.hooksPath .githooks` to have the line added for you.

And the rules rule: quote the rule that licenses a spec-governed change, and stop and
ask when two sources disagree.

[CONTRIBUTING.md](./CONTRIBUTING.md) has the rest.

## License and credit

LogosLang is free and open source under the **Apache License 2.0**. You may use, modify, build on, and redistribute it, including commercially, as long as you keep the required notices.

- **Code:** [Apache-2.0](./LICENSE). Section 4 requires keeping the copyright and [`NOTICE`](./NOTICE) attributions and marking any files you change.
- **The name:** "LogosLang" is a trademark, governed separately by [`TRADEMARK.md`](./TRADEMARK.md). Fork the code freely, but a fork that changes the language must use a different name.

Copyright 2026 Thobias Melfjord Knudsen. LogosLang™.
