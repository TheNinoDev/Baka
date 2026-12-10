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
fn to_be_closed_is_refused() {
    let chunk = parse("local x <close> = nil").expect("parse");
    assert!(lower_chunk(&chunk).is_err(), "expected refusal for <close>");
    // A field with the same spelling is an ordinary key, and <const> is
    // semantically transparent.
    let chunk = parse("local t = {} t._ENV = 1 local x <const> = 2 return t, x").expect("parse");
    assert!(lower_chunk(&chunk).is_ok());
}

#[test]
fn a_local_env_compiles_free_names_to_indexes() {
    let m = lower("local _ENV = { x = 1 } return x");
    // An explicit `local _ENV` is an ordinary variable; no synthetic cell is
    // needed and nothing is inserted before the source.
    assert!(m.env.is_none());
    let body = &m.functions[0].body;
    match &body.stmts[0].kind {
        StmtKind::Local { vars, values } => {
            assert_eq!(m.vars[vars[0] as usize].name, "_ENV");
            assert!(matches!(&values[0], Expr::Table(_)));
        }
        other => panic!("expected the explicit environment local, got {other:?}"),
    }
    match &body.stmts[1].kind {
        StmtKind::Return { values } => match &values[0] {
            Expr::Index(obj, key) => {
                assert!(matches!(&**obj, Expr::Var(v) if *v == 0));
                assert!(matches!(&**key, Expr::Const(baka_ir::Literal::Str(s)) if s == b"x"));
            }
            other => panic!("expected an _ENV index, got {other:?}"),
        },
        other => panic!("expected a return, got {other:?}"),
    }
}

#[test]
fn an_env_using_closure_captures_the_environment_cell() {
    let m = lower("local _ENV = { x = 1 }\nlocal function f() return x end\nreturn f");
    let f = m.functions.iter().find(|f| f.name.as_deref() == Some("f")).expect("f");
    assert!(
        f.upvalues
            .iter()
            .any(|id| m.vars[*id as usize].name == "_ENV" && m.vars[*id as usize].func == 0),
        "the closure must capture the environment cell: {:?}",
        f.upvalues
    );
}

#[test]
fn assigning_env_rebinds_the_chunk_cell() {
    let m = lower("_ENV = { x = 1 } return x");
    let env = m.env.expect("an implicit _ENV write must allocate the chunk cell");
    assert_eq!(m.vars[env as usize].name, "_ENV");
    assert_eq!(m.vars[env as usize].func, 0);
    let body = &m.functions[0].body;
    match &body.stmts[0].kind {
        StmtKind::Assign { targets, .. } => {
            assert!(matches!(targets[0], baka_ir::Place::Var(v) if v == env));
        }
        other => panic!("expected an assignment to the cell, got {other:?}"),
    }
    match &body.stmts[1].kind {
        StmtKind::Return { values } => match &values[0] {
            Expr::Index(obj, key) => {
                assert!(matches!(&**obj, Expr::Var(v) if *v == env));
                assert!(matches!(&**key, Expr::Const(baka_ir::Literal::Str(s)) if s == b"x"));
            }
            other => panic!("expected a free name through the cell, got {other:?}"),
        },
        other => panic!("expected a return, got {other:?}"),
    }
}

#[test]
fn luau_treats_env_as_an_ordinary_local() {
    let chunk = parse("local _ENV = { x = 1 } return x").expect("parse");
    let m = baka_ir::lower_chunk_as(&chunk, baka_parser::Language::Luau).expect("lower");
    let body = &m.functions[0].body;
    assert!(matches!(&body.stmts[0].kind, StmtKind::Local { vars, .. } if vars.len() == 1));
    match &body.stmts[1].kind {
        StmtKind::Return { values } => {
            assert!(matches!(&values[0], Expr::Global(g) if g == "x"));
        }
        other => panic!("expected a global read, got {other:?}"),
    }
}

#[test]
fn luau_assigns_a_global_named_env() {
    // Luau has no implicit `_ENV`, so the store is an ordinary global and the
    // Lua-only rejection must not fire.
    let chunk = parse("_ENV = { x = 1 } return _ENV").expect("parse");
    let m = baka_ir::lower_chunk_as(&chunk, baka_parser::Language::Luau).expect("lower");
    assert!(m.env.is_none(), "an ordinary global must not allocate a cell");
    match &m.functions[0].body.stmts[0].kind {
        StmtKind::Assign { targets, .. } => {
            assert!(
                matches!(&targets[0], baka_ir::Place::Global(g) if g == "_ENV"),
                "expected a global place, got {:?}",
                targets[0]
            );
        }
        other => panic!("expected an assignment, got {other:?}"),
    }
}


#[test]
fn only_an_implicit_env_write_allocates_a_cell() {
    // A read is served by the runtime; a field is an ordinary table key; a
    // `local _ENV` is a normal variable. None of them need a synthetic cell.
    for src in [
        "return _ENV",
        "local t = {} t._ENV = 1 return t._ENV",
        "local _ENV = { x = 1 } _ENV = { x = 2 } return x",
        "local function f(_ENV) return _ENV end return f",
    ] {
        let m = lower(src);
        assert!(m.env.is_none(), "unexpected cell for {src}");
    }
    // Every shape that rebinds the implicit upvalue needs the shared cell,
    // including a write in a nested function or a bare function declaration.
    for src in ["_ENV = {}", "local function f() _ENV = {} end", "function _ENV() end"] {
        let m = lower(src);
        assert!(m.env.is_some(), "missing cell for {src}");
    }
}
