//! Regression tests for exact numeric constant evaluation and the structural
//! rewrites that depend on its safety.
//!
//! These tests drive the transform crate directly instead of comparing against
//! the sandbox runtime, so they remain valid while the runtime's own numeric
//! layer is repaired independently.

use baka_codegen::CodegenConfig;
use baka_ir::{lower_chunk, Expr, Literal, Module, StmtKind};
use baka_parser::parse;
use baka_transform::const_eval::eval_with;
use baka_transform::library::LibraryKnowledge;
use baka_transform::{simplify, tables, TransformConfig};

fn lower(src: &str) -> Module {
    let chunk = parse(src).expect("parse");
    lower_chunk(&chunk).expect("lower")
}

fn code(module: &Module) -> String {
    baka_codegen::generate(module, &CodegenConfig::default()).code
}

fn main_return_values(src: &str) -> Vec<Expr> {
    let module = lower(src);
    let function = &module.functions[module.main as usize];
    match &function.body.stmts.last().expect("main chunk statement").kind {
        StmtKind::Return { values } => values.clone(),
        other => panic!("expected a return statement, found {other:?}"),
    }
}

fn eval_source(src: &str, libs: &LibraryKnowledge) -> Option<Literal> {
    let values = main_return_values(src);
    assert_eq!(values.len(), 1, "expected one returned value in {src}");
    eval_with(&values[0], libs)
}

fn eval_closed(src: &str) -> Option<Literal> {
    eval_source(src, &LibraryKnowledge::default())
}

fn eval_pristine(src: &str) -> Option<Literal> {
    eval_source(src, &LibraryKnowledge::pristine_only())
}

#[test]
fn mixed_int_float_comparisons_above_two_pow_53_are_exact() {
    // Both operands round to the same f64, but the integer is one larger.
    assert_eq!(
        eval_closed("return 9007199254740993 > 9007199254740992.0"),
        Some(Literal::Bool(true))
    );
    assert_eq!(
        eval_closed("return 9007199254740993 == 9007199254740992.0"),
        Some(Literal::Bool(false))
    );
    // A float that really is 2^53 still equals the integer 2^53.
    assert_eq!(
        eval_closed("return 9007199254740992 == 9007199254740992.0"),
        Some(Literal::Bool(true))
    );
    // i64::MAX has no f64 representation; 2^63 is strictly larger.
    assert_eq!(
        eval_closed("return 9223372036854775807 < 9223372036854775808.0"),
        Some(Literal::Bool(true))
    );
}

#[test]
fn float_modulo_by_infinity_is_corrected_to_lua_semantics() {
    let by_division = eval_closed("return 5 % (1 / 0)").expect("constant modulo");
    assert!(
        matches!(by_division, Literal::Num(v) if v == 5.0),
        "{by_division:?}"
    );

    let by_huge = eval_pristine("return 5 % math.huge").expect("constant modulo");
    assert!(matches!(by_huge, Literal::Num(v) if v == 5.0), "{by_huge:?}");

    // A negative dividend has to pick up the divisor's sign, exactly like
    // Lua's fmod correction does; plain Rust % would leave -5 here.
    let negative = eval_pristine("return -5 % math.huge").expect("constant modulo");
    assert!(
        matches!(negative, Literal::Num(v) if v.is_infinite() && v > 0.0),
        "{negative:?}"
    );
}

#[test]
fn modulo_by_math_huge_requires_pristine_libraries() {
    // The default knowledge does not prove that math is untouched.
    assert_eq!(eval_closed("return 5 % math.huge"), None);
}

#[test]
fn math_floor_of_two_pow_63_stays_a_float() {
    let out_of_range = eval_pristine("return math.floor(2^63)").expect("constant floor");
    assert!(
        matches!(out_of_range, Literal::Num(v) if v == 9_223_372_036_854_775_808.0),
        "{out_of_range:?}"
    );

    let in_range = eval_pristine("return math.floor(2^62)").expect("constant floor");
    assert_eq!(in_range, Literal::Int(4_611_686_018_427_387_904));
}

#[test]
fn two_pow_63_is_distinct_from_the_max_integer_table_key() {
    // A max-integer key normalizes and folds.
    let mut max_int = lower(
        r#"local t = {[9223372036854775807] = "int"} return t[9223372036854775807]"#,
    );
    tables::run(&mut max_int);
    let folded = code(&max_int);
    assert!(
        folded.contains(r#"return "int""#),
        "the max integer key was not folded: {folded}"
    );

    // 2^63 is not an integer key. If it collapsed onto i64::MAX, reading the
    // max-integer cell would incorrectly yield the float-keyed value.
    let mut out_of_range = lower(
        r#"local t = {[9223372036854775808.0] = "float"} return t[9223372036854775807]"#,
    );
    tables::run(&mut out_of_range);
    let kept = code(&out_of_range);
    assert!(
        !kept.contains(r#"return "float""#),
        "2^63 collapsed onto the max integer key: {kept}"
    );
    assert!(kept.contains("t["), "the indexed read was dropped: {kept}");
}

#[test]
fn folds_literal_keys_of_a_partially_literal_table() {
    let mut module = lower(
        r#"local t = {[1] = "a", [2] = compute(), [3] = "c"} return t[1] .. t[3]"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("t[1]") && !folded.contains("t[3]"),
        "the literal keys around an unknown value were not folded: {folded}"
    );
    assert!(
        folded.contains("compute()"),
        "the non-literal constructor value was dropped: {folded}"
    );
}

#[test]
fn keeps_a_non_literal_table_value_unknown() {
    let mut module = lower(r#"local t = {[1] = "a", [2] = compute()} return t[1], t[2]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains(r#""a""#),
        "the preceding literal key was not folded: {folded}"
    );
    assert!(
        folded.contains("t[2]"),
        "the unknown value was replaced by nil: {folded}"
    );
}

#[test]
fn folds_reads_through_a_literal_table_alias() {
    let mut module = lower(
        r#"local t = {[1] = "a", [2] = "b"} local u = t return u[1] .. u[2]"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("u[1]") && !folded.contains("u[2]"),
        "reads through an alias were not folded: {folded}"
    );
}

#[test]
fn folds_reads_through_a_chain_of_table_aliases() {
    let mut module = lower(
        r#"local a = {name = "x"} local b = a local c = b return c.name"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains(r#"return "x""#),
        "reads through an alias chain were not folded: {folded}"
    );
}

#[test]
fn refuses_alias_reads_after_the_root_escapes() {
    let mut module = lower(
        r#"local t = {[1] = "a"} local u = t local x = u[1] return x, consume(t)"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("u[1]"),
        "an alias read was folded although the root escaped: {folded}"
    );
}

#[test]
fn refuses_alias_reads_after_the_alias_escapes() {
    let mut module = lower(
        r#"local t = {[1] = "a"} local u = t local x = u[1] return x, consume(u)"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("u[1]"),
        "an alias read was folded although the alias escaped: {folded}"
    );
}

#[test]
fn refuses_alias_reads_after_a_write_through_the_alias() {
    let mut module = lower(
        r#"local t = {[1] = "a"} local u = t u[1] = "b" return u[1]"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains(r#"u[1] = "b""#),
        "the store through the alias was dropped: {folded}"
    );
    assert!(
        !folded.contains(r#"return "a""#),
        "a stale literal survived a store through the alias: {folded}"
    );
}

#[test]
fn folds_nested_literal_table_reads() {
    let mut module =
        lower(r#"local vm = { code = { 10, 20, 30 } } return vm.code[1] + vm.code[3]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("vm.code["),
        "a nested literal read survived: {folded}"
    );
    assert!(folded.contains("10") && folded.contains("30"), "{folded}");
}

#[test]
fn folds_the_length_of_a_nested_literal_table() {
    let mut module = lower(r#"local vm = { code = { 1, 2, 3 } } return #vm.code"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 3"),
        "the nested length was not folded: {folded}"
    );
}

#[test]
fn folds_the_length_of_a_literal_table() {
    let mut module = lower("local t = { 1, 2, 3, 4 } return #t");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 4"),
        "the length was not folded: {folded}"
    );
}

#[test]
fn refuses_the_length_of_a_table_with_a_hole() {
    let mut module = lower("local t = { 1, nil, 3 } return #t");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("#t"),
        "a holey table has no portable border: {folded}"
    );
}

#[test]
fn refuses_the_length_of_an_array_with_a_huge_hole() {
    let mut module = lower("local t = { [1000000000] = true } return #t");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("#t"),
        "a huge sparse index has no dense border: {folded}"
    );
}

#[test]
fn folds_sibling_keys_around_a_nested_table() {
    let mut module = lower(r#"local t = { a = { 1 }, b = "x" } return t.b"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains(r#"return "x""#),
        "the literal sibling was not folded: {folded}"
    );
}

#[test]
fn refuses_nested_reads_after_a_deep_write() {
    let mut module = lower(r#"local t = { a = { 1 } } t.a[1] = 5 return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a[1]"),
        "a nested read survived its own write: {folded}"
    );
    assert!(
        !folded.contains("return 1"),
        "a stale nested read was folded: {folded}"
    );
}

#[test]
fn refuses_nested_reads_after_a_dynamic_write() {
    let mut module = lower(r#"local t = { a = { 1 } } local k = 2 t.a[k] = 5 return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("return 1"),
        "a read survived a write through a dynamic chain: {folded}"
    );
}

#[test]
fn refuses_nested_reads_after_the_nested_table_escapes() {
    let mut module = lower(r#"local t = { a = { 1 } } local x = t.a consume(x) return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a[1]"),
        "the nested table was handed out, so the read must stay: {folded}"
    );
}

#[test]
fn refuses_nested_reads_when_a_dynamic_read_can_hand_out_the_table() {
    let mut module =
        lower(r#"local t = { a = { 1 }, b = "y" } local k = "a" local x = t[k] return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a[1]"),
        "a dynamic read handed out a nested table: {folded}"
    );
}

#[test]
fn folds_siblings_of_a_dynamic_read_of_a_flat_table() {
    let mut module = lower(r#"local t = { a = "x", b = "y" } local k = "a" return t[k], t.b"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains(r#""y""#),
        "a flat sibling was not folded: {folded}"
    );
    assert!(
        folded.contains("t[k]"),
        "the dynamic read must stay: {folded}"
    );
}

#[test]
fn refuses_a_nested_constructor_with_a_dynamic_key() {
    let mut module = lower(r#"local t = { a = { [k] = 1, [1] = 2 } } return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a[1]"),
        "a dynamic nested key could collide with the read: {folded}"
    );
}

#[test]
fn refuses_the_length_of_an_unknown_array_cell() {
    let mut module = lower("local t = { 1, make(), 3 } return #t");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("#t"),
        "a call result could be nil, so the border is not proven: {folded}"
    );
}

#[test]
fn folds_nested_reads_after_a_sibling_write() {
    let mut module = lower(r#"local t = { a = { 1 }, b = "x" } t.b = "y" return t.a[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 1"),
        "a sibling write blocked an untouched nested read: {folded}"
    );
}

#[test]
fn folds_a_root_length_after_a_string_key_write() {
    let mut module = lower(r#"local t = { 1, 2, 3 } t.name = "x" return #t"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 3"),
        "a string key cannot change the array border: {folded}"
    );
}

#[test]
fn refuses_a_root_length_after_an_integer_key_write() {
    let mut module = lower("local t = { 1, 2, 3 } t[1] = 0 return #t");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("#t"),
        "an integer write may change the border, so the length must stay: {folded}"
    );
}

#[test]
fn refuses_a_constructor_key_that_collides_with_a_list_field() {
    // `{ 10, [1] = 20 }` is 10 in PUC Lua (the list batch is flushed after
    // the keyed field) and 20 in Luau (source order), so neither value is
    // provable from the source alone.
    for src in [
        "local t = { 10, [1] = 20 } return t[1]",
        "local t = { [1] = 20, 10 } return t[1]",
        "local t = { nil, [1] = 5 } return t[1]",
    ] {
        let mut module = lower(src);
        tables::run(&mut module);
        let folded = code(&module);
        assert!(
            folded.contains("t[1]"),
            "a dialect-dependent constructor field was folded: {folded}"
        );
    }
}

#[test]
fn folds_a_keyed_field_beyond_the_list_part() {
    // Key 2 is outside the single positional key, so both dialects store 20
    // there and the read folds.
    let mut module = lower("local t = { 10, [2] = 20 } return t[2]");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 20"),
        "a non-colliding keyed field did not fold: {folded}"
    );
}

#[test]
fn refuses_to_merge_a_store_that_collides_with_a_list_field() {
    // Appending `[1] = 9` after the list fields would let PUC Lua's flush
    // overwrite it, while the original statement runs after the constructor.
    let mut module = lower("local t = { 1, 2 } t[1] = 9 return t[1]");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t[1] = 9"),
        "the colliding store was moved into the constructor: {folded}"
    );
    assert!(
        folded.contains("return t[1]"),
        "the read was folded across the surviving store: {folded}"
    );
}

#[test]
fn refuses_to_merge_a_nil_store() {
    // The store clears the field, while a constructor field holding nil is
    // dropped, so merging would keep an earlier value.
    let mut module = lower("local t = { 1 } t[1] = nil return t[1]");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t[1] = nil"),
        "the nil store was moved into the constructor: {folded}"
    );
}

#[test]
fn keeps_folding_a_sibling_nested_table_after_a_dynamic_read() {
    let mut module =
        lower(r#"local t = { a = { 1 }, c = { 2 } } local k = 1 local x = t.a[k] return t.c[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("return 2"),
        "an untouched sibling nested table did not fold: {folded}"
    );
}

#[test]
fn materializes_a_construction_prefix() {
    let mut module =
        lower("local vm = {} vm.code = { 10, 20, 30 } return vm.code[1] + vm.code[3]");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("vm.code ="),
        "the construction store survived: {folded}"
    );
    assert!(
        !folded.contains("vm.code["),
        "the nested read did not fold: {folded}"
    );
    assert!(folded.contains("10") && folded.contains("30"), "{folded}");
}

#[test]
fn materializes_several_construction_stores_in_order() {
    let mut module = lower(r#"local t = {} t.a = 1 t.b = { 2 } return t.a + t.b[1]"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("t.a =") && !folded.contains("t.b ="),
        "a construction store survived: {folded}"
    );
    assert!(
        !folded.contains("t.a") && !folded.contains("t.b["),
        "a stored read did not fold: {folded}"
    );
}

#[test]
fn materializes_nested_construction_stores() {
    // A VM that fills a nested vector after declaring its state table is a
    // common shape. The stores are consecutive and literal-only, so they can
    // live inside the constructor and the immutable model folds every read.
    let mut module = lower(
        r#"local vm = {} vm.code = {} vm.code[1] = 10 vm.code[2] = 20 vm.state = { pc = 1 } vm.state.pc = 2 return vm.code[1] + vm.code[2] + vm.state.pc"#,
    );
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("vm.code") && !folded.contains("vm.state"),
        "a nested construction store did not fold: {folded}"
    );
    assert!(
        folded.contains("10") && folded.contains("20") && folded.contains("2"),
        "a folded read lost its value: {folded}"
    );
}

#[test]
fn materializes_a_deep_construction_path() {
    let mut module = lower(r#"local t = {} t.a = {} t.a.b = {} t.a.b.c = 7 return t.a.b.c"#);
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("t.a"),
        "a three-level construction store did not fold: {folded}"
    );
    assert!(folded.contains("return 7"), "{folded}");
}

#[test]
fn refuses_a_nested_store_through_a_missing_table() {
    // The original indexes nil here. Inventing the table inside the
    // constructor would turn a runtime error into a value, so the store stays.
    let mut module = lower("local t = {} t.a.b = 1 return t.a.b");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a.b = 1"),
        "a store through a missing table was merged: {folded}"
    );
}

#[test]
fn stops_nested_materialization_at_a_colliding_key() {
    // Appending [1] would collide with the positional field in a
    // dialect-dependent order. The first store still merges; the colliding
    // one stays where it is.
    let mut module = lower("local t = {} t.a = { 1 } t.a[1] = 9 return t.a[1]");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a[1] = 9"),
        "a colliding nested store was merged: {folded}"
    );
}

#[test]
fn stops_nested_materialization_at_a_non_table_cell() {
    let mut module = lower("local t = {} t.a = 1 t.a.b = 2 return t.a.b");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a.b = 2"),
        "a store below a literal cell was merged: {folded}"
    );
}

#[test]
fn stops_materializing_at_an_intervening_statement() {
    let mut module = lower("local t = {} local n = 1 t.a = 1 return t.a");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a = 1"),
        "the store was moved past an intervening statement: {folded}"
    );
    assert!(
        folded.contains("return t.a"),
        "a read was folded across a store that stayed: {folded}"
    );
}

#[test]
fn refuses_to_move_a_store_with_a_call_value() {
    let mut module = lower("local t = {} t.a = make() return t.a");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t.a = make()"),
        "the store with a call value was moved: {folded}"
    );
}

#[test]
fn stops_materializing_at_a_computed_key() {
    let mut module = lower("local t = {} t[K] = 1 t.a = 2 return t.a");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        folded.contains("t[K] = 1") && folded.contains("t.a = 2"),
        "a store after a computed key was moved: {folded}"
    );
}

#[test]
fn materializes_a_construction_prefix_inside_a_loop() {
    let mut module = lower("for i = 1, 1 do local t = {} t.a = 1 local x = t.a end return 1");
    tables::run(&mut module);
    let folded = code(&module);
    assert!(
        !folded.contains("t.a"),
        "a loop-local table built by a store did not fold: {folded}"
    );
}

#[test]
fn repeat_with_break_is_not_collapsed_to_a_plain_block() {
    let mut module = lower("repeat break until true return 1");
    simplify::run(&mut module);
    let output = code(&module);
    assert!(output.contains("repeat"), "{output}");
    assert!(
        baka_parser::parse(&output).is_ok(),
        "collapsing the repeat produced invalid Lua: {output}"
    );
}

#[test]
fn empty_if_with_an_impure_condition_keeps_the_condition() {
    let src = "local n = 0 local function bump() n = n + 1 end if bump() then end return n";
    let mut module = lower(src);
    simplify::run(&mut module);
    let output = code(&module);
    assert!(
        output.contains("bump()"),
        "the call condition was dropped with the empty branch: {output}"
    );
}

#[test]
fn empty_if_with_a_pure_condition_is_removed() {
    let mut module = lower("local x = 1 if x then end return x");
    simplify::run(&mut module);
    let output = code(&module);
    assert!(!output.contains("if"), "the empty if survived: {output}");
}

#[test]
fn a_stateful_loaded_chunk_is_not_folded_per_call() {
    // `_ENV = ...` rebinds the loaded chunk's persistent upvalue: the first
    // call returns 1 and the second 2. Folding compiles the source afresh for
    // each call site, which would produce 1 twice, so this shape is refused.
    let mut module = lower(
        "local f = load(\"_ENV = { x = (_ENV.x or 0) + 1 }; return _ENV.x\") return f() + f() * 10",
    );
    let report = baka_transform::transform(&mut module, &TransformConfig::default());
    assert_eq!(report.evaluated_calls, 0, "{report:?}");
    assert_eq!(report.evaluated_programs, 0, "{report:?}");
    let output = code(&module);
    assert!(output.contains("load("), "{output}");
    assert!(output.contains("f()"), "{output}");
}

#[test]
fn a_pure_loaded_chunk_still_folds() {
    let mut module = lower("local f = load(\"return 2 + 3\") return f()");
    let report = baka_transform::transform(&mut module, &TransformConfig::default());
    assert!(report.evaluated_calls > 0 || report.evaluated_programs > 0, "{report:?}");
    let output = code(&module);
    assert!(output.contains('5'), "{output}");
    assert!(!output.contains("load("), "{output}");
}

#[test]
fn the_whole_program_probe_honours_the_step_budget() {
    // The loop is longer than the 512-iteration unrolling budget, so only the
    // whole-program probe can fold it. A budget below the run keeps the loop;
    // raising the budget folds the same chunk.
    let src = "local total = 0\nlocal i = 0\nwhile i < 600 do\n  i = i + 1\n  total = total + i\nend\nreturn total";
    let mut module = lower(src);
    let mut config = TransformConfig::default();
    config.whole_program_steps = 100;
    let report = baka_transform::transform(&mut module, &config);
    assert_eq!(
        report.evaluated_programs, 0,
        "a budget under the run still folded the program: {report:?}"
    );
    assert!(
        code(&module).contains("while"),
        "the loop disappeared below its step budget: {}",
        code(&module)
    );

    let mut module = lower(src);
    config.whole_program_steps = 2_000_000;
    let report = baka_transform::transform(&mut module, &config);
    assert_eq!(
        report.evaluated_programs, 1,
        "the raised budget did not fold the program: {report:?}"
    );
    assert!(code(&module).contains("180300"), "{}", code(&module));
}

#[test]
fn implicit_env_rebinding_is_not_whole_program_folded() {
    // `_ENV = _ENV` keeps the real global table, so `x = 1` below writes a
    // global. Replaying the return value alone would erase that write.
    let mut module = lower("_ENV = _ENV\nx = 1\nreturn x");
    let report = baka_transform::transform(&mut module, &TransformConfig::default());
    assert_eq!(report.evaluated_programs, 0, "{report:?}");
    assert!(code(&module).contains('x'), "{:?}", code(&module));
}

#[test]
fn an_implicit_env_computation_is_not_whole_program_folded() {
    // The assignment itself is local, but the cell starts as the real global
    // table and may be read before the assignment. Only a dataflow proof could
    // separate that case, so whole-program evaluation declines.
    let mut module = lower("_ENV = { x = 6, y = 7 }\nreturn x * y");
    let report = baka_transform::transform(&mut module, &TransformConfig::default());
    assert_eq!(report.evaluated_programs, 0, "{report:?}");
}

#[test]
fn table_folding_does_not_assume_the_env_constructor_runs_first() {
    // `print(x)` executes before `_ENV = { x = 1 }`, so it sees the implicit
    // global environment (and prints nil). The synthetic cell's constructor
    // must not be treated as the cell's value from the start of the chunk.
    let mut module = lower("print(x)\n_ENV = { x = 1 }\nreturn x");
    baka_transform::transform(&mut module, &TransformConfig::default());
    let output = code(&module);
    assert!(!output.contains("(nil)(1)"), "{output}");
    assert!(output.contains("_ENV"), "{output}");
}

/// Evaluate the single returned expression with the aliases the module itself
/// provides. The library knowledge is analysed once, exactly as the passes do.
fn eval_analyzed(src: &str) -> Option<Literal> {
    let module = lower(src);
    let libs = LibraryKnowledge::analyze(&module);
    let function = &module.functions[module.main as usize];
    let values = match &function.body.stmts.last().expect("main chunk statement").kind {
        StmtKind::Return { values } => values,
        other => panic!("expected a return statement, found {other:?}"),
    };
    assert_eq!(values.len(), 1, "expected one returned value in {src}");
    eval_with(&values[0], &libs)
}

#[test]
fn folds_calls_through_a_global_environment_alias() {
    assert_eq!(
        eval_analyzed(r#"local D = _G return D.string.sub("xyz", 2, 3)"#),
        Some(Literal::Str(b"yz".to_vec()))
    );
}

#[test]
fn folds_members_reached_through_a_global_environment_alias_chain() {
    assert_eq!(
        eval_analyzed(r#"local D = _G local S = D.string local char = S.char return char(65)"#),
        Some(Literal::Str(b"A".to_vec()))
    );
}

#[test]
fn refuses_a_global_environment_alias_with_two_writes() {
    assert_eq!(
        eval_analyzed(r#"local D = _G D = {} return D.string.sub("xyz", 2, 3)"#),
        None
    );
}

#[test]
fn refuses_a_global_environment_alias_after_the_environment_is_replaced() {
    // Resolving the alias is a pure substitution; replacing `_G` makes the
    // pristine proof fail, so no library call is folded afterwards.
    assert_eq!(
        eval_analyzed(r#"_G = {} local D = _G return D.string.sub("xyz", 2, 3)"#),
        None
    );
}

#[test]
fn refuses_a_global_environment_alias_after_a_write_through_it() {
    // Resolving the alias must not hide a write to the library table it
    // reaches: `D.string = {}` replaces the real `string` table.
    assert_eq!(
        eval_analyzed(r#"local D = _G D.string = {} return D.string.sub("xyz", 2, 3)"#),
        None
    );
}


#[test]
fn tonumber_uses_the_reference_numeral_grammar() {
    // A hexadecimal float stays a float even when its value is integral.
    assert_eq!(
        eval_pristine(r#"return tonumber("0x1p4")"#),
        Some(Literal::Num(16.0))
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("0x10")"#),
        Some(Literal::Int(16))
    );
    // Rust's "nan"/"inf" spellings are not Lua numerals, and an overflowing
    // decimal exponent is infinity, which Lua does accept.
    assert_eq!(
        eval_pristine(r#"return tonumber("nan")"#),
        Some(Literal::Nil)
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("inf")"#),
        Some(Literal::Nil)
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("1e9999")"#),
        Some(Literal::Num(f64::INFINITY))
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("  42  ")"#),
        Some(Literal::Int(42))
    );
    // Whitespace after a sign is not a numeral; whitespace before it is.
    assert_eq!(
        eval_pristine(r#"return tonumber("+ 5")"#),
        Some(Literal::Nil)
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("- 5")"#),
        Some(Literal::Nil)
    );
    assert_eq!(
        eval_pristine(r#"return tonumber("  +5")"#),
        Some(Literal::Int(5))
    );
}

#[test]
fn fmod_keeps_the_reference_integer_form() {
    assert_eq!(eval_pristine("return math.fmod(6, 4)"), Some(Literal::Int(2)));
    assert_eq!(
        eval_pristine("return math.fmod(-6, 4)"),
        Some(Literal::Int(-2))
    );
    // The float overload is the one that fmods doubles.
    assert_eq!(
        eval_pristine("return math.fmod(6.0, 4)"),
        Some(Literal::Num(2.0))
    );
    // An integer zero divisor raises in the reference, so the call stays. A
    // negative-one divisor is special-cased so MIN cannot overflow.
    assert_eq!(eval_pristine("return math.fmod(1, 0)"), None);
    assert_eq!(
        eval_pristine("return math.fmod(-9223372036854775807 - 1, -1)"),
        Some(Literal::Int(0))
    );
    // A float zero divisor is NaN, which has no literal spelling.
    assert_eq!(eval_pristine("return math.fmod(1.0, 0.0)"), None);
}

#[test]
fn luau_fmod_always_uses_the_float_form() {
    // Luau has one number type, so even integral arguments take the float
    // path and a zero divisor is NaN instead of an error.
    let luau = LibraryKnowledge {
        luau: true,
        ..LibraryKnowledge::pristine_only()
    };
    assert_eq!(
        eval_source("return math.fmod(6, 4)", &luau),
        Some(Literal::Num(2.0))
    );
    assert_eq!(eval_source("return math.fmod(1, 0)", &luau), None);
}

#[test]
fn nan_producing_folds_are_refused() {
    // The printer has no NaN literal that survives a parse/print round trip,
    // so a fold that would produce one must keep the original expression.
    assert_eq!(eval_pristine("return math.sqrt(-1)"), None);
    assert_eq!(eval_pristine("return (-1) ^ 0.5"), None);
}

#[test]
fn folds_calls_through_a_getfenv_alias() {
    assert_eq!(
        eval_analyzed(r#"local G = getfenv() return G.string.sub("abcdef", 2, 3)"#),
        Some(Literal::Str(b"bc".to_vec()))
    );
}

#[test]
fn folds_members_reached_through_a_getfenv_alias_chain() {
    assert_eq!(
        eval_analyzed(r#"local G = getfenv() local S = G.string return S.char(65)"#),
        Some(Literal::Str(b"A".to_vec()))
    );
}

#[test]
fn refuses_a_getfenv_alias_after_the_environment_is_replaced() {
    // `setfenv` is refused even though the alias itself is resolved, because
    // the environment the call returns is no longer proven.
    assert_eq!(
        eval_analyzed(
            r#"local G = getfenv() setfenv(1, {}) return G.string.sub("xyz", 2, 3)"#
        ),
        None
    );
}

#[test]
fn refuses_a_getfenv_alias_with_a_level_argument() {
    // A level names a function the chunk does not own; only the zero-argument
    // form is proven to be the global environment.
    assert_eq!(
        eval_analyzed(r#"local G = getfenv(2) return G.string.sub("xyz", 2, 3)"#),
        None
    );
}

#[test]
fn refuses_a_getfenv_alias_with_two_writes() {
    assert_eq!(
        eval_analyzed(r#"local G = getfenv() G = {} return G.string.sub("xyz", 2, 3)"#),
        None
    );
}

#[test]
fn refuses_a_write_through_a_getfenv_alias() {
    assert_eq!(
        eval_analyzed(r#"local G = getfenv() G.string = {} return G.string.sub("xyz", 2, 3)"#),
        None
    );
}

#[test]
fn folds_a_getfenv_alias_through_an_aliased_function() {
    // The #88 shape: the environment function itself is named first, then
    // called. `path_with` follows the callee through the alias.
    assert_eq!(
        eval_analyzed(
            r#"local f = getfenv local G = f() return G.string.sub("abcdef", 2, 3)"#
        ),
        Some(Literal::Str(b"bc".to_vec()))
    );
}

#[test]
fn refuses_a_library_table_passed_to_an_unknown_callee() {
    // `replace` is not a library function, so it may mutate the table it is
    // given; a later `S.upper` fold would assume the stock library.
    assert_eq!(
        eval_analyzed(
            r#"local S = string
               local function replace(t) t.upper = function() return "X" end end
               replace(S)
               return S.upper("a")"#
        ),
        None
    );
    // The same escape through the environment table.
    assert_eq!(
        eval_analyzed(
            r#"local G = getfenv()
               local function replace(t) t.string = {} end
               replace(G)
               return G.string.sub("xyz", 2, 3)"#
        ),
        None
    );
}

#[test]
fn refuses_a_library_table_stored_in_a_constructor() {
    // A constructor hides the table behind another value, so a mutation
    // through `t[1]` would not be caught by the alias proof.
    assert_eq!(
        eval_analyzed(
            r#"local S = string
               local t = { S }
               local z = t
               return S.char(65)"#
        ),
        None
    );
}

#[test]
fn refuses_a_library_table_returned_by_a_helper() {
    // Returning the table hands it to the caller, which may replace a member.
    assert_eq!(
        eval_analyzed(
            r#"local S = string
               local function get() return S end
               local t = get()
               local z = t
               return S.char(65)"#
        ),
        None
    );
}

#[test]
fn refuses_an_aliased_setfenv() {
    // The call-side check only sees a plain `setfenv`; naming it first must
    // not hide the environment replacement.
    assert_eq!(
        eval_analyzed(r#"local sf = setfenv sf(1, {}) return string.sub("xyz", 2, 3)"#),
        None
    );
}
