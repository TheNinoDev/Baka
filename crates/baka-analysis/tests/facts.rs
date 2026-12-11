use baka_ir::{lower_chunk, Literal, Module, VarId};

fn collect(src: &str) -> (Module, baka_analysis::ModuleFacts) {
    let chunk = baka_parser::parse(src).expect("parse");
    let module = lower_chunk(&chunk).expect("lower");
    let facts = baka_analysis::collect(&module);
    (module, facts)
}

fn var_id(module: &Module, name: &str) -> VarId {
    module
        .vars
        .iter()
        .find(|var| var.name == name)
        .unwrap_or_else(|| panic!("no local named {name}"))
        .id
}

fn field(facts: &baka_analysis::ModuleFacts, table: VarId, key: &str) -> Option<baka_ir::FuncId> {
    facts.field_closure(table, &Literal::Str(key.as_bytes().to_vec()))
}

#[test]
fn records_a_closure_field_installed_after_the_constructor() {
    let (module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
local g = M.f
return g(41)"#,
    );
    let table = var_id(&module, "M");
    let alias = var_id(&module, "g");
    let fid = field(&facts, table, "f").expect("M.f is a proven closure field");
    assert_eq!(facts.closure_of_var.get(&alias), Some(&fid));
}

#[test]
fn records_a_closure_field_mixed_with_literal_prefix_stores() {
    let (module, facts) = collect(
        r#"local M = {}
M.version = "1.0"
M.f = function(x) return x + 1 end
return M.f(41)"#,
    );
    let table = var_id(&module, "M");
    assert!(field(&facts, table, "f").is_some());
    assert!(field(&facts, table, "version").is_none());
}

#[test]
fn records_constructor_and_prefix_fields_together() {
    let (module, facts) = collect(
        r#"local M = { f = function(x) return x + 1 end }
M.g = function(x) return x * 2 end
local a = M.f
local b = M.g
return a(41), b(41)"#,
    );
    let table = var_id(&module, "M");
    let f = field(&facts, table, "f").expect("constructor field");
    let g = field(&facts, table, "g").expect("stored field");
    assert_ne!(f, g);
    assert_eq!(facts.closure_of_var.get(&var_id(&module, "a")), Some(&f));
    assert_eq!(facts.closure_of_var.get(&var_id(&module, "b")), Some(&g));
}

#[test]
fn refuses_a_computed_constructor_key() {
    // The key is only known at runtime, so it could name any field, including
    // one a later call reads.
    let (_module, facts) = collect(
        r#"local k = "f"
local M = { [k] = function(x) return x + 1 end }
return M.f(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_field_written_outside_the_construction_prefix() {
    // The prefix ends at the first non-store statement. A later write may
    // replace the closure between any two reads.
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
local n = 0
M.f = function(x) return x * 2 end
return M.f(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_store_run_interrupted_by_a_read() {
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
local n = M.f
M.g = function(x) return x * 2 end
return M.g(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_reassigned_table() {
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
M = {}
return M.f(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_table_a_closure_captures() {
    // A captured table may be mutated through the upvalue cell at any call.
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
local function read() return M.f end
return read()(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_function_with_a_goto_over_the_store_prefix() {
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
do
  goto done
end
::done::
return M.f(41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_call_inside_the_store_prefix() {
    // The call runs before the later store installs the closure. Resolving it
    // against the final field would replace a runtime nil call with a value.
    let (_module, facts) = collect(
        r#"local M = {}
M.a = M.f(41)
M.f = function(x) return x + 1 end
return M.a"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn refuses_a_computed_field_read() {
    let (_module, facts) = collect(
        r#"local M = {}
M.f = function(x) return x + 1 end
local k = "f"
return M[k](41)"#,
    );
    assert!(facts.table_fields.is_empty());
}

#[test]
fn many_functions_stay_linear_in_the_table_alias_scan() {
    // Every function owns one stable table, so the scan has as many
    // candidates as functions. Checking each candidate against every function
    // body instead of only the one that declares it is superlinear and took
    // 1.2 s / 6.0 s / 60.1 s for 2,000 / 4,000 / 8,000 functions on the
    // release binary.
    let mut src = String::new();
    for i in 0..4_000 {
        src.push_str(&format!(
            "local function f{i}()\n  local t = {{ a = {i}, b = function() return {i} + 1 end }}\n  return t.b() + t.a\nend\n"
        ));
    }
    src.push_str("return f0\n");

    let started = std::time::Instant::now();
    let (module, facts) = collect(&src);
    let elapsed = started.elapsed();

    assert_eq!(module.functions.len(), 8_001, "the main chunk, 4,000 named functions and 4,000 closures");
    assert!(!facts.table_fields.is_empty(), "every stable table is still recorded");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the table alias scan is superlinear again: {elapsed:?}"
    );
}
