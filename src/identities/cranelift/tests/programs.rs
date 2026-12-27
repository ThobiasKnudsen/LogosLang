// Copyright 2026 Thobias Melfjord Knudsen
// SPDX-License-Identifier: Apache-2.0

//! Functions built whole, each by an interpreted and by a compiled function, and called from
//! interpreted and from compiled code; and what a program meets that Cranelift refuses.

use super::*;

/// The version whose `FunctionBuilder` the calls in `build.rs` were read from.
const READ: &str = "0.133.1";

#[test]
fn the_builders_calls_were_read_from_this_version() {
    for (name, version) in [
        ("cranelift-codegen", cranelift_codegen::VERSION),
        ("cranelift-frontend", cranelift_frontend::VERSION),
        ("cranelift-module", cranelift_module::VERSION),
    ] {
        assert_eq!(
            version, READ,
            "{name} moved: read its `FunctionBuilder` again, give `build.rs` each call that came, \
             went or changed, then set `READ`"
        );
    }
}

/// A program that builds `f`.
struct Program {
    /// What stands before it.
    before: &'static str,
    shape: &'static str,
    /// What the building function does once its first block is open, with `p` the block's
    /// parameters.
    body: &'static str,
    /// The type each call gives, and the calls with the number of each.
    gives: &'static str,
    calls: &'static [(&'static str, i64)],
}

const LOOP_AND_CALL: Program = Program {
    before: "twice := fn (n := i32) -> i32 ( n * 2 ),",
    shape: "fn (to := i32) -> i32",
    body: "head := cr.create_block(),
        body := cr.create_block(),
        done := cr.create_block(),
        sum := cr.declare_var(cr.I32),
        i := cr.declare_var(cr.I32),
        cr.def_var(sum, cr.iconst(cr.I32, 0)),
        cr.def_var(i, p[0]),
        cr.jump(head, array cr.Value []),
        cr.switch_to_block(head),
        cr.brif(cr.use_var(i), body, array cr.Value [], done, array cr.Value []),
        cr.switch_to_block(body),
        cr.seal_block(body),
        call := cr.call(cr.declare_func_in_func(twice), array cr.Value [cr.use_var(i), p[1]]),
        r := cr.inst_results(call),
        cr.def_var(sum, cr.iadd(cr.use_var(sum), r[0])),
        cr.def_var(i, cr.iadd_imm(cr.use_var(i), -1)),
        cr.jump(head, array cr.Value []),
        cr.seal_block(head),
        cr.switch_to_block(done),
        cr.return(array cr.Value [cr.use_var(sum)])",
    gives: "i32",
    calls: &[("f(4)", 20), ("f(0)", 0)],
};

const BLOCKS: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "later := cr.create_block(),
        cold := cr.create_block(),
        last := cr.create_block(),
        r := cr.append_block_param(last, cr.I32),
        cr.append_block_params_for_function_returns(cold),
        c := cr.block_params(cold),
        cr.set_cold_block(cold),
        cr.set_srcloc(7),
        cr.set_val_label(p[0], cr.srcloc()),
        five := cr.iconst(cr.I32, 5),
        cr.brif(p[0], later, array cr.Value [], cold, array cr.Value [five]),
        cr.insert_block_after(last, cr.current_block()),
        cr.switch_to_block(later),
        cr.jump(cold, array cr.Value [p[0]]),
        cr.change_jump_destination(cr.last_inst(later), cold, last),
        cr.switch_to_block(cold),
        cr.return(array cr.Value [c[0]]),
        cr.switch_to_block(last),
        cr.return(array cr.Value [cr.iadd_imm(r, 100)])",
    gives: "i32",
    calls: &[("f(3)", 103), ("f(0)", 5)],
};

const VARIABLES: Program = Program {
    before: "",
    shape: "fn (a := i64) -> i64",
    body: "v := cr.declare_var(cr.I64),
        cr.declare_var_needs_stack_map(v),
        cr.declare_value_needs_stack_map(p[0]),
        cr.try_def_var(v, p[0]),
        cr.return(array cr.Value [cr.try_use_var(v)])",
    gives: "i64",
    calls: &[("f(8)", 8)],
};

const FINISHED: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i8",
    body: "cr.ensure_inserted_block(),
        after := cr.create_block(),
        cr.return(array cr.Value [cr.icmp(«eq», cr.special_param(«vmctx»), p[1])]),
        cr.seal_all_blocks(),
        cr.switch_to_block(after),
        gone := cr.is_unreachable(),
        if gone ( cr.trap(«user1») ) else ( cr.return(array cr.Value []) ),
        cr.finalize()",
    gives: "i8",
    calls: &[("f(0)", 1)],
};

const MEMORY: Program = Program {
    before: "",
    shape: "fn (a := i64) -> i64",
    body: "from := cr.create_sized_stack_slot(«explicit_slot», 16, 3),
        to := cr.create_sized_stack_slot(«explicit_slot», 16, 3),
        x := cr.stack_addr(cr.I64, from, 0),
        y := cr.stack_addr(cr.I64, to, 0),
        size := cr.iconst(cr.I64, 16),
        cr.call_memset(x, cr.iconst(cr.I8, 1), size),
        cr.stack_store(p[0], from, 8),
        cr.call_memcpy(y, x, size),
        order := cr.call_memcmp(x, y, size),
        cr.emit_small_memset(x, 0, 8, 8, «»),
        cr.emit_small_memory_copy(x, y, 8, 8, 8, true, «»),
        same := cr.emit_small_memory_compare(«eq», x, y, 8, 8, 8, «»),
        cr.call_memmove(x, y, size),
        both := cr.iadd(cr.sextend(cr.I64, order), cr.uextend(cr.I64, same)),
        cr.return(array cr.Value [cr.iadd(cr.stack_load(cr.I64, from, 8), both)])",
    gives: "i64",
    calls: &[("f(41)", 42)],
};

const CONSTANTS: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "sum := cr.iadd_imm(p[0], 5),
        product := cr.imul_imm(sum, 3),
        half := cr.udiv_imm(product, 2),
        third := cr.sdiv_imm(half, -3),
        left := cr.srem_imm(third, 7),
        low := cr.band_imm(left, 255),
        small := cr.urem_imm(low, 100),
        more := cr.bor_imm(small, 8),
        other := cr.bxor_imm(more, 1),
        round := cr.rotl_imm(other, 4),
        back := cr.rotr_imm(round, 4),
        up := cr.ishl_imm(back, 2),
        down := cr.ushr_imm(up, 1),
        end := cr.sshr_imm(down, 2),
        is := cr.icmp_imm(«eq», end, 29),
        cr.return(array cr.Value [cr.iadd(end, cr.uextend(cr.I32, is))])",
    gives: "i32",
    calls: &[("f(20)", 30)],
};

const JUMP_TABLE: Program = Program {
    before: "",
    shape: "fn (i := u32) -> i32",
    body: "other := cr.create_block(),
        one := cr.create_block(),
        q := cr.append_block_param(one, cr.I32),
        ten := cr.iconst(cr.I32, 10),
        twenty := cr.iconst(cr.I32, 20),
        table := cr.create_jump_table(
            cr.block_call(other, array cr.Value []),
            array cr.BlockCall [
                cr.block_call(one, array cr.Value [ten]),
                cr.block_call(one, array cr.Value [twenty])
            ]
        ),
        cr.br_table(p[0], table),
        cr.switch_to_block(other),
        cr.return(array cr.Value [cr.iconst(cr.I32, -1)]),
        cr.switch_to_block(one),
        cr.return(array cr.Value [q])",
    gives: "i32",
    calls: &[("f(0)", 10), ("f(1)", 20), ("f(9)", -1)],
};

const TRY_CALL: Program = Program {
    before: "twice := fn (n := i32) -> i32 ( n * 2 ),",
    shape: "fn (a := i32) -> i32",
    body: "int := cr.AbiParam(cr.I32, «normal», «none»),
        context := cr.AbiParam(cr.I64, «vmctx», «none»),
        shape := cr.make_signature(
            array cr.AbiParam [int, context],
            array cr.AbiParam [cr.AbiParam(cr.I32, «normal», «none»)],
            «system_v»
        ),
        good := cr.create_block(),
        r := cr.append_block_param(good, cr.I32),
        bad := cr.create_block(),
        e := cr.append_block_param(bad, cr.I64),
        table := cr.create_exception_table(
            cr.import_signature(shape),
            cr.block_call(good, array cr.Value [cr.TryCallRet(0)]),
            array cr.ExceptionTableItem [
                cr.Context(p[1]),
                cr.Tag(1, cr.block_call(bad, array cr.Value [cr.TryCallExn(0)])),
                cr.Default(cr.block_call(bad, array cr.Value [cr.TryCallExn(1)]))
            ]
        ),
        cr.try_call(cr.declare_func_in_func(twice), p, table),
        cr.switch_to_block(good),
        cr.return(array cr.Value [r]),
        cr.switch_to_block(bad),
        cr.return(array cr.Value [cr.ireduce(cr.I32, e)])",
    gives: "i32",
    calls: &[("f(21)", 42)],
};

const GLOBALS: Program = Program {
    before: "table := cr.declare_data(false),
        cr.define_data(table, array u8 [42, 0, 0, 0, 0, 0, 0, 0], 8),",
    shape: "fn (a := i64) -> i64",
    body: "context := cr.create_global_value(cr.VMContext()),
        at := cr.create_global_value(cr.IAddImm(context, 8, cr.I64)),
        held := cr.create_global_value(
            cr.Load(cr.declare_data_in_func(table), 0, cr.I64, «readonly»)
        ),
        copy := cr.create_global_value(cr.Symbol(«Memcpy», 0, false, false)),
        region := cr.insert_alias_region(1, «the table»),
        base := cr.symbol_value(cr.I64, cr.declare_data_in_func(table)),
        again := cr.load(cr.I64, cr.with_alias_region(«readonly», region), base, 0),
        moved := cr.isub(cr.global_value(cr.I64, at), cr.global_value(cr.I64, context)),
        is := cr.icmp_imm(«ne», cr.symbol_value(cr.I64, copy), 0),
        sum := cr.iadd(cr.iadd(moved, cr.global_value(cr.I64, held)), again),
        cr.return(array cr.Value [cr.iadd(cr.iadd(sum, cr.uextend(cr.I64, is)), p[0])])",
    gives: "i64",
    calls: &[("f(0)", 93)],
};

const COUNTER: Program = Program {
    before: "count := cr.declare_data(true),
        cr.define_data(count, array u8 [0, 0, 0, 0], 4),",
    shape: "fn () -> i32",
    body: "at := cr.symbol_value(cr.I64, cr.declare_data_in_func(count)),
        next := cr.iadd_imm(cr.load(cr.I32, «», at, 0), 1),
        cr.store(«», next, at, 0),
        cr.return(array cr.Value [next])",
    gives: "i32",
    calls: &[("f() * 10 + f()", 12)],
};

const LIBRARY_CALL: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "float := cr.AbiParam(cr.F32, «normal», «none»),
        shape := cr.import_signature(cr.make_signature(
            array cr.AbiParam [float],
            array cr.AbiParam [cr.AbiParam(cr.F32, «normal», «none»)],
            «system_v»
        )),
        floor := cr.import_function(
            «FloorF32», cr.import_signature(cr.signature(shape)), false, false
        ),
        half := cr.fdiv(cr.fcvt_from_sint(cr.F32, p[0]), cr.f32const(2.0)),
        r := cr.inst_results(cr.call(floor, array cr.Value [half])),
        cr.return(array cr.Value [cr.fcvt_to_sint(cr.I32, r[0])])",
    gives: "i32",
    calls: &[("f(-7)", -4), ("f(7)", 3)],
};

const BYTES: Program = Program {
    before: "",
    shape: "fn () -> i16",
    body: "half := cr.f16const(array u8 [0, 60]),
        cr.return(array cr.Value [cr.bitcast(cr.I16, «», half)])",
    gives: "i16",
    calls: &[("f()", 15360)],
};

const EACH_OTHER: Program = Program {
    before: "even := cr.declare_function(fn (n := i32) -> i32),
        odd := cr.declare_function(fn (n := i32) -> i32),
        step := fn (other := cr.FuncRef, at_zero := i64) -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b),
            p := cr.block_params(b),
            more := cr.create_block(),
            done := cr.create_block(),
            cr.brif(p[0], more, array cr.Value [], done, array cr.Value []),
            cr.switch_to_block(more),
            c := cr.call(other, array cr.Value [cr.iadd_imm(p[0], -1), p[1]]),
            cr.return(cr.inst_results(c)),
            cr.switch_to_block(done),
            cr.return(array cr.Value [cr.iconst(cr.I32, at_zero)])
        ),
        cr.define_function(even, fn () -> void ( step(cr.declare_func_in_func(odd), 1) )),
        cr.define_function(odd, fn () -> void ( step(cr.declare_func_in_func(even), 0) )),",
    shape: "fn (n := i32) -> i32",
    body: "cr.return(cr.inst_results(cr.call(cr.declare_func_in_func(even), p)))",
    gives: "i32",
    calls: &[("f(10)", 1), ("f(7)", 0), ("odd(7)", 1)],
};

const TAIL_CALL: Program = Program {
    before: "int := cr.AbiParam(cr.I32, «normal», «none»),
        shape := fn () -> cr.Signature (
            cr.make_signature(array cr.AbiParam [int, int], array cr.AbiParam [int], «tail»)
        ),
        count := cr.declare_function(shape()),
        count_body := fn () -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b),
            p := cr.block_params(b),
            more := cr.create_block(),
            done := cr.create_block(),
            cr.brif(p[0], more, array cr.Value [], done, array cr.Value []),
            cr.switch_to_block(more),
            f := cr.declare_func_in_func(count),
            cr.return_call(f, array cr.Value [cr.iadd_imm(p[0], -1), cr.iadd_imm(p[1], 2)]),
            cr.switch_to_block(done),
            cr.return(array cr.Value [p[1]])
        ),
        cr.define_function(count, count_body),",
    shape: "fn (n := i32) -> i32",
    body: "zero := cr.iconst(cr.I32, 0),
        c := cr.call(cr.declare_func_in_func(count), array cr.Value [p[0], zero]),
        cr.return(cr.inst_results(c))",
    gives: "i32",
    calls: &[("f(1000000)", 2_000_000)],
};

const WIDE: Program = Program {
    before: "wide := cr.AbiParam(cr.I128, «normal», «none»),
        half := cr.AbiParam(cr.I64, «normal», «none»),
        multiply := fn () -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b),
            p := cr.block_params(b),
            product := cr.imul(p[0], p[1]),
            halves := cr.isplit(product),
            cr.return(array cr.Value [product, halves[1]])
        ),
        high := cr.function(
            cr.make_signature(
                array cr.AbiParam [wide, wide], array cr.AbiParam [wide, half], «system_v»
            ),
            multiply
        ),",
    shape: "fn (a := i64, b := i64) -> i64",
    body: "x := cr.uextend(cr.I128, p[0]),
        y := cr.uextend(cr.I128, p[1]),
        c := cr.call(cr.declare_func_in_func(high), array cr.Value [x, y]),
        r := cr.inst_results(c),
        cr.return(array cr.Value [r[1]])",
    gives: "i64",
    calls: &[("f(9223372036854775807, 9223372036854775807)", 4611686018427387903), ("f(3, 4)", 0)],
};

const NESTED: Program = Program {
    before: "one := fn () -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b),
            cr.return(array cr.Value [cr.iconst(cr.I32, 1)])
        ),",
    shape: "fn (a := i32) -> i32",
    body: "before := cr.iadd_imm(p[0], 10),
        inner := cr.function(fn (a := i32) -> i32, one),
        r := cr.inst_results(cr.call(cr.declare_func_in_func(inner), p)),
        cr.return(array cr.Value [cr.iadd(r[0], before)])",
    gives: "i32",
    calls: &[("f(31)", 42)],
};

const RECORDS: Program = Program {
    before: "pair := type ( a := pub i32, b := pub i32 ),",
    shape: "fn (x := pair) -> pair",
    body: "cr.store(«», cr.load(cr.I32, «», p[1], 4), p[0], 0),
        cr.store(«», cr.load(cr.I32, «», p[1], 0), p[0], 4),
        cr.return(array cr.Value [])",
    gives: "i32",
    calls: &[("q := f(pair(1, 2)), q.a * 10 + q.b", 21)],
};

/// The byte of a built record that no field lies on, in memory a call before it wrote.
const UNUSED_BYTE: Program = Program {
    before: "pair := type ( a := pub mut u8, b := pub mut u32 ),
        over := type ( wide := pub mut pair, all := pub offset 0 mut u64, gap := pub offset 8 mut u8 ),
        fills := fn () -> u64 (
            a := mut u64 9223372036854775807,
            b := mut u64 9223372036854775807,
            c := mut u64 9223372036854775807,
            a + b - c
        ),",
    shape: "fn () -> pair",
    body: "cr.store(«», cr.iconst(cr.I8, 1), p[0], 0),
        cr.store(«», cr.iconst(cr.I32, 2), p[0], 4),
        cr.return(array cr.Value [])",
    gives: "i32",
    calls: &[(
        "v := mut over, v.gap = 3, v.wide = f(), n := mut u64 0, i := mut i32 0, s := mut i32 0,
            while i < 3 ( n = fills(), v.gap = 3, v.wide = f(), s = s + v.gap, i = i + 1 ),
            s * 10 + v.wide.a",
        1,
    )],
};

/// Values in the types of a Logos function that built code calls, each with its sign.
const PACKED: Program = Program {
    before: "low := fn (a := i8, b := i16, c := i32, d := u8) -> i16 (
            if a < 0 and b < 0 and c < 0 and d > 199 ( b ) else ( 7 )
        ),",
    shape: "fn (a := i8, b := i16, c := i32, d := u8) -> i16",
    body: "cr.return(cr.inst_results(cr.call(cr.declare_func_in_func(low), p)))",
    gives: "i16",
    calls: &[("f(-1, -2, -3, 200)", -2), ("f(-1, -2, 3, 200)", 7)],
};

const PACKED_RECORDS: Program = Program {
    before: "pair := type ( a := pub i32, b := pub i32 ),
        turn := fn (x := pair, by := i8, n := i64) -> pair (
            if by < 0 and n == 4000000000 ( pair(x.b, x.a) ) else ( x )
        ),",
    shape: "fn (x := pair, by := i8, n := i64) -> pair",
    body: "cr.return(cr.inst_results(cr.call(cr.declare_func_in_func(turn), p)))",
    gives: "i32",
    calls: &[
        ("q := f(pair(1, 2), -3, 4000000000), q.a * 10 + q.b", 21),
        ("q := f(pair(1, 2), 3, 4000000000), q.a * 10 + q.b", 12),
    ],
};

/// `low` and `high` call each other and `low` calls `last`, which is defined after both.
const WAITING: Program = Program {
    before: "first := cr.declare_function(fn (n := i32) -> i32),
        low := cr.declare_function(fn (n := i32) -> i32),
        high := cr.declare_function(fn (n := i32) -> i32),
        last := cr.declare_function(fn (n := i32) -> i32),
        calls := fn (of := cr.FuncRef, less := i64, more := i64) -> void (
            p := cr.block_params(cr.current_block()),
            c := cr.call(of, array cr.Value [cr.iadd_imm(p[0], less), p[1]]),
            r := cr.inst_results(c),
            cr.return(array cr.Value [cr.iadd_imm(r[0], more)])
        ),
        start := fn () -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b)
        ),
        low_body := fn () -> void (
            start(),
            p := cr.block_params(cr.current_block()),
            more := cr.create_block(),
            done := cr.create_block(),
            cr.brif(p[0], more, array cr.Value [], done, array cr.Value []),
            cr.switch_to_block(more),
            c := cr.call(cr.declare_func_in_func(high), p),
            cr.return(cr.inst_results(c)),
            cr.switch_to_block(done),
            end := cr.call(cr.declare_func_in_func(last), p),
            cr.return(cr.inst_results(end))
        ),
        high_body := fn () -> void ( start(), calls(cr.declare_func_in_func(low), -1, 1) ),
        last_body := fn () -> void (
            start(),
            cr.return(array cr.Value [cr.iconst(cr.I32, 100)])
        ),
        cr.define_function(first, high_body),
        cr.define_function(low, low_body),
        cr.define_function(high, high_body),
        cr.define_function(last, last_body),",
    shape: "fn (n := i32) -> i32",
    body: "cr.return(cr.inst_results(cr.call(cr.declare_func_in_func(first), p)))",
    gives: "i32",
    calls: &[("f(3)", 103), ("f(1)", 101)],
};

const DATA_LATER: Program = Program {
    before: "table := cr.declare_data(false),
        reads := cr.function(fn () -> i64, fn () -> void (
            b := cr.create_block(),
            cr.append_block_params_for_function_params(b),
            cr.switch_to_block(b),
            at := cr.symbol_value(cr.I64, cr.declare_data_in_func(table)),
            cr.return(array cr.Value [cr.uload8(cr.I64, «», at, 0)])
        )),
        cr.define_data(table, array u8 [42], 1),",
    shape: "fn () -> i64",
    body: "cr.return(cr.inst_results(cr.call(cr.declare_func_in_func(reads), p)))",
    gives: "i64",
    calls: &[("f()", 42)],
};

const ATOMICS: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "slot := cr.create_sized_stack_slot(«explicit_slot», 4, 2),
        at := cr.stack_addr(cr.I64, slot, 0),
        cr.stack_store(p[0], slot, 0),
        first := cr.atomic_rmw(cr.I32, «», «sub», at, cr.iconst(cr.I32, 30)),
        second := cr.atomic_cas(«», at, cr.iconst(cr.I32, 70), cr.iconst(cr.I32, 5)),
        both := cr.iadd(cr.imul_imm(first, 1000), second),
        cr.return(array cr.Value [cr.iadd(cr.imul_imm(both, 10), cr.stack_load(cr.I32, slot, 0))])",
    gives: "i32",
    calls: &[("f(100)", 1_000_705)],
};

const LANES: Program = Program {
    before: "",
    shape: "fn (a := i8, b := i8) -> i32",
    body: "ones := cr.splat(cr.I8X16, p[0]),
        marked := cr.insertlane(ones, p[1], 2),
        mixed := cr.shuffle(marked, cr.splat(cr.I8X16, cr.iconst(cr.I8, 4)), array u8 [
            2, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]),
        lane := fn (of := cr.Value, n := u8) -> cr.Value (
            cr.uextend(cr.I32, cr.extractlane(of, n))
        ),
        left := cr.iadd(cr.imul_imm(lane(marked, 1), 1000), cr.imul_imm(lane(marked, 2), 100)),
        right := cr.iadd(cr.imul_imm(lane(mixed, 0), 10), lane(mixed, 1)),
        cr.return(array cr.Value [cr.iadd(left, right)])",
    gives: "i32",
    calls: &[("f(1, 2)", 1224)],
};

const ORDER: Program = Program {
    before: "",
    shape: "fn (a := i64, b := i64) -> i8",
    body: "slot := cr.create_sized_stack_slot(«explicit_slot», 16, 3),
        cr.stack_store(p[0], slot, 0),
        cr.stack_store(p[1], slot, 8),
        x := cr.stack_addr(cr.I64, slot, 0),
        y := cr.stack_addr(cr.I64, slot, 8),
        order := cr.call_memcmp(x, y, cr.iconst(cr.I64, 1)),
        cr.return(array cr.Value [cr.icmp_imm(«slt», order, 0)])",
    gives: "i8",
    calls: &[("f(1, 2)", 1), ("f(2, 1)", 0), ("f(1, 1)", 0)],
};

const WITHOUT_SIGN: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "high := cr.ushr_imm(p[0], 28),
        cr.return(array cr.Value [cr.iadd(high, cr.udiv_imm(p[0], 1000000000))])",
    gives: "i32",
    calls: &[("f(-1)", 19)],
};

const WITH_A_NUMBER: Program = Program {
    before: "",
    shape: "fn (a := i32) -> i32",
    body: "rest := cr.urem_imm(p[0], 3),
        bits := cr.isub(cr.bor_imm(p[0], 3), cr.bxor_imm(p[0], 3)),
        moved := cr.iadd(cr.ishl_imm(p[0], 3), cr.sshr_imm(p[0], 3)),
        cr.return(array cr.Value [cr.iadd(rest, cr.iadd(bits, moved))])",
    gives: "i32",
    calls: &[("f(-7)", -56)],
};

const PINNED: Program = Program {
    before: "",
    shape: "fn (a := i64) -> i64",
    body: "cr.set_pinned_reg(p[0]),
        cr.return(array cr.Value [cr.get_pinned_reg(cr.I64)])",
    gives: "i64",
    calls: &[("f(9)", 9)],
};

/// ›Integer `/` and `%` are total and saturate …‹ [[R159]], its check above the instruction.
const SAFE_DIVISION: Program = Program {
    before: "i32_div := fn (a := cr.Value, b := cr.Value) -> cr.Value (
            check := cr.create_block(),
            divide := cr.create_block(),
            done := cr.create_block(),
            quotient := cr.append_block_param(done, cr.I32),
            high := cr.iconst(cr.I32, 2147483647),
            low := cr.iconst(cr.I32, -2147483648),
            far := cr.select(cr.icmp_imm(«slt», a, 0), low, high),
            zero := cr.icmp_imm(«eq», b, 0),
            cr.brif(zero, done, array cr.Value [far], check, array cr.Value []),
            cr.seal_block(check),
            cr.switch_to_block(check),
            over := cr.band(cr.icmp(«eq», a, low), cr.icmp_imm(«eq», b, -1)),
            cr.brif(over, done, array cr.Value [high], divide, array cr.Value []),
            cr.seal_block(divide),
            cr.switch_to_block(divide),
            cr.jump(done, array cr.Value [cr.sdiv(a, b)]),
            cr.seal_block(done),
            cr.switch_to_block(done),
            quotient
        ),",
    shape: "fn (a := i32, b := i32) -> i32",
    body: "cr.return(array cr.Value [i32_div(p[0], p[1])])",
    gives: "i32",
    calls: &[
        ("f(7, 2)", 3),
        ("f(-7, 2)", -3),
        ("f(7, 0)", i32::MAX as i64),
        ("f(0, 0)", i32::MAX as i64),
        ("f(-7, 0)", i32::MIN as i64),
        ("f(-2147483648, -1)", i32::MAX as i64),
    ],
};

const PROGRAMS: &[(&str, Program)] = &[
    ("a loop, a variable that changes in it, and a call", LOOP_AND_CALL),
    ("blocks", BLOCKS),
    ("variables", VARIABLES),
    ("a function finished by the program", FINISHED),
    ("memory", MEMORY),
    ("constants", CONSTANTS),
    ("a jump table", JUMP_TABLE),
    ("a call that may throw", TRY_CALL),
    ("global values and constant data", GLOBALS),
    ("data that changes", COUNTER),
    ("a call of the C library", LIBRARY_CALL),
    ("a constant given by its bytes", BYTES),
    ("two functions that call each other", EACH_OTHER),
    ("a tail call", TAIL_CALL),
    ("128 bits and two results", WIDE),
    ("a function built while another is open", NESTED),
    ("records", RECORDS),
    ("a record's unused byte", UNUSED_BYTE),
    ("a call of a Logos function with small numbers", PACKED),
    ("a call of a Logos function with records", PACKED_RECORDS),
    ("functions that wait for one another", WAITING),
    ("a function that waits for data", DATA_LATER),
    ("atomic instructions", ATOMICS),
    ("the lanes of a vector", LANES),
    ("the order of two places in memory", ORDER),
    ("a negative number read without its sign", WITHOUT_SIGN),
    ("instructions with a written number", WITH_A_NUMBER),
    ("the pinned register", PINNED),
    ("a division that never traps", SAFE_DIVISION),
];

/// What `program` gives wrongly behind `before`, its building function and the one that calls `f`
/// interpreted and compiled.
fn wrong(fixture: &mut Fixture, name: &str, before: &str, program: &Program) -> Vec<String> {
    let Program { shape, body, gives, calls, .. } = program;
    let build = building(body);
    let mut wrong = Vec::new();
    for &(call, right) in *calls {
        for (compiled_build, compiled_call) in [
            ("", ""),
            ("", "g.compile(),"),
            ("build.compile(),", ""),
            ("build.compile(),", "g.compile(),"),
        ] {
            let src = format!(
                "{before}\nbuild := {build},\n{compiled_build}\nf := cr.function({shape}, build),\n\
                 g := fn () -> {gives} ( {call} ),\n{compiled_call}\ng()"
            );
            let given = fixture.number(&src);
            if given != Ok(right) {
                wrong.push(format!(
                    "{name}, {compiled_build}{compiled_call} {call}: {given:?}, not {right}"
                ));
            }
        }
    }
    wrong
}

#[test]
fn a_built_function_runs_as_written() {
    let mut fixture = Fixture::new();
    let wrong: Vec<String> = PROGRAMS
        .iter()
        .flat_map(|(name, program)| wrong(&mut fixture, name, program.before, program))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_built_function_calls_a_compiled_logos_function() {
    let mut fixture = Fixture::new();
    let wrong: Vec<String> =
        [("twice", LOOP_AND_CALL), ("twice", TRY_CALL), ("low", PACKED), ("turn", PACKED_RECORDS)]
            .iter()
            .flat_map(|(callee, program)| {
                let before = format!("{}\n{callee}.compile(),", program.before);
                wrong(&mut fixture, callee, &before, program)
            })
            .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const DYNAMIC: &str = "lanes := cr.create_global_value(cr.DynScaleTargetConst(cr.I8X16)),
    ty := cr.make_dynamic_ty(cr.I8X16, lanes),
    slot := cr.create_dynamic_stack_slot(«explicit_dynamic_slot», ty),
    at := cr.dynamic_stack_addr(cr.I64, slot),
    cr.return(array cr.Value [cr.ireduce(cr.I32, at)])";

/// A built function of a Logos signature has the machine's own convention.
const LAST_CALL: &str = "same := fn (a := i32) -> i32 ( a ),
    cr.return_call(cr.declare_func_in_func(same), p)";

const INNER: &str = "cr.function(fn () -> i8, fn () -> void (
        b := cr.create_block(),
        cr.append_block_params_for_function_params(b),
        cr.switch_to_block(b),
        cr.return(array cr.Value [cr.iconst(cr.I32, 1)])
    )).free(),
    cr.return(array cr.Value [p[0]])";

const INNER_STOPS: &str = "cr.function(fn () -> i8, fn () -> void ( abort «stop» )).free(),
    cr.return(array cr.Value [p[0]])";

/// What a building function does, and the words that end the program there.
const REFUSED: &[(&str, &str)] = &[
    (
        "cr.return(array cr.Value [cr.iconst(cr.I8, 1)])",
        "result 0 has type i8, must match function signature of i32",
    ),
    (
        "cr.return(array cr.Value [cr.use_var(cr.Variable(9))])",
        "variable var9 is used but its type has not been declared",
    ),
    ("cr.use_var(cr.Variable(9)).free(), abort «went on»", "variable var9 is used"),
    ("cr.try_use_var(cr.Variable(9)).free()", "variable 9 was used before it was defined"),
    (
        "cr.emit_small_memory_compare(«slt», p[1], p[1], 8, 8, 8, «»).free()",
        "Signed comparison slt",
    ),
    (LAST_CALL, "does not support tail calls"),
    (INNER, "result 0 has type i32, must match function signature of i8"),
    (DYNAMIC, "Unsupported feature"),
    ("cr.define_data(cr.declare_data(false), array u8 [1], 3)", "align.is_power_of_two()"),
];

/// The same with words that are not Cranelift's, and so do not stand as its own.
const REFUSED_HERE: &[(&str, &str)] = &[
    ("cr.return(array cr.Value [cr.icmp(«less», p[0], p[0])])", "`less` is no IntCC"),
    ("cr.load(cr.I32, «fast», p[1], 0).free()", "`fast` is no flag of a memory access"),
    ("cr.f128const(array u8 [1, 2]).free()", "the constant has 16 bytes, not 2"),
    (
        "cr.emit_small_memory_compare(«eq», p[1], p[1], 8, 0, 8, «»).free()",
        "an alignment is never 0",
    ),
    (
        "cr.return(p), cr.seal_all_blocks(), cr.finalize(), cr.create_block().free()",
        "no function is open",
    ),
    ("abort «stop»", "stop"),
    (INNER_STOPS, "stop"),
];

/// The same on an `i64`: what computes a wrong value where cranelift-frontend is built without
/// its debug assertions.
const MISUSED: &[(&str, &str)] = &[
    (
        "v := cr.declare_var(cr.I64),
        cr.def_var(v, cr.iconst(cr.I64, 10)),
        next := cr.create_block(),
        cr.jump(next, array cr.Value [p[0]]),
        cr.switch_to_block(next),
        ten := cr.use_var(v),
        q := cr.append_block_param(next, cr.I64),
        cr.return(array cr.Value [cr.isub(q, ten)])",
        "You can't add block parameters after adding any instruction",
    ),
    (
        "v := cr.declare_var(cr.I64),
        cr.def_var(v, cr.iconst(cr.I64, 10)),
        next := cr.create_block(),
        cr.jump(next, array cr.Value [p[0]]),
        cr.switch_to_block(next),
        ten := cr.use_var(v),
        cr.append_block_params_for_function_returns(next),
        q := cr.block_params(next),
        cr.return(array cr.Value [cr.isub(q[1], ten)])",
        "You can't add block parameters after adding any instruction",
    ),
    (
        "v := cr.declare_var(cr.I64),
        cr.def_var(v, cr.iconst(cr.I64, 10)),
        next := cr.create_block(),
        cr.jump(next, p),
        cr.switch_to_block(next),
        ten := cr.use_var(v),
        cr.append_block_params_for_function_params(next),
        cr.return(array cr.Value [ten])",
        "block parameters for function parameters should only be added to the entry block",
    ),
    (
        "v := cr.declare_var(cr.I64),
        cr.def_var(v, cr.iconst(cr.I64, 1)),
        other := cr.create_block(),
        join := cr.create_block(),
        cr.brif(p[0], join, array cr.Value [], other, array cr.Value []),
        cr.seal_block(join),
        cr.switch_to_block(other),
        cr.def_var(v, cr.iconst(cr.I64, 2)),
        cr.jump(join, array cr.Value []),
        cr.switch_to_block(join),
        cr.return(array cr.Value [cr.use_var(v)])",
        "assertion failed: !self.is_sealed(block)",
    ),
    (
        "v := cr.declare_var(cr.I64),
        cr.def_var(v, cr.iconst(cr.I64, 1)),
        other := cr.create_block(),
        away := cr.create_block(),
        join := cr.create_block(),
        cr.brif(p[0], join, array cr.Value [], other, array cr.Value []),
        cr.switch_to_block(other),
        cr.def_var(v, cr.iconst(cr.I64, 2)),
        cr.jump(away, array cr.Value []),
        cr.switch_to_block(away),
        cr.return(array cr.Value [cr.iconst(cr.I64, 9)]),
        cr.switch_to_block(join),
        cr.return(array cr.Value [cr.use_var(v)]),
        cr.seal_all_blocks(),
        cr.change_jump_destination(cr.last_inst(other), away, join)",
        "assertion failed: !self.is_sealed(block)",
    ),
];

#[test]
fn a_refusal_ends_the_program_and_the_next_builds() {
    let mut fixture = Fixture::new();
    for (of, rows, cranelifts) in
        [("i32", REFUSED, true), ("i64", MISUSED, true), ("i32", REFUSED_HERE, false)]
    {
        for &(body, words) in rows {
            for compiled in ["", "build.compile(),"] {
                let build = building(body);
                let src = format!(
                    "build := {build},\n{compiled}\ncr.function(fn (a := {of}) -> {of}, build)"
                );
                let why = fixture.function(&src).expect_err(&src);
                assert!(why.contains(words), "{src}\ngives: {why}");
                assert_eq!(why.contains("Cranelift: "), cranelifts, "{src}\ngives: {why}");
                let why = fixture.number("cr.create_block().n").expect_err("no function is open");
                assert!(why.contains("no function is open"), "after {src}: {why}");
                let whole = building("cr.return(array cr.Value [cr.iadd_imm(p[0], 1)])");
                let src = format!("f := cr.function(fn (a := i32) -> i32, {whole}), f(41)");
                assert_eq!(fixture.number(&src), Ok(42), "after {body}");
            }
        }
    }
    let defined = building("cr.return(array cr.Value [p[0]])");
    let twice = format!(
        "f := cr.declare_function(fn (a := i32) -> i32),\nbuild := {defined},\n\
         cr.define_function(f, build),\ncr.define_function(f, build),\nf(1)"
    );
    for (src, words) in [
        ("cr.foo", "Cranelift has no `foo`"),
        ("f := cr.declare_function(fn () -> i32), f()", "declared and not defined"),
        (twice.as_str(), "Duplicate definition"),
    ] {
        let why = fixture.number(src).expect_err(src);
        assert!(why.contains(words), "{src}: {why}");
        assert_eq!(why.contains("Cranelift: "), words == "Duplicate definition", "{src}: {why}");
    }
}

#[test]
fn every_call_is_in_a_program_here_and_every_name_reads() {
    let mut texts = vec![building(""), DYNAMIC.to_string(), "cr.function(".to_string()];
    texts.extend(PROGRAMS.iter().flat_map(|(_, p)| [p.before, p.body].map(String::from)));
    let rows = || build::ROWS.iter().chain(build::LOGOS).map(|row| row.name);
    let missing: Vec<&str> =
        rows().filter(|n| !texts.iter().any(|text| text.contains(&format!("cr.{n}(")))).collect();
    assert!(missing.is_empty(), "no program here calls {missing:?}");

    let mut fixture = Fixture::new();
    let types = kinds::every_type().map(kinds::constant);
    let names = Opcode::all().iter().map(Opcode::to_string).chain(rows().map(String::from));
    for name in names.chain(types) {
        let read = fixture.run(&format!("cr.{name}"));
        assert!(read.is_ok(), "cr.{name}: {}", read.unwrap_err());
    }
}

#[test]
fn a_programs_own_name_hides_the_backends() {
    let mut fixture = Fixture::new();
    for src in [
        "cr := 5, cr",
        "cr := mut i32 4, cr = cr + 1, cr",
        "cr := fn (a := i32 ?) -> i32 ( a + 1 ), cr(4)",
        "f := fn () -> i32 ( cr := i32 5, cr ), f()",
        "f := fn (cr := i32 ?) -> i32 ( cr ), f(5)",
        "f := fn (cr := i32 ?) -> i32 ( cr + 1 ), f.compile(), f(4)",
        "p := type ( cr := pub i32 ? ), q := p(5), q.cr",
        "p := type ( iadd := pub i32 ? ), cr := p(5), cr.iadd",
        "cr2 := 5, cr2",
        "acr := 5, acr",
    ] {
        assert_eq!(fixture.number(src), Ok(5), "{src}");
    }
}
