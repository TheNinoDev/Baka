//! Program-visible error positions: the reference's `short_src:line: ` text.
//!
//! A Lua error object only carries a position when it is a string. `error`
//! chooses the frame by level, a library argument diagnostic is positioned at
//! the Lua caller of the C function, and a runtime operation is positioned at
//! the failing line. Differential verification replaces root lines with zero
//! because a rewrite may move a statement while the chunk identity stays.

use baka_runtime::{execute_as, ExecResult, Language, PositionMode, RuntimeConfig};

fn run_with(
    source: &str,
    language: Language,
    name: Option<&str>,
    mode: PositionMode,
) -> ExecResult {
    let config = RuntimeConfig {
        chunk_name: name.map(str::to_string),
        position_mode: mode,
        ..RuntimeConfig::default()
    };
    execute_as(source, language, &config).expect("parse")
}

fn run(source: &str, language: Language, name: &str) -> ExecResult {
    run_with(source, language, Some(name), PositionMode::Reference)
}

fn values(result: &ExecResult) -> Vec<serde_json::Value> {
    assert!(
        result.error.is_none(),
        "unexpected error: {:?} (output: {:?}, unsupported: {:?})",
        result.error,
        result.output,
        result.unsupported
    );
    result.returned_json()
}

#[test]
fn a_string_error_carries_the_short_source_and_line() {
    let source = "local ok, e = pcall(function() error('boom') end)\nreturn ok, e";
    let r = values(&run(source, Language::Lua, "=(test)"));
    assert_eq!(r[0], false);
    assert_eq!(r[1], "(test):1: boom");

    // A file name loses its marker in `short_src`.
    let r = values(&run(source, Language::Lua, "@dir/file.lua"));
    assert_eq!(r[1], "dir/file.lua:1: boom");

    // A plain chunk name is the chunk text, rendered inside `[string "..."]`.
    let r = values(&run(source, Language::Lua, source));
    let expected = format!("[string \"{}...\"]:1: boom", &source[..45]);
    assert_eq!(r[1], expected);

    // Without a configured root name the sandbox keeps its historical
    // unprefixed value.
    let r = values(&run_with(source, Language::Lua, None, PositionMode::Reference));
    assert_eq!(r[1], "boom");
}

#[test]
fn error_levels_count_c_frames_like_the_reference() {
    let source = "local function f() error('nested', 2) end\n                  local ok1, e1 = pcall(error, 'direct')\n                  local ok2, e2 = pcall(error, 'level2', 2)\n                  local ok3, e3 = pcall(f)\n                  local ok4, e4 = pcall(function() error('nested2', 2) end)\n                  return e1, e2, e3, e4";
    let r = values(&run(source, Language::Lua, "=(test)"));
    // The direct callee of `error` is `pcall`, a C frame, so no position.
    assert_eq!(r[0], "direct");
    // Level 2 from a direct `error` call names `pcall`'s caller.
    assert_eq!(r[1], "(test):3: level2");
    // Level 2 from a Lua callee of `pcall` still lands on the C frame.
    assert_eq!(r[2], "nested");
    assert_eq!(r[3], "nested2");
}

#[test]
fn a_runtime_operation_error_is_positioned_at_its_line() {
    let source = "local ok, e = pcall(function()\n  return nil + 1\nend)\nreturn e";
    let r = values(&run(source, Language::Lua, "=(test)"));
    let text = r[0].as_str().expect("a string error");
    assert!(text.starts_with("(test):2: "), "{text}");
}

#[test]
fn assert_keeps_the_second_value_in_lua_and_words_it_in_luau() {
    // PUC Lua raises the second argument itself, including nil, false and a
    // number, and only substitutes text when the argument is absent.
    let lua = values(&run(
        "local a = select(2, pcall(function() assert(false, nil) end))\n         local b = select(2, pcall(function() assert(false, 42) end))\n         local c = select(2, pcall(function() assert(false, false) end))\n         local d = select(2, pcall(function() assert(false) end))\n         return type(a), a, type(b), b, type(c), c, d",
        Language::Lua,
        "=(test)",
    ));
    assert_eq!(lua[0], "nil");
    assert!(lua[1].is_null());
    assert_eq!(lua[2], "number");
    assert_eq!(lua[3], 42);
    assert_eq!(lua[4], "boolean");
    assert_eq!(lua[5], false);
    assert_eq!(lua[6], "(test):4: assertion failed!");

    // Luau defaults an absent or nil message, converts a number to text and
    // refuses any other type with a positioned argument diagnostic.
    let luau = values(&run(
        "local a = select(2, pcall(function() assert(false, nil) end))\n         local b = select(2, pcall(function() assert(false, 42) end))\n         local c = select(2, pcall(function() assert(false, false) end))\n         return type(a), a, type(b), b, c",
        Language::Luau,
        "=(test)",
    ));
    assert_eq!(luau[0], "string");
    assert_eq!(luau[1], "(test):1: assertion failed!");
    assert_eq!(luau[2], "string");
    assert_eq!(luau[3], "(test):2: 42");
    assert_eq!(
        luau[4],
        "(test):3: invalid argument #2 to 'assert' (string expected, got boolean)"
    );
}

#[test]
fn a_luau_number_error_becomes_positioned_text_at_level_one() {
    let r = values(&run(
        "local a = select(2, pcall(function() error(42) end))\n         local b = select(2, pcall(function() error(42, 0) end))\n         return type(a), a, type(b), b",
        Language::Luau,
        "=(test)",
    ));
    assert_eq!(r[0], "string");
    assert_eq!(r[1], "(test):1: 42");
    // Level zero means "no position", so the number is raised unchanged.
    // Luau has only doubles, so the literal stays a float value.
    assert_eq!(r[2], "number");
    assert_eq!(r[3].as_f64(), Some(42.0));

    // PUC Lua never converts a number error object.
    let lua = values(&run(
        "local a = select(2, pcall(function() error(42) end))\n         return type(a), a",
        Language::Lua,
        "=(test)",
    ));
    assert_eq!(lua[0], "number");
    assert_eq!(lua[1], 42);
}

#[test]
fn loaded_chunks_use_their_own_name_and_keep_their_lines() {
    let source = "local f = load(\"error('inner')\", '@inner.lua')\n                  local plain = load(\"error('plain')\")\n                  local ok, e = pcall(f)\n                  local ok2, e2 = pcall(plain)\n                  local g, msg = load('x =', '@bad.lua')\n                  return e, e2, g, msg";
    let r = values(&run(source, Language::Lua, "=(test)"));
    assert_eq!(r[0], "inner.lua:1: inner");
    assert_eq!(r[1], "[string \"error('plain')\"]:1: plain");
    assert!(r[2].is_null());
    let message = r[3].as_str().expect("a load error message");
    assert!(message.starts_with("bad.lua:1: "), "{message}");
}

#[test]
fn a_reader_chunk_defaults_to_the_load_name() {
    let source = "local pieces = { \"error('reader')\" }\n                  local function reader() return table.remove(pieces, 1) end\n                  local f = load(reader)\n                  local ok, e = pcall(f)\n                  return e";
    let r = values(&run(source, Language::Lua, "=(test)"));
    assert_eq!(r[0], "(load):1: reader");
}

#[test]
fn debug_info_reports_the_raw_and_printable_names() {
    let lua = values(&run(
        "local info = debug.getinfo(1, 'Sl')\n         local c = debug.getinfo(print, 'S')\n         return info.source, info.short_src, info.currentline, c.source, c.short_src",
        Language::Lua,
        "@dir/file.lua",
    ));
    assert_eq!(lua[0], "@dir/file.lua");
    assert_eq!(lua[1], "dir/file.lua");
    assert_eq!(lua[2], 1);
    assert_eq!(lua[3], "=[C]");
    assert_eq!(lua[4], "[C]");

    // Luau's `s` option is the short form and its `l` option is the current
    // line for a level and the definition line for a function value.
    let luau = values(&run(
        "local s, line = debug.info(1, 'sl')\n         local fs, fl = debug.info(print, 'sl')\n         local cs, cl = debug.info(0, 'sl')\n         local ms, ml = debug.info(loadstring('return 1'), 'sl')\n         return s, line, fs, fl, cs, cl, ms, ml",
        Language::Luau,
        "=worker",
    ));
    assert_eq!(luau[0], "worker");
    assert_eq!(luau[1], 1);
    assert_eq!(luau[2], "[C]");
    assert_eq!(luau[3], -1);
    // Level zero is the inspecting C function itself, which reports no line.
    assert_eq!(luau[4], "[C]");
    assert_eq!(luau[5], -1);
    // A loaded main function is defined on line one in Luau.
    assert_eq!(luau[6], "[string \"return 1\"]");
    assert_eq!(luau[7], 1);
}

#[test]
fn debug_level_bounds_match_the_reference() {
    // PUC Lua names no function for a negative or too-deep level and returns
    // one nil instead of raising a diagnostic.
    let lua = values(&run(
        "local a = select('#', debug.getinfo(100))
         local b = debug.getinfo(-1)
         return a, b",
        Language::Lua,
        "=(test)",
    ));
    assert_eq!(lua[0], 1);
    assert!(lua[1].is_null());

    // Luau rejects only a negative level; a level past the top returns no
    // values at all, and a fractional subject truncates toward zero.
    let luau = values(&run(
        "local a = select('#', debug.info(100, 's'))
         local ok, e = pcall(debug.info, -1, 's')
         local c = debug.info(0.5, 's')
         return a, ok, e, c",
        Language::Luau,
        "=(test)",
    ));
    assert_eq!(luau[0], 0);
    assert_eq!(luau[1], false);
    assert_eq!(
        luau[2],
        "invalid argument #1 to 'info' (level can't be negative)"
    );
    assert_eq!(luau[3], "[C]");

    // A non-numeric, non-function subject is worded like the reference. The
    // caller of `info` through `pcall` is a C frame, so no position is added.
    let luau = values(&run(
        "local ok, e = pcall(debug.info, true, 's')
         return ok, e",
        Language::Luau,
        "=(test)",
    ));
    assert_eq!(luau[0], false);
    assert_eq!(
        luau[1],
        "invalid argument #1 to 'info' (function or level expected)"
    );
}

#[test]
fn debug_looks_up_a_closure_in_its_own_chunk() {
    let source = "local f = load(\"return function() error('deep') end\", '@mod.lua')()\n                  local info = debug.getinfo(f, 'S')\n                  local ok, e = pcall(f)\n                  return info.source, info.short_src, info.linedefined, e";
    let r = values(&run(source, Language::Lua, "=(test)"));
    assert_eq!(r[0], "@mod.lua");
    assert_eq!(r[1], "mod.lua");
    assert_eq!(r[2], 1);
    assert_eq!(r[3], "mod.lua:1: deep");
}

#[test]
fn a_wrapped_coroutine_rethrows_without_a_second_position() {
    let source = "local w = coroutine.wrap(function() error('co') end)\n                  local ok, e = pcall(w)\n                  return e";
    let r = values(&run(source, Language::Lua, "=(test)"));
    assert_eq!(r[0], "(test):1: co");
}

#[test]
fn an_error_inside_an_xpcall_handler_is_replaced() {
    let r = values(&run(
        "local ok, e = xpcall(function() error('a') end, function() error('b') end)\n         return ok, e",
        Language::Lua,
        "=(test)",
    ));
    assert_eq!(r[0], false);
    assert_eq!(r[1], "error in error handling");
}

#[test]
fn canonical_root_mode_pins_only_root_lines() {
    let source = "local ok, e = pcall(function() error('root') end)\n                  local f = load(\"error('inner')\", '@in.lua')\n                  local _, inner = pcall(f)\n                  return e, inner";
    let r = values(&run_with(source, Language::Lua, Some("=(verify)"), PositionMode::CanonicalRoot));
    assert_eq!(r[0], "(verify):0: root");
    // A `load`ed chunk is never rewritten, so its line stays real.
    assert_eq!(r[1], "in.lua:1: inner");
}
