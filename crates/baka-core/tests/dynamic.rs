//! The dynamic environment probe: when static rewriting cannot resolve a
//! loader, executing the original must reveal the chunk it builds without
//! changing the deterministic output.

use baka_core::{deobfuscate, EngineOptions, Status};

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
fn reconstructs_a_captured_chunk_at_depth_one() {
    let source = r#"
local arg = ...
local n = tonumber(arg)
local payload = "local a = 40\nreturn a + " .. (n or 2)
local f = load(payload)
print(f())
"#;
    let options = EngineOptions {
        verify: true,
        dynamic: true,
        dynamic_depth: 1,
        ..EngineOptions::default()
    };
    let report = deobfuscate(source, &options);
    let chunk = report
        .dynamic
        .iter()
        .find(|chunk| chunk.code.contains("local a = 40"))
        .expect("the runtime-built payload chunk");
    let recovered = chunk
        .recovered
        .as_ref()
        .expect("the captured payload was reconstructed");
    assert_eq!(recovered.status, Status::Verified);
    assert!(
        recovered.code.contains("42"),
        "expected the folded payload, got:\n{}",
        recovered.code
    );
}

#[test]
fn a_loader_inside_a_captured_chunk_is_followed_at_depth_two() {
    let source = r#"
local arg = ...
local loader = "return load(\"return \" .. tostring((...)))()--" .. tostring(arg or "")
local f = load(loader)
return f
"#;
    let options = EngineOptions {
        verify: true,
        dynamic: true,
        dynamic_depth: 2,
        ..EngineOptions::default()
    };
    let report = deobfuscate(source, &options);
    let outer = report
        .dynamic
        .iter()
        .find(|chunk| chunk.code.contains("tostring((...))"))
        .expect("the loader chunk the original built");
    let recovered = outer
        .recovered
        .as_ref()
        .expect("the loader chunk was reconstructed");
    let inner = recovered
        .dynamic
        .iter()
        .find(|chunk| chunk.code.trim_start().starts_with("return"))
        .expect("the chunk the reconstructed loader builds");
    assert!(
        inner.recovered.is_some(),
        "depth two should reconstruct the chunk the loader builds, got: {:?}",
        recovered.dynamic
    );
}

#[test]
fn a_truncated_chunk_is_reported_but_not_reconstructed() {
    let source = r#"
local padding = string.rep("x", 70000)
local payload = "return 7 --" .. padding
local f = load(payload)
return f
"#;
    let options = EngineOptions {
        verify: false,
        dynamic: true,
        dynamic_depth: 1,
        ..EngineOptions::default()
    };
    let report = deobfuscate(source, &options);
    let chunk = report
        .dynamic
        .iter()
        .find(|chunk| chunk.truncated)
        .expect("a truncated captured chunk");
    assert!(
        chunk.recovered.is_none(),
        "a prefix of a longer text must not be reconstructed"
    );
}

#[test]
fn environment_identity_reaches_the_loader_probe() {
    // The annotation makes this a Luau chunk, and the Luau surface hides the
    // Lua-only `load` exactly as Roblox does. A Roblox loader therefore uses
    // `loadstring`; the probe must observe the chunk only when the configured
    // place passes the gate.
    let source = r#"
local place: number = game.PlaceId
if place ~= 424242 then
    return
end
local arg = ...
local payload = "return " .. tostring(arg or 7)
print(loadstring(payload)())
"#;
    let with_place = EngineOptions {
        verify: false,
        dynamic: true,
        place_id: 424_242,
        ..EngineOptions::default()
    };
    let report = deobfuscate(source, &with_place);
    assert!(
        !report.dynamic.is_empty(),
        "a loader that gates on the configured place must reach its payload"
    );

    let without_place = EngineOptions { verify: false, dynamic: true, ..EngineOptions::default() };
    let report = deobfuscate(source, &without_place);
    assert!(
        report.dynamic.is_empty(),
        "the anonymous place must take the early-return path, got {:?}",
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
