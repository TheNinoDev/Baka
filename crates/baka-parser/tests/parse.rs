use baka_parser::{ast_stats, parse, Language};

#[test]
fn parses_lua_core() {
    let src = r#"
-- basic Lua 5.4
local x, y = 1, 2.5
local t = { a = 1, ["b"] = 2, 3, [4] = 5; }
function m.f(a, b, ...)
    local sum = a + b
    if sum > 10 and not (a == b) then
        return sum, "big", ...
    elseif sum < 0 then
        return -sum
    else
        for i = 1, 10, 2 do
            sum = sum + i
        end
    end
    for k, v in pairs(t), nil do
        x = x .. tostring(k) .. v
    end
    while x < 10 do x = x + 1 end
    repeat x = x - 1 until x <= 0
    t.a = t["b"]:sub(1, 2)
    return nil
end
::label:: goto label
return m
"#;
    let chunk = parse(src).expect("parse");
    let stats = ast_stats(&chunk);
    assert!(stats.functions >= 1);
    assert!(stats.tables >= 1);
    assert!(stats.loops >= 4);
    assert!(stats.branches >= 1);
}

#[test]
fn parses_luau() {
    let src = r#"
--!strict
type Callback<T> = (value: T) -> ()
export type Vec = { x: number, y: number }

local health: number = 100
local function damage(amount: number, crit: boolean?): number
    health -= amount
    if crit then health -= amount // 2 end
    for i = 1, 3 do
        if i == 2 then continue end
    end
    return health
end

local label = if health > 50 then "ok" else "low"
local v = Vector3.new(1, 2, 3) :: any
local s = `health = {health + 1} units`
local f = function<T>(x: T): T return x end
print(label, v, s, f(1))
"#;
    let chunk = parse(src).expect("parse luau");
    assert_eq!(chunk.language, Language::Luau);
    let stats = ast_stats(&chunk);
    assert!(stats.functions >= 2);
    assert!(stats.branches >= 2);
}

#[test]
fn parses_literals_and_operators() {
    let src = r#"
local a = 0xFF + 0b1010 + 1e3 + 1_000 + .5
local b = 1 // 2 % 3 ^ 4 & 5 | 6 ~ 7 << 2 >> 1
local c = [==[long
string]==] .. 'a\65\x42\u{43}\n'
local d = #c + -2 ^ 2
return a, b, c, d
"#;
    parse(src).expect("literals");
}

#[test]
fn reports_syntax_errors_with_location() {
    let err = parse("local x = \n").unwrap_err();
    assert!(err.line >= 1);
    assert!(!err.message.is_empty());
}

#[test]
fn deep_nesting_is_rejected_not_crashed() {
    let mut src = String::from("local x = ");
    for _ in 0..1000 {
        src.push('(');
    }
    src.push('1');
    for _ in 0..1000 {
        src.push(')');
    }
    assert!(parse(&src).is_err());
}

#[test]
fn one_line_label_is_not_a_type_assertion() {
    let chunk = parse("local x = 1 goto skip x = 2 ::skip:: return x").expect("parse");
    let _ = chunk;
}

#[test]
fn luau_type_assertion_still_parses() {
    let chunk = parse("local x = (1 :: number) :: any\nreturn x").expect("parse");
    let _ = chunk;
}

#[test]
fn a_type_assertion_is_a_valid_index_base() {
    // `(t.a :: any)[1] = 1` and `(t.a :: any).b = 1` are valid Luau: the
    // target is the index or field, and its base may be an assertion.
    parse("local t = {}; (t.a :: any)[1] = 9").expect("asserted index target");
    parse("local t = {}; (t.a :: any).b = 1").expect("asserted field target");
    parse("local t = {}; (t :: any).a = 1").expect("asserted base target");
}

#[test]
fn a_parenthesized_value_is_not_an_assignment_target() {
    // Both reference implementations reject these, so the parser must too.
    assert!(parse("local x = 1; (x) = 2").is_err(), "(x) = 2 parsed");
    assert!(parse("local t = {}; (t.a) = 2").is_err(), "(t.a) = 2 parsed");
    assert!(
        parse("local t = {}; t.a :: any = 2").is_err(),
        "t.a :: any = 2 parsed"
    );
}

#[test]
fn large_integer_literals_keep_their_exact_value() {
    use baka_parser::ast::{ExprKind, StmtKind};

    let integer_of = |src: &str| -> Option<i64> {
        let chunk = parse(src).expect("parse");
        let stmt = chunk.block.stmts.first()?;
        let StmtKind::Local { values, .. } = &stmt.kind else { return None };
        match &values.first()?.kind {
            ExprKind::Number { int_value, .. } => *int_value,
            _ => None,
        }
    };

    assert_eq!(integer_of("local x = 9223372036854775807"), Some(i64::MAX));
    assert_eq!(integer_of("local x = 9007199254740993"), Some(9_007_199_254_740_993));
    assert_eq!(integer_of("local x = 0xFFFFFFFFFFFFFFFF"), Some(-1));
    assert_eq!(integer_of("local x = 0x8000000000000000"), Some(i64::MIN));
    assert_eq!(integer_of("local x = 0x10000000000000000"), Some(0));
    // A decimal integer that does not fit becomes a float, like Lua.
    assert_eq!(integer_of("local x = 9223372036854775808"), None);
    // Scientific and fractional forms are never integers.
    assert_eq!(integer_of("local x = 1e3"), None);
    assert_eq!(integer_of("local x = 1."), None);
}

#[test]
fn continue_and_goto_are_contextual_names() {
    parse("local continue = 1 print(continue)").expect("continue as a local");
    parse("local t = { continue = 1 } t.continue = 2 t:continue()").expect("continue as a field");
    parse("local goto = 1 goto = goto + 1").expect("goto as a name");
    parse("for i = 1, 3 do if i == 2 then goto continue end print(i) ::continue:: end")
        .expect("goto continue idiom");
    parse("local function continue() end continue()").expect("continue as a function name");
    // The real statements still parse.
    parse("for i = 1, 3 do if i == 2 then continue end end").expect("continue statement");
}

#[test]
fn interpolated_strings_decode_full_escapes() {
    use baka_parser::ast::{ExprKind, InterpPartAst, StmtKind};

    let chunk = parse("local n = 1 local s = `a\\65\\x41\\u{42}{n}` return s").expect("parse");
    let stmt = &chunk.block.stmts[1];
    let StmtKind::Local { values, .. } = &stmt.kind else { panic!("local expected") };
    let ExprKind::Interp { parts } = &values[0].kind else { panic!("interp expected") };
    let InterpPartAst::Str(bytes) = &parts[0] else { panic!("literal part expected") };
    assert_eq!(bytes, b"aAAB");
    let InterpPartAst::Expr(expr) = &parts[1] else { panic!("expression part expected") };
    assert!(matches!(expr.kind, ExprKind::Name(ref n) if n == "n"));
}

#[test]
fn a_double_brace_inside_an_interpolated_string_is_rejected() {
    // Luau reports this before parsing the contents; `{{` is not an escaped
    // literal brace. Accepting it turned the remainder into a table
    // constructor and rewrote a chunk the reference refuses.
    let error = parse("local s = `a {{b}} c`").expect_err("double brace must be rejected");
    assert!(
        error.message.contains("Double braces are not permitted"),
        "{}",
        error.message
    );
    // The documented escape parses and keeps the literal braces.
    parse("local s = `a \\{b\\} c`").expect("escaped braces");
    // A table constructor as an interpolation value is still legal.
    parse("local s = `a { {1, 2} } c`").expect("nested table");
}

#[test]
fn luau_generic_type_packs_parse() {
    parse("local function f<T...>(...: T...) return ... end print(f(1))")
        .expect("variadic type pack parameter");
    parse("type G<T...> = (T...) -> (T...)\nlocal x: G<number> = function(...) return ... end")
        .expect("type pack alias");
}

#[test]
fn a_semicolon_ends_a_type_alias() {
    use baka_parser::ast::StmtKind;

    let chunk =
        parse("type A = number; local x = 1; return x").expect("parse a one-line alias");
    assert_eq!(chunk.block.stmts.len(), 3, "{:#?}", chunk.block.stmts);
    assert!(matches!(chunk.block.stmts[1].kind, StmtKind::Local { .. }));
    assert!(matches!(chunk.block.stmts[2].kind, StmtKind::Return { .. }));
}

#[test]
fn luau_if_expression_chains_elseif() {
    let src = r#"
local a, b, c = true, false, false
local x = if a then 1 elseif b then 2 elseif c then 3 else 4
return x
"#;
    let chunk = parse(src).expect("parse chained if-expression");
    assert_eq!(chunk.language, Language::Luau);
}

#[test]
fn a_function_literal_does_not_swallow_the_next_statement() {
    // `end (x)[1] = 2` starts a new assignment, not a call on the closure.
    // A suffix belongs only to a name or a parenthesised expression.
    let src = "local x = {}\nlocal f = function() return {} end\n(x)[1] = 2\nreturn f, x";
    parse(src).expect("parse a function literal followed by an assignment");
}

#[test]
fn a_literal_cannot_be_suffixed_without_parentheses() {
    // This is the same rule in both Lua and Luau, checked against the
    // reference interpreter when the boundary was tightened.
    assert!(parse("local x = {1}[1]").is_err());
    assert!(parse("local x = 'a':upper()").is_err());
    assert!(parse("local f = function() return 1 end()").is_err());
    parse("local x = ({1})[1]").expect("parenthesised table index");
    parse("local x = ('a'):upper()").expect("parenthesised string method");
    parse("local f = function() return 1 end\nlocal x = f()").expect("call through a name");
    // A type assertion is allowed on any expression, unlike a call or index.
    parse("local x = 1 :: number\nlocal y = {} :: any\nlocal z = function() end :: any")
        .expect("assertion on a literal, table and closure");
}

#[test]
fn hex_float_literals_follow_the_reference_conversion() {
    use baka_parser::ast::{ExprKind, StmtKind};

    let number_of = |src: &str| -> f64 {
        let chunk = parse(src).expect("parse");
        let stmt = chunk.block.stmts.first().expect("statement");
        let StmtKind::Local { values, .. } = &stmt.kind else { panic!("local expected") };
        match &values.first().expect("value").kind {
            ExprKind::Number { value, .. } => *value,
            other => panic!("number expected, got {other:?}"),
        }
    };

    // The minimum subnormal itself survives.
    assert_eq!(number_of("local x = 0x1p-1074"), f64::from_bits(1));
    // Scaling by 2^-1075 first would flush this to zero.
    assert_eq!(number_of("local x = 0x2p-1075"), f64::from_bits(1));
    assert_eq!(number_of("local x = 0x1.8p-1075"), f64::from_bits(1));
    // Exactly half a quantum rounds to even zero; just above rounds up.
    assert_eq!(number_of("local x = 0x1p-1075"), 0.0);
    assert_eq!(number_of("local x = 0x1.0000000000001p-1075"), f64::from_bits(1));
    // Lua 5.4 keeps at most 30 significant digits and folds the rest into
    // the exponent, so this 34-digit literal is 2^132, not the correctly
    // rounded 2^132 + 2^80. The sandbox has to reproduce the reference.
    assert_eq!(
        number_of("local x = 0x1000000000000080000000000000000001p0"),
        f64::from_bits(0x4830_0000_0000_0000)
    );
    assert_eq!(number_of("local x = 0x1.ffffffffffffffffffffffffffffp0"), 2.0);
    // Digit separators are accepted and do not reach the converter.
    assert_eq!(number_of("local x = 0x1_0.8p0"), 16.5);
    // Ordinary hexadecimal floats are unchanged.
    assert_eq!(number_of("local x = 0x1p4"), 16.0);
    assert_eq!(number_of("local x = 0xA.8p0"), 10.5);
}

#[test]
fn a_large_multiline_type_alias_skips_in_one_pass() {
    // A type-heavy module can put a whole schema in a single alias. The skip
    // asks whether a token starts a later line by scanning the bytes since
    // the previous token; walking from the start of the file for every token
    // instead is quadratic, and this input took seconds on the release binary.
    let mut src = String::from("type Big = {\n");
    for i in 0..20_000 {
        src.push_str("    field");
        src.push_str(&i.to_string());
        src.push_str(": number,\n");
    }
    src.push_str("}\nlocal x = 1\nreturn x\n");

    let started = std::time::Instant::now();
    let chunk = parse(&src).expect("parse a large multiline type alias");
    let elapsed = started.elapsed();

    assert_eq!(chunk.block.stmts.len(), 3, "the alias, the local and the return");
    assert_eq!(chunk.language, Language::Luau);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the alias skip is quadratic again: {elapsed:?}"
    );
}
