//! Differential fidelity of the reconstructed source against real Lua 5.4.
//!
//! The engine's own verifier runs the sandbox on both the input and the output,
//! so a transform that agrees with a wrong sandbox and disagrees with the
//! reference compiler passes unnoticed. That is exactly how the assignment
//! store order and two numeric folds shipped wrong. This suite reconstructs a
//! curated deterministic corpus, then runs the input and the printed output
//! under an external Lua 5.4 and requires identical stdout, stderr and exit
//! status.
//!
//! The oracle is optional. Without a Lua 5.4 executable the test reports the
//! skip and passes, so the workspace stays portable. Set `BAKA_LUA` to a
//! specific executable to override the lookup.

use baka_core::{deobfuscate, EngineOptions, Status};
use std::io::Write;
use std::process::{Command, Stdio};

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

/// Run one chunk under the reference interpreter. `lua -` names the chunk
/// `stdin`, so error messages from the input and the output never differ by a
/// temporary filename; the corpus strips the `stdin:N:` prefix where a message
/// is printed on purpose.
fn run_lua(lua: &str, code: &str) -> Option<(bool, String, String)> {
    let mut child = Command::new(lua)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.as_mut()?.write_all(code.as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    ))
}

/// Deterministic, host-free programs that exercise the semantics the
/// transforms model: evaluation order, integer/float edges, strings, tables,
/// metatables, multiple returns, closures, control flow and error handling.
const CASES: &[(&str, &str)] = &[
    (
        "assignment store order",
        "local z = 0\n\
         z, z = 1, 2\n\
         local t = { 0 }\n\
         t[1], t[1] = 10, 20\n\
         local seen = {}\n\
         local sink = setmetatable({}, { __newindex = function(_, k) seen[#seen + 1] = tostring(k) end })\n\
         sink[1], sink[2] = \"a\", \"b\"\n\
         print(z, t[1], table.concat(seen, \",\"))",
    ),
    (
        "mixed arithmetic",
        "print(1 + 2, 1 + 2.0, 7 // 2, -7 // 2, 7 % 3, -7 % 3, 2 ^ 10, 10 / 4)\n\
         print(math.maxinteger + 1 == math.mininteger, math.mininteger // -1)\n\
         print(0x7fffffffffffffff, 0x8000000000000000)",
    ),
    (
        "numeric formatting",
        "print(1e15, 1e16, 1e-4, 1e-5, 1/3, 0.1 + 0.2, -0.0, 3.0)",
    ),
    (
        "number parsing",
        "print(tonumber(\"0x1p4\"), tonumber(\"0x10\"), tonumber(\"nan\"), tonumber(\"inf\"), tonumber(\"  42  \"))\n\
         print(tonumber(\"10\", 2), tonumber(\"z\", 36), tonumber(\"1e9999\") == math.huge)\n\
         print(math.fmod(6, 4), math.type(math.fmod(6, 4)), math.fmod(6.0, 4), math.fmod(-6, 4))\n\
         print(math.sqrt(4), math.sqrt(-1) ~= math.sqrt(-1))",
    ),
    (
        "strings",
        "print((\"abc\"):sub(-10, 10), (\"abc\"):sub(0), (\"abc\"):sub(2, -10))\n\
         print((\"abc\"):rep(0), (\"abc\"):rep(3, \"-\"), (\"x\"):byte(1), string.char(65, 66, 67))\n\
         print(string.format(\"%q\", \"a\\0b\\nc\\255\"))\n\
         print(string.format(\"%.14g\", 0.1), string.format(\"%d\", 42))",
    ),
    (
        "patterns",
        "print(string.find(\"hello world\", \"wor\"))\n\
         print(string.match(\"2024-06-01\", \"(%d+)-(%d+)-(%d+)\"))\n\
         print((string.gsub(\"hello world\", \"(%w+)\", \"%1 %1\")))\n\
         print((string.gsub(\"abc\", \"%w\", function(c) return c:upper() end)))\n\
         print(string.gsub(\"abc\", \"\", \"-\"))",
    ),
    (
        "tables",
        "local t = {1, 2, 3}\n\
         table.insert(t, 4)\n\
         table.insert(t, 1, 0)\n\
         table.remove(t, 2)\n\
         print(#t, table.concat(t, \",\"))\n\
         print(table.unpack(t))\n\
         local ok, e = pcall(table.sort, {3, 1, 2}, function(a, b) return true end)\n\
         print(ok, (tostring(e):gsub(\"^.-:%d+: \", \"\", 1)))",
    ),
    (
        "metatables",
        "local log = {}\n\
         local t = setmetatable({ x = 1 }, {\n\
           __index = function(_, k) return \"missing:\" .. k end,\n\
           __newindex = function(_, k, v) log[#log + 1] = k .. \"=\" .. tostring(v) end,\n\
           __call = function(self, a) return self.x + a end,\n\
           __add = function(a, b) return a.x + b.x end,\n\
         })\n\
         print(t.x, t.y, t(10), (t + { x = 5 }))\n\
         t.a = 1\n\
         t.b = 2\n\
         print(table.concat(log, \",\"))",
    ),
    (
        "pairs metamethod",
        "local t = setmetatable({}, { __pairs = function()\n\
           local done = false\n\
           return function() if done then return nil end done = true return 1, \"a\" end\n\
         end })\n\
         for k, v in pairs(t) do print(k, v) end",
    ),
    (
        "multiple returns",
        "local function three() return 1, 2, 3 end\n\
         local a, b, c, d = three()\n\
         print(a, b, c, d)\n\
         print(three())\n\
         print((three()))\n\
         local t = { three(), three() }\n\
         print(#t, t[1], t[2], t[3], t[4])\n\
         print(select(\"#\", three()), select(2, three()))",
    ),
    (
        "varargs",
        "local function f(...)\n\
           local a, b = ...\n\
           return select(\"#\", ...), a, b, ...\n\
         end\n\
         print(f(1, 2, 3))",
    ),
    (
        "closures",
        "local function counter()\n\
           local n = 0\n\
           return function() n = n + 1 return n end\n\
         end\n\
         local a, b = counter(), counter()\n\
         print(a(), a(), b(), a())",
    ),
    (
        "goto",
        "local sum = 0\n\
         for i = 1, 10 do\n\
           if i % 2 == 0 then goto continue end\n\
           sum = sum + i\n\
           ::continue::\n\
         end\n\
         print(sum)",
    ),
    (
        "pcall and error objects",
        "local ok, e = pcall(function() error(\"boom\") end)\n\
         print(ok, (tostring(e):gsub(\"^.-:%d+: \", \"\", 1)))\n\
         print(xpcall(function() error({ code = 7 }) end, function(v) return v.code end))\n\
         print(pcall(function(a, b) return a + b end, 3, 4))\n\
         local ok2, e2 = pcall(function() error(nil) end)\n\
         print(ok2, e2 == nil)",
    ),
    (
        "load",
        "local f, err = load(\"return 1 + 2\")\n\
         print(type(f), err, f())\n\
         local g = load(\"return ...\", \"chunk\", \"t\")\n\
         print(g(1, 2))\n\
         local bad, msg = load(\"return +\")\n\
         print(type(bad), (tostring(msg):gsub(\"^.*:%d+: \", \"\", 1)))",
    ),
    (
        "utf8",
        "print(utf8.char(65, 0x20AC, 0x1F600))\n\
         print(utf8.codepoint(\"A\u{20AC}\u{1F600}\", 1, -1))\n\
         print(utf8.len(\"A\u{20AC}\u{1F600}\"))\n\
         local n = 0\n\
         for _, c in utf8.codes(\"A\u{20AC}\u{1F600}\") do n = n + c end\n\
         print(n)",
    ),
    (
        "os.date in UTC",
        "print(os.date(\"!%Y-%m-%d %H:%M:%S\", 0))\n\
         local t = os.date(\"!*t\", 1234567890)\n\
         print(t.year, t.month, t.day, t.hour, t.min, t.sec, t.wday, t.yday, t.isdst)",
    ),

    (
        "integer identity",
        "print(1 == 1.0, 1 < 1.5, math.maxinteger + 0.0 == math.maxinteger)\n\
         print(math.tointeger(3.0), math.tointeger(3.5), math.type(3), math.type(3.0))",
    ),

];

#[test]
fn reconstructed_output_matches_reference_lua() {
    let Some(lua) = lua_command() else {
        eprintln!("skipping host reference: no lua executable found (set BAKA_LUA)");
        return;
    };
    let version = Command::new(&lua)
        .arg("-e")
        .arg("io.write(_VERSION)")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    if !version.starts_with("Lua 5.4") {
        eprintln!("skipping host reference: need Lua 5.4, found {version:?}");
        return;
    }

    let mut failures = Vec::new();
    for &(name, src) in CASES {
        let report = deobfuscate(src, &EngineOptions::default());
        if report.status != Status::Verified {
            failures.push(format!(
                "{name}: the engine did not verify the reconstruction\nstatus: {:?}\n{:#?}\noutput:\n{}",
                report.status, report.diagnostics, report.code
            ));
            continue;
        }
        let Some((host_ok, host_out, host_err)) = run_lua(&lua, src) else {
            failures.push(format!("{name}: could not run the input under {lua}"));
            continue;
        };
        let Some((out_ok, out_out, out_err)) = run_lua(&lua, &report.code) else {
            failures.push(format!("{name}: could not run the reconstruction under {lua}"));
            continue;
        };
        if host_ok != out_ok || host_out != out_out || host_err != out_err {
            failures.push(format!(
                "{name}: the reconstruction differs under reference Lua\n\
                 --input--\n{src}\n--output--\n{}\n--host--\n{host_out}{host_err}\n--reconstruction--\n{out_out}{out_err}",
                report.code
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} reference cases differ:\n\n{}",
        failures.len(),
        CASES.len(),
        failures.join("\n\n")
    );
}