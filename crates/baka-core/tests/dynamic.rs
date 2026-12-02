//! The dynamic environment probe: when static rewriting cannot resolve a
//! loader, executing the original must reveal the chunk it builds without
//! changing the deterministic output.

use baka_core::{deobfuscate, EngineOptions};

fn opts() -> EngineOptions {
    EngineOptions { verify: false, ..EngineOptions::default() }
}

#[test]
fn captures_a_chunk_built_from_runtime_input() {
    let source = r#"
local arg = ...
local chunk = "return " .. tostring(arg)
local f = load(chunk)
print(f())
"#;
    let report = deobfuscate(source, &opts());
    assert!(
        report.dynamic.iter().any(|c| c.code.contains("return nil")),
        "expected the runtime-built chunk, got {:?}",
        report.dynamic
    );
    assert!(report.dynamic[0].via_load);
    assert!(report.dynamic[0].compiled);
    assert!(!report.dynamic[0].truncated);
    // The vararg profiles also capture the chunk built from an integer input.
    assert!(
        report.dynamic.iter().any(|c| c.code == "return 1"),
        "expected the integer profile chunk, got {:?}",
        report.dynamic
    );
}

#[test]
fn captures_a_reader_built_chunk() {
    let source = r#"
local parts = {"return ", "7"}
local i = 0
local f = load(function()
  i = i + 1
  return parts[i]
end)
print(f())
"#;
    let report = deobfuscate(source, &opts());
    assert!(
        report.dynamic.iter().any(|c| c.code.contains("return 7")),
        "expected the reader chunk, got {:?}",
        report.dynamic
    );
}

#[test]
fn dynamic_probe_can_be_disabled() {
    let source = r#"
local arg = ...
local f = load("return " .. tostring(arg))
print(f())
"#;
    let options = EngineOptions { verify: false, dynamic: false, ..EngineOptions::default() };
    let report = deobfuscate(source, &options);
    assert!(report.dynamic.is_empty());
}
