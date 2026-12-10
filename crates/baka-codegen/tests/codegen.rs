use baka_codegen::{generate, CodegenConfig, Dialect};
use baka_ir::lower_chunk;
use baka_parser::parse;

fn gen(src: &str, cfg: CodegenConfig) -> String {
    let chunk = parse(src).expect("parse input");
    let m = lower_chunk(&chunk).expect("lower");
    generate(&m, &cfg).code
}

fn roundtrip(src: &str, cfg: CodegenConfig) -> String {
    let out = gen(src, cfg);
    parse(&out).unwrap_or_else(|e| panic!("generated output failed to parse: {e}\n---\n{out}"));
    out
}

#[test]
fn simple_output() {
    let out = roundtrip("local x = 1 print(x)", CodegenConfig::default());
    assert_eq!(out, "local x = 1\nprint(x)\n");
}

#[test]
fn recursive_local_function() {
    let out = roundtrip(
        "local function fact(n) if n <= 1 then return 1 end return n * fact(n - 1) end return fact(5)",
        CodegenConfig::default(),
    );
    assert!(out.contains("local function fact(n)"), "{out}");
    assert!(out.contains("return n * fact(n - 1)"), "{out}");
}

#[test]
fn method_declaration_uses_colon() {
    let out = roundtrip(
        "local obj = {} function obj:greet(name) return 'hi ' .. name end return obj",
        CodegenConfig::default(),
    );
    assert!(out.contains("function obj:greet(name)"), "{out}");
}

#[test]
fn if_chain_formatting() {
    let out = roundtrip("local x = 1 if x == 1 then x = 2 elseif x == 2 then x = 3 else x = 4 end print(x)", CodegenConfig::default());
    assert!(out.contains("if x == 1 then\n  x = 2\nelseif x == 2 then\n  x = 3\nelse\n  x = 4\nend"), "{out}");
}

#[test]
fn luau_if_expr_and_types() {
    let src = "--!strict\nlocal health: number = 10 local label: string = if health > 5 then 'ok' else 'low' return label";
    let out = gen(src, CodegenConfig { dialect: Dialect::Luau, mode: baka_codegen::OutputMode::Faithful, ..Default::default() });
    assert!(out.contains("local health: number = 10"), "{out}");
    assert!(out.contains("if health > 5 then"), "{out}");
    parse(&out).expect("reparse");
}

#[test]
fn lua_if_expr_uses_iife() {
    let src = "local health = 10 local label = if health > 5 then 'ok' else 'low' return label";
    let cfg = CodegenConfig { dialect: Dialect::Lua, mode: baka_codegen::OutputMode::Clean, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("(function("), "{out}");
}

#[test]
fn continue_in_lua_target_uses_goto() {
    let src = "for i = 1, 10 do if i == 2 then continue end print(i) end";
    let cfg = CodegenConfig { dialect: Dialect::Lua, mode: baka_codegen::OutputMode::Clean, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("goto __baka_continue_1"), "{out}");
    assert!(out.contains("::__baka_continue_1::"), "{out}");
}

#[test]
fn continue_in_luau_target_is_native() {
    let src = "for i = 1, 10 do if i == 2 then continue end print(i) end";
    let cfg = CodegenConfig { dialect: Dialect::Luau, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("continue"), "{out}");
    assert!(!out.contains("goto"), "{out}");
}

#[test]
fn a_luau_env_local_is_renamed_in_lua_output() {
    // Luau has no implicit `_ENV`, so the spelling is an ordinary name. A Lua
    // target would turn the declaration into the environment binding, so the
    // local must be renamed.
    // A string value keeps the assertion about the name: Luau numbers are
    // floats and a Lua target renders them with a decimal point.
    let src = "--!strict\nlocal _ENV = \"x\"\nreturn _ENV";
    let out = roundtrip(src, CodegenConfig { dialect: Dialect::Lua, ..Default::default() });
    assert_eq!(out, "local _ENV2 = \"x\"\nreturn _ENV2\n");
}

#[test]
fn a_luau_global_env_is_a_field_in_lua_output() {
    // In Luau `_ENV = {}` assigns a global. Printed as Lua, a bare `_ENV`
    // would rebind the environment instead.
    let src = "--!strict\n_ENV = { x = 1 }\nreturn _ENV.x";
    let out = roundtrip(src, CodegenConfig { dialect: Dialect::Lua, ..Default::default() });
    assert!(out.contains("_ENV._ENV ="), "{out}");
    assert!(out.contains("return _ENV._ENV.x"), "{out}");
    assert!(!out.contains("local _ENV "), "{out}");
}

#[test]
fn a_lua_env_binding_keeps_its_spelling() {
    let src = "local _ENV = { x = 1 }\nreturn x";
    let out = roundtrip(src, CodegenConfig { dialect: Dialect::Lua, ..Default::default() });
    assert!(out.contains("local _ENV ="), "{out}");
    assert!(out.contains("return _ENV.x"), "{out}");
    assert!(!out.contains("_ENV2"), "{out}");
}

#[test]
fn a_luau_env_name_keeps_its_spelling_in_luau_output() {
    let src = "--!strict\nlocal _ENV = 1\nreturn _ENV";
    let out = roundtrip(src, CodegenConfig { dialect: Dialect::Luau, ..Default::default() });
    assert!(out.contains("local _ENV = 1"), "{out}");
    assert!(!out.contains("_ENV2"), "{out}");
}

#[test]
fn strings_roundtrip_bytes() {
    let src = "local s = \"a\\n\\0\\255\\\"b\" return s";
    let out = roundtrip(src, CodegenConfig::default());
    let m = lower_chunk(&parse(&out).unwrap()).unwrap();
    match &m.functions[0].body.stmts[0].kind {
        baka_ir::StmtKind::Local { values, .. } => {
            let lit = values[0].as_const().unwrap();
            assert_eq!(lit.as_str().unwrap(), b"a\n\0\xff\"b");
        }
        _ => panic!(),
    }
}

/// Build a quoted literal that holds exactly `bytes`, using a three-digit
/// decimal escape for everything that is not plainly printable.
fn decimal_literal(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for &b in bytes {
        if (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\' {
            out.push(b as char);
        } else {
            out.push_str(&format!("\\{b:03}"));
        }
    }
    out.push('"');
    out
}

/// Print `payload` through the codegen and read the value back through the
/// parser, so a spelling that does not round-trip is caught.
fn roundtrip_bytes(payload: &[u8]) -> (String, Vec<u8>) {
    let src = format!("local s = {}\nreturn s", decimal_literal(payload));
    let out = roundtrip(&src, CodegenConfig::default());
    let m = lower_chunk(&parse(&out).unwrap()).unwrap();
    let baka_ir::StmtKind::Local { values, .. } = &m.functions[0].body.stmts[0].kind else {
        panic!("expected a local declaration\n{out}")
    };
    let lit = values[0].as_const().expect("literal value");
    (out, lit.as_str().unwrap().to_vec())
}

#[test]
fn long_payloads_use_a_long_bracket() {
    let mut payload = Vec::new();
    for _ in 0..4 {
        payload.extend_from_slice(b"line one\n\"quoted\" \\slash; ");
    }
    let (out, bytes) = roundtrip_bytes(&payload);
    assert!(out.contains("[[line one"), "{out}");
    assert_eq!(bytes, payload);
}

#[test]
fn long_bracket_level_avoids_the_terminator() {
    let mut payload = Vec::new();
    for _ in 0..6 {
        payload.extend_from_slice(b"payload]]inside \"quoted\" \\ \n");
    }
    let (out, bytes) = roundtrip_bytes(&payload);
    assert!(out.contains("[=["), "{out}");
    assert_eq!(bytes, payload);
}

#[test]
fn trailing_bracket_stays_quoted() {
    let mut payload = Vec::new();
    for _ in 0..6 {
        payload.extend_from_slice(b"payload \"quoted\" \\ \n");
    }
    payload.push(b']');
    let (out, bytes) = roundtrip_bytes(&payload);
    assert!(out.contains("\"payload"), "{out}");
    assert_eq!(bytes, payload);
}

#[test]
fn leading_newline_is_doubled_in_a_long_bracket() {
    let mut payload = vec![b'\n'];
    for _ in 0..6 {
        payload.extend_from_slice(b"line \"quoted\" \\ \n");
    }
    let (out, bytes) = roundtrip_bytes(&payload);
    assert!(out.contains("[[\n\nline \"quoted\" \\"), "{out}");
    assert_eq!(bytes, payload);
}

#[test]
fn carriage_return_forces_the_quoted_form() {
    let mut payload = Vec::new();
    for _ in 0..4 {
        payload.extend_from_slice(b"one\r\ntwo\n");
    }
    let (out, bytes) = roundtrip_bytes(&payload);
    assert!(out.contains("\"one\\r\\ntwo"), "{out}");
    assert_eq!(bytes, payload);
}

#[test]
fn large_table_is_multiline_and_roundtrips() {
    let src = "local t = { a = 1, b = 2, c = 3, d = 4, ['e f'] = 5 } return t";
    let out = roundtrip(src, CodegenConfig::default());
    assert!(out.contains("{\n  a = 1,"), "{out}");
}

#[test]
fn avoids_shadowing_globals() {
    let out = roundtrip("local print = print print(1)", CodegenConfig::default());
    assert!(out.starts_with("local print2 = print"), "{out}");
}

#[test]
fn does_not_shadow_captured_variable_with_local_function() {
    let src = "local f = 1 do local g = function() return f end print(g) end";
    let out = roundtrip(src, CodegenConfig::default());
    assert!(!out.contains("local function f"), "{out}");
}

#[test]
fn comprehensive_luau_roundtrip() {
    let src = r#"
--!strict
type Point = { x: number, y: number }
local players = {}
local function distance(a: Point, b: Point): number
    local dx = a.x - b.x
    local dy = a.y - b.y
    return math.sqrt(dx * dx + dy * dy)
end
local function process(list: {Point}): number
    local total = 0
    for _, p in ipairs(list) do
        if p.x < 0 then continue end
        total += distance(p, { x = 0, y = 0 })
    end
    return total
end
local label = if #players > 0 then "players" else "empty"
print(label, process(players))
"#;
    let cfg = CodegenConfig { mode: baka_codegen::OutputMode::Faithful, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("type Point"), "{out}");
    assert!(out.contains("for _, p in ipairs(list) do"), "{out}");
    assert!(out.contains("total = total + distance"), "{out}");
}

#[test]
fn precedence_roundtrips() {
    let cases = [
        "return -2 ^ 2",
        "return (-2) ^ 2",
        "return 2 ^ 3 ^ 2",
        "return 1 + 2 * 3 - 4 / 5",
        "return (1 + 2) * 3",
        "return 1 .. 2 .. 3",
        "return ('a' .. 'b'):upper()",
        "return not (a and b or c)",
        "return (f())",
        "return f()",
        // A table constructor is not a prefix expression: the suffix needs
        // the parentheses in the input, and the printer must keep them.
        "return ({1, 2, 3})[2]",
    ];
    for src in cases {
        let out = gen(src, CodegenConfig::default());
        parse(&out).unwrap_or_else(|e| panic!("{src} -> {out}: {e}"));
    }
}

#[test]
fn a_statement_beginning_with_parentheses_is_separated() {
    // A newline is not a statement boundary in Lua: `f()` followed by
    // `(function() ... end)()` reparses as `f()(function() ... end)()`. The
    // printer must end the preceding statement with a `;` so the call stays a
    // statement of its own.
    let src = "local t = {1, 2}\n;({3, 4})[1] = 5\n;(function() t[1] = t[1] + 1 end)()\nreturn t[1]";
    let cfg = CodegenConfig::default();
    let out = gen(src, cfg.clone());
    assert!(out.contains("local t = { 1, 2 };"), "{out}");
    assert!(out.contains("({ 3, 4 })[1] = 5;"), "{out}");
    assert_eq!(gen(&out, cfg.clone()), out, "printer is not a fixed point");
    let m = lower_chunk(&parse(&out).unwrap()).unwrap();
    assert_eq!(m.functions[0].body.stmts.len(), 4, "{out}");
}

#[test]
fn luau_if_expression_is_parenthesized_in_operand_position() {
    let src = "--!strict\nlocal a = UNKNOWN or true\nprint((if a then 1 else 2) + 10)";
    let cfg = CodegenConfig { dialect: Dialect::Luau, mode: baka_codegen::OutputMode::Faithful, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("(if a then 1 else 2) + 10"), "{out}");
}

#[test]
fn lua_interpolation_expansion_is_parenthesized() {
    let src = "local n = 1\nlocal s = `a{n}`\nprint(#s)\nprint(#`a{n}`)";
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("local s = (\"a\" .. tostring(n))"), "{out}");
    assert!(out.contains("print(#(\"a\" .. tostring(n)))"), "{out}");
    assert!(!out.contains("local s = \"a\" .."), "{out}");
}

#[test]
fn lua_continue_in_repeat_hoists_block_locals() {
    let src = "local i = 0\nrepeat\n  i = i + 1\n  if i == 2 then continue end\n  local x = i\n  print(x)\nuntil i >= 3";
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let out = roundtrip(src, cfg);
    let label = out.find("::__baka_continue_1::").expect("continue label");
    assert_eq!(out.matches("::__baka_continue_1::").count(), 1, "{out}");
    assert!(out.contains("repeat\n  local x\n"), "{out}");
    assert!(!out.contains("local x = i"), "{out}");
    assert!(out.contains("x = i"), "{out}");
    let hoisted = out.find("local x").expect("hoisted declaration");
    let jump = out.find("goto __baka_continue_1").expect("continue goto");
    assert!(hoisted < jump, "{out}");
    assert!(jump < label, "{out}");
    assert!(label < out.find("until i >= 3").expect("until"), "{out}");
}

#[test]
fn lua_continue_after_trailing_return_wraps_return() {
    let src = "function f()\n  for i = 1, 3 do\n    if i == 2 then continue end\n    return i\n  end\nend\nprint(f())";
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let out = roundtrip(src, cfg);
    let ret = out.find("do return i end").expect("wrapped return");
    let label = out.find("::__baka_continue_1::").expect("continue label");
    assert!(ret < label, "{out}");
    assert_eq!(out.matches("::__baka_continue_1::").count(), 1, "{out}");
}

#[test]
fn lua_loop_without_continue_keeps_local_initializer() {
    let src = "for i = 1, 3 do\n  local x = i\n  print(x)\nend";
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert!(out.contains("local x = i"), "{out}");
    assert!(!out.contains("__baka_continue"), "{out}");
}

#[test]
fn lua_multiple_continues_share_one_label() {
    let src = "for i = 1, 4 do\n  if i == 1 then continue end\n  do\n    if i == 2 then continue end\n  end\n  local x = i\n  print(x)\nend";
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let out = roundtrip(src, cfg);
    assert_eq!(out.matches("::__baka_continue_1::").count(), 1, "{out}");
    assert_eq!(out.matches("goto __baka_continue_1").count(), 2, "{out}");
    assert!(out.contains("for i = 1.0, 4.0 do\n  local x\n"), "{out}");
}

#[test]
fn unary_minus_never_forms_a_comment() {
    // A negative literal prints its own leading '-'. The operator must be
    // separated from it, otherwise the output is a comment.
    for src in ["return -0xFFFFFFFFFFFFFFFF", "return - -1"] {
        let out = roundtrip(src, CodegenConfig::default());
        assert!(out.contains("-(-1)"), "{src} -> {out}");
        assert!(!out.contains("--1"), "{src} -> {out}");
        let second = gen(&out, CodegenConfig::default());
        assert_eq!(out, second, "{src}");
    }
}

#[test]
fn lua_if_expression_in_table_forces_multiline_and_is_stable() {
    // In the Lua dialect an if-expression is synthesised as a multi-line
    // immediately invoked closure, so a one-entry table that contains it
    // must also use multi-line layout.
    let cfg = CodegenConfig { dialect: Dialect::Lua, ..Default::default() };
    let src = "local t = { f(if cond then pcall else ipairs) }\nreturn t";
    let first = roundtrip(src, cfg.clone());
    assert!(first.contains("{\n"), "{first}");
    assert!(first.contains("(function("), "{first}");
    let second = gen(&first, cfg.clone());
    assert_eq!(first, second);
}

#[test]
fn closure_followed_by_parenthesized_assignment_roundtrips() {
    let src = "local x = {}\nlocal f = function() return {} end\n(x)[1] = 2\nreturn f, x";
    let out = roundtrip(src, CodegenConfig::default());
    assert!(
        out.contains("x[1] = 2") || out.contains("(x)[1] = 2"),
        "{out}"
    );
}

#[test]
fn luau_if_expression_elseif_chain_roundtrips() {
    let src = "--!strict\nlocal a, b, c = true, false, false\nlocal x = if a then 1 elseif b then 2 elseif c then 3 else 4\nreturn x";
    let cfg = CodegenConfig {
        dialect: Dialect::Luau,
        mode: baka_codegen::OutputMode::Faithful,
        ..Default::default()
    };
    let out = roundtrip(src, cfg);
    assert!(out.contains("if a then 1"), "{out}");
    assert!(out.contains("else"), "{out}");
}

#[test]
fn unary_minus_through_type_assertion_never_forms_a_comment() {
    let src = "--!strict\nif x then y() elseif (-0xFFFFFFFFFFFFFFFF :: number) then z() end";
    let out = gen(src, CodegenConfig::default());
    assert!(out.contains("elseif -1.8446744073709552e19 then"), "{out}");
    assert!(!out.contains("--1"), "{out}");
    let second = gen(&out, CodegenConfig::default());
    assert_eq!(out, second);
}

#[test]
fn integer_min_roundtrips_as_an_integer_literal() {
    let out = roundtrip("return 0x8000000000000000", CodegenConfig::default());
    assert!(out.contains("0x8000000000000000"), "{out}");
    let second = roundtrip(&out, CodegenConfig::default());
    assert_eq!(out, second);
}

#[test]
fn nested_negation_of_a_negative_literal_is_parenthesised() {
    let out = roundtrip("local y = -(-3) return y", CodegenConfig::default());
    assert!(out.contains("-(-3)"), "{out}");
}

#[test]
fn negation_of_a_negative_number_literal_is_parenthesised() {
    let out = roundtrip("local y = -(-3.5) return y", CodegenConfig::default());
    assert!(out.contains("-(-3.5)"), "{out}");
}

#[test]
fn negative_literal_power_base_is_parenthesised() {
    use baka_codegen::generate_expression;
    use baka_ir::{Expr, FastPowKind, Literal};
    let chunk = parse("local y = 1").expect("parse");
    let m = lower_chunk(&chunk).expect("lower");
    let cfg = CodegenConfig::default();
    let negative = || Box::new(Expr::Const(Literal::Num(-4.7)));

    // `^` is the only binary operator that binds tighter than unary minus, so
    // the other operators keep the bare literal and still mean `(-4.7) op y`.
    assert_eq!(
        generate_expression(
            &m,
            &Expr::Binary {
                op: baka_parser::BinOp::Add,
                lhs: negative(),
                rhs: Box::new(Expr::Var(0)),
            },
            &cfg
        ),
        "-4.7 + y"
    );
    assert_eq!(
        generate_expression(
            &m,
            &Expr::Binary {
                op: baka_parser::BinOp::Pow,
                lhs: negative(),
                rhs: Box::new(Expr::Const(Literal::Num(3.0))),
            },
            &cfg
        ),
        "(-4.7) ^ 3.0"
    );
    assert_eq!(
        generate_expression(
            &m,
            &Expr::FastPow {
                base: negative(),
                kind: FastPowKind::Square,
            },
            &cfg
        ),
        "(-4.7) ^ 2"
    );
}
