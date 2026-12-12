use baka_codegen::Dialect;
use baka_core::*;

fn opts() -> EngineOptions {
    EngineOptions { analysis: true, ..EngineOptions::default() }
}

#[test]
fn a_cancelled_run_returns_the_unchanged_input() {
    let src = "local a = 2 * 3 + 4\nreturn a\n";
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut updates = 0usize;
    let report = deobfuscate_with_cancel(src, &opts(), &mut |_| updates += 1, &cancel);
    assert_eq!(report.status, Status::Error);
    assert!(!report.ok);
    assert_eq!(report.code, src);
    assert_eq!(report.diagnostics.items[0].code, "engine/cancelled");
    assert_eq!(updates, 0, "a cancelled run must not report stage progress");
}

#[test]
fn folds_constant_arithmetic_and_verifies() {
    let src = "local a = 2 * 3 + 4\nreturn a\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert!(report.ok);
    assert!(report.code.contains("10"), "{}", report.code);
    assert!(!report.code.contains("2 * 3"), "{}", report.code);
    assert!(report.transform.total_changes > 0);
    assert_eq!(report.output_lines, report.code.lines().count() as u64);
    assert!(report.metrics_before.is_some());
    assert!(report.metrics_after.is_some());
}

#[test]
fn a_duplicate_assignment_target_folds_in_lua_order() {
    // PUC Lua stores assignment targets right to left, so `x, y, x = 3, 4, 5`
    // leaves x = 3. The whole-program pass executes the chunk in the sandbox
    // and replays its output, so the sandbox store order is observable in the
    // rewritten source.
    let src = "local x, y = 1, 2\nx, y, x = 3, 4, 5\nprint(x, y)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    let run = baka_runtime::execute(&report.code, &baka_runtime::RuntimeConfig::default())
        .expect("parse generated output");
    assert_eq!(run.output, vec!["3\t4"], "{}", report.code);
}

#[test]
fn a_duplicate_assignment_target_keeps_luau_order() {
    // Luau compiles the same statement left to right, so its rightmost value
    // wins. A Luau chunk keeps its dialect and must not inherit the Lua store
    // order while folding.
    let src = "--!strict\nlocal z = 0\nz, z = 1, 2\nprint(z)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    let run = baka_runtime::execute_as(
        &report.code,
        baka_runtime::Language::Luau,
        &baka_runtime::RuntimeConfig::default(),
    )
    .expect("parse generated output");
    assert_eq!(run.output, vec!["2"], "{}", report.code);
}

#[test]
fn a_semicolon_after_a_type_alias_keeps_the_statements_after_it() {
    // A minified Luau chunk can put an alias and live statements on one line.
    // The alias body must end at the semicolon, or the rest of the line is
    // swallowed and the clean output (which drops type aliases) is empty.
    let src = "type A = number; local x = 1; return x\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("return"), "{}", report.code);
    assert!(report.code.contains("1"), "{}", report.code);
}

#[test]
fn evaluates_string_decoder() {
    let src = "local function d(s, k)\n  return string.char(bit32.bxor(string.byte(s), k))\nend\nreturn d(\"\\104\\105\", 1)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    // string.byte(s) yields only the first byte without an index, so the
    // correct decoded value really is the single character "i".
    assert!(report.code.contains("\"i\""), "decoder not folded:\n{}", report.code);
    assert_eq!(report.transform.evaluated_calls, 1);
}

#[test]
fn evaluates_decode_and_advance_through_a_captured_module_table() {
    // A module table holds literals and the closures that read them. The
    // decoder must evaluate against a copy of exactly the fields it observes,
    // even though the same table also holds other closures.
    let src = r#"local M = {}
M.k = 17
M.t = { 7, 11, 13 }
M.decode = function(seed)
  local out = {}
  for i = 1, #M.t do
    out[i] = (M.t[i] * 29 + seed + M.k) % 101
  end
  return out
end
M.advance = function(x, h)
  return (x * 31 + h * 7 + M.k) % 4093
end
local d = M.decode(5)
local h = (d[1] + d[2] * 3 + d[3] * 5) % 4093
local s, n = 7, 0
while s ~= 0 do
  n = n + 1
  if s == 7 then
    s = M.advance(11, h)
  else
    s = 0
  end
end
print(n, h)
"#;
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            whole_program: false,
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate(src, &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(
        report.transform.evaluated_calls >= 2,
        "captured-table calls were not folded: {:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(!report.code.contains("M.decode(5)"), "{}", report.code);
    assert!(!report.code.contains("M.advance(11"), "{}", report.code);
    assert!(report.code.contains("617"), "{}", report.code);
}

#[test]
fn a_dynamic_key_read_refuses_the_frozen_table_capture() {
    // `M[key]` may observe any field, including the closures the model cannot
    // copy, so the capture must refuse rather than materialise a partial table.
    let src = "local M = {}\nM.k = 17\nM.decode = function(x, key)\n  return x + M[key]\nend\nreturn M.decode(5, \"k\")\n";
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            whole_program: false,
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate(src, &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert_eq!(
        report.transform.evaluated_calls, 0,
        "a dynamic-key read must refuse the capture: {}",
        report.code
    );
    assert!(report.code.contains("M.decode"), "{}", report.code);
}

#[test]
fn a_write_through_a_frozen_table_refuses_its_capture() {
    // The evaluated call would mutate a private copy, so a table written after
    // its construction prefix is not frozen at all.
    let src = "local M = {}\nM.k = 17\nM.decode = function(x)\n  M.k = x\n  return M.k\nend\nreturn M.decode(5)\n";
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            whole_program: false,
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate(src, &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert_eq!(
        report.transform.evaluated_calls, 0,
        "a written table must refuse the capture: {}",
        report.code
    );
    assert!(report.code.contains("M.decode"), "{}", report.code);
}

#[test]
fn an_uncopyable_field_refuses_the_frozen_table_capture() {
    // The read path descends into a nested constructor the model refuses to
    // model, so no partial copy can stand in for the real field.
    let src = "local M = {}\nM.k = { 1, 2, [1] = 3 }\nM.decode = function(x)\n  return x + M.k[1]\nend\nreturn M.decode(5)\n";
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            whole_program: false,
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate(src, &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert_eq!(
        report.transform.evaluated_calls, 0,
        "an uncopyable field must refuse the capture: {}",
        report.code
    );
    assert!(report.code.contains("M.decode"), "{}", report.code);
}

#[test]
fn folds_a_program_whose_dead_table_field_names_the_environment() {
    // A dispatch table can carry a decoy handler that nothing reads. Its body
    // names `_G`, but the field is never read, so the closure cannot run and
    // the whole-program proof must not see its environment use.
    let src = "local ops = {\n  [1] = function(v) return v + 1 end,\n  dead = function() return _G end,\n}\nprint(ops[1](3))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(
        report.code.contains("print(\"4\")"),
        "the dead decoy blocked the fold:\n{}",
        report.code
    );
    assert!(!report.code.contains("ops[1]"), "{}", report.code);
    // The decoy used to block every evaluation path, so at least one of them
    // must have run now. Which one folds the print is an implementation detail.
    let evaluated = report.transform.evaluated_programs
        + report.transform.evaluated_regions
        + report.transform.evaluated_calls;
    assert!(evaluated > 0, "nothing was evaluated:\n{}", report.code);
}

#[test]
fn a_table_that_escapes_keeps_its_closure_fields_live() {
    // `type(ops)` observes the table itself, so no field can be proven
    // unread. The decoy stays live and its `_G` use still refuses the fold.
    let src = "local ops = {\n  [1] = function(v) return v + 1 end,\n  dead = function() return _G end,\n}\nprint(type(ops), ops[1] ~= nil)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(
        report.code.contains("ops[1]"),
        "an escaped table must keep its fields live:\n{}",
        report.code
    );
}

#[test]
fn a_live_debug_mention_refuses_every_dead_closure_proof() {
    // `debug.getlocal` can read a binding no expression reads, so a body that
    // can run and names the library voids the deadness proof for the module.
    // The decoy must stay live, so `type(ops.dead)` still sees a function
    // instead of nil; the global-free call beside it still folds.
    let src = "local ops = {\n  [1] = function(v) return v + 1 end,\n  dead = function() return _G end,\n}\nlocal d = debug\nprint(ops[1](3), d, type(ops.dead))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(
        report.code.contains("type(ops.dead)"),
        "a live debug mention must disable the deadness proof:\n{}",
        report.code
    );
}

#[test]
fn a_dead_body_may_name_debug() {
    // The only `debug` name sits inside the unread handler. That body cannot
    // run, so it cannot call `debug.getlocal` and must not void the proof.
    let src = "local ops = {\n  [1] = function(v) return v + 1 end,\n  dead = function()\n    local d = debug\n    return _G\n  end,\n}\nprint(ops[1](3))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(
        report.code.contains("print(\"4\")"),
        "a dead-body debug mention blocked the fold:\n{}",
        report.code
    );
    assert!(!report.code.contains("ops[1]"), "{}", report.code);
}

#[test]
fn folds_a_chunk_that_defines_an_uncalled_helper() {
    // A helper that is defined but never invoked must not block the whole
    // program proof: nothing in the chunk can call it, so it has no effect.
    let src = "local function helper(x)\n  return x + 1\nend\nlocal total = 0\nfor i = 1, 4 do\n  total = total + i\nend\nreturn total\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert!(report.code.contains("10"), "{}", report.code);
    assert!(!report.code.contains("helper"), "unused helper survived: {}", report.code);
}

#[test]
fn the_sandbox_step_budget_reaches_closed_program_evaluation() {
    // 600 iterations stay above the 512-iteration unrolling budget. A tiny
    // max_steps keeps the loop; the default budget folds it, because the
    // whole-program probe and verification share the request limit.
    let src = "local total = 0\nlocal i = 0\nwhile i < 600 do\n  i = i + 1\n  total = total + i\nend\nreturn total";
    let small = EngineOptions { max_steps: 100, ..opts() };
    let report = deobfuscate(src, &small);
    assert_eq!(
        report.transform.evaluated_programs, 0,
        "a 100-step budget still folded the program: {:#?}",
        report.diagnostics
    );
    assert!(report.code.contains("while"), "{}", report.code);

    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.transform.evaluated_programs, 1,
        "the default step budget did not fold the program: {:#?}",
        report.diagnostics
    );
    assert!(report.code.contains("180300"), "{}", report.code);
}

#[test]
fn folds_a_tail_recursive_program_past_the_call_depth_limit() {
    // A proper tail call replaces the frame, so this chain never nests deeper
    // than one frame. Before the interpreter reused the frame, both the
    // whole-program probe and verification stopped at the 180-frame depth
    // limit, so the fold could not be proven.
    let src = "local function sum(n, acc)\n  if n == 0 then return acc end\n  return sum(n - 1, acc + n)\nend\nprint(sum(1000, 0))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    let evaluated = report.transform.evaluated_programs
        + report.transform.evaluated_regions
        + report.transform.evaluated_calls;
    assert!(evaluated > 0, "nothing was evaluated: {:#?}", report.diagnostics);
    assert!(
        report.code.contains("print(\"500500\")"),
        "the tail-recursive sum did not fold:\n{}",
        report.code
    );
}

#[test]
fn reports_parse_errors_without_output() {
    let report = deobfuscate("local x = )\nreturn x", &opts());
    assert_eq!(report.status, Status::Error);
    assert!(!report.ok);
    assert!(report.diagnostics.has_errors());
    assert_eq!(report.diagnostics.errors(), 1);
    assert_eq!(report.code, "local x = )\nreturn x");
}

#[test]
fn rejects_binary_and_empty_input() {
    let report = deobfuscate("return \u{0}1", &opts());
    assert_eq!(report.status, Status::Error);
    assert!(report.diagnostics.items.iter().any(|d| d.code == "input/binary"));

    let report = deobfuscate("   \n\t", &opts());
    assert_eq!(report.status, Status::Error);
    assert!(report.diagnostics.items.iter().any(|d| d.code == "input/empty"));
}

#[test]
fn enforces_the_size_limit() {
    let options = EngineOptions { max_source_bytes: 16, ..opts() };
    let report = deobfuscate("return 1 + 1 + 1 + 1 + 1 + 1", &options);
    assert_eq!(report.status, Status::Error);
    assert!(report.diagnostics.items.iter().any(|d| d.code == "input/too-large"));
}

#[test]
fn strips_a_byte_order_mark() {
    let src = "\u{feff}return 7";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert!(report.notes.iter().any(|n| n.contains("byte-order mark")));
}

#[test]
fn output_is_stable_when_processed_again() {
    let src = "local function f(x) return x + 1 end\nlocal t = {1, 2, 3}\nlocal s = 0\nfor _, v in ipairs(t) do s = s + f(v) end\nreturn s\n";
    let first = deobfuscate(src, &opts());
    assert_eq!(first.status, Status::Verified, "{:#?}", first.diagnostics);
    let second = deobfuscate(&first.code, &opts());
    assert!(matches!(second.status, Status::Verified | Status::Unverified), "{:#?}", second.diagnostics);
    assert_eq!(second.transform.total_changes, 0, "second pass changed code:\n{}", second.code);
    assert_eq!(second.code.trim(), first.code.trim());
}

#[test]
fn analysis_reports_functions_calls_and_literals() {
    let src = "local function helper(n)\n  return n * 2\nend\nlocal payload = \"\\104\\101\\108\\108\\111\"\nlocal x = helper(3)\nloadstring(payload)()\nreturn x\n";
    let outcome = analyze_source(src, &opts());
    assert!(outcome.ok, "{:#?}", outcome.diagnostics);
    let report = outcome.report.expect("report");
    assert!(report.functions.len() >= 2);
    assert!(report.calls.iter().any(|c| c.to == "helper" && c.via == "local"));
    assert!(report.literals.strings.iter().any(|s| s.text == "hello"));
    let hello = report.literals.strings.iter().find(|s| s.text == "hello").unwrap();
    assert!(hello.line >= 4, "line {}", hello.line);
    assert!(report.findings.iter().any(|f| f.kind == "dynamic-code"));
    assert!(report.globals.contains(&"loadstring".to_string()));
}

#[test]
fn sandbox_executes_in_isolation() {
    let report = run_sandboxed("local s = 0 for i = 1, 10 do s = s + i end print(s) return s", &Default::default())
        .expect("sandbox");
    assert_eq!(report.status, "completed");
    assert!(report.steps > 0);
    assert!(report.output.iter().any(|l| l.contains("55")));
    assert_eq!(report.returns, vec!["55"]);
}

#[test]
fn a_long_multibyte_return_truncates_on_a_character_boundary() {
    // The JSON report caps a returned string at 4096 bytes. The byte at that
    // offset falls inside the two-byte character, so the cap must walk back
    // instead of slicing a UTF-8 string at a non-boundary (a panic).
    let report = run_sandboxed(
        "return string.rep(\"a\", 4095) .. string.char(195, 169)",
        &Default::default(),
    )
    .expect("sandbox");
    let text = &report.returns[0];
    assert!(text.ends_with("... (4097 bytes)"), "{text}");
    assert_eq!(text.trim_end_matches("... (4097 bytes)").len(), 4095);
}

#[test]
fn sandbox_reports_parse_failure() {
    let err = run_sandboxed("return )", &Default::default()).expect_err("must fail");
    assert!(err.has_errors());
}

#[test]
fn disabled_verification_is_reported_honestly() {
    let options = EngineOptions { verify: false, ..opts() };
    let report = deobfuscate("return 1 + 1", &options);
    assert_eq!(report.status, Status::Unverified);
    assert!(report.verification.is_none());
    assert!(report.notes.iter().any(|n| n.contains("Verification was disabled")));
}

#[test]
fn capability_matrix_is_explicit_about_vm_support() {
    let matrix = capabilities::matrix();
    let vm = matrix.iter().find(|c| c.id == "vm").expect("vm entry");
    // Closed deterministic interpreters fold to their result, but the opcode
    // semantics are not lifted, so this is a partial capability.
    assert_eq!(vm.support, Support::Partial);
    assert!(vm.detail.contains("primitive"), "{}", vm.detail);
    let lifting = matrix.iter().find(|c| c.id == "vm-lifting").expect("lifting entry");
    // A literal dispatch loop is specialised from its own stream; a VM whose
    // instruction count or state depends on runtime input stays a loop.
    assert_eq!(lifting.support, Support::Partial);
    assert!(lifting.detail.contains("instruction set"), "{}", lifting.detail);
    let ai = matrix.iter().find(|c| c.id == "ai").expect("ai entry");
    assert_eq!(ai.support, Support::Unsupported);
}

#[test]
fn recovers_combined_alias_table_upvalue_and_load_payload() {
    let src = r#"local s = string
local t = { [1] = "N", [2] = "i", [3] = "q", [4] = "f", [5] = "k", [6] = "n", [7] = "c" }
local key = 7
local function dec()
  local p = t[1] .. t[2] .. t[3] .. t[4] .. t[5] .. t[6] .. t[7]
  local out = {}
  for i = 1, #p do
    out[i] = string.char(bit32.bxor(string.byte(p, i), key))
  end
  return table.concat(out)
end
local f = load("return ... .. '!'")
return f(dec()) .. s.char(63)
"#;
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}\n{}", report.diagnostics, report.code);
    assert!(report.ok);
    assert!(report.code.contains("\"Invalid!?\""), "payload not recovered:\n{}", report.code);
    assert!(report.transform.folded_table_reads >= 7, "{:?}", report.transform);
    assert!(report.transform.evaluated_calls >= 2, "{:?}", report.transform);
}

#[test]
fn luau_constant_power_uses_the_vm_shortcut() {
    // Type annotations force Luau detection. The helper is inlined and its
    // cube is folded: `pow(-4.7, 3)` rounds to -103.82300000000001, while the
    // reference VM's `x * x * x` shortcut rounds to -103.82300000000002.
    let src = "local function cube(v: number): number\n  return v ^ 3\nend\nprint(cube(-4.7))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}\n{}", report.diagnostics, report.code);
    assert!(report.code.contains("-103.82300000000002"), "{}", report.code);
}

#[test]
fn a_luau_only_library_call_selects_luau_semantics() {
    // `math.round` does not exist in Lua 5.4, and this file contains no
    // Luau-only syntax, so the library reference is the only evidence. Luau
    // prints the shortest round-trip spelling of a double, Lua 5.4 prints 14
    // significant digits; misreading the dialect would change the output text.
    let src = "print(math.round(2.5), tostring(1 / 3))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}\n{}", report.diagnostics, report.code);
    assert_eq!(report.language, "luau");
    assert!(report.code.contains("0.3333333333333333"), "{}", report.code);
}

#[test]
fn a_lua_only_library_call_selects_lua_semantics() {
    // `math.type` exists in Lua 5.3+ and not in Luau, so this is a Lua chunk
    // even though the syntax alone would be ambiguous.
    let src = "print(math.type(1), tostring(1 / 3))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}\n{}", report.diagnostics, report.code);
    assert_eq!(report.language, "lua");
    assert!(report.code.contains("0.33333333333333"), "{}", report.code);
    assert!(!report.code.contains("0.3333333333333333"), "{}", report.code);
}

#[test]
fn a_shared_library_name_leaves_the_dialect_ambiguous() {
    // `table.unpack` exists in Lua 5.2+ and in Luau, and `bit32` exists in
    // Lua 5.2/5.3 and in Luau, so neither decides. The default stays Lua.
    let src = "print(table.unpack({1, 2}))\nprint(bit32.band(5, 3))\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}\n{}", report.diagnostics, report.code);
    assert_eq!(report.language, "lua");
}

#[test]
fn a_setfenv_sandbox_wrapper_verifies_instead_of_falling_back() {
    // The common obfuscator preamble: replace the chunk environment with a
    // proxy whose __index is the real globals. The runtime must execute it,
    // so constant folding before it stays differentially verified. The
    // transform itself stays conservative and never removes the call.
    let src = "local env = setmetatable({}, { __index = _G })\nsetfenv(1, env)\nlocal a = 2 + 3\nprint(a)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("setfenv(1, env)"), "{}", report.code);
    assert!(report.code.contains("print(5)"), "{}", report.code);
}

#[test]
fn getfenv_reads_the_environment_of_a_rewritten_closure() {
    // A closure installed into a custom environment resolves globals through
    // it, and `getfenv` reads the table back. This is recovery evidence, not a
    // fold: the chunk stays verified with every call intact.
    let src = "local env = { x = 4 }\nlocal f = function() return x end\nsetfenv(f, env)\nreturn getfenv(f) == env, f()\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("setfenv(f, env)"), "{}", report.code);
    assert!(report.code.contains("getfenv(f)"), "{}", report.code);
}

#[test]
fn a_getfenv_alias_of_the_environment_folds_a_library_call() {
    // `getfenv()` with no level argument names this chunk's environment, so
    // the alias is the global table and the literal member is foldable.
    let src = "local G = getfenv()\nreturn G.string.sub(\"abcdef\", 2, 3)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("\"bc\""), "{}", report.code);
}

#[test]
fn the_root_environment_certificate_lets_whole_program_evaluate_the_read() {
    // The comparison is a table identity test and cannot be constant
    // propagated, so only executing the chunk can produce 42.
    // `closed_region` is disabled to prove the whole-program gate itself now
    // accepts the certified `_G`/`getfenv` reads it used to refuse.
    let src = "local G = _G\nlocal f = getfenv\nlocal x = (G == _G) and 20 or 0\nreturn x + 22\n";
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate(src, &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert_eq!(
        report.transform.evaluated_programs, 1,
        "the certified read did not reach whole-program evaluation: {:#?}",
        report.diagnostics
    );
    assert!(report.code.contains("42"), "{}", report.code);
    assert!(!report.code.contains("_G"), "{}", report.code);
}

#[test]
fn a_certified_environment_field_read_is_not_replayed() {
    // The certificate proves `_G` is the stock environment table; it does not
    // prove what an arbitrary field holds. `_G.flag` is the same host read as
    // the free name `flag`, so whole-program evaluation must decline it and
    // keep the read instead of replaying the sandbox's stock value.
    let options = EngineOptions {
        transform: baka_transform::TransformConfig {
            closed_region: false,
            ..Default::default()
        },
        ..opts()
    };
    let report = deobfuscate("return _G.flag\n", &options);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert_eq!(
        report.transform.evaluated_programs, 0,
        "an unknown global read was replayed: {:#?}",
        report.diagnostics
    );
    assert!(report.code.contains("_G"), "{}", report.code);
}

#[test]
fn a_reader_built_chunk_verifies() {
    // Obfuscators split the payload into pieces and hand `load` a reader
    // closure. The sandbox has to execute that loader, otherwise the run only
    // agrees because both sides fail the same way.
    let src = concat!(
        "local parts = { \"local a = 6 * 7\\n\", \"return a\\n\" }\n",
        "local n = 0\n",
        "local f = load(function()\n",
        "  n = n + 1\n",
        "  return parts[n]\n",
        "end)\n",
        "print(f())\n",
        "local m = 0\n",
        "local g = load(function()\n",
        "  m = m + 1\n",
        "  if m == 1 then return \"return \" end\n",
        "  if m == 2 then return 21 + 21 end\n",
        "end)\n",
        "print(g())\n",
    );
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("load(function()"), "{}", report.code);
}

#[test]
fn an_env_sandbox_wrapper_verifies() {
    // Lua 5.2+ redirects free names through a lexical `_ENV`. The common
    // sandbox preamble must execute and verify instead of being refused.
    let src = concat!(
        "local _ENV = setmetatable({ print = print }, { __index = _G })\n",
        "local function add(a, b) return a + b end\n",
        "print(add(6, 7))\n",
    );
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("add(6, 7)") || report.code.contains("13"), "{}", report.code);
}

#[test]
fn an_env_redirected_computation_folds_and_verifies() {
    let src = "local _ENV = { x = 6, y = 7 }\nreturn x * y\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.code.contains("42"), "{}", report.code);
}

/// Every `_ENV` shape BAKA claims to model must survive the whole pipeline:
/// lowering, transformation, printing, reparse, re-lower, printer fixed point
/// and differential execution. A regression here means either semantics or the
/// round trip broke, so the cases are checked as a table.
#[test]
fn env_semantics_survive_the_full_pipeline() {
    let cases = [
        // The implicit upvalue is shared with closures created before the write.
        "local f = function() return x end\n_ENV = { x = 9, print = print }\nprint(f())\n",
        // Nested `local _ENV` shadows and restores.
        "local _ENV = { x = 1, print = print }\ndo local _ENV = { x = 2, print = print } print(x) end\nprint(x)\n",
        // A free read and `_ENV` agree on the active environment table.
        "print(_ENV == _G)\n",
        // The value of the old environment is readable while rebinding.
        "local _ENV = _ENV\nprint(_ENV == _G)\n",
        // A lexical `_ENV` is captured by nested closures like any upvalue.
        "local _ENV = { x = 5, print = print }\nlocal function get() return x end\nprint(get())\n",
        // Reads before the implicit rebinding see the global environment, not
        // the constructor that is assigned later.
        "print(x)\n_ENV = { x = 1 }\nreturn x\n",
        // Rebinding through a metatable falls back to the previous environment.
        "local base = { print = print }\n_ENV = setmetatable({ x = 3 }, { __index = base })\nprint(x)\n",
        // A loaded chunk owns its `_ENV` cell across calls.
        "local f = load(\"_ENV = { x = (_ENV.x or 0) + 1 }; return _ENV.x\")\nprint(f(), f())\n",
        // Closures returned by different calls share that cell.
        "local g = load(\"_ENV = { x = (_ENV.x or 0) + 1 }; return function() return _ENV.x end\")\nlocal a, b = g(), g()\nprint(a(), b())\n",
        // A bare function declaration of `_ENV` writes the implicit upvalue.
        "local old = _ENV\nfunction _ENV() end\nprint(type(_ENV), type(old))\n",
        // Chunks that never mention `_ENV` keep the plain global path.
        "local t = { print = print }\nprint(t.print == print)\n",
    ];
    for src in cases {
        let report = deobfuscate(src, &opts());
        assert_eq!(
            report.status,
            Status::Verified,
            "{src}\n{:#?}\n{}",
            report.diagnostics,
            report.code
        );
        assert!(report.ok, "{src}\n{}", report.code);
    }
}

#[test]
fn a_luau_env_name_does_not_become_the_lua_environment() {
    // Luau has no implicit `_ENV`: the name is an ordinary local and a global
    // write is a plain global write. Converting the chunk to Lua must rename
    // the local and address the global through `_ENV`, or both flip.
    //
    // The fixtures print fractional numbers on purpose: Luau's single number
    // type prints the double 41 as `41`, while a Lua target has to spell that
    // value `41.0` to keep it a float and then prints `41.0`. That dialect
    // rendering difference is inherent to any Luau-to-Lua port (and is
    // documented in ENGINE_CAPABILITIES.md), so an integral fixture would
    // reject for a reason unrelated to the `_ENV` binding under test.
    let src = concat!(
        "--!strict\n",
        "local function f(t: any)\n",
        "  do\n",
        "    local _ENV = t\n",
        "    print(\"explicit\", _ENV.x)\n",
        "    print(\"global\", x)\n",
        "  end\n",
        "  _ENV = { x = 7.25 }\n",
        "  print(\"after\", _ENV.x)\n",
        "end\n",
        "f({ x = 41.5 })\n",
    );
    let opts = EngineOptions { dialect: Dialect::Lua, ..opts() };
    let report = deobfuscate(src, &opts);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}\n{:#?}",
        report.diagnostics,
        report.code,
        report.verification
    );
    assert!(!report.code.contains("local _ENV "), "{}", report.code);
    assert!(report.code.contains("_ENV._ENV"), "{}", report.code);
}

#[test]
fn a_luau_global_env_write_verifies_as_lua() {
    // `_ENV = v` in a Luau chunk is a global store. Lua forbids assigning the
    // implicit environment through a place, so the Lua target must address the
    // field of the environment; the chunk used to be refused at lowering.
    // Fractional fixtures keep the port's print text identical across the two
    // number models (see the note in the test above).
    let src = concat!(
        "--!strict\n",
        "local function set(v: any)\n",
        "  _ENV = v\n",
        "end\n",
        "set({ x = 5.5 })\n",
        "print(\"x\", _ENV.x)\n",
    );
    let opts = EngineOptions { dialect: Dialect::Lua, ..opts() };
    let report = deobfuscate(src, &opts);
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}\n{:#?}",
        report.diagnostics,
        report.code,
        report.verification
    );
}

#[test]
fn a_lua_local_attribute_keeps_lua_number_semantics() {
    // `<const>` is Lua 5.4 syntax, not Luau. It used to count as Luau
    // evidence, so the chunk ran with Luau's single-number model and the
    // output printed `1` where the reference prints `1.0`.
    let src = "local a <const> = 1.0\nprint(a)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert_eq!(report.language, "lua");
    assert!(report.code.contains("1.0"), "{}", report.code);
}

#[test]
fn a_lua_to_be_closed_local_is_still_a_faithful_refusal() {
    // `__close` is not modelled yet, so the honest answer is the unchanged
    // input; the dialect must still be reported as Lua.
    let src = "local a <close> = nil\nprint(\"ok\")\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Error);
    assert_eq!(report.code, src);
    assert_eq!(report.language, "lua");
}

#[test]
fn a_hex_subnormal_literal_folds_without_underflow() {
    // Scaling the mantissa by 2^-1075 first flushed this comparison to
    // `false`, because the power of two itself underflows to zero.
    let src = "print(0x2p-1075 == 0x1p-1074)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert!(report.code.contains("true"), "{}", report.code);
}

#[test]
fn a_hex_subnormal_value_reprints_as_the_reference_text() {
    let src = "print(0x1p-1074)\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(report.status, Status::Verified, "{:#?}", report.diagnostics);
    assert!(report.code.contains("4.9406564584125e-324"), "{}", report.code);
}

#[test]
fn a_chunk_using_io_write_verifies_with_exact_stdout() {
    let src = "io.write(\"x\", 1 + 2)\nprint(\"y\")\nreturn 3\n";
    let report = deobfuscate(src, &opts());
    assert_eq!(
        report.status,
        Status::Verified,
        "{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    let run = baka_runtime::execute(&report.code, &baka_runtime::RuntimeConfig::default())
        .expect("parse generated output");
    assert_eq!(run.stdout, b"x3y\n");
    assert_eq!(run.output, vec!["x3y"]);
}

#[test]
fn a_named_sandbox_run_reports_program_error_positions() {
    // The chunk name reaches the runtime and a string raised by `error`
    // carries the reference's `short_src:line: ` prefix.
    let options = EngineOptions {
        chunk_name: Some("=(probe)".into()),
        verify: false,
        ..opts()
    };
    let src = "local ok, e = pcall(function() error('boom') end)\nreturn ok, e";
    let report = run_sandboxed(src, &options).expect("sandbox run");
    assert!(report.error.is_none(), "{:?}", report.error);
    assert_eq!(report.returns[0], "false");
    assert_eq!(report.returns[1], "(probe):1: boom");
}
