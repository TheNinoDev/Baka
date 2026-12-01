//! Differential conformance against a real Lua 5.4 interpreter.
//!
//! BAKA's runtime implements the Lua standard library itself, so behavioural
//! drift is a real risk. Every snippet in `data/lua_conformance.lua.txt` is
//! deterministic and host-free; this test runs each one with an external
//! `lua` binary and with the sandbox interpreter and compares stdout exactly.
//!
//! The oracle is optional. When no Lua executable is available (or the one on
//! `PATH` is not 5.4) the test reports the skip and passes, so the workspace
//! stays portable. Set `BAKA_LUA` to a specific executable to override the
//! lookup. Run with `--nocapture` to see the skip reason.

use baka_runtime::{execute, RunStatus, RuntimeConfig};
use std::io::Write;
use std::process::{Command, Stdio};

const CORPUS: &str = include_str!("data/lua_conformance.lua.txt");

fn lua_command() -> Option<String> {
    if let Ok(path) = std::env::var("BAKA_LUA") {
        if !path.trim().is_empty() {
            return Some(path);
        }
    }
    for name in ["lua", "lua5.4", "lua54"] {
        let ok = Command::new(name)
            .arg("-v")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(name.to_string());
        }
    }
    None
}

fn capture(command: &mut Command) -> Option<(bool, String, String)> {
    let output = command.output().ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    ))
}

fn run_lua(lua: &str, code: &str) -> Option<(bool, String, String)> {
    // `lua -` reads the chunk from standard input, so the source never goes
    // through a shell and no temporary file is involved.
    let mut child = Command::new(lua)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    child
        .stdin
        .as_mut()?
        .write_all(code.as_bytes())
        .ok()?;
    let output = child.wait_with_output().ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    ))
}

#[test]
fn conformance_matches_lua_54() {
    let Some(lua) = lua_command() else {
        eprintln!("skipping Lua conformance: no lua executable found (set BAKA_LUA)");
        return;
    };
    let Some((true, version, _)) = capture(Command::new(&lua).arg("-e").arg("io.write(_VERSION)")) else {
        eprintln!("skipping Lua conformance: {lua} did not run");
        return;
    };
    if !version.starts_with("Lua 5.4") {
        eprintln!("skipping Lua conformance: need Lua 5.4, found {version}");
        return;
    }

    let corpus = CORPUS.replace("\r\n", "\n");
    let config = RuntimeConfig::default();
    let mut failures = Vec::new();
    let mut cases = 0;

    for (index, snippet) in corpus.split("\n@@@\n").enumerate() {
        let snippet = snippet.trim();
        if snippet.is_empty() {
            continue;
        }
        cases += 1;

        let Some((ok, lua_stdout, lua_stderr)) = run_lua(&lua, snippet) else {
            failures.push(format!("case {}: could not run lua", index + 1));
            continue;
        };
        if !ok {
            failures.push(format!(
                "case {}: lua failed: {}\n{snippet}",
                index + 1,
                lua_stderr.trim()
            ));
            continue;
        }

        let result = execute(snippet, &config).expect("parse conformance snippet");
        if result.status != RunStatus::Completed {
            failures.push(format!(
                "case {}: sandbox reported {:?} (error {:?})\n{snippet}",
                index + 1,
                result.status,
                result.error
            ));
            continue;
        }
        let sandbox_stdout = result.output.join("\n");
        if lua_stdout.trim_end_matches('\n') != sandbox_stdout.trim_end_matches('\n') {
            failures.push(format!(
                "case {}: output differs\n--- lua ---\n{}\n--- baka ---\n{}\n--- source ---\n{}",
                index + 1,
                lua_stdout.trim_end_matches('\n'),
                sandbox_stdout.trim_end_matches('\n'),
                snippet
            ));
        }
    }

    assert!(cases > 0, "conformance corpus is empty");
    assert!(
        failures.is_empty(),
        "{} of {} conformance cases differ from Lua 5.4:\n\n{}",
        failures.len(),
        cases,
        failures.join("\n\n")
    );
}
