use baka_ir::{lower_chunk, Expr, FunctionOrigin, StmtKind};
use baka_parser::parse;

fn lower(src: &str) -> baka_ir::Module {
    let chunk = parse(src).expect("parse");
    lower_chunk(&chunk).expect("lower")
}

#[test]
fn resolves_locals_and_shadowing() {
    let m = lower("local x = 1 do local x = 2 print(x) end print(x)");
    assert_eq!(m.vars.len(), 2);
    assert_ne!(m.vars[0].id, m.vars[1].id);
    assert_eq!(m.globals.get("print").copied(), Some(2));
    let body = &m.functions[0].body;
    match &body.stmts[1].kind {
        StmtKind::Do(b) => assert_eq!(b.stmts.len(), 2),
        other => panic!("expected do, got {other:?}"),
    }
}

#[test]
fn local_function_recursion_is_an_upvalue() {
    let m = lower("local function fact(n) if n <= 1 then return 1 end return n * fact(n - 1) end return fact(5)");
    let fact_fn = m
        .functions
        .iter()
        .find(|f| f.name.as_deref() == Some("fact"))
        .expect("fact function");
    assert!(fact_fn.upvalues.contains(&0));
    assert_eq!(fact_fn.params.len(), 1);
    assert_eq!(fact_fn.origin, FunctionOrigin::Local);
}

#[test]
fn global_function_declaration_targets_index() {
    let m = lower("function a.b.c(x) return x end");
    let body = &m.functions[0].body;
    match &body.stmts[0].kind {
        StmtKind::Assign { targets, values } => {
            assert!(matches!(targets[0], baka_ir::Place::Index { .. }));
            assert!(matches!(values[0], Expr::Closure(_)));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(m.globals.contains_key("a"));
}

#[test]
fn compound_assignment_on_index_uses_temporaries() {
    let m = lower("local t = {v = 1} t.v += 2");
    let body = &m.functions[0].body;
    assert!(body.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Local { vars, .. } if vars.len() == 2)));
    let temps = m.vars.iter().filter(|v| v.synthetic).count();
    assert_eq!(temps, 2);
}

#[test]
fn repeat_condition_sees_body_locals() {
    let m = lower("repeat local x = 1 until x == 1");
    assert_eq!(m.vars.len(), 1);
    match &m.functions[0].body.stmts[0].kind {
        StmtKind::Repeat { body, cond } => {
            assert_eq!(body.stmts.len(), 1);
            assert!(matches!(cond, Expr::Binary { .. }));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn luau_types_and_methods() {
    let m = lower("local obj = {} function obj:greet(name: string): string return `hi {name}` end");
    let f = m.functions.iter().find(|f| f.origin == FunctionOrigin::Method).expect("method");
    assert_eq!(f.params.len(), 2);
    assert_eq!(m.vars[f.params[0] as usize].name, "self");
    assert_eq!(f.return_type.as_deref(), Some("string"));
    let body = &m.functions[0].body;
    assert!(matches!(&body.stmts[0].kind, StmtKind::Local { .. }));
}

#[test]
fn rejects_break_outside_loop() {
    let chunk = parse("break").unwrap();
    assert!(lower_chunk(&chunk).is_err());
}

#[test]
fn rejects_vararg_outside_vararg_function() {
    let chunk = parse("local f = function() return ... end").unwrap();
    assert!(lower_chunk(&chunk).is_err());
}

#[test]
fn paren_truncates_multi_return() {
    let m = lower("local f = function() return 1, 2 end local a = (f())");
    let body = &m.functions[0].body;
    match &body.stmts[1].kind {
        StmtKind::Local { values, .. } => assert!(matches!(values[0], Expr::Truncate(_))),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn environment_and_to_be_closed_are_refused() {
    for src in [
        "local _ENV = { print = print } print(1)",
        "local x <close> = nil",
        "local function f(_ENV) return 1 end",
        "for _ENV = 1, 2 do end",
    ] {
        let chunk = parse(src).expect("parse");
        assert!(lower_chunk(&chunk).is_err(), "expected refusal for {src}");
    }
    // A field with the same spelling is an ordinary key, and <const> is
    // semantically transparent.
    let chunk = parse("local t = {} t._ENV = 1 local x <const> = 2 return t, x").expect("parse");
    assert!(lower_chunk(&chunk).is_ok());
}
