use baka_ir::{lower_chunk, Module};
use baka_parser::parse;
use baka_runtime::{execute_module, ExecResult, RuntimeConfig};
use baka_transform::{deobfuscate, transform, TransformConfig};

fn lower(src: &str) -> Module {
    let chunk = parse(src).expect("parse");
    lower_chunk(&chunk).expect("lower")
}

fn run(src: &str) -> ExecResult {
    let cfg = RuntimeConfig::default();
    baka_runtime::execute(src, &cfg).expect("parse")
}

fn run_module(module: &Module, src: &str) -> ExecResult {
    execute_module(module, src, &RuntimeConfig::default())
}

fn value_signature(value: &baka_runtime::Value, seen: &mut Vec<usize>) -> String {
    match value {
        baka_runtime::Value::Table(table) => {
            let pointer = std::rc::Rc::as_ptr(table) as usize;
            if seen.contains(&pointer) {
                return "table<seen>".into();
            }
            seen.push(pointer);
            let table = table.borrow();
            let mut parts = Vec::new();
            for (index, item) in table.array.iter().enumerate() {
                parts.push(format!("{}={}", index + 1, value_signature(item, seen)));
            }
            for (key, item) in &table.hash {
                if item.is_nil() {
                    continue;
                }
                parts.push(format!("{key:?}={}", value_signature(item, seen)));
            }
            seen.pop();
            format!("table{{{}}}", parts.join(","))
        }
        other => format!("{other:?}"),
    }
}

fn signature(r: &ExecResult) -> String {
    // `Value`'s own Debug renders a table by pointer, which differs between the
    // two sandbox runs. Compare the contents instead, with cycle/shared-node
    // markers so a self-referential table is still stable and finite.
    let mut seen = Vec::new();
    let returns: Vec<String> = r
        .returns
        .iter()
        .map(|value| value_signature(value, &mut seen))
        .collect();
    format!("{:?}|[{}]|{:?}", r.status, returns.join(", "), r.output)
}

/// Run only the structural passes on a module, with whole-program and prefix
/// evaluation disabled so a fold cannot hide what the pass under test did.
fn isolated(module: &mut Module) -> baka_transform::TransformReport {
    let config = TransformConfig {
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    transform(module, &config)
}

fn check_passes(src: &str) -> (String, String) {
    let config = TransformConfig {
        whole_program: false,
        // These tests isolate the structural passes; prefix evaluation would
        // execute the whole example and hide what the pass under test did.
        closed_region: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let transformed = run_module(&module, src);
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    (code, signature(&original))
}

/// Like `check_passes`, but with inlining and simplification disabled so a
/// call-shape refusal cannot be hidden by the structural passes.
fn check_evalcalls(src: &str) -> (String, String) {
    let config = TransformConfig {
        inlining: false,
        simplification: false,
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let transformed = run_module(&module, src);
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    (code, signature(&original))
}

fn check(src: &str) -> (String, String) {
    let original = run(src);
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    let transformed = run_module(&module, src);
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    (code, signature(&original))
}

fn deobfuscate_to_code(src: &str) -> String {
    let mut module = lower(src);
    deobfuscate(&mut module);
    baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code
}

#[test]
fn folds_constant_arithmetic() {
    let (code, sig) = check("return 1 + 2 * 3");
    assert!(sig.contains("7"), "{sig}");
    assert!(!code.contains("+"), "folded output still contains arithmetic: {code}");
}

#[test]
fn folds_dead_branch() {
    let (code, sig) = check("local x = 1 if false then x = 2 end return x");
    assert!(sig.contains("1"), "{sig}");
    assert!(!code.contains("if"), "dead branch survived: {code}");
}

#[test]
fn does_not_propagate_across_conditional_assignment() {
    let src = "local x = 1 if _G.flag then x = 2 end return x";
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("return 1"), "unsound propagation: {code}");
}

#[test]
fn does_not_propagate_captured_variable() {
    let src = "local x = 1 local f = function() return x end x = 2 return f()";
    let (code, sig) = check(src);
    assert!(sig.contains("2"), "{sig}: {code}");
}

#[test]
fn inlines_single_return_helper() {
    let (code, sig) = check("local function add(a, b) return a + b end return add(2, 3)");
    assert!(sig.contains("5"), "{sig}");
    assert!(!code.contains("function"), "helper was not inlined: {code}");
}

#[test]
fn inlines_a_closure_invoked_in_place() {
    // The write to a library member disables whole-call evaluation, so the
    // closure can only disappear through the position-local inlining rule.
    let src = r#"string.custom = 1
local a = (function() return 41 end)()
local b = (function() return a + 1 end)()
return b"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("42"), "{sig}: {code}");
    assert!(!code.contains("function"), "the invoked closure survived:\n{code}");

    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert!(stats.sites >= 1, "the invoked closure was not inlined");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("function"), "the invoked closure survived:\n{code}");
}

#[test]
fn inlines_a_forwarding_wrapper() {
    // The argument is a table read, which cannot move into a helper body, so
    // only the position-local rule removes the wrapper: the arguments keep
    // their order and the inner call replaces the wrapper call.
    let src = r#"local values = {41, 1}
local function add(a, b)
  return a + b
end
local w = function(a, b)
  return add(a, b)
end
return w(values[1], values[2])"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the forwarding wrapper was not inlined:\n{code}");
    assert!(!code.contains("w(values"), "the wrapper call survived:\n{code}");
    assert!(code.contains("add("), "the forwarded callee was lost:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the rewrite changed the result:\n{code}"
    );
    assert!(signature(&transformed).contains("42"), "{:?}", signature(&transformed));
}

#[test]
fn inlines_a_chain_of_forwarding_wrappers() {
    // Each wrapper forwards to the next; the rewrite follows the chain to the
    // real callee instead of leaving one indirection behind.
    let src = r#"local function add(a, b)
  return a + b
end
local w2 = function(a, b)
  return add(a, b)
end
local w1 = function(a, b)
  return w2(a, b)
end
return w1(20, 22)"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the forwarding chain was not inlined:\n{code}");
    assert!(!code.contains("w1(20"), "the outer wrapper survived:\n{code}");
    assert!(!code.contains("w2(20"), "the inner wrapper survived:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the chain rewrite changed the result:\n{code}"
    );
    assert!(signature(&transformed).contains("42"), "{:?}", signature(&transformed));
}

#[test]
fn inlines_a_wrapper_whose_body_truncates_the_result() {
    // The two-statement body yields one value, so the inner call must keep that
    // adjustment when it replaces the wrapper in an expanding position.
    let src = r#"local function pair(x)
  return x, x + 1
end
local w = function(x)
  local value = pair(x)
  return value
end
return 10, w(41)"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the truncating wrapper was not inlined:\n{code}");
    assert!(!code.contains("w(41"), "the truncating wrapper was not inlined:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "an expanding site gained a value:\n{code}"
    );
}

#[test]
fn keeps_a_wrapper_called_with_arguments_it_would_drop() {
    // The wrapper does not forward its second argument, but the original call
    // still evaluates it, so the call must stay.
    let src = r#"local function add(a)
  return a + 1
end
local w = function(a)
  return add(a)
end
return w(41, print("side"))"#;
    let mut module = lower(src);
    baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("w(41"), "a dropping wrapper was rewritten:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "an argument evaluation was lost:\n{code}"
    );
}

#[test]
fn keeps_a_wrapper_that_reorders_its_arguments() {
    // The inner call does not pass the parameters in order, so replacing the
    // wrapper would change which value each callee parameter observes.
    let src = r#"local function sub(a, b)
  return a - b
end
local w = function(a, b)
  return sub(b, a)
end
return w(1, 2)"#;
    let mut module = lower(src);
    baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("w(1, 2)"), "a reordering wrapper was rewritten:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the rewrite changed the result:\n{code}"
    );
}

#[test]
fn keeps_a_wrapper_whose_callee_is_not_in_scope_at_the_site() {
    // The wrapper is returned from the function that defines the callee. The
    // outer site cannot name that local, so the wrapper call must stay.
    let src = r#"local function make()
  local function add(a, b)
    return a + b
  end
  local w = function(a, b)
    return add(a, b)
  end
  return w
end
local w = make()
return w(1, 2)"#;
    let mut module = lower(src);
    baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("w(1, 2)"), "an out-of-scope callee was named:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the rewrite changed the result:\n{code}"
    );
}

#[test]
fn keeps_a_recursive_forwarding_wrapper() {
    // The body forwards to the function itself: replacing its call by the same
    // call would remove no frame and never terminate the rewrite.
    let src = "local function w(a) return w(a) end return w(1)";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert_eq!(stats.sites, 0, "a self-forwarding wrapper was rewritten");
}

#[test]
fn inlines_an_invoked_closure_that_returns_a_multi_value_call() {
    // The closure adds no truncation of its own: 'return two()' passes both
    // values through, so replacing the call by 'two()' keeps the same count.
    let src = "local function two() return 1, 2 end local a, b = (function() return two() end)() return a + b";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("3"), "{sig}: {code}");
    assert!(!code.contains("function"), "a closure survived:\n{code}");
}

#[test]
fn keeps_an_invoked_closure_that_would_gain_an_error_origin() {
    // Indexing the call result names nothing; moving the local into that
    // position would name it in the failure message.
    let src = "local x = nil local y = (function() return x end)().k return y";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert_eq!(stats.sites, 0, "the closure in an origin position was inlined");
}

#[test]
fn keeps_an_invoked_closure_with_a_parameter_or_vararg() {
    // A parameter needs substitution and a vararg names a different list at
    // the call site, so neither may move.
    for src in [
        "local x = (function(v) return v end)(41) return x",
        "local x = (function(...) return ... end)(41) return x",
        "local x = (function() return 1, 2 end)() return x",
    ] {
        let mut module = lower(src);
        let stats = baka_transform::inline::run(&mut module);
        assert_eq!(stats.sites, 0, "a non-identity closure was inlined: {src}");
    }
}

#[test]
fn inlines_the_first_value_of_a_multi_return_helper() {
    // The helper also returns a decoy; the single local target truncates the
    // call, so only the first returned value reaches the assignment.
    let (code, sig) = check(
        "local function split(x) return x + 1, \"decoy\" end local a = split(41) return a",
    );
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("split("), "helper call survived: {code}");
}

#[test]
fn inlines_a_multi_return_helper_inside_a_parenthesised_call() {
    // Parentheses force one value even though the helper returns two.
    let (code, sig) = check("local function twice(x) return x * 2, 0 end return (twice(21))");
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("twice("), "helper call survived: {code}");
}

#[test]
fn inlines_a_multi_return_helper_whose_extra_value_is_a_parameter() {
    // A decoder commonly returns the value and the next position; the position
    // is discarded when only the value is assigned.
    let src = r#"local function step(value, pos) return value + 1, pos end
local v = step(41, 0)
return v"#;
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("step("), "helper call survived: {code}");
}

#[test]
fn expands_a_multi_return_helper_into_every_assignment_target() {
    // `local a, b = pair(5, 6)` expands the call, so both returned values must
    // replace both targets.
    let src = "local function pair(x, y) return x, y end local a, b = pair(5, 6) return a + b";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("11"), "{sig}: {code}");
    assert!(!code.contains("pair(5, 6)"), "the helper call survived:\n{code}");

    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(stats.sites, 1, "the expanded call was not inlined");
    assert!(code.contains("local a, b = 5, 6"), "values were not spliced:\n{code}");
}

#[test]
fn expands_a_multi_return_helper_in_a_return_list() {
    let src = "local function pair(x, y) return x, y end return pair(5, 6)";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the expanded call was not inlined");
    assert!(code.contains("return 5, 6"), "the return list was not spliced:\n{code}");
    assert!(!code.contains("pair(5, 6)"), "the helper call survived:\n{code}");
}

#[test]
fn expands_nested_multi_return_helpers_without_dropping_values() {
    // The outer helper returns `3, f()`. Only the final returned expression may
    // expand, so inlining the callback as a truncated value would lose its
    // second result.
    let src = "local function inner() return 1, 2 end local function outer(f) return 3, f() end local a, b, c = outer(inner) return a, b, c";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the outer call was not inlined");
    assert!(!code.contains("outer(inner)"), "the outer call survived:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "a nested return was dropped:\n{code}"
    );
    assert!(signature(&transformed).contains("[3, 1, 2]"), "{:?}", signature(&transformed));
}

#[test]
fn keeps_a_helper_call_whose_function_argument_may_be_nil() {
    // `f` is declared without a function value, so substituting it into the
    // helper's call target would replace `attempt to call a nil value (local
    // 'p')` with a message naming `f` or no name at all.
    let src = "local f\nlocal function call(p) return p() end\nprint(call(f))";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(stats.sites, 0, "the nil-capable call was inlined:\n{code}");
    assert!(code.contains("call(f)"), "{code}");
}

#[test]
fn expands_a_multi_return_helper_into_call_arguments() {
    let src = "local function pair(x, y) return x, y end print(pair(5, 6))";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the expanded call was not inlined");
    assert!(code.contains("print(5, 6)"), "the arguments were not spliced:\n{code}");
    assert!(!code.contains("pair(5, 6)"), "the helper call survived:\n{code}");
}

#[test]
fn expands_a_multi_return_helper_whose_extra_value_can_raise() {
    // In an expanding position no return is dropped, so the extra call is kept
    // and its side effect still happens.
    let src = r#"local function pair(x) return x + 1, print("side") end
local a, b = pair(41)
return a"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the expanded call was not inlined");
    assert!(code.contains("41 + 1, print(\"side\")"), "the extra value was dropped:\n{code}");
    assert!(!code.contains("pair(41)"), "the helper call survived:\n{code}");

    let (_code, sig) = check(src);
    assert!(sig.contains("42"), "the returned value changed: {sig}");
    assert!(sig.contains("side"), "the side effect was lost: {sig}");
}

#[test]
fn truncates_a_multi_return_helper_at_a_single_target() {
    let src = r#"local function split(x) return x + 1, "decoy" end
local a = split(41)
return a"#;
    let mut module = lower(src);
    baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("local a = 41 + 1"), "the first value was not used:\n{code}");
    assert!(!code.contains("= split("), "the helper call survived:\n{code}");
    assert!(
        !code.contains("local a = 41 + 1, "),
        "a truncated return was spliced into the assignment:\n{code}"
    );
}

#[test]
fn keeps_a_multi_return_helper_that_repeats_a_parameter() {
    // Splicing `x` into both returned expressions would duplicate the
    // argument's evaluation, so the helper is not expandable.
    let src = "local function pair(x) return x, x + 1 end local a, b = pair(5) return a + b";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert_eq!(stats.sites, 0, "a parameter was duplicated");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("pair(5)"), "the helper call was removed:\n{code}");
}

#[test]
fn keeps_a_helper_whose_captured_argument_changes_inside_the_body() {
    // `x` is captured by `bump`, so `cb()` can reassign it. Moving the read of
    // `x` into the helper body would observe the new value instead of the value
    // passed at the call.
    let src = r#"local x = 1
local function bump()
  x = 2
  return 7
end
local function add_late(a, cb)
  return cb() + a
end
return add_late(x, bump)"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(stats.sites, 0, "a captured argument moved across a write");
    assert!(code.contains("add_late(x, bump)"), "the helper call was removed:\n{code}");

    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the moved argument changed the result:\n{code}"
    );
    assert!(signature(&transformed).contains("8"), "{:?}", signature(&transformed));
}

#[test]
fn inlines_a_read_only_captured_local_argument() {
    // `get` captures x but never writes it, so moving the read of x into the
    // body still observes the same value.
    let src = r#"local x = 41
local function get()
  return x
end
local function add(a, cb)
  return cb() + a
end
return add(x, get)"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the helper call was not inlined");
    assert!(!code.contains("add(x, get)"), "the helper call survived:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "the moved argument changed the result:\n{code}"
    );
    assert!(signature(&transformed).contains("82"), "{:?}", signature(&transformed));
}

#[test]
fn keeps_a_multi_return_helper_whose_extra_value_can_raise() {
    // The dropped return evaluates print. Inlining would remove the side
    // effect, so the helper is not a candidate at all.
    let src = r#"local function pair(x) return x + 1, print("side") end
local a = pair(41)
return a"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert_eq!(stats.sites, 0, "a side-effecting extra return was dropped");
}

#[test]
fn keeps_a_multi_return_helper_whose_extra_value_is_an_index() {
    // Reading a field can invoke a metamethod, so the discarded return cannot
    // be removed even though its result is unused.
    let src = r#"local function pair(t, k) return 1, t[k] end
local a = pair({}, "x")
return a"#;
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    assert_eq!(stats.sites, 0, "a metamethod-capable extra return was dropped");
}

#[test]
fn keeps_a_statement_call_when_inlining_would_leave_a_bare_value() {
    // `g()` is a statement. Inlining its body would leave `42` alone on a line,
    // which is not Lua, so the call stays while its argument is still folded.
    let src = "local function f(x) return x + 1 end local function g() return 42 end g(f(0))";
    let mut module = lower(src);
    baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("f(0)"), "the argument was not inlined:\n{code}");
    assert!(code.contains("g("), "a bare value replaced the statement:\n{code}");
}

#[test]
fn collapses_a_statement_call_to_its_inner_call() {
    // A helper whose body returns a call can be inlined in statement position
    // because the replacement is still a call statement.
    let src = "local function f() return print(\"x\") end f() return 1";
    let mut module = lower(src);
    let stats = baka_transform::inline::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(stats.sites >= 1, "the statement call was not inlined");
    assert!(code.contains("print(\"x\")"), "the inner call was not exposed:\n{code}");
    assert!(!code.contains("\nf()"), "the statement call survived:\n{code}");
}

#[test]
fn folds_calls_through_a_stable_table_field_alias() {
    // The field of a constructor table that is never written, captured or used
    // as a value still names the closure stored in it.
    let code = deobfuscate_to_code(
        r#"local t = { f = function(x) return x + 1 end }
           local f = t.f
           sink(f(41))"#,
    );
    assert_eq!(code.trim(), "sink(42)", "table-field alias was not folded:\n{code}");
}

#[test]
fn folds_a_direct_call_through_a_stable_table_field() {
    // The module table is built by consecutive stores after an empty
    // constructor. The prefix is frozen before any other statement and every
    // read is a literal-key read, so the callee is the stored closure.
    let code = deobfuscate_to_code(
        r#"local M = {}
           M.f = function(x) return x + 1 end
           sink(M.f(41))"#,
    );
    assert_eq!(code.trim(), "sink(42)", "direct table-field call was not folded:\n{code}");
}

#[test]
fn folds_a_certified_field_beside_a_non_closure_field() {
    // Certification is per field: a sibling that holds a string or a number
    // cannot change what a literal-key read of the closure field returns.
    let code = deobfuscate_to_code(
        r#"local M = { tag = "text" }
           M.count = 0
           M.f = function(x) return x + 1 end
           sink(M.f(41))"#,
    );
    assert_eq!(code.trim(), "sink(42)", "a non-closure sibling blocked the fold:\n{code}");
}

#[test]
fn folds_a_stored_alias_through_a_construction_prefix() {
    let code = deobfuscate_to_code(
        r#"local M = {}
           M.f = function(x) return x + 1 end
           local f = M.f
           sink(f(41))"#,
    );
    assert_eq!(code.trim(), "sink(42)", "prefix-built alias was not folded:\n{code}");
}

#[test]
fn refuses_a_late_field_write_that_could_change_the_callee() {
    // The live read between the two stores ends the construction prefix. Both
    // closures run, so the last one may not be used to fold the call that
    // follows it even though it would return the same value here.
    let (code, sig) = check_evalcalls(
        r#"local M = {}
           M.f = function(x) return x + 1 end
           local n = M.f(40)
           M.f = function(x) return x * 2 end
           return n, M.f(41)"#,
    );
    assert_eq!(sig, "Completed|[41, 82]|[]", "wrong value: {sig}\n{code}");
    assert!(!code.contains("82"), "a late field write was folded away:\n{code}");
}

#[test]
fn refuses_a_call_through_a_reassigned_closure() {
    // Two definitions mean the binding may hold a different function at each
    // call. Folding every call through the last definition would rewrite the
    // earlier one to the wrong body.
    let (code, sig) = check(
        r#"local f = function(x) return x + 1 end
           print(f(41))
           f = function(x) return x * 10 end
           print(f(41))"#,
    );
    assert!(sig.contains("42"), "first call changed meaning: {sig}\n{code}");
    assert!(sig.contains("410"), "second call changed meaning: {sig}\n{code}");
}

#[test]
fn keeps_side_effects_when_binding_is_dead() {
    let src = "local t = {} local function bump() t.n = (t.n or 0) + 1 return t.n end local unused = bump() return t.n";
    let (_code, sig) = check(src);
    assert!(sig.contains("1"), "{sig}");
}

#[test]
fn removes_unreachable_after_return_in_nested_block() {
    let src = "do return 1 end return 2";
    let (code, sig) = check(src);
    assert!(sig.contains("1"), "{sig}: {code}");
    assert!(!code.contains("return 2"), "unreachable code kept: {code}");
}

#[test]
fn goto_label_protects_reachable_code() {
    let src = "local x = 1 goto skip x = 2 ::skip:: return x";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("1"), "{sig}: {code}");
    // The skipped store is unreachable and the jump now falls into its label,
    // so the whole goto/label pair folds away. What matters is the value.
    assert!(!code.contains("x = 2"), "unreachable store survived: {code}");
    assert!(code.contains("return 1") || code.contains("x"), "{code}");
}

#[test]
fn unflattens_literal_dispatcher() {
    let src = "\
local pc = 1
local out = \x22\x22
while true do
  if pc == 1 then out = out .. \x22a\x22 pc = 2
  elseif pc == 2 then out = out .. \x22b\x22 pc = 3
  elseif pc == 3 then out = out .. \x22c\x22 pc = 4
  elseif pc == 4 then break end
end
return out";
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while true"), "dispatcher survived:\n{code}");
    assert!(signature(&transformed).contains("abc"), "{:?}", signature(&transformed));
}

#[test]
fn unflattens_dispatcher_with_default_break() {
    let src = r#"local pc = 1
local out = ""
while true do
  if pc == 1 then out = out .. "a" pc = 3
  elseif pc == 3 then out = out .. "b" pc = 0
  else break
  end
end
return out"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while true"), "dispatcher survived:\n{code}");
    assert!(signature(&transformed).contains("ab"), "{:?}", signature(&transformed));
}

#[test]
fn unflattens_a_same_state_conditional_update() {
    // Every path of the trailing if stores the same next state. The branches
    // survive as one conditional effect and the trace continues with that
    // state. The first arm keeps both branches, the second has a then branch
    // that held only its store, so it is emitted behind the negated condition.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" else out = out .. "b" end
      pc = 2
    elseif pc == 2 then
      if flag then pc = 4 else out = out .. "c" pc = 4 end
    else
      break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    // Both branches are emitted, including the negated else-only one, while
    // the store-only branch contributes nothing but the final state.
    assert!(code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""), "{code}");
    assert!(code.contains("out = out .. \"c\""), "{code}");
}

#[test]
fn unflattens_a_conditional_update_with_work_only_in_the_then_branch() {
    // The mirror of the else-only shape: the else branch stores the next state
    // and does nothing else, so it is dropped and the then work keeps the
    // original condition.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else pc = 2 end
    elseif pc == 2 then
      if flag then pc = 3 else out = out .. "b" pc = 3 end
    else
      break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""), "{code}");
}

#[test]
fn unflattens_a_conditional_update_whose_condition_has_an_effect() {
    // The condition is a call with an observable effect; it has to survive in
    // the emitted branch exactly once, before the selected branch's work.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  local function test()
    out = out .. "!"
    return flag
  end
  while true do
    if pc == 1 then
      if test() then out = out .. "a" pc = 2 else out = out .. "b" pc = 2 end
    elseif pc == 2 then
      pc = 3
    else
      break
    end
  end
  return out
end
return go(true), go(false)"#;
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    let original = run(src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    // The returned values carry the condition's effect exactly once and in
    // front of the selected branch's work.
    let sig = signature(&transformed);
    assert!(sig.contains("\"!a\"") && sig.contains("\"!b\""), "{sig}");
}

#[test]
fn unflattens_a_conditional_update_that_only_stores_the_next_state() {
    // Both paths only store the same state. The condition may call a function
    // or raise, so it must survive; the nested choice keeps it in front of the
    // duplicated continuation and the dispatcher collapses.
    let src = r#"local function go()
  local pc = 1
  local log = ""
  local function mark()
    log = log .. "m"
    return true
  end
  while true do
    if pc == 1 then
      if mark() then pc = 2 else pc = 2 end
    elseif pc == 2 then
      return log
    end
  end
end
return go()"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the store-only conditional was not recovered:\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
    assert!(code.contains("mark()"), "condition was dropped:\n{code}");
    assert_eq!(
        code.matches("return log").count(),
        2,
        "the continuation was not emitted per path:\n{code}"
    );
}

#[test]
fn unflattens_a_same_state_conditional_update_in_a_cell_dispatcher() {
    let src = r#"local function go(flag)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    local s = state[1]
    if s == 1 then
      if flag then out = out .. "a" else out = out .. "b" end
      state[1] = 2
    elseif s == 2 then
      if flag then state[1] = 0 else out = out .. "c" state[1] = 0 end
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    // The conditional work survives and the cell stores are consumed.
    assert!(code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""), "{code}");
    assert!(code.contains("out = out .. \"c\""), "{code}");
}

#[test]
fn unflattens_a_conditional_fork_that_rejoins() {
    // The two paths of the update store different states, so each path reaches
    // a different block. Both blocks converge on state 4, so the branch is
    // emitted once with both paths and the shared continuation follows it.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 4
    elseif pc == 3 then out = out .. "d" pc = 4
    else out = out .. "e" break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""),
        "{code}"
    );
    assert!(
        code.contains("out = out .. \"c\"") && code.contains("out = out .. \"d\""),
        "{code}"
    );
    // The merge arm is emitted once, after the branch, not per path.
    assert_eq!(
        code.matches("out = out .. \"e\"").count(),
        1,
        "the shared continuation was duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ace") && sig.contains("bde"), "{sig}");
}


#[test]
fn unflattens_a_fork_whose_then_path_runs_past_the_merge() {
    // The then path visits states 2 and 3 before the shared state 4; the else
    // path jumps straight to 4. The trace must cut the then side at state 4 and
    // emit the shared arm once after the branch, never twice.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 5 end
    elseif pc == 2 then out = out .. "c" pc = 3
    elseif pc == 3 then out = out .. "d" pc = 4
    elseif pc == 5 then out = out .. "e" pc = 4
    elseif pc == 4 then out = out .. "f" pc = 6
    else break end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out = out .. \"f\"").count(),
        1,
        "the merge arm was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("acdf") && sig.contains("bef"), "{sig}");
}

#[test]
fn unflattens_a_fork_whose_else_path_runs_past_the_merge() {
    // The then path reaches the shared state 4 directly, the else path runs
    // through state 5 first. The then side of the emitted branch is empty, so
    // it is written behind the negated condition and the merge follows.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then pc = 4 else out = out .. "b" pc = 5 end
    elseif pc == 5 then out = out .. "e" pc = 4
    elseif pc == 4 then out = out .. "f" pc = 6
    else break end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        code.contains("not flag"),
        "the empty then side was not negated:\n{code}"
    );
    assert_eq!(
        code.matches("out = out .. \"f\"").count(),
        1,
        "the merge arm was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(
        sig.contains("\"f\", \"bef\""),
        "both calls must reach the merge once: {sig}"
    );
}
#[test]
fn unflattens_a_conditional_fork_that_exits_at_the_same_state() {
    // Both paths store the loop-exit state 0 after their own work, so the
    // branch is terminal and the recovered dispatcher ends with it.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 0
    elseif pc == 3 then out = out .. "d" pc = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""),
        "{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ac") && sig.contains("bd"), "{sig}");
}

#[test]
fn unflattens_a_conditional_fork_that_exits_at_different_states() {
    // The two paths stop the loop with different final states. Nothing reads
    // the state after the loop, so neither write-back is needed and the fork
    // becomes a plain branch.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc < 10 do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 10
    elseif pc == 3 then out = out .. "d" pc = 11
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        !code.contains("pc = 10") && !code.contains("pc = 11"),
        "a dead state write survived:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ac") && sig.contains("bd"), "{sig}");
}

#[test]
fn writes_the_exit_state_of_a_split_fork_that_is_read_afterwards() {
    // The same fork, but the state is returned: each side writes the value
    // the original loop left in it.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc < 10 do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 10
    elseif pc == 3 then out = out .. "d" pc = 11
    end
  end
  return out, pc
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        code.contains("pc = 10") && code.contains("pc = 11"),
        "each side must write its own exit state:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ac") && sig.contains("bd"), "{sig}");
}

#[test]
fn unflattens_a_while_true_dispatcher_with_a_leading_guard() {
    // The exit test runs before the dispatch, so it is the loop header even
    // though it is written as the first statement of the body.
    let src = r#"local function go(a)
  local pc = 1
  local r = a
  while true do
    if pc == 4 then break end
    if pc == 1 then r = r + 1 pc = 2
    elseif pc == 2 then r = r * 2 pc = 4
    end
  end
  return r
end
return go(7)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(!code.contains("pc == 4"), "the exit guard survived:\n{code}");
    assert!(signature(&transformed).contains("16"), "{code}");
}

#[test]
fn unflattens_a_nested_fork_that_exits_at_different_states() {
    // A path of the outer fork contains a second fork whose two sides stop
    // at different states. Nothing reads the state after the loop, so each
    // nested side simply leaves and the recovered branch ends there.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then
      if flag then out = out .. "c" pc = 4 else out = out .. "d" pc = 5 end
    elseif pc == 3 then out = out .. "e" pc = 4
    else break end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    // Both nested sides survive inside the outer branch.
    assert!(
        code.contains("out = out .. \"c\"") && code.contains("out = out .. \"d\""),
        "{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ac"), "{sig}");
    assert!(sig.contains("be"), "{sig}");
}

#[test]
fn unflattens_a_nested_fork_that_writes_different_final_states() {
    // The state is read after the loop, so a nested fork that leaves at two
    // different states writes each side's value inside its own branch, and
    // the other outer side writes its own final state.
    let src = r#"local function go(outer, inner)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if outer then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then
      if inner then out = out .. "c" pc = 4 else out = out .. "d" pc = 5 end
    elseif pc == 3 then out = out .. "e" pc = 4
    else break end
  end
  return out .. ":" .. pc
end
return go(true, true), go(true, false), go(false, true), go(false, false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    let sig = signature(&transformed);
    assert!(sig.contains("ac:4"), "{sig}");
    assert!(sig.contains("ad:5"), "{sig}");
    assert!(sig.contains("be:4"), "{sig}");
}

#[test]
fn unflattens_a_nested_self_cycle() {
    // The fork is met while following the outer fork's false path. One side
    // stores the state the fork was met in, so the arm and the test are the
    // dispatcher's own loop; the recovered branch repeats the arm until the
    // condition holds.
    let src = r#"local st = 1
local x = 0
local r = 3 + #_G
while st ~= 0 do
  if st == 1 then
    x = x + 1
    if x > 5 then st = 2 else st = 3 end
  elseif st == 2 then
    x = x + 10
    st = 0
  elseif st == 3 then
    x = x + 100
    if x > 500 then st = 0 else st = 3 end
  end
end
return x, r"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[501, 3]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("st ~= 0"), "the dispatcher survived:\n{code}");
    // The recovered loop is pure, so the fold turns it into its result. Look
    // at what the dispatcher pass emitted before the fold runs.
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the dispatcher was not recovered:\n{unflattened}");
    assert!(
        unflattened.contains("repeat") || unflattened.contains("while true"),
        "the cycle was not rebuilt as a loop:\n{unflattened}"
    );
}

#[test]
fn unflattens_a_nested_self_cycle_with_effects() {
    // The repeating side runs its own effect after the failed test and the
    // exiting side stores its state. The recovered loop keeps each effect on
    // its own path, so the arm's scope is not widened.
    let src = r#"local st = 1
local x = 0
local r = 3 + #_G
while st ~= 0 do
  if st == 1 then
    x = x + 1
    if x > 5 then st = 2 else st = 3 end
  elseif st == 2 then
    x = x + 10
    st = 0
  elseif st == 3 then
    x = x + 100
    if x <= 500 then
      x = x + 1
      st = 3
    else
      st = 0
    end
  end
end
return x, r"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[505, 3]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("st ~= 0"), "the dispatcher survived:\n{code}");
    assert!(code.contains("while true"), "the cycle was not rebuilt:\n{code}");
}

#[test]
fn unflattens_a_nested_fork_that_cycles_back_through_another_arm() {
    // Following the outer fork's true path reaches a second fork. Its
    // repeating side jumps to an arm whose work returns to the fork's own
    // state, so the second fork is a loop header and the visit is its lap
    // body. The other side stops the dispatcher; the code after the loop runs.
    let src = r#"local function go(a)
  local st = 1
  local x = 0
  local y = 0
  while st ~= 0 do
    if st == 1 then
      if a then st = 2 else st = 3 end
    elseif st == 2 then
      st = 4
    elseif st == 3 then
      st = 0
    elseif st == 4 then
      x = x + 1
      if x < 4 then st = 5 else st = 6 end
    elseif st == 5 then
      y = y + 10
      st = 4
    elseif st == 6 then
      st = 0
    end
  end
  return x, y
end
local a, b = go(true)
local c, d = go(false)
return a, b, c, d"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[4, 30, 0, 0]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("st ~= 0"), "the dispatcher survived:\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 1,
        "the dispatcher was not recovered:\n{unflattened}"
    );
    assert!(
        unflattened.contains("while x < 4"),
        "the nested cycle was not rebuilt:\n{unflattened}"
    );
}

#[test]
fn unflattens_a_nested_cycle_whose_leaving_side_returns() {
    // The same cycle as the Mercury state machine: the side that leaves the
    // fork's test returns from the enclosing function instead of stopping the
    // loop, so the rebuilt loop is followed by that return and the trace ends.
    let src = r#"local function go(a)
  local st = 1
  local x = 0
  local y = 0
  while st ~= 0 do
    if st == 1 then
      if a then st = 2 else st = 3 end
    elseif st == 2 then
      st = 4
    elseif st == 3 then
      st = 0
    elseif st == 4 then
      x = x + 1
      if x < 4 then st = 5 else st = 6 end
    elseif st == 5 then
      y = y + 10
      st = 4
    elseif st == 6 then
      return x, y + 100
    end
  end
  return x, y
end
local a, b = go(true)
local c, d = go(false)
return a, b, c, d"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[4, 130, 0, 0]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("st ~= 0"), "the dispatcher survived:\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 1,
        "the dispatcher was not recovered:\n{unflattened}"
    );
    assert!(
        unflattened.contains("return x, y + 100"),
        "the leaving side's return was not rebuilt:\n{unflattened}"
    );
}

#[test]
fn keeps_a_nested_cycle_whose_back_path_meets_another_fork() {
    // The chain from the fork's repeating side meets a second two-way choice
    // before it can return to the fork, so a lap is not a fixed sequence of
    // arms and the flattened dispatcher stays.
    let src = r#"local st = 1
local x = 0
while st ~= 0 do
  if st == 1 then
    x = x + 1
    if x < 5 then st = 2 else st = 9 end
  elseif st == 2 then
    st = 3
  elseif st == 3 then
    if x < 2 then st = 4 else st = 8 end
  elseif st == 4 then
    x = x + 1
    if x == 2 then st = 3 else st = 5 end
  elseif st == 5 then
    st = 2
  elseif st == 8 then
    st = 0
  elseif st == 9 then
    st = 0
  end
end
return x"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "the dispatcher was recovered:\n{code}");
    assert!(code.contains("while st ~= 0"), "the loop was removed:\n{code}");
}

#[test]
fn unflattens_a_cell_nested_self_cycle() {
    // The same cycle with the state held in a fresh table cell: every read of
    // the cell inside the rebuilt loop is the literal the visit carried, and
    // nothing reads the cell after the loop.
    let src = r#"local function go()
  local state = { 1 }
  local x = 0
  while state[1] ~= 0 do
    if state[1] == 1 then
      x = x + 1
      if x > 5 then state[1] = 2 else state[1] = 3 end
    elseif state[1] == 2 then
      x = x + 10
      state[1] = 0
    elseif state[1] == 3 then
      x = x + 100
      if x > 500 then state[1] = 0 else state[1] = 3 end
    end
  end
  return x
end
return go()"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[501]|[]", "wrong result: {sig}\n{code}");
    assert!(
        !code.contains("state[1] == ") && !code.contains("state[1] ~= "),
        "the dispatcher survived:\n{code}"
    );
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the dispatcher was not recovered:\n{unflattened}");
    assert!(
        unflattened.contains("repeat") || unflattened.contains("while true"),
        "the cycle was not rebuilt as a loop:\n{unflattened}"
    );
}

#[test]
fn unflattens_a_nested_self_cycle_whose_arm_declares_a_local() {
    // The arm's local is hoisted before the loop and assigned on every lap,
    // so a binding the visit's prefix declared keeps its scope for a later
    // arm. The recovered loop is pure and the fold removes it, so inspect the
    // pass output.
    let src = r#"local st = 1
local x = 0
while st ~= 0 do
  if st == 1 then
    x = x + 1
    if x > 5 then st = 2 else st = 3 end
  elseif st == 2 then
    x = x + 10
    st = 0
  elseif st == 3 then
    local step = 100
    x = x + step
    if x > 500 then st = 0 else st = 3 end
  end
end
return x"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[501]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a declaring arm was refused:\n{unflattened}");
    assert!(
        !unflattened.contains("st == "),
        "the dispatcher survived:\n{unflattened}"
    );
    assert!(
        unflattened.contains("local step"),
        "the declaration was dropped:\n{unflattened}"
    );
    assert!(
        unflattened.contains("repeat") || unflattened.contains("while true"),
        "the cycle was not rebuilt as a loop:\n{unflattened}"
    );
}

#[test]
fn keeps_a_nested_self_cycle_whose_nested_block_declares_a_local() {
    // A declaration in a nested block cannot leave that block, so the arm
    // cannot be moved into the loop without widening its scope.
    let src = r#"local st = 1
local x = 0
while st ~= 0 do
  if st == 1 then
    x = x + 1
    if x > 5 then st = 2 else st = 3 end
  elseif st == 2 then
    x = x + 10
    st = 0
  elseif st == 3 then
    do local step = 100; x = x + step end
    if x > 500 then st = 0 else st = 3 end
  end
end
return x"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a nested declaration was accepted:\n{code}");
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
    assert!(code.contains("local step"), "the declaration was dropped:\n{code}");
}

#[test]
fn keeps_a_nested_self_cycle_whose_hoisted_binding_crosses_a_merge() {
    // The hoisted binding lives inside the branch this path becomes, but the
    // merge arm is emitted by the enclosing trace after that branch, so the
    // binding would no longer be in scope there.
    let src = r#"local st = 1
local x = 0
while st ~= 0 do
  if st == 1 then
    if x > 5 then st = 2 else st = 3 end
  elseif st == 2 then
    x = x + 10
    st = 4
  elseif st == 3 then
    local step = 100
    x = x + step
    if x > 500 then st = 4 else st = 3 end
  elseif st == 4 then
    st = 0
  end
end
return x"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 0,
        "a hoisted binding crossed the merge:\n{code}"
    );
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
    assert!(code.contains("local step"), "the declaration was dropped:\n{code}");
}

#[test]
fn unflattens_a_fork_whose_path_reaches_a_second_fork() {
    // The outer fork's true path runs a second two-way choice. Both inner
    // paths rejoin at state 7, so the inner choice is emitted as a nested
    // branch and the shared tail runs once after it.
    let src = r#"local function go(flag, inner)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then
      if inner then out = out .. "c" pc = 4 else out = out .. "d" pc = 5 end
    elseif pc == 3 then out = out .. "e" pc = 6
    elseif pc == 4 then out = out .. "f" pc = 7
    elseif pc == 5 then out = out .. "g" pc = 7
    elseif pc == 6 then out = out .. "h" pc = 7
    elseif pc == 7 then out = out .. "z" pc = 8
    else break end
  end
  return out
end
return go(true, true), go(true, false), go(false, true)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    // Both outer paths rejoin at state 7, and the nested branch already
    // rejoins there, so the shared tail is emitted once after the outer
    // branch instead of inside either side.
    assert_eq!(
        code.matches("out = out .. \"z\"").count(),
        1,
        "the shared tail was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("acfz"), "{sig}");
    assert!(sig.contains("adgz"), "{sig}");
    assert!(sig.contains("behz"), "{sig}");
}

#[test]
fn unflattens_a_fork_whose_else_path_reaches_a_second_fork() {
    // The mirror image of the previous test: the second choice is met on the
    // outer else path, and both of its sides rejoin at state 7, which the
    // outer then path also visits. State 7 is therefore an outer stop state
    // while the nested fork is traced; it must not be recorded as emitted by
    // the nested path, or the main trace refuses the merge it already emits.
    let src = r#"local function go(flag, inner)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 6
    elseif pc == 3 then
      if inner then out = out .. "d" pc = 4 else out = out .. "e" pc = 5 end
    elseif pc == 4 then out = out .. "f" pc = 7
    elseif pc == 5 then out = out .. "g" pc = 7
    elseif pc == 6 then out = out .. "h" pc = 7
    elseif pc == 7 then out = out .. "z" pc = 8
    else break end
  end
  return out
end
return go(true, false), go(false, true), go(false, false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out = out .. \"z\"").count(),
        1,
        "the shared tail was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("achz"), "{sig}");
    assert!(sig.contains("bdfz"), "{sig}");
    assert!(sig.contains("begz"), "{sig}");
}

#[test]
fn unflattens_a_cell_fork_whose_path_reaches_a_second_fork() {
    // The same nested choice with the state held in a fresh table cell.
    let src = r#"local function go(flag, inner)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    if state[1] == 1 then
      if flag then out = out .. "a" state[1] = 2 else out = out .. "b" state[1] = 3 end
    elseif state[1] == 2 then
      if inner then out = out .. "c" state[1] = 4 else out = out .. "d" state[1] = 5 end
    elseif state[1] == 3 then out = out .. "e" state[1] = 6
    elseif state[1] == 4 then out = out .. "f" state[1] = 7
    elseif state[1] == 5 then out = out .. "g" state[1] = 7
    elseif state[1] == 6 then out = out .. "h" state[1] = 7
    elseif state[1] == 7 then out = out .. "z" state[1] = 0
    end
  end
  return out
end
return go(true, true), go(true, false), go(false, true)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    let sig = signature(&transformed);
    assert!(sig.contains("acfz"), "{sig}");
    assert!(sig.contains("adgz"), "{sig}");
    assert!(sig.contains("behz"), "{sig}");
}

#[test]
fn unflattens_a_fork_that_returns_from_one_side() {
    // The false side leaves the enclosing function after its own effect, so
    // it is emitted inside the branch; the true side stores the next state
    // and the trace continues there.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      out = out .. "a"
      if flag then pc = 2 else out = out .. "x" return out end
    elseif pc == 2 then
      out = out .. "b"
      pc = 3
    elseif pc == 3 then
      break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out = out .. \"x\"").count(),
        1,
        "the returning effect was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ab"), "{sig}");
    assert!(sig.contains("ax"), "{sig}");
}

#[test]
fn unflattens_a_fork_whose_other_side_returns() {
    // The same fork with the store on the `else` side and the return on the
    // `then` side: the store side continues the trace either way.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      out = out .. "a"
      if flag then out = out .. "x" return out else pc = 2 end
    elseif pc == 2 then
      out = out .. "b"
      pc = 3
    elseif pc == 3 then
      break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out = out .. \"x\"").count(),
        1,
        "the returning effect was dropped or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ab"), "{sig}");
    assert!(sig.contains("ax"), "{sig}");
}

#[test]
fn unflattens_a_cell_fork_that_returns_from_one_side() {
    let src = r#"local function go(flag)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    if state[1] == 1 then
      out = out .. "a"
      if flag then state[1] = 2 else return out .. "x" end
    elseif state[1] == 2 then
      out = out .. "b"
      state[1] = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    let sig = signature(&transformed);
    assert!(sig.contains("ab"), "{sig}");
    assert!(sig.contains("ax"), "{sig}");
}

#[test]
fn unflattens_a_fork_where_both_sides_return() {
    // Neither side stores a next state, but every path of the arm leaves the
    // function, so the dispatcher is a single visit that ends at the fork. The
    // fork is kept and the loop disappears.
    let src = r#"local function go(flag)
  local pc = 1
  while true do
    if pc == 1 then
      if flag then return "a" else return "b" end
    end
  end
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a returning fork was not recovered: {code}");
    assert!(!code.contains("while"), "dispatcher survived: {code}");
    assert!(code.contains("return \"a\""), "{code}");
}

#[test]
fn unflattens_a_returning_fork_on_a_fork_path() {
    // The outer fork's true path reaches an arm whose own trailing `if`
    // returns on one side and stores the next state on the other. The return
    // stays on its side of the branch and the path continues from the stored
    // state, so the dispatcher is recovered instead of being kept whole.
    let src = r#"local function go(flag, ret)
  local pc = 1
  local out = ""
  while true do
    if pc == 1 then
      if flag then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then
      if ret then pc = 4 else out = out .. "x" return out end
    elseif pc == 3 then out = out .. "c" pc = 5
    elseif pc == 4 then out = out .. "d" pc = 5
    elseif pc == 5 then break end
  end
  return out
end
return go(true, true), go(true, false), go(false, true)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out .. \"x\"").count(),
        1,
        "the returning effect was dropped or duplicated:\n{code}"
    );
}

#[test]
fn keeps_a_returning_fork_that_stores_a_visited_state() {
    // The storing side of a returning fork re-enters the state the trace was
    // already at. The lap would have to be rebuilt around a path that belongs
    // to the enclosing trace, which this pass does not place, so the whole
    // dispatcher is kept.
    let src = r#"local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then
    if acc < 2 then state = 2 else state = 9 end
  elseif state == 2 then
    if acc > 5 then return 99 else state = 1 end
  else
    return -1
  end
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a returning fork was linearised: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn unflattens_a_lap_that_ends_through_a_return_fork() {
    // A path reaches an arm whose trailing `if` returns on one side and stores
    // a state this path already visited on the other. The region from that
    // visit is one lap and the return is its only exit, so it becomes a
    // `while true` instead of keeping the dispatcher.
    let src = r#"local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then
    if acc < 2 then state = 2 else state = 9 end
  elseif state == 2 then
    acc = acc + 1
    state = 3
  elseif state == 3 then
    if acc >= 3 then return acc else state = 2 end
  else
    return -1
  end
end
return acc"#;
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the lap was not recovered:\n{unflattened}");
    assert!(
        unflattened.contains("while true"),
        "the lap is not a loop:\n{unflattened}"
    );
    assert!(
        !unflattened.contains("state =="),
        "the dispatcher survived:\n{unflattened}"
    );
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[3]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn unflattens_a_cell_returning_fork_on_a_fork_path() {
    // The cell form of the same rule: a returning fork met on a fork path is
    // emitted where the original evaluated it and the path continues from the
    // state its storing side reaches.
    let src = r#"local function go(flag, ret)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    if state[1] == 1 then
      out = out .. "a"
      if flag then state[1] = 2 else state[1] = 3 end
    elseif state[1] == 2 then
      out = out .. "b"
      if ret then state[1] = 4 else return out .. "x" end
    elseif state[1] == 3 then
      out = out .. "c"
      state[1] = 5
    elseif state[1] == 4 then
      out = out .. "d"
      state[1] = 5
    elseif state[1] == 5 then
      break
    end
  end
  return out
end
return go(true, true), go(true, false), go(false, true)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("out .. \"x\"").count(),
        1,
        "the returning effect was dropped or duplicated:\n{code}"
    );
}

#[test]
fn unflattens_a_conditional_fork_with_a_condition_effect() {
    // The fork condition calls a function with an observable effect. The
    // condition has to appear once in the emitted branch, before the selected
    // path's work.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  local function test()
    out = out .. "!"
    return flag
  end
  while true do
    if pc == 1 then
      if test() then out = out .. "a" pc = 2 else out = out .. "b" pc = 3 end
    elseif pc == 2 then out = out .. "c" pc = 4
    elseif pc == 3 then out = out .. "d" pc = 4
    else break end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(
        code.matches("test() then").count(),
        1,
        "the condition was lost or duplicated:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("!ac") && sig.contains("!bd"), "{sig}");
}

#[test]
fn unflattens_a_fork_whose_target_is_the_and_or_idiom() {
    // Lua binds `and` tighter than `or`, so `not flag and 2 or 3` parses as
    // `(not flag and 2) or 3`. With a truthy `then` literal it selects
    // between two states exactly like the two-arm branch, and the condition
    // still runs once in the branch header.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if pc == 1 then
      out = out .. "a"
      pc = not flag and 2 or 3
    elseif pc == 2 then
      out = out .. "b"
      pc = 0
    elseif pc == 3 then
      out = out .. "c"
      pc = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    // The unflatten pass runs alone, so the parameter cannot be folded and the
    // fork reader is the only thing that can remove the loop.
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the and-or fork was not recovered:\n{code}");
    assert!(!code.contains("while"), "logical fork survived:\n{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
}

#[test]
fn unflattens_a_cell_fork_whose_target_is_the_and_or_idiom() {
    let src = r#"local function go(flag)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    if state[1] == 1 then
      out = out .. "a"
      state[1] = not flag and 2 or 3
    elseif state[1] == 2 then
      out = out .. "b"
      state[1] = 0
    elseif state[1] == 3 then
      out = out .. "c"
      state[1] = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the and-or cell fork was not recovered:\n{code}");
    assert!(!code.contains("while"), "logical cell fork survived:\n{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
}

#[test]
fn unflattens_a_fork_where_one_side_rejoins_at_the_other_target() {
    // A range-tree arm forks on a runtime value: the taken side runs the init
    // arm and lands on the other side's target. The branch keeps only the
    // work before that target, and the shared arm runs once after it.
    let src = r#"local function go(flag)
  local K = flag
  local c2 = 150
  local out = ""
  while c2 ~= 134 do
    if c2 <= 150 then
      c2 = not K and 161 or 164
    else
      if c2 <= 161 then
        out = out .. "i"
        K = true
        c2 = 164
      else
        out = out .. "w"
        c2 = 134
      end
    end
  end
  return out, K
end
return go(false), go(true)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the rejoining fork was refused:\n{code}");
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
}

#[test]
fn keeps_a_fork_whose_and_or_target_is_not_a_truthy_literal() {
    // `flag and false or 3` always yields 3, so the expression is not a
    // two-target fork; treating the falsy middle value as one would change
    // the state on the truthy path.
    let src = r#"local flag = false
local pc = 1
while pc ~= 0 do
  if pc == 1 then
    pc = flag and false or 3
  else
    pc = 0
  end
end
return pc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a falsy and-or target was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn unflattens_a_conditional_fork_in_a_cell_dispatcher() {
    let src = r#"local function go(flag)
  local state = { 1 }
  local out = ""
  while true do
    local s = state[1]
    if s == 1 then
      if flag then out = out .. "a" state[1] = 2 else out = out .. "b" state[1] = 3 end
    elseif s == 2 then out = out .. "c" state[1] = 4
    elseif s == 3 then out = out .. "d" state[1] = 4
    else out = out .. "e" break
    end
  end
  return out
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(
        code.contains("out = out .. \"a\"") && code.contains("out = out .. \"b\""),
        "{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("ace") && sig.contains("bde"), "{sig}");
}

#[test]
fn unflattens_a_conditional_update_that_leaves_the_dispatcher() {
    // One path returns from the enclosing function while the other continues
    // the loop; the return stays on its side of the branch. The next arm's
    // same-state update sends both leaves to the break, which a choice leaf
    // may now stop at, so the dispatcher disappears.
    let src = r#"local function go(flag)
  local pc = 1
  while true do
    if pc == 1 then
      if flag then return "early" else pc = 2 end
    elseif pc == 2 then
      if flag then pc = 3 else pc = 3 end
    else
      break
    end
  end
  return "late"
end
return go(true), go(false)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&transformed),
        signature(&original),
        "semantic mismatch"
    );
    assert_eq!(stats.dispatchers, 1, "the dispatcher was kept");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher was unflattened:\n{code}");
    assert!(
        code.contains("return \"early\"") && code.contains("return \"late\""),
        "a return was dropped:\n{code}"
    );
}

#[test]
fn folds_a_truncated_multi_return_call() {
    let src = r#"local function pair()
  return 1, 2
end
local a = (pair())
print(a)
return a"#;
    let (code, _sig) = check_passes(src);
    assert!(!code.contains("pair("), "truncated call was not folded:\n{code}");
    assert!(code.contains("print(1)"), "folded value is wrong:\n{code}");
    assert!(code.contains("return 1"), "returned value is wrong:\n{code}");
}

#[test]
fn keeps_a_guarded_early_return_inside_an_arm() {
    // A `return` that leaves the function before the arm's state store runs at
    // the same trace position after the loop is removed, so the trace keeps it
    // verbatim instead of refusing the dispatcher.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc ~= 3 do
    if pc <= 1 then
      if flag then return "early" end
      out = out .. "a"
      pc = 2
    else
      pc = 3
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a guarded return blocked the trace: {code}");
    assert!(!code.contains("while"), "dispatcher was not unflattened: {code}");
    assert!(
        code.contains("return \"early\""),
        "the early return was dropped: {code}"
    );
    assert!(
        code.contains("out = out .. \"a\""),
        "the arm's work was dropped: {code}"
    );
}

#[test]
fn keeps_a_resolved_guard_return_printable_without_dead_code_elimination() {
    // A redundant `if state == <known>` guard around a return is resolved into
    // the arm, but the arm still has statements after it (the original guard
    // made them unreachable on that path). Splicing the return to the arm's
    // top level leaves a statement after a return, which does not parse until
    // dead-code elimination removes the tail. The resolved body must stay in
    // its own block so the printed program parses with dead_code disabled.
    let sources = [
        r#"local function go()
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if pc == 1 then
      if pc == 1 then return "early" end
      out = out .. "a"
      pc = 2
    elseif pc == 2 then
      pc = 0
    end
  end
  return out
end
return go()"#,
        r#"local function go()
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if pc == 1 then
      do
        if pc == 1 then return "early" end
      end
      out = out .. "a"
      pc = 2
    elseif pc == 2 then
      pc = 0
    end
  end
  return out
end
return go()"#,
    ];
    for src in sources {
        let mut module = lower(src);
        let config = TransformConfig {
            whole_program: false,
            closed_region: false,
            dead_code: false,
            ..TransformConfig::default()
        };
        let report = transform(&mut module, &config);
        assert_eq!(
            report.unflattened_dispatchers, 1,
            "the dispatcher was not recovered: {report:?}"
        );
        let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
        let chunk = match parse(&code) {
            Ok(chunk) => chunk,
            Err(error) => panic!("printed output does not parse: {error}\n{code}"),
        };
        let printed = lower_chunk(&chunk).expect("lower printed output");
        assert_eq!(
            signature(&run(src)),
            signature(&execute_module(&printed, &code, &RuntimeConfig::default())),
            "the resolved guard changed behaviour:\n{code}"
        );
    }
}

#[test]
fn keeps_a_guarded_early_return_inside_a_cell_arm() {
    // The snapshot read is substituted with the literal cell value the visit
    // carried, so the early return cannot observe a stale state.
    let src = r#"local function go(flag)
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    local s = state[1]
    if s <= 1 then
      if flag then return s end
      out = out .. "a"
      state[1] = 2
    else
      state[1] = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a guarded return blocked the cell trace: {code}");
    assert!(
        !code.contains("while"),
        "cell dispatcher was not unflattened: {code}"
    );
    assert!(
        code.contains("return 1"),
        "the early return kept a stale state read: {code}"
    );
    assert!(
        !code.contains("local s ="),
        "the snapshot local survived: {code}"
    );
}

#[test]
fn unflattens_a_cell_arm_that_returns_from_a_later_state() {
    // The return is reached with state 2, after the arm for state 1 already
    // ran. The printed program must keep both effects and stop at the return.
    let src = r#"local function go()
  local state = { 1 }
  local out = ""
  while state[1] ~= 0 do
    local s = state[1]
    if s == 1 then
      out = out .. "a"
      state[1] = 2
    elseif s == 2 then
      out = out .. "b"
      return out .. "!"
    else
      state[1] = 0
    end
  end
  return out
end
return go()"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "returning cell arm survived:\n{code}");
    assert!(sig.contains(r#""ab!""#), "wrong result: {sig}");
}

#[test]
fn keeps_a_guarded_return_that_reads_a_later_state() {
    // The return observes the state of the visit it runs in, not the entry
    // state, so the substitution has to use the state the trace carried into
    // the arm. The whole pipeline executes the printed result.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc ~= 4 do
    if pc == 1 then
      out = out .. "a"
      pc = 2
    elseif pc == 2 then
      if flag then return pc end
      out = out .. "b"
      pc = 4
    else
      pc = 4
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher remains:\n{code}");
    assert!(sig.contains(r#"2, "ab""#), "wrong result: {sig}");
}

#[test]
fn keeps_a_guard_scope_when_its_update_reads_a_local() {
    // The store sits in a do block that declares `tag`, and the consumed
    // update reads it. The trace would print the call after the block, where
    // `tag` is out of scope, so the dispatcher has to stay.
    let src = r#"PREFIX = "x"
local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  end
  out = out .. tag
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then
    do
      local tag = PREFIX .. "a"
      s = step(s, tag)
    end
  elseif s == 2 then
    s = 0
  end
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "the update escaped the guard scope: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
    assert!(
        signature(&run(&code)).contains(r#""xa", 0"#),
        "the preserved program changed behaviour: {code}"
    );
}

#[test]
fn unflattens_a_guard_update_that_reads_a_local_in_its_arm() {
    // The guard resolves into the arm's own block, so the local `tag` and the
    // update that reads it are printed at the same level and the scope holds.
    let src = r#"PREFIX = "x"
local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  end
  out = out .. tag
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then
    if s == 1 then
      local tag = PREFIX .. "a"
      s = step(s, tag)
    end
  elseif s == 2 then
    s = 0
  end
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the guard arm was not recovered:\n{code}");
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
}

#[test]
fn stops_at_a_returning_default_arm() {
    // The default arm is reached from a later state and leaves the function,
    // so the trace must stop there instead of looking for another store.
    let src = r#"local function go()
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if pc == 1 then
      out = out .. "a"
      pc = 2
    else
      return "fallback"
    end
  end
  return out
end
return go()"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a returning default arm blocked the trace: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    assert!(code.contains("return \"fallback\""), "the default return was dropped: {code}");
}

#[test]
fn keeps_a_guarded_return_in_a_tree_prefix() {
    // Statements before the first state test run once per visit. A guarded
    // return there must stay in front of the selected leaf.
    let src = r#"local function go(flag)
  local pc = 1
  local out = ""
  while pc ~= 0 do
    if flag then return "pre" end
    if pc <= 2 then
      out = out .. "a"
      pc = 3
    else
      pc = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "a tree prefix blocked the trace: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    assert!(code.contains("return \"pre\""), "the prefix return was dropped: {code}");
    assert!(
        signature(&run(&code)).contains(r#""pre", "a""#),
        "the recovered prefix changed the program: {code}"
    );
}
#[test]
fn refuses_a_guarded_break_inside_an_arm() {
    // A break would bind to the loop that no longer exists after recovery.
    let src = r#"local function go(flag)
  local pc = 1
  while pc ~= 3 do
    if pc <= 1 then
      if flag then break end
      pc = 2
    else
      pc = 3
    end
  end
  return "done"
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a guarded break was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn expands_a_trailing_multi_return_call() {
    let src = r#"local function pair()
  return 1, 2
end
local a, b = pair()
print(a, b)
return a, b"#;
    let (code, _sig) = check_passes(src);
    assert!(!code.contains("pair("), "trailing call was not expanded:\n{code}");
    assert!(code.contains("print(1, 2)"), "values were not expanded:\n{code}");
    assert!(code.contains("return 1, 2"), "returned values are wrong:\n{code}");
}

#[test]
fn inlines_a_multi_return_helper_with_a_runtime_argument() {
    // The argument is a local, so it cannot raise when it moves to the returned
    // expressions. The unknown global is read before the inlined values.
    let src = r#"local function pair(n)
  return n, 1
end
local n = UNKNOWN
local a, b = pair(n)
return a, b"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("pair("), "the helper call was not inlined:\n{code}");
    assert!(sig.contains("nil"), "{sig}");
}

#[test]
fn expands_a_multi_return_call_in_the_last_argument() {
    let src = r#"local function pair()
  return 1, 2
end
local function add(a, b)
  return a + b
end
local sum = add(0, pair())
print(sum)
return sum"#;
    let (code, _sig) = check_passes(src);
    assert!(!code.contains("pair("), "argument call was not expanded:\n{code}");
    assert!(!code.contains("add("), "outer call was not folded:\n{code}");
    assert!(code.contains("print(1)"), "folded sum is wrong:\n{code}");
}

#[test]
fn expands_a_multi_return_call_in_the_last_table_field() {
    let src = r#"local function pair()
  return 1, 2
end
local t = { 0, pair() }
local sum = t[1] + t[2] + t[3]
print(sum)
return sum"#;
    let (code, _sig) = check_passes(src);
    assert!(!code.contains("pair("), "table field call was not expanded:\n{code}");
    assert!(code.contains("print(3)"), "folded table value is wrong:\n{code}");
}

#[test]
fn unflattens_two_dispatchers_sharing_a_state_local() {
    let src = r#"local pc = 1
local out = {}
while true do
  if pc == 1 then out[#out + 1] = "a" pc = 2
  elseif pc == 2 then out[#out + 1] = "b" pc = 3
  elseif pc == 3 then break end
end
pc = 1
while true do
  if pc == 1 then out[#out + 1] = "c" pc = 2
  elseif pc == 2 then out[#out + 1] = "d" pc = 3
  elseif pc == 3 then break end
end
return table.concat(out)"#;
    let (code, sig) = check_passes(src);
    assert_eq!(code.matches("while").count(), 0, "dispatchers remain:\n{code}");
    assert!(sig.contains("\"abcd\""), "wrong result: {sig}");
}

#[test]
fn unflattens_two_dispatchers_sharing_a_state_table() {
    let src = r#"local pc = { 1 }
local out = {}
while true do
  local s = pc[1]
  if s == 1 then out[#out + 1] = "a" pc[1] = 2
  elseif s == 2 then out[#out + 1] = "b" pc[1] = 3
  elseif s == 3 then break end
end
pc[1] = 1
while true do
  local s = pc[1]
  if s == 1 then out[#out + 1] = "c" pc[1] = 2
  elseif s == 2 then out[#out + 1] = "d" pc[1] = 3
  elseif s == 3 then break end
end
return table.concat(out)"#;
    let (code, sig) = check_passes(src);
    assert_eq!(code.matches("while").count(), 0, "dispatchers remain:\n{code}");
    assert!(sig.contains("\"abcd\""), "wrong result: {sig}");
}

#[test]
fn keeps_the_final_state_of_a_recovered_dispatcher() {
    let src = r#"local pc = 1
local out = ""
while true do
  if pc == 1 then out = out .. "a" pc = 2
  elseif pc == 2 then out = out .. "b" pc = 5
  elseif pc == 5 then break end
end
return out, pc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(code.matches("while").count(), 0, "dispatcher remains:\n{code}");
    assert!(sig.contains("\"ab\""), "wrong text: {sig}");
    assert!(sig.contains("\"ab\", 5"), "final state is wrong: {sig}");
}

#[test]
fn unflattens_a_dispatcher_through_an_effectful_transition_helper() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  elseif s == 2 then
    out = out .. "b"
    return 0
  end
  return 0
end
local s = 1
while s ~= 0 do
  s = step(s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    // The helper still runs once per state; only the loop is gone.
    assert_eq!(code.matches("= step(").count(), 2, "helper calls lost: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""ab", 0"#), "wrong result: {sig}");
}

#[test]
fn uses_an_effectful_helper_as_a_shared_update() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "A"
    return 2
  elseif s == 2 then
    out = out .. "B"
    return 0
  end
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then out = out .. "1"
  elseif s == 2 then out = out .. "2" end
  s = step(s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""1A2B", 0"#), "wrong result: {sig}");
}

#[test]
fn uses_an_effect_helper_else_arm_instead_of_its_dead_tail() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  else
    out = out .. "z"
    return 0
  end
  return missing_global
end
local s = 1
local hits = 0
while s ~= 0 do
  if s == 1 then hits = hits + 1
  elseif s == 2 then hits = hits + 10 end
  s = step(s)
end
return out, hits, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""az""#), "wrong text: {sig}");
    assert!(sig.contains("11"), "wrong hits: {sig}");
    assert!(sig.contains(r#""az", 11, 0"#), "wrong result: {sig}");
}

#[test]
fn keeps_an_effect_helper_with_a_nested_return() {
    // The trace decides the next state from the literal the helper returns, so
    // a conditional return nested in an earlier effect statement would let the
    // real return differ from the literal the trace assumed.
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    if out == "" then
      out = out .. "!"
      return 7
    end
    return 2
  elseif s == 7 then
    out = out .. "sev"
    return 0
  end
  return 0
end
local s = 1
while s ~= 0 do
  s = step(s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a nested helper return was accepted: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
}

#[test]
fn uses_an_effect_helper_else_that_falls_through_to_its_tail() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  else
    out = out .. "e"
  end
  return 0
end
local s = 1
local hits = 0
while s ~= 0 do
  if s == 1 then hits = hits + 1
  elseif s == 2 then hits = hits + 10 end
  s = step(s)
end
return out, hits, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""ae", 11, 0"#), "wrong result: {sig}");
}

#[test]
fn unflattens_a_dispatcher_through_a_multi_return_effect_helper() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2, "unused"
  elseif s == 2 then
    out = out .. "b"
    return 0, out
  end
  return 0, nil
end
local s = 1
while s ~= 0 do
  s = step(s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""ab", 0"#), "wrong result: {sig}");
}

#[test]
fn unflattens_a_dispatcher_through_an_effect_helper_with_extra_arguments() {
    let src = r#"local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  end
  out = out .. tag
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then out = out .. "1"
  elseif s == 2 then out = out .. "2" end
  s = step(s, "x")
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""1x2x", 0"#), "wrong result: {sig}");
}

#[test]
fn refuses_an_effect_helper_whose_extra_argument_reads_the_state() {
    // The helper call is preserved outside the loop with the state argument
    // turned into a literal. An extra argument still reading the state would
    // observe whatever value the recovered code happens to carry there
    // instead of the value the visit had, so the call (and the dispatcher) is
    // refused. A non-state extra argument in the same position is accepted by
    // the preceding test.
    let src = r#"local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  end
  out = out .. tag
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then out = out .. "1"
  elseif s == 2 then out = out .. "2" end
  s = step(s, s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a state-reading extra argument was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
    assert!(
        signature(&run(&code)).contains(r#""1122", 0"#),
        "the refusal changed the program: {code}"
    );
}

#[test]
fn unflattens_a_fork_whose_target_is_an_effect_helper() {
    // One fork branch stores the literal returned by a helper that also does
    // work. The call must run inside that branch, after its effects and before
    // the target arm, exactly where the original store evaluated it.
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  end
  out = out .. "b"
  return 0
end
local pc = 1
while pc ~= 0 do
  if pc == 1 then
    out = out .. "1"
    if out ~= "" then pc = step(pc) else pc = 3 end
  elseif pc == 2 then
    out = out .. "2"
    pc = 0
  elseif pc == 3 then
    out = out .. "3"
    pc = 0
  end
end
return out, pc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the fork blocked the trace: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    assert!(code.contains("step("), "the helper call was dropped: {code}");
    assert!(
        signature(&run(&code)).contains(r#""1a2", 0"#),
        "the helper target ran in the wrong branch: {code}"
    );
}

#[test]
fn unflattens_a_cell_fork_whose_target_is_an_effect_helper() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  end
  out = out .. "b"
  return 0
end
local state = { 1 }
while state[1] ~= 0 do
  local s = state[1]
  if s == 1 then
    out = out .. "1"
    if out ~= "" then state[1] = step(s) else state[1] = 3 end
  elseif s == 2 then
    out = out .. "2"
    state[1] = 0
  elseif s == 3 then
    out = out .. "3"
    state[1] = 0
  end
end
return out, state[1]"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cell fork blocked the trace: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    assert!(code.contains("step("), "the helper call was dropped: {code}");
    assert!(
        signature(&run(&code)).contains(r#""1a2", 0"#),
        "the helper target ran in the wrong branch: {code}"
    );
}

#[test]
fn refuses_a_fork_helper_whose_extra_argument_reads_the_state() {
    let src = r#"local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  end
  out = out .. tag
  return 0
end
local pc = 1
while pc ~= 0 do
  if pc == 1 then
    out = out .. "1"
    if out ~= "" then pc = step(pc, pc) else pc = 3 end
  elseif pc == 2 then
    pc = 0
  elseif pc == 3 then
    pc = 0
  end
end
return out, pc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a state-reading fork target was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
    assert!(
        signature(&run(&code)).contains(r#""11", 0"#),
        "the refusal changed the program: {code}"
    );
}

#[test]
fn unflattens_a_dispatcher_through_consecutive_effect_helper_ifs() {
    let src = r#"local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  end
  if s == 2 then
    out = out .. "b"
    return 0
  end
  return 0
end
local s = 1
while s ~= 0 do
  if s == 1 then out = out .. "1"
  elseif s == 2 then out = out .. "2" end
  s = step(s)
end
return out, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""1a2b", 0"#), "wrong result: {sig}");
}

#[test]
fn unflattens_a_cell_dispatcher_through_an_effectful_transition_helper() {
    let src = r#"local state = { 1 }
local out = ""
local function step(s, tag)
  if s == 1 then
    out = out .. tag
    return 2
  elseif s == 2 then
    out = out .. tag
    return 0
  end
  return 0
end
while state[1] ~= 0 do
  local s = state[1]
  if s == 1 then
    out = out .. "1"
    state[1] = step(state[1], "x")
  elseif s == 2 then
    out = out .. "2"
    state[1] = step(state[1], "x")
  end
end
return out, state[1]"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    assert_eq!(code.matches("= step(").count(), 2, "helper calls lost: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""1x2x", 0"#), "wrong result: {sig}");
}

#[test]
fn unflattens_a_direct_cell_dispatcher_through_an_effectful_helper() {
    let src = r#"local state = { 1 }
local out = ""
local function step(s)
  if s == 1 then
    out = out .. "a"
    return 2
  end
  out = out .. "b"
  return 0
end
while state[1] ~= 0 do
  if state[1] == 1 then
    out = out .. "1"
    state[1] = step(state[1])
  elseif state[1] == 2 then
    out = out .. "2"
    state[1] = step(state[1])
  end
end
return out, state[1]"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "dispatcher survived: {code}");
    assert!(!code.contains("while"), "dispatcher remains: {code}");
    let sig = signature(&run(&code));
    assert!(sig.contains(r#""1a2b", 0"#), "wrong result: {sig}");
}

#[test]
fn keeps_a_cell_dispatcher_whose_helper_reads_the_cell_in_another_argument() {
    let src = r#"local state = { 1 }
local out = ""
local function step(s, extra)
  if s == 1 then
    out = out .. tostring(extra)
    return 2
  end
  return 0
end
while state[1] ~= 0 do
  if state[1] == 1 then
    out = out .. "1"
    state[1] = step(state[1], state[1])
  elseif state[1] == 2 then
    out = out .. "2"
    state[1] = step(state[1], state[1])
  end
end
return out, state[1]"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a cell-reading argument was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was removed: {code}");
}

#[test]
fn evaluates_a_default_update_before_the_shared_update() {
    let src = r#"local s = 1
local out = ""
while s ~= 19 do
  if s == 1 then out = out .. "a"
  else out = out .. "b" s = 13 end
  s = s + 6
end
return s, out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:
{code}");
    assert!(sig.contains("19, \"ab\""), "wrong result: {sig}");
}

#[test]
fn keeps_a_dispatcher_whose_helper_returns_a_computed_state() {
    let src = r#"local function step(s)
  if s == 1 then return s - 1 end
  return 0
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10 end
  s = step(s)
end
return acc, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "unsafe helper was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn keeps_a_dispatcher_whose_effect_helper_captures_the_state_variable() {
    let src = r#"local s = 1
local seen = ""
local function step(x)
  if x == 1 then
    seen = seen .. s
    s = 99
    return 2
  end
  return 0
end
while s ~= 0 do
  s = step(s)
end
return seen, s"#;
    let (code, dispatchers) = unflatten_only(src);
    // A closure that captures the dispatcher could observe an intermediate
    // state the linearised code no longer produces.
    assert_eq!(dispatchers, 0, "captured-state helper was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn keeps_a_dispatcher_whose_helper_returns_conditionally() {
    let src = r#"local flag = true
local function step(s)
  if s == 1 then
    if flag then return 5 end
    return 2
  end
  return 0
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10 end
  s = step(s)
end
return acc, s"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "conditional helper was accepted: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn stops_a_repeat_dispatcher_at_its_until_test() {
    let src = r#"local pc = 1
local out = ""
repeat
  if pc == 1 then out = out .. "a" pc = 2
  elseif pc == 2 then out = out .. "b" pc = 3
  elseif pc == 3 then out = out .. "X" pc = 4 end
until pc == 3
return out, pc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(code.matches("repeat").count(), 0, "dispatcher remains:\n{code}");
    assert!(!sig.contains("\"abX\""), "exit state ran a branch: {sig}");
    assert!(sig.contains("\"ab\", 3"), "wrong result: {sig}");
}

#[test]
fn unflattens_repeat_dispatcher_with_a_state_update_in_the_else_arm() {
    // The default arm is the last handler: it stores the exit state itself
    // instead of breaking or using a shared update after the branch chain.
    let src = r#"local s = 0
local acc = 0
repeat
  if s == 0 then acc = acc + 1 s = 1
  elseif s == 1 then acc = acc * 2 s = 2
  else acc = acc - 3 s = 3 end
until s == 3
return acc, s"#;
    let mut module = lower(src);
    let report = isolated(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
    assert!(!code.contains("else"), "default arm survived:\n{code}");
}

#[test]
fn unflattens_a_default_arm_behind_an_impure_prefix() {
    // io.read keeps the chunk out of whole-program evaluation, so only the
    // dispatcher pass can remove this loop.
    let src = r#"local host = io.read()
local s = 0
repeat
  if s == 0 then s = 1
  elseif s == 1 then s = 2
  else s = 3 end
until s == 3
return s, host"#;
    let mut module = lower(src);
    let report = isolated(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_table_cell_dispatcher_with_a_state_update_in_the_else_arm() {
    let src = r#"local t = { 0 }
local acc = 0
repeat
  if t[1] == 0 then acc = acc + 1 t[1] = 1
  elseif t[1] == 1 then acc = acc * 2 t[1] = 2
  else acc = acc - 3 t[1] = 3 end
until t[1] == 3
return acc, t[1]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
    assert!(sig.contains("-1, 3"), "wrong results: {sig}");
}

#[test]
fn recovers_a_guard_dispatcher_that_enters_through_the_default_arm() {
    // The trailing guard runs after the dispatch, so the entry state has to
    // execute the else arm before the guard can end the loop.
    let src = r#"local pc = 0
local out = 0
while true do
  if pc == 1 then
    pc = 0
  else
    out = out + 1
    break
  end
  if pc == 0 then break end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}");
}

#[test]
fn recovers_a_repeat_dispatcher_that_enters_through_the_default_arm() {
    // The condition of a repeat loop is tested after the body, so the default
    // arm must run on the first iteration even though `until pc == 0` holds.
    let src = r#"local pc = 0
local x = 0
repeat
  if pc == 1 then
    pc = 0
  else
    x = x + 1
    break
  end
until pc == 0
return x"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}");
}

#[test]
fn refuses_a_cell_dispatcher_whose_initial_store_a_goto_skips() {
    let src = r#"local t = { 1 }
goto skip
t[1] = 2
::skip::
local out = 0
while true do
  local s = t[1]
  if s == 1 then
    out = out + 10
    t[1] = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    // The skipped store must not seed the trace. Another pass may legitimately
    // remove the dead jump, so only the semantics are asserted here.
    assert_eq!(sig, "Completed|[10]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn refuses_a_cell_dispatcher_on_a_table_with_a_newindex_metatable() {
    // The syntactic store never reaches the raw cell because __newindex
    // rewrites it, so the cell cannot seed the trace.
    let src = r#"local t = setmetatable({}, {
  __newindex = function(a, k, v) rawset(a, k, v + 100) end
})
t[1] = 1
local out = 0
while true do
  local s = t[1]
  if s == 1 then
    out = out + 10
    t[1] = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("while"), "dispatcher was recovered through __newindex:\n{code}");
    assert_eq!(sig, "Completed|[0]|[]", "wrong result: {sig}");
}

#[test]
fn applies_the_shared_update_after_a_default_arm_update() {
    // The else arm stores a state and the shared update after the branch
    // chain then runs on top of it; skipping it changes every later step.
    let src = r#"local s = 3
local out = ""
while s < 100 do
  if s == 5 then out = out .. "a"
  elseif s == 6 then out = out .. "b"
  else out = out .. "c" s = s + 1 end
  s = s * 2
end
return s, out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(sig, "Completed|[158, \"ccccc\"]|[]", "wrong result: {sig}");
}

#[test]
fn unflattens_a_cell_default_arm_that_reads_the_incoming_state() {
    // The default arm both observes the cell and derives its next value from
    // it; the trace knows the state the arm is reached with.
    let src = r#"local t = { 1 }
local out = ""
while t[1] ~= 9 do
  if t[1] == 1 then out = out .. "a" t[1] = 2
  elseif t[1] == 2 then out = out .. "b" t[1] = 4
  else out = out .. tostring(t[1]) t[1] = t[1] + 5 end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(sig.contains("\"ab4\""), "wrong result: {sig}");
}

#[test]
fn unflattens_a_snapshot_handler_that_reads_the_snapshot() {
    // Each handler uses the per-iteration snapshot as a table key; the trace
    // replaces it with the known branch state.
    let src = r#"local state = { 1 }
local out = {}
while state[1] ~= 0 do
  local s = state[1]
  if s == 1 then out[s] = "a" state[1] = 2
  elseif s == 2 then out[s] = "b" state[1] = 0 end
end
return out[1], out[2]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(sig.contains("\"a\"") && sig.contains("\"b\""), "wrong result: {sig}");
}

#[test]
fn unflattens_a_default_arm_update_that_reads_the_incoming_state() {
    // The arm is reached from a traced state, so `s + 1` is evaluated for
    // that exact value and the loop can be linearised.
    let src = r#"local s = 0
repeat
  if s == 0 then s = 1
  elseif s == 1 then s = 2
  else s = s + 1 end
until s >= 3
return s"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
    assert!(sig.contains("3"), "wrong result: {sig}");
}

#[test]
fn unflattens_a_default_arm_that_indexes_a_table_with_the_state() {
    // Both the arm's effect and its next-state update read the incoming
    // state; the trace substitutes the value it reached the arm with, so the
    // lookup and the arithmetic fold to constants.
    let src = r#"local names = { [4] = "d", [9] = "z" }
local s = 1
local out = ""
while s ~= 9 do
  if s == 1 then out = out .. "a" s = 2
  elseif s == 2 then out = out .. "b" s = 4
  else out = out .. names[s] s = s + 5 end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(sig.contains("\"abd\""), "wrong result: {sig}");
}

#[test]
fn unflattens_a_handler_that_reads_the_branch_state() {
    // The state is a table key inside the handler. Replacing it with the
    // literal branch state is exact because no recovered block writes it.
    let src = r#"local s = 1
local out = {}
while s ~= 0 do
  if s == 1 then out[s] = "a" s = 2
  elseif s == 2 then out[s] = "b" s = 0 end
end
return out[1], out[2]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(sig.contains("\"a\"") && sig.contains("\"b\""), "wrong result: {sig}");
}

#[test]
fn evaluates_a_decoder_when_the_program_writes_an_unrelated_global() {
    let src = r#"local function d(s)
        local out = {}
        for i = 1, #s do out[i] = string.char(string.byte(s, i) - 1) end
        return table.concat(out)
    end
    WRITTEN = 1
    return d("IBM")"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("function d"), "decoder survived:\n{code}");
    assert!(!code.contains("d(\"IBM\")"), "decoder call survived:\n{code}");
    assert!(code.contains("HAL"), "decoder result missing:\n{code}");
    assert!(code.contains("WRITTEN = 1"), "global write was dropped:\n{code}");
    assert!(sig.contains("HAL"), "{sig}");
}

#[test]
fn folds_a_decoder_capturing_a_string_alias() {
    let src = r#"local S = string
    local function d(s)
        local out = {}
        for i = 1, #s do out[i] = S.char(S.byte(s, i) - 1) end
        return table.concat(out)
    end
    return d("IBM")"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("function d"), "decoder survived:\n{code}");
    assert!(code.contains("HAL"), "decoder result missing:\n{code}");
    assert!(sig.contains("HAL"), "{sig}");
}

#[test]
fn refuses_a_decoder_capturing_a_reassigned_library_alias() {
    let src = r#"local S = string
    local function d(s) return S.upper(s) end
    S = string
    return d("abc")"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("function d"), "reassigned alias was treated as stable:\n{code}");
    assert!(sig.contains("ABC"), "{sig}");
}

#[test]
fn refuses_a_banned_call_reached_through_an_alias() {
    let src = r#"local function d(s)
        local r = math.random
        return string.rep(s, r(1, 2))
    end
    return d("A")"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("function d"), "random alias was evaluated:\n{code}");
    assert!(code.contains("math.random"), "random call was removed:\n{code}");
}

#[test]
fn evaluates_a_global_free_iife_when_the_environment_is_unproven() {
    // Reading an environment at run time means the program could replace a
    // library, so no library call may fold. A closure that names no global at
    // all is still a pure function of its arguments, and folding it cannot
    // observe the replaced library.
    let src = r#"local env = getfenv(1)
    local t = (function()
        local out = {}
        for i = 1, 3 do out[i] = i * 11 end
        return out
    end)()
    return t[2] + (env and 1 or 0)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(!code.contains("function"), "pure IIFE survived:\n{code}");
    assert!(sig.contains("23"), "{sig}: {code}");
}

#[test]
fn evaluates_a_global_free_decoder_when_a_library_is_replaced() {
    // A program that writes a library table disables library folding, but a
    // decoder that only uses arithmetic is unaffected by the replacement.
    let src = r#"string.char = nil
    local function d(x) return x * 3 + 1 end
    return d(7)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(!code.contains("function d"), "arithmetic decoder survived:\n{code}");
    assert!(!code.contains("d(7)"), "decoder call survived:\n{code}");
    assert!(sig.contains("22"), "{sig}: {code}");
}

#[test]
fn refuses_a_library_call_inside_a_closure_when_the_environment_is_unproven() {
    // The library may have been replaced through the obtained environment, so
    // the sandbox's pristine string.char is not the function the program calls.
    // The closure stays in place.
    let src = r#"local env = getfenv(1)
    local s = (function()
        local c = string.char
        return c(65) .. "!"
    end)()
    return s .. (env and "" or "x")"#;
    let (code, _sig) = check_evalcalls(src);
    assert!(code.contains("string"), "library call was folded away:\n{code}");
    assert!(code.contains("function"), "impure IIFE was inlined or folded:\n{code}");
}

#[test]
fn refuses_a_captured_library_member_when_the_environment_is_unproven() {
    let src = r#"local env = getfenv(1)
    local char = string.char
    local function d() return char(72) end
    return d() .. (env and "" or "x")"#;
    let (code, _sig) = check_evalcalls(src);
    assert!(code.contains("function d"), "captured library member was evaluated:\n{code}");
    assert!(code.contains("string.char"), "library alias was replaced:\n{code}");
}

#[test]
fn still_evaluates_a_global_free_closure_beside_a_selected_environment() {
    // The selection is an escape that disables every library fold, but it does
    // not make a closure that names no global impure.
    let src = r#"local env = _G or {}
    local function d(x) return x * 2 + 1 end
    return d(4) + (env and 1 or 0)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(!code.contains("d(4)"), "global-free closure survived:\n{code}");
    assert!(sig.contains("10"), "{sig}: {code}");
}

#[test]
fn refuses_a_library_fold_after_a_selected_environment_binds() {
    // `_G or {}` evaluates to `_G`, so the local holds the environment even
    // though the exact alias map cannot name it. A write through the binding
    // replaces `math.abs`, and the sandbox's stock `math.abs` must not fold.
    let src = r#"local env = _G or {}
    env.math.abs = function() return 99 end
    local function d() return math.abs(-5) end
    return d()"#;
    let (code, sig) = check_evalcalls(src);
    assert!(code.contains("math.abs"), "library call was folded:\n{code}");
    assert!(sig.contains("99"), "{sig}: {code}");
}

#[test]
fn refuses_a_library_fold_after_an_inline_selected_write() {
    // The receiver chain itself selects the environment: `(_G or {}).math`
    // is the `math` table, so the store replaces `math.abs` without ever
    // binding a name the exact alias map could follow.
    let src = r#"local function d() return math.abs(-5) end
    (_G or {}).math.abs = function() return 99 end
    return d()"#;
    let (code, sig) = check_evalcalls(src);
    assert!(code.contains("math.abs"), "library call was folded:\n{code}");
    assert!(sig.contains("99"), "{sig}: {code}");
}

#[test]
fn evaluates_a_buffer_based_decoder_closure() {
    let src = r#"local function dec(s)
        local b = buffer.create(#s)
        buffer.writestring(b, 0, s)
        for i = 0, #s - 1 do
            local byte = buffer.readu8(b, i)
            buffer.writeu8(b, i, byte - 1)
        end
        return buffer.tostring(b)
    end
    return dec("IBM")"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("buffer."), "buffer calls survived:\n{code}");
    assert!(code.contains("HAL"), "decoder result missing:\n{code}");
    assert!(sig.contains("[\"HAL\"]"), "{sig}");
}

#[test]
fn evaluates_a_buffer_decoder_through_a_library_alias() {
    let src = r#"local B = buffer
    local function dec(s)
        local b = B.create(#s)
        B.writestring(b, 0, s)
        B.writeu8(b, 0, B.readu8(b, 0) + 1)
        return B.tostring(b)
    end
    return dec("ABC")"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("B."), "aliased buffer calls survived:\n{code}");
    assert!(code.contains("BBC"), "decoder result missing:\n{code}");
    assert!(sig.contains("[\"BBC\"]"), "{sig}");
}

#[test]
fn folds_a_closed_buffer_payload() {
    let (code, sig) = check(
        r#"local b = buffer.create(3)
    buffer.writeu8(b, 0, 72)
    buffer.writeu8(b, 1, 73)
    buffer.writeu8(b, 2, 33)
    return buffer.tostring(b)"#,
    );
    assert!(sig.contains("HI!"), "{sig}");
    assert!(code.contains("return \"HI!\""), "payload was not folded:\n{code}");
    assert!(!code.contains("buffer"), "buffer code survived:\n{code}");
}

#[test]
fn evaluates_string_pack_through_the_sandbox() {
    let src = r#"local s = string.pack("<I2", 258)
return string.unpack("<I2", s)"#;
    let (code, sig) = check(src);
    assert!(code.contains("return 258"), "packed value was not evaluated:\n{code}");
    assert!(!code.contains("string.pack"), "pack call survived:\n{code}");
    assert!(sig.contains("[258, 3]"), "{sig}");
}

#[test]
fn reprints_a_binary_string_result_with_escapes() {
    let src = r#"return string.pack("<I2B", 258, 255)"#;
    let (code, sig) = check(src);
    assert!(
        code.contains(r#"\002\001\255"#),
        "binary string is not escaped:\n{code}"
    );
    assert!(!code.as_bytes().contains(&0), "raw NUL in output");
    assert!(sig.contains("\"\\u{2}\\u{1}"), "{sig}");
}

#[test]
fn unflattens_a_table_backed_dispatcher() {
    let src = r#"local pc = { 1 }
local out = ""
while true do
  local s = pc[1]
  if s == 1 then out = out .. "a" pc[1] = 2
  elseif s == 2 then out = out .. "b" pc[1] = 3
  elseif s == 3 then out = out .. "c" pc[1] = 0
  else break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "table dispatcher survived:\n{code}");
    assert!(!code.contains("pc[1]"), "state cell survived:\n{code}");
    assert!(sig.contains("abc"), "{sig}");
}

#[test]
fn unflattens_a_table_dispatcher_with_arithmetic_state() {
    let src = r#"local pc = { 1 }
local out = ""
while true do
  local s = pc[1]
  if s == 1 then out = out .. "a" pc[1] = pc[1] + 1
  elseif s == 2 then out = out .. "b" pc[1] = pc[1] + 1
  elseif s == 3 then break
  else break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "arithmetic table dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_table_dispatcher_that_observes_its_cell() {
    // The handler reads the state through the per-iteration snapshot; the
    // trace replaces it with the branch key.
    let src = r#"local pc = { 1 }
local out = ""
while true do
  local s = pc[1]
  if s == 1 then
    out = out .. s
    pc[1] = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "dispatcher survived:\n{code}");
    assert!(sig.contains("\"1\""), "wrong result: {sig}");
}

#[test]
fn refuses_a_cell_handler_that_hands_out_the_state_table() {
    // The recovered block no longer advances the cell, so handing the table
    // out would expose the stale initial value. The loop must survive.
    let src = r#"local pc = { 1 }
local seen
local out = ""
while true do
  local s = pc[1]
  if s == 1 then
    out = out .. "a"
    seen = pc
    pc[1] = 0
  else
    break
  end
end
return out, seen[1]"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("while true"), "escaped state table was removed:\n{code}");
    assert!(sig.contains("\"a\"") && sig.contains("0"), "wrong result: {sig}");
}

#[test]
fn refuses_a_cell_dispatcher_whose_state_table_escapes_to_a_call() {
    // f(pc) writes pc[1] before the loop runs, so the traced initial state is
    // not the state the loop actually sees. Unflattening would return "a"
    // where the original returns "".
    let src = r#"local pc = { 1 }
local function f(t) t[1] = 2 end
f(pc)
local out = ""
while true do
  local s = pc[1]
  if s == 1 then
    out = out .. "a"
    pc[1] = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(
        code.contains("while true"),
        "dispatcher with an escaped state table was removed:\n{code}"
    );
    assert!(!sig.contains("\"a\""), "expected an empty result, got {sig}");
}

#[test]
fn refuses_a_cell_dispatcher_whose_state_table_is_aliased() {
    // q aliases pc, so the write through q changes the cell the dispatcher
    // reads even though pc itself is never written before the loop.
    let src = r#"local pc = { 1 }
local q = pc
q[1] = 2
local out = ""
while true do
  local s = pc[1]
  if s == 1 then
    out = out .. "a"
    pc[1] = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(
        code.contains("while true"),
        "dispatcher with an aliased state table was removed:\n{code}"
    );
    assert!(!sig.contains("\"a\""), "expected an empty result, got {sig}");
}

#[test]
fn unflattens_a_cell_dispatcher_next_to_unrelated_calls() {
    // A call that never touches the state table must not stop the pass.
    let src = r#"local pc = { 1 }
local function tick() return 1 end
local out = ""
while true do
  local s = pc[1]
  if s == 1 then
    out = out .. "a"
    pc[1] = 0
  else
    break
  end
end
tick()
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "dispatcher survived:\n{code}");
    assert!(sig.contains("a"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_with_a_constant_conditional_next_state() {
    let src = r#"local pc = 1
local out = ""
local flag = true
while true do
  if pc == 1 then
    out = out .. "a"
    if flag then pc = 2 else pc = 0 end
  elseif pc == 2 then
    out = out .. "b"
    pc = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "conditional-next dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_with_a_bitwise_next_state() {
    let src = r#"local state = 1
local out = ""
while state ~= 0 do
  if state == 1 then
    out = out .. "a"
    state = state ~ 3
  elseif state == 2 then
    out = out .. "b"
    state = 0
  end
end
return out"#;
    let (raw, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "{raw}");
    assert!(!raw.contains("while"), "bitwise-next dispatcher survived:\n{raw}");
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "bitwise-next dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_with_a_logical_next_state() {
    let src = r#"local state = 1
local out = ""
while state ~= 0 do
  if state == 1 then
    out = out .. "a"
    state = state < 2 and 2 or 0
  elseif state == 2 then
    out = out .. "b"
    state = 0
  end
end
return out"#;
    let (raw, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "{raw}");
    assert!(!raw.contains("while"), "logical-next dispatcher survived:\n{raw}");
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "logical-next dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_whose_default_arm_continues() {
    let src = r#"local out = ""
local map = { [1] = 2, [2] = 0 }
local state = 1
while state ~= 0 do
  if state == 1 then
    out = out .. "a"
  else
    out = out .. "b"
  end
  state = map[state]
end
return out"#;
    let (raw, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "{raw}");
    assert!(!raw.contains("while"), "default-continue dispatcher survived:\n{raw}");
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "default-continue dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_handler_table_that_returns_the_next_state() {
    let src = r#"local out = ""
local state = 1
local handlers = {
  [1] = function() out = out .. "a" return 2 end,
  [2] = function() out = out .. "b" return 0 end,
}
while state ~= 0 do
  state = handlers[state](state)
end
return out"#;
    let (raw, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "{raw}");
    assert!(!raw.contains("while"), "returning handler dispatcher survived:\n{raw}");
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "returning handler dispatcher survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_handler_that_computes_the_next_state_from_its_argument() {
    let src = r#"local out = ""
local state = 1
local handlers = {
  [1] = function(s) out = out .. "a" return s + 1 end,
  [2] = function(s) out = out .. "b" return 0 end,
}
while state ~= 0 do
  state = handlers[state](state)
end
return out"#;
    let (raw, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "{raw}");
    assert!(!raw.contains("while"), "argument-driven handler survived:\n{raw}");
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "argument-driven handler survived:\n{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn folds_a_decoder_that_calls_another_pure_helper() {
    let src = r#"local K = 3
local function mix(x) return x + K end
local function twice(x) return mix(x) + mix(x) end
return twice(4)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("mix("), "nested helper call survived: {code}");
    assert!(!code.contains("twice("), "candidate call survived: {code}");
    assert!(sig.contains("14"), "{sig}: {code}");
}

#[test]
fn folds_a_decoder_that_captures_a_table_alias() {
    let src = r#"local data = {"H", "i"}
local chars = data
local function dec(i) return chars[i] end
return dec(1) .. dec(2)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("dec("), "alias-backed decoder survived: {code}");
    assert!(sig.contains("Hi"), "{sig}: {code}");
}

#[test]
fn folds_a_decoder_that_captures_a_table_alias_chain() {
    let src = r#"local data = {name = "world"}
local a = data
local b = a
local function dec() return b.name end
return dec()"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("dec("), "alias-chain decoder survived: {code}");
    assert!(sig.contains("world"), "{sig}: {code}");
}

#[test]
fn does_not_fold_a_table_alias_that_escapes() {
    let src = r#"local data = {"a", "b"}
local chars = data
consume(chars)
local function dec(i) return chars[i] end
return dec(1) .. dec(2)"#;
    let (code, _sig) = check_passes(src);
    assert!(!code.contains(r#""ab""#), "escaped alias was folded: {code}");
    assert!(code.contains("chars["), "alias read disappeared unexpectedly: {code}");
}

#[test]
fn folds_a_decoder_that_captures_a_constant_alias() {
    let src = r#"local K = 3
local KEY = K
local function mix(x) return x + KEY end
local function twice(x) return mix(x) + mix(x) end
return twice(4)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("mix("), "constant alias decoder survived: {code}");
    assert!(sig.contains("14"), "{sig}: {code}");
}

#[test]
fn folds_a_table_result_from_a_pure_helper() {
    // A helper that returns a fresh literal table is rebuilt in place; the
    // following constant read then folds in a later round.
    let src = r#"local function make(n) return { n, n + 1, label = "x" } end
local t = make(41)
return t[2]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("make("), "table-returning helper survived: {code}");
    assert!(sig.contains("42"), "{sig}: {code}");
}

#[test]
fn folds_a_table_result_from_an_immediate_factory() {
    let src = r#"local function make(n)
  return function() return { n, n + 1 } end
end
local t = make(4)()
return t[2]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("make("), "immediate factory table result survived: {code}");
    assert!(sig.contains("5"), "{sig}: {code}");
}

#[test]
fn folds_a_fresh_stored_factory_table_result() {
    // The stored closure builds a new table on every call. A second call in
    // the sandbox proves no table survives between calls, so the first result
    // can be rebuilt without changing identity.
    let src = r#"local function make(n)
  return function() return { n, n + 1 } end
end
local g = make(4)
local t = g()
t[1] = 9
return t[1]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("g("), "a fresh stored table was not rebuilt: {code}");
    assert_eq!(sig, "Completed|[9]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_a_stored_factory_call_that_returns_its_fresh_argument_table() {
    // The call site evaluates `{ 1 }` once. The probe evaluates it twice, so
    // the two calls receive distinct tables and the returned argument is
    // rebuilt as the fresh constructor the real call site creates.
    let src = r#"local function make()
  return function(t) return t end
end
local g = make()
local t = g({ 1 })
return t[1], t == nil"#;
    let (code, sig) = check_evalcalls(src);
    assert!(!code.contains("g("), "a returned argument table was not replayed: {code}");
    assert_eq!(sig, "Completed|[1, false]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_stored_factory_table_shared_between_calls() {
    // The closure returns the same factory-local table every call. The second
    // call sees the same pointer, so a constructor would make `a == b` false.
    let src = r#"local function make()
  local shared = { 7 }
  return function() return shared end
end
local g = make()
local a, b = g(), g()
return a == b, a[1]"#;
    let (code, sig) = check_evalcalls(src);
    assert!(code.contains("g("), "a shared stored table was rebuilt: {code}");
    assert_eq!(sig, "Completed|[true, 7]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_stored_factory_table_that_shares_a_nested_table() {
    // Each call builds a fresh outer table, but both wrap the same factory
    // table. Rebuilding either result would duplicate the shared inner table,
    // so the identity probe must look through the whole result graph.
    let src = r#"local function make()
  local shared = { 1 }
  return function() return { shared } end
end
local g = make()
local a, b = g(), g()
return a == b, a[1] == b[1], a[1][1]"#;
    let (code, sig) = check_evalcalls(src);
    assert!(code.contains("g("), "a nested shared table was rebuilt: {code}");
    assert_eq!(sig, "Completed|[false, true, 1]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_a_nested_literal_table_result() {
    let src = r#"local function pair(n) return { n, { n + 1 } } end
local t = pair(5)
return t[1] + t[2][1]"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("pair("), "nested table result survived: {code}");
    assert!(sig.contains("11"), "{sig}: {code}");
}

#[test]
fn replays_a_decoded_table_with_a_nil_hole() {
    // The array part keeps its size when a list value is nil, so `#t` must
    // still be 3 after the table result is rebuilt as a constructor.
    let src = r#"local function make() return { 1, nil, 3 } end
local t = make()
return #t"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[3]|[]", "wrong border: {sig}\n{code}");
    assert!(!code.contains("make("), "holed table result survived: {code}");
}

#[test]
fn replays_a_decoded_table_with_a_sparse_key() {
    // The key belongs to the hash part, so the replay must keep the array at
    // [1, 2] and add `[5] = 5` instead of growing the list part.
    let src = r#"local function make()
  local t = { 1, 2 }
  t[5] = 5
  return t
end
local t = make()
return #t, t[5]"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[2, 5]|[]", "wrong geometry: {sig}\n{code}");
    assert!(!code.contains("make("), "sparse table result survived: {code}");
}

#[test]
fn refuses_a_helper_that_returns_a_captured_table() {
    // The returned table is the same object as `shared`; rebuilding it would
    // make `copy` and `shared` distinct after the mutation below.
    let src = r#"local shared = {}
local function get() return shared end
local copy = get()
copy[1] = 7
return shared[1]"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("get("), "captured table was duplicated: {code}");
}

#[test]
fn refuses_a_table_shared_between_two_returns() {
    let src = r#"local function twice()
  local t = { 1 }
  return t, t
end
local a, b = twice()
a[1] = 5
return b[1]"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("twice("), "shared return table was duplicated: {code}");
}

#[test]
fn replays_a_returned_table_with_a_literal_metatable() {
    // The metatable is created inside the decoder, so the replay has to carry
    // it: the caller compares it against nil.
    let src = r#"local function make(n) return setmetatable({ n }, {}) end
local t = make(7)
return getmetatable(t) ~= nil, t[1]"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            closed_region: false,
            ..TransformConfig::default()
        },
    );
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(
        report.evaluated_calls > 0,
        "the decoder result was not folded: {report:?}"
    );
    assert!(
        code.contains("setmetatable("),
        "metatable-bearing table was rebuilt without its metatable: {code}"
    );
    // The call itself is gone; the replay replaced it.
    assert!(!code.contains("make(7)"), "the folded call survived: {code}");
}

#[test]
fn refuses_a_returned_table_with_a_function_metatable() {
    // A __index closure cannot be rebuilt from literals, and the fold must not
    // run it on behalf of the caller.
    let src = r#"local function make(n) return setmetatable({ n }, { __index = function() return 0 end }) end
local t = make(7)
return t[1]"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            closed_region: false,
            ..TransformConfig::default()
        },
    );
    assert_eq!(
        report.evaluated_calls, 0,
        "a function-metatable result was folded: {report:?}"
    );
}

#[test]
fn refuses_a_cyclic_table_from_a_decoder() {
    let src = r#"local function loop()
  local t = {}
  t[1] = t
  return t
end
local t = loop()
return t[1] == t"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("loop("), "cyclic table was rebuilt: {code}");
}

#[test]
fn does_not_fold_a_decoder_whose_helper_writes_a_global() {
    let src = r#"local function touch(x) written = x return x end
local function twice(x) return touch(x) + touch(x) end
return twice(3)"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("touch("), "impure helper was folded: {code}");
    assert!(sig.contains("6"), "{sig}: {code}");
}

#[test]
fn does_not_fold_a_recursive_helper_chain() {
    let src = r#"local function down(n)
  if n == 0 then return 0 end
  return down(n - 1)
end
local function start() return down(3) end
return start()"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("down("), "recursive helper was folded: {code}");
    assert!(sig.contains("0"), "{sig}: {code}");
}

#[test]
fn folds_a_library_callback_that_calls_a_pure_helper() {
    let src = r#"local PREFIX = "x"
local function tag(s) return PREFIX .. s end
local result = ("a%b"):gsub("%%", function(m) return tag(m) end)
return result"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("gsub"), "callback fold survived: {code}");
    assert!(sig.contains("ax%b"), "{sig}: {code}");
}

#[test]
fn removes_an_opaque_branch_after_propagation() {
    let src = r#"local a = 4
local b = 2
if a % b == 0 and a > b then
  return "even"
else
  return "odd"
end"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("else"), "opaque branch survived:\n{code}");
    assert!(sig.contains("even"), "{sig}");
}

/// Run only the dispatcher pass and report what it decided.
///
/// A full pipeline can still remove the loop through unrolling, so a refusal
/// has to be observed before those passes run.
fn unflatten_only(src: &str) -> (String, u64) {
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    (code, stats.dispatchers)
}

#[test]
fn unflattens_a_dispatcher_whose_next_state_is_computed_by_a_helper() {
    let src = r#"local function next_of(s)
  if s == 1 then return 2 end
  if s == 2 then return 3 end
  return 0
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10
  elseif s == 2 then acc = acc + 20
  elseif s == 3 then acc = acc + 30 end
  s = next_of(s)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(!code.contains("next_of("), "helper call survived:\n{code}");
    assert!(sig.contains("60"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_whose_transition_table_holds_helpers() {
    // The update after the dispatch calls one of a fresh table's pure
    // helpers: the transition map is written as functions, not as literals.
    let src = r#"local step = {
  [1] = function() return 2 end,
  [2] = function() return 3 end,
}
local st = 1
local r = 5
while true do
  if st == 1 then
    r = r + 1
  elseif st == 2 then
    r = r * 2
  elseif st == 3 then
    return r
  end
  st = step[st](st)
end"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("12"), "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
    assert!(!code.contains("step["), "the transition table survived:\n{code}");
}

#[test]
fn keeps_a_dispatcher_whose_transition_table_is_written() {
    // The table is written after its constructor, so an entry can change
    // before the dispatch runs; the call is not a fact and the loop stays.
    let src = r#"local step = { [1] = function() return 2 end }
local st = 1
local r = 5
step[1] = function() return 3 end
while true do
  if st == 1 then
    r = r + 1
  elseif st == 2 then
    return r
  elseif st == 3 then
    return -r
  end
  st = step[st](st)
end"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("while"), "a written table was used:\n{code}");
}

#[test]
fn unflattens_a_dispatcher_whose_transition_is_a_second_dispatcher() {
    // The helper is not a flat match: it runs its own literal state machine
    // until the exit state and returns that state.
    let src = r#"local function advance(s)
  while s ~= 0 do
    if s == 1 then s = 2
    elseif s == 2 then s = 3
    elseif s == 3 then s = 0
    else s = 0 end
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222
  elseif state == 3 then acc = acc + 333 end
  state = advance(state)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "nested transition dispatcher survived:\n{code}");
    assert!(!code.contains("advance("), "helper call survived:\n{code}");
    assert!(sig.contains("111"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_whose_transition_is_a_returning_dispatcher() {
    // The helper loops forever and returns from the matching branch. Its
    // result is still one literal state per input.
    let src = r#"local function advance(s)
  while true do
    if s == 1 then return 2 end
    if s == 2 then return 3 end
    if s == 3 then return 0 end
  end
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222
  elseif state == 3 then acc = acc + 333 end
  state = advance(state)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "returning transition dispatcher survived:\n{code}");
    assert!(!code.contains("advance("), "helper call survived:\n{code}");
    assert!(sig.contains("666"), "expected every state to run:\n{sig}");
}

#[test]
fn unflattens_a_dispatcher_whose_transition_is_a_table_dispatcher() {
    // The helper runs its own table-driven state machine to the exit state.
    let src = r#"local function advance(s)
  local next_state = { [1] = 2, [2] = 3, [3] = 0 }
  while s ~= 0 do
    s = next_state[s]
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222
  elseif state == 3 then acc = acc + 333 end
  state = advance(state)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "table transition dispatcher survived:\n{code}");
    assert!(!code.contains("advance("), "helper call survived:\n{code}");
    assert!(sig.contains("111"), "{sig}");
}

#[test]
fn refuses_a_table_transition_dispatcher_with_a_missing_key() {
    // A missing key reads as nil, which the literal exit test never reaches;
    // the helper cycles instead of producing a state.
    let src = r#"local function advance(s)
  local next_state = { [1] = 2, [2] = 3 }
  while s ~= 0 do
    s = next_state[s]
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222 end
  state = advance(state)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a missing map key was accepted:\n{code}");
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_dispatcher_that_cycles() {
    // 1 -> 2 -> 1 never reaches the exit state. The helper call cannot be
    // evaluated to a state, so the outer loop must stay intact.
    let src = r#"local function advance(s)
  while s ~= 9 do
    if s == 1 then s = 2
    elseif s == 2 then s = 1
    else s = 9 end
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222 end
  state = advance(state)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a cycling helper was accepted:\n{code}");
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_dispatcher_with_a_computed_update() {
    // The inner dispatcher writes a computed value, so its loop cannot be
    // simulated from a single input state without executing arithmetic.
    let src = r#"local function advance(s)
  while s ~= 9 do
    if s == 1 then s = s + 1
    elseif s == 2 then s = 3
    else s = 9 end
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222 end
  state = advance(state)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a computed inner update was accepted:\n{code}");
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_dispatcher_with_an_unproven_exit() {
    // The inner test compares against a global, so the loop bound is not a
    // literal fact and the helper is not a transition function.
    let src = r#"local function advance(s)
  while s ~= LIMIT do
    if s == 1 then s = 2
    elseif s == 2 then s = 3
    else s = LIMIT end
  end
  return s
end
local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then acc = acc + 111
  elseif state == 2 then acc = acc + 222 end
  state = advance(state)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a global exit test was accepted:\n{code}");
    assert!(code.contains("while"), "the loop was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_helper_with_extra_parameters() {
    let src = r#"local function next_of(s, fallback)
  if s == 1 then return 2 end
  if s == 2 then return 3 end
  return fallback
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10
  elseif s == 2 then acc = acc + 20
  elseif s == 3 then acc = acc + 30 end
  s = next_of(s, 0)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "an extra-parameter helper was accepted:\n{code}");
    assert!(code.contains("while"), "dispatcher was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_helper_that_returns_a_computed_state() {
    let src = r#"local function next_of(s)
  if s == 1 then return 2 end
  if s == 2 then return 3 end
  return s - 1
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10
  elseif s == 2 then acc = acc + 20
  elseif s == 3 then acc = acc + 30 end
  s = next_of(s)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a computed transition was accepted:\n{code}");
    assert!(code.contains("while"), "dispatcher was unflattened:\n{code}");
}

#[test]
fn refuses_a_transition_helper_that_compares_against_a_global() {
    let src = r#"local function next_of(s)
  if s == LIMIT then return 2 end
  if s == 2 then return 3 end
  return 0
end
local s = 1
local acc = 0
while s ~= 0 do
  if s == 1 then acc = acc + 10
  elseif s == 2 then acc = acc + 20
  elseif s == 3 then acc = acc + 30 end
  s = next_of(s)
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a global comparison was accepted:\n{code}");
    assert!(code.contains("while"), "dispatcher was unflattened:\n{code}");
}

#[test]
fn unflattens_nested_dispatchers() {
    let src = r#"local pc = 1
local out = ""
while true do
  if pc == 1 then
    local qc = 1
    while true do
      if qc == 1 then out = out .. "a" qc = 2
      elseif qc == 2 then out = out .. "b" qc = 0
      else break end
    end
    pc = 2
  elseif pc == 2 then
    out = out .. "c"
    pc = 0
  else
    break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "nested dispatcher survived:\n{code}");
    assert!(!code.contains("qc"), "inner state survived:\n{code}");
    assert!(sig.contains("abc"), "{sig}");
}

#[test]
fn unflattens_a_direct_table_dispatcher() {
    let src = r#"local pc = { 1 }
local out = ""
while true do
  if pc[1] == 1 then out = out .. "a" pc[1] = 2
  elseif pc[1] == 2 then out = out .. "b" pc[1] = 3
  elseif pc[1] == 3 then out = out .. "c" pc[1] = 0
  else break
  end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while true"), "direct table dispatcher survived:\n{code}");
    assert!(!code.contains("pc[1]"), "state cell survived:\n{code}");
    assert!(sig.contains("abc"), "{sig}");
}

#[test]
fn refuses_a_direct_table_dispatcher_with_an_untraceable_update() {
    let src = r#"local pc = { 1 }
local out = ""
while true do
  if pc[1] == 1 then out = out .. "a" pc[1] = NEXT
  elseif pc[1] == 2 then out = out .. "b" pc[1] = 0
  else break
  end
end
return out"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("while true"), "untraceable dispatcher was removed:\n{code}");
    assert!(code.contains("pc[1] = NEXT"), "update was removed:\n{code}");
}

#[test]
fn unflattens_dispatcher_inside_do_block() {
    let src = r#"local pc = 1
local out = ""
do
  while true do
    if pc == 1 then out = out .. "x" pc = 2
    elseif pc == 2 then out = out .. "y" pc = 0
    else break
    end
  end
end
return out"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while true"), "dispatcher survived:\n{code}");
    assert!(signature(&transformed).contains("xy"), "{:?}", signature(&transformed));
}

#[test]
fn folds_calls_through_library_aliases() {
    let src = "local s = string local b = bit32 local char = s.char return char(b.bxor(64, 1)) .. s.char(105)";
    let (code, sig) = check(src);
    assert!(sig.contains("Ai"), "{sig}");
    assert!(code.contains("\"Ai\""), "aliased calls were not folded:\n{code}");
    assert!(!code.contains("string"), "library reference survived:\n{code}");
}

#[test]
fn folds_calls_through_a_global_environment_alias() {
    let src = "local D = _G return D.string.char(65) .. D.string.char(66)";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("AB"), "{sig}");
    assert!(
        code.contains("\"AB\""),
        "aliased calls were not folded:\n{code}"
    );
}

#[test]
fn refuses_to_evaluate_a_decoder_that_captures_the_environment_alias() {
    // A `_G` alias holds the environment, not a library. Binding it to the
    // sandbox's globals would let a folded closure read the wrong table, so
    // the capture is refused even though every read it performs is a library
    // member.
    let src = "local D = _G\n\
local function dec(s) return D.string.sub(s, 1, 1) end\n\
return dec(\"ab\")";
    let config = TransformConfig {
        inlining: false,
        simplification: false,
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    assert_eq!(
        report.evaluated_calls, 0,
        "a closure captured the environment alias: {report:?}"
    );
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
}

#[test]
fn refuses_to_fold_redefined_library_member() {
    let src = "string.rep = function(s) return \"X\" end return string.rep(\"abc\", 2)";
    let (code, sig) = check(src);
    assert!(sig.contains("X"), "{sig}");
    assert!(code.contains("string.rep"), "redefinition was removed:\n{code}");
    assert!(!code.contains("abcabc"), "folded a redefined function:\n{code}");
}

#[test]
fn refuses_alias_folding_when_library_is_mutated() {
    let src = "local s = string s.rep = function() return \"Y\" end return s.rep(\"a\", 2)";
    let (code, sig) = check(src);
    assert!(sig.contains("Y"), "{sig}");
    assert!(code.contains("function"), "replaced member was dropped:\n{code}");
    assert!(!code.contains("\"YY\""), "folded through a mutated alias:\n{code}");
}

#[test]
fn folds_literal_table_reads() {
    let src = "local t = {[1] = \"He\", [2] = \"llo\", name = \"world\"} return t[1] .. t[2] .. \" \" .. t.name";
    let (code, sig) = check(src);
    assert!(sig.contains("Hello world"), "{sig}");
    assert!(code.contains("\"Hello world\""), "table reads were not folded:\n{code}");
    assert!(!code.contains("local t"), "unused table survived:\n{code}");
}

#[test]
fn folds_nested_literal_table_reads_and_length() {
    let src = "local vm = { code = { 10, 20, 30 } } return vm.code[1] + vm.code[3], #vm.code";
    let (code, sig) = check_passes(src);
    assert!(!code.contains("vm.code"), "nested reads survived:\n{code}");
    assert!(sig.contains("40, 3"), "wrong values after folding: {sig}");
}

#[test]
fn folds_a_table_built_by_a_construction_prefix() {
    let src = "local vm = {} vm.code = { 10, 20, 30 } return vm.code[1] + vm.code[3], #vm.code";
    let (code, sig) = check_passes(src);
    assert!(!code.contains("vm.code"), "nested reads survived:\n{code}");
    assert!(sig.contains("40, 3"), "wrong values after folding: {sig}");
}

#[test]
fn keeps_a_write_that_follows_a_construction_prefix() {
    let src = "local vm = {} vm.code = { 1, 2, 3 } vm.code[1] = 9 return vm.code[1], #vm.code";
    let (_code, sig) = check_passes(src);
    assert!(sig.contains("9, 3"), "wrong values after the write: {sig}");
}

#[test]
fn folds_a_nested_read_after_a_deep_literal_write() {
    let src = "local t = { a = { 1 } } t.a[1] = 5 return t.a[1]";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("5"), "wrong runtime result: {sig}");
    assert!(
        code.contains("return 5"),
        "the write was not applied to the nested model:\n{code}"
    );
}

#[test]
fn a_dynamic_nested_write_blocks_the_read() {
    // A key that only a branch resolves could write any cell, including the
    // one read below. The store must drop the binding, not guess a key.
    let src = r#"local t = { a = { 1 } }
                 local k
                 if host then k = 1 else k = 2 end
                 t.a[k] = 5
                 return t.a[1]"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("1"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t.a[1]"),
        "a read survived a dynamic nested write:\n{code}"
    );
}

#[test]
fn folds_missing_table_key_to_nil() {
    let src = "local t = {[1] = \"a\", [3] = \"c\"} return t[1] .. tostring(t[2]) .. t[3]";
    let (code, sig) = check(src);
    assert!(sig.contains("anilc"), "{sig}");
    assert!(code.contains("anilc"), "hole was not folded to nil:\n{code}");
}

#[test]
fn folds_integral_float_table_keys() {
    let src = "local t = {[1] = \"x\"} return t[1.0]";
    let (code, sig) = check(src);
    assert!(sig.contains("\"x\""), "{sig}");
    assert!(code.contains("\"x\""), "float key was not normalised:\n{code}");
}

#[test]
fn refuses_table_that_escapes_to_a_callee() {
    let src = "local t = {a = \"x\"} local function f(x) if x.a then return x.a end return \"?\" end return f(t)";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("x"), "{sig}");
    assert!(code.contains("f(t)"), "escaped table was folded:\n{code}");
}

#[test]
fn folds_a_table_mutated_through_a_literal_key() {
    let src = "local t = {a = \"x\"} t.a = \"y\" return t.a";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("\"y\""), "{sig}");
    assert!(code.contains("\"y\""), "{code}");
}


#[test]
fn evaluates_decoder_with_constant_upvalue() {
    let src = "local k = 1 local function d(s) local out = {} for i = 1, #s do out[i] = string.char(bit32.bxor(string.byte(s, i), k)) end return table.concat(out) end return d(\"Idmmn\")";
    let (code, sig) = check(src);
    assert!(sig.contains("Hello"), "{sig}");
    assert!(code.contains("\"Hello\""), "decoder with captured key was not evaluated:\n{code}");
    assert!(!code.contains("function d"), "decoder survived:\n{code}");
}

#[test]
fn refuses_decoder_with_mutable_upvalue() {
    let src = "local k = 1 local function d(s) return string.char(bit32.bxor(string.byte(s), k)) end k = 2 return d(\"Idmmn\")";
    let code = check_passes(src).0;
    assert!(code.contains("k"), "mutable capture was treated as constant:\n{code}");
}

#[test]
fn unflattens_dispatcher_with_arithmetic_state() {
    let src = r#"local pc = 1
local acc = 0
while true do
  if pc == 1 then acc = acc + 10 pc = pc + 1
  elseif pc == 2 then acc = acc + 20 pc = pc + 1
  elseif pc == 3 then acc = acc + 12 pc = 0
  else break end
end
return acc"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(code.contains("42"), "constant state did not fold:\n{code}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
}

#[test]
fn unflattens_dispatcher_with_while_condition() {
    let src = r#"local pc = 1
local out = ""
while pc ~= 0 do
  if pc == 1 then out = out .. "a" pc = 2
  elseif pc == 2 then out = out .. "b" pc = 0
  else break end
end
return out"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_repeat_until_dispatcher() {
    let src = r#"local pc = 1
local acc = 0
repeat
  if pc == 1 then acc = acc + 10 pc = 2
  elseif pc == 2 then acc = acc + 20 pc = 0
  else break end
until pc == 0
return acc"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("repeat"), "dispatcher survived:\n{code}");
    assert!(code.contains("30"), "{code}");
}

#[test]
fn refuses_dispatcher_with_unknown_loop_condition() {
    // The bound stays a parameter: constant propagation cannot turn it into a
    // literal, so the loop test is not a dispatcher exit test and the loop
    // must survive.
    let src = r#"local function run(limit)
  local pc = 1
  local out = ""
  while pc < limit do
    if pc == 1 then out = out .. "a" pc = 2 else break end
  end
  return out
end
return run(3)"#;
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.unflattened_dispatchers, 0, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
}

#[test]
fn does_not_propagate_across_loop_back_edge() {
    let src = r#"local pc = 1
local out = ""
while pc <= 3 do
  out = out .. tostring(pc)
  pc = pc + 1
end
return out"#;
    let (code, sig) = check(src);
    assert!(sig.contains("123"), "{sig}");
    // Constant propagation must not paste the initial value over the back
    // edge; the bounded loop unroller later proves the trip count instead.
    assert!(!code.contains("while 1 <="), "invalid back-edge substitution:\n{code}");
    assert!(!code.contains("while"), "bounded loop was not unrolled:\n{code}");
    assert!(code.contains("\"123\""), "loop result was not folded:\n{code}");
}

#[test]
fn still_folds_loop_invariant_bounds() {
    let src = r#"local n = 3
local i = 1
local out = ""
while i <= n do
  out = out .. tostring(i)
  i = i + 1
end
return out"#;
    let (code, sig) = check(src);
    assert!(sig.contains("123"), "{sig}");
    // The bound folds and the bounded loop is unrolled end to end.
    assert!(!code.contains("while"), "bounded loop was not unrolled:\n{code}");
    assert!(code.contains("\"123\""), "loop result was not folded:\n{code}");
}

#[test]
fn evaluates_literal_load() {
    let src = "local f = load(\"return 3 * 7\") return f()";
    let (code, sig) = check(src);
    assert!(sig.contains("21"), "{sig}");
    assert!(code.contains("21"), "literal load was not evaluated:\n{code}");
    assert!(!code.contains("load"), "load survived:\n{code}");
}

#[test]
fn evaluates_literal_load_with_arguments() {
    let src = "local f = load(\"return ... + 1\") return f(41)";
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert!(code.contains("42"), "literal load was not evaluated:\n{code}");
}

#[test]
fn evaluates_loadstring_using_the_library() {
    let src = "local f = loadstring(\"return string.rep('ab', 2)\") return f()";
    let (code, sig) = check(src);
    assert!(sig.contains("abab"), "{sig}");
    assert!(code.contains("\"abab\""), "literal loadstring was not evaluated:\n{code}");
}

#[test]
fn refuses_load_reading_an_unknown_global() {
    let src = "local f = load(\"return os.time()\") return f()";
    let (code, _sig) = check(src);
    assert!(code.contains("load"), "load with unknown global was evaluated:\n{code}");
}

#[test]
fn refuses_load_with_a_global_write() {
    let src = "local f = load(\"x = 5 return 1\") return f()";
    let (code, _sig) = check(src);
    assert!(code.contains("load"), "load with a global write was evaluated:\n{code}");
}

#[test]
fn refuses_load_with_side_effects() {
    // The structural pass under test must not evaluate a loader whose chunk
    // prints. Whole-program replay is a different pass and may fold the closed
    // program, so it is disabled here.
    let src = "local f = load(\"print('x') return 1\") return f()";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("x"), "{sig}");
    assert!(code.contains("load"), "load with a side effect was evaluated:\n{code}");
    assert!(code.contains("print"), "the loader body was rewritten:\n{code}");
}

#[test]
fn evaluates_load_with_an_explicit_environment() {
    let src = r#"local f = load("return n * 2", "chunk", "t", { n = 21 })
return f()"#;
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert!(
        !code.contains("load"),
        "load with a literal environment was not evaluated:\n{code}"
    );
    assert!(code.contains("42"), "{code}");
}

#[test]
fn evaluates_load_with_mode_and_environment_arguments() {
    let src = r#"local f = load("return n + ...", "chunk", "bt", { n = 40 })
return f(2)"#;
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("load"), "load with mode and env was not evaluated:\n{code}");
}

#[test]
fn evaluates_load_with_an_explicit_nil_environment() {
    // An explicit nil environment installs no globals. The chunk below never
    // reads one, so it behaves exactly like the same call without a fourth
    // argument and folds to its result.
    let src = r#"local f = load("return 2 + 3", "chunk", "t", nil)
return f()"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("5"), "{sig}");
    assert!(
        !code.contains("load"),
        "load with an explicit nil environment was not evaluated:\n{code}"
    );
}

#[test]
fn refuses_a_nil_load_environment_that_reads_a_global() {
    // Lua sets _ENV to nil, so reading a global raises. The chunk cannot be
    // evaluated against the default environment.
    let src = r#"local f = load("return x + 1", "chunk", "t", nil)
return f()"#;
    let (code, _sig) = check_passes(src);
    assert!(
        code.contains("load"),
        "a nil-environment chunk reading a global was folded:\n{code}"
    );
}

#[test]
fn refuses_load_whose_mode_excludes_text() {
    let src = r#"local f = load("return 42", "chunk", "b")
return f()"#;
    let (code, _sig) = check_passes(src);
    assert!(
        code.contains("load"),
        "load with a binary-only mode was evaluated:\n{code}"
    );
}

#[test]
fn refuses_loadstring_extra_arguments() {
    // loadstring has no mode or environment slot: extra arguments are ignored.
    // Honouring them would fold a chunk the real call never installs.
    let src = r#"local f = loadstring("return x", "chunk", "t", { x = 42 })
return f()"#;
    let (code, _sig) = check_passes(src);
    assert!(
        code.contains("loadstring"),
        "loadstring extra arguments were honoured:\n{code}"
    );
}

#[test]
fn refuses_load_environment_with_a_global_write() {
    let src = r#"local f = load("x = x + 1 return x", "chunk", "t", { x = 0 })
return f()"#;
    let (code, _sig) = check_passes(src);
    assert!(
        code.contains("load"),
        "a load environment mutated by the chunk was folded:\n{code}"
    );
}

#[test]
fn refuses_load_environment_without_a_library() {
    let src = r#"local f = load("return string.rep('a', 3)", "chunk", "t", {})
return f()"#;
    let (code, _sig) = check_passes(src);
    assert!(
        code.contains("load"),
        "a chunk reading string through an empty environment was folded:\n{code}"
    );
}

#[test]
fn evaluates_decoder_after_its_table_capture_is_folded() {
    let src = r#"local t = { [1] = "N", [2] = "i", [3] = "q", [4] = "f", [5] = "k", [6] = "n", [7] = "c" }
local key = 7
local function dec()
  local p = t[1] .. t[2] .. t[3] .. t[4] .. t[5] .. t[6] .. t[7]
  local out = {}
  for i = 1, #p do
    out[i] = string.char(bit32.bxor(string.byte(p, i), key))
  end
  return table.concat(out)
end
return dec()"#;
    let (code, sig) = check(src);
    assert!(sig.contains("Invalid"), "{sig}");
    assert!(code.contains("\"Invalid\""), "decoder was not evaluated:\n{code}");
    assert!(!code.contains("function dec"), "decoder survived:\n{code}");
}

#[test]
fn evaluates_a_closed_byte_array_program() {
    let src = r#"local out = ""
for _, c in ipairs({72, 101, 108, 108, 111}) do
  out = out .. string.char(c)
end
return out"#;
    let (code, sig) = check(src);
    assert!(sig.contains("Hello"), "{sig}");
    assert!(code.contains("\"Hello\""), "closed program was not evaluated:\n{code}");
    assert!(!code.contains("ipairs"), "loop survived:\n{code}");
}

#[test]
fn evaluates_a_closed_program_with_multiple_returns() {
    let src = "local function pair() return 1, 2 end return pair()";
    let (code, sig) = check(src);
    assert!(sig.contains("[1, 2]"), "{sig}");
    assert!(code.contains("return 1, 2"), "multiple returns were not evaluated:\n{code}");
}

#[test]
fn replays_the_output_of_a_closed_program() {
    let src = r#"local out = ""
for _, c in ipairs({ 65, 66, 67 }) do
  out = out .. string.char(c)
end
print(out)
return 1"#;
    let (code, sig) = check(src);
    assert!(sig.contains("ABC"), "{sig}");
    assert!(code.contains("print(\"ABC\")"), "output was not replayed:\n{code}");
    assert!(!code.contains("ipairs"), "decoder loop survived:\n{code}");
}

#[test]
fn replays_multiple_printed_lines_and_a_return() {
    let src = r#"local out = ""
for _, c in ipairs({ 72, 105 }) do
  out = out .. string.char(c)
end
print(out)
print("!")
return 5"#;
    let (code, sig) = check(src);
    assert!(sig.contains("Hi"), "{sig}");
    assert!(code.contains("print(\"Hi\")"), "first line was not replayed:\n{code}");
    assert!(code.contains("print(\"!\")"), "second line was not replayed:\n{code}");
    assert!(code.contains("return 5"), "return was not preserved:\n{code}");
    assert!(!code.contains("ipairs"), "decoder loop survived:\n{code}");
}

#[test]
fn refuses_output_replay_when_the_program_errors_after_printing() {
    let src = "print(\"before\") error(\"boom\")";
    let (code, sig) = check(src);
    assert!(sig.contains("before"), "{sig}");
    assert!(sig.contains("Error"), "{sig}");
    assert!(code.contains("error"), "an erroring program was replayed:\n{code}");
}

#[test]
fn refuses_output_replay_for_address_like_text() {
    let src = r#"local t = setmetatable({}, { __tostring = function() return "table: 0xdead" end })
print(t)"#;
    let (code, _sig) = check(src);
    assert!(code.contains("setmetatable"), "an address-like line was replayed:\n{code}");
}

#[test]
fn keeps_a_compact_output_loop_instead_of_expanding_it() {
    let src = r#"for i = 1, 100 do
  print(i)
end"#;
    let (code, sig) = check(src);
    assert!(code.contains("for "), "an ordinary output loop was expanded:\n{code}");
    assert!(sig.contains("100"), "{sig}");
}

#[test]
fn folds_a_gsub_callback_decoder() {
    // The callback is a closure, but string.gsub invokes it during the call and
    // never retains it. Refusing every closure meant the most common Lua string
    // decoder could not be evaluated at all.
    let src = r#"local function decode(s, key)
  local out = s:gsub(".", function(c)
    return string.char(bit32.bxor(string.byte(c), key))
  end)
  return out
end
local source = decode("\101\114\099\098\101\121\055\033\055\061\055\032", 23)
local f = load(source)
return f()"#;
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert_eq!(code.trim(), "return 42", "the gsub decoder was not folded:\n{code}");
}

#[test]
fn folds_string_conversion_of_primitives() {
    // tostring and string.format are deterministic for primitive values. The
    // sandbox runs with a certificate that aborts on any object rendering, so
    // allowing them does not bake in an address.
    let src = r#"local a = tostring(42)
local b = string.format("%d:%s", 7, "x")
local c = tostring(true)
return a .. "|" .. b .. "|" .. c"#;
    let (code, sig) = check(src);
    assert!(sig.contains("42|7:x|true"), "{sig}");
    assert_eq!(code.trim(), "return \"42|7:x|true\"", "{code}");
}

#[test]
fn folds_hex_float_text_with_lua_normalisation() {
    // Lua's `%a` and `%q` normalise subnormals to a leading 1 and reject
    // modifiers; a folded result must use the same text.
    let (code, sig) = check(
        r#"local a = string.format("%a", 5e-324)
           local b = string.format("%q", 5e-324)
           local c = string.format("%#.0g", 1)
           return a .. "|" .. b .. "|" .. c"#,
    );
    assert!(sig.contains("0x1p-1074"), "{sig}");
    assert_eq!(code.trim(), "return \"0x1p-1074|0x1p-1074|1.\"", "{code}");
}

#[test]
fn folds_string_format_with_integer_precision_and_alternate_forms() {
    // Compile-time folding shares the runtime formatter now; these forms used
    // to be computed by a partial duplicate and then rejected by verification.
    let (code, sig) = check(
        r#"local a = string.format("%.3d", 7)
           local b = string.format("%#.0f", 1)
           local c = string.format("%#.0e", 1)
           local d = string.format("%#.0x", 0)
           local e = string.format("%+08.3d", 7)
           return a .. "|" .. b .. "|" .. c .. "|" .. d .. "|" .. e"#,
    );
    assert!(sig.contains("007|1.|1.e+00||"), "{sig}");
    assert_eq!(code.trim(), "return \"007|1.|1.e+00||    +007\"", "{code}");
}

#[test]
fn refuses_string_conversion_of_an_object() {
    // The object rendering is not portable. The certificate run aborts, so the
    // fold is refused even when the text is only used through its length.
    let src = r#"local s = tostring({})
return #s"#;
    let (code, _) = check(src);
    assert!(code.contains("tostring"), "the object rendering was folded:\n{code}");

    let fmt = r#"local s = string.format("%s", {})
return s"#;
    // The two sandbox runs render the table at different addresses, so this
    // case is checked without the signature harness: the program must stay
    // unfolded.
    let code = deobfuscate_to_code(fmt);
    assert!(code.contains("format"), "the object rendering was folded:\n{code}");
}

#[test]
fn refuses_pointer_formatting_at_compile_time() {
    // `%p` works at runtime, but its spelling is the host's address. The fold
    // must be refused at both entry points: the direct literal evaluator and
    // the sandboxed library evaluator.
    let code = deobfuscate_to_code(r#"return string.format("%p", "x")"#);
    assert!(code.contains("format"), "the pointer text was folded:\n{code}");
    let code = deobfuscate_to_code(r#"local s = string.format("%p", "x") return #s"#);
    assert!(code.contains("format"), "the pointer text was folded:\n{code}");
}

#[test]
fn recovers_a_vm_decoded_payload_that_cannot_be_executed() {
    // The payload reads the host environment, so the whole program must not be
    // executed. The VM call itself is pure and folds to the decoded source,
    // which is the useful result: the loader is gone and the payload is text.
    let src = r#"local code = "\036\036\036\036\039\039\036\038\038\038\033\036\039\038\032\033\038"
local key = 37
local function vm(code, consts)
  local regs = {}
  local pc = 1
  while pc <= #code do
    local op = bit32.bxor(string.byte(code, pc), key)
    if op == 1 then
      regs[bit32.bxor(string.byte(code, pc + 1), key)] = consts[bit32.bxor(string.byte(code, pc + 2), key)]
      pc = pc + 3
    elseif op == 3 then
      local r = bit32.bxor(string.byte(code, pc + 1), key)
      local a = bit32.bxor(string.byte(code, pc + 2), key)
      local b = bit32.bxor(string.byte(code, pc + 3), key)
      regs[r] = regs[a] .. regs[b]
      pc = pc + 4
    else
      error("bad opcode")
    end
  end
  return regs[5]
end
local source = vm(code, { "local Players = game:Get", "Service(\"Players\") ", "return Players" })
local f = load(source)
return f()"#;
    let (code, _sig) = check(src);
    assert!(code.contains("game:GetService"), "the decoded payload was not recovered:\n{code}");
    assert!(!code.contains("while"), "the VM loop survived:\n{code}");
}

#[test]
fn refuses_a_closure_passed_to_an_unknown_function() {
    // keep() could store the closure and call it later. Folding calc() would
    // remove the closure creation while saved still points at it, so the call
    // must stay.
    let src = r#"local saved
local function keep(f) saved = f end
local function calc()
  keep(function() return 7 end)
  return 3
end
local x = calc()
return x + saved()"#;
    let (_code, sig) = check_passes(src);
    assert!(sig.contains("10"), "{sig}");
}

#[test]
fn refuses_a_callback_that_writes_shared_state() {
    let src = r#"local function decode(s)
  return (s:gsub(".", function(c)
    SIDE = c
    return c
  end))
end
local out = decode("ab")
return out, SIDE"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("\"ab\""), "{sig}");
    assert!(code.contains("SIDE"), "a side-effecting callback was folded away:\n{code}");
}

#[test]
fn folds_a_closed_bytecode_vm() {
    // A register machine in the shape real Lua VMs are written in: a byte
    // string, a constant pool, a register file and a dispatch loop guarded by
    // error("bad opcode"). The guard is unreachable here, and an error that
    // aborts the sandbox is never folded, so its presence must not stop
    // evaluation.
    let src = r#"local code = "\001\001\001\001\002\002\003\003\001\002"
local consts = { "Hello", " World" }
local regs = {}
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    local k = string.byte(code, pc + 2)
    regs[r] = consts[k]
    pc = pc + 3
  elseif op == 3 then
    local r = string.byte(code, pc + 1)
    local a = string.byte(code, pc + 2)
    local b = string.byte(code, pc + 3)
    regs[r] = regs[a] .. regs[b]
    pc = pc + 4
  else
    error("bad opcode")
  end
end
return regs[3]"#;
    let (code, sig) = check(src);
    assert!(sig.contains("Hello World"), "{sig}");
    assert_eq!(code.trim(), "return \"Hello World\"", "the VM was not folded:\n{code}");
}

#[test]
fn a_reached_error_is_never_folded() {
    let src = r#"local x = 2
if x > 1 then error("boom") end
return x"#;
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("error"), "a program that aborts was folded:\n{code}");
}

#[test]
fn refuses_whole_program_evaluation_with_an_unknown_global() {
    let src = "local t = os.time() return t";
    let (code, _sig) = check(src);
    assert!(code.contains("os.time"), "program reading an unknown global was evaluated:\n{code}");
}

#[test]
fn a_certified_environment_alias_folds_a_library_call() {
    // Both spellings of the stock global table appear in the same chunk. The
    // shared root-environment certificate proves that neither can have been
    // replaced, so the literal member is folded.
    let (code, sig) = check(
        r#"local G = _G
local f = getfenv
return G.string.sub("abcdef", 2, 3)"#,
    );
    assert!(sig.contains("bc"), "{sig}");
    assert!(code.contains("\"bc\""), "the library read was not folded:\n{code}");
}

#[test]
fn a_certified_dead_gate_does_not_block_a_closed_region_fold() {
    // The gate is never called, but its `_G` and `getfenv` reads are still in
    // the module. Without the certificate the structural scan treats them as
    // an environment escape, so the deterministic chunk after them never
    // executes. The comparison is a table identity test and cannot be
    // constant-propagated, so only the closed-region or whole-program probe
    // can produce 42.
    let (code, sig) = check(
        r#"local function gate()
  local y = _G
  local Z = getfenv
  return Z() or y
end
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
    );
    assert_eq!(sig, "Completed|[42]|[]");
    assert!(code.contains("42"), "the closed chunk was not folded:\n{code}");
}

#[test]
fn the_root_environment_certificate_refuses_every_escape() {
    // Every refused source is its control with one offending write or call
    // inserted. The control must still fold, so the refusal comes from the
    // escape and not from the shape of the chunk. A deterministic region that
    // reads `_G` cannot be folded by propagation alone: the comparison is a
    // table identity test, so a control that prints 42 proves the probe ran.
    let cases: &[(&str, &str, &str)] = &[
        (
            "a write through a _G alias",
            r#"local G = _G
G.string = {}
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "a dynamic _G write",
            r#"local key = "x"
_G[key] = 1
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local key = "x"
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "setfenv",
            r#"setfenv(1, {})
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "an aliased setfenv",
            r#"local f = setfenv
f(1, {})
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "a getfenv level argument",
            r#"local G = getfenv(2)
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = getfenv()
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "a loader with a custom environment",
            // The environment is a local table, so the loader is not a
            // compile-time candidate and its call stays. The loaded function
            // is called as well: compiling a chunk has no effect, so
            // dead-code elimination may legally drop an unused loader and
            // the certificate then holds again.
            r#"local env = {}
local f = load("return 1", "", "t", env)
f()
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "an _ENV rebinding",
            r#"_ENV = {}
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "the environment passed to a call",
            r#"local G = _G
local ignored = f(G)
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
        (
            "a metatable installed on the environment",
            r#"setmetatable(_G, {})
local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
            r#"local G = _G
local x = (G == _G) and 20 or 0
return x + 22"#,
        ),
    ];
    for (name, refused, control) in cases {
        let (code, _sig) = check(refused);
        assert!(
            !code.contains("42"),
            "{name} was folded despite the escape:\n{code}"
        );
        let (code, sig) = check(control);
        assert!(
            code.contains("42"),
            "the control for {name} did not fold:\n{code}\n{sig}"
        );
    }
}

#[test]
fn a_literal_table_result_survives_its_own_replay() {
    // The result is already the replay, so the pass must be a fixed point and
    // report no rewrite rather than replacing the constructor with itself.
    let src = "return { 1, 2, 3 }";
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("{ 1, 2, 3 }") || code.contains("{1, 2, 3}"), "table result was mishandled:\n{code}");
}

#[test]
fn folds_a_computed_table_result() {
    let (code, sig) = check(
        r#"local t = {}
t[1] = "x"
t[2] = 2
t.k = "v"
return t"#,
    );
    assert!(sig.contains("table") || sig.contains("x"), "{sig}");
    assert!(code.contains(r#"return { "x", 2, k = "v" }"#), "table result was not serialised:\n{code}");
    assert!(!code.contains("t[1]"), "the table build survived:\n{code}");
}

#[test]
fn folds_a_generalized_iteration_sum() {
    // Luau iterates a table directly, without `pairs`. The order is still
    // unspecified, so the integer-accumulator proof applies exactly as for
    // pairs; += marks the dialect as Luau, where the runtime iterates the
    // table instead of calling it as an iterator function.
    let (code, sig) = check(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in t do
  total += v
end
return total"#,
    );
    assert_eq!(sig, "Completed|[6]|[]");
    assert_eq!(code.trim(), "return 6", "generalized sum was not folded:\n{code}");
}

#[test]
fn refuses_a_generalized_iteration_with_an_order_dependent_update() {
    // Subtraction depends on the iteration order, so no type certificate can
    // make the result portable.
    let code = deobfuscate_to_code(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in t do
  total -= v
end
return total"#,
    );
    assert!(code.contains("for "), "an order-dependent fold survived:\n{code}");
}

#[test]
fn folds_an_order_independent_pairs_sum() {
    let (code, sig) = check(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
return total"#,
    );
    assert_eq!(sig, "Completed|[6]|[]");
    assert_eq!(code.trim(), "return 6", "reduction was not folded:\n{code}");
}

#[test]
fn folds_a_pairs_count_and_a_bitwise_fold() {
    let (code, _) = check(
        r#"local t = { a = 1, b = 2, c = 5 }
local n = 0
for k, v in pairs(t) do
  n = n + 1
end
return n"#,
    );
    assert_eq!(code.trim(), "return 3", "count was not folded:\n{code}");
    let (code, _) = check(
        r#"local t = { 1, 2, 4 }
local s = 0
for k, v in next, t do
  s = s | v
end
return s"#,
    );
    assert_eq!(code.trim(), "return 7", "bitwise fold was not folded:\n{code}");
}

#[test]
fn folds_a_pairs_loop_that_builds_a_table() {
    let (code, _sig) = check(
        r#"local source = { a = 1, b = 2 }
local out = {}
for k, v in pairs(source) do
  out[k] = v * 2
end
return out"#,
    );
    assert!(
        !code.contains("pairs"),
        "an order-independent table build was not folded:\n{code}"
    );
    assert!(
        code.contains("a = 2") && code.contains("b = 4"),
        "the built table was not serialised:\n{code}"
    );
}

#[test]
fn folds_a_pairs_fold_over_an_inline_literal_constructor() {
    let (code, sig) = check(
        r#"local total = 0
for k, v in pairs({ a = 1, b = 2, c = 3 }) do
  total = total + v
end
return total"#,
    );
    assert_eq!(sig, "Completed|[6]|[]");
    assert_eq!(
        code.trim(),
        "return 6",
        "an inline-subject fold was not folded:\n{code}"
    );
}

#[test]
fn folds_a_pairs_build_over_an_inline_literal_constructor() {
    let (code, _sig) = check(
        r#"local out = {}
for k, v in pairs({ 4, 5 }) do
  out[k] = v * 2
end
return out"#,
    );
    assert!(
        !code.contains("pairs"),
        "an inline-subject build was not folded:\n{code}"
    );
    assert!(
        code.contains('8') && code.contains("10"),
        "the built table was not serialised:\n{code}"
    );
}

#[test]
fn refuses_an_inline_constructor_subject_with_an_impure_field() {
    // The neutralising probe clears the whole iterator expression, so a call
    // inside an inline subject would never reach the purity scan. Only a
    // literal-only constructor is accepted; otherwise a random draw could be
    // baked into the output as a constant.
    let src = r#"local total = 0
for k, v in pairs({ math.random(1, 100) }) do
  total = total + v
end
return total"#;
    let (code, _sig) = check(src);
    assert!(
        code.contains("math.random"),
        "a random draw was folded through an inline iterator subject:\n{code}"
    );
}

#[test]
fn folds_a_pairs_loop_that_builds_an_inverse_map() {
    let (code, _sig) = check(
        r#"local source = { x = "a", y = "b" }
local out = {}
for k, v in pairs(source) do
  out[v] = k
end
return out.a .. out.b"#,
    );
    assert!(
        !code.contains("pairs"),
        "the inverse map loop was not folded:\n{code}"
    );
    assert!(
        code.contains("\"xy\""),
        "the decoded result was not folded:\n{code}"
    );
}

#[test]
fn folds_a_generalized_iteration_table_build() {
    // The strict pragma selects Luau; a bare table in a generic-for is also
    // valid Lua syntax, where the table would be called as the iterator
    // function and the loop would raise instead of iterating.
    let (code, _sig) = check(
        r#"--!strict
local source = { a = 1, b = 2 }
local out = {}
for k, v in source do
  out[k] = v + 1
end
return out.a + out.b"#,
    );
    assert_eq!(
        code.trim(),
        "return 5",
        "the generalized build loop was not folded:\n{code}"
    );
}

#[test]
fn refuses_a_build_loop_whose_value_reads_the_output() {
    let src = r#"local source = { a = 1, b = 2 }
local out = {}
for k, v in pairs(source) do
  out[k] = (out[k] or 0) + v
end
return out"#;
    let code = deobfuscate_to_code(src);
    assert!(
        code.contains("pairs"),
        "a build that reads its own partial output was folded:\n{code}"
    );
}

#[test]
fn refuses_an_inverse_map_with_repeated_values() {
    let src = r#"local source = { x = "a", y = "a" }
local out = {}
for k, v in pairs(source) do
  out[v] = k
end
return out.a"#;
    let code = deobfuscate_to_code(src);
    assert!(
        code.contains("pairs"),
        "a repeated subject value was treated as a distinct key:\n{code}"
    );
}

#[test]
fn folds_a_build_that_is_returned_with_another_value() {
    let (code, _sig) = check(
        r#"local source = { a = 1, b = 2 }
local out = {}
for k, v in pairs(source) do
  out[k] = v * 2
end
return out, out.a"#,
    );
    assert!(
        !code.contains("pairs"),
        "a build returned with an indexed value was not folded:\n{code}"
    );
    assert!(
        code.contains("a = 2") && code.contains(", 2"),
        "the returned table or its read was not replayed:\n{code}"
    );
}

#[test]
fn refuses_an_inverse_map_over_a_mutated_subject() {
    let src = r#"local source = { x = "a", y = "b" }
source.z = "a"
local out = {}
for k, v in pairs(source) do
  out[v] = k
end
return out.a"#;
    let code = deobfuscate_to_code(src);
    assert!(
        code.contains("pairs"),
        "a mutated inverse-map subject was folded:
{code}"
    );
}

#[test]
fn refuses_a_build_that_exposes_the_table() {
    let src = r#"local source = { [1] = "a", [2] = "b" }
local out = {}
for k, v in pairs(source) do
  out[k] = v
end
return #out"#;
    let code = deobfuscate_to_code(src);
    assert!(
        code.contains("pairs"),
        "a bare use of the built table was folded:\n{code}"
    );
}

#[test]
fn refuses_a_pairs_reduction_with_a_float_entry() {
    // A float addend makes the running sum a float, so the final type cannot
    // certify exact integer folding; the order could change the rounding.
    let src = r#"local t = { a = 1, b = 2.5 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
return total"#;
    let code = deobfuscate_to_code(src);
    assert!(code.contains("pairs"), "a float reduction was folded:\n{code}");
}

#[test]
fn refuses_a_pairs_reduction_on_an_escaping_table() {
    // setmetatable is a call with the subject as an argument, so the table
    // could carry a __pairs metamethod that changes what iteration means.
    let src = r#"local t = { a = 1, b = 2 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
setmetatable(t, { __index = function() return 100 end })
return total"#;
    let code = deobfuscate_to_code(src);
    assert!(code.contains("pairs"), "an escaping subject was folded:\n{code}");
}

#[test]
fn refuses_a_pairs_reduction_with_a_reassigned_accumulator() {
    let src = r#"local t = { a = 1, b = 2 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
total = total + 1
return total"#;
    let code = deobfuscate_to_code(src);
    assert!(code.contains("pairs"), "a reassigned accumulator was folded:\n{code}");
}

#[test]
fn refuses_a_second_unsanctioned_pairs_loop() {
    // The second loop feeds the same accumulator, so its update is not the
    // certified two-write shape. The first reduction must not sanction it.
    let src = r#"local t = { a = 1, b = 2 }
local u = { a = 10 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
for k, v in pairs(u) do
  total = total + v
end
return total"#;
    let code = deobfuscate_to_code(src);
    assert!(code.contains("pairs"), "an unsanctioned loop was folded:\n{code}");
}

#[test]
fn folds_a_pairs_reduction_inside_a_certified_helper() {
    // The helper's parameter is a fresh literal table at every folded call
    // site, and the returned Int certifies that every entry was an integer.
    let code = deobfuscate_to_code(
        r#"local function total(t)
  local s = 0
  for k, v in pairs(t) do
    s = s + v
  end
  return s
end
local x = total({ a = 1, b = 2, c = 3 })
sink(x)"#,
    );
    assert!(!code.contains("pairs"), "helper reduction survived:\n{code}");
    assert_eq!(code.trim(), "sink(6)", "helper result was not folded:\n{code}");
}

#[test]
fn folds_a_generalized_iteration_helper() {
    // The same parameter-subject proof covers Luau's direct table iteration.
    // += keeps the module in the Luau dialect, where the loop means iteration
    // rather than a call through an iterator value.
    let code = deobfuscate_to_code(
        r#"local function total(t)
  local s = 0
  for k, v in t do
    s += v
  end
  return s
end
local x = total({ a = 1, b = 2, c = 3 })
sink(x)"#,
    );
    assert!(!code.contains("for "), "helper reduction survived:\n{code}");
    assert_eq!(code.trim(), "sink(6)", "helper result was not folded:\n{code}");
}

#[test]
fn folds_two_calls_of_a_certified_helper() {
    let code = deobfuscate_to_code(
        r#"local function total(t)
  local s = 0
  for k, v in pairs(t) do
    s = s + v
  end
  return s
end
local x = total({ a = 1, b = 2 }) + total({ c = 3, d = 4 })
sink(x)"#,
    );
    assert!(!code.contains("pairs"), "helper reduction survived:\n{code}");
    assert_eq!(code.trim(), "sink(10)", "helper results were not folded:\n{code}");
}

#[test]
fn refuses_a_helper_reduction_with_a_float_entry() {
    let code = deobfuscate_to_code(
        r#"local function total(t)
  local s = 0
  for k, v in pairs(t) do
    s = s + v
  end
  return s
end
local x = total({ a = 1.5, b = 2 })
sink(x)"#,
    );
    assert!(code.contains("pairs"), "a float helper reduction was folded:\n{code}");
}

#[test]
fn refuses_a_helper_that_transforms_the_accumulator() {
    // `s * 2` is an integer for integer input, but the return value no longer
    // certifies the fold itself, so the helper is refused.
    let code = deobfuscate_to_code(
        r#"local function total(t)
  local s = 0
  for k, v in pairs(t) do
    s = s + v
  end
  return s * 2
end
local x = total({ a = 1, b = 2 })
sink(x)"#,
    );
    assert!(code.contains("pairs"), "a transformed helper result was folded:\n{code}");
}

#[test]
fn refuses_a_helper_reduction_with_a_reassigned_subject() {
    let code = deobfuscate_to_code(
        r#"local function total(t)
  t = { a = 100 }
  local s = 0
  for k, v in pairs(t) do
    s = s + v
  end
  return s
end
local x = total({ a = 1, b = 2 })
sink(x)"#,
    );
    assert!(code.contains("pairs"), "a reassigned subject was folded:\n{code}");
}

#[test]
fn replays_a_table_key_past_the_array_part() {
    // The key lives in the hash part, so the replay must keep the array part
    // at [1] and add an explicit [3] = 3 field instead of growing the list.
    let src = r#"local t = {}
t[1] = 1
t[3] = 3
return t"#;
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("[3] = 3"), "a sparse key was not replayed:\n{code}");
}

#[test]
fn refuses_a_shared_table_result() {
    let src = r#"local t = { 1 }
return t, t"#;
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("return t, t"), "a shared table identity was duplicated:\n{code}");
}

#[test]
fn refuses_a_cyclic_table_result() {
    let src = r#"local t = {}
t.self = t
return t"#;
    let mut module = lower(src);
    deobfuscate(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("t.self = t"), "a cyclic table was serialised:\n{code}");
}

#[test]
fn evaluates_a_closed_program_through_load() {
    let src = "local f = load(\"return 6 * 7\") return f()";
    let (code, sig) = check(src);
    assert!(sig.contains("42"), "{sig}");
    assert!(code.contains("42"), "load call was not evaluated:\n{code}");
}

#[test]
fn evaluates_a_closed_program_with_a_decoded_load_argument() {
    let src = r#"local S = string
local chars = { 78, 105, 113, 102, 107, 110, 99 }
local key = 7
local function dec()
  local out = {}
  for i = 1, #chars do
    out[i] = S.char(bit32.bxor(chars[i], key))
  end
  return table.concat(out)
end
local f = load("return ... .. '!'")
return f(dec())"#;
    let (code, sig) = check(src);
    assert!(sig.contains("Invalid!"), "{sig}");
    assert!(code.contains("\"Invalid!\""), "combined payload was not evaluated:\n{code}");
}

#[test]
fn refuses_to_evaluate_a_load_that_reads_an_unknown_global() {
    let src = "local f = load(\"return os.time()\") return f()";
    let (code, _sig) = check(src);
    assert!(code.contains("load"), "unfaithful load was evaluated:\n{code}");
}

#[test]
fn refuses_to_evaluate_a_load_that_writes_a_global() {
    let src = "local f = load(\"g = 1 return g\") return f()";
    let (code, _sig) = check(src);
    assert!(code.contains("load"), "global-writing load was evaluated:\n{code}");
}

#[test]
fn evaluates_a_closed_program_with_helper_varargs() {
    let src = "local function f(...) return select(\"#\", ...) end return f(1, 2, 3)";
    let (code, sig) = check(src);
    assert!(sig.contains("3"), "{sig}");
    assert!(code.contains("return 3"), "helper varargs were not evaluated:\n{code}");
}

#[test]
fn refuses_whole_program_evaluation_of_order_dependent_table_iteration() {
    // Luau generalized iteration over a table has unspecified order. An
    // integer sum is order-independent, but subtraction and a positional
    // base-10 accumulation observe the order, so they must survive.
    for src in [
        "local t = { 10, 20, 30 } local sum = 0 for _, v in t do sum -= v end return sum",
        "local t = { 10, 20, 30 } local sum = 0 for _, v in t do sum = sum * 10 + v end return sum",
    ] {
        let mut module = lower(src);
        deobfuscate(&mut module);
        let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
        assert!(code.contains("for"), "order-dependent iteration was folded:\n{code}");
    }
}

#[test]
fn evaluates_a_closed_program_using_a_loaded_closure() {
    let src = r#"local make = load("local n = 0 return function() n = n + 1 return n end")
local counter = make()
counter()
return counter() + 10"#;
    let (code, sig) = check(src);
    assert!(sig.contains("12"), "{sig}");
    assert!(code.contains("12"), "loaded closure was not evaluated:\n{code}");
}

#[test]
fn fixpoint_is_idempotent() {
    let src = "local function f(a) return a * 2 end local x = f(3) + 1 return x";
    let mut module = lower(src);
    let config = TransformConfig::default();
    let first = transform(&mut module, &config);
    assert!(first.total_changes > 0);
    let second = transform(&mut module, &config);
    assert_eq!(second.total_changes, 0, "pipeline did not reach a fixpoint: {second:?}");
}

#[test]
fn evaluates_pure_decoder_on_literals() {
    let src = "local function dec(s, k)\n\
  local out = {}\n\
  for i = 1, #s do out[i] = string.char(bit32.bxor(string.byte(s, i), k)) end\n\
  return table.concat(out)\n\
end\n\
return dec(\x22\x5c111\x5c110\x22, 7)";
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.evaluated_calls, 1, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("\x22hi\x22"), "decoder was not folded:\n{code}");
    assert!(!code.contains("function"), "decoder survived:\n{code}");
}

#[test]
fn refuses_decoder_with_upvalue_state() {
    let src = "local x = 0\n\
local function dec(s) x = x + 1 return s end\n\
return dec(\x22a\x22), x";
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.evaluated_calls, 0, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
}

#[test]
fn refuses_decoder_reading_unknown_global() {
    let src = "local function dec(s) return s .. tostring(tick()) end return dec(\x22a\x22)";
    let mut module = lower(src);
    let report = deobfuscate(&mut module);
    assert_eq!(report.evaluated_calls, 0, "{report:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
}

#[test]
fn evaluates_nested_decoder_calls() {
    let src = "local function wrap(s) return \x22<\x22 .. s .. \x22>\x22 end\n\
return wrap(wrap(\x22x\x22))";
    let mut module = lower(src);
    deobfuscate(&mut module);
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&run(src)));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("\x22<<x>>\x22"), "nested calls not folded:\n{code}");
}

#[test]
fn unrolls_a_bounded_loop_and_folds_each_iteration() {
    let src = r#"local out = {}
for i = 1, 3 do
  out[i] = string.char(string.byte("abc", i) + 0)
end
print(table.concat(out))
return table.concat(out)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "loop survived:\n{code}");
    assert!(!code.contains("string.byte"), "iteration was not folded:\n{code}");
    assert!(!code.contains("out"), "dead table survived:\n{code}");
    assert!(code.contains("\"abc\""), "unrolled result was not folded:\n{code}");
    assert!(sig.contains("abc"), "{sig}");
}

#[test]
fn unrolls_a_pure_loop_beyond_the_small_budget() {
    let src = r#"local acc = 0
for i = 1, 30 do
  acc = acc + i
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "a pure 30-iteration loop survived:\n{code}");
    assert!(sig.contains("465"), "{sig}");
    assert!(code.contains("465"), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_long_payload_loop_beyond_the_old_budget() {
    // A 300-byte payload builder is local computation: it must expand even
    // though a side-effecting loop is capped much lower.
    let src = r#"local code = {}
for i = 1, 300 do
  code[i] = string.char((i % 26) + 65)
end
return table.concat(code)"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "a pure 300-iteration loop survived:\n{code}");
    assert!(sig.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"), "{sig}");
    assert!(!code.contains("table.concat"), "the payload was not folded:\n{code}");
}

#[test]
fn extends_unrolling_for_pure_library_calls() {
    let src = r#"local acc = 0
for i = 1, 40 do
  acc = acc + math.floor(i / 2)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "a pure library loop survived:\n{code}");
    assert!(sig.contains("400"), "{sig}");
    assert!(code.contains("400"), "library loop result was not folded:\n{code}");
}

#[test]
fn extends_unrolling_for_an_aliased_library_call() {
    let src = r#"local m = math
local acc = 0
for i = 1, 40 do
  acc = acc + m.abs(-i)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "an aliased library loop survived:\n{code}");
    assert!(sig.contains("820"), "{sig}");
    assert!(code.contains("820"), "aliased library result was not folded:\n{code}");
}

#[test]
fn keeps_a_large_loop_with_a_mutating_library_call() {
    let src = r#"local t = {}
for i = 1, 40 do
  table.insert(t, i)
end
return #t"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("for "), "a mutating library loop was expanded:\n{code}");
    assert!(code.contains("table.insert"), "the mutation disappeared:\n{code}");
    assert!(sig.contains("40"), "{sig}");
}

#[test]
fn keeps_a_large_loop_when_the_library_was_replaced() {
    let src = r#"math.floor = function(v)
  return v
end
local acc = 0
for i = 1, 40 do
  acc = acc + math.floor(i)
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("for "), "a replaced library loop was expanded:\n{code}");
    assert!(sig.contains("820"), "{sig}");
}

#[test]
fn keeps_a_large_loop_that_calls_a_printing_closure() {
    let src = r#"local function say(v)
  print(v)
end
for i = 1, 40 do
  say(i)
end"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("for "), "a loop calling a printing closure was expanded:\n{code}");
    assert!(code.contains("print"), "the observable call disappeared:\n{code}");
    assert!(sig.contains("40"), "{sig}");
}

#[test]
fn keeps_a_large_loop_with_observable_calls() {
    let src = r#"local acc = 0
for i = 1, 30 do
  print(i)
  acc = acc + i
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("for "), "a loop with output was expanded:\n{code}");
    assert!(code.contains("print"), "loop body disappeared:\n{code}");
    assert!(sig.contains("465"), "{sig}");
}

#[test]
fn unrolls_a_literal_bytecode_interpreter_beyond_the_small_budget() {
    let src = r#"local ops = { 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4 }
local pc = 1
local acc = 0
while pc <= #ops do
  local op = ops[pc]
  if op == 1 then
    acc = acc + 3
  elseif op == 2 then
    acc = acc * 2
  elseif op == 3 then
    acc = acc - 1
  else
    acc = acc + 7
  end
  pc = pc + 1
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "a 20-step interpreter survived:\n{code}");
    assert!(sig.contains("372"), "{sig}");
    assert!(code.contains("372"), "interpreter result was not folded:\n{code}");
}

#[test]
fn refuses_to_unroll_a_pure_loop_above_the_hard_cap() {
    let src = r#"local acc = 0
for i = 1, 600 do
  acc = acc + 1
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("for "), "a loop above the hard cap was expanded:\n{code}");
    assert!(sig.contains("600"), "{sig}");
}

#[test]
fn unrolls_ipairs_over_a_literal_array() {
    let src = r#"local out = ""
for i, v in ipairs({ "a", "b", "c" }) do
  out = out .. i .. v
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("ipairs"), "ipairs survived:\n{code}");
    assert!(sig.contains("1a2b3c"), "{sig}");
    assert!(code.contains("\"1a2b3c\""), "array loop was not folded:\n{code}");
}

#[test]
fn unrolls_ipairs_over_a_frozen_local_array_beyond_the_small_budget() {
    let src = r#"local data = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30 }
local acc = 0
for _, v in ipairs(data) do
  acc = acc + v
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("ipairs"), "ipairs loop survived:\n{code}");
    assert!(sig.contains("465"), "{sig}");
    assert!(code.contains("465"), "long array loop was not folded:\n{code}");
}

#[test]
fn unrolls_a_single_variable_ipairs_loop() {
    let src = r#"local out = ""
for i in ipairs({ "a", "b" }) do
  out = out .. i
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("ipairs"), "single-variable ipairs survived:\n{code}");
    assert!(sig.contains("12"), "{sig}");
    assert!(code.contains("\"12\""), "index loop was not folded:\n{code}");
}

#[test]
fn keeps_ipairs_when_the_array_is_mutated() {
    let src = r#"local data = { 1, 2, 3 }
data[2] = 5
local acc = 0
for _, v in ipairs(data) do
  acc = acc + v
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("ipairs"), "a mutated array was unrolled:\n{code}");
    assert!(sig.contains("9"), "{sig}");
}

#[test]
fn keeps_ipairs_when_a_closure_can_mutate_the_array() {
    let src = r#"local data = { 1, 2, 3 }
local function poke()
  data[1] = 9
end
for _, v in ipairs(data) do
  if v == 1 then
    poke()
  end
end
return data[1]"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("ipairs"), "an escaping array was unrolled:\n{code}");
    assert!(sig.contains("9"), "{sig}");
}

#[test]
fn keeps_ipairs_with_an_escaping_break() {
    let src = r#"local data = { 1, 2, 3 }
local acc = 0
for i, v in ipairs(data) do
  acc = acc + v
  if i == 2 then break end
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("ipairs"), "a loop with break was unrolled:\n{code}");
    assert!(sig.contains("3"), "{sig}");
}

#[test]
fn refuses_ipairs_when_the_value_is_captured() {
    let src = r#"local data = { 1, 2, 3 }
local fns = {}
for _, v in ipairs(data) do
  fns[#fns + 1] = function()
    return v
  end
end
return type(fns[1])"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("ipairs"), "a captured value was unrolled:\n{code}");
    assert!(sig.contains("function"), "{sig}");
}

#[test]
fn refuses_ipairs_when_the_global_was_replaced() {
    let src = r#"ipairs = function(t)
  return function()
    return nil
  end, t, 0
end
local acc = 0
for _, v in ipairs({ 1, 2, 3 }) do
  acc = acc + v
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("ipairs"), "a replaced ipairs was treated as builtin:\n{code}");
    assert!(sig.contains("0"), "{sig}");
}

#[test]
fn unrolls_a_repeat_until_counter_loop() {
    let src = r#"local i = 0
local acc = 0
repeat
  i = i + 1
  acc = acc + i
until i >= 5
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "repeat loop survived:\n{code}");
    assert!(sig.contains("15"), "{sig}");
    assert!(code.contains("15"), "repeat result was not folded:\n{code}");
}

#[test]
fn runs_a_repeat_body_once_when_the_condition_is_already_false() {
    let src = r#"local i = 10
repeat
  i = i + 1
until i > 10
return i"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "repeat loop survived:\n{code}");
    assert!(sig.contains("11"), "{sig}");
    assert!(code.contains("11"), "single repeat iteration was not folded:\n{code}");
}

#[test]
fn refuses_a_repeat_with_an_escaping_break() {
    let src = r#"local i = 0
repeat
  i = i + 1
  if i == 3 then break end
until i >= 5
return i"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("repeat"), "a loop with break was unrolled:\n{code}");
    assert!(sig.contains("3"), "{sig}");
}

#[test]
fn refuses_repeat_unrolling_when_a_closure_captures_the_counter() {
    let src = r#"local i = 0
local function read()
  return i
end
repeat
  i = i + 1
until i >= 3
return read()"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("repeat"), "a captured counter was unrolled:\n{code}");
    assert!(sig.contains("3"), "{sig}");
}

#[test]
fn keeps_a_long_repeat_with_observable_calls() {
    let src = r#"local i = 0
repeat
  i = i + 1
  print(i)
until i >= 20"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("repeat"), "an observable repeat loop was expanded:\n{code}");
    assert!(code.contains("print"), "the body disappeared:\n{code}");
    assert!(sig.contains("20"), "{sig}");
}

#[test]
fn unrolls_a_negative_step_loop() {
    let src = r#"local s = ""
for i = 3, 1, -1 do
  s = s .. i
end
return s"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("for "), "loop survived:\n{code}");
    assert!(sig.contains("321"), "{sig}");
    assert!(code.contains("\"321\""), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_zero_trip_loop_away() {
    let src = r#"for i = 2, 1 do
  print("no")
end
return 1"#;
    let (code, _) = check_passes(src);
    assert!(!code.contains("for "), "dead loop survived:\n{code}");
    assert!(!code.contains("print"), "dead body survived:\n{code}");
}

#[test]
fn refuses_to_unroll_a_captured_loop_variable() {
    let src = r#"local fs = {}
for i = 1, 2 do
  fs[i] = function() return i end
end
return fs[1]()"#;
    let (code, _) = check_passes(src);
    assert!(code.contains("for "), "a captured loop variable was unrolled:\n{code}");
}

#[test]
fn refuses_to_unroll_a_loop_with_a_break() {
    let src = r#"local out = ""
for i = 1, 3 do
  if i == 2 then break end
  out = out .. i
end
return out"#;
    let (code, _) = check_passes(src);
    assert!(code.contains("for "), "a loop with break was unrolled:\n{code}");
}

#[test]
fn refuses_to_unroll_a_loop_that_assigns_its_variable() {
    let src = r#"local out = 0
for i = 1, 2 do
  i = i + 1
  out = out + i
end
return out"#;
    let (code, _) = check_passes(src);
    assert!(code.contains("for "), "a loop that mutates its variable was unrolled:\n{code}");
}

#[test]
fn unrolls_a_bounded_while_loop_and_preserves_the_final_counter() {
    let src = r#"local pc = 1
local acc = 0
while pc < 4 do
  acc = acc + pc
  pc = pc + 1
end
return acc * 100 + pc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(sig.contains("604"), "{sig}");
    assert!(code.contains("604"), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_while_loop_with_a_step_and_a_table_read() {
    let src = r#"local ops = { 2, 3, 4 }
local pc = 1
local acc = 0
while pc <= 3 do
  acc = acc + ops[pc]
  pc = pc + 1
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(!code.contains("ops"), "table reads were not folded:\n{code}");
    assert!(sig.contains("9"), "{sig}");
}

#[test]
fn unrolls_a_while_loop_with_a_two_step_increment() {
    let src = r#"local pc = 1
local out = ""
while pc <= 5 do
  out = out .. pc
  pc = pc + 2
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(sig.contains("135"), "{sig}");
    assert!(code.contains("\"135\""), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_while_loop_with_a_negative_step() {
    let src = r#"local pc = 5
local out = ""
while pc >= 1 do
  out = out .. pc
  pc = pc - 2
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(sig.contains("531"), "{sig}");
    assert!(code.contains("\"531\""), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_while_loop_whose_increment_comes_first() {
    let src = r#"local pc = 1
local out = ""
while pc <= 3 do
  pc = pc + 1
  out = out .. pc
end
return out .. ":" .. pc"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(sig.contains("234:4"), "{sig}");
    assert!(code.contains("\"234:4\""), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_while_loop_with_the_increment_in_the_middle() {
    let src = r#"local pc = 1
local out = ""
while pc <= 3 do
  out = out .. "x" .. pc
  pc = pc + 1
  out = out .. "y" .. pc
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(sig.contains("x1y2x2y3x3y4"), "{sig}");
    assert!(code.contains("\"x1y2x2y3x3y4\""), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_table_field_counter_with_a_mid_loop_call() {
    // A counter kept in a table field is unrolled when the table is a confined
    // constructor: every access goes through a literal key, so the forward walk
    // sees every write. The mid-loop call becomes a literal argument.
    let src = r#"local s = { i = 0, total = 0 }
while s.i < 4 do
  s.i = s.i + 1
  s.total = s.total + s.i
  if s.i == 3 then
    print(s.total)
  end
end
return s.total"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "loop survived:\n{code}");
    assert!(code.contains("print(6)"), "mid-loop call was not folded:\n{code}");
    assert!(sig.contains("10"), "{sig}");
    assert!(code.contains("10"), "loop result was not folded:\n{code}");
}

#[test]
fn unrolls_a_table_field_repeat_loop() {
    let src = r#"local s = { i = 0 }
repeat
  s.i = s.i + 1
until s.i >= 3
return s.i"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("repeat"), "loop survived:\n{code}");
    assert!(sig.contains("3"), "{sig}");
    assert!(code.contains("3"), "final field value was not folded:\n{code}");
}

#[test]
fn refuses_a_table_field_loop_when_the_table_escapes() {
    // Passing the table to an unmodelled library call lets the callee mutate
    // it, so no field value is stable and the loop must stay.
    let src = r#"local s = { i = 0 }
while s.i < 2 do
  s.i = s.i + 1
  table.sort(s, function(a, b) return a < b end)
end
return s.i"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("while"), "escaping table was unrolled:\n{code}");
}

#[test]
fn refuses_a_table_field_loop_with_a_computed_key_write() {
    // s[k] could alias the cursor, so the substitution proof does not hold.
    let src = r#"local s = { i = 0 }
local k = "i"
while s.i < 2 do
  s.i = s.i + 1
  s[k] = 99
end
return s.i"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("while"), "computed-key loop was unrolled:\n{code}");
    assert!(sig.contains("99"), "{sig}");
}

#[test]
fn refuses_a_table_field_loop_with_a_whole_table_write() {
    // The reassignment replaces the table the cursor lives in, so the loop is
    // no longer a field induction and the copies would use the wrong object.
    let src = r#"local s = { i = 0 }
while s.i < 2 do
  s.i = s.i + 1
  s = { i = 5 }
end
return s.i"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("while"), "reassigned table was unrolled:\n{code}");
    assert!(sig.contains("5"), "{sig}");
}

#[test]
fn unrolls_a_while_true_loop_with_a_leading_counter_guard() {
    let src = r#"local pc = 1
local out = ""
while true do
  if pc > 3 then break end
  out = out .. pc
  pc = pc + 1
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(!code.contains("while"), "guarded loop survived:\n{code}");
    assert!(sig.contains("123"), "{sig}");
    assert!(code.contains("\"123\""), "loop result was not folded:\n{code}");
}

#[test]
fn refuses_a_while_true_loop_with_a_trailing_guard() {
    // A trailing guard is a do-while: the body runs once before the exit test,
    // which is not the same as a leading guard.
    let src = r#"local pc = 1
local out = ""
while true do
  out = out .. pc
  pc = pc + 1
  if pc > 3 then break end
end
return out"#;
    let (code, sig) = check_passes(src);
    assert!(code.contains("while"), "a trailing-guard loop was unrolled:\n{code}");
    assert!(sig.contains("123"), "{sig}");
}

#[test]
fn unrolls_a_zero_trip_while_loop_away() {
    let src = r#"local pc = 5
while pc < 4 do
  print("no")
  pc = pc + 1
end
return 1"#;
    let (code, _) = check_passes(src);
    assert!(!code.contains("while"), "dead loop survived:\n{code}");
    assert!(!code.contains("print"), "dead body survived:\n{code}");
}

#[test]
fn refuses_to_unroll_a_while_loop_with_an_unknown_initial_value() {
    // The number of main-chunk varargs is runtime state, not a literal.
    let (code, _) = check_passes(
        r#"local pc = #(...)
local acc = 0
while pc <= 3 do
  acc = acc + pc
  pc = pc + 1
end
return acc"#,
    );
    assert!(code.contains("while"), "a loop with an unknown counter was unrolled:\n{code}");
}

#[test]
fn refuses_to_unroll_a_while_loop_that_writes_its_counter_in_the_body() {
    let (code, _) = check_passes(
        r#"local pc = 1
local acc = 0
while pc <= 3 do
  pc = pc + 1
  pc = pc + 1
  acc = acc + pc
end
return acc"#,
    );
    assert!(code.contains("while"), "a loop that mutates its counter twice was unrolled:\n{code}");
}

#[test]
fn refuses_to_unroll_a_while_loop_with_a_break() {
    // The start store is not adjacent to the loop (the accumulator sits
    // between them), so the counted-while canonicalisation now owns this
    // shape. Target the unroll pass directly to prove it refuses a body with
    // a break; the loop may otherwise become a numeric for.
    let (code, loops) = unroll_only(
        r#"local pc = 1
local acc = 0
while pc <= 3 do
  acc = acc + pc
  if pc == 2 then break end
  pc = pc + 1
end
return acc"#,
    );
    assert_eq!(loops, 0, "a loop with break was unrolled:\n{code}");
    assert!(code.contains("while"), "a loop with break was rewritten:\n{code}");
}

#[test]
fn refuses_to_unroll_a_while_loop_with_a_dynamic_bound() {
    let (code, _) = check_passes(
        r#"local n = #(...)
local pc = 1
local acc = 0
while pc <= n do
  acc = acc + pc
  pc = pc + 1
end
return acc"#,
    );
    assert!(code.contains("while"), "a loop with a dynamic bound was unrolled:\n{code}");
}

#[test]
fn folds_a_table_built_by_literal_writes() {
    let src = r##"local t = {}
t[1] = "H"
t[2] = "i"
print(table.concat(t))
return table.concat(t)"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("Hi"), "{sig}");
    assert!(!code.contains("table.concat"), "concat survived:\n{code}");
    assert!(code.contains("return \"Hi\""), "{code}");
}

#[test]
fn folds_a_table_concat_with_separator_and_range() {
    let src = r##"local t = {}
t[1] = "a"
t[2] = "b"
t[3] = "c"
return table.concat(t, "-", 2, 3), #t"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("b-c"), "{sig}");
    assert!(code.contains("\"b-c\""), "{code}");
    assert!(code.contains(", 3"), "{code}");
}

#[test]
fn folds_a_table_length_after_writes() {
    let src = r##"local t = {}
t[1] = 4
t[2] = 5
return #t"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("2"), "{sig}");
    assert!(code.contains("return 2"), "{code}");
}

#[test]
fn refuses_a_table_length_across_a_goto_back_edge() {
    let src = r##"local t = {}
local i = 1
::top::
if i > 3 then goto done end
t[#t + 1] = i
i = i + 1
goto top
::done::
return table.concat(t, ",")"##;
    let (_code, sig) = check_passes(src);
    assert!(sig.contains(r#""1,2,3""#), "{sig}");
}

#[test]
fn refuses_a_table_length_after_a_goto_skips_a_store() {
    let src = r##"local t = {}
goto skip
t[1] = 1
::skip::
return #t"##;
    let (_code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[0]|[]");
}

#[test]
fn refuses_to_fold_a_table_whose_branches_disagree() {
    let src = r##"local t = {}
if select("#", ...) > 0 then
  t[1] = "a"
else
  t[1] = "b"
end
return table.concat(t)"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("table.concat"), "a branch-dependent table was folded:\n{code}");
}

#[test]
fn refuses_to_fold_a_table_that_escapes() {
    let src = r##"local t = {}
t[1] = "a"
observe(t)
return table.concat(t)"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("table.concat"), "an escaping table was folded:\n{code}");
}

#[test]
fn refuses_to_fold_a_table_with_a_computed_write() {
    let src = r##"local t = {}
t[select("#", ...) + 1] = "a"
return table.concat(t)"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("table.concat"), "a computed-key table was folded:\n{code}");
}

#[test]
fn folds_literal_cells_next_to_a_runtime_value() {
    let src = r##"local t = {}
t[1] = "a"
t[2] = select("#", ...)
t[3] = "c"
return t[1] .. t[3], t[2]"##;
    let (code, _sig) = check_passes(src);
    assert!(code.contains(r#"return "ac""#), "literal cells were not folded:\n{code}");
    assert!(code.contains("t[2]"), "the unknown cell was folded as nil:\n{code}");
}

#[test]
fn folds_literal_fields_of_a_table_with_a_runtime_payload() {
    let src = r##"local t = {version = "1.0", data = ...}
t.extra = "ok"
return t.version .. t.extra"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("1.0ok"), "{sig}");
    assert!(code.contains(r#""1.0ok""#), "literal fields were not folded:\n{code}");
}

#[test]
fn refuses_to_fold_an_unknown_table_cell_as_nil() {
    let src = r##"local t = {}
t[1] = "a"
t[2] = select("#", ...)
return t[2] == 0"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("t[2]"), "an unknown cell was folded:\n{code}");
}

#[test]
fn refuses_to_fold_a_table_length_with_an_unknown_cell() {
    let src = r##"local t = {}
t[1] = "a"
t[2] = select("#", ...)
return #t"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("#t"), "a length with an unknown cell was folded:\n{code}");
}

#[test]
fn folds_a_gsub_map_built_by_literal_writes() {
    let src = r##"local map = {}
map["a"] = "1"
map["b"] = "2"
local out = ("ab"):gsub(".", map)
return out"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("12"), "{sig}");
    assert!(!code.contains("gsub"), "gsub with a built map survived:\n{code}");
}

#[test]
fn folds_a_string_gsub_with_a_built_map() {
    let src = r##"local map = {}
map.a = "x"
map.b = "y"
return string.gsub("ab", ".", map)"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("xy"), "{sig}");
    assert!(!code.contains("gsub"), "library gsub survived:\n{code}");
}

#[test]
fn refuses_a_gsub_map_with_an_unknown_cell() {
    let src = r##"local map = {}
map["a"] = "1"
map[select("#", ...)] = "?"
return ("ab"):gsub(".", map)"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("gsub"), "a partially known map was materialised:\n{code}");
}

#[test]
fn refuses_a_built_map_when_the_library_member_was_replaced() {
    let src = r##"local map = {}
map.a = "<x>"
string.gsub = function(s, _, t) t.a = "changed" return s end
local out = string.gsub("ab", ".", map)
return out .. map.a"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("abchanged"), "{sig}");
    assert!(code.contains("gsub"), "a map was materialised for a replaced member:\n{code}");
}

#[test]
fn folds_a_built_map_read_through_a_local_alias() {
    let src = r##"local map = {}
map.a = "1"
map.b = "2"
local alias = map
local out = ("ab"):gsub(".", alias)
return out"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("12"), "{sig}");
    assert!(!code.contains("gsub"), "gsub through an alias survived:\n{code}");
}

#[test]
fn folds_writes_through_a_local_alias() {
    let src = r##"local map = {}
map.a = "1"
local alias = map
alias.b = "2"
return table.concat({ map.a, map.b })"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("12"), "{sig}");
    assert!(!code.contains("table.concat"), "the alias write was not visible:\n{code}");
}

#[test]
fn refuses_an_alias_that_escapes_as_a_value() {
    let src = r##"local map = { a = "1", b = "2" }
local alias = map
local kept = alias
if kept == map then print("same") end
return map.a"##;
    let (code, _) = check_passes(src);
    assert!(code.contains("map.a"), "a table used as a value was folded:\n{code}");
}

#[test]
fn folds_tostring_and_concat_with_lua_float_text() {
    let (code, _) = check_passes(
        r#"local x = 1.0
           local y = 1 / 3
           return tostring(x), tostring(y), x .. "x", string.format("%.14g", y)"#,
    );
    assert!(code.contains("\"1.0\""), "{code}");
    assert!(code.contains("\"0.33333333333333\""), "{code}");
    assert!(code.contains("\"1.0x\""), "{code}");
}

#[test]
fn folds_tostring_with_luau_float_text() {
    let (code, _) = check_passes(
        r#"local x: number = 1.0
           local y: number = 1 / 3
           return tostring(x), x .. "x", tostring(y)"#,
    );
    assert!(code.contains("\"1\""), "{code}");
    assert!(code.contains("\"1x\""), "{code}");
    assert!(code.contains("\"0.3333333333333333\""), "{code}");
}

#[test]
fn folds_immediately_invoked_function_expressions() {
    let (code, _) = check_passes(
        r#"local a = (function() return "a" .. "b" end)()
           local k = 3
           local b = (function(x) return x * k end)(4)
           return a, b"#,
    );
    assert!(code.contains("\"ab\""), "{code}");
    assert!(code.contains("12"), "{code}");
    assert!(!code.contains("function"), "{code}");
}

#[test]
fn folds_iife_multiple_returns_only_where_observable() {
    let (code, _) = check_passes(
        r#"local t = {(function() return 1, 2, 3 end)()}
           local first = (function() return 7, 8 end)()
           return #t, first"#,
    );
    assert!(code.contains("3"), "{code}");
    assert!(code.contains("7"), "{code}");
}

#[test]
fn refuses_to_execute_an_iife_with_a_mutable_capture() {
    // `inline` may move the captured read to the call site because that runs
    // nothing, so the old pipeline assertion no longer holds. `evalcalls` must
    // still refuse to run the closure at compile time while the capture is
    // written elsewhere.
    let src = r#"local k = 1
           k = 2
           return (function() return k end)()"#;
    let mut module = lower(src);
    let stats = baka_transform::evalcalls::run(&mut module);
    assert_eq!(
        stats.evaluated, 0,
        "a mutable capture was evaluated at compile time"
    );
}

#[test]
fn folds_calls_with_literal_table_arguments() {
    let (code, _) = check_passes(
        r#"local function dec(bytes)
             local out = {}
             for i = 1, #bytes do
               out[i] = string.char(bytes[i])
             end
             return table.concat(out)
           end
           local function join(t) return t.a .. t.b end
           return dec({104, 105}), join({a = "x", b = "y"})"#,
    );
    assert!(code.contains("\"hi\""), "{code}");
    assert!(code.contains("\"xy\""), "{code}");
    assert!(!code.contains("dec("), "{code}");
    assert!(!code.contains("join("), "{code}");
}

#[test]
fn refuses_table_arguments_that_are_not_fully_literal() {
    let (code, _) = check_passes(
        r#"local function first(t) return t[1] end
           return first({external_value, 2})"#,
    );
    assert!(code.contains("first("), "{code}");
}

#[test]
fn refuses_a_nil_hole_in_a_literal_table_argument() {
    // A list field sizes the constructor's array part even when its value is
    // nil, so `#` sees the hole. The key/value model cannot express that
    // border, and folding it would turn 3 into 2.
    let (code, sig) = check_evalcalls(
        r#"local function border(t) return #t end
           return border({1, nil, 3})"#,
    );
    assert!(code.contains("border("), "the hole was folded away:\n{code}");
    assert_eq!(sig, "Completed|[3]|[]", "wrong border: {sig}\n{code}");
}

#[test]
fn refuses_a_duplicate_key_in_a_literal_table_argument() {
    // The constructor's assignment order is unspecified when a list field and
    // an explicit key name the same slot, so the fold must not pick one.
    // The sandbox's constructor applies the last write, so the test checks
    // that the call was not folded at all rather than asserting a portable
    // duplicate-key value.
    let (code, _sig) = check_evalcalls(
        r#"local function first(t) return t[1] end
           return first({"list", [1] = "hash"})"#,
    );
    assert!(code.contains("first("), "a duplicate key was folded:\n{code}");
}

#[test]
fn refuses_a_duplicate_key_across_number_forms() {
    let (code, _) = check_evalcalls(
        r#"local function first(t) return t[1] end
           return first({[1] = "a", [1.0] = "b"})"#,
    );
    assert!(code.contains("first("), "1 and 1.0 are the same key, not a fold:\n{code}");
}

#[test]
fn folds_a_call_that_returns_its_fresh_literal_argument() {
    // The argument is an inline constructor: the call site holds no other name
    // for it and the callee cannot retain it, so replaying its final contents
    // is identity-safe even though it is returned.
    let (code, sig) = check_passes(
        r#"local function keep(t)
             local n = #t
             return t, n
           end
           local t = keep({1, 2})
           return #t"#,
    );
    assert_eq!(sig, "Completed|[2]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("keep("), "the returned argument was not replayed: {code}");
}

#[test]
fn folds_a_table_result_through_a_helper_capture() {
    // A helper's own captured tables are part of the candidate's capture list
    // and are seeded in the identity set, so a fresh table built through the
    // helper can be materialised without guessing.
    let (code, sig) = check_passes(
        r#"local function one() return 1 end
           local function make() return { one() } end
           local t = make()
           return t[1]"#,
    );
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("make("), "helper-built table was not replayed: {code}");
}

#[test]
fn refuses_a_helper_table_result_that_aliases_a_captured_table() {
    // `make` returns the very object `shared` names. Rebuilding it would
    // make the equality below false, so the fold must leave the calls in
    // place.
    let (code, sig) = check_passes(
        r#"local shared = { 7 }
           local function get() return shared end
           local function make() return get() end
           local t = make()
           return t == shared, t[1]"#,
    );
    assert_eq!(sig, "Completed|[true, 7]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn folds_a_returned_table_that_contains_the_fresh_argument() {
    let (code, sig) = check_passes(
        r#"local function wrap(t) return { t } end
           local t = wrap({1})[1]
           return t[1]"#,
    );
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("wrap("), "the nested argument was not replayed: {code}");
}

#[test]
fn unflatten_drops_an_unreachable_default_branch() {
    let (code, _) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               out = out .. "a"
               state = 2
             elseif state == 2 then
               out = out .. "b"
               state = 3
             elseif state == 3 then
               out = out .. "c"
               state = 0
             else
               error("bad state")
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("error"), "{code}");
    assert!(code.contains("abc"), "state order was not preserved\n{code}");
}

#[test]
fn unflatten_refuses_when_the_default_is_reachable() {
    let (code, _) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               out = out .. "a"
               state = 5
             elseif state == 2 then
               out = out .. "b"
               state = 0
             else
               error("bad state")
             end
           end
           return out"#,
    );
    assert!(code.contains("while"), "{code}");
    assert!(code.contains("error"), "{code}");
}

#[test]
fn unflatten_recovers_string_states() {
    let (code, _) = check_passes(
        r#"local state = "a"
           local out = ""
           while state ~= "done" do
             if state == "a" then
               out = out .. "A"
               state = "b"
             elseif state == "b" then
               out = out .. "B"
               state = "done"
             else
               error("no")
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"AB\""), "{code}");
}

#[test]
fn unflatten_recovers_boolean_states_with_a_default_branch() {
    let (code, _) = check_passes(
        r#"local state = true
           local out = ""
           while true do
             if state == true then
               out = out .. "a"
               state = false
             else
               out = out .. "b"
               break
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_transition_map_dispatcher() {
    let (code, _) = check_passes(
        r#"local next_state = {[1] = 2, [2] = 3, [3] = 0}
           local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               out = out .. "a"
             elseif state == 2 then
               out = out .. "b"
             elseif state == 3 then
               out = out .. "c"
             end
             state = next_state[state]
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"abc\""), "{code}");
}

#[test]
fn unflattens_a_string_keyed_transition_map() {
    let (code, _) = check_passes(
        r#"local next_state = {start = "middle", middle = "stop"}
           local state = "start"
           local out = ""
           while state ~= "stop" do
             if state == "start" then
               out = out .. "x"
             elseif state == "middle" then
               out = out .. "y"
             end
             state = next_state[state]
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"xy\""), "{code}");
}

#[test]
fn refuses_a_transition_map_that_is_mutated_in_the_loop() {
    let (code, _) = check_passes(
        r#"local next_state = {[1] = 2, [2] = 0}
           local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               out = out .. "a"
               next_state[1] = 2
             elseif state == 2 then
               out = out .. "b"
             end
             state = next_state[state]
           end
           return out"#,
    );
    assert!(code.contains("while"), "{code}");
}

#[test]
fn refuses_a_transition_map_that_escapes() {
    let (code, _) = check_passes(
        r#"local next_state = {[1] = 2, [2] = 0}
           local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               if next_state ~= nil then
                 out = out .. "a"
               end
             elseif state == 2 then
               out = out .. "b"
             end
             state = next_state[state]
           end
           return out"#,
    );
    assert!(code.contains("while"), "{code}");
}

#[test]
fn unflattens_a_cell_dispatcher_with_a_loop_exit_test() {
    let (code, _) = check_passes(
        r#"local state = {1}
           local out = ""
           while state[1] ~= 0 do
             if state[1] == 1 then
               out = out .. "a"
               state[1] = 2
             elseif state[1] == 2 then
               out = out .. "b"
               state[1] = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_snapshot_cell_dispatcher_with_a_loop_exit_test() {
    let (code, _) = check_passes(
        r#"local state = {1}
           local out = ""
           while state[1] ~= 0 do
             local s = state[1]
             if s == 1 then
               out = out .. "a"
               state[1] = 2
             elseif s == 2 then
               out = out .. "b"
               state[1] = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_scalar_range_tree_dispatcher() {
    // A compiled switch keys its arms through ordered comparisons instead of
    // one equality test per state. The state is declared next to an unrelated
    // local, so the seed has to come from its own position in the declaration.
    let (code, sig) = check_passes(
        r#"local state, label = 0, "x"
           local acc = 0
           while true do
             if state <= 0 then
               acc = acc + 10
               state = 1
             else
               return acc + 1
             end
           end"#,
    );
    assert_eq!(sig, "Completed|[11]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_scalar_range_tree_with_a_break_arm() {
    // Three ranges, one of which leaves the loop. The trace selects the leaf
    // the visit state reaches, so the recovered code is the visit order.
    let (code, sig) = check_passes(
        r#"local pc = 3
           local out = ""
           while true do
             if pc <= 2 then
               out = out .. "a"
               pc = 5
             elseif pc <= 4 then
               out = out .. "b"
               pc = 0
             else
               break
             end
           end
           return out"#,
    );
    assert_eq!(sig, "Completed|[\"ba\"]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_range_tree_whose_leaf_returns_on_every_path() {
    // A compiled switch leaf can call into the interpreter and leave the
    // function from both sides of a test over the call's results. Every path
    // of the trailing branch returns, so the arm ends the trace exactly like
    // a bare trailing return and the branch is emitted where it ran.
    let (code, sig) = check_passes(
        r#"local call = function(a, b) return a, b end
           local pc = 1
           local out = ""
           while pc ~= 9 do
             if pc <= 2 then
               if pc <= 1 then
                 out = out .. "a"
                 pc = 3
               else
                 local q, d
                 q, d = call(true, "x")
                 if not q then
                   return out
                 else
                   return d
                 end
               end
             else
               if pc <= 3 then
                 out = out .. "b"
                 pc = 2
               else
                 return "end"
               end
             end
           end
           return out"#,
    );
    assert_eq!(sig, "Completed|[\"x\"]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_range_tree_with_a_nested_split_return() {
    // The every-path return may be a nested if/elseif chain, and the tested
    // value may be derived from the visit state: the state read inside the
    // branch is replaced with the literal the visit carried.
    let (code, sig) = check_passes(
        r#"local pc = 2
           local out = ""
           while pc ~= 9 do
             if pc <= 2 then
               if pc <= 1 then
                 out = out .. "a"
                 pc = 3
               else
                 local q = pc
                 if q == 0 then
                   return "zero"
                 elseif q == 2 then
                   return "two"
                 else
                   return "other"
                 end
               end
             else
               if pc <= 3 then
                 out = out .. "b"
                 pc = 1
               else
                 return "end"
               end
             end
           end
           return out"#,
    );
    assert_eq!(sig, "Completed|[\"two\"]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn keeps_a_range_tree_whose_split_return_can_break() {
    // One side of the nested test breaks the loop instead of returning. A
    // break cannot be kept after the loop is removed, so the arm refuses and
    // the dispatcher stays: only an every-path return is recovered. The test
    // runs the dispatcher pass alone, because later constant evaluation can
    // fold the three literal calls and hide the structural refusal.
    let (code, dispatchers) = unflatten_only(
        r#"local pick = function(x) return x end
           local function go(flag)
             local pc = 1
             while pc ~= 9 do
               if pc <= 1 then
                 local q = pick(flag)
                 if q == 0 then
                   return "early"
                 elseif q == 1 then
                   return "one"
                 else
                   break
                 end
               else
                 return "late"
               end
             end
             return "after"
           end
           return go(0), go(1), go(2)"#,
    );
    assert_eq!(
        dispatchers, 0,
        "a break leaf was recovered as a returning leaf:\n{code}"
    );
    assert!(code.contains("while"), "a split break was recovered as a return:\n{code}");
}

#[test]
fn keeps_a_large_integral_math_result_an_integer() {
    // Lua pushes every integral result below 2^63 as an integer. The sandbox
    // oracle and const_eval must agree, or a correct fold is a mismatch.
    let (_code, sig) = check_passes("return math.floor(1e16)");
    assert_eq!(
        sig, "Completed|[10000000000000000]|[]",
        "the folded result is not an integer: {sig}"
    );
}

#[test]
fn unflattens_a_scalar_range_tree_with_a_prefix_statement() {
    // A statement before the tree runs once per iteration, so it is emitted
    // before the leaf the visit selects.
    let (code, sig) = check_passes(
        r#"local flag = 0
           local acc = 1
           while true do
             acc = acc * 2
             if flag <= 0 then
               acc = acc + 1
               flag = 1
             else
               break
             end
           end
           return acc"#,
    );
    assert_eq!(sig, "Completed|[6]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn keeps_a_range_tree_over_a_non_integer_state() {
    // Ordering is only defined for integer states: a string state would need
    // the reference collation, so the loop is preserved instead of guessed.
    let (code, _) = check_passes(
        r#"local pc = "a"
           local out = ""
           while true do
             if pc <= "b" then
               out = out .. "a"
               pc = "z"
             else
               break
             end
           end
           return out"#,
    );
    assert!(code.contains("while"), "the string range was lifted:\n{code}");
}

#[test]
fn unflattens_a_cycle_whose_lap_reads_the_counter() {
    // The counter selects work on every lap and ends the cycle, so the
    // recovered loop must keep reading it instead of replacing it with one
    // literal. This is the shape a compiled switch uses for a counted loop.
    let (code, sig) = check_passes(
        r#"local e, Q = 1, 3
           local acc = 0
           local state = 1
           while state ~= -1 do
             if state <= 2 then
               if state < 2 then
                 e, Q = 1, 3
                 state = 2
               else
                 if e <= Q then
                   state = 3
                 else
                   state = 5
                 end
               end
             else
               if state <= 3 then
                 acc = acc * 10 + e
                 state = 4
               elseif state <= 4 then
                 e = e + 1
                 state = 2
               else
                 return acc + e
               end
             end
           end"#,
    );
    assert_eq!(sig, "Completed|[127]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("state <"), "the dispatcher survived:\n{code}");
}

#[test]
fn recovers_a_cycle_whose_arm_declares_a_local() {
    // Printed Lua creates a fresh binding every time a `local` runs, while
    // the MIR keeps one cell per declaration. The declaration is hoisted
    // before the loop and both copies store into it, so the loop test, the
    // repeating effects and the exit all observe one cell.
    let src = r#"local LIMIT = 4
local state = 1
local n = 1
local acc = 0
while state ~= -1 do
  if state <= 2 then
    local p = n + 1
    n = p
    if n <= LIMIT then
      acc = acc + p
      state = 1
    else
      state = -1
    end
  else
    return acc
  end
end
return acc"#;
    // The full pipeline must still compute the same value; a later pass may
    // unroll the recovered loop, so the shape is checked on the pass output.
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[9]|[]", "wrong result: {sig}\n{code}");
    assert!(
        !code.contains("state <=") && !code.contains("state ~="),
        "the dispatcher survived:\n{code}"
    );
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{unflattened}");
    assert!(unflattened.contains("while"), "the loop disappeared:\n{unflattened}");
    assert!(
        unflattened.contains("local p"),
        "the hoisted arm-local disappeared:\n{unflattened}"
    );
    // Run the printed code as well: the hoist is about the bindings a reprint
    // creates, which a run of the MIR alone cannot observe.
    assert_eq!(
        signature(&run(&unflattened)),
        sig,
        "the printed loop changed behaviour:\n{unflattened}"
    );
}

#[test]
fn recovers_a_cycle_whose_loop_prefix_declares_a_local() {
    // The declaration sits in the loop-body prefix, before the dispatch, so
    // both the pre-loop copy and the lap tail execute it; the hoist keeps one
    // binding for the arm that reads it.
    let src = r#"local LIMIT = 4
local state = 1
local n = 1
local acc = 0
while state ~= -1 do
  local p = n + 1
  if state <= 2 then
    n = p
    if n <= LIMIT then
      acc = acc + p
      state = 1
    else
      state = -1
    end
  else
    return acc
  end
end
return acc"#;
    let original = run(src);
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{code}");
    assert!(code.contains("while"), "the loop disappeared:\n{code}");
    assert!(code.contains("local p"), "the hoisted prefix local disappeared:\n{code}");
    assert!(
        !code.contains("state <=") && !code.contains("state ~="),
        "the dispatcher survived:\n{code}"
    );
    assert_eq!(
        signature(&run(&code)),
        signature(&original),
        "the printed loop changed behaviour:\n{code}"
    );
}

#[test]
fn unflattens_a_cycle_that_returns_to_its_entry_state() {
    // The loop body and its condition live in two different states. The fork
    // back to state 1 is the dispatcher's own loop, so the visits between the
    // two states become the lap of a plain loop.
    let src = r#"local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then
    acc = acc + 3
    state = 2
  elseif state == 2 then
    if acc > 20 then state = 0 else state = 1 end
  end
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[21]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{unflattened}");
    assert!(
        !unflattened.contains("state =="),
        "the dispatcher survived:\n{unflattened}"
    );
    assert!(
        unflattened.contains("repeat") || unflattened.contains("while"),
        "the cycle was not rebuilt as a loop:\n{unflattened}"
    );
    assert_eq!(
        signature(&run(&unflattened)),
        sig,
        "the printed loop changed behaviour:\n{unflattened}"
    );
}

#[test]
fn keeps_a_guard_that_exits_at_the_stored_state() {
    // Storing state 1 does not repeat a lap: the trailing guard ends the loop
    // there, so the fork is a split exit and not an ancestor cycle.
    let src = r#"local state = 1
local acc = 0
while true do
  if state == 1 then
    acc = acc + 1
    state = 2
  elseif state == 2 then
    if acc > 5 then state = 9 else state = 1 end
  end
  if state == 1 then break end
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "the cycle was rebuilt: {unflattened}");
}

#[test]
fn unflattens_a_repeat_cycle_that_returns_to_its_entry_state() {
    // A repeat-until dispatcher tests its exit after the lap, so the
    // reprinting cycle reader refuses it. The moved region keeps the same
    // order: the lap runs, then the fork's exit test is evaluated.
    let src = r#"local state = 1
local acc = 0
repeat
  if state == 1 then
    acc = acc + 3
    state = 2
  elseif state == 2 then
    if acc > 20 then state = 0 else state = 1 end
  end
until state == 0
return acc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[21]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{unflattened}");
    assert!(
        !unflattened.contains("state =="),
        "the dispatcher survived:\n{unflattened}"
    );
    assert!(
        unflattened.contains("repeat"),
        "the repeat lap was not rebuilt:\n{unflattened}"
    );
    assert_eq!(
        signature(&run(&unflattened)),
        sig,
        "the printed loop changed behaviour:\n{unflattened}"
    );
}

#[test]
fn unflattens_an_ancestor_cycle_whose_lap_captures_a_local() {
    // The lap declares a local that a closure captures. Reprinting the visit
    // would give the closure one cell for the whole loop, so the reprinting
    // reader refuses it; moving the lap into the loop body declares a fresh
    // binding on every lap, exactly like the original visit.
    let src = r#"local state = 1
local acc = 0
while state ~= 0 do
  if state == 1 then
    local step = 3
    local get = function() return step end
    acc = acc + get()
    state = 2
  elseif state == 2 then
    if acc > 20 then state = 0 else state = 1 end
  end
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[21]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{unflattened}");
    assert!(
        !unflattened.contains("state =="),
        "the dispatcher survived:\n{unflattened}"
    );
    assert!(
        unflattened.contains("local step = 3"),
        "the lap declaration was not kept:\n{unflattened}"
    );
    assert_eq!(
        signature(&run(&unflattened)),
        sig,
        "the printed loop changed behaviour:\n{unflattened}"
    );
}

#[test]
fn unflattens_a_dispatcher_whose_states_are_negative_literals() {
    // The parser keeps `-1` as a unary node, so the trace has to read it as
    // the literal state it is without constant propagation folding it first.
    // Otherwise the isolated pass refuses every negative exit test, initial
    // state and branch key.
    let src = r#"local state = -1
local acc = 0
while state ~= -5 do
  if state == -1 then
    acc = acc + 1
    state = -2
  elseif state == -2 then
    acc = acc + 2
    state = -5
  end
end
return acc"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[3]|[]", "wrong result: {sig}\n{code}");
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 1,
        "the dispatcher was not recovered:\n{unflattened}"
    );
    assert!(
        !unflattened.contains("state =="),
        "the dispatcher survived:\n{unflattened}"
    );
    assert_eq!(
        signature(&run(&unflattened)),
        sig,
        "the printed code changed behaviour:\n{unflattened}"
    );
}

#[test]
fn unflattens_a_cycle_whose_one_side_keeps_the_state() {
    // The inner branch does its work and leaves the state alone, so the same
    // arm runs again on the next iteration. That is the dispatcher's own loop,
    // not a reason to keep the flattened tree.
    let src = r#"local state = 1
local acc = 0
while state ~= 0 do
  if state <= 10 then
    if state <= 5 then
      if acc < 3 then
        acc = acc + 1
      else
        state = 6
      end
    else
      state = 0
    end
  else
    state = 0
  end
end
return acc"#;
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 1,
        "the cycle was not recovered:\n{unflattened}"
    );
    assert!(
        unflattened.contains("while acc < 3"),
        "the cycle did not become a loop:\n{unflattened}"
    );
    assert!(
        !unflattened.contains("state <"),
        "the dispatcher survived:\n{unflattened}"
    );
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[3]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn unflattens_a_cycle_with_a_runtime_bound() {
    // A bound computed at run time cannot be unrolled, but the cycle still
    // becomes a plain loop: its condition is evaluated exactly where the
    // original evaluated it.
    let (code, sig) = check_passes(
        r#"local m = { 1, 2, 3 }
           local e, Q = 1, #m
           local acc = 0
           local state = 1
           while state ~= -1 do
             if state <= 2 then
               if state < 2 then
                 e, Q = 1, #m
                 state = 2
               else
                 if e <= Q then
                   state = 3
                 else
                   state = 5
                 end
               end
             else
               if state <= 3 then
                 acc = acc * 10 + e
                 state = 4
               elseif state <= 4 then
                 e = e + 1
                 state = 2
               else
                 return acc + e
               end
             end
           end"#,
    );
    assert_eq!(sig, "Completed|[127]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("state <"), "the dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_cycle_that_leaves_through_a_break() {
    // The loop ends through a break arm, so the state the arm carried is the
    // value the code after the loop observes.
    let (code, sig) = check_passes(
        r#"local state = 0
           local e, Q = 1, 3
           local acc = 0
           while state ~= -1 do
             if state <= 0 then
               e, Q = 1, 3
               state = 1
             elseif state <= 1 then
               if e <= Q then
                 state = 2
               else
                 state = 4
               end
             elseif state <= 2 then
               acc = acc + e
               e = e + 1
               state = 1
             else
               break
             end
           end
           return acc, e, state"#,
    );
    assert_eq!(
        sig, "Completed|[6, 4, 4]|[]",
        "wrong result: {sig}\n{code}"
    );
}

#[test]
fn unflattens_a_cycle_whose_looping_side_is_the_else_branch() {
    // The leaving side is the `then` branch, so the recovered loop runs while
    // the condition is false.
    let (code, sig) = check_passes(
        r#"local state = 1
           local e, Q = 1, 3
           local acc = 0
           while state ~= -1 do
             if state <= 1 then
               e, Q = 1, 3
               state = 2
             elseif state <= 2 then
               if e <= Q then
                 state = 4
               else
                 state = 3
               end
             elseif state <= 3 then
               acc = acc + e
               e = e + 1
               state = 2
             else
               return acc + e
             end
           end"#,
    );
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("state <"), "the dispatcher survived:\n{code}");
}

#[test]
fn keeps_a_cycle_whose_both_fork_sides_repeat() {
    // Both sides return to the same state, so the fork is not a loop/exit
    // choice and the dispatcher stays.
    let (code, dispatchers) = unflatten_only(
        r#"local state = 1
           local e, Q = 1, 3
           local acc = 0
           while state ~= -1 do
             if state <= 1 then
               if e <= Q then
                 state = 2
               else
                 state = 3
               end
             elseif state <= 2 then
               acc = acc + 1
               e = e + 1
               state = 1
             else
               acc = acc + 2
               e = e + 1
               state = 1
             end
           end
           return acc"#,
    );
    assert_eq!(dispatchers, 0, "a two-sided cycle was recovered: {code}");
    assert!(code.contains("while"), "the dispatcher was removed: {code}");
}
#[test]
fn keeps_a_cycle_whose_repeating_side_calls_a_function() {
    // The side that keeps the state calls a local function. The call could
    // write the state through an upvalue the trace cannot follow, so the
    // implicit self-cycle is refused.
    let src = r#"local state = 1
local acc = 0
local function bump()
  acc = acc + 1
end
while state ~= 0 do
  if state == 1 then
    if acc < 3 then
      bump()
    else
      state = 0
    end
  end
end
return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 0,
        "a call on the repeating side was accepted:\n{code}"
    );
    assert!(code.contains("while"), "the dispatcher was removed:\n{code}");
}

#[test]
fn unflattens_a_cell_cycle_into_a_loop() {
    // The same counted cycle, but the dispatcher state lives in a table cell:
    // one side of the fork writes the current cell value back, so the whole
    // arm repeats, and the other side advances to the returning arm.
    let src = r#"local tb = {1}
local r = 0
local out = ""
while true do
  local s = tb[1]
  if s == 1 then
    r = r + 2
    out = out .. "a"
    if r < 20 then
      tb[1] = 1
    else
      tb[1] = 2
    end
  elseif s == 2 then
    return out .. "|" .. tostring(r)
  end
end"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("while"), "the cycle did not become a loop:\n{code}");
    assert!(
        !code.contains("s == 1") && !code.contains("s == 2"),
        "the dispatcher survived:\n{code}"
    );
    assert!(
        !code.contains("tb[1] = 1"),
        "the back-edge store survived:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("aaaaaaaaaa|20"), "{sig}\n{code}");
}

#[test]
fn unflattens_a_cell_cycle_whose_one_side_keeps_the_value() {
    // The cell form of the same implicit hold: the arm advances other state
    // and leaves the cell alone, so the next iteration re-enters it.
    let src = r#"local tb = { 1 }
local acc = 0
while true do
  local s = tb[1]
  if s == 1 then
    if acc < 3 then
      acc = acc + 1
    else
      tb[1] = 0
    end
  elseif s == 0 then
    break
  end
end
return acc"#;
    let (unflattened, dispatchers) = unflatten_only(src);
    assert_eq!(
        dispatchers, 1,
        "the cell cycle was not recovered:\n{unflattened}"
    );
    assert!(
        !unflattened.contains("s == 1"),
        "the dispatcher survived:\n{unflattened}"
    );
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[3]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn recovers_a_cell_cycle_whose_arm_declares_a_local() {
    // The cell form of the same hoist: the repeated arm declares a step
    // local before the fork, so the pre-loop copy and the lap tail must share
    // one binding.
    let src = r#"local tb = {1}
local r = 0
local out = ""
while true do
  local s = tb[1]
  if s == 1 then
    local step = 2
    r = r + step
    out = out .. "a"
    if r < 20 then
      tb[1] = 1
    else
      tb[1] = 2
    end
  elseif s == 2 then
    return out .. "|" .. tostring(r)
  end
end"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("while"), "the cycle did not become a loop:\n{code}");
    assert!(code.contains("local step"), "the hoisted local disappeared:\n{code}");
    assert!(
        !code.contains("s == 1") && !code.contains("s == 2"),
        "the dispatcher survived:\n{code}"
    );
    let sig = signature(&transformed);
    assert!(sig.contains("aaaaaaaaaa|20"), "{sig}\n{code}");
    assert_eq!(
        signature(&run(&code)),
        signature(&original),
        "the printed loop changed behaviour:\n{code}"
    );
}

#[test]
fn keeps_a_cycle_whose_arm_captures_its_local() {
    // A closure created on an earlier lap would keep the earlier binding in
    // printed Lua while the MIR keeps one cell, so the hoist is refused.
    let (code, dispatchers) = unflatten_only(
        r#"local tb = {1}
local r = 0
while true do
  local s = tb[1]
  if s == 1 then
    local step = 2
    local get = function() return step end
    r = r + get()
    if r < 20 then
      tb[1] = 1
    else
      tb[1] = 2
    end
  elseif s == 2 then
    return r
  end
end"#,
    );
    assert_eq!(dispatchers, 0, "a cycle with a captured local was recovered: {code}");
    assert!(code.contains("while"), "the dispatcher was removed: {code}");
}

#[test]
fn keeps_a_cycle_whose_arm_declares_a_nested_local() {
    // A declaration inside a nested block cannot leave that block, so the
    // hoist refuses the cycle instead of widening the binding's scope.
    let (code, dispatchers) = unflatten_only(
        r#"local tb = {1}
local r = 0
while true do
  local s = tb[1]
  if s == 1 then
    do
      local step = 2
      r = r + step
    end
    if r < 20 then
      tb[1] = 1
    else
      tb[1] = 2
    end
  elseif s == 2 then
    return r
  end
end"#,
    );
    assert_eq!(dispatchers, 0, "a cycle with a nested local was recovered: {code}");
    assert!(code.contains("while"), "the dispatcher was removed: {code}");
}

#[test]
fn unflattens_a_cycle_that_closes_through_a_return_fork() {
    // The returning side is the only exit, and the storing side runs a second
    // arm that re-enters the fork, so one lap is a `while true` whose test is
    // the returning side's condition. The state variable is dead after it, so
    // no state write follows the loop.
    let src = r#"local st = 1
local r = 7
while true do
  if st == 1 then
    r = r + 2
    if r > 15 then
      return r
    else
      st = 2
    end
  elseif st == 2 then
    r = r * 3
    st = 1
  end
end"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("29"), "wrong result: {sig}\n{code}");
    assert!(!code.contains("st == 1"), "the dispatcher survived:\n{code}");
    assert!(!code.contains("st = 2"), "a state store survived:\n{code}");
    assert!(
        code.contains("while true"),
        "the cycle did not become a loop with a return exit:\n{code}"
    );
    assert_eq!(code.matches("while").count(), 1, "unexpected loop:\n{code}");
}

#[test]
fn recovers_a_return_cycle_whose_arm_declares_a_local() {
    // The return-fork emitter repeats the visit too, so its arm-local needs
    // the same hoist before the loop.
    let src = r#"local st = 1
local r = 7
while true do
  if st == 1 then
    local step = 2
    r = r + step
    if r > 15 then
      return r
    else
      st = 2
    end
  elseif st == 2 then
    r = r * 3
    st = 1
  end
end"#;
    let original = run(src);
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the return cycle was not recovered:\n{code}");
    assert!(code.contains("while true"), "the loop disappeared:\n{code}");
    assert!(code.contains("local step"), "the hoisted local disappeared:\n{code}");
    assert!(!code.contains("st == 1"), "the dispatcher survived:\n{code}");
    assert_eq!(
        signature(&run(&code)),
        signature(&original),
        "the printed loop changed behaviour:\n{code}"
    );
}

#[test]
fn unflattens_a_dispatcher_that_leaves_through_a_forward_goto() {
    // The exit arm jumps to a label directly after the loop. That is exactly a
    // break, so the trace consumes the exit and the dispatcher collapses; the
    // label stays where it was and is simply reached by falling through.
    let src = r#"local st = 1
local r = 5
while true do
  if st == 1 then
    r = r + 1
    st = 2
  elseif st == 2 then
    r = r * 3
    st = 3
  elseif st == 3 then
    goto done
  end
end
::done::
return r"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("18"), "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
    assert!(!code.contains("goto"), "the jump survived:\n{code}");
}

#[test]
fn keeps_a_dispatcher_whose_goto_skips_a_statement() {
    // The label is not directly after the loop: the jump skips the following
    // statement, while a break would run it, so the loop must stay.
    let src = r#"local st = 1
local r = 5
while true do
  if st == 1 then
    r = r + 1
    st = 2
  elseif st == 2 then
    goto done
  end
end
r = r + 5
::done::
return r"#;
    let (code, _sig) = check_passes(src);
    assert!(code.contains("while"), "a skipping goto was normalised:\n{code}");
    assert!(code.contains("goto"), "the jump was rewritten:\n{code}");
}
#[test]
fn unflattens_a_dispatcher_with_a_nested_state_choice() {
    // The first arm picks its next state with a nested `if` chain, so one
    // runtime test selects between two further tests. Every leaf leads to an
    // arm that returns, so each path is emitted in its own branch and the
    // dispatcher disappears.
    let src = r#"local function run(a)
  local st = 1
  local r = a
  while true do
    if st == 1 then
      if r > 10 then
        if a > 2 then
          st = 2
        else
          st = 3
        end
      else
        st = 4
      end
    elseif st == 2 then
      r = r * 2
      st = 9
    elseif st == 3 then
      r = r - 1
      st = 9
    elseif st == 4 then
      r = r + 4
      st = 9
    elseif st == 9 then
      return r
    end
  end
end
return tostring(run(1)) .. "," .. tostring(run(20)) .. "," .. tostring(run(3))"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("5,40,7"), "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
    assert!(!code.contains("st == 1"), "the dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_nested_state_choice_that_breaks() {
    // One leaf leaves the dispatcher with a break instead of returning. The
    // branch replaces the loop, so falling out of it continues exactly where
    // the break did; the state is never read after the loop, so no leaf needs
    // to write it.
    // The value carries a runtime-dependent term: with a plain literal the
    // constant folder would resolve the whole example before the structural
    // pass can decide.
    let src = r#"local st = 1
local r = 5 + #_G
while true do
  if st == 1 then
    if r > 10 then
      if r > 20 then
        st = 2
      else
        st = 3
      end
    else
      st = 4
    end
  elseif st == 2 then
    return r
  elseif st == 3 then
    break
  elseif st == 4 then
    return r + 1
  end
end
return r"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("6"), "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_split_inside_a_nested_state_choice() {
    // One leaf of the choice runs an arm whose own fork leaves the loop at two
    // different states. Each side of that fork writes its own final state, the
    // choice leaf ends at the split, and the state read after the loop sees the
    // value the executed path actually stopped at.
    let src = r#"local st = 1
local r = 3 + #_G
while st ~= 0 do
  if st == 1 then
    if r > 2 then
      if r > 5 then
        st = 2
      else
        st = 3
      end
    else
      st = 4
    end
  elseif st == 2 then
    r = r + 2
    if r > 10 then
      st = 0
    else
      st = 7
    end
  elseif st == 3 then
    st = 7
  elseif st == 4 then
    st = 0
  elseif st == 7 then
    break
  end
end
return st, r"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[7, 3]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the dispatcher survived:\n{code}");
    assert!(!code.contains("st == 2"), "the dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_multi_target_state_update() {
    // Lua evaluates every value before it assigns any target, so the tag keeps
    // its own value while the state target is consumed by the trace. The update
    // is the last statement of the arm, as the reader requires.
    let (code, sig) = check_passes(
        r#"local pc, tag = 0, "a"
           local out = ""
           while true do
             if pc == 0 then
               out = out .. tag
               pc, tag = 1, "b"
             elseif pc == 1 then
               out = out .. tag
               pc, tag = 2, tag .. "c"
             else
               break
             end
           end
           return out .. tag"#,
    );
    assert_eq!(sig, "Completed|[\"abbc\"]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the multi-target dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_range_tree_with_a_multi_target_update() {
    // The state is the second target and the first one reads it. The read must
    // see the value of the visit, not the live local, which the recovered block
    // no longer writes.
    let (code, sig) = check_passes(
        r#"local pc = 0
           local seen = -1
           while true do
             if pc <= 0 then
               pc = 1
             elseif pc <= 1 then
               seen, pc = pc, 2
             else
               break
             end
           end
           return seen"#,
    );
    assert_eq!(sig, "Completed|[1]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the range dispatcher survived:\n{code}");
}

#[test]
fn unflattens_a_cell_multi_target_state_update() {
    // The state cell and another local are written in one multiple assignment;
    // the cell store is consumed and the other target survives at the same
    // position.
    let (code, sig) = check_passes(
        r#"local st = {0}
           local tag = "a"
           local out = ""
           while true do
             local s = st[1]
             if s == 0 then
               out = out .. tag
               st[1], tag = 1, "b"
             elseif s == 1 then
               out = out .. tag
               st[1], tag = 2, tag .. "c"
             else
               break
             end
           end
           return out .. tag"#,
    );
    assert_eq!(sig, "Completed|[\"abbc\"]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the cell dispatcher survived:\n{code}");
}

#[test]
fn keeps_a_state_update_with_an_extra_value() {
    // `pc = 1, note()` evaluates the extra value and discards its result.
    // Dropping it would skip the call, so the loop stays.
    let (code, _) = check_passes(
        r#"local pc = 0
           local out = ""
           local function note() out = out .. "n" end
           while true do
             if pc == 0 then
               pc = 1, note()
             else
               break
             end
           end
           return out"#,
    );
    assert!(code.contains("while"), "the extra value was dropped:\n{code}");
}

#[test]
fn keeps_a_discarded_call_value_outside_a_state_update() {
    // The surplus value of `pc = 1, note()` is never stored, but Lua still
    // evaluates it, so constant evaluation may not truncate the list and skip
    // the call.
    let (code, sig) = check_passes(
        r#"local out = ""
           local function note() out = out .. "n" end
           local pc = 0
           pc = 1, note()
           return out, pc"#,
    );
    assert_eq!(sig, "Completed|[\"n\", 1]|[]", "the extra call was dropped: {sig}\n{code}");
    assert!(code.contains("note()"), "the extra call vanished:\n{code}");
}

#[test]
fn keeps_a_discarded_expression_that_can_raise() {
    // The second value is discarded, but evaluating it raises. Removing it
    // would turn a failing program into a successful one.
    let (code, _) = check_passes(
        r#"local x = 1
           local y = 2, nil + 1
           return x"#,
    );
    assert!(code.contains("nil + 1"), "the raising value was dropped:\n{code}");
}

#[test]
fn keeps_a_state_update_with_two_state_targets() {
    // Two targets write the same state. Under Lua's right-to-left stores the
    // effective value is the first one, and the trace cannot pick a single
    // next state, so it preserves the loop.
    let (code, _) = check_passes(
        r#"local pc = 0
           while true do
             if pc == 0 then
               pc, pc = 1, 2
             else
               break
             end
           end
           return pc"#,
    );
    assert!(code.contains("while"), "an ambiguous state write was traced:\n{code}");
}

#[test]
fn unflattens_a_state_update_that_reads_the_state() {
    // The update reads the state and the surviving target keeps its own value.
    // The trace resolves the arithmetic against the visit, so the loop folds.
    let (code, sig) = check_passes(
        r#"local pc, acc = 0, 0
           while true do
             if pc == 0 then
               pc, acc = pc + 1, acc + 10
             elseif pc == 1 then
               pc, acc = pc + 1, acc + 10
             else
               break
             end
           end
           return pc, acc"#,
    );
    assert_eq!(sig, "Completed|[2, 20]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the arithmetic dispatcher survived:\n{code}");
}

#[test]
fn refuses_a_state_fed_by_the_second_result_of_a_call() {
    // `x, s = f()` gives the state the second return value. The split cannot
    // see that value, and assuming nil would follow a different branch, so the
    // dispatcher has to stay.
    let src = r#"local function f() return 10, 2 end
local s = 1
local x = 0
local y = 0
while s ~= 0 do
  if s == 1 then
    x, s = f()
  elseif s == 2 then
    y = 99
    s = 0
  else
    s = 0
  end
end
return x, y"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "an unknown extra return was traced: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
    assert!(
        signature(&run(&code)).contains("10, 99"),
        "the preserved program changed behaviour: {code}"
    );
}

#[test]
fn keeps_an_expanding_tail_when_the_state_has_an_explicit_value() {
    // Removing the explicit state value from `s, x, y = 2, f()` must leave
    // `x, y = f()`; padding it with nil would truncate the call to one value.
    let src = r#"local function f() return 10, 20 end
local s = 1
local x, y = 0, 0
while s ~= 0 do
  if s == 1 then
    s, x, y = 2, f()
  elseif s == 2 then
    s = 0
  end
end
return x, y"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the expanding tail refused the split: {code}");
    assert!(!code.contains("while"), "the dispatcher survived: {code}");
    assert!(
        signature(&run(&code)).contains("10, 20"),
        "the surviving assignment truncated the call: {code}"
    );
}

#[test]
fn refuses_a_surviving_value_that_reads_a_nested_wrapper_local() {
    // The update value `x + 1` belongs to the inner do block. Lifting the
    // surviving assignment to the outer wrapper would read a global instead,
    // so the dispatcher has to stay.
    let src = r#"x = 999
local function go()
  local s = 1
  local t = 0
  while s ~= 0 do
    if s == 1 then
      do
        do
          local x = 41
          s, t = 2, x + 1
        end
      end
    elseif s == 2 then
      s = 0
    end
  end
  return t
end
return go()"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a nested value escaped its wrapper: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
    assert!(
        signature(&run(&code)).contains("42"),
        "the preserved program changed behaviour: {code}"
    );
}

#[test]
fn refuses_a_surviving_target_declared_in_a_nested_wrapper() {
    // The surviving target `t` is declared in the inner do block. Appending
    // its assignment to the outer wrapper would write a global, so the
    // dispatcher has to stay.
    let src = r#"local s = 1
local out = ""
while s ~= 0 do
  if s == 1 then
    do
      do
        local t
        s, t = 2, "x"
      end
    end
  elseif s == 2 then
    out = out .. "b"
    s = 0
  end
end
return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a nested target escaped its wrapper: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
}

#[test]
fn unflattens_a_surviving_assignment_that_reads_a_visible_wrapper_local() {
    // The local `x` is declared directly in the wrapper, so the surviving
    // assignment stays in the same block and reads the value it always read.
    let src = r#"local s = 1
local out = 0
while s ~= 0 do
  if s == 1 then
    do
      local x = 41
      s, out = 2, x + 1
    end
  elseif s == 2 then
    s = 0
  end
end
return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the visible local refused the split: {code}");
    assert!(!code.contains("while"), "the dispatcher survived: {code}");
    assert!(
        signature(&run(&code)).contains("42"),
        "the surviving assignment changed behaviour: {code}"
    );
}

#[test]
fn keeps_the_scope_of_a_surviving_target() {
    // The local tag lives inside the do block. Lifting the surviving assignment
    // out of the block would write a global instead, so it stays inside and the
    // global stays nil.
    let (code, sig) = check_passes(
        r#"local pc = 0
           local out = ""
           while true do
             if pc == 0 then
               do
                 local tag = "a"
                 out = out .. tag
                 pc, tag = 1, "b"
               end
             else
               break
             end
           end
           return out, tag"#,
    );
    assert_eq!(sig, "Completed|[\"a\", nil]|[]", "wrong result: {sig}\n{code}");
    assert!(!code.contains("while"), "the do-wrapped dispatcher survived:\n{code}");
}

#[test]
fn keeps_a_state_update_fed_by_another_value() {
    // The update reads a global that the surviving assignment could change. The
    // trace resolves the update after that assignment would have run, so it
    // refuses instead of assuming the value is still the same.
    let (code, _) = check_passes(
        r#"local pc = 0
           local out = ""
           while true do
             if pc == 0 then
               out, pc = out .. "a", marker
             else
               break
             end
           end
           return out, pc"#,
    );
    assert!(code.contains("while"), "a non-state update was traced:\n{code}");
}

#[test]
fn keeps_a_cell_update_that_rewrites_its_snapshot() {
    // The snapshot local is declared and dropped with the loop body, so a
    // surviving write to it would have no declaration. The loop stays.
    let (code, _) = check_passes(
        r#"local st = {0}
           local out = ""
           while true do
             local s = st[1]
             if s == 0 then
               out = out .. "a"
               st[1], s = s + 1, 9
             else
               break
             end
           end
           return out, s"#,
    );
    assert!(code.contains("while"), "a snapshot-rewriting update was traced:\n{code}");
}

#[test]
fn unflattens_a_scalar_dispatcher_that_returns_from_a_leaf() {
    // The second arm returns from the enclosing function instead of storing
    // another state. The return is emitted and the trace stops at it, so the
    // loop disappears instead of being preserved.
    let (code, sig) = check_passes(
        r#"local state = 1
           local acc = 0
           while true do
             if state == 1 then
               acc = acc + 10
               state = 2
             elseif state == 2 then
               return acc + 1
             end
           end"#,
    );
    assert!(
        !code.contains("while"),
        "the returning dispatcher survived:\n{code}"
    );
    assert!(
        sig.starts_with("Completed|[11]"),
        "wrong result: {sig}\n{code}"
    );
}
#[test]
fn unflattens_a_range_tree_cell_dispatcher() {
    // A compiled switch is often lowered to a binary search over the state
    // value instead of one equality test per arm. The trace selects the leaf
    // the current state reaches, so ranges are just another way of keying the
    // same dispatcher.
    let (code, sig) = check_passes(
        r#"local state = {1}
           local acc = 0
           while state[1] ~= 0 do
             if state[1] <= 4 then
               if state[1] <= 2 then
                 acc = acc + 10
                 state[1] = 3
               else
                 acc = acc + 20
                 state[1] = 6
               end
             else
               acc = acc + 30
               state[1] = 0
             end
           end
           return acc"#,
    );
    assert!(
        !code.contains("while"),
        "the range dispatcher survived:\n{code}"
    );
    assert!(
        sig.starts_with("Completed|[60]"),
        "wrong result: {sig}\n{code}"
    );
}

#[test]
fn unflattens_a_snapshot_range_tree_with_a_returning_leaf() {
    // The search tree reads a per-iteration snapshot and ends in a leaf that
    // returns from the enclosing function instead of storing another state.
    // The trace emits the return and stops; the ranges are resolved against the
    // state the leaf is entered with.
    let (code, sig) = check_passes(
        r#"local state = {1}
           local acc = 0
           while true do
             local s = state[1]
             if s <= 2 then
               acc = acc + 10
               state[1] = 3
             elseif s <= 4 then
               acc = acc + 20
               state[1] = 6
             else
               return acc + 1
             end
           end"#,
    );
    assert!(
        !code.contains("while"),
        "the returning range dispatcher survived:\n{code}"
    );
    assert!(
        sig.starts_with("Completed|[31]"),
        "wrong result: {sig}\n{code}"
    );
}
#[test]
fn unflattens_a_repeat_cell_dispatcher() {
    let (code, _) = check_passes(
        r#"local state = {1}
           local out = ""
           repeat
             if state[1] == 1 then
               out = out .. "a"
               state[1] = 2
             elseif state[1] == 2 then
               out = out .. "b"
               state[1] = 0
             end
           until state[1] == 0
           return out"#,
    );
    assert!(!code.contains("repeat"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_cell_dispatcher_with_a_closed_conditional_update() {
    // `(state[1] == 1) and 2 or 0` is a logical expression, not arithmetic.
    // The exact evaluator proves its value for the known cell state, so the
    // dispatcher is recoverable.
    let (code, sig) = check_passes(
        r#"local state = {1}
           local out = ""
           while state[1] ~= 0 do
             if state[1] == 1 then
               out = out .. "a"
               state[1] = (state[1] == 1) and 2 or 0
             elseif state[1] == 2 then
               out = out .. "b"
               state[1] = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "closed conditional update was refused: {code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_cell_dispatcher_with_an_unknown_conditional_fork() {
    // The condition reads a runtime value, but `flag and 2 or 3` selects
    // between two literal states, so the update is a two-way fork the trace
    // can emit and follow one path from.
    let src = r#"local function go(flag)
  local state = {1}
  local out = ""
  while state[1] ~= 0 do
    if state[1] == 1 then
      out = out .. "a"
      state[1] = flag and 2 or 3
    elseif state[1] == 2 then
      out = out .. "b"
      state[1] = 0
    elseif state[1] == 3 then
      out = out .. "c"
      state[1] = 0
    end
  end
  return out
end
return go(true), go(false)"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the conditional fork was refused:\n{code}");
    assert!(!code.contains("while"), "dispatcher survived:\n{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
}

#[test]
fn refuses_a_cell_dispatcher_with_a_falsy_and_or_target() {
    // `flag and false or 2` always stores 2: the middle operand is falsy, so
    // the expression is not a two-target fork and the loop has to stay.
    let (code, _) = check_passes(
        r#"local state = {1}
           local out = ""
           while state[1] ~= 0 do
             if state[1] == 1 then
               out = out .. "a"
               state[1] = FLAG and false or 2
             elseif state[1] == 2 then
               out = out .. "b"
               state[1] = 0
             end
           end
           return out"#,
    );
    assert!(code.contains("while"), "{code}");
}

#[test]
fn does_not_fold_a_table_read_in_a_loop_condition_written_by_the_body() {
    let src = r#"local state = {1}
local out = ""
while state[1] ~= 0 do
  out = out .. "a"
  state[1] = state[1] - 1
end
return out"#;
    let (code, sig) = check_passes(src);
    assert_eq!(sig, "Completed|[\"a\"]|[]");
    assert!(code.contains("while state[1] ~= 0"), "loop condition was folded across the back edge:\n{code}");
}

#[test]
fn unflattens_a_nested_dispatcher_with_inner_side_effects() {
    let (code, _) = check_passes(
        r#"local outer = 1
           local out = ""
           while true do
             if outer == 1 then
               local inner = 1
               while true do
                 if inner == 1 then
                   out = out .. "a"
                   outer = 2
                   inner = 0
                 else
                   break
                 end
               end
             elseif outer == 2 then
               out = out .. "b"
               break
             else
               break
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_dispatcher_that_ends_through_a_control_flag() {
    // The loop tests a flag while the arms advance a separate state local.
    // The arm that clears the flag is the loop exit, so the dispatcher is a
    // straight-line sequence and the flag disappears with the loop.
    let (code, sig) = check_passes(
        r#"local alive = true
           local pc = 1
           local out = 0
           while alive do
             if pc == 1 then
               out = out + 1
               pc = 2
             elseif pc == 2 then
               out = out + 10
               alive = false
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("11"), "{sig}");
}

#[test]
fn unflattens_a_flag_dispatcher_with_an_ordered_test_tree() {
    // The same two-variable shape with ordered comparisons instead of one
    // equality test per state.
    let (code, sig) = check_passes(
        r#"local alive, pc = true, 1
           local out = 0
           while alive do
             if pc <= 5 then
               if pc < 3 then
                 if pc == 1 then
                   out = out + 10
                   pc = 2
                 else
                   out = out + 20
                   pc = 5
                 end
               else
                 out = out + 30
                 alive = false
               end
             else
               out = out + 40
               alive = false
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("60"), "{sig}");
}

#[test]
fn unflattens_a_flag_dispatcher_that_exits_through_its_default_arm() {
    // The flag is cleared in the else arm, which is the dispatcher default:
    // a state with no matching branch reaches it and the loop stops there.
    let (code, sig) = check_passes(
        r#"local alive = true
           local pc = 1
           local out = 0
           while alive do
             if pc == 1 then
               out = out + 1
               pc = 2
             else
               out = out + 10
               alive = false
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("11"), "{sig}");
}

#[test]
fn unflattens_a_control_flag_loop_that_breaks() {
    // The flag is never stored: the loop is exited by a break and the state
    // local still advances, so the flag is pure loop control.
    let (code, sig) = check_passes(
        r#"local alive = true
           local pc = 1
           local out = 0
           while alive do
             if pc == 1 then
               out = out + 1
               pc = 2
             elseif pc == 2 then
               out = out + 10
               break
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("11"), "{sig}");
}

#[test]
fn unflattens_a_dispatcher_arm_with_a_nested_break_loop() {
    // The arm runs a repeat whose break belongs to that repeat. The break
    // cannot skip dispatcher work, so the arm is copied verbatim and the
    // dispatcher linearises. The test runs the unflatten pass alone so no
    // later evaluation can hide whether this pass accepted the arm.
    let src = r#"local function go(n)
  local pc = 1
  local out = 0
  while pc ~= 0 do
    if pc == 1 then
      repeat
        n = n - 1
        if n < 3 then break end
        out = out + 10
      until false
      pc = 2
    elseif pc == 2 then
      out = out + n
      pc = 0
    end
  end
  return out
end
return go(5)"#;
    let original = run(src);
    let mut module = lower(src);
    let stats = baka_transform::unflatten::run(&mut module);
    assert_eq!(stats.dispatchers, 1, "{stats:?}");
    let transformed = run_module(&module, src);
    assert_eq!(signature(&transformed), signature(&original));
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("while"), "dispatcher survived: {code}");
    assert!(code.contains("repeat"), "the nested loop was dropped: {code}");
    assert_eq!(signature(&original), "Completed|[22]|[]");
}

#[test]
fn keeps_a_dispatcher_arm_that_breaks_out_of_the_loop() {
    // The break sits outside every nested loop, so removing the dispatcher
    // would let it skip the rest of the visit instead of ending the loop.
    let (code, dispatchers) = unflatten_only(
        r#"local function go(n)
  local pc = 1
  local out = 0
  while pc ~= 0 do
    if pc == 1 then
      out = out + 1
      if n > 2 then break end
      pc = 2
    elseif pc == 2 then
      out = out + 10
      pc = 0
    end
  end
  return out
end
return go(5)"#,
    );
    assert_eq!(dispatchers, 0, "an escaping break was linearised: {code}");
    assert!(code.contains("while"), "dispatcher was unflattened: {code}");
}

#[test]
fn unflattens_a_dispatcher_with_an_affine_state() {
    // The state is stored as an offset from a runtime value, so every branch
    // key is a sum no constant pass can fold. The rebase removes the base and
    // the ordinary equality-chain trace applies.
    let (code, _) = check_passes(
        r#"local base = os.time() - 5000
local out = ""
local state = 2 + base
while state ~= 6 + base do
  if state == 2 + base then
    out = out .. "a"
    state = 5 + base
  elseif state == 5 + base then
    out = out .. "b"
    state = base - 1
  elseif state == base - 1 then
    out = out .. "c"
    state = 6 + base
  end
end
return out"#,
    );
    assert!(
        !code.contains("while"),
        "affine dispatcher survived: {code}"
    );
    assert!(!code.contains("+ base"), "the affine form survived: {code}");
}

#[test]
fn unflattens_an_affine_state_assigned_before_the_loop() {
    // The state is declared at the top of the block and initialised just
    // before the loop. The declaration proves that no read after the loop can
    // escape the block, so the assignment form is safe to rebase too.
    let (code, _) = check_passes(
        r#"local base = os.time()
local state
local out = ""
state = 2 + base
while state ~= 4 + base do
  if state == 2 + base then
    out = out .. "a"
    state = 3 + base
  elseif state == 3 + base then
    out = out .. "b"
    state = 4 + base
  end
end
return out"#,
    );
    assert!(
        !code.contains("while"),
        "assigned affine dispatcher survived: {code}"
    );
}

#[test]
fn unflattens_an_affine_state_declared_with_its_counters() {
    // A flattened helper often declares the state beside the counters it keeps
    // in the same scope, and the state is not always the first variable. Only
    // the slot the condition tests may be rebased, so the counters keep their
    // initial values and the loop linearises.
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local steps, state, step = 0, 2 + base, 1
while state ~= 6 + base do
  if state == 2 + base then
    out = out .. "a"
    state = 3 + base
  elseif state == 3 + base then
    out = out .. "b"
    state = 6 + base
  end
end
return out"#,
    );
    assert!(dispatchers > 0, "shared declaration survived: {code}");
    assert!(!code.contains("while"), "the loop survived: {code}");
    assert!(!code.contains("+ base"), "the affine form survived: {code}");
}

#[test]
fn unflattens_an_affine_state_assigned_with_other_variables() {
    // The same shape as an assignment: the state is one target of a multiple
    // assignment whose other targets are unrelated locals.
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local state, step = 0, 0
state, step = 2 + base, 1
while state ~= 5 + base do
  if state == 2 + base then
    out = out .. "a"
    state = 3 + base
  elseif state == 3 + base then
    out = out .. "b"
    state = 5 + base
  end
end
return out"#,
    );
    assert!(dispatchers > 0, "shared assignment survived: {code}");
    assert!(!code.contains("while"), "the loop survived: {code}");
    assert!(!code.contains("+ base"), "the affine form survived: {code}");
}

#[test]
fn unflattens_an_affine_range_dispatcher() {
    let (code, sig) = check_passes(
        r#"local base = os.time() % 1000
local out = ""
local state = 3 + base
while state ~= 6 + base do
  if state <= 4 + base then
    out = out .. "a"
    state = 7 + base
  elseif state <= 5 + base then
    out = out .. "b"
    state = 6 + base
  else
    out = out .. "c"
    state = 6 + base
  end
end
return out"#,
    );
    assert!(
        !code.contains("while"),
        "affine range dispatcher survived: {code}"
    );
    assert_eq!(sig, "Completed|[\"ac\"]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn unflattens_an_affine_repeat_dispatcher() {
    let (code, sig) = check_passes(
        r#"local base = os.time()
local out = ""
local state = 2 + base
repeat
  if state == 2 + base then
    out = out .. "a"
    state = 3 + base
  elseif state == 3 + base then
    out = out .. "b"
    state = 4 + base
  end
until state == 4 + base
return out"#,
    );
    assert!(
        !code.contains("repeat"),
        "affine repeat dispatcher survived: {code}"
    );
    assert_eq!(sig, "Completed|[\"ab\"]|[]", "wrong result: {sig}\n{code}");
}

#[test]
fn keeps_an_affine_dispatcher_whose_state_is_read_after_the_loop() {
    // The rebase changes the value the state local holds, so a later read
    // makes it observable and the loop must stay exactly as written.
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local state = 2 + base
while state ~= 4 + base do
  if state == 2 + base then
    out = out .. "a"
    state = 3 + base
  else
    out = out .. "b"
    state = 4 + base
  end
end
return out .. tostring(state - base)"#,
    );
    assert_eq!(dispatchers, 0, "an observed affine state was rebased: {code}");
    assert!(code.contains("while"), "the loop was rewritten: {code}");
}

#[test]
fn keeps_an_affine_dispatcher_whose_state_outlives_the_block() {
    // The state is declared outside the block, so a read after the loop that
    // closes the block can observe the rebased value. Only a declaration
    // immediately before the loop is rebased.
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local state
do
  state = 2 + base
  while state ~= 4 + base do
    if state == 2 + base then
      state = 4 + base
    end
  end
end
return state - base"#,
    );
    assert_eq!(dispatchers, 0, "an escaping affine state was rebased: {code}");
    assert!(code.contains("while"), "the loop was rewritten: {code}");
}

#[test]
fn keeps_an_affine_dispatcher_that_uses_the_state_as_a_value() {
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local state = 2 + base
while state ~= 4 + base do
  if state == 2 + base then
    out = out .. tostring(state - base)
    state = 3 + base
  else
    out = out .. "b"
    state = 4 + base
  end
end
return out"#,
    );
    assert_eq!(dispatchers, 0, "a value use was rebased: {code}");
    assert!(code.contains("while"), "the loop was rewritten: {code}");
}

#[test]
fn keeps_an_affine_dispatcher_whose_base_is_written_in_the_loop() {
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local state = 2 + base
while state ~= 4 + base do
  if state == 2 + base then
    base = base + 1
    out = out .. "a"
    state = 3 + base
  else
    out = out .. "b"
    state = 4 + base
  end
end
return out"#,
    );
    assert_eq!(dispatchers, 0, "a moved base was rebased: {code}");
    assert!(code.contains("while"), "the loop was rewritten: {code}");
}

#[test]
fn keeps_an_affine_state_whose_assignment_rewrites_the_base() {
    // The offset is read before the assignment stores the new base, so the
    // loop tests a base value the initialiser never saw. Rebasing the state
    // would use the wrong offset and change the branch decisions.
    let (code, dispatchers) = unflatten_only(
        r#"local base = os.time()
local out = ""
local state, other = 0, 0
state, base = base - 2, base + 5
while state ~= base + 1 do
  if state == base - 2 then
    out = out .. "a"
    state = base + 1
  end
end
return out"#,
    );
    assert_eq!(dispatchers, 0, "a rewritten base was rebased: {code}");
    assert!(code.contains("while"), "the loop was rewritten: {code}");
}

#[test]
fn keeps_a_flag_loop_whose_flag_is_read_by_an_arm() {
    // A read flag is part of the program state, not loop control: removing the
    // loop would freeze the value the arm observes.
    let src = r#"local alive = true
local pc = 1
local out = 0
while alive do
  if pc == 1 then
    if alive then out = out + 1 end
    pc = 2
  elseif pc == 2 then
    alive = false
  end
end
return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a read flag was treated as loop control: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
    assert!(signature(&run(&code)).contains("1"), "{code}");
}

#[test]
fn keeps_a_flag_loop_that_clears_the_flag_before_its_state_store() {
    // `alive = false` runs before the arm stores its next state, so the loop
    // exits after that arm even though the state says another arm runs. A
    // trailing-store rewrite would follow the wrong state.
    let src = r#"local alive = true
local pc = 1
local out = 0
while alive do
  if pc == 1 then
    alive = false
    out = out + 1
    pc = 2
  elseif pc == 2 then
    out = out + 10
    alive = false
  end
end
return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a mid-arm flag clear was accepted: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
    assert!(signature(&run(&code)).contains("1"), "{code}");
}

#[test]
fn keeps_a_flag_loop_whose_flag_is_captured() {
    // A closure observes the flag, so the loop cannot be removed: the closure
    // would no longer see the clear that ends the loop.
    let src = r#"local alive = true
local pc = 1
local out = 0
local function stop() alive = false end
while alive do
  if pc == 1 then
    out = out + 1
    stop()
    pc = 2
  elseif pc == 2 then
    out = out + 10
    alive = false
  end
end
return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "a captured flag was treated as loop control: {code}");
    assert!(code.contains("while"), "the dispatcher was unflattened: {code}");
    assert!(signature(&run(&code)).contains("1"), "{code}");
}

#[test]
fn unflattens_a_truthiness_terminated_dispatcher() {
    let (code, _) = check_passes(
        r#"local state = 1
           local out = ""
           while state do
             if state == 1 then
               out = out .. "a"
               state = 2
             elseif state == 2 then
               out = out .. "b"
               state = nil
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_nil_comparison_dispatcher() {
    let (code, _) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= nil do
             if state == 1 then
               out = out .. "a"
               state = nil
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"a\""), "{code}");
}

#[test]
fn unflattens_a_truthiness_terminated_cell_dispatcher() {
    let (code, _) = check_passes(
        r#"local state = {1}
           local out = ""
           while state[1] do
             if state[1] == 1 then
               out = out .. "a"
               state[1] = 2
             elseif state[1] == 2 then
               out = out .. "b"
               state[1] = nil
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_transition_map_with_a_missing_terminal_key() {
    let (code, _) = check_passes(
        r#"local next_state = {[1] = 2, [2] = 3}
           local state = 1
           local out = ""
           while state do
             if state == 1 then
               out = out .. "a"
             elseif state == 2 then
               out = out .. "b"
             elseif state == 3 then
               out = out .. "c"
             end
             state = next_state[state]
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"abc\""), "{code}");
}

#[test]
fn evaluates_a_decoder_that_captures_a_read_only_literal_table() {
    let (code, _) = check_passes(
        r#"local alphabet = { ["1"] = "A", ["2"] = "B", ["3"] = "C" }
           local function dec(s)
             local out = {}
             for i = 1, #s do
               out[i] = alphabet[s:sub(i, i)]
             end
             return table.concat(out)
           end
           return dec("123")"#,
    );
    assert!(code.contains("\"ABC\""), "{code}");
    assert!(!code.contains("alphabet["), "{code}");
}

#[test]
fn refuses_a_decoder_capture_that_the_program_writes_to() {
    let (code, _) = check_passes(
        r#"local alphabet = { ["1"] = "A", ["2"] = "B" }
           local function dec(s)
             return alphabet[s]
           end
           alphabet["1"] = "Z"
           return dec("1")"#,
    );
    assert!(!code.contains("\"A\"") || code.contains("alphabet"), "{code}");
}

#[test]
fn refuses_a_decoder_capture_that_escapes_to_a_call() {
    let (code, _) = check_passes(
        r#"local alphabet = { ["1"] = "A", ["2"] = "B" }
           local function dec(s)
             return alphabet[s]
           end
           local function mutate(t)
             t["1"] = "Z"
           end
           mutate(alphabet)
           return dec("1")"#,
    );
    assert!(code.contains("mutate(alphabet)"), "{code}");
}

#[test]
fn unflattens_a_handler_table_dispatcher() {
    let (code, _) = check_passes(
        r#"local acc = 0
           local state = 1
           local handlers = {
             [1] = function() acc = acc + 1 state = 2 end,
             [2] = function() acc = acc * 3 state = 3 end,
             [3] = function() acc = acc + 10 state = 0 end,
           }
           while state ~= 0 do
             handlers[state]()
           end
           return acc"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("handlers["), "{code}");
    // The linearised handler bodies are fully constant folded afterwards.
    assert!(code.contains("return 13"), "{code}");
}

#[test]
fn unflattens_a_handler_table_with_string_states_and_residual_locals() {
    let (code, _) = check_passes(
        r#"local out = ""
           local state = "start"
           local handlers = {
             start = function()
               local piece = "a"
               out = out .. piece
               state = "middle"
             end,
             middle = function()
               out = out .. "b"
               state = "done"
             end,
           }
           while state ~= "done" do
             handlers[state]()
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("handlers["), "{code}");
    // The linearised handler bodies are fully constant folded afterwards.
    assert!(code.contains("return \"ab\""), "{code}");
}

#[test]
fn unflattens_a_field_installed_handler_table_dispatcher() {
    let src = r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = {
             [1] = function() out = out .. "a" state = 2 end,
             [2] = function() out = out .. "b" state = 0 end,
           }
           while state ~= 0 do
             env.handlers[state]()
           end
           return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the install was not recovered:\n{code}");
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("handlers["), "{code}");
    // The full pipeline must preserve the recovered program.
    let (code, _) = check_passes(src);
    assert!(!code.contains("while"), "{code}");
}

#[test]
fn unflattens_a_string_state_field_handler_table() {
    let src = r#"local out = ""
           local state = "start"
           local env = {}
           env["handlers"] = {
             start = function() out = out .. "A" state = "middle" end,
             middle = function() out = out .. "B" state = "done" end,
           }
           while state ~= "done" do
             env["handlers"][state]()
           end
           return out"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the string-keyed field was not recovered:\n{code}");
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("handlers["), "{code}");
    let (code, _) = check_passes(src);
    assert!(!code.contains("while"), "{code}");
}

#[test]
fn unflattens_an_integer_keyed_field_handler_table() {
    let src = r#"local acc = 0
           local state = 1
           local env = {}
           env[7] = {
             [1] = function() acc = acc + 2 state = 2 end,
             [2] = function() acc = acc + 3 state = 0 end,
           }
           while state ~= 0 do
             env[7][state]()
           end
           return acc"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the integer-keyed field was not recovered:\n{code}");
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("handlers["), "{code}");
    let (code, _) = check_passes(src);
    assert!(!code.contains("while"), "{code}");
}

/// A field-installed handler table may only be recovered when every guard
/// holds; the dispatcher pass alone has to leave the loop in place.
fn assert_field_handler_refused(src: &str) {
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 0, "recovered a refused shape:\n{code}\n{src}");
    assert!(code.contains("while"), "{code}");
}

#[test]
fn refuses_a_field_handler_table_with_an_alias() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           local alias = env
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_field_handler_table_that_escapes() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           print(env)
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_second_field_on_the_handler_root() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.other = 1
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_conditional_field_install() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           if true then
             env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           end
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_field_install_after_the_dispatch_loop() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           while state ~= 0 do env.handlers[state]() end
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           return out"#,
    );
}

#[test]
fn refuses_a_computed_field_key() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           local key = "handlers"
           env[key] = { [1] = function() out = out .. "a" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_handler_that_mentions_the_root() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = {
             [1] = function() env.marker = 1 out = out .. "a" state = 0 end,
           }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_field_handler_table_in_a_function_with_a_label() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           ::done::
           return out"#,
    );
}

#[test]
fn refuses_a_non_empty_handler_root() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = { marker = 1 }
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_second_install_on_the_same_handler_root() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = { [1] = function() out = out .. "a" state = 0 end }
           env.handlers = { [1] = function() out = out .. "b" state = 0 end }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_field_install_with_a_non_closure_entry() {
    assert_field_handler_refused(
        r#"local out = ""
           local state = 1
           local env = {}
           env.handlers = { [1] = 1 }
           while state ~= 0 do env.handlers[state]() end
           return out"#,
    );
}

#[test]
fn refuses_a_handler_table_that_is_called_elsewhere() {
    let (code, _) = check_passes(
        r#"local acc = 0
           local state = 1
           local handlers = {
             [1] = function() acc = acc + 1 state = 0 end,
           }
           handlers[1]()
           while state ~= 0 do
             handlers[state]()
           end
           return acc"#,
    );
    assert!(code.contains("while"), "{code}");
}

#[test]
fn eliminates_a_dead_literal_table_and_its_stores() {
    let (code, _) = check_passes(
        r#"local out = {}
           out[1] = "H"
           out[2] = "i"
           return "Hi""#,
    );
    assert!(!code.contains("out"), "{code}");
    assert!(code.contains("\"Hi\""), "{code}");
}

#[test]
fn eliminates_a_dead_table_after_a_modelled_move() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = { 1, 2, 3 }
           table.move(t, 1, 2, 3)
           return t[3] + t[4]"#,
    );
    assert!(!code.contains("table.move"), "the dead move survived:\n{code}");
    assert!(!code.contains("local t"), "the dead table survived:\n{code}");
}

#[test]
fn eliminates_a_dead_setmetatable_setup() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local proto = { x = 41 }
           local t = setmetatable({}, { __index = proto })
           return t.x + 1"#,
    );
    assert!(!code.contains("setmetatable"), "a dead setmetatable survived:\n{code}");
    assert!(!code.contains("proto"), "the dead prototype survived:\n{code}");
}

#[test]
fn eliminates_a_dead_table_after_a_modelled_rawset() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = { 1, 2, 3 }
           rawset(t, 1, 10)
           return t[2]"#,
    );
    assert!(!code.contains("rawset"), "the dead rawset survived:\n{code}");
    assert!(!code.contains("local t"), "the dead table survived:\n{code}");
}

#[test]
fn keeps_a_table_mutated_through_a_computed_bound() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = { 1, 2, 3 }
           local i
           if host then i = 1 else i = 2 end
           table.move(t, i, 2, 3)
           return t[3]"#,
    );
    assert!(code.contains("table.move"), "an unmodelled move was dropped:\n{code}");
}

#[test]
fn keeps_a_finalizing_metatable_on_a_dead_table() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = { 1 }
           setmetatable(t, { __gc = function() return 1 end })
           return t[1]"#,
    );
    assert!(
        code.contains("setmetatable"),
        "a finalizing metatable was dropped:\n{code}"
    );
}

#[test]
fn keeps_an_opaque_metatable_on_a_dead_table() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local proto = { x = 41 }
           local mt = { __index = proto }
           local t = setmetatable({}, mt)
           return t.x + 1"#,
    );
    assert!(
        code.contains("setmetatable"),
        "a setmetatable with an opaque metatable was dropped:\n{code}"
    );
}

#[test]
fn keeps_a_dead_table_store_with_a_nil_key() {
    // Lua rejects a nil table key, so the store is an observable error even
    // though the table itself is never read.
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = {}
           t[nil] = 1
           return 2"#,
    );
    assert!(code.contains("nil"), "a nil-key store was dropped:\n{code}");
    assert!(code.contains("local t"), "the table of a kept store was dropped:\n{code}");
}

#[test]
fn keeps_a_dead_table_store_with_a_key_that_may_be_nil() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local k
           if host then k = 1 else k = nil end
           local t = {}
           t[k] = 1
           return 2"#,
    );
    assert!(code.contains("t[k]"), "a store with an unchecked key was dropped:\n{code}");
}

#[test]
fn keeps_a_dead_table_with_a_newindex_metatable() {
    // The store of an absent key dispatches __newindex, so the dead store and
    // the table it writes must both stay.
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = {}
           setmetatable(t, { __newindex = function() return 1 end })
           t[1] = 2
           return 3"#,
    );
    assert!(
        code.contains("__newindex"),
        "a store-guarding metatable was dropped:\n{code}"
    );
    assert!(code.contains("t[1]"), "a __newindex store was dropped:\n{code}");
}

#[test]
fn keeps_a_dead_constructor_with_a_nil_key() {
    // Constructing the table raises, so the constructor is not a pure value.
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = {[nil] = 1}
           return 2"#,
    );
    assert!(code.contains("{ [nil]") || code.contains("{[nil]"), "a raising constructor was dropped:\n{code}");
}

#[test]
fn keeps_a_local_that_a_later_effectful_store_writes() {
    // Dropping the declaration would turn the store into a global write.
    let (code, _) = check_passes(
        r#"local x
           x = io.read()
           return 3"#,
    );
    assert!(code.contains("local x"), "a written local was removed:\n{code}");
}

#[test]
fn keeps_a_dead_table_store_beside_an_unremovable_target() {
    let (code, _) = check_passes(
        r#"local host = io.read()
           local t = {}
           local x
           t[1], x = 1, io.read()
           return 3"#,
    );
    assert!(code.contains("local t"), "the table of a mixed assignment was dropped:\n{code}");
    assert!(code.contains("t[1]"), "a store in a mixed assignment was dropped:\n{code}");
}

#[test]
fn keeps_an_unused_local_with_a_failing_division() {
    let (code, _) = check_passes(
        r#"local x = 1 // 0
           return 2"#,
    );
    assert!(code.contains("//"), "an integer division by zero was dropped:\n{code}");
}

#[test]
fn keeps_an_unused_local_with_a_failing_bitwise_not() {
    let (code, _) = check_passes(
        r#"local x = ~1.5
           return 2"#,
    );
    assert!(code.contains("~"), "a bitwise negation of a float was dropped:\n{code}");
}

#[test]
fn folds_a_nested_construction_store_into_the_constructor() {
    // A state table filled through a nested vector is folded by the structural
    // passes alone; whole-program evaluation is disabled here, so this proves
    // the construction merge and the nested model, not the sandbox.
    let (code, _) = check_passes(
        r#"local vm = {}
           vm.code = {}
           vm.code[1] = 7
           vm.code[2] = 35
           return vm.code[1] + vm.code[2]"#,
    );
    assert!(
        !code.contains("vm.code"),
        "the nested construction survived: {code}"
    );
}

#[test]
fn folds_a_literal_table_read_by_a_called_callback() {
    // The callback has a single definition and is called once, so it inlines
    // into straight-line code and the literal cell folds. A table that really
    // escapes (passed to `type`) is covered by the next test.
    let (code, _) = check_passes(
        r#"local out = {}
           out[1] = "H"
           local function get() return out[1] end
           return get()"#,
    );
    assert!(!code.contains("out"), "the folded table survived: {code}");
    assert!(code.contains("\"H\""), "the folded value is missing: {code}");
}

#[test]
fn keeps_a_literal_table_that_escapes() {
    let (code, _) = check_passes(
        r#"local out = {}
           out[1] = "H"
           return type(out)"#,
    );
    assert!(code.contains("out"), "{code}");
}

#[test]
fn keeps_a_literal_table_with_an_impure_store() {
    let (code, _) = check_passes(
        r#"local out = {}
           out[1] = print("side")
           return "x""#,
    );
    assert!(code.contains("out"), "{code}");
    assert!(code.contains("print(\"side\")"), "{code}");
}

#[test]
fn removes_gotos_that_fall_into_the_next_label() {
    let (code, sig) = check_passes(
        r#"local x = 1
           goto L1
           ::L1::
           x = x + 1
           goto L2
           ::L2::
           return x"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(!code.contains("::"), "{code}");
    assert!(sig.contains("2"), "{sig}");
}

#[test]
fn keeps_a_goto_that_skips_reachable_code() {
    let (code, sig) = check_passes(
        r#"local x = 0
           if x == 0 then goto done end
           x = 1
           ::done::
           return x"#,
    );
    assert!(code.contains("goto done"), "{code}");
    assert!(code.contains("::done::"), "{code}");
    assert!(sig.contains("0"), "{sig}");
}

#[test]
fn recovers_a_goto_loop_with_a_conditional_back_edge() {
    let (code, sig) = check_passes(
        r#"local x = 0
           ::again::
           x = x + 1
           if x < 3 then goto again end
           return x"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(!code.contains("::"), "{code}");
    assert!(sig.contains("3"), "{sig}");
}

fn unroll_only(src: &str) -> (String, u64) {
    let mut module = lower(src);
    let stats = baka_transform::unroll::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    (code, stats.loops)
}

#[test]
fn unrolls_a_goto_loop_with_a_side_effect_before_the_counter() {
    // The body runs before the trailing back edge decides whether to repeat,
    // so the call is preserved once per proven iteration and the counter is
    // replaced by its literal value.
    let (code, sig) = check_passes(
        r#"local x = 1
           ::top::
           x = x + 1
           print(x)
           if x < 3 then goto top end
           return x"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(!code.contains("::"), "{code}");
    assert!(sig.contains("[\"2\", \"3\"]"), "{sig}");
    assert!(code.contains("return 3"), "{code}");
}

#[test]
fn unrolls_a_goto_loop_with_a_table_field_counter() {
    let (code, sig) = check_passes(
        r#"local s = { pc = 0 }
           ::spin::
           s.pc = s.pc + 1
           print(s.pc)
           if s.pc < 3 then goto spin end
           return s.pc"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(sig.contains("[\"1\", \"2\", \"3\"]"), "{sig}");
    assert!(code.contains("return 3"), "{code}");
}

#[test]
fn refuses_a_goto_loop_with_a_nested_loop() {
    let src = r#"local x = 1
::top::
x = x + 1
do
  local y = 0
  while y < 2 do y = y + 1 end
  print(y)
end
if x < 3 then goto top end
return x"#;
    let (code, loops) = unroll_only(src);
    // The inner loop unrolls; the goto loop keeps its back edge because its
    // body hides control flow that the rewrite must not duplicate blindly.
    assert!(code.contains("goto top"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(loops, 1, "{code}");
}

#[test]
fn refuses_a_goto_loop_with_a_return_inside() {
    let src = r#"local x = 1
::top::
x = x + 1
if x == 2 then return x end
if x < 3 then goto top end
return 0"#;
    let (code, loops) = unroll_only(src);
    assert_eq!(loops, 0, "{code}");
    assert!(code.contains("goto top"), "{code}");
}

#[test]
fn unrolls_two_sequential_goto_loops_on_one_counter() {
    // The first loop leaves the counter at 2; the second must start from that
    // proven value instead of losing the fact when the first region ends.
    let (code, sig) = check_passes(
        r#"local x = 0
           ::first::
           x = x + 1
           if x < 2 then goto first end
           ::second::
           x = x + 1
           print(x)
           if x < 4 then goto second end
           return x"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(!code.contains("::"), "{code}");
    assert!(sig.contains("[\"3\", \"4\"]"), "{sig}");
    assert!(code.contains("return 4"), "{code}");
}

#[test]
fn refuses_a_goto_loop_whose_label_is_targeted_twice() {
    let src = r#"local x = 1
::top::
x = x + 1
if x < 3 then goto top end
do
  if x == 0 then goto top end
end
return x"#;
    let (code, loops) = unroll_only(src);
    assert_eq!(loops, 0, "{code}");
    assert!(code.contains("goto top"), "{code}");
}

#[test]
fn keeps_a_goto_that_skips_a_statement_before_its_label() {
    let (code, sig) = check_passes(
        r#"local s = ""
           for i = 1, 3 do
             if i == 2 then goto cont end
             s = s .. i
             ::cont::
           end
           return s"#,
    );
    assert!(code.contains("goto cont"), "{code}");
    assert!(sig.contains("13"), "{sig}");
}

#[test]
fn recovers_a_goto_dispatcher() {
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           ::again::
           if state == 1 then
             out = out .. "a"
             state = 2
             goto again
           elseif state == 2 then
             out = out .. "b"
             state = 0
           end
           if state ~= 0 then goto again end
           return out"#,
    );
    assert!(!code.contains("goto"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("ab"), "{sig}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn recovers_a_while_true_dispatcher_with_a_trailing_guard() {
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           while true do
             if state == 1 then
               out = out .. "a"
               state = 2
             elseif state == 2 then
               out = out .. "b"
               state = 0
             end
             if state == 0 then break end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("ab"), "{sig}");
    assert!(code.contains("\"ab\""), "{code}");
}

#[test]
fn unflattens_a_guard_dispatcher_that_reads_the_state_in_a_branch() {
    // The branch and the trailing guard both observe the state; the trace
    // replaces each read with the state the arm is reached with.
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           while true do
             if state == 1 then
               out = out .. tostring(state)
               state = 2
             elseif state == 2 then
               state = 0
             end
             if state == 0 then break end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("\"1\""), "wrong result: {sig}");
}

#[test]
fn unflattens_a_guarded_dispatcher_with_a_forked_update() {
    // The equality reader cannot place a fork, and the range-tree reader used
    // to refuse a trailing guard. The guard has to be cut there too, and its
    // exit test applied to the state each fork side stores.
    let (code, sig) = check_passes(
        r#"local state = 1
           local x = 0
           while true do
             if state == 1 then
               x = x + 1
               if x > 2 then state = 2 else state = 3 end
             elseif state == 2 then
               x = x + 10
               state = 0
             elseif state == 3 then
               x = x + 100
               state = 0
             end
             if state == 0 then break end
           end
           return x"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[101]|[]", "wrong result: {sig}");
}

#[test]
fn unflattens_a_range_switch_under_a_trailing_guard() {
    // A compiled switch splits the state into ranges; the guard trails the
    // whole tree, so only the statement before it is the dispatch.
    let (code, sig) = check_passes(
        r#"local state = 1
           local x = 0
           while true do
             if state <= 2 then
               if state == 1 then
                 x = x + 1
                 state = 2
               else
                 x = x + 10
                 state = 3
               end
             else
               if state == 3 then
                 x = x + 100
                 state = 4
               else
                 x = x + 1000
                 state = 0
               end
             end
             if state == 0 then break end
           end
           return x"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[1111]|[]", "wrong result: {sig}");
}

#[test]
fn writes_each_split_state_from_a_guarded_fork() {
    // One side leaves through the guard, the other through its own break. Both
    // end at a different state, and the state is read after the loop, so each
    // side has to write its own value.
    let (code, sig) = check_passes(
        r#"local state = 1
           local x = 0
           while true do
             if state == 1 then
               x = x + 1
               if x > 2 then state = 2 else state = 3 end
             elseif state == 2 then
               x = x + 10
               state = 0
             elseif state == 3 then
               x = x + 100
               break
             end
             if state == 0 then break end
           end
           return x, state"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[101, 3]|[]", "wrong result: {sig}");
}

#[test]
fn unflattens_a_guarded_fork_whose_side_cycles() {
    // A fork side that reaches the fork's entry state through an intermediate
    // linear arm is a back edge: the visit becomes a loop body and the other
    // side leaves. The dispatcher pass rewrites one lap as a `while` and the
    // recovered code no longer observes the state variable.
    let src = r#"local state = 1
           local x = 0
           while true do
             if state == 1 then
               x = x + 1
               if x > 2 then state = 2 else state = 3 end
             elseif state == 2 then
               x = x + 10
               state = 1
             elseif state == 3 then
               x = x + 100
               state = 0
             end
             if state == 0 then break end
           end
           return x"#;
    let (code, dispatchers) = unflatten_only(src);
    assert_eq!(dispatchers, 1, "the cycle was not recovered:\n{code}");
    assert!(
        !code.contains("state =="),
        "the dispatcher survived:\n{code}"
    );
    assert!(
        code.contains("while x > 2"),
        "the recovered lap is missing:\n{code}"
    );
    assert_eq!(
        signature(&run(&code)),
        signature(&run(src)),
        "the recovered loop changed behaviour:\n{code}"
    );
}

#[test]
fn unrolls_a_goto_loop_with_a_mid_body_back_edge() {
    let (code, sig) = check_passes(
        r#"local i = 0
           local out = ""
           ::again::
           i = i + 1
           if i < 3 then goto again end
           out = out .. tostring(i)
           return out"#,
    );
    assert!(sig.contains("3"), "{sig}");
    // The loop runs until the counter reaches 3 and then falls through to the
    // suffix, so the rewrite leaves straight-line code with the literal value.
    assert!(!code.contains("goto"), "{code}");
    assert!(code.contains("\"3\""), "{code}");
}

#[test]
fn recovers_a_nested_redundant_state_guard() {
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               do
                 if state == 1 then
                   out = out .. "a"
                   state = 2
                 end
               end
             elseif state == 2 then
               out = out .. "b"
               state = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("\"ab\""), "{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn resolves_a_nested_false_state_guard_into_its_else_branch() {
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               do
                 if state == 2 then
                   out = out .. "X"
                 else
                   out = out .. "a"
                 end
               end
               state = 2
             elseif state == 2 then
               out = out .. "b"
               state = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(!code.contains("\"X\""), "{code}");
    assert!(sig.contains("ab"), "{sig}");
}

#[test]
fn unflattens_a_nested_guard_branch_that_observes_the_state() {
    // The inner literal comparison disappears once the outer branch is taken
    // and the state read is substituted.
    let (code, sig) = check_passes(
        r#"local state = 1
           local out = ""
           while state ~= 0 do
             if state == 1 then
               if state == 1 then out = out .. "a" end
               out = out .. tostring(state)
               state = 2
             elseif state == 2 then
               out = out .. "b"
               state = 0
             end
           end
           return out"#,
    );
    assert!(!code.contains("while"), "{code}");
    assert!(sig.contains("a1b"), "wrong result: {sig}");
}

#[test]
fn folds_a_gsub_with_a_pure_function_callback() {
    let (code, sig) = check_passes(
        r#"local out = ("KHOOR"):gsub(".", function(c)
             return string.char(string.byte(c) - 3)
           end)
           return out"#,
    );
    assert!(!code.contains("gsub"), "{code}");
    assert!(code.contains("\"HELLO\""), "{code}");
    assert!(sig.contains("HELLO"), "{sig}");
}

#[test]
fn folds_a_gsub_with_a_named_callback_that_captures_a_literal() {
    let (code, sig) = check_passes(
        r#"local shift = 3
           local function dec(c)
             return string.char(string.byte(c) - shift)
           end
           local out = ("KHOOR"):gsub(".", dec)
           return out"#,
    );
    assert!(!code.contains("gsub"), "{code}");
    assert!(code.contains("\"HELLO\""), "{code}");
    assert!(sig.contains("HELLO"), "{sig}");
}

#[test]
fn folds_a_gsub_with_a_callback_that_captures_a_literal_table() {
    let (code, sig) = check_passes(
        r#"local map = { K = "H", H = "E", O = "L" }
           local out = ("KHO"):gsub(".", function(c) return map[c] end)
           return out"#,
    );
    assert!(!code.contains("gsub"), "{code}");
    assert!(code.contains("\"HEL\""), "{code}");
    assert!(sig.contains("HEL"), "{sig}");
}

#[test]
fn refuses_a_gsub_callback_that_captures_runtime_state() {
    let (code, _) = check_passes(
        r#"local shift = #(...)
           local function dec(c)
             return string.char(string.byte(c) - shift)
           end
           local out = ("KHOOR"):gsub(".", dec)
           return out"#,
    );
    assert!(code.contains("gsub"), "an impure callback was evaluated:\n{code}");
}

#[test]
fn refuses_a_gsub_callback_that_writes_a_global() {
    let code = check_passes(
        r#"local function dec(c)
             WRITTEN = 1
             return c
           end
           local out = ("KHOOR"):gsub(".", dec)
           return out"#,
    ).0;
    assert!(code.contains("gsub"), "a callback with a global write was evaluated:\n{code}");
}

#[test]
fn folds_a_gsub_with_a_literal_table_map() {
    let (code, sig) = check_passes(
        r#"local map = { a = "x", b = "y", c = "z" }
           local out, n = ("abc"):gsub(".", map)
           print(out, n)"#,
    );
    assert!(!code.contains("gsub"), "{code}");
    assert!(code.contains("\"xyz\""), "{code}");
    assert!(sig.contains("xyz"), "{sig}");
    assert!(sig.contains("3"), "{sig}");
}

#[test]
fn expands_a_multi_return_library_call_in_a_trailing_position() {
    let (code, sig) = check_passes(
        r#"local map = { a = "x", b = "y", c = "z" }
           print(("abc"):gsub(".", map))"#,
    );
    assert!(!code.contains("gsub"), "{code}");
    assert!(code.contains("\"xyz\""), "{code}");
    assert!(code.contains("3"), "{code}");
    assert!(sig.contains("xyz"), "{sig}");
}

#[test]
fn folds_table_concat_of_a_constant_table() {
    let (code, _) = check_passes(
        r#"local words = { "alpha", "beta", "gamma" }
           print(table.concat(words, "-"))"#,
    );
    assert!(!code.contains("concat"), "{code}");
    assert!(code.contains("alpha-beta-gamma"), "{code}");
}

#[test]
fn folds_a_library_table_argument_before_and_after_a_literal_write() {
    let (code, sig) = check_passes(
        r#"local map = { a = "x", b = "y", c = "z" }
           print(("abc"):gsub(".", map))
           map.b = "Q"
           print(("abc"):gsub(".", map))"#,
    );
    assert!(!code.contains("gsub"), "flow-sensitive map folds were not applied:\n{code}");
    assert!(code.contains("\"xyz\"") && code.contains("\"xQz\""), "{code}");
    assert!(sig.contains("xQz"), "{sig}");
}

#[test]
fn refuses_a_table_argument_passed_to_an_unknown_callee() {
    let (code, sig) = check_passes(
        r#"local map = { a = "x", b = "y", c = "z" }
           local function mutate(t) t.b = "Q" end
           mutate(map)
           print(("abc"):gsub(".", map))"#,
    );
    assert!(code.contains("gsub"), "{code}");
    assert!(sig.contains("xQz"), "{sig}");
}

#[test]
fn folds_an_inline_vm_loop_before_a_runtime_dependency() {
    let src = r#"local code = "\036\036\036\036\039\039\036\038\038\038\033\036\039\038\032\033\038"
local key = 37
local regs = {}
local pc = 1
while pc <= #code do
  local op = bit32.bxor(string.byte(code, pc), key)
  if op == 1 then
    regs[bit32.bxor(string.byte(code, pc + 1), key)] = ({ "local Players = game:Get", "Service(\"Players\") ", "return Players" })[bit32.bxor(string.byte(code, pc + 2), key)]
    pc = pc + 3
  elseif op == 3 then
    local r = bit32.bxor(string.byte(code, pc + 1), key)
    local a = bit32.bxor(string.byte(code, pc + 2), key)
    local b = bit32.bxor(string.byte(code, pc + 3), key)
    regs[r] = regs[a] .. regs[b]
    pc = pc + 4
  else
    error("bad opcode")
  end
end
local source = regs[5]
local f = load(source)
return f()"#;
    let (code, _sig) = check(src);
    assert!(code.contains("local Players"), "{code}");
    assert!(!code.contains("while"), "{code}");
}

fn check_prefix(src: &str) -> (String, String) {
    let config = TransformConfig {
        whole_program: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let transformed = run_module(&module, src);
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    assert!(report.evaluated_regions > 0, "the prefix was not evaluated: {:?}", report);
    (code, signature(&original))
}

#[test]
fn folds_a_closed_region_before_an_unknown_global() {
    let (code, sig) = check_prefix(
        r#"local a = 1
local b = a + 41
local z = game
return b, z"#,
    );
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("41"), "the closed prefix survived:\n{code}");
    assert!(code.contains("game"), "the runtime dependency was removed:\n{code}");
}

#[test]
fn folds_a_region_that_attaches_a_literal_metatable() {
    let (code, sig) = check_prefix(
        r#"local t = { x = 1 }
setmetatable(t, { __index = { y = 2 }, __name = "Point" })
local z = game
return t.x, t.y"#,
    );
    assert!(
        code.contains("setmetatable("),
        "the metatable was not replayed:\n{code}"
    );
    assert!(sig.contains("2"), "the prototype read was lost: {sig}");
}

#[test]
fn folds_a_region_that_reads_a_fresh_metatable() {
    // The probe installs a literal metatable on a table it built itself, then
    // reads it back. No shared table is exposed: the metatable is unreachable
    // outside the region, so getmetatable is a deterministic read here.
    let (code, sig) = check_prefix(
        r#"local t = setmetatable({ x = 1 }, { __index = { y = 2 } })
print(getmetatable(t).__index.y)
local z = game
return z"#,
    );
    assert!(sig.contains("2"), "the prototype read was lost: {sig}");
    assert!(
        !code.contains("getmetatable"),
        "the metatable read survived:\n{code}"
    );
}

#[test]
fn reads_the_metatable_of_a_setmetatable_call_result() {
    // `local t = setmetatable(...)` returns the target table, so the call
    // result is still a fresh table this module owns.
    let (code, sig) = check_prefix(
        r#"local base = {}
local t = setmetatable(base, { __index = { y = 2 } })
print(t.y, getmetatable(t).__index.y)
local z = game
return z"#,
    );
    assert!(sig.contains("2"), "the prototype read was lost: {sig}");
    assert!(
        !code.contains("getmetatable"),
        "the metatable read survived:\n{code}"
    );
}

#[test]
fn refuses_a_region_whose_metatable_escapes_through_two_bindings() {
    // `t` and `m` name the same metatable object. Rebuilding both would
    // create two distinct tables, which the suffix can observe with ==.
    let mut module = lower(
        r#"local t = setmetatable({}, { __index = { y = 2 } })
local m = getmetatable(t)
local z = game
return t, m, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(
        report.evaluated_regions, 0,
        "a shared metatable was replayed twice: {report:?}"
    );
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("getmetatable"), "{out}");
}

#[test]
fn refuses_a_region_that_reads_a_library_metatable() {
    // A library table is shared with the whole program and its metatable may
    // be protected or mutated elsewhere, so the read is not local.
    let mut module = lower(
        r#"local s = string
print(getmetatable(s) == nil)
local z = game
return z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(
        report.evaluated_regions, 0,
        "a library metatable was read: {report:?}"
    );
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("getmetatable"), "{out}");
}

#[test]
fn folds_a_region_whose_metatable_is_a_fresh_local() {
    let (code, sig) = check_prefix(
        r#"local proto = { y = 2 }
local meta = { __index = proto }
local t = { x = 1 }
setmetatable(t, meta)
local z = game
return t.y"#,
    );
    // The region probe replays the table with its metatable, and the
    // flow-sensitive table pass then resolves `t.y` through the literal
    // `__index` prototype, so the whole appendix folds to the value.
    assert!(code.contains("return 2"), "the prototype read was not folded:\n{code}");
    assert!(!code.contains("setmetatable"), "the replayed table survived:\n{code}");
    assert!(!code.contains("local proto"), "the fresh proto survived:\n{code}");
    assert!(sig.contains("2"), "the prototype read was lost: {sig}");
}

#[test]
fn refuses_a_region_whose_metatable_is_shared() {
    let src = r#"local meta = { __index = { y = 2 } }
local a = {}
local b = {}
setmetatable(a, meta)
setmetatable(b, meta)
local z = game
return a.y, b.y"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            ..TransformConfig::default()
        },
    );
    // Rebuilding both calls would split one observable metatable into two.
    assert_eq!(
        report.evaluated_regions, 0,
        "a shared metatable was duplicated: {report:?}"
    );
}

#[test]
fn refuses_a_region_that_attaches_a_function_metatable() {
    let src = r#"local t = {}
setmetatable(t, { __index = function() return 2 end })
local z = game
return t.y"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            ..TransformConfig::default()
        },
    );
    // The closure could run implicitly on any read, which the region proof
    // never saw.
    assert_eq!(
        report.evaluated_regions, 0,
        "a function metatable was folded: {report:?}"
    );
}

#[test]
fn replays_a_closed_region_print() {
    let (code, _sig) = check_prefix(
        r#"local x = ("abc"):upper()
print(x)
local z = game
return x"#,
    );
    assert!(code.contains("print(\"ABC\")"), "the printed line was not replayed:\n{code}");
    assert!(!code.contains("upper"), "the computed prefix survived:\n{code}");
}

fn run_host_io(src: &str) -> ExecResult {
    let mut cfg = RuntimeConfig::default();
    cfg.simulate_host_io = true;
    baka_runtime::execute(src, &cfg).expect("parse")
}

fn run_module_host_io(module: &Module, src: &str) -> ExecResult {
    let mut cfg = RuntimeConfig::default();
    cfg.simulate_host_io = true;
    execute_module(module, src, &cfg)
}

#[test]
fn folds_a_closed_region_after_a_host_read() {
    let src = r#"local host = io.read()
local out = {}
for w in string.gmatch("one two", "%a+") do
  out[#out + 1] = w:upper()
end
print(table.concat(out, ","))"#;
    let original = run_host_io(src);
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig { whole_program: false, ..TransformConfig::default() },
    );
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    let transformed = run_module_host_io(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    assert!(report.evaluated_regions > 0, "the region was not evaluated: {report:?}");
    assert!(code.contains("io.read()"), "the host probe was removed:\n{code}");
    assert!(code.contains("print(\"ONE,TWO\")"), "the payload was not replayed:\n{code}");
    assert!(!code.contains("gmatch"), "the decoding loop survived:\n{code}");
}

#[test]
fn replays_a_live_standard_global_read() {
    // `type`, `next` and `select` are live out of the region, but a function
    // value cannot be serialised as a literal. Each binding's only definition is
    // the global read itself, and nothing the region can contain assigns a
    // global, so the replay reads the same globals the probe saw. `next` is a
    // read-only alias here: calling it is still refused.
    let (code, _sig) = check_prefix(
        r#"local t = type
local n = next
local p = select
local q = 0
local s = 0
while q ~= 6 do
  if q == 2 then s = s + 1 end
  q = q + 2
end
local host = game
return t(q) .. t(n) .. t(p), q, s, host"#,
    );
    assert!(!code.contains("while"), "the closed loop survived:\n{code}");
    assert!(code.contains("type"), "the standard function was lost:\n{code}");
    assert!(code.contains("next"), "the standard function was lost:\n{code}");
    assert!(code.contains("select"), "the standard function was lost:\n{code}");
}

#[test]
fn refuses_a_call_through_a_read_standard_iterator() {
    // Reading `next` is inert and may stay in the neutral prefix; calling the
    // alias is still refused because a returned key or value would encode an
    // unspecified table order.
    let src = r#"local n = next
local t = { 1, 2 }
local z = n(t)
print(z)
return z"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig { whole_program: false, ..TransformConfig::default() },
    );
    assert_eq!(report.evaluated_regions, 0, "an iterator call was folded: {report:?}");
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(code.contains("n(t)"), "the call was removed:\n{code}");
}

#[test]
fn folds_a_region_after_a_live_closure() {
    // The closure is live out of the first region, so the literal replay cannot
    // rebuild it. It stays in the neutral prefix and the computation after it is
    // still evaluated.
    let (code, _sig) = check_prefix(
        r#"local f = function() return 1 end
local x = 2 + 2
local z = game
return f(), x"#,
    );
    assert!(
        !code.contains("2 + 2"),
        "the region after the live closure was not folded:\n{code}"
    );
    assert!(code.contains("return"), "{code}");
}

#[test]
fn refuses_a_region_that_reads_the_host_value() {
    let src = r#"local host = io.read()
print(host or "nil")"#;
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig { whole_program: false, ..TransformConfig::default() },
    );
    assert_eq!(report.evaluated_regions, 0, "a host-dependent region was folded: {report:?}");
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(code.contains("io.read"), "the host probe was removed:\n{code}");
    assert!(code.contains("host"), "the host value was folded:\n{code}");
}

#[test]
fn reconstructs_region_locals_used_by_a_final_return() {
    let src = r#"local host = io.read()
local a = ("ab"):upper()
print(a)
return a"#;
    let original = run_host_io(src);
    let mut module = lower(src);
    let report = transform(
        &mut module,
        &TransformConfig { whole_program: false, ..TransformConfig::default() },
    );
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    let transformed = run_module_host_io(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    assert!(report.evaluated_regions > 0, "the region was not evaluated: {report:?}");
    assert!(code.contains("print(\"AB\")"), "the output was not replayed:\n{code}");
}

#[test]
fn keeps_a_prefix_local_that_the_suffix_only_writes() {
    let src = r#"local x = 1 + 1
local z = game
x = 5
return z"#;
    let mut module = lower(src);
    let config = TransformConfig {
        whole_program: false,
        // Keep the write visible: DCE may legally remove an unread store.
        dead_code: false,
        ..TransformConfig::default()
    };
    let report = transform(&mut module, &config);
    assert!(report.evaluated_regions > 0, "the prefix was not evaluated: {report:?}");
    let cfg = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &cfg).code;
    assert!(
        code.contains("local x"),
        "the prefix local was dropped and the suffix write became global:\n{code}"
    );
    let transformed = run_module(&module, src);
    assert_eq!(signature(&run(src)), signature(&transformed), "{code}");
}

#[test]
fn refuses_pcall_of_a_loaded_chunk() {
    let mut module = lower(
        r#"pcall(load("x = 1"))
local z = game
return x"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(
        report.evaluated_regions, 0,
        "a chunk loaded inside pcall was treated as inert: {report:?}"
    );
}

#[test]
fn refuses_gsub_with_a_loaded_callback() {
    let mut module = lower(
        r#"string.gsub("a", "a", load("x = 1"))
local z = game
return x"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(
        report.evaluated_regions, 0,
        "a chunk loaded inside gsub was treated as a pure callback: {report:?}"
    );
}

#[test]
fn a_method_call_on_a_library_table_breaks_pristine() {
    // `t:insert(x)` passes the library table as its receiver, mutating it the
    // same way `table.insert(table, x)` does. Library folding elsewhere must
    // not assume the table is still stock.
    let module = lower(
        r#"local t = table
t:insert("a")
return 1"#,
    );
    let libs = baka_transform::library::LibraryKnowledge::analyze(&module);
    assert!(!libs.pristine, "a mutated library table was still pristine");
}

#[test]
fn a_method_call_on_a_value_keeps_a_clean_library_pristine() {
    let module = lower(
        r#"local s = "ab"
return s:rep(2)"#,
    );
    let libs = baka_transform::library::LibraryKnowledge::analyze(&module);
    assert!(libs.pristine, "a string method call was mistaken for a library mutation");
}

#[test]
fn refuses_a_prefix_with_a_live_closure() {
    let mut module = lower(
        r#"local a = 1 + 1
local f = function() return a end
local z = game
return f(), z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "a live closure was replaced: {report:?}");
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("game"), "{out}");
}

#[test]
fn refuses_two_live_aliases_of_one_table() {
    let mut module = lower(
        r#"local a = { 1 }
a[2] = 2
local b = a
local z = game
return a == b, a[1] + b[2]"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "aliased live tables were split: {report:?}");
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    // The direct store merges into the declaration, but the alias keeps the
    // table live, so no region or read may be evaluated across it.
    assert!(!out.contains("a[2] = 2"), "the direct store did not merge: {out}");
    assert!(out.contains("[2] = 2"), "the merged field is missing: {out}");
    assert!(out.contains("a == b"), "the alias comparison was folded: {out}");
}

#[test]
fn folds_a_prefix_table_the_tail_mutates() {
    let (code, sig) = check_prefix(
        r#"local t = {}
for i = 1, 3 do
  t[i] = i * 2
end
local z = game
t[4] = 8
return t[1] + t[4]"#,
    );
    assert!(sig.contains("10"), "{sig}");
    assert!(!code.contains("for "), "the table-building loop survived:\n{code}");
}

#[test]
fn refuses_a_prefix_that_reads_the_clock() {
    let mut module = lower(
        r#"local t = os.time()
local z = game
return t, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "a nondeterministic prefix was evaluated: {report:?}");
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("os.time"), "{out}");
}

#[test]
fn folds_a_prefix_with_a_library_alias() {
    let (code, sig) = check_prefix(
        r#"local S = string
local out = S.char(72) .. S.char(105)
local z = game
return S.byte(out)"#,
    );
    assert!(sig.contains("72"), "{sig}");
    assert!(!code.contains("S.char"), "the computed prefix survived:\n{code}");
}

#[test]
fn refuses_a_prefix_that_captures_an_allocation_address() {
    let mut module = lower(
        r#"local s = string.format("%s", {})
local z = game
return s, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "an address string was folded: {report:?}");
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("string.format"), "{out}");
}

#[test]
fn folds_randomized_prefix_tables_before_a_runtime_dependency() {
    for seed in 0u32..8 {
        let n = 20 + (seed as usize % 5) * 7;
        let k = (seed * 13 + 7) % 90;
        let src = format!(
            "local regs = {{}}\nlocal k = {k}\nfor i = 1, {n} do\n  regs[i] = string.char((i * 7 + k) % 90 + 33)\nend\nlocal z = game\nreturn table.concat(regs)\n"
        );
        let expected: Vec<u8> = (1..=n)
            .map(|i| (((i * 7 + k as usize) % 90) + 33) as u8)
            .collect();
        let mut module = lower(&src);
        let config = TransformConfig {
            whole_program: false,
            ..TransformConfig::default()
        };
        let report = transform(&mut module, &config);
        assert_eq!(report.evaluated_regions, 1, "seed {seed}: {report:?}");
        let out = run_module(&module, &src);
        match out.returns.first() {
            Some(baka_runtime::Value::Str(s)) => {
                assert_eq!(&s[..], expected.as_slice(), "seed {seed}")
            }
            other => panic!("seed {seed}: expected a string, got {other:?}"),
        }
        let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
        assert!(!code.contains("for "), "seed {seed} kept the loop:\n{code}");
        assert!(!code.contains("string.char"), "seed {seed} kept the decoder:\n{code}");
    }
}

#[test]
fn folds_a_pairs_sum_in_a_closed_region() {
    let (code, sig) = check_prefix(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
local z = game
return total"#,
    );
    assert!(!code.contains("pairs"), "pairs loop survived:\n{code}");
    assert!(!code.contains("for "), "loop survived:\n{code}");
    assert!(sig.contains("6"), "{sig}");
}

#[test]
fn folds_a_generalized_sum_in_a_closed_region() {
    let (code, sig) = check_prefix(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in t do
  total += v
end
local z = game
return total"#,
    );
    assert!(!code.contains("for "), "generalized loop survived:\n{code}");
    assert!(sig.contains("6"), "{sig}");
}

#[test]
fn folds_a_pairs_expression_in_a_closed_region() {
    let (code, sig) = check_prefix(
        r#"local t = { a = 1, b = 2, c = 3 }
local total = 0
for k, v in pairs(t) do
  total = total + v * 2
end
local z = game
return total"#,
    );
    assert!(!code.contains("pairs"), "pairs loop survived:\n{code}");
    assert!(sig.contains("12"), "{sig}");
}

#[test]
fn folds_a_table_build_in_a_closed_region() {
    let (code, sig) = check_prefix(
        r#"local source = { a = 1, b = 2 }
local out = {}
for k, v in pairs(source) do
  out[k] = v * 2
end
local z = game
return out"#,
    );
    assert!(!code.contains("pairs"), "pairs loop survived:\n{code}");
    assert!(
        code.contains("a = 2") && code.contains("b = 4"),
        "the built table was not replayed:\n{code}"
    );
    assert!(sig.contains("a"), "{sig}");
}

#[test]
fn folds_an_inverse_map_in_a_closed_region() {
    let (code, sig) = check_prefix(
        r#"local source = { x = "a", y = "b" }
local out = {}
for k, v in pairs(source) do
  out[v] = k
end
local z = game
return out.a .. out.b"#,
    );
    assert!(!code.contains("pairs"), "inverse-map loop survived:\n{code}");
    assert!(
        code.contains("\"xy\""),
        "the decoded result was not folded:\n{code}"
    );
    assert!(sig.contains("xy"), "{sig}");
}

#[test]
fn refuses_a_region_inverse_map_over_a_mutated_subject() {
    let src = r#"local source = { x = "a", y = "b" }
source.z = "a"
local out = {}
for k, v in pairs(source) do
  out[v] = k
end
local z = game
return out.a"#;
    let mut module = lower(src);
    transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            ..TransformConfig::default()
        },
    );
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(
        code.contains("pairs"),
        "a mutated inverse-map subject was folded by the region:\n{code}"
    );
}

#[test]
fn refuses_a_region_build_that_exposes_the_table() {
    let src = r#"local source = { a = 1, b = 2 }
local out = {}
for k, v in pairs(source) do
  out[k] = v
end
local z = game
print(#out)
return out"#;
    let mut module = lower(src);
    transform(
        &mut module,
        &TransformConfig {
            whole_program: false,
            ..TransformConfig::default()
        },
    );
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(
        code.contains("pairs"),
        "a table build with an observable length was folded:\n{code}"
    );
}

#[test]
fn refuses_a_prefix_pairs_sum_with_a_float_entry() {
    let src = r#"local t = { a = 1.5, b = 2 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
local z = game
return total"#;
    let mut module = lower(src);
    let config = TransformConfig {
        whole_program: false,
        ..TransformConfig::default()
    };
    transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("pairs"), "float reduction was folded:\n{code}");
}

#[test]
fn refuses_a_prefix_pairs_sum_on_an_escaping_table() {
    let src = r#"local t = { a = 1, b = 2 }
local total = 0
for k, v in pairs(t) do
  total = total + v
end
local z = game
sink(t)
return total"#;
    let mut module = lower(src);
    let config = TransformConfig {
        whole_program: false,
        ..TransformConfig::default()
    };
    transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("pairs"), "escaping table reduction was folded:\n{code}");
}

#[test]
fn folds_a_prefix_gmatch_decoder() {
    let (code, sig) = check_prefix(
        r#"local encoded = "KHOOR"
local out = {}
for c in encoded:gmatch(".") do
  out[#out + 1] = string.char(string.byte(c) - 3)
end
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("HELLO"), "{sig}");
    assert!(!code.contains("gmatch"), "the decoder loop survived:\n{code}");
}

#[test]
fn folds_a_prefix_direct_string_gmatch_loop() {
    let (code, sig) = check_prefix(
        r#"local out = {}
for c in string.gmatch("KHOOR", ".") do
  out[#out + 1] = string.char(string.byte(c) - 3)
end
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("HELLO"), "{sig}");
    assert!(!code.contains("gmatch"), "the decoder loop survived:\n{code}");
}

#[test]
fn folds_lua_51_library_aliases_on_literal_arguments() {
    // The parser reports one Lua dialect for 5.1-5.4, so a 5.1 decoder may call
    // table.getn or math.mod. Both are pure and fold from literal arguments.
    let (code, sig) = check_passes(
        r#"local t = { 4, 5, 6 }
           return table.getn(t), math.mod(7, 4), table.maxn({ 1, 2, 3 })"#,
    );
    assert!(sig.contains("3"), "{sig}");
    assert!(!code.contains("getn"), "the alias call survived:\n{code}");
    assert!(!code.contains("mod"), "the alias call survived:\n{code}");
    assert!(!code.contains("maxn"), "the alias call survived:\n{code}");
}

#[test]
fn unrolls_a_literal_gmatch_loop() {
    let (code, sig) = check_passes(
        r#"local out = {}
           for piece in string.gmatch("a,b,c", "[^,]+") do
             out[#out + 1] = piece
           end
           return table.concat(out, "|")"#,
    );
    assert!(sig.contains("a|b|c"), "{sig}");
    assert!(!code.contains("gmatch"), "the gmatch loop survived:\n{code}");
}

#[test]
fn unrolls_a_capturing_gmatch_loop() {
    let (code, sig) = check_passes(
        r#"local out = {}
           for key, value in string.gmatch("a=1,b=2", "(%w+)=(%w+)") do
             out[#out + 1] = key .. value
           end
           return table.concat(out, ",")"#,
    );
    assert!(sig.contains("a1,b2"), "{sig}");
    assert!(!code.contains("gmatch"), "the gmatch loop survived:\n{code}");
}

#[test]
fn refuses_to_unroll_a_gmatch_loop_that_breaks() {
    let (code, _sig) = check_passes(
        r#"local out = {}
           for piece in string.gmatch("a,b,c", "[^,]+") do
             out[#out + 1] = piece
             break
           end
           return #out"#,
    );
    assert!(
        code.contains("gmatch"),
        "a loop with an escaping break was unrolled:\n{code}"
    );
}

#[test]
fn unrolls_a_literal_gfind_loop_on_lua() {
    // The 5.1 alias reaches the same iterator on the Lua and unknown surfaces.
    let (code, _sig) = check_passes(
        r#"local out = {}
           for piece in string.gfind("a:b", ":") do
             out[#out + 1] = piece
           end
           return table.concat(out)"#,
    );
    assert!(!code.contains("gfind"), "the gfind loop survived:\n{code}");
}

#[test]
fn refuses_to_unroll_gfind_on_a_luau_chunk() {
    // string.gfind is a Lua 5.1 alias. A proven Luau chunk does not have it,
    // so the call must keep raising instead of being replaced by its matches.
    let src = r#"local n: number = 1
        local out = {}
        for piece in string.gfind("a,b", ",") do
          out[#out + 1] = piece
        end
        return n"#;
    let mut module = lower(src);
    assert_eq!(module.language.as_str(), "luau");
    let config = TransformConfig {
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(
        code.contains("gfind"),
        "gfind was unrolled on a Luau chunk:\n{code}"
    );
}

#[test]
fn folds_a_pure_vararg_helper() {
    let (code, _sig) = check_passes(
        r##"local function count(...)
             return select("#", ...)
           end
           return count(1, 2, 3)"##,
    );
    assert!(!code.contains("select"), "the vararg helper survived:\n{code}");
}

#[test]
fn folds_a_vararg_helper_that_builds_a_table() {
    let (code, _sig) = check_passes(
        r#"local function packn(...)
             return table.pack(...).n
           end
           return packn("a", "b", "c")"#,
    );
    assert!(
        !code.contains("table.pack"),
        "the vararg table helper survived:\n{code}"
    );
}

#[test]
fn folds_a_fresh_table_from_table_pack() {
    // `table.pack` allocates a new table and every argument is a primitive, so
    // the constructor recreates the same value on every evaluation.
    let (code, sig) = check_passes(
        r#"local p = table.pack("a", 2, true)
           return p.n, p[1], p[3]"#,
    );
    assert!(
        !code.contains("table.pack"),
        "a fresh table result survived:\n{code}"
    );
    assert_eq!(sig, "Completed|[3, \"a\", true]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_a_literal_string_split() {
    let (code, sig) = check_passes(
        r#"local parts = string.split("a,b,c", ",")
           return parts[1], parts[3], #parts"#,
    );
    assert!(
        !code.contains("string.split"),
        "a fresh split result survived:\n{code}"
    );
    assert_eq!(sig, "Completed|[\"a\", \"c\", 3]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_a_fresh_table_that_contains_a_literal_constructor() {
    // The argument is a constructor written at the call site. The fold removes
    // the call, so no caller can alias the embedded table; its contents are
    // rebuilt as a nested constructor.
    let (code, sig) = check_passes(
        r#"local p = table.pack({ 1, 2 })
           return p[1][2], p.n"#,
    );
    assert!(
        !code.contains("table.pack"),
        "a fresh table with a constructor argument survived:\n{code}"
    );
    assert_eq!(sig, "Completed|[2, 1]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn keeps_the_identity_of_a_named_table_that_a_library_call_retains() {
    // A member that may store its argument inside the result is not a pure
    // read. Replacing the named table with its contents would give the result
    // a copy, so the comparison below would turn false.
    let (code, sig) = check_passes(
        r#"local shared = { 1, 2 }
           local p = table.pack(shared)
           return p[1] == shared, p[1][2]"#,
    );
    assert!(
        code.contains("table.pack"),
        "a retaining call was rewritten over a named table:\n{code}"
    );
    assert_eq!(
        sig, "Completed|[true, 2]|[]",
        "wrong value: {sig}\n{code}"
    );
}

#[test]
fn a_retained_table_argument_blocks_a_stale_read() {
    // `table.pack` stores the argument itself in the result. A write through
    // that second owner must invalidate the model of the original table.
    let src = "local t = { 1 } local p = table.pack(t) p[1][1] = 99 return t[1]";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("99"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[1]"),
        "a retained alias did not escape the table:\n{code}"
    );
}

#[test]
fn a_table_returned_by_select_blocks_a_stale_read() {
    // `select` hands the table back, so the caller gains a second owner.
    let src = "local t = { 1 } local u = select(1, t) u[1] = 99 return t[1]";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("99"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[1]"),
        "a table returned by select was folded through:\n{code}"
    );
}

#[test]
fn a_table_repeated_by_table_create_blocks_a_stale_read() {
    // `table.create` writes the argument into every slot, the same retention
    // as `table.pack`.
    let src = "local t = { 1 } local p = table.create(2, t) p[1][1] = 99 return t[1]";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("99"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[1]"),
        "a table repeated by table.create was folded through:\n{code}"
    );
}

#[test]
fn a_nested_table_exposed_by_unpack_blocks_a_stale_read() {
    // `table.unpack` iterates the array part. A nested table there is handed
    // out by identity and can then be mutated behind the model, while a
    // literal element would only be a copy.
    let src = "local t = { { 1 } } local u = table.unpack(t) u[1] = 9 return t[1][1]";
    let (code, sig) = check_passes(src);
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[1][1]"),
        "a nested table exposed by unpack was folded through:\n{code}"
    );
}

#[test]
fn a_nested_table_returned_by_rawget_blocks_a_stale_read() {
    let src = r#"local t = { a = { 1 } } local u = rawget(t, "a") u[1] = 9 return t.a[1]"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t.a[1]"),
        "a nested table returned by rawget was folded through:\n{code}"
    );
}

#[test]
fn refuses_a_fresh_table_that_stores_the_argument_twice() {
    // `table.create` writes the same table into every slot. Copying it would
    // turn one shared object into two independent constructors.
    let (code, sig) = check_passes(
        r#"local p = table.create(2, {})
           return p[1] == p[2]"#,
    );
    assert!(
        code.contains("table.create"),
        "a twice-stored table argument was copied:\n{code}"
    );
    assert_eq!(sig, "Completed|[true]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn does_not_reuse_a_fresh_constructor_fold_for_a_named_table() {
    // Both calls carry the same contents, so a cache key that ignores the
    // argument's provenance would serve the detached constructor fold for the
    // named table too and break the identity check.
    let (code, sig) = check_passes(
        r#"local p = table.pack({ 7 })
           local shared = { 7 }
           local q = table.pack(shared)
           return p[1][1], q[1] == shared"#,
    );
    assert!(
        code.contains("table.pack"),
        "a named table argument was served from the constructor cache:\n{code}"
    );
    assert_eq!(sig, "Completed|[7, true]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_fresh_table_that_contains_a_table_argument() {
    // The result embeds the argument table by identity. Inlining its contents
    // would turn a shared table into a private copy, so the call stays.
    let (code, sig) = check_passes(
        r#"local shared = { 1, 2 }
           local p = table.pack(shared)
           return p[1][2]"#,
    );
    assert!(
        code.contains("table.pack"),
        "a table argument was embedded by value:\n{code}"
    );
    assert_eq!(sig, "Completed|[2]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_to_fold_a_vararg_helper_with_runtime_arguments() {
    let (code, _sig) = check_passes(
        r##"local function count(...)
             return select("#", ...)
           end
           return count(...)"##,
    );
    assert!(
        code.contains("select"),
        "a vararg helper with runtime arguments was folded:\n{code}"
    );
}

#[test]
fn folds_a_library_multi_return_in_the_last_table_field() {
    let (code, _sig) = check_passes(
        r#"local u = { 1, table.unpack({ 5, 6 }) }
           return u[1], u[2], u[3]"#,
    );
    assert!(
        !code.contains("unpack"),
        "the multi-return field survived:\n{code}"
    );
}

#[test]
fn folds_string_byte_in_the_last_table_field() {
    let (code, _sig) = check_passes(
        r#"local u = { string.byte("abc", 1, 3) }
           return u[1], u[2], u[3], #u"#,
    );
    assert!(
        !code.contains("string.byte"),
        "the byte multi-return field survived:\n{code}"
    );
}

#[test]
fn folds_a_string_method_multi_return_in_the_last_table_field() {
    // A method call in the final field keeps every return, exactly like a
    // direct call. Folding only its first value used to change the
    // constructor from {97, 98, 99} to {97}.
    let (code, _sig) = check_passes(
        r#"local u = { ("abc"):byte(1, 3) }
           return u[1], u[2], u[3], #u"#,
    );
    assert!(
        !code.contains("byte"),
        "the method multi-return field survived:\n{code}"
    );
}


#[test]
fn folds_a_literal_index_prototype() {
    let (code, _sig) = check_passes(
        r#"local t = setmetatable({}, { __index = { x = 41 } })
           return t.x + 1"#,
    );
    assert!(
        code.contains("42"),
        "the prototype read was not folded:\n{code}"
    );
    assert!(
        !code.contains("t.x"),
        "the prototype read survived:\n{code}"
    );
}

#[test]
fn folds_a_prototype_variable_with_its_live_value() {
    let (code, _sig) = check_passes(
        r#"local proto = { x = 1 }
           local t = setmetatable({}, { __index = proto })
           proto.x = 42
           return t.x"#,
    );
    assert!(
        code.contains("42"),
        "the live prototype value was not folded:\n{code}"
    );
    assert!(
        !code.contains("t.x"),
        "the prototype read survived:\n{code}"
    );
}

#[test]
fn a_metatable_observation_blocks_a_prototype_read() {
    // The proxy's metatable is reachable through `getmetatable`. Writing the
    // prototype through it must stop the prototype read from folding, even
    // though the prototype binding itself is never handed out by name.
    let (code, _sig) = check_passes(
        r#"local proto = { x = 1 }
           local t = setmetatable({}, { __index = proto })
           local m = getmetatable(t)
           m.__index.x = 5
           return proto.x"#,
    );
    assert!(
        code.contains("proto.x"),
        "a prototype reached through its metatable was folded:\n{code}"
    );
}

#[test]
fn an_escaped_proxy_takes_its_prototype_with_it() {
    // A proxy handed to other code can have its metatable read there, so its
    // prototype is no longer a binding this walk can prove.
    let (code, _sig) = check_passes(
        r#"local function touch(proxy)
               getmetatable(proxy).__index.x = 5
           end
           local proto = { x = 1 }
           local t = setmetatable({}, { __index = proto })
           touch(t)
           return proto.x"#,
    );
    assert!(
        code.contains("proto.x"),
        "a prototype shared with an escaped proxy was folded:\n{code}"
    );
}

#[test]
fn a_raw_write_shadows_the_prototype() {
    let (code, _sig) = check_passes(
        r#"local proto = { x = 41 }
           local t = setmetatable({}, { __index = proto })
           t.x = 7
           return t.x"#,
    );
    assert!(code.contains("return 7"), "the raw write was lost:\n{code}");
    assert!(
        !code.contains("return t.x"),
        "the shadowed read survived:\n{code}"
    );
}

#[test]
fn storing_nil_reveals_the_prototype() {
    let (code, _sig) = check_passes(
        r#"local proto = { x = 41 }
           local t = setmetatable({ x = 5 }, { __index = proto })
           t.x = nil
           return t.x"#,
    );
    assert!(
        code.contains("41"),
        "the prototype was not consulted after nil:\n{code}"
    );
}

#[test]
fn a_statement_setmetatable_installs_the_prototype() {
    let (code, _sig) = check_passes(
        r#"local t = {}
           setmetatable(t, { __index = { x = 41 } })
           return t.x + 1"#,
    );
    assert!(
        code.contains("42"),
        "the statement prototype was not folded:\n{code}"
    );
}

#[test]
fn refuses_a_function_index_prototype() {
    let (code, _sig) = check_passes(
        r#"local t = setmetatable({}, { __index = function() return 41 end })
           return t.x"#,
    );
    assert!(
        code.contains("t.x"),
        "a function __index was folded:\n{code}"
    );
}

#[test]
fn refuses_a_metatable_with_other_metamethods() {
    let (code, _sig) = check_passes(
        r#"local t = setmetatable({}, { __index = { x = 41 }, __newindex = function() end })
           return t.x"#,
    );
    assert!(
        code.contains("t.x"),
        "a table with __newindex was folded:\n{code}"
    );
}

#[test]
fn folds_a_literal_table_move() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           table.move(t, 1, 2, 3)
           return t[3], t[4]"#,
    );
    assert!(
        code.contains("return 1, 2"),
        "the moved cells were not folded:\n{code}"
    );
}

#[test]
fn a_table_move_overlap_reads_the_snapshot() {
    // Lua copies the source range as if into a temporary, so the second and
    // later destination cells must not observe the earlier writes.
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3, 4 }
           table.move(t, 1, 3, 2)
           return t[2], t[3], t[4]"#,
    );
    assert!(
        code.contains("return 1, 2, 3"),
        "the overlapping move was not folded from the snapshot:\n{code}"
    );
}

#[test]
fn a_prototype_source_blocks_the_move() {
    // `table.move` reads its source through `__index`: the raw table lacks
    // cell 3, but the prototype supplies it. Copying a nil would fold a wrong
    // value for `t[2]`.
    let (code, sig) = check_passes(
        r#"local p = {}
           p[3] = 9
           local t = setmetatable({ 1 }, { __index = p })
           table.move(t, 3, 3, 2)
           return t[2]"#,
    );
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[2]"),
        "a move reading a prototype cell was folded:\n{code}"
    );
}

#[test]
fn a_move_of_a_nested_table_blocks_the_destination_read() {
    // The moved nested table is one object at both cells. The tree model cannot
    // share a state, so a write through the destination must not be folded over
    // while the source keeps the old value.
    let (code, sig) = check_passes(
        "local t = { { 1 } } table.move(t, 1, 1, 2) t[2][1] = 9 return t[1][1]",
    );
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t[1][1]"),
        "a move of a nested table kept a stale source cell:\n{code}"
    );
}

#[test]
fn refuses_a_table_move_with_a_fifth_destination_argument() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           local u = {}
           table.move(t, 1, 2, 1, u)
           return u[1]"#,
    );
    assert!(
        code.contains("u[1]"),
        "a five-argument table.move was folded:\n{code}"
    );
}

#[test]
fn refuses_a_table_move_with_a_computed_bound() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           local i
           if host then i = 1 else i = 2 end
           table.move(t, i, 2, 3)
           return t[3]"#,
    );
    assert!(
        code.contains("t[3]"),
        "a table.move with a computed bound was folded:\n{code}"
    );
}

#[test]
fn folds_table_insert_into_a_tracked_array() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2 }
           table.insert(t, 3)
           return t[1] + t[2] + t[3]"#,
    );
    assert!(
        code.contains("return 6"),
        "the inserted cell was not folded:
{code}"
    );
}

#[test]
fn inserts_at_a_position_and_shifts_cells() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           table.insert(t, 2, 9)
           return t[1], t[2], t[3], t[4]"#,
    );
    assert!(
        code.contains("return 1, 9, 2, 3"),
        "the shifted cells were not folded:
{code}"
    );
}

#[test]
fn removes_a_cell_and_shifts_the_tail_down() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           table.remove(t, 1)
           return t[1] + t[2]"#,
    );
    assert!(
        code.contains("return 5"),
        "the shifted tail was not folded:
{code}"
    );
}

#[test]
fn removes_the_last_cell_by_default() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           table.remove(t)
           return t[1] + t[2], #t"#,
    );
    assert!(
        code.contains("return 3, 2"),
        "the removed cell was not folded:
{code}"
    );
}

#[test]
fn a_luau_default_remove_keeps_key_zero() {
    // Luau returns before the store when the array is empty, so key 0 stays.
    let (code, _sig) = check_passes(
        r#"local z: any = { [0] = 7 }
           table.remove(z)
           return z[0]"#,
    );
    assert!(
        code.contains("return 7"),
        "the dialect no-op was applied as a Lua removal:
{code}"
    );
}

#[test]
fn removes_with_ignored_extra_arguments() {
    // The reference functions ignore every argument after the position.
    let (code, _sig) = check_passes(
        r#"local t = { "a", "b" }
           table.remove(t, 1, 2)
           return t[1], #t"#,
    );
    assert!(
        code.contains("return \"b\", 1"),
        "the removal with an extra argument was not applied:
{code}"
    );
}

#[test]
fn removes_key_zero_by_default_when_the_array_is_empty() {
    // Lua's default position is the array size, so \`table.remove(t)\` on an
    // empty array reads and clears key 0. Luau returns before the store.
    let (code, _sig) = check_passes(
        r#"local z = { [0] = 7, x = 1 }
           table.remove(z)
           return z[0], z.x"#,
    );
    assert!(
        !code.contains("z[0]"),
        "the cleared key zero was still folded:
{code}"
    );
}

#[test]
fn inserts_an_unknown_value_without_losing_the_shift() {
    let (code, _sig) = check_passes(
        r#"local t = { 10, 20 }
           table.insert(t, 1, io.write)
           return t[2], t[3]"#,
    );
    assert!(
        code.contains("return 10, 20"),
        "the shift around an unknown value was not folded:
{code}"
    );
}

#[test]
fn refuses_a_table_insert_at_a_hole() {
    let (code, _sig) = check_passes(
        r#"local t = { [1] = 1, [3] = 3 }
           table.insert(t, 2, 9)
           return t[3]"#,
    );
    assert!(
        code.contains("t[3]"),
        "a table with a hole was treated as a dense array:
{code}"
    );
}

#[test]
fn refuses_a_table_insert_with_a_computed_position() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           local i
           if host then i = 1 else i = 2 end
           table.insert(t, i, 9)
           return t[2]"#,
    );
    assert!(
        code.contains("t[2]"),
        "a computed insertion position was applied:
{code}"
    );
}

#[test]
fn rawset_ignores_extra_arguments() {
    let (code, _sig) = check_passes(
        r#"local t = { a = { x = 1 } }
           rawset(t.a, "x", 2, true)
           return t.a.x"#,
    );
    assert!(
        code.contains("return 2"),
        "the store with an extra argument was not applied:
{code}"
    );
}

#[test]
fn refuses_a_table_remove_whose_value_is_used() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           local v = table.remove(t, 1)
           return v"#,
    );
    assert!(
        code.contains("table.remove"),
        "a table mutation with a live result was folded:
{code}"
    );
}

#[test]
fn setmetatable_ignores_extra_arguments() {
    let (code, _sig) = check_passes(
        r#"local t = { a = { x = 1 } }
           setmetatable(t.a, { __index = { y = 42 } }, true)
           return t.a.y"#,
    );
    assert!(
        code.contains("return 42"),
        "the installed prototype with an extra argument was not applied:
{code}"
    );
}

#[test]
fn sorts_with_an_explicit_nil_comparator() {
    let (code, _sig) = check_passes(
        r#"local t = { 2, 1 }
           table.sort(t, nil)
           return t[1], t[2]"#,
    );
    assert!(
        code.contains("return 1, 2"),
        "the explicit nil comparator was not treated as the default:
{code}"
    );
}

#[test]
fn folds_table_sort_with_the_default_comparator() {
    let (code, _sig) = check_passes(
        r#"local t = { 3, 1, 2 }
           table.sort(t)
           return t[1] * 100 + t[2] * 10 + t[3]"#,
    );
    assert!(
        code.contains("return 123"),
        "the sorted cells were not folded:
{code}"
    );
}

#[test]
fn sorts_strings_bytewise() {
    let (code, _sig) = check_passes(
        r#"local t = { "b", "a", "c" }
           table.sort(t)
           return t[1] .. t[2] .. t[3]"#,
    );
    assert!(
        code.contains("\"abc\""),
        "the sorted strings were not folded:
{code}"
    );
}

#[test]
fn refuses_a_table_sort_with_a_custom_comparator() {
    let (code, _sig) = check_passes(
        r#"local t = { 3, 1, 2 }
           table.sort(t, function(a, b) return a > b end)
           return t[1] * 100 + t[2] * 10 + t[3]"#,
    );
    assert!(
        code.contains("table.sort"),
        "a custom comparator was replaced by the default order:
{code}"
    );
}

#[test]
fn folds_rawget_and_rawlen_on_tracked_arrays() {
    let (code, _sig) = check_passes(
        r#"local t = { 10, 20, 30 }
           return rawget(t, 2) + rawlen(t)"#,
    );
    assert!(
        code.contains("return 23"),
        "rawget and rawlen were not folded:
{code}"
    );
}

#[test]
fn rawget_ignores_the_index_prototype() {
    let (code, _sig) = check_passes(
        r#"local proto = { x = 9 }
           local t = setmetatable({}, { __index = proto })
           return rawget(t, "x")"#,
    );
    assert!(
        code.contains("return nil") && !code.contains("rawget"),
        "rawget consulted __index instead of the raw table:
{code}"
    );
}

#[test]
fn folds_rawset_stores_and_alias_globals() {
    let (code, _sig) = check_passes(
        r#"local set, get = rawset, rawget
           local t = {}
           set(t, 1, 41)
           set(t, 2, 42)
           return get(t, 1) + get(t, 2) + rawlen(t)"#,
    );
    assert!(
        code.contains("return 85"),
        "rawset stores were not folded:
{code}"
    );
}

#[test]
fn rawset_with_nil_removes_the_key() {
    let (code, _sig) = check_passes(
        r#"local t = { 7 }
           rawset(t, 1, nil)
           return rawlen(t)"#,
    );
    assert!(
        code.contains("return 0"),
        "a nil rawset did not remove the key:
{code}"
    );
}

#[test]
fn refuses_rawget_of_a_computed_key() {
    let (code, _sig) = check_passes(
        r#"local t = { 10, 20 }
           local i
           if host then i = 1 else i = 2 end
           return rawget(t, i)"#,
    );
    assert!(code.contains("rawget"), "a computed rawget key was folded:
{code}");
}

#[test]
fn refuses_rawset_with_a_computed_key() {
    let (code, _sig) = check_passes(
        r#"local t = { 10, 20 }
           local i
           if host then i = 1 else i = 2 end
           rawset(t, i, 30)
           return t[2]"#,
    );
    assert!(
        code.contains("t[2]"),
        "a computed rawset key kept the old cells:
{code}"
    );
}

#[test]
fn refuses_rawget_of_an_unknown_rawset_value() {
    let (code, _sig) = check_passes(
        r#"local t = {}
           rawset(t, 1, io.write)
           return rawget(t, 1)"#,
    );
    assert!(
        code.contains("rawget"),
        "an unknown rawset value was folded:
{code}"
    );
}

#[test]
fn refuses_rawlen_of_an_unknown_array_cell() {
    let (code, _sig) = check_passes(
        r#"local t = { 10, io.write, 30 }
           return rawlen(t)"#,
    );
    assert!(
        code.contains("rawlen"),
        "a length with an unknown cell was folded:
{code}"
    );
}

#[test]
fn folds_a_nested_constructor_read() {
    let (code, sig) = check_passes(
        r#"local t = { a = { b = 41 } }
           return t.a.b + 1"#,
    );
    assert!(sig.contains("42"), "{sig}: {code}");
    assert!(
        code.contains("return 42"),
        "the nested read was not folded:\n{code}"
    );
}

#[test]
fn folds_a_nested_array_write() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 1, 2 } }
           t.a[2] = 9
           return t.a[1] + t.a[2]"#,
    );
    assert!(sig.contains("10"), "{sig}: {code}");
    assert!(
        code.contains("return 10"),
        "the nested write was not applied:\n{code}"
    );
}

#[test]
fn builds_a_nested_table_store_cell_by_cell() {
    let (code, sig) = check_passes(
        r#"local t = {}
           t.a = {}
           t.a.b = 5
           return t.a.b"#,
    );
    assert!(sig.contains("5"), "{sig}: {code}");
    assert!(
        code.contains("return 5"),
        "the deep store was lost:\n{code}"
    );
}

#[test]
fn folds_a_nested_constructor_of_constructors() {
    let (code, sig) = check_passes(
        r#"local t = { { 1, 2 }, { 3, 4 } }
           return t[1][1] + t[2][2]"#,
    );
    assert!(sig.contains("5"), "{sig}: {code}");
    assert!(
        code.contains("return 5"),
        "the nested positional read survived:\n{code}"
    );
}

#[test]
fn folds_the_length_of_a_nested_table() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 5 } }
           return #t.a"#,
    );
    assert!(sig.contains("1"), "{sig}: {code}");
    assert!(
        code.contains("return 1"),
        "the nested length survived:\n{code}"
    );
}

#[test]
fn folds_table_concat_of_a_nested_constant_array() {
    let (code, sig) = check_passes(
        r#"local t = { a = { "x", "y" } }
           return table.concat(t.a)"#,
    );
    assert!(sig.contains("xy"), "{sig}: {code}");
    assert!(
        code.contains("return \"xy\""),
        "the nested concat survived:\n{code}"
    );
}

#[test]
fn folds_table_insert_into_a_nested_array() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 1 } }
           table.insert(t.a, 2)
           return t.a[1] + t.a[2]"#,
    );
    assert!(sig.contains("3"), "{sig}: {code}");
    assert!(
        code.contains("return 3"),
        "the nested insert was not applied:\n{code}"
    );
}

#[test]
fn a_handed_out_nested_table_only_taints_its_own_cell() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 1 }, b = { 2 } }
           local u = t.a
           return u[1], t.b[1]"#,
    );
    assert!(sig.contains("1") && sig.contains("2"), "{sig}: {code}");
    assert!(code.contains("u[1]"), "the escaped cell was folded:\n{code}");
    assert!(!code.contains("t.b"), "the sibling cell was not folded:\n{code}");
}

#[test]
fn a_nested_table_read_stays_an_alias() {
    // Replacing the read with a constructor would hand `u` a fresh table: the
    // mutation below would no longer be visible through `t.a`.
    let (code, sig) = check_passes(
        r#"local t = { a = { 1 } }
           local u = t.a
           u[2] = 2
           return #t.a"#,
    );
    assert!(sig.contains("2"), "{sig}: {code}");
    assert!(
        code.contains("local u = t.a"),
        "the nested table read was copied:\n{code}"
    );
}

#[test]
fn an_alias_mutation_is_not_hidden_by_a_stale_nested_cell() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 1 } }
           local u = t.a
           u[1] = 9
           return t.a[1]"#,
    );
    assert!(sig.contains("9"), "{sig}: {code}");
    assert!(code.contains("t.a[1]"), "the stale nested cell was folded:\n{code}");
}

#[test]
fn refuses_a_nested_read_through_a_prototype() {
    let (code, sig) = check_passes(
        r#"local proto = { a = { 1 } }
           local t = setmetatable({}, { __index = proto })
           return t.a[1]"#,
    );
    assert!(sig.contains("1"), "{sig}: {code}");
    assert!(code.contains("t.a[1]"), "a prototype table was read:\n{code}");
}

#[test]
fn a_prototype_table_aliased_through_a_proxy_poisons_the_owner() {
    let (code, sig) = check_passes(
        r#"local proto = { a = { 1 } }
           local t = setmetatable({}, { __index = proto })
           local u = t.a
           u[1] = 9
           return proto.a[1]"#,
    );
    assert!(sig.contains("9"), "{sig}: {code}");
    assert!(code.contains("proto.a[1]"), "the prototype owner kept a stale cell:\n{code}");
}

#[test]
fn a_loop_prototype_alias_invalidates_the_owner() {
    let (code, sig) = check_passes(
        r#"local proto = { a = { 1 } }
           local t = setmetatable({}, { __index = proto })
           for i = 1, 2 do
             local u = t.a
             u[1] = i
           end
           return proto.a[1]"#,
    );
    assert!(sig.contains("2"), "{sig}: {code}");
    assert!(code.contains("proto.a[1]"), "the loop alias kept a stale cell:\n{code}");
}

#[test]
fn a_loop_nested_write_is_not_folded_after_the_loop() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 0 } }
           for i = 1, 3 do
             t.a[1] = i
           end
           return t.a[1]"#,
    );
    assert!(sig.contains("3"), "{sig}: {code}");
    assert!(code.contains("t.a[1]"), "the loop-written cell was folded:\n{code}");
}

#[test]
fn refuses_a_nested_read_with_a_computed_key() {
    let (code, sig) = check_passes(
        r#"local t = { a = { 10, 20 } }
           local i
           if host then i = 1 else i = 2 end
           return t.a[i]"#,
    );
    assert!(code.contains("t.a[i]"), "a computed nested key was folded:\n{code}");
    assert!(sig.contains("10") || sig.contains("20"), "{sig}");
}
#[test]
fn a_computed_read_of_a_nested_table_blocks_the_read() {
    // The key is a runtime value, so it can select the nested table and hand
    // it out. A write through that alias must not be folded over.
    let src = r#"local t = { a = { 1 } }
                 local k = host or "a"
                 local u = t[k]
                 u[1] = 9
                 return t.a[1]"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t.a[1]"),
        "a computed read handed a nested table out:\n{code}"
    );
}

#[test]
fn a_computed_receiver_blocks_the_nested_read() {
    // The method receives the table `t[k]` selects as `self`, so a mutation
    // through it must make the nested cells unknown.
    let src = r#"local t = { a = { 1, x = function(self) self[1] = 9 end } }
                 local k = host or "a"
                 t[k]:x()
                 return t.a[1]"#;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("t.a[1]"),
        "a computed receiver handed a nested table out:\n{code}"
    );
}
#[test]
fn a_type_asserted_rawset_applies_to_the_nested_table() {
    // A Luau type assertion is erased at run time; the receiver is the same
    // nested table, so the raw store must update the model.
    let (code, sig) = check_passes(
        "local t = { a = { 1 } } rawset(t.a :: any, 1, 9) return t.a[1]",
    );
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("return 9"),
        "a type-asserted rawset was not applied:\n{code}"
    );
}

#[test]
fn a_type_asserted_store_path_applies() {
    let (code, sig) = check_passes(
        "local t = { a = { 1 } }; (t.a :: any)[1] = 9; return t.a[1]",
    );
    assert!(sig.contains("9"), "wrong runtime result: {sig}");
    assert!(
        code.contains("return 9"),
        "a type-asserted store path was not applied:\n{code}"
    );
}

#[test]
fn a_type_asserted_metatable_install_applies() {
    let (code, sig) = check_passes(
        "local t = { a = {} } setmetatable(t.a :: any, { __index = { [1] = 5 } }) return t.a[1]",
    );
    assert!(sig.contains("5"), "wrong runtime result: {sig}");
    assert!(
        code.contains("return 5"),
        "a type-asserted metatable was not applied:\n{code}"
    );
}

#[test]
fn a_type_asserted_insert_applies_to_the_nested_table() {
    let (code, sig) = check_passes(
        "local t = { a = { 1 } } table.insert(t.a :: any, 2) return t.a[2]",
    );
    assert!(sig.contains("2"), "wrong runtime result: {sig}");
    assert!(
        code.contains("return 2"),
        "a type-asserted insert was not applied:\n{code}"
    );
}
#[test]
fn folds_rawget_and_rawlen_on_literal_tables() {
    let (code, _sig) = check_passes(
        r#"local t = { 1, 2, 3 }
           return rawget(t, 2), rawlen(t), #t"#,
    );
    assert!(!code.contains("rawget"), "rawget survived:\n{code}");
    assert!(!code.contains("rawlen"), "rawlen survived:\n{code}");
}

#[test]
fn folds_select_on_literal_arguments() {
    let (code, _sig) = check_passes(
        r##"return select("#", "a", "b"), select(2, "a", "b")"##,
    );
    assert!(!code.contains("select"), "select survived:\n{code}");
}

#[test]
fn refuses_to_fold_a_replaced_rawget() {
    let (code, _sig) = check_passes(
        r#"rawget = function(t, k) return 99 end
           local t = { 1, 2, 3 }
           return rawget(t, 2)"#,
    );
    assert!(
        code.contains("rawget"),
        "a replaced rawget was folded as the library one:\n{code}"
    );
}

#[test]
fn folds_an_immediately_called_factory_closure() {
    let (code, _sig) = check_passes(
        r#"local function make(n)
             return function() return n end
           end
           return make(42)()"#,
    );
    assert!(!code.contains("make"), "the factory call survived:
{code}");
    assert!(code.contains("42"), "the folded value is missing:
{code}");
}

#[test]
fn folds_a_factory_closure_with_local_state() {
    let (code, _sig) = check_passes(
        r#"local function counter()
             local n = 0
             return function()
               n = n + 1
               return n
             end
           end
           return counter()()"#,
    );
    assert!(!code.contains("counter"), "the stateful factory survived:
{code}");
}

#[test]
fn folds_a_factory_closure_stored_in_a_local() {
    let (code, _sig) = check_passes(
        r#"local function make(n)
             return function() return n end
           end
           local g = make(42)
           return g()"#,
    );
    assert!(code.contains("42"), "the folded value is missing:\n{code}");
    assert!(!code.contains("g()"), "the produced call survived:\n{code}");
}

#[test]
fn folds_a_factory_closure_stored_in_a_local_with_arguments() {
    let (code, _sig) = check_passes(
        r#"local function make(n)
             return function(x) return n + x end
           end
           local g = make(40)
           return g(2), g(1)"#,
    );
    assert!(code.contains("42"), "the first produced call is missing:\n{code}");
    assert!(code.contains("41"), "the second produced call is missing:\n{code}");
    assert!(!code.contains("g("), "a produced call survived:\n{code}");
}

#[test]
fn folds_a_factory_closure_that_reads_a_constant_the_factory_does_not() {
    // The returned closure captures `key`, but the factory body never reads it.
    // The sandbox must still receive the proven constant instead of nil.
    let (code, _sig) = check_passes(
        r#"local key = 7
           local function make()
             return function() return key end
           end
           local g = make()
           return g()"#,
    );
    assert!(code.contains("7"), "the captured constant is missing:\n{code}");
}

#[test]
fn refuses_a_stateful_factory_closure_stored_in_a_local() {
    let (code, _sig) = check_passes(
        r#"local function make()
             local n = 0
             return function()
               n = n + 1
               return n
             end
           end
           local g = make()
           return g(), g()"#,
    );
    assert!(
        code.contains("n + 1"),
        "a counter closure stored in a local was folded:\n{code}"
    );
}

#[test]
fn refuses_a_stored_factory_closure_that_mutates_state_through_the_library() {
    // `table.insert` writes a factory table without an assignment target. The
    // closure returns `#n`, so folding either call would bake the call order.
    let src = r#"local function make()
  local n = {}
  return function()
    table.insert(n, 1)
    return #n
  end
end
local g = make()
return g(), g()"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        code.contains("table.insert"),
        "a table-mutating closure was folded: {code}"
    );
    assert!(code.contains("g()"), "the produced calls were folded: {code}");
    assert_eq!(sig, "Completed|[1, 2]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_stored_factory_closure_that_reads_a_host_global() {
    let src = r#"local function make()
  return function() return leaked end
end
local g = make()
return g()"#;
    let (code, _sig) = check_evalcalls(src);
    assert!(
        code.contains("g("),
        "a closure reading a host global was folded: {code}"
    );
}

#[test]
fn folds_a_stored_factory_closure_that_calls_a_pure_library_member() {
    // A constant library path in a reusable closure is pure: the reuse proof
    // resolves `string.char`, so a stored decoder may build its result from
    // library calls without blocking the fold. A dynamic member still
    // refuses; only the resolved form is allowed.
    let src = r#"local function make(seed)
  return function(payload) return string.char(seed + payload) end
end
local g = make(64)
return g(1), g(2)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        !code.contains("g("),
        "a pure library call blocked the fold: {code}"
    );
    assert_eq!(sig, "Completed|[\"A\", \"B\"]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_a_successful_pcall_of_a_pure_decoder() {
    // `pcall` returns `true` followed by every return of the handler. A pure
    // decoder cannot raise under the same literal arguments, so the protected
    // call folds to those values; the `false, message` shape is never guessed.
    let src = r#"local function decode(n)
  return n * 2, "ok"
end
local ok, value, note = pcall(decode, 21)
return ok, value, note"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        !code.contains("pcall("),
        "a successful pcall was not folded: {code}"
    );
    assert_eq!(
        sig, "Completed|[true, 42, \"ok\"]|[]",
        "wrong value: {sig}\n{code}"
    );
}

#[test]
fn refuses_a_value_derived_from_an_object_rendering() {
    // `string.format("%s", table)` renders an address. The length of that
    // text is host state even though the string itself never appears in the
    // result. The call reaches the sandbox through a local alias, so the
    // name-based banned list cannot see it; the strict text rule refuses the
    // rendering instead.
    let src = r#"local function decode(n)
  local fmt = string.format
  return #fmt("%s", {})
end
return decode(1)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        code.contains("fmt("),
        "a value derived from an object address was folded: {code}"
    );
    assert!(sig.starts_with("Completed|["), "unexpected result: {sig}");
}

#[test]
fn folds_a_decoder_that_formats_hex() {
    // `string.format` is a pure function on primitives. The run observes the
    // stable-text certificate, so allowing the call cannot hide an address.
    let src = r#"local function hex(n)
  local out = {}
  for i = 3, 0, -1 do
    out[#out + 1] = string.format("%02x", (n >> (i * 8)) & 255)
  end
  return table.concat(out)
end
return hex(0x41424344)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        !code.contains("hex(0x41424344"),
        "the formatted decoder survived: {code}"
    );
    assert_eq!(sig, "Completed|[\"41424344\"]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn folds_tostring_of_a_primitive() {
    let src = r#"local function show(n)
  return tostring(n)
end
return show(42)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(!code.contains("show(42"), "the tostring helper survived: {code}");
    assert_eq!(sig, "Completed|[\"42\"]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_length_taken_from_an_object_rendering() {
    // The rendering aborts, so the closure has no value to return. A number
    // derived from an address would otherwise be folded as portable data.
    let src = r#"local function size(n)
  return #tostring({})
end
return size(1)"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        code.contains("size(1)"),
        "an object-rendering length was folded: {code}"
    );
    assert!(sig.starts_with("Completed|["), "unexpected result: {sig}");
}

#[test]
fn refuses_the_pointer_text_of_a_table() {
    // `%p` records a simulation note; the materialiser refuses the run even
    // though the text is only observed through its length.
    let src = r#"local function ptr(t)
  return #("%p"):format(t)
end
return ptr({})"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        code.contains("ptr({})"),
        "pointer text was folded: {code}"
    );
    assert!(sig.starts_with("Completed|["), "unexpected result: {sig}");
}

#[test]
fn folds_a_decoder_called_with_a_nested_literal_table() {
    // A nested constructor becomes its own fresh table per evaluation, exactly
    // as the call site creates it, so it cannot share identity with user state.
    let src = r#"local function decode(cfg)
  return cfg.parts[1] + cfg.parts[2]
end
return decode({ parts = { 19, 23 } })"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        !code.contains("decode("),
        "the nested-table decoder survived: {code}"
    );
    assert_eq!(sig, "Completed|[42]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_nested_literal_table_with_a_hole() {
    // A hole is observable through `#` even when the decoder reads only a
    // defined index, so the constructor is not modelled.
    let src = r#"local function decode(t)
  return t.parts[1]
end
return decode({ parts = { 19, nil, 23 } })"#;
    let (code, _sig) = check_evalcalls(src);
    assert!(
        code.contains("decode("),
        "a holed nested table was folded: {code}"
    );
}

#[test]
fn folds_a_successful_xpcall_with_an_inert_handler() {
    // A successful protected call never runs the message handler, and a
    // closure literal is inert to evaluate, so the pair collapses to `true`
    // plus the decoder's returns.
    let src = r#"local function decode(n) return n + 1 end
local ok, value = xpcall(decode, function(err) return err end, 41)
return ok, value"#;
    let (code, sig) = check_evalcalls(src);
    assert!(
        !code.contains("xpcall("),
        "a successful xpcall was not folded: {code}"
    );
    assert_eq!(sig, "Completed|[true, 42]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_an_xpcall_whose_handler_is_not_inert() {
    // `make_handler()` could observe or change state, so the protected call
    // stays even though the handler would not run on success.
    let src = r#"local function decode(n) return n + 1 end
local function make_handler() return function(err) return err end end
local ok, value = xpcall(decode, make_handler(), 41)
return ok, value"#;
    let (code, sig) = check_evalcalls(src);
    assert_eq!(sig, "Completed|[true, 42]|[]", "wrong value: {sig}\n{code}");
    assert!(code.contains("xpcall("), "a non-inert handler was elided: {code}");
}

#[test]
fn refuses_a_failing_pcall_of_a_pure_decoder() {
    // The failing pair carries error text; leaving the call in place keeps the
    // original message and the protected error path untouched.
    let src = r#"local function decode()
  return nil + 1
end
local ok = pcall(decode)
return ok"#;
    let (code, sig) = check_evalcalls(src);
    assert!(code.contains("pcall("), "a failing pcall was folded: {code}");
    assert_eq!(sig, "Completed|[false]|[]", "wrong value: {sig}\n{code}");
}

#[test]
fn refuses_a_stored_factory_closure_with_a_banned_call() {
    let src = r#"local function make()
  return function()
    print("side")
    return 7
  end
end
local g = make()
return g()"#;
    let (code, _sig) = check_evalcalls(src);
    assert!(
        code.contains("print"),
        "a closure with a banned call was folded: {code}"
    );
    assert!(code.contains("g("), "the produced call was folded: {code}");
}

#[test]
fn refuses_a_produced_factory_closure_that_mutates_a_captured_table() {
    let (code, _sig) = check_passes(
        r#"local function make(t)
             return function()
               t[1] = 1
               return t[2]
             end
           end
           local g = make({})
           return g(), g()"#,
    );
    assert!(
        code.contains("t[1]"),
        "a closure that mutates its captured table was folded:\n{code}"
    );
}

#[test]
fn refuses_a_produced_closure_with_several_definitions() {
    let (code, _sig) = check_passes(
        r#"local function make(n)
             return function() return n end
           end
           local g = make(1)
           g = make(2)
           return g()"#,
    );
    assert!(
        code.contains("make"),
        "a reassigned factory local was folded:\n{code}"
    );
}

#[test]
fn refuses_a_produced_closure_called_with_a_runtime_argument() {
    let (code, _sig) = check_passes(
        r#"local host = io.read()
           local function make(n)
             return function(x) return n + x end
           end
           local g = make(40)
           return g(host)"#,
    );
    assert!(
        code.contains("make"),
        "a runtime-argument call was folded:\n{code}"
    );
}

#[test]
fn refuses_a_produced_closure_from_a_non_literal_factory_argument() {
    let (code, _sig) = check_passes(
        r#"local host = io.read()
           local function make(n)
             return function() return n end
           end
           local g = make(host)
           return g()"#,
    );
    assert!(
        code.contains("make"),
        "a runtime factory argument was folded:\n{code}"
    );
}

#[test]
fn refuses_a_factory_that_returns_a_library_member() {

    let (code, _sig) = check_passes(
        r#"local function get() return math.random end
           return get()()"#,
    );
    assert!(
        code.contains("get"),
        "a factory returning a nondeterministic library member was folded:
{code}"
    );
}

#[test]
fn refuses_a_factory_closure_that_writes_a_global() {
    let (code, _sig) = check_passes(
        r#"local function make()
             return function()
               leaked = 1
               return 2
             end
           end
           return make()()"#,
    );
    assert!(
        code.contains("make"),
        "a factory closure with a global write was folded:
{code}"
    );
}

#[test]
fn folds_a_string_method_on_a_literal_local() {
    let (code, sig) = check_passes(
        r#"local s = "hello"
return s:sub(2, 4), s:upper(), s:byte(1)"#,
    );
    assert!(sig.contains("ell"), "{sig}");
    assert!(!code.contains(":sub"), "the string method survived:\n{code}");
    assert!(!code.contains(":upper"), "the string method survived:\n{code}");
    assert!(!code.contains(":byte"), "the string method survived:\n{code}");
}

#[test]
fn refuses_a_string_method_when_the_metatable_is_reachable() {
    let (code, _sig) = check_passes(
        r#"local mt = getmetatable("")
mt.__index = { upper = function() return "X" end }
local s = "hello"
return s:upper()"#,
    );
    assert!(code.contains(":upper"), "an overridden method was folded:\n{code}");
}

#[test]
fn refuses_a_method_call_on_a_local_table() {
    let mut module = lower(
        r#"local t = { insert = table.insert }
t:insert(1)
local z = game
return 1"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "an unvalidated method ran: {report:?}");
    let out = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(out.contains("t:insert"), "{out}");
}

#[test]
fn refuses_a_library_mutator_called_through_an_alias() {
    let mut module = lower(
        r#"local ins = table.insert
ins(table, 1)
local z = game
return 1"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "an aliased mutator ran: {report:?}");
}

#[test]
fn folds_a_gmatch_loop_over_a_concatenated_string() {
    let (code, sig) = check_prefix(
        r#"local s = table.concat({ "KHOOR", "!" })
local out = {}
for c in s:gmatch(".") do
  out[#out + 1] = c
end
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("KHOOR!"), "{sig}");
    assert!(!code.contains("gmatch"), "the decoder loop survived:\n{code}");
}

#[test]
fn folds_a_string_method_inside_an_unrolled_gmatch_loop() {
    let src = r##"local out = {}
for w in string.gmatch("one two", "%a+") do
  out[#out + 1] = w:upper()
end
print(table.concat(out, ","))"##;
    let (code, sig) = check_passes(src);
    assert!(sig.contains("ONE,TWO"), "{sig}");
    assert!(!code.contains("gmatch"), "the loop survived:\n{code}");
    assert!(!code.contains(":upper"), "the method call survived:\n{code}");
}

#[test]
fn folds_a_prefix_with_an_ipairs_alias() {
    let (code, sig) = check_prefix(
        r#"local ip = ipairs
local src = { 72, 73 }
local out = {}
for _, c in ip(src) do
  out[#out + 1] = string.char(c)
end
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("HI"), "{sig}");
    assert!(!code.contains("ipairs"), "the aliased loop survived:\n{code}");
}

#[test]
fn folds_a_prefix_using_table_insert() {
    let (code, sig) = check_prefix(
        r#"local out = {}
for i = 1, 5 do
  table.insert(out, string.char(64 + i))
end
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("ABCDE"), "{sig}");
    assert!(!code.contains("table.insert"), "the accumulator loop survived:\n{code}");
}

#[test]
fn folds_a_prefix_using_rawset() {
    let (code, sig) = check_prefix(
        r#"local out = {}
for i = 1, 3 do
  rawset(out, i, i * 11)
end
local z = game
return out[1] + out[2] + out[3]"#,
    );
    assert!(sig.contains("66"), "{sig}");
    assert!(!code.contains("rawset"), "the rawset loop survived:
{code}");
}

#[test]
fn folds_a_prefix_using_table_remove() {
    let (code, sig) = check_prefix(
        r#"local out = { "A", "B", "C", "D" }
table.remove(out)
table.remove(out, 1)
local z = game
return table.concat(out)"#,
    );
    assert!(sig.contains("BC"), "{sig}");
    assert!(!code.contains("table.remove"), "the mutation survived:\n{code}");
}

#[test]
fn refuses_a_mutator_on_a_closure_parameter() {
    // The parameter could be the string or table library at the call site.
    // Mutating it would escape the replacement.
    let mut module = lower(
        r#"local function push(t) table.insert(t, 1) end
push(table)
local z = game
return 1"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "a parameter receiver was mutated: {report:?}");
}

#[test]
fn folds_infinity_to_a_stable_decimal_literal() {
    let (code, _sig) = check("return 1/0");
    assert!(code.contains("1e9999"), "infinity was not printed as a literal: {code}");
    let (code, _sig) = check("return -1/0");
    assert!(code.contains("-1e9999"), "negative infinity was not printed: {code}");
}

#[test]
fn keeps_a_nan_expression_because_it_has_no_literal_spelling() {
    let (code, sig) = check("local x = 0/0\nreturn x ~= x");
    assert!(!code.contains("NaN") && !code.contains("nan"), "{code}");
    assert!(sig.contains("true"), "{sig}");
}

#[test]
fn folds_math_huge_to_a_stable_literal() {
    let (code, _sig) = check("local x = math.huge\nreturn x");
    assert!(code.contains("1e9999"), "math.huge was not folded: {code}");
}

#[test]
fn keeps_a_nan_return_value() {
    let (code, _sig) = check("return 0/0");
    assert!(!code.contains("1e9999"), "{code}");
}

#[test]
fn folds_a_long_chain_of_nested_true_branches() {
    // Every level used to be simplified twice: the folded if became a Do and
    // the block was simplified again, which is exponential in the depth. A
    // regression makes this test effectively hang instead of finishing.
    let depth = 40usize;
    let src = format!(
        "{}return 1 {}",
        "if true then ".repeat(depth),
        "end ".repeat(depth)
    );
    let mut module = lower(&src);
    let config = TransformConfig {
        whole_program: false,
        max_rounds: 2,
        ..TransformConfig::default()
    };
    let _report = transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(!code.contains("if "), "a provably true branch survived:\n{code}");
    assert!(!code.contains("do"), "a folded branch left a redundant do wrapper:\n{code}");
    assert_eq!(code.trim(), "return 1", "{code}");
}

#[test]
fn keeps_semantics_when_a_label_shadows_an_outer_name() {
    // The inner label is not visible to the outer goto, so the goto must land
    // on the later label and return 2. Splicing the always-exiting do block
    // would make the inner label visible and silently change the target.
    let (_code, sig) = check_passes(
        r#"goto L
           do
             ::L::
             return 1
           end
           ::L::
           return 2"#,
    );
    assert!(sig.contains("2"), "{sig}");
}

#[test]
fn replays_a_table_with_a_nil_array_slot() {
    // The nil list slot is part of the array geometry: replaying {1, nil, 3}
    // keeps the border at 3 instead of shrinking the array.
    let config = TransformConfig {
        whole_program: false,
        ..TransformConfig::default()
    };
    let src = r#"local t = { 1, 2, 3 }
                 t[2] = nil
                 local witness = game
                 return t, #t"#;
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(
        !code.contains("t[2] = nil"),
        "the hole was not replayed ({report:?}):\n{code}"
    );
    assert!(code.contains("nil"), "the array geometry was lost:\n{code}");
}


#[test]
fn folds_a_direct_closure_dispatch_table() {
    let (code, sig) = check_prefix(
        r#"local ops = {
  function(p) return p + 1 end,
  function(p) return p + 2 end,
}
local pc = 1
while pc <= 4 do
  pc = ops[(pc % 2) + 1](pc)
end
local z = game
return pc, z"#,
    );
    assert!(sig.contains("5"), "{sig}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(!code.contains("ops["), "the dispatch table survived:\n{code}");
}

#[test]
fn folds_an_indexed_closure_handler_alias() {
    let (code, sig) = check_prefix(
        r#"local ops = { function(p) return p + 1 end }
local handler = ops[1]
local pc = 1
while pc <= 3 do
  pc = handler(pc)
end
local z = game
return pc, z"#,
    );
    assert!(sig.contains("4"), "{sig}");
    assert!(!code.contains("handler"), "the handler alias survived:\n{code}");
}

#[test]
fn folds_a_table_of_named_handler_functions() {
    let (code, sig) = check_prefix(
        r#"local t = {}
function t.add(x) return x + 1 end
function t.mul(x) return x * 2 end
local n = t.mul(t.add(20))
local z = game
return n, z"#,
    );
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("t.add"), "the handler table survived:\n{code}");
}

#[test]
fn folds_a_dispatch_vm_with_named_handlers() {
    let (code, sig) = check_prefix(
        r#"local code = { 1, 2, 255 }
local regs = {}
local function load(p)
  regs[1] = code[p]
  return p + 1
end
local function add(p)
  regs[2] = regs[1] + 10
  return p + 1
end
local ops = { load, add }
local pc = 1
while pc <= #code do
  local op = code[pc]
  local handler = ops[op]
  if not handler then break end
  pc = handler(pc)
end
local z = game
return regs[1], regs[2], z"#,
    );
    assert!(sig.contains("11"), "{sig}");
    assert!(!code.contains("while"), "the dispatch VM survived:\n{code}");
    assert!(!code.contains("handler"), "the handler dispatch survived:\n{code}");
}

#[test]
fn refuses_a_dispatch_table_after_a_non_closure_write() {
    // The store replaces the entry the call reads with a string. Neither the
    // dispatch proof nor the field-call fact may name a callee here, so the
    // write and the call site must both survive.
    let mut module = lower(
        r#"local ops = { function(p) return p + 1 end }
ops[1] = "not a function"
local pc = ops[1](1)
local z = game
return pc, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "a tainted dispatch table was used: {report:?}");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("not a function"), "{code}");
    assert!(code.contains("ops[1]"), "the dispatch site was removed:\n{code}");
}

#[test]
fn refuses_an_escaping_dispatch_table() {
    let mut module = lower(
        r#"local ops = { function(p) return p + 1 end }
local escaped = ops
local pc = ops[1](1)
local z = game
return pc, escaped, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "an escaped dispatch table was used: {report:?}");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("escaped"), "{code}");
}

#[test]
fn refuses_a_dispatch_table_with_an_impure_handler() {
    let mut module = lower(
        r#"local ops = { function(p) return p + game end }
local pc = ops[1](1)
local z = game
return pc, z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_regions, 0, "an impure handler was dispatched: {report:?}");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("ops[1]"), "{code}");
}

#[test]
fn folds_a_prefix_goto_dispatcher() {
    let (code, sig) = check_prefix(
        r#"local state = 1
local acc = 0
::dispatch::
if state == 1 then
  acc = acc + 3
  state = 2
  goto dispatch
elseif state == 2 then
  acc = acc * 4
  state = 3
  goto dispatch
end
local z = game
return acc, z"#,
    );
    assert!(sig.contains("12"), "{sig}");
    assert!(!code.contains("goto"), "the goto dispatcher survived:\n{code}");
}

#[test]
fn folds_a_prefix_backward_goto_loop() {
    let (code, sig) = check_prefix(
        r#"local acc = 0
local i = 1
::top::
acc = acc + i
i = i + 1
if i <= 3 then goto top end
local z = game
return acc, z"#,
    );
    assert!(sig.contains("6"), "{sig}");
    assert!(!code.contains("goto"), "the goto loop survived:\n{code}");
}

#[test]
fn refuses_a_prefix_goto_into_the_suffix() {
    let mut module = lower(
        r#"local x = 1 + 1
goto done
local y = 0
local z = game
::done::
return x, z"#,
    );
    let stats = baka_transform::region::run(&mut module, true, 2_000_000);
    assert_eq!(stats.regions, 0, "a cross-boundary goto was folded");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("goto done"), "{code}");
}

#[test]
fn refuses_a_suffix_goto_into_a_replaced_prefix_label() {
    let mut module = lower(
        r#"local x = 1 + 1
::top::
local z = game
goto top"#,
    );
    let stats = baka_transform::region::run(&mut module, true, 2_000_000);
    assert_eq!(stats.regions, 0, "a suffix goto was left dangling");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("::top::"), "{code}");
}

#[test]
fn closed_region_probe_honours_the_step_budget() {
    // The host read keeps whole-program evaluation out, so only a closed-region
    // probe can fold the loop. 600 iterations exceed a 100-step budget by far
    // and fit well inside the default probe budget.
    let src = r#"local host = io.read()
local total = 0
local i = 0
while i < 600 do
  i = i + 1
  total = total + i
end
return total, host"#;

    let mut module = lower(src);
    let stats = baka_transform::region::run(&mut module, true, 100);
    assert_eq!(stats.regions, 0, "a 100-step probe still folded the region");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("while"), "the loop disappeared below its budget:\n{code}");

    let mut module = lower(src);
    let stats = baka_transform::region::run(&mut module, true, 2_000_000);
    assert_eq!(stats.regions, 1, "the default probe budget did not fold the region");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("180300"), "{code}");
}

#[test]
fn folds_assert_load_of_a_literal_chunk() {
    let (code, sig) = check_prefix(
        r#"local chunk = assert(load("return 40 + 2"))
local z = game
return chunk(), z"#,
    );
    assert!(sig.contains("42"), "{sig}");
    assert!(!code.contains("assert"), "the assert wrapper survived:\n{code}");
    assert!(!code.contains("load"), "the load call survived:\n{code}");
}

#[test]
fn refuses_assert_load_with_a_message_argument() {
    let mut module = lower(
        r#"local chunk = assert(load("return 1"), "load failed")
local z = game
return chunk(), z"#,
    );
    let config = TransformConfig { whole_program: false, ..TransformConfig::default() };
    let report = transform(&mut module, &config);
    assert_eq!(report.evaluated_calls, 0, "a two-argument assert was unwrapped: {report:?}");
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("assert"), "{code}");
    assert!(code.contains("load"), "{code}");
}

// -- VM handler summary -----------------------------------------------------

fn vm_handler(src: &str) -> (String, baka_transform::TransformReport) {
    let mut module = lower(src);
    let report = isolated(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    let reprinted = lower(&code);
    let printed = run_module(&reprinted, &code);
    assert_eq!(
        signature(&original),
        signature(&printed),
        "printed output differs after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    (code, report)
}

#[test]
fn expands_a_stable_dispatch_handler() {
    let src = r#"local vm = {
  step = function(self, state)
    local next_state = state + 1
    return next_state, next_state * 2
  end,
}
local a, b = vm:step(1)
return a, b"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_dispatch_call_in_callee_position() {
    // A callee is evaluated before the outer argument list, so the handler
    // body is expanded into a local and the outer call invokes that local.
    let src = r#"local vm = {
  get = function(self) return function(x) return x + 1 end end,
}
return (vm:get())(4)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the callee handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":get("),
        "the dispatch callee survived:\n{code}"
    );
}

#[test]
fn expands_a_callee_dispatch_on_an_anonymous_seed() {
    // The loader shape: the constructor is the receiver of the call that
    // produces the function the chunk then invokes.
    let src = r#"return setmetatable({
  get = function(self) return function(x) return x * 2 end end,
}, {}):get()(21)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the anonymous-seed handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":get("),
        "the dispatch callee survived:\n{code}"
    );
}

#[test]
fn truncates_a_multi_return_handler_called_as_a_callee() {
    // The callee position takes exactly one value, so the handler's extra
    // return must not reach the call.
    let src = r#"local vm = {
  get = function(self) return function(a) return a end, "extra" end,
}
return (vm:get())(9)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the callee was not expanded: {report:?}\n{code}"
    );
    assert_eq!(
        run(&code).returns.len(),
        1,
        "a truncated callee expanded:\n{code}"
    );
}

#[test]
fn keeps_the_argument_order_of_a_callee_dispatch() {
    // The handler runs before the outer arguments, exactly as the original
    // callee did, so `arg()` observes the handler's write.
    let src = r#"local state = 0
local vm = {
  get = function(self)
    state = state + 1
    return function(x) return x end
  end,
}
local function arg()
  state = state * 10
  return 2
end
local r = (vm:get())(arg())
return r, state"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the callee was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":get("),
        "the dispatch callee survived:\n{code}"
    );
}

#[test]
fn refuses_a_dispatch_call_in_argument_position() {
    // Hoisting the handler before `f` would move its effects ahead of the
    // evaluation of `f`, so the argument position keeps its dispatch.
    let src = r#"local vm = {
  get = function(self) return 7 end,
}
local function f(x) return x end
return f(vm:get())"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "an argument dispatch was expanded: {report:?}\n{code}"
    );
    assert!(
        code.contains(":get("),
        "the argument dispatch disappeared:\n{code}"
    );
}

#[test]
fn expands_positional_handler_entries() {
    let src = r#"local ops = {
  function(vm)
    vm.count = vm.count + 1
    return vm.count
  end,
  function(vm)
    vm.count = vm.count * 10
    return vm.count
  end,
}
local vm = { count = 1 }
local first = ops[1](vm)
local second = ops[2](vm)
return first, second, vm.count"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the positional handlers were not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains("ops[1](") && !code.contains("ops[2]("),
        "a positional dispatch survived:\n{code}"
    );
}

#[test]
fn numeric_handler_keys_mix_with_positional_entries() {
    let src = r#"local ops = {
  function(vm) return vm.n + 1 end,
  marker = 100,
  function(vm) return vm.n + 2 end,
  [10] = function(vm) return vm.n + 10 end,
  [20.0] = function(vm) return vm.n + 20 end,
}
local vm = { n = 5 }
local a = ops[1](vm)
local b = ops[2](vm)
local c = ops[10](vm)
local d = ops[20](vm)
return a, b, c, d"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the numeric handlers were not expanded: {report:?}\n{code}"
    );
    for dispatch in ["ops[1](", "ops[2](", "ops[10](", "ops[20]("] {
        assert!(
            !code.contains(dispatch),
            "the dispatch {dispatch} survived:\n{code}"
        );
    }
}

#[test]
fn expands_positional_stores_into_a_declared_table() {
    let src = r#"local ops = {}
ops[1] = function(vm) return vm.n + 1 end
ops[2] = function(vm) return vm.n + 2 end
local vm = { n = 1 }
local a = ops[1](vm)
local b = ops[2](vm)
return a, b"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the stored numeric handlers were not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains("ops[1](") && !code.contains("ops[2]("),
        "a stored numeric dispatch survived:\n{code}"
    );
}

#[test]
fn expands_a_plain_return_site_with_a_numeric_key() {
    let src = r#"local ops = {
  [1] = function(vm) return vm.n * 2 end,
}
return ops[1]({ n = 21 })"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the plain return site was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains("ops[1]("),
        "the plain dispatch survived:\n{code}"
    );
}

#[test]
fn expands_a_bracket_name_dispatch() {
    let src = r#"local vm = {
  step = function(self, n) return n + 1 end,
}
return vm["step"](vm, 4)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the explicit bracket dispatch was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains("[\"step\"]("),
        "the bracket dispatch survived:\n{code}"
    );
}

#[test]
fn expands_a_plain_name_call_without_self() {
    let src = r#"local vm = {
  step = function(state) return state.n * 2 end,
}
return vm.step({ n = 21 })"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the plain name call was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains("vm.step("),
        "the plain name dispatch survived:\n{code}"
    );
}

#[test]
fn refuses_a_computed_numeric_handler_key() {
    let src = r#"local ops = {
  function(vm) return vm.n + 1 end,
}
local key = 1
return ops[key]({ n = 1 })"#;
    let mut module = lower(src);
    let report = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        report.sites, 0,
        "a computed numeric key was matched ({} sites):\n{code}",
        report.sites
    );
    assert!(
        code.contains("ops[key]"),
        "the computed dispatch disappeared:\n{code}"
    );
}

#[test]
fn expands_a_handler_through_an_anonymous_seed() {
    let src = r#"local out = setmetatable({
  init = function(self)
    local value = self:step(4)
    return value
  end,
  step = function(self, n)
    return n + 1
  end,
}, {}):init()
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the seeded handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the seeded call survived:\n{code}"
    );
    assert!(
        !code.contains(":init("),
        "the seed call survived:\n{code}"
    );
}

#[test]
fn expands_a_handler_chain_inside_the_copy() {
    let src = r#"local vm = {
  init = function(self, n)
    return self:step(n)
  end,
  step = function(self, n)
    return n + 1
  end,
}
local out = vm:init(1)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 1,
        "the chained handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":init("),
        "the dispatch call survived:\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the chained handler call survived:\n{code}"
    );
}

#[test]
fn stops_a_mutual_handler_chain_at_the_depth_bound() {
    let src = r#"local vm = {
  ping = function(self, n)
    if n == 0 then
      return "done"
    end
    return self:pong(n - 1)
  end,
  pong = function(self, n)
    if n == 0 then
      return "done"
    end
    return self:ping(n - 1)
  end,
}
return vm:ping(4)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 1,
        "the mutual chain was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":ping(4)"),
        "the outermost dispatch call survived:\n{code}"
    );
    let remaining = code.matches(":ping(").count() + code.matches(":pong(").count();
    assert!(
        remaining <= 2,
        "the mutual chain grew past the depth bound ({remaining} calls left):\n{code}"
    );
}

#[test]
fn expands_a_return_site_with_a_uniform_arity() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
return vm:step(1)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the return site was not expanded: {report:?}
{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:
{code}"
    );
}

#[test]
fn expands_a_return_site_with_a_return_list_beyond_the_arity_bound() {
    let args = (1..=17).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    let src = format!(
        r#"local vm = {{
  step = function(self, n)
    if n == 0 then
      return 1
    end
    return {args}
  end,
}}
return vm:step(0)"#
    );
    let (code, report) = vm_handler(&src);
    assert!(
        report.handler_sites > 0,
        "an oversized return path was not copied verbatim: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although every return can be copied:\n{code}"
    );
}

#[test]
fn expands_a_return_site_when_the_handler_arity_is_ambiguous() {
    let src = r#"local vm = {
  step = function(self, n)
    if n == 0 then
      return 1
    end
    return 2, 3
  end,
}
return vm:step(0)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "an ambiguous return arity was not copied verbatim: {report:?}
{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although every return can be copied:
{code}"
    );
}


/// A spliced body that already ends in a top-level return must not gain a
/// second one. The return already leaves the caller, and Lua only allows a
/// return as the final statement of a block. DCE normally deletes the appended
/// statement, so the case is only visible with dead-code removal disabled.
#[test]
fn a_spliced_body_with_a_trailing_return_stays_parsable() {
    let src = r#"local vm = {
  step = function(self, n)
    if n > 0 then
      return n
    end
    return
  end,
}
return vm:step(4)"#;
    let mut module = lower(src);
    let config = TransformConfig {
        whole_program: false,
        closed_region: false,
        dead_code: false,
        ..TransformConfig::default()
    };
    let report = transform(&mut module, &config);
    assert!(
        report.handler_sites > 0,
        "the non-uniform return site was not copied: {report:?}"
    );
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    // Lowering reparses the output; a duplicated top-level return fails here.
    let reprinted = match parse(&code) {
        Ok(chunk) => baka_ir::lower_chunk(&chunk).expect("lower printed output"),
        Err(error) => panic!("printed output does not parse: {error}\n{code}"),
    };
    let printed = run_module(&reprinted, &code);
    assert_eq!(
        signature(&run(src)),
        signature(&printed),
        "the printed splice changed behaviour:\n{code}"
    );
}

#[test]
fn expands_a_parenthesized_return_site_as_one_value() {
    let src = r#"local vm = {
  step = function(self)
    return 1, 2
  end,
}
return (vm:step())"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the parenthesized return site was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_return_site_behind_a_handler_chain_longer_than_the_old_bound() {
    let mut src = String::from(
        "local vm = {\n  step = function(self, n)\n    if n then return 1 end\n    return self:h2()\n  end,\n",
    );
    for i in 2..66 {
        src.push_str(&format!(
            "  h{i} = function(self) return self:h{}() end,\n",
            i + 1
        ));
    }
    src.push_str("  h66 = function(self) return 2, 3 end,\n}\nreturn vm:step(false)");
    let (code, report) = vm_handler(&src);
    assert!(
        report.handler_sites > 0,
        "the outer return site of the chain was not copied: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although its body can be copied verbatim:\n{code}"
    );
}

#[test]
fn expands_a_return_site_when_a_trailing_method_call_has_unknown_arity() {
    let src = r#"local vm = {
  step = function(self, n)
    if n == 0 then
      return 1
    end
    return game:GetService("Players")
  end,
}
return vm:step(0)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a return site with an unknown method arity was not copied: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although its body can be copied verbatim:\n{code}"
    );
}

#[test]
fn expands_a_return_site_when_a_trailing_call_has_unknown_arity() {
    let src = r#"local vm = {
  step = function(self, n)
    if n == 0 then
      return 1
    end
    return unknown_helper()
  end,
}
return vm:step(0)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a return site with an unknown call arity was not copied: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although its body can be copied verbatim:\n{code}"
    );
}

#[test]
fn expands_a_handler_that_reads_a_visible_upvalue() {
    let src = r#"local offset = 40
local vm = {
  step = function(self, n)
    return n + offset
  end,
}
return vm:step(2)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the upvalue handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
    assert!(
        !code.contains("until true"),
        "a straight-line handler kept the once-only wrapper:\n{code}"
    );
}

#[test]
fn expands_a_handler_upvalue_next_to_a_shadowing_caller_local() {
    let src = r#"local offset = 40
local vm = {
  step = function(self, n)
    return n + offset
  end,
}
local out
do
  local offset = 1000
  out = vm:step(2)
end
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the shadowed upvalue handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn keeps_debug_upvalue_order_after_handler_expansion() {
    // The upvalue list is rebuilt after a copy. It must keep first-reference
    // order, because `debug.getupvalue` exposes both the name and the index of
    // each captured binding.
    let (code, report) = vm_handler(
        r#"local first = 1
local second = 2
local function use()
  return second + first
end
local vm = { step = function(self, n) return n + 1 end }
local out = vm:step(1)
local name, value = debug.getupvalue(use, 1)
return out, name, value"#,
    );
    assert!(
        report.handler_sites > 0,
        "the handler was not expanded: {report:?}\n{code}"
    );
    assert!(code.contains("debug.getupvalue"), "{code}");
}

#[test]
fn keeps_a_handler_that_reads_a_shadowed_environment_upvalue() {
    // `bump` writes through the outer environment table, so the read cannot
    // be constant folded away: the handler really does depend on its own
    // `_ENV` binding.
    let src = r#"local _ENV = { x = 40 }
local function bump()
  _ENV.x = _ENV.x + 1
end
local vm = {
  step = function(self, arg)
    return arg + x
  end,
}
local out
local keep
do
  local _ENV = { x = 1000 }
  out = vm:step(x)
  keep = _ENV
end
bump()
return out, keep"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "an environment upvalue was copied under a different _ENV: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed under a different _ENV:\n{code}"
    );
}

#[test]
fn expands_a_handler_that_returns_from_inside_nested_loops() {
    let src = r#"local vm = {
  step = function(self, n)
    local i = 0
    while i < n do
      local j = 0
      while j < n do
        if i + j == 3 then
          return i * 10 + j
        end
        j = j + 1
      end
      i = i + 1
    end
    return -1
  end,
}
return vm:step(4)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the loop handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
    assert!(
        code.contains("baka_returned"),
        "the early-return flag is missing:\n{code}"
    );
}

#[test]
fn copies_a_loop_break_without_treating_it_as_a_return() {
    let src = r#"local vm = {
  step = function(self, n)
    local i = 0
    while true do
      if i >= n then
        break
      end
      i = i + 1
    end
    return i
  end,
}
return vm:step(7)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the loop handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn copies_a_handler_continue_inside_its_own_loop() {
    // `continue` belongs to the handler's loop; it cannot skip the tail
    // return, so the handler can be copied like any other loop body.
    let src = r#"local vm = {
  step = function(self, n)
    local total = 0
    for i = 1, n do
      if i == 3 then continue end
      total = total + i
    end
    return total
  end,
}
return vm:step(5)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the continue handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn copies_a_goto_loop_handler_with_a_single_tail_return() {
    // Every target lies inside the body and the only return is the last root
    // statement, so no jump can bypass it. The copied labels are renamed.
    let src = r#"local vm = {
  step = function(self, n)
    local i = 0
    local total = 0
    ::top::
    i = i + 1
    if i > n then goto done end
    if i ~= 3 then total = total + i end
    goto top
    ::done::
    return total
  end,
}
return vm:step(5)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the goto handler was not expanded: {report:?}
{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:
{code}"
    );
}

#[test]
fn renames_copied_labels_that_collide_with_caller_labels() {
    // The caller defines the same label name. An unrenamed copy would either
    // be a duplicate label or let the caller jump into the copied block.
    let src = r#"local vm = {
  step = function(self, n)
    local i = 0
    ::top::
    i = i + 1
    if i < n then goto top end
    return i
  end,
}
local out = 0
::top::
out = vm:step(3)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the goto handler was not expanded: {report:?}
{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:
{code}"
    );
}

#[test]
fn expands_a_rewritten_goto_handler_with_two_returns() {
    // The unrolling pass rewrites the backward goto into a loop, so the
    // handler no longer contains a jump and its two returns disagree about
    // arity. The direct return site copies the body verbatim: every return
    // then returns from the caller, which is what the call did after the
    // handler returned.
    let src = r#"local vm = {
  step = function(self, n)
    local i = 0
    ::top::
    i = i + 1
    if i >= n then
      if i == 2 then return -1 end
      return i
    end
    goto top
  end,
}
return vm:step(5)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the rewritten goto handler was not copied: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although every return can be copied:\n{code}"
    );
}

#[test]
fn expands_a_last_argument_and_missing_parameters() {
    let src = r#"local function pair()
  return 4, 5
end
local vm = {
  step = function(self, a, b, c)
    return a, b, c
  end,
}
local x, y, z = vm:step(pair())
return x, y, z"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn refuses_a_handler_read_as_a_value() {
    let src = r#"local vm = {
  step = function(self, s)
    return s + 1
  end,
}
local f = vm.step
local out = vm:step(1)
return out, type(f)"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a table with an escaping field was inlined: {report:?}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed:\n{code}"
    );
}

#[test]
fn refuses_a_handler_that_lets_self_escape() {
    let src = r#"local keep = nil
local vm = {
  step = function(self, s)
    keep = self
    return s + 1
  end,
}
local out = vm:step(1)
return out, keep ~= nil"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a table that escapes through self was inlined: {report:?}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed:\n{code}"
    );
}

#[test]
fn expands_a_handler_that_writes_a_visible_upvalue() {
    let src = r#"local acc = 0
local vm = {
  step = function(self, n)
    acc = acc + n
    return acc
  end,
}
local out = vm:step(1)
return out, acc"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the upvalue-writing handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_looping_handler_that_writes_a_visible_upvalue() {
    let src = r#"local acc = 0
local vm = {
  step = function(self, n)
    for i = 1, n do
      acc = acc + i
    end
    return acc
  end,
}
local out = vm:step(3)
return out, acc"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the looping upvalue-writing handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_vararg_handler_with_fixed_arguments() {
    let src = r##"local vm = {
  step = function(self, base, ...)
    local a, b = ...
    return base + a + b + select("#", ...)
  end,
}
local out = vm:step(1, 2, 3)
return out"##;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the vararg handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_vararg_handler_without_extra_arguments() {
    let src = r##"local vm = {
  step = function(self, ...)
    local first = ...
    return (first == nil and 1 or 0) + select("#", ...)
  end,
}
local out = vm:step()
return out"##;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the empty-vararg handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_vararg_handler_that_forwards_to_another_handler() {
    let src = r#"local vm = {
  step = function(self, ...)
    return self:twice(...)
  end,
  twice = function(self, x)
    return x * 2
  end,
}
local out = vm:step(4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 1,
        "the vararg chain was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step(") && !code.contains(":twice("),
        "a dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_vararg_handler_return_list_into_multiple_locals() {
    let src = r#"local vm = {
  step = function(self, ...)
    return ...
  end,
}
local a, b = vm:step(7, 8)
return a + b"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the vararg return list was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn refuses_a_vararg_handler_without_a_named_self() {
    let src = r##"local vm = {
  step = function(...)
    return select("#", ...)
  end,
}
local out = vm:step(1)
return out"##;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a handler whose receiver arrives through ... was copied: {report:?}\n{code}"
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_vararg_handler_at_a_trailing_call_site() {
    // The argument must stay a call: a pure local helper would be evaluated
    // into literal values before the handler pass, which is a fixed list.
    let src = r##"local more = unknown_host
local vm = {
  step = function(self, ...)
    return select("#", ...)
  end,
}
local out = vm:step(more())
return out"##;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a vararg handler was copied over a dynamically sized argument list: {report:?}\n{code}"
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn expands_a_vararg_handler_at_a_fixed_return_site() {
    let src = r#"local vm = {
  step = function(self, ...)
    return ...
  end,
}
return vm:step(7)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a vararg handler at a return site was not copied: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived although its arguments are a fixed list:\n{code}"
    );
}

#[test]
fn expands_an_explicit_self_call() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local out = vm.step(vm, 4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the explicit-self handler call was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(".step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_nested_explicit_self_call() {
    let src = r#"local vm = {
  step = function(self, n)
    return self.finish(self, n)
  end,
  finish = function(self, n)
    return n + 1
  end,
}
local out = vm.step(vm, 4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 1,
        "the explicit-self chain was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(".step(") && !code.contains(".finish("),
        "a dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_plain_call_with_another_receiver() {
    // A plain t.f(o, ...) call passes every argument positionally, so the
    // handler's first parameter is o, not the table. The copy has to bind o
    // there; treating the call as an explicit-self spelling would have been
    // unsound, but refusing it is not necessary either.
    let src = r#"local vm = {
  step = function(self, n)
    return self.base + n
  end,
}
local other = { base = 40 }
local out = vm.step(other, 4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the plain call with another receiver was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(".step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn refuses_a_handler_table_with_a_keyed_list_collision() {
    // `{ first, [1] = second }` selects first in PUC Lua and second in Luau,
    // so the dispatch table does not name a fixed handler for key 1.
    let src = r#"local function first() return 1 end
local function second() return 2 end
local ops = { first, [1] = second }
return ops[1]()"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a dialect-dependent handler table was expanded: {report:?}\n{code}"
    );
    assert!(
        code.contains("ops[1]()"),
        "the refused dispatch call did not survive:\n{code}"
    );
}

#[test]
fn cancels_the_self_proof_when_a_plain_call_passes_another_receiver() {
    // The same handler is reached by a provable self call and by a plain call
    // whose first argument is another table. Rewriting the body for `vm`
    // would make the nested `self:advance` pick `vm.advance` for the second
    // call too, so the plain call has to cancel the proof.
    let src = r#"local vm = {
  base = 0,
  step = function(self, n) return self:advance(n) end,
  advance = function(self, n) return self.base + n end,
}
local other = { base = 100, advance = function(self, n) return -1 end }
local a = vm:step(1)
local b = 1 + vm.step(other, 1)
return a, b"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the provable self call was not expanded: {report:?}\n{code}"
    );
    assert!(
        code.contains("vm.step(other, 1)") || code.contains(".step(other, 1)"),
        "the surviving plain call was rewritten:\n{code}"
    );
}

#[test]
fn refuses_a_handler_table_with_a_trailing_multi_return_call() {
    // The trailing `factory()` expands to two values, so it overwrites the
    // explicit `[3]` field at run time. Modelling the entry as the single
    // key 2 would expand `ops[3]()` to the wrong closure.
    let src = r#"local function explicit() return "explicit" end
local function h2() return "h2" end
local function h3() return "h3" end
local function factory() return h2, h3 end
local ops = { explicit, [3] = explicit, factory() }
return ops[3]()"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a table with a trailing multi-return call was modelled: {report:?}\n{code}"
    );
    assert!(
        code.contains("ops[3]()"),
        "the refused dispatch call did not survive:\n{code}"
    );
}

#[test]
fn expands_a_handler_table_built_by_assignment() {
    let src = r#"local vm = {}
function vm:step(n)
  return n + 1
end
local out = vm:step(4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the assignment-built handler was not expanded: {report:?}\n{code}"
    );
    assert!(!code.contains(".step("), "the dispatch call survived:\n{code}");
}

#[test]
fn expands_a_handler_table_filled_from_a_local_function() {
    let src = r#"local total = 0
local function step(self, n)
  total = total + n
  return 0
end
local vm = {}
vm.step = step
local state = 4
while state ~= 0 do
  state = vm:step(state)
end
return total"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a handler installed from a local function was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
    // The constructor form of the same install.
    let (code, report) = vm_handler(
        r#"local function step(self, n)
  return n - 1
end
local vm = { step = step }
local out = vm:step(4)
return out"#,
    );
    assert!(
        report.handler_sites > 0,
        "a handler installed through a constructor was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
    assert!(
        code.contains("return 3"),
        "the handler result was not folded:\n{code}"
    );
}

#[test]
fn expands_a_handler_that_creates_a_nested_closure() {
    let src = r#"local vm = {
  step = function(self, n)
    local double = function(x) return x * 2 end
    return double(n)
  end,
}
return vm:step(21)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a handler with a nested closure was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_handler_whose_nested_closure_writes_a_captured_local() {
    let src = r#"local vm = {
  step = function(self, n)
    local acc = n
    local add = function(x)
      acc = acc + x
      return acc
    end
    add(1)
    return add(2)
  end,
}
return vm:step(10)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a handler whose closure writes a capture was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_handler_whose_closure_nests_another_closure() {
    let src = r#"local vm = {
  step = function(self, n)
    local outer = function(x)
      local inner = function(y) return x + y end
      return inner(5)
    end
    return outer(n)
  end,
}
return vm:step(7)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a closure nested twice was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn keeps_a_handler_whose_nested_closure_captures_the_receiver() {
    let src = r#"local vm = {
  step = function(self, n)
    local read = function() return self and n end
    return read()
  end,
}
return vm:step(5)"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a closure that captures the receiver was copied: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed without the self proof:\n{code}"
    );
}

#[test]
fn expands_a_handler_whose_nested_closure_calls_a_handler_through_the_receiver() {
    // The returned closure carries the receiver as an upvalue. The copy
    // rebinds that upvalue to the same table instance, so a receiver use that
    // is safe in the handler frame is safe in the closure too.
    let src = r#"local vm = {
  new = function(self, n)
    local state = { n = n }
    return function()
      state.n = state.n + self:step()
      return state.n
    end
  end,
  step = function(self) return 1 end,
}
local run = vm:new(41)
return run()"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a closure that calls a handler through the receiver was not expanded: {report:?}\n{code}"
    );
    assert!(!code.contains(":new("), "the dispatch call survived:\n{code}");
}

#[test]
fn keeps_a_handler_whose_nested_closure_calls_an_unknown_method_on_the_receiver() {
    let src = r#"local vm = {
  step = function(self, n)
    return function() return self:nope() end
  end,
}
local f = vm:step(1)
return f()"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "an unknown receiver method was copied: {report:?}\n{code}"
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn expands_a_handler_whose_closure_reads_a_visible_upvalue() {
    let src = r#"local offset = 10
local vm = {
  step = function(self, n)
    local add = function(x) return x + offset end
    return add(n)
  end,
}
return vm:step(5)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a closure capture of a visible upvalue was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_a_handler_that_returns_a_nested_closure() {
    let src = r#"local vm = {
  step = function(self, n)
    return function() return n * 2 end
  end,
}
local f = vm:step(21)
return f()"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a handler returning a closure was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn keeps_a_handler_whose_closure_writes_a_shadowed_global() {
    let src = r#"local vm = {
  step = function(self, n)
    local write = function()
      state = n
    end
    write()
    return n
  end,
}
local state = {}
local r = vm:step(4)
return r, state"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a closure global write shadowed by a caller local was copied: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed without the shadow proof:\n{code}"
    );
}

#[test]
fn keeps_a_handler_whose_closure_uses_a_shifted_error_level() {
    let src = r#"local vm = {
  step = function(self, n)
    local fail = function()
      error("boom", 2)
    end
    fail()
    return n
  end,
}
return vm:step(1)"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a closure with a shifted error level was copied: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed without the error proof:\n{code}"
    );
}

#[test]
fn keeps_a_handler_whose_closure_writes_a_handler_field() {
    let src = r#"local vm = {}
vm.step = function(self, n)
  local mutate = function()
    vm.step = nil
  end
  mutate()
  return n
end
return vm:step(3)"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a handler whose closure rewrites the dispatch table was expanded: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed without the table identity proof:\n{code}"
    );
}

#[test]
fn expands_a_luau_handler_with_an_if_expression() {
    let src = r#"local vm = {
  step = function(self, n)
    return if n > 0 then n else 0
  end,
}
return vm:step(3)"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "a Luau if-expression inside a handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn refuses_a_handler_field_installed_from_an_unknown_value() {
    let src = r#"local step = nil
local vm = { step = step }
local out = vm:step(1)
return out"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a field with an unknown value was treated as a handler: {report:?}\n{code}"
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn expands_a_contiguous_handler_chain_built_by_assignment() {
    let src = r#"local vm = {}
function vm:step(n)
  return self:finish(n + 1)
end
function vm:finish(n)
  return n + 1
end
local out = vm:step(4)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 1,
        "the assignment-built chain was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(".step(") && !code.contains(".finish("),
        "a dispatch call survived:\n{code}"
    );
}

#[test]
fn refuses_a_handler_store_after_a_dispatch_site() {
    let src = r#"local vm = {}
vm.step = function(self, n)
  return n + 1
end
local first = vm:step(4)
vm.step = function(self, n)
  return n + 2
end
local second = vm:step(4)
return first + second"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a handler overwritten after a call site was expanded: {report:?}\n{code}"
    );
    assert!(code.contains(".step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_non_contiguous_handler_store() {
    let src = r#"local vm = {}
vm.a = function(self, n)
  return n + 1
end
if unknown_host then return 0 end
vm.b = function(self, n)
  return n + 2
end
return vm:b(4)"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a handler stored across another statement was expanded: {report:?}\n{code}"
    );
    assert!(code.contains(":b("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_computed_key_store_between_handlers() {
    let src = r#"local vm = {}
vm.step = function(self, n)
  return n + 1
end
local key = unknown_host or "other"
vm[key] = function(self, n)
  return 0
end
local out = vm:step(4)
return out"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a computed-key write did not drop the table: {report:?}\n{code}"
    );
    assert!(code.contains(".step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_goto_that_can_skip_handler_stores() {
    let src = r#"local vm = {}
if unknown_host then goto skip end
vm.step = function(self, n)
  return n + 1
end
::skip::
local out = vm:step(4)
return out"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a table whose stores a goto can skip was expanded: {report:?}\n{code}"
    );
    assert!(code.contains(".step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn expands_a_captured_handler_table() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local function run(n)
  return vm:step(n)
end
return run(4)"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(
        stats.sites > 0,
        "the captured handler table was not expanded: {} sites\n{code}",
        stats.sites
    );
    assert!(!code.contains(".step("), "the dispatch call survived:\n{code}");
    let original = run(src);
    let transformed = run_module(&module, src);
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "captured-table expansion changed behaviour:\n{code}"
    );
}

#[test]
fn refuses_a_captured_handler_table_after_debug_introspection() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local function run(n)
  return vm:step(n)
end
if unknown_host then debug.traceback() end
return run(4)"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        stats.sites, 0,
        "a captured table was expanded even though debug can rebind the upvalue: {} sites\n{code}",
        stats.sites
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_captured_handler_table_when_the_global_table_is_indexed() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local function run(n)
  return vm:step(n)
end
local hook = _G.debug
hook.setupvalue(run, 1, nil)
return run(4)"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        stats.sites, 0,
        "a captured table was expanded even though _G can reach debug: {} sites\n{code}",
        stats.sites
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_captured_handler_table_reassigned_in_the_closure() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local function run(n)
  vm = { step = function(self, n) return n + 2 end }
  return vm:step(n)
end
return run(4)"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        stats.sites, 0,
        "a captured table was tracked even though its upvalue is reassigned: {} sites\n{code}",
        stats.sites
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_a_captured_handler_table_when_the_environment_is_indexed() {
    let src = r#"local vm = {
  step = function(self, n)
    return n + 1
  end,
}
local function run(n)
  return vm:step(n)
end
local hook = _ENV.debug
hook.setupvalue(run, 1, nil)
return run(4)"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        stats.sites, 0,
        "a captured table was expanded even though _ENV can reach debug: {} sites\n{code}",
        stats.sites
    );
    assert!(code.contains(":step("), "the dispatch call was removed:\n{code}");
}

#[test]
fn refuses_to_seed_an_anonymous_table_when_the_environment_setmetatable_is_written() {
    let src = r#"_ENV.setmetatable = function(t, mt)
  return t
end
local out = setmetatable({
  init = function(self)
    return self:step(4)
  end,
  step = function(self, n)
    return n + 1
  end,
}, {}):init()
return out"#;
    let mut module = lower(src);
    let stats = baka_transform::vm_handler::run(&mut module);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        stats.sites, 0,
        "an anonymous table was seeded even though _ENV.setmetatable was replaced: {} sites\n{code}",
        stats.sites
    );
    assert!(code.contains(":step("), "the seeded call was removed:\n{code}");
}

#[test]
fn expands_a_captured_handler_that_writes_an_enclosing_local() {
    // The call site lives in a closure that captures the table and the state
    // but not the accumulator. The accumulator is still a visible ancestor
    // local, so the copied body may name it; the printer keeps the binding.
    let src = r#"local acc = 0
local state = 1
local vm = {
  step = function(self, n)
    acc = acc + 1
    state = 0
    return state
  end,
}
local function drive()
  while state ~= 0 do
    state = vm:step(state)
  end
end
drive()
return acc"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the captured handler was not expanded: {report:?}\n{code}"
    );
    assert!(!code.contains(":step("), "the dispatch call survived:\n{code}");
}

#[test]
fn drops_a_captured_handler_table_after_expansion() {
    // The loop closure was the only reader of the table. Once its dispatch
    // call is copied, the table and its handler bodies are dead; the stale
    // upvalue list must not keep the table marked as captured.
    let (code, report) = vm_handler(
        r#"local acc = 0
local state = 1
local vm = {
  step = function(self, n)
    acc = acc + 1
    state = 0
    return state
  end,
}
local function drive()
  while state ~= 0 do
    state = vm:step(state)
  end
end
drive()
return acc"#,
    );
    assert!(
        report.handler_sites > 0,
        "the captured handler was not expanded: {report:?}\n{code}"
    );
    assert!(!code.contains("vm"), "the dead dispatch table survived:\n{code}");
}

#[test]
fn expands_a_handler_that_reads_a_global() {
    let src = r#"local vm = {
  step = function(self)
    return host_value
  end,
}
return vm:step()"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the global handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn keeps_a_global_handler_under_a_lexical_environment() {
    // The handler reads the implicit environment, while the call site sits in
    // a scope whose `local _ENV` redirects every free name. Copying the body
    // would read `host_value` from the wrong table, so the call must stay.
    let src = r#"local vm = {
  step = function(self)
    return host_value
  end,
}
local out
local keep
do
  local _ENV = { host_value = 99 }
  out = vm:step()
  keep = _ENV
end
return out, keep"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a global handler was copied under a lexical _ENV: {report:?}\n{code}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed under a lexical _ENV:\n{code}"
    );
}

#[test]
fn refuses_a_site_whose_scope_shadows_a_handler_global() {
    let src = r#"local vm = {
  step = function(self, s)
    print(s)
    return s + 1
  end,
}
local print = function() end
local out = vm:step(1)
print(out)
return out"#;
    let (code, report) = vm_handler(src);
    assert_eq!(
        report.handler_sites, 0,
        "a shadowed global was inlined: {report:?}"
    );
    assert!(
        code.contains(":step("),
        "the dispatch call was removed:\n{code}"
    );
}

#[test]
fn expands_a_receiver_name_that_collides_with_a_handler_local() {
    let src = r#"local vm = {
  base = 10,
  step = function(self, s)
    local vm = 1
    return s + self.base + vm
  end,
}
local out = vm:step(1)
return out"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

#[test]
fn expands_returns_from_nested_branches() {
    let src = r#"local vm = {
  step = function(self, s)
    if s > 0 then
      return s, "positive"
    end
    return s, "other"
  end,
}
local a, b = vm:step(-2)
return a, b"#;
    let (code, report) = vm_handler(src);
    assert!(
        report.handler_sites > 0,
        "the handler was not expanded: {report:?}\n{code}"
    );
    assert!(
        !code.contains(":step("),
        "the dispatch call survived:\n{code}"
    );
}

// ---------------------------------------------------------------------------
// VM instruction lifting
// ---------------------------------------------------------------------------

fn check_lift(src: &str) -> (String, baka_transform::TransformReport) {
    let config = TransformConfig {
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let transformed = run_module(&module, src);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {:?}\nsource:\n{}\noutput:\n{}",
        report,
        src,
        code
    );
    (code, report)
}

#[test]
fn lifts_a_literal_bytecode_dispatch_loop() {
    // A two-instruction program: store 7 in register 2, then 9 in register 3.
    // The opcode stream, the counter and every selected arm are literal, so
    // the loop is straight-line code and the register reads fold.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2, 2, 3)
local regs = {}
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    regs[r] = 7
    pc = pc + 2
  elseif op == 2 then
    local r = string.byte(code, pc + 1)
    regs[r] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], pc"#,
    );
    assert!(report.lifted_vms > 0, "the loop was not lifted: {report:?}");
    assert!(
        report.lifted_instructions >= 2,
        "the instructions were not counted: {report:?}"
    );
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

/// Run only the VM-lift pass, so an earlier fold cannot hide its decision.
fn lift_only(src: &str) -> baka_transform::vm_lift::VmLiftStats {
    let mut module = lower(src);
    baka_transform::vm_lift::run(&mut module)
}

#[test]
fn lifts_a_dispatch_loop_over_a_literal_table_stream() {
    // The instruction stream is a literal constructor in the loop's own block.
    // Its portable length, the opcode and the operand reads all fold, so the
    // loop becomes the straight-line arms it executes without naming an
    // instruction set.
    let src = r#"local code = {1, 2, 2, 3}
local regs = {}
local pc = 1
while pc <= #code do
  local op = code[pc]
  if op == 1 then
    local r = code[pc + 1]
    regs[r] = 7
    pc = pc + 2
  elseif op == 2 then
    local r = code[pc + 1]
    regs[r] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], pc"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 1, "the table stream loop was not lifted: {stats:?}");
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(!code.contains("code["), "a stream read survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_over_a_written_stream_table() {
    // A field write anywhere can change a later stream read, so the map is not
    // fixed. The loop itself stays a clean dispatch shape: only the stream
    // proof rejects it.
    let src = r#"local code = {1, 2, 2, 3}
local regs = {}
code[1] = 9
local pc = 1
while pc <= #code do
  local op = code[pc]
  if op == 1 then
    regs[2] = 7
    pc = pc + 2
  elseif op == 2 then
    regs[3] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3]"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "a written stream was lifted: {stats:?}");
}

#[test]
fn refuses_a_dispatch_loop_over_an_aliased_stream_table() {
    // The alias is a second reference through which the table could be
    // rewritten, so every read stops being a fixed map.
    let src = r#"local code = {1, 2, 2, 3}
local alias = code
local regs = {}
local pc = 1
while pc <= #code do
  local op = code[pc]
  if op == 1 then
    regs[2] = 7
    pc = pc + 2
  elseif op == 2 then
    regs[3] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], alias[1]"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "an aliased stream was lifted: {stats:?}");
}

#[test]
fn refuses_a_stream_table_whose_length_is_not_portable() {
    // A hole makes `#code` implementation-defined, so the bound cannot fold
    // even though every value the loop reads is a literal.
    let src = r#"local code = {1, 2, nil, 3}
local regs = {}
local pc = 1
while pc <= #code do
  local op = code[pc]
  if op == 1 then
    regs[2] = 7
    pc = pc + 2
  elseif op == 2 then
    regs[3] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3]"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "a sparse stream was lifted: {stats:?}");
}

#[test]
fn refuses_a_stream_table_with_a_repeated_key() {
    // Lua leaves a repeated constructor key implementation-defined, so the map
    // does not name one portable value.
    let src = r#"local code = {[1] = 1, [2] = 2, [1] = 3}
local regs = {}
local pc = 1
while pc <= #code do
  local op = code[pc]
  if op == 1 then
    regs[2] = 7
    pc = pc + 1
  elseif op == 2 then
    regs[3] = 9
    pc = pc + 1
  else
    break
  end
end
return regs[2], regs[3]"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "a repeated constructor key was lifted: {stats:?}");
}

#[test]
fn lifts_a_dispatch_loop_over_a_nested_literal_stream() {
    // The instruction stream is a field of a constructor in the loop's own
    // block. Every table on the literal path is fixed, so a nested read is a
    // fixed map just like a top-level stream.
    let src = r#"local vm = { code = {1, 2, 2, 3}, tag = 7 }
local regs = {}
local pc = 1
while pc <= #vm.code do
  local op = vm.code[pc]
  if op == 1 then
    local r = vm.code[pc + 1]
    regs[r] = 7
    pc = pc + 2
  elseif op == 2 then
    local r = vm.code[pc + 1]
    regs[r] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], pc, vm.tag"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 1, "the nested stream loop was not lifted: {stats:?}");
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(
        !code.contains("vm.code["),
        "a nested stream read survived:\n{code}"
    );
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn lifts_a_dispatch_loop_over_a_nested_stream_built_by_flow() {
    // `tables` merges the straight-line constructor prefix in the first round;
    // the lifter then sees the same fixed nested map in the next one.
    let src = r#"local vm = {}
vm.code = {1, 2, 2, 3}
local regs = {}
local pc = 1
while pc <= #vm.code do
  local op = vm.code[pc]
  if op == 1 then
    regs[2] = 7
    pc = pc + 2
  elseif op == 2 then
    regs[3] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], pc"#;
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the flow-built stream was not lifted: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_over_an_escaped_nested_stream() {
    // The alias is a second reference through which the nested table could be
    // rewritten, so its cells stop being a fixed map.
    let src = r#"local vm = { code = {1, 2, 2, 3} }
local alias = vm.code
local pc = 1
while pc <= #vm.code do
  local op = vm.code[pc]
  if op == 1 then
    pc = pc + 2
  elseif op == 2 then
    pc = pc + 2
  else
    break
  end
end
return alias[1], pc"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "an escaped nested stream was lifted: {stats:?}");
}

#[test]
fn keeps_an_escaped_sibling_field_when_a_nested_stream_lifts() {
    // `other` escapes through the alias, so its value is unknown, but `code`
    // is a separate fixed constructor. The lift must leave `vm.other` as a
    // table read instead of folding the escaped field to nil.
    let src = r#"local vm = { code = {1, 2, 3}, other = {5, 6} }
local alias = vm.other
local regs = {}
local pc = 1
while pc <= #vm.code do
  local op = vm.code[pc]
  if op == 1 then
    regs[1] = vm.other
    pc = pc + 1
  elseif op == 2 then
    regs[2] = vm.other[2]
    pc = pc + 1
  else
    break
  end
end
return alias[2], regs[1][1], regs[2], pc"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 1, "the fixed stream was not lifted: {stats:?}");
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_nested_stream_when_the_root_is_read_with_a_computed_key() {
    // `vm[name]` may hand out the nested table itself, so an alias of it could
    // rewrite the stream behind the proof.
    let src = r#"local vm = { code = {1, 2, 2, 3} }
local name = "code"
local alias = vm[name]
local pc = 1
while pc <= #vm.code do
  local op = vm.code[pc]
  if op == 1 then
    pc = pc + 2
  elseif op == 2 then
    pc = pc + 2
  else
    break
  end
end
return alias[1], pc"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "a computed root read was lifted: {stats:?}");
}

#[test]
fn lifts_a_dispatch_loop_over_a_locally_decoded_stream() {
    // The opcode is not the stream element itself but a pure local decoder of
    // it. The decoder captures nothing and returns one closed expression, so
    // every iteration's opcode is a literal and the loop specialises.
    let src = r#"local function run(seed)
  local function dec(x) return (x * 7 + 3) % 4 end
  local enc = { 1, 2, 3, 2, 1 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    elseif op == 2 then
      acc = acc - 3
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 1, "the decoded stream was not lifted: {stats:?}");
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(
        !code.contains("dec(enc"),
        "the dropped read kept its decoder call:\n{code}"
    );
}

#[test]
fn lifts_a_decoder_that_captures_a_literal_key() {
    // A decoder commonly closes over the key. The cell has one write and that
    // write is a literal, so every call's value is exact.
    let src = r#"local function run(seed)
  local key = 3
  local function dec(x) return (x * 7 + key) % 4 end
  local enc = { 1, 2, 3, 2, 1 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    elseif op == 2 then
      acc = acc - 3
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 1,
        "a literal-capturing decoder was not folded: {stats:?}"
    );
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_decoder_whose_captured_key_is_reassigned() {
    // The key changes after the closure is created, so the captured cell is not
    // a constant and the opcode cannot be simulated.
    let src = r#"local function run(seed)
  local key = 3
  local function dec(x) return (x * 7 + key) % 4 end
  key = 5
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a reassigned captured key was folded: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_whose_captured_key_is_written_by_a_closure() {
    // The write lives in another closure, so a local scan of the loop or the
    // decoder body would miss it; only the module-wide single-write proof sees
    // that the cell is not constant.
    let src = r#"local function run(seed)
  local key = 3
  local function bump() key = 5 end
  local function dec(x) return (x * 7 + key) % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a closure-written captured key was folded: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_that_captures_a_table() {
    // A captured constructor is a table value, not a literal the constant
    // evaluator can substitute.
    let src = r#"local function run(seed)
  local key = { 3 }
  local function dec(x) return (x * 7 + key[1]) % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a captured table was folded: {stats:?}"
    );
}

#[test]
fn lifts_a_decoder_with_a_straight_line_local() {
    // A decoder usually declares an intermediate before returning it. The
    // declaration folds once the parameter is bound, so the call is exact.
    let src = r#"local function run(seed)
  local function dec(x)
    local y = x * 7 + 3
    return y % 4
  end
  local enc = { 1, 2, 3, 2, 1 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    elseif op == 2 then
      acc = acc - 3
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 1,
        "a straight-line decoder was not folded: {stats:?}"
    );
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_decoder_whose_declared_value_uses_a_library_call() {
    // The declaration goes through the same closed domain as the return.
    let src = r#"local function run(seed)
  local function dec(x)
    local y = math.floor(x * 7 + 3)
    return y % 4
  end
  local enc = { 1, 2, 3, 2, 1 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    elseif op == 2 then
      acc = acc - 3
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 1,
        "a library call in a decoder local was not folded: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_whose_declared_value_does_not_fold() {
    // The intermediate reads a global, so no single value describes the call.
    let src = r#"local function run(seed)
  local function dec(x)
    local y = offset + x
    return y % 4
  end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a decoder local that does not fold was evaluated: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_whose_declaration_yields_multiple_values() {
    // `string.byte("AB")` returns both bytes, so the trailing name would take
    // the second return rather than nil.
    let src = r#"local function run(seed)
  local function dec(x)
    local a, b = string.byte("AB")
    return x % 4
  end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a multi-valued decoder declaration was evaluated: {stats:?}"
    );
}

#[test]
fn lifts_a_decoded_stream_with_a_literal_second_argument() {
    // A decoder may take more than the element. Both arguments must fold, and
    // the parameter order is the call's own.
    let src = r#"local function run(seed)
  local function dec(x, k) return (x * 7 + k) % 4 end
  local enc = { 1, 2, 3, 2, 1 }
  local key = 3
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc], key)
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    elseif op == 2 then
      acc = acc - 3
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 1,
        "the two-argument decoder was not lifted: {stats:?}"
    );
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn keeps_a_decoder_call_inside_a_copied_arm() {
    // Only the opcode read is evaluated away. A decoder call in an arm body is
    // a real call: its argument folds, the call stays, and the differential run
    // must still agree.
    let src = r#"local function run()
  local function dec(x) return x % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, 0
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + dec(enc[pc + 1])
      pc = pc + 2
    elseif op == 2 then
      acc = acc - 1
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run()"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 1, "the loop was not lifted: {stats:?}");
    let (code, report) = check_lift(src);
    assert!(report.lifted_vms > 0, "the pipeline did not lift the loop: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    // The arm's call is real; the pipeline may inline it, so the differential
    // run is the authority on whether it was kept.
    assert!(
        code.contains("acc") || code.contains("return"),
        "the lifted arm was lost:\n{code}"
    );
}

#[test]
fn refuses_a_decoder_that_captures_a_dynamic_local() {
    // A captured cell whose value is not a proven literal could change, so the
    // body is not a closed expression and the opcode is not proven.
    let src = r#"local function run(seed)
  local factor = seed + 1
  local function dec(x) return (x * factor + 3) % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "a dynamic capture was evaluated: {stats:?}");
}

#[test]
fn refuses_a_decoder_with_a_non_local_statement() {
    // Only declarations are straight-line setup; a store would let the body
    // depend on state outside the proven bindings.
    let src = r#"local function run(seed)
  local function dec(x)
    local y = x + 1
    y = y + 1
    return y % 4
  end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a decoder with a store was evaluated: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_that_reads_an_unknown_global() {
    // `offset` is not a proven literal or library value, so the body is not in
    // the constant evaluator's closed domain.
    let src = r#"local function run(seed)
  local function dec(x) return (x + offset) % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(stats.loops, 0, "an open decoder body was evaluated: {stats:?}");
}

#[test]
fn refuses_a_decoder_that_is_reassigned() {
    // A second write can install another function, so the call site no longer
    // denotes the closure whose body the lifter folded.
    let src = r#"local function run(seed)
  local dec = function(x) return x % 4 end
  dec = function(_x) return 1 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(enc[pc])
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a reassigned decoder was evaluated: {stats:?}"
    );
}

#[test]
fn refuses_a_decoder_call_whose_argument_is_not_literal() {
    // The seed is a parameter of the enclosing function, so the opcode changes
    // with the call and no single trace describes the loop.
    let src = r#"local function run(seed)
  local function dec(x) return x % 4 end
  local enc = { 1, 2, 3 }
  local pc, acc = 1, seed
  while pc <= #enc do
    local op = dec(seed)
    if op == 1 then
      acc = acc + 10
      pc = pc + 1
    else
      break
    end
  end
  return acc
end
return run(7)"#;
    let stats = lift_only(src);
    assert_eq!(
        stats.loops, 0,
        "a dynamic decoder argument was evaluated: {stats:?}"
    );
}
#[test]
fn lifts_range_dispatch_with_an_else_arm() {
    // Range conditions (`op <= 10`) and a final else arm are evaluated the
    // same way; the interpreter state after four instructions is literal.
    let (code, report) = check_lift(
        r#"local code = string.char(20, 1, 33, 2)
local acc = 0
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op <= 10 then
    acc = acc + op
    pc = pc + 1
  elseif op <= 30 then
    acc = acc * 2
    pc = pc + 1
  else
    acc = acc - 1
    pc = pc + 1
  end
end
return acc"#,
    );
    assert!(report.lifted_vms > 0, "the range loop was not lifted: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("2"), "the accumulated value was lost:\n{code}");
}

#[test]
fn lifts_an_arm_that_returns_from_the_function() {
    // The highest opcode is a HALT arm: selecting it ends the function. The
    // copy keeps the return and drops every later iteration.
    let (code, report) = check_lift(
        r#"local code = string.char(2)
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    return "halted"
  end
end
return "done""#,
    );
    assert!(report.lifted_vms > 0, "the halt loop was not lifted: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("halted"), "the halt arm was lost:\n{code}");
}

#[test]
fn lifts_a_loop_that_never_runs() {
    // The condition is false at entry, so only the pure condition evaluation
    // is removed and the counter keeps its initial value.
    let (code, report) = check_lift(
        r#"local code = "abc"
local pc = 10
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert!(report.lifted_vms > 0, "the empty loop was not removed: {report:?}");
    assert_eq!(report.lifted_instructions, 0, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_loop_whose_opcode_read_is_not_literal() {
    // Two-byte string.byte returns two values, so the assigned first value is
    // not a proven literal (const_eval refuses a multi-byte read), and the
    // arm can never be selected statically.
    let (code, report) = check_lift(
        r#"local code = "abc"
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc, pc + 1)
  if op == 97 then
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "an unproven opcode was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_an_arm_that_writes_the_counter_twice() {
    // Two advances in one arm mean the loop has an internal counter write the
    // simulation does not model; the whole loop stays.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 1)
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a double advance was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_in_a_module_that_loads_code() {
    // A loaded chunk can replace a library member behind a string the pass
    // cannot read, so no folded read in the module is trustworthy.
    let (code, report) = check_lift(
        r#"local compile = load
local code = string.char(1)
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return type(compile), pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a loop beside dynamic code was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_over_a_reassigned_captured_stream() {
    // A closure in the arm writes the stream. The write is syntactic and
    // module-wide, so the captured local is not a single-write literal and
    // the stream cannot be folded.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local box = {}
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    box[1] = function()
      code = code .. "x"
      return code
    end
    pc = pc + 1
  else
    break
  end
end
return box[1](), pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a reassigned captured stream was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_table_cell_dispatch_loop() {
    // The program counter lives in a literal table cell; the loop body copies
    // it to a local and every arm advances the cell. The stream, the counter
    // and every selected arm are literal, so the loop is straight-line code.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 2, 9)
local regs = {}
local st = { 1 }
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    regs[r] = 7
    st[1] = pc + 2
  elseif op == 2 then
    local r = string.byte(code, pc + 1)
    regs[r] = 9
    st[1] = pc + 2
  else
    break
  end
end
return regs[7], regs[9], st[1]"#,
    );
    assert!(report.lifted_vms > 0, "the cell loop was not lifted: {report:?}");
    assert!(
        report.lifted_instructions >= 2,
        "the instructions were not counted: {report:?}"
    );
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_keyed_table_cell_counter() {
    // The cell comes from an explicit constructor key instead of a positional
    // entry, and the loop ends through a false condition rather than break.
    let (code, report) = check_lift(
        r#"local code = string.char(2)
local st = { [1] = 1 }
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 2 then
    st[1] = pc + 1
  else
    break
  end
end
return st[1]"#,
    );
    assert!(report.lifted_vms > 0, "the keyed cell loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 1, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_named_table_cell_counter() {
    // A named field is a literal string key; the table model normalizes both
    // spellings, so the same proof applies.
    let (code, report) = check_lift(
        r#"local code = string.char(3, 3)
local st = { pc = 1 }
while st.pc <= #code do
  local pc = st.pc
  local op = string.byte(code, pc)
  if op == 3 then
    st.pc = pc + 1
  else
    break
  end
end
return st.pc"#,
    );
    assert!(report.lifted_vms > 0, "the named cell loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_table_cell_loop_with_an_error_fallback() {
    // The else is an error call, not a clean arm, so it is left out of the
    // simulation. Every opcode in the stream has a branch, so the fallback is
    // never reached and the counts still balance; the loop is lifted.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local st = { 1 }
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    st[1] = pc + 1
  else
    error("bad opcode")
  end
end
return st[1]"#,
    );
    assert!(
        report.lifted_vms > 0,
        "the error-fallback cell loop was not lifted: {report:?}"
    );
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_table_cell_written_outside_the_loop() {
    // A store before the loop moves the counter without an advance the pass
    // reproduces, so the constructor value is not the entry value.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 1, 1)
local st = { 1 }
st[1] = 2
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    st[1] = pc + 1
  else
    break
  end
end
return st[1]"#,
    );
    assert_eq!(report.lifted_vms, 0, "an outside store was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_table_cell_counter_whose_table_escapes() {
    // Keeping the table in another binding lets code the pass cannot follow
    // write the cell without an advance it reproduces.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local st = { 1 }
local keep = st
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    st[1] = pc + 1
  else
    break
  end
end
return keep[1]"#,
    );
    assert_eq!(report.lifted_vms, 0, "an escaping cell table was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_table_cell_counter_with_two_advances() {
    // Two stores to the cell in one arm mean the simulation does not describe
    // the loop; the whole loop stays.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 1)
local st = { 1 }
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    st[1] = pc + 1
    st[1] = pc + 1
  else
    break
  end
end
return st[1]"#,
    );
    assert_eq!(report.lifted_vms, 0, "a double cell advance was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_table_cell_counter_read_with_a_computed_key() {
    // st[pc] is the same cell at runtime, but the key is not a literal the
    // proof can name; the table could be reached through an index the pass
    // does not model.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local st = { 1 }
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    local seen = st[pc]
    st[1] = pc + 1
  else
    break
  end
end
return #code"#,
    );
    assert_eq!(report.lifted_vms, 0, "a computed cell key was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_table_cell_counter_captured_by_a_closure() {
    // The closure can observe and eventually change the cell through its
    // upvalue, so the literal proof does not hold.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local st = { 1 }
local peek = function() return st[1] end
while st[1] <= #code do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    st[1] = pc + 1
  else
    break
  end
end
return peek(), #code"#,
    );
    assert_eq!(report.lifted_vms, 0, "a captured cell table was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_luau_dispatch_loop_with_a_number_counter() {
    // Luau has one number type, so the literal counter is an integral double.
    // It is the same closed simulation as the Lua integer counter.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 1, 9)
local regs = {}
local pc: number = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    regs[r] = 7
    pc = pc + 2
  else
    break
  end
end
return regs[7], regs[9], pc"#,
    );
    assert!(report.lifted_vms > 0, "the Luau loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_in_a_function_with_a_goto() {
    // A reachable goto means the textual order is not the execution order: the
    // nearest preceding store to pc is 'pc = 100', but when flag is true the
    // jump runs the loop with the value 1. Lifting from the textual store would
    // execute zero iterations. The print makes the helper impure, so the two
    // call sites are not evaluated away and the jump is still present when the
    // loop is considered.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local function run(flag)
  local pc = 1
  if flag then goto skip end
  pc = 100
  ::skip::
  while pc <= #code do
    local op = string.byte(code, pc)
    if op == 1 then
      pc = pc + 5
    else
      break
    end
  end
  print("run", pc)
  return pc
end
return run(true), run(false)"#,
    );
    assert_eq!(report.lifted_vms, 0, "a goto loop was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_dispatch_loop_in_a_module_that_indexes_the_global_table() {
    // _G.load and _G.getmetatable reach the same dynamic environment a direct
    // name does; the index must disqualify the literals just like the name.
    let (code, report) = check_lift(
        r#"local loader = _G["load"]
local code = string.char(1)
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return type(loader), pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "an indexed _G loop was lifted: {report:?}");
    let _ = code;
}

#[test]
fn refuses_a_dispatch_loop_in_a_module_that_requires_a_library() {
    // The sandbox cannot see what require returns, so a module that uses it
    // has no pristine library facts and no literal dispatch.
    let (code, report) = check_lift(
        r#"local string_lib = require("string")
local code = string.char(1)
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return string_lib, pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a require loop was lifted: {report:?}");
    let _ = code;
}

#[test]
fn lifts_a_guarded_dispatch_loop() {
    // 'while true do if pc > #code then break end ... end' tests the same
    // counter condition before every iteration as a condition-first loop.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2, 2, 3)
local regs = {}
local pc = 1
while true do
  if pc > #code then break end
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    regs[r] = 7
    pc = pc + 2
  elseif op == 2 then
    local r = string.byte(code, pc + 1)
    regs[r] = 9
    pc = pc + 2
  else
    break
  end
end
return regs[2], regs[3], pc"#,
    );
    assert!(report.lifted_vms > 0, "the guarded loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_guarded_table_cell_dispatch_loop() {
    // The guarded form composes with the confined-cell counter: the guard names
    // the cell, and the body copies it before the read.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 2, 9)
local regs = {}
local st = { 1 }
while true do
  if st[1] > #code then break end
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 1 then
    local r = string.byte(code, pc + 1)
    regs[r] = 7
    st[1] = pc + 2
  elseif op == 2 then
    local r = string.byte(code, pc + 1)
    regs[r] = 9
    st[1] = pc + 2
  else
    break
  end
end
return regs[7], regs[9], st[1]"#,
    );
    assert!(report.lifted_vms > 0, "the guarded cell loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_handler_table_dispatch_loop() {
    // The arm is selected through a literal handler table, not an if chain.
    // The opcode, the selected handler and its returned next counter are all
    // literal, so the loop becomes straight-line code.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 2, 9)
local regs = {}
local ops = {}
ops[1] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[r] = 7
  return pc + 2
end
ops[2] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[r] = 9
  return pc + 2
end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[7], regs[9], pc"#,
    );
    assert!(report.lifted_vms > 0, "the handler loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn lifts_a_handler_table_loop_that_repeats_one_handler() {
    // The same handler is selected three times. Its local must be re-bound in
    // every emitted copy, otherwise the three register values collapse into
    // one when a later pass folds the declaration.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 1, 8, 1, 9)
local regs = {}
local ops = {}
ops[1] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[pc] = r
  return pc + 2
end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[1], regs[3], regs[5], pc"#,
    );
    assert!(report.lifted_vms > 0, "the repeated handler loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 3, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains('7') && code.contains('8') && code.contains('9'), "the per-iteration values were lost:\n{code}");
}

#[test]
fn lifts_a_constructor_handler_table_loop() {
    // The handlers live in the constructor itself instead of consecutive
    // stores; the same dispatch proof applies.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 3)
local regs = {}
local ops = {
  [1] = function(pc)
    regs[string.byte(code, pc + 1)] = 5
    return pc + 2
  end,
}
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then break end
  pc = handler(pc)
end
return regs[3], pc"#,
    );
    assert!(report.lifted_vms > 0, "the constructor loop was not lifted: {report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains('5'), "the handler body was lost:\n{code}");
}

#[test]
fn lifts_a_counter_advance_through_a_decoder() {
    // The advance is decoded: every arm ends in the same call, so the next
    // counter is the literal the decoder computes for this iteration.
    let (code, report) = check_lift(
        r#"local function inc(x) return x + 1 end
local enc = {1, 2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = enc[pc]
  if op == 1 then
    acc = acc + 10
    pc = inc(pc)
  elseif op == 2 then
    acc = acc + 1
    pc = inc(pc)
  else
    break
  end
end
return acc, pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a decoded counter advance was not lifted: {report:?}"
    );
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_stream_decoded_by_a_looping_function() {
    // The decoder body is a loop whose trip count depends on the argument, so
    // the unroller cannot turn it into straight-line code. The sandbox proof
    // accepts it because it only reads its argument and writes its own locals,
    // and every element folds to the opcode it selects.
    let (code, report) = check_lift(
        r#"local function dec(x)
  local y = 0
  local i = 1
  while i <= x do
    y = y + 1
    i = i + 1
  end
  return y
end
local enc = {1, 2, 3, 4}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 1 then
    acc = acc + 10
    pc = pc + 1
  elseif op == 2 then
    acc = acc + 1
    pc = pc + 1
  else
    acc = acc + 100
    break
  end
end
return acc, pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a looping decoder was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 3, "{report:?}");
    assert!(
        code.contains("111"),
        "the folded accumulator was lost:\n{code}"
    );
}

#[test]
fn lifts_a_stream_decoded_by_a_loop_that_builds_a_table() {
    // The decoder builds a byte list in a local table and concatenates it. The
    // sandbox proof allows the index store because every write of the root is a
    // constructor, and the concatenation is a deterministic library call.
    let (code, report) = check_lift(
        r#"local function dec(x)
  local out = {}
  for i = 1, x do
    out[#out + 1] = "a"
  end
  return #table.concat(out)
end
local enc = {1, 2, 3, 4}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 1 then
    acc = acc + 10
    pc = pc + 1
  elseif op == 2 then
    acc = acc + 1
    pc = pc + 1
  else
    acc = acc + 100
    break
  end
end
return acc, pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a table-building decoder was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 3, "{report:?}");
    assert!(
        code.contains("111"),
        "the folded accumulator was lost:\n{code}"
    );
}

#[test]
fn lifts_a_stream_decoded_by_a_loop_over_a_captured_literal() {
    // The loop bound is a captured cell whose only write is a literal, so the
    // sandbox binds it and the call is still a function of its argument.
    let (code, report) = check_lift(
        r#"local key = 5
local function dec(x)
  local y = x
  while y < key do
    y = y + 1
  end
  return y
end
local enc = {1, 2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 5 then
    acc = acc + 10
    pc = pc + 1
  else
    break
  end
end
return acc, pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a looping decoder with a literal capture was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(code.contains("20"), "the folded accumulator was lost:\n{code}");
}

#[test]
fn refuses_a_decoder_that_mutates_a_local_table_through_a_library() {
    // table.insert is a mutator, so the sandbox cannot prove the body leaves
    // only state it built; the loop must stay as written.
    let (code, report) = check_lift(
        r#"local function dec(x)
  local out = {}
  table.insert(out, x)
  return #out + x
end
local enc = {1, 2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 1 then
    acc = acc + 10
    pc = pc + 1
  else
    break
  end
end
return acc, pc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a mutating decoder was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the dispatch loop was removed:\n{code}");
}

#[test]
fn refuses_a_decoder_that_reads_an_unknown_global() {
    // The sandbox starts with stock globals, so SEED would read nil there while
    // the real program has 1. The proof must refuse instead of folding.
    let (code, report) = check_lift(
        r#"SEED = 1
local function dec(x)
  local y = x + SEED
  return y
end
local enc = {1, 2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 2 then
    acc = acc + 10
    pc = pc + 1
  else
    break
  end
end
return acc, pc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a decoder reading a program global was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the dispatch loop was removed:\n{code}");
}

#[test]
fn refuses_a_multi_value_decoder() {
    // A decoder that returns two values could only be substituted in a
    // single-value position; the call site is not known, so the fold refuses.
    let (code, report) = check_lift(
        r#"local function dec(x)
  local y = x + 1
  return x, y
end
local enc = {1, 2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = dec(enc[pc])
  if op == 1 then
    acc = acc + 10
    pc = pc + 1
  else
    break
  end
end
return acc, pc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a multi-value decoder was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the dispatch loop was removed:\n{code}");
}

#[test]
fn lifts_a_handler_key_decoded_by_a_looping_function() {
    // Form 1 of the handler dispatch selects the handler through a decoded
    // key. Both the read and every synthesized `key == opcode` condition must
    // fold the sandboxed decoder, otherwise no arm is selected.
    let (code, report) = check_lift(
        r#"local function dec(x)
  local i = 0
  local y = x
  while i < 2 do
    i = i + 1
    y = y + 1
  end
  return y
end
local code = string.char(0, 1)
local regs = {}
local ops = {}
ops[2] = function(pc)
  regs[1] = 7
  return pc + 1
end
ops[3] = function(pc)
  regs[2] = 9
  return pc + 1
end
local pc = 1
while pc <= #code do
  local handler = ops[dec(string.byte(code, pc))]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[1], regs[2], pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a decoded handler key was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(
        code.contains("7") && code.contains("9"),
        "the copied arms were lost:\n{code}"
    );
}

#[test]
fn refuses_a_decoder_that_returns_several_values() {
    // The decoder's return expression is a call, so it can yield more than one
    // value. When the decoder call is the last argument of the probe, its extra
    // returns change the enclosing expression; substituting only the first
    // value would compute a different opcode, so the lift must not fold it.
    let (code, report) = check_lift(
        r#"local function dec(x)
  return string.byte("ab", 1, x)
end
local enc = {2}
local pc, acc = 1, 0
while pc <= #enc do
  local op = string.char(dec(enc[pc]))
  if #op == 2 then
    acc = acc + 10
  else
    acc = acc + 100
  end
  pc = pc + 1
end
return acc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a multi-value decoder was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the dispatch loop was removed:\n{code}");
}

#[test]
fn lifts_a_handler_table_loop_with_a_cell_counter() {
    // A handler dispatch with the program counter kept in one cell of a
    // confined table: the cell is copied to a loop-local and the one textual
    // advance writes it back, while two handlers each become an arm.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 2, 8)
local regs = {}
local st = { 1 }
local ops = {}
ops[1] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[r] = 7
  return pc + 2
end
ops[2] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[r] = 8
  return pc + 2
end
while st[1] <= #code do
  local pc = st[1]
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  st[1] = handler(st[1])
end
return regs[7], regs[8], st[1]"#,
    );
    assert!(report.lifted_vms > 0, "the cell handler loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("8"), "the handler bodies were lost:\n{code}");
}

#[test]
fn refuses_a_handler_table_that_is_reassigned() {
    // A whole-table reassignment is a second construction, even though it is
    // not an expression occurrence, so the map proven at the loop would be
    // stale.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local ops = { [1] = function(pc) return pc + 1 end }
ops = { [1] = function(pc) return pc + 2 end }
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a reassigned table was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_handler_table_that_escapes() {
    // Another binding keeps the table reachable, so a later write could change
    // the handler that a simulated opcode selects.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local ops = {}
ops[1] = function(pc) return pc + 1 end
local alias = ops
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return pc, alias[1] ~= nil"#,
    );
    assert_eq!(report.lifted_vms, 0, "an escaping handler table was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_handler_that_writes_its_counter_parameter() {
    // The returned value is the only counter update the simulation models; a
    // handler that also writes its parameter has a second one.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local ops = {}
ops[1] = function(pc)
  pc = pc + 10
  return pc
end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a self-writing handler was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_handler_whose_result_is_not_literal() {
    // The handler returns a live register value, so the next counter depends on
    // state the pass does not model and the loop must stay.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local regs = { 1 }
local ops = {}
ops[1] = function(pc) return regs[1] end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a dynamic result was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_handler_that_returns_a_local_literal() {
    // The handler advances through a temporary. The returned local has one
    // declaration, so the terminal value still folds to a literal.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7)
local regs = {}
local ops = {}
ops[1] = function(pc)
  local r = string.byte(code, pc + 1)
  regs[r] = 7
  local npc = pc + 2
  return npc
end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[7], pc"#,
    );
    assert!(report.lifted_vms > 0, "the aliased handler was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 1, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains('7'), "the handler body was lost:\n{code}");
}

#[test]
fn lifts_a_form_two_handler_table_loop() {
    // The opcode is read into its own local first and the handler is looked
    // up in a constructor table keyed by that local.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 7, 2, 9)
local regs = {}
local ops = {
  [1] = function(pc)
    regs[string.byte(code, pc + 1)] = 7
    return pc + 2
  end,
  [2] = function(pc)
    regs[string.byte(code, pc + 1)] = 9
    return pc + 2
  end,
}
local pc = 1
while pc <= #code do
  local op = string.byte(code, pc)
  local handler = ops[op]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[7], regs[9], pc"#,
    );
    assert!(report.lifted_vms > 0, "the form-two handler loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn lifts_a_handler_table_loop_through_a_decoded_key() {
    // The handler lookup itself is decoded: the synthesized condition compares
    // dec(element) with the literal key, so the condition must fold the call.
    let (code, report) = check_lift(
        r#"local code = string.char(2, 7, 3, 9)
local regs = {}
local function dec(x) return x - 1 end
local ops = {}
ops[1] = function(pc)
  regs[string.byte(code, pc + 1)] = 7
  return pc + 2
end
ops[2] = function(pc)
  regs[string.byte(code, pc + 1)] = 9
  return pc + 2
end
local pc = 1
while pc <= #code do
  local handler = ops[dec(string.byte(code, pc))]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return regs[7], regs[9], pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a decoded handler key was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
    assert!(code.contains("7") && code.contains("9"), "the arms were lost:\n{code}");
}

#[test]
fn refuses_a_handler_table_with_a_repeated_constructor_key() {
    // Lua leaves the final value of a repeated constructor key
    // implementation-defined, so the map is not proven and the loop stays.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local ops = {
  [1] = function(pc) return pc + 1 end,
  [1] = function(pc) return pc + 2 end,
}
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then error("bad opcode") end
  pc = handler(pc)
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a repeated constructor key was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_handler_table_with_a_missing_opcode() {
    // The stream selects an opcode the map does not define. The guard would
    // have aborted the original loop, so the lift must keep it.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 9)
local ops = { [1] = function(pc) return pc + 1 end }
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then break end
  pc = handler(pc)
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a missing opcode was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_handler_that_writes_a_shadowed_captured_local() {
    // The handler writes the outer local "value", but a later local of the
    // same name shadows it at the loop. The shadowing value is a global read,
    // so constant propagation cannot eliminate the second binding before the
    // lift. The copied body must not resolve the write to the wrong binding,
    // so the loop stays.
    let (code, report) = check_lift(
        r#"local value = 0
local code = string.char(1)
local ops = {}
ops[1] = function(pc)
  value = 5
  return pc + 1
end
local value = arg and 9 or 8
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then break end
  pc = handler(pc)
end
return pc, value"#,
    );
    assert_eq!(report.lifted_vms, 0, "a shadowed captured write was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_handler_that_writes_a_visible_upvalue() {
    // The opposite side of the visibility rule: the handler writes a captured
    // local the loop can see under the same name, so the copied statement
    // resolves to the binding the original closure wrote.
    let (code, report) = check_lift(
        r#"local count = 0
local code = string.char(1)
local ops = {}
ops[1] = function(pc)
  count = count + 1
  return pc + 1
end
local pc = 1
while pc <= #code do
  local handler = ops[string.byte(code, pc)]
  if not handler then break end
  pc = handler(pc)
end
return count, pc"#,
    );
    assert!(report.lifted_vms > 0, "the visible upvalue write was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 1, "{report:?}");
    assert!(!code.contains("while"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_guarded_loop_whose_guard_is_not_first() {
    // The read runs before the bound test, so the loop can read past the end
    // of the stream; it is not the condition-first loop the proof covers.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local pc = 1
while true do
  local op = string.byte(code, pc)
  if pc > #code then break end
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a reordered guard loop was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_guarded_loop_that_returns_from_the_guard() {
    // A guard that returns leaves the enclosing function, not the loop, so the
    // lifted code keeps the same `return` after the copied arms and the
    // statements after the loop stop running exactly as before.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local pc = 1
while true do
  if pc > #code then return "done" end
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a returning guard loop was not lifted: {report:?}"
    );
    assert!(
        !code.contains("while"),
        "the guard loop was not rewritten:\n{code}"
    );
    assert!(
        code.contains("done"),
        "the exit return was lost:\n{code}"
    );
}

#[test]
fn lifts_a_loop_whose_exit_arm_returns() {
    // 'while true do if pc <= #code then <body> else return end end' chooses
    // between the body and the exit. The body runs while the counter is in
    // range and the exit arm returns the value the lifted tail must keep.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2)
local function run()
  local regs = {}
  local pc = 1
  while true do
    if pc <= #code then
      local op = string.byte(code, pc)
      if op == 1 then
        regs[1] = 7
        pc = pc + 1
      elseif op == 2 then
        regs[2] = 9
        pc = pc + 1
      else
        return "bad opcode"
      end
    else
      return regs[1] + regs[2], pc
    end
  end
end
return run()"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a loop with a returning exit arm was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the loop survived:\n{code}");
}

#[test]
fn lifts_a_loop_whose_then_arm_returns() {
    // The mirrored choice: 'if <exit> then return else <body> end' runs the
    // body while the exit test is false. This counter decreases, so its bound
    // is the '>' orientation the loop proof walks in the other direction.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 1)
local function run()
  local regs = {}
  local step = 2
  while true do
    if step <= 0 then
      return regs[1], regs[2], step
    else
      local op = string.byte(code, step)
      if op == 1 then
        regs[1] = 10
        step = step - 1
      else
        return "bad opcode", step
      end
    end
  end
end
return run()"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a loop whose then arm returns was not lifted: {report:?}"
    );
    // The dispatcher trace can also follow this loop once a returning side is
    // accepted, but the instruction lift proves the decoded stream and copies
    // only the executed arms, so it must claim the loop first.
    assert_eq!(report.unflattened_dispatchers, 0, "{report:?}");
    assert_eq!(report.lifted_instructions, 2, "{report:?}");
    assert!(!code.contains("while"), "the loop survived:\n{code}");
}

#[test]
fn lifts_a_loop_whose_exit_arm_breaks() {
    // A 'break' exit belongs to the loop: the copied arms fall through to the
    // statements after the loop, so no trailing statement is emitted and the
    // statements after the loop still run.
    let (code, report) = check_lift(
        r#"local code = string.char(5)
local function run()
  local seen = 0
  local pc = 1
  while true do
    if pc <= #code then
      local op = string.byte(code, pc)
      if op == 5 then
        seen = op
        pc = pc + 1
      else
        break
      end
    else
      break
    end
  end
  return seen, pc
end
return run()"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a loop with a breaking exit arm was not lifted: {report:?}"
    );
    assert!(!code.contains("while"), "the loop survived:\n{code}");
}

#[test]
fn lifts_a_loop_whose_arm_returns() {
    // An arm that returns ends the function on that iteration, so the loop
    // always returns and the statements after it are unreachable: the lift
    // drops them, because a `return` must be the last statement of its block.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2)
local function run()
  local seen = 0
  local pc = 1
  while pc <= #code do
    local op = string.byte(code, pc)
    if op == 1 then
      seen = 1
      pc = pc + 1
    else
      return "stop", pc
    end
  end
  return seen, pc
end
return run()"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a loop with a returning arm was not lifted: {report:?}"
    );
    assert!(!code.contains("while"), "the loop survived:\n{code}");
    assert!(code.contains("stop"), "the returning arm was lost:\n{code}");
}

#[test]
fn refuses_a_loop_whose_exit_arm_has_a_side_effect() {
    // The exit arm must be exactly the jump. A statement before it would run
    // once per refused iteration in the lift, which the original never does.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local pc = 1
local extra = 0
while true do
  if pc <= #code then
    local op = string.byte(code, pc)
    if op == 1 then
      pc = pc + 1
    else
      break
    end
  else
    extra = extra + 1
    return extra
  end
end
return pc, extra"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a loop with a side-effecting exit arm was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_guarded_loop_with_a_compound_exit() {
    // Only a direct comparison can be negated into a counter condition; an
    // 'or' guard is not the same test as a plain loop condition.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local pc = 1
while true do
  if pc > #code or pc > 100 then break end
  local op = string.byte(code, pc)
  if op == 1 then
    pc = pc + 1
  else
    break
  end
end
return pc"#,
    );
    assert_eq!(report.lifted_vms, 0, "a compound guard loop was lifted: {report:?}");
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_range_tree_that_returns_from_a_leaf() {
    // A hand-optimised interpreter tests the opcode in a binary range tree and
    // pays for the counter advance once, after the dispatch. The loop has no
    // bound of its own: one leaf returns, every other leaf falls through to
    // the shared advance, and the trace ends at that return.
    let (code, report) = check_lift(
        r#"local code = string.char(65, 66, 67, 68, 69)
local acc = 0
local pc = 1
while true do
  local op = string.byte(code, pc)
  if op >= 68 then
    if op == 68 then
      return acc, pc
    else
      acc = acc + 1000
    end
  else
    if op == 66 then
      acc = acc + 10
    else
      acc = acc + 1
    end
  end
  pc = pc + 1
end"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a range-tree loop with a shared tail was not lifted: {report:?}"
    );
    assert_eq!(
        report.lifted_instructions, 4,
        "the lift did not walk every instruction: {report:?}"
    );
    assert!(!code.contains("while"), "the loop survived:\n{code}");
    assert!(
        code.contains("return"),
        "the returning leaf was lost:\n{code}"
    );
}

#[test]
fn lifts_a_dispatch_condition_through_a_decoder() {
    // The dispatch tree tests a decoded element instead of the raw opcode.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2, 3)
local function dec(x) return x * 10 end
local acc = 0
local pc = 1
while true do
  local op = string.byte(code, pc)
  if dec(op) == 30 then
    return acc, pc
  elseif dec(op) == 10 then
    acc = acc + 5
  else
    acc = acc + 7
  end
  pc = pc + 1
end"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a decoded dispatch condition was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 3, "{report:?}");
    assert!(!code.contains("while"), "the loop survived:\n{code}");
}

#[test]
fn lifts_a_cell_counter_that_returns_from_a_leaf() {
    // The same shared advance with the counter in one literal-key cell of a
    // local table. The body starts by copying the cell for the iteration, the
    // dispatch chooses work or the return, and the tail stores the next value.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2, 3)
local st = { 1 }
local acc = 0
while true do
  local pc = st[1]
  local op = string.byte(code, pc)
  if op == 3 then
    return acc, pc
  elseif op == 1 then
    acc = acc + 5
  else
    acc = acc + 7
  end
  st[1] = pc + 1
end"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a cell-counter loop with a shared tail was not lifted: {report:?}"
    );
    assert_eq!(
        report.lifted_instructions, 3,
        "the lift did not walk every instruction: {report:?}"
    );
    assert!(!code.contains("while"), "the loop survived:\n{code}");
}

#[test]
fn refuses_a_tail_loop_whose_leaf_rewrites_the_stream() {
    // The shared advance may not run beside a statement that rebinds the stream
    // the read is decoded from: every later opcode would be different from the
    // one the trace simulated.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2)
local pc = 1
while true do
  local op = string.byte(code, pc)
  if op == 2 then
    return pc
  end
  code = string.char(2)
  pc = pc + 1
end"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a tail loop that rewrites its stream was lifted: {report:?}"
    );
    assert!(code.contains("while"), "the loop was rewritten:\n{code}");
}

#[test]
fn lifts_a_repeat_dispatcher_whose_first_iteration_is_in_range() {
    // A repeat loop tests its exit after the body, so the lift negates the test
    // and simulates a condition-first loop. The initial counter is in the
    // continuation range, so the first body run the trace emits is the run the
    // original performs.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2, 3)
local acc = 0
local pc = 1
repeat
  local op = string.byte(code, pc)
  if op == 1 then
    acc = acc + 10
    pc = pc + 1
  elseif op == 2 then
    acc = acc + 20
    pc = pc + 1
  else
    acc = acc + 30
    pc = pc + 1
  end
until pc > #code
return acc"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a repeat dispatcher was not lifted: {report:?}"
    );
    assert_eq!(
        report.lifted_instructions, 3,
        "the lift did not walk every instruction: {report:?}"
    );
    assert!(!code.contains("repeat"), "the loop survived:\n{code}");
}

#[test]
fn refuses_a_repeat_whose_first_iteration_is_out_of_range() {
    // The exit test already holds when the loop is entered, so the body runs
    // exactly once. A condition-first trace would emit no iteration, so the
    // loop must stay: negating the test is only sound when the first run is
    // provably in range.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 2)
local acc = 0
local pc = 9
repeat
  local op = string.byte(code, 1)
  acc = acc + op
  pc = pc + 1
until pc > #code
return acc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a repeat entered outside its range was lifted: {report:?}\n{code}"
    );
}

#[test]
fn lifts_a_numeric_for_dispatch_loop() {
    // A `for pc = 1, #code do` interpreter states its advance implicitly: the
    // loop variable is re-bound by the runtime on every iteration and is not
    // visible after the loop. The lift simulates the same sequence and emits
    // the selected arms without an advance. The call keeps the unroller at its
    // small budget so the trace, not an expansion, is what removes the loop.
    let (code, report) = check_lift(
        r#"local code = string.char(1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1)
local n = 0
local function bump() n = n + 1 end
for pc = 1, #code do
  local op = string.byte(code, pc)
  if op == 1 then
    bump()
  end
end
return n"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a numeric-for dispatcher was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 17, "{report:?}");
    assert!(!code.contains("for"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_reverse_numeric_for_dispatch_loop() {
    // A negative step counts down; the bound is a lower limit, not an upper
    // one. The implicit advance subtracts the step.
    let (code, report) = check_lift(
        r#"local code = string.char(1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1)
local n = 0
local function bump() n = n + 1 end
for pc = #code, 1, -1 do
  local op = string.byte(code, pc)
  if op == 1 then
    bump()
  end
end
return n"#,
    );
    assert!(
        report.lifted_vms > 0,
        "a reverse numeric-for dispatcher was not lifted: {report:?}"
    );
    assert_eq!(report.lifted_instructions, 17, "{report:?}");
    assert!(!code.contains("for"), "the dispatch loop survived:\n{code}");
}

#[test]
fn lifts_a_numeric_for_with_a_literal_start_and_bound() {
    // A literal start and bound instead of `#code`, with the opcode stream
    // switching between both arms so the trace follows each of them. The call
    // keeps the unroller at its small budget; the bound is a plain integer, not
    // a length that only the constant folder knows.
    let (code, report) = check_lift(
        r#"local code = string.char(2,1,2,1,2,1,2,1,2,1,2,1,2,1,2,1,2,1,2,1)
local n = 0
local function bump() n = n + 1 end
for pc = 1, 20 do
  local op = string.byte(code, pc)
  if op == 2 then
    bump()
  elseif op == 1 then
    bump()
  end
end
return n"#,
    );
    assert!(report.lifted_vms > 0, "the loop was not lifted: {report:?}");
    assert_eq!(report.lifted_instructions, 20, "{report:?}");
    assert!(!code.contains("for"), "the dispatch loop survived:\n{code}");
}

#[test]
fn refuses_a_numeric_for_with_a_fractional_bound() {
    // Lua floors a fractional limit of an integer loop, so `#code - 0.5` runs
    // sixteen iterations. The lift models integer counters only and leaves the
    // loop alone rather than guessing the conversion.
    let (code, report) = check_lift(
        r#"local code = string.char(1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1)
local n = 0
local function bump() n = n + 1 end
for pc = 1, #code - 0.5 do
  local op = string.byte(code, pc)
  if op == 1 then
    bump()
  end
end
return n"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a fractional numeric-for bound was lifted: {report:?}"
    );
    assert!(code.contains("for"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_numeric_for_whose_variable_is_captured() {
    // A closure reads the loop variable, so a substituted literal would not be
    // the value the closure sees. The binding escapes and the loop stays.
    let (code, report) = check_lift(
        r#"local code = string.char(1)
local last
for pc = 1, #code do
  local op = string.byte(code, pc)
  if op == 1 then
    last = function() return pc end
  end
end
return last()"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a numeric-for with a captured variable was lifted: {report:?}"
    );
    assert!(code.contains("for"), "the loop was rewritten:\n{code}");
}

#[test]
fn refuses_a_numeric_for_whose_var_is_written_in_an_arm() {
    // Writing the loop variable inside the body does not steer the original
    // iteration, so the trace and the source would describe different loops.
    let (code, report) = check_lift(
        r#"local code = string.char(1, 1)
local acc = 0
for pc = 1, #code do
  local op = string.byte(code, pc)
  if op == 1 then
    acc = acc + pc
    pc = 9
  end
end
return acc"#,
    );
    assert_eq!(
        report.lifted_vms, 0,
        "a numeric-for that writes its variable was lifted: {report:?}"
    );
    assert!(code.contains("for"), "the loop was rewritten:\n{code}");
}

/// Run only the simplification pass, with every other transform disabled so
/// no earlier fold can hide whether the loop rewrite fired.
fn simplify_pass(src: &str) -> (String, String) {
    let config = TransformConfig {
        constant_propagation: false,
        evaluate_calls: false,
        simplification: true,
        inlining: false,
        dead_code: false,
        unflatten: false,
        table_constants: false,
        handler_summary: false,
        unroll: false,
        vm_lift: false,
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    let original = run(src);
    let mut module = lower(src);
    let report = transform(&mut module, &config);
    let transformed = run_module(&module, src);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(
        signature(&original),
        signature(&transformed),
        "semantic mismatch after {report:?}\nsource:\n{src}\noutput:\n{code}"
    );
    (code, signature(&original))
}

#[test]
fn canonicalizes_a_counted_while_into_a_numeric_for() {
    let (code, sig) = simplify_pass(
        r#"local sum = 0
local i = 1
while i <= 5 do
  if i == 3 then sum = sum + 100 end
  sum = sum + i
  i = i + 1
end
return sum"#,
    );
    assert!(code.contains("for i = 1, 5 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[115]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_with_a_shared_initializer() {
    // The initializer writes a second, unrelated cell in the same statement;
    // only the counter target and value may be removed.
    let (code, sig) = simplify_pass(
        r#"local e, Q
local sum = 0
e, Q = 1, 3
while e <= 3 do
  sum = sum + Q + e
  e = e + 1
end
return sum"#,
    );
    assert!(code.contains("for e = 1, 3 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert!(code.contains("Q = 3"), "{code}");
    assert_eq!(sig, "Completed|[15]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_that_returns_from_an_arm() {
    let (code, sig) = simplify_pass(
        r#"local function find(a)
  local i = 1
  while i <= 5 do
    if a == i then return i end
    i = i + 1
  end
  return 0
end
return find(3), find(9)"#,
    );
    assert!(code.contains("for i = 1, 5 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[3, 0]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_zero_trip_counted_while() {
    let (code, sig) = simplify_pass(
        r#"local i = 5
local a = 0
while i <= 3 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("for i = 5, 3 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[0]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_luau_counted_while_with_number_literals() {
    // Luau lowers integer numerals to integral Num literals; they are the
    // same value as the integer literal the rewrite emits.
    let (code, sig) = simplify_pass(
        r#"local i: number = 1
local sum = 0
while i <= 4 do
  sum = sum + i
  i = i + 1
end
return sum"#,
    );
    assert!(code.contains("for i = 1, 4 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[10]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_with_a_negative_zero_start() {
    // -0.0 is a distinct Luau value (1 / -0.0 is -inf); an integer 0 would
    // lose the sign on the first lap.
    let (code, _sig) = simplify_pass(
        r#"local i: number = -0.0
local a = 0
while i <= 2 do
  a = a + 1 / i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 2 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_with_a_lua_float_counter() {
    // A for header would turn the float counter into an integer counter, and
    // Lua exposes that difference through tostring and integer arithmetic.
    let (code, _sig) = simplify_pass(
        r#"local i = 1.0
local a = 0
while i <= 3.0 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3.0 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_counter_is_read_after_the_loop() {
    // A for control variable does not exist after its loop, while the
    // while counter would still hold the exit value.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
while i <= 3 do
  i = i + 1
end
return i"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_counter_a_closure_reads() {
    // A for control variable is a fresh cell per iteration, so a closure
    // that captures the while counter observes a different binding.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local f = function() return i end
while i <= 3 do
  i = i + 1
end
return f()"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_increment_is_not_trailing() {
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local last = 0
while i <= 3 do
  last = i
  i = i + 1
  last = last + 1
end
return last"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_that_writes_its_counter_in_the_body() {
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 3 do
  a = a + i
  if a == 2 then i = 4 end
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_bound_is_not_a_literal() {
    let (code, _sig) = simplify_pass(
        r#"local i
local t = { 1, 2, 3 }
local a = 0
i = 1
while i <= #t do
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= #t do"), "{code}");
}

#[test]
fn keeps_a_counted_while_that_continues() {
    // Continue skips the trailing advance in a while but advances a for,
    // so the rewrite must refuse whenever one can be reached.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 3 do
  if _G.go then continue end
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_initializer_expands_a_call() {
    // Removing the counter slot from a two-target local fed by one call would
    // change which value the other target receives.
    let (code, sig) = simplify_pass(
        r#"local function pair() return 2, 9 end
local i, x = pair()
local a = 0
i = 3
while i <= 3 do
  a = a + i
  i = i + 1
end
return a, x"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
    assert!(sig.contains("9"), "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_with_a_separated_start_store() {
    // The start store is separated from the loop by an unrelated setup
    // statement. Nothing in the gap reads, writes or jumps over the counter,
    // so the literal start can move into the for header.
    let (code, sig) = simplify_pass(
        r#"local i
local a = 0
i = 1
local b = 10
while i <= 3 do
  a = a + b
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("for i = 1, 3 do"), "{code}");
    assert!(!code.contains("local i"), "{code}");
    assert!(code.contains("local b = 10"), "{code}");
    assert_eq!(sig, "Completed|[30]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_whose_separated_start_is_read() {
    // The setup statement observes the counter between its store and the
    // loop, so moving the store would change what it reads.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local seen = i
while i <= 3 do
  i = i + 1
end
return seen"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_with_a_write_in_the_gap() {
    // A conditional store in the gap is not the single start store the for
    // header can represent.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
if _G.boost then i = 2 end
while i <= 3 do
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_when_a_jump_enters_before_the_loop() {
    // A goto can re-enter the label before the loop with the counter already
    // past the limit. The while then skips, while a for header would reset
    // the counter to its start and run again.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
local once = false
::top::
while i <= 3 do
  a = a + 1
  i = i + 1
end
if not once then
  once = true
  goto top
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_read_by_the_enclosing_repeat_condition() {
    // The until condition runs after the body and still names the local. A
    // for variable is scoped to its loop, so the condition would read a
    // global instead and the repeat would never see the exit value.
    let (code, sig) = simplify_pass(
        r#"local out = {}
repeat
  local i = 1
  while i <= 3 do
    out[#out + 1] = i
    i = i + 1
  end
until i == 4
return table.concat(out, ",")"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
    assert_eq!(sig, "Completed|[\"1,2,3\"]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_with_a_duplicate_start_target() {
    // Both stores hit the same local. Lua stores targets right to left, so
    // the first value is the effective start; stripping that slot would leave
    // the second store behind and start the for at the wrong value.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local sum = 0
i, i = 2, 3
while i <= 3 do
  sum = sum + i
  i = i + 1
end
return sum"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
    assert_eq!(sig, "Completed|[5]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_with_a_non_literal_start_slot() {
    // Moving the start into the for header would move the call past the gap.
    let (code, _sig) = simplify_pass(
        r#"local function f() return 1 end
local i = f()
local a = 0
while i <= 3 do
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_counted_while_whose_start_store_reads_the_counter() {
    // The start store reads the old counter value, which the for header
    // cannot reproduce.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local x = 0
i, x = 2, i + x
while i <= 3 do
  x = x + i
  i = i + 1
end
return x"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn keeps_a_lua_counted_while_with_a_float_limit() {
    // A Lua float limit is not the integer limit of the loop; only a literal
    // of the counter's number model may enter the for header.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 3.0 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3.0 do"), "{code}");
}

#[test]
fn canonicalizes_a_counted_while_with_a_step() {
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 5 do
  a = a + i
  i = i + 2
end
return a"#,
    );
    assert!(code.contains("for i = 1, 5, 2 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[9]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_with_a_negative_step() {
    let (code, sig) = simplify_pass(
        r#"local i = 5
local a = 0
while i >= 1 do
  a = a + i
  i = i - 2
end
return a"#,
    );
    assert!(code.contains("for i = 5, 1, -2 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[9]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_luau_counted_while_with_a_number_step() {
    let (code, sig) = simplify_pass(
        r#"local i: number = 1
local a = 0
while i <= 5 do
  a = a + i
  i = 2 + i
end
return a"#,
    );
    assert!(code.contains("for i = 1, 5, 2 do"), "{code}");
    assert!(!code.contains("while"), "{code}");
    assert_eq!(sig, "Completed|[9]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_with_a_step_against_the_condition() {
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 5 do
  a = a + 1
  if a > 2 then break end
  i = i - 1
end
return a"#,
    );
    assert!(code.contains("while i <= 5 do"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_with_a_zero_step() {
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 5 do
  a = a + 1
  if a > 3 then break end
  i = i + 0
end
return a"#,
    );
    assert!(code.contains("while i <= 5 do"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[4]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_whose_step_can_overflow() {
    // The limit plus one advance leaves the integer range, so the while wraps
    // and continues where a for would stop.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 9223372036854775806 do
  a = a + 1
  if a > 2 then break end
  i = i + 2
end
return a"#,
    );
    assert!(code.contains("while i <= 9223372036854775806 do"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_whose_negative_step_can_underflow() {
    let (code, sig) = simplify_pass(
        r#"local i = -9223372036854775807
local a = 0
while i >= -9223372036854775807 do
  a = a + 1
  if a > 2 then break end
  i = i - 2
end
return a"#,
    );
    assert!(code.contains("while i >= -9223372036854775807 do"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_with_a_fractional_step() {
    let (code, sig) = simplify_pass(
        r#"local i: number = 1
local a = 0
while i <= 2 do
  a = a + 1
  i = i + 0.5
end
return a"#,
    );
    assert!(code.contains("while i <= 2 do"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_with_a_dynamic_step() {
    // The advance must be a literal: a value computed at runtime cannot enter
    // the for header.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
local s = #_G + 2
while i <= 5 do
  a = a + 1
  if a > 2 then break end
  i = i + s
end
return a"#,
    );
    assert!(code.contains("while i <= 5 do"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_with_a_step_outside_the_exact_range() {
    // 2^53 is the first magnitude the integer literal and its double no
    // longer share as a spelling the rewrite can emit.
    let (code, sig) = simplify_pass(
        r#"local i: number = 1
local a = 0
while i <= 5 do
  a = a + 1
  if a > 2 then break end
  i = i + 9007199254740992
end
return a"#,
    );
    assert!(code.contains("while i <= 5 do"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[1]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_that_breaks() {
    // A break ends both loops at the same point; only continue, goto and a
    // label change the advance.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
while i <= 5 do
  if i == 3 then break end
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("for i = 1, 5 do"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_from_a_multi_target_declaration() {
    // Only the counter slot leaves the declaration; the unrelated binding and
    // its value must survive.
    let (code, sig) = simplify_pass(
        r#"local i, x = 1, 7
local a = 0
while i <= 3 do
  a = a + i + x
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("for i = 1, 3 do"), "{code}");
    assert!(code.contains("x = 7"), "{code}");
    assert_eq!(sig, "Completed|[27]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_when_a_nested_goto_leaves_the_gap() {
    // The goto sits in a nested block and targets the label after the loop, so
    // it skips the loop without skipping the start store. The for header
    // initialises exactly as the source did.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
_G.on = true
if _G.on then goto done end
while i <= 3 do
  a = a + i
  i = i + 1
end
::done::
return a"#,
    );
    assert!(code.contains("for i = 1, 3 do"), "{code}");
    assert_eq!(sig, "Completed|[0]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_when_a_top_level_goto_stands_in_the_gap() {
    // The pass only proves a jump nested in its own block harmless; a jump at
    // the gap's own level keeps the while even when it only leaves the region.
    let (code, _sig) = simplify_pass(
        r#"local i = 1
local a = 0
goto done
while i <= 3 do
  a = a + i
  i = i + 1
end
::done::
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn canonicalizes_a_counted_while_with_a_nested_jump_in_the_gap() {
    // The goto and its label are confined to the nested block, so no jump
    // from before the start store can enter the gap around the counter.
    let (code, sig) = simplify_pass(
        r#"local i = 1
local a = 0
do
  local j = 0
  while j < 2 do
    j = j + 1
    if j == 1 then goto out end
  end
  ::out::
end
while i <= 3 do
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("for i = 1, 3 do"), "{code}");
    assert_eq!(sig, "Completed|[6]|[]", "{sig}");
}

#[test]
fn canonical_loop_output_round_trips_through_the_parser() {
    // Comparing two MIR executions cannot catch a printer that emits a
    // different loop. Reparse and re-lower the printed source and execute it.
    let src = r#"local sum = 0
local i = 1
local step = 3
while i <= 5 do
  if i == 3 then sum = sum + 100 end
  sum = sum + i
  i = i + 1
end
return sum, step"#;
    let config = TransformConfig {
        constant_propagation: false,
        evaluate_calls: false,
        simplification: true,
        inlining: false,
        dead_code: false,
        unflatten: false,
        table_constants: false,
        handler_summary: false,
        unroll: false,
        vm_lift: false,
        whole_program: false,
        closed_region: false,
        ..TransformConfig::default()
    };
    let mut module = lower(src);
    transform(&mut module, &config);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    assert!(code.contains("for i = 1, 5 do"), "{code}");
    assert_eq!(signature(&run(&code)), signature(&run(src)), "{code}");
    let lowered = lower(&code);
    let reprinted = baka_codegen::generate(&lowered, &baka_codegen::CodegenConfig::default()).code;
    assert_eq!(reprinted, code, "printed source is not a fixed point");
}

#[test]
fn canonicalizes_a_counted_while_at_the_integer_upper_bound() {
    // The last representable value below i64::MAX advances to i64::MAX and
    // then fails the condition, exactly like the for header's final step.
    let (code, sig) = simplify_pass(
        r#"local i = 9223372036854775806
local a = 0
while i <= 9223372036854775806 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(
        code.contains("for i = 9223372036854775806, 9223372036854775806 do"),
        "{code}"
    );
    assert_eq!(sig, "Completed|[1]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_whose_limit_can_overflow() {
    // At i64::MAX the while advance wraps to i64::MIN and the condition is
    // still true, so the loop runs again; a numeric for stops on the overflow.
    let (code, sig) = simplify_pass(
        r#"local i = 9223372036854775807
local a = 0
while i <= 9223372036854775807 do
  a = a + 1
  if i < 0 then break end
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 9223372036854775807 do"), "{code}");
    assert_eq!(sig, "Completed|[2]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_counted_while_just_below_the_integer_upper_bound() {
    let (code, sig) = simplify_pass(
        r#"local i = 9223372036854775805
local a = 0
while i <= 9223372036854775806 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(
        code.contains("for i = 9223372036854775805, 9223372036854775806 do"),
        "{code}"
    );
    assert_eq!(sig, "Completed|[2]|[]", "{sig}");
}

#[test]
fn canonicalizes_a_luau_counted_while_at_the_exact_integer_boundary() {
    // 2^53 - 1 is the largest double integer whose +1 advance is exact.
    let (code, sig) = simplify_pass(
        r#"local i: number = 9007199254740991
local a = 0
while i <= 9007199254740991 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(
        code.contains("for i = 9007199254740991, 9007199254740991 do"),
        "{code}"
    );
    assert_eq!(sig, "Completed|[1]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_whose_advance_is_not_exact() {
    // 2^53 + 1 rounds back to 2^53, so the while never advances; an integer
    // for would advance and terminate instead.
    let (code, sig) = simplify_pass(
        r#"local i: number = 9007199254740992
local a = 0
while i <= 9007199254740992 do
  a = a + 1
  if a > 2 then break end
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 9007199254740992 do"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_below_the_exact_integer_range() {
    // Below -2^53 the advance is already rounded, so the two forms no longer
    // describe the same sequence of control values.
    let (code, sig) = simplify_pass(
        r#"local i: number = -18014398509481984
local a = 0
while i <= -18014398509481984 do
  a = a + 1
  if a > 2 then break end
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[3]|[]", "{sig}");
}

#[test]
fn keeps_a_luau_counted_while_with_an_out_of_window_limit_that_never_runs() {
    // The loop never executes, but the rewrite still only accepts bounds
    // inside the exact window, so every emitted bound is an exact double.
    let (code, sig) = simplify_pass(
        r#"local i: number = 0
local a = 0
while i <= -18014398509481984 do
  a = a + 1
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while"), "{code}");
    assert!(!code.contains("for"), "{code}");
    assert_eq!(sig, "Completed|[0]|[]", "{sig}");
}

#[test]
fn preserves_a_side_effect_before_a_separated_start_store() {
    // Only the counter target leaves the start store; the other target, its
    // side effecting prefix and the surviving value stay in place and order.
    let (code, sig) = simplify_pass(
        r#"local t = {}
local function f() t[1] = true return 2 end
local i = 1
local a = 0
t[f()], i = 5, 2
while i <= 3 do
  a = a + i
  i = i + 1
end
return a + (t[1] and 10 or 0)"#,
    );
    assert!(code.contains("for i = 2, 3 do"), "{code}");
    assert!(code.contains("t[f()] = 5"), "{code}");
    assert_eq!(sig, "Completed|[15]|[]", "{sig}");
}

#[test]
fn keeps_a_counted_while_whose_index_target_reads_the_counter() {
    // The prefix reads the outer binding before the start store; removing the
    // binding would make that read resolve to a global.
    let (code, _sig) = simplify_pass(
        r#"local t = {}
local i = 1
t[i], i = 5, 2
local a = 0
while i <= 3 do
  a = a + i
  i = i + 1
end
return a"#,
    );
    assert!(code.contains("while i <= 3 do"), "{code}");
}

#[test]
fn folds_tonumber_with_the_reference_numeral_grammar() {
    // A hexadecimal float stays a float even when its value is integral, and
    // Rust's "nan"/"inf" spellings are not Lua numerals. The fold shares the
    // sandbox parser, so a folded literal can never disagree with the run that
    // verifies it.
    let (code, sig) = check_passes(
        r#"local hexfloat = tonumber("0x1p4")
           local hexinteger = tonumber("0x10")
           local nan = tonumber("nan")
           local inf = tonumber("inf")
           return hexfloat, hexinteger, nan, inf, math.type(hexfloat)"#,
    );
    assert!(code.contains("16.0"), "the hexadecimal float lost its type:\n{code}");
    assert_eq!(sig, "Completed|[16, 16, nil, nil, \"float\"]|[]");
}

#[test]
fn folds_fmod_in_the_reference_integer_form() {
    // PUC Lua keeps an integer result when both arguments are integers; the
    // float form is the only one that fmods doubles. `math.type` observes the
    // difference, so a float fold cannot hide behind an equal value.
    let (code, sig) = check_passes(
        r#"return math.fmod(6, 4), math.fmod(-6, 4), math.fmod(-6, -4),
                  math.type(math.fmod(6, 4)), math.fmod(6.0, 4)"#,
    );
    assert!(!code.contains("math.fmod(6, 4)"), "the integer call was not folded:\n{code}");
    assert_eq!(sig, "Completed|[2, -2, -2, \"integer\", 2]|[]");
}

#[test]
fn keeps_a_nan_result_unfolded() {
    // NaN has no literal spelling that survives the printer fixed point, and
    // the text of a NaN is a host property. The call has to stay in the source
    // so the sandbox computes it in the rewritten program.
    let (code, sig) = check_passes(
        r#"local root = math.sqrt(-1)
           local modulo = math.fmod(1.0, 0.0)
           return root ~= root, modulo ~= modulo"#,
    );
    assert!(code.contains("math.sqrt(-1)"), "a NaN fold replaced the sqrt:\n{code}");
    assert!(code.contains("math.fmod(1.0, 0.0)"), "a NaN fold replaced the fmod:\n{code}");
    assert!(!code.contains("0/0"), "a NaN literal was folded:\n{code}");
    assert_eq!(sig, "Completed|[true, true]|[]");
}
