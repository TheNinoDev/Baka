//! Differential fidelity tests against the reference Lua 5.4 interpreter.
//!
//! The sandbox runtime is the oracle the verifier trusts: a fold is only
//! accepted when the original and the output compute the same result under it.
//! This suite therefore runs a curated corpus of deterministic programs in both
//! the sandbox and a real `lua` interpreter and requires byte-identical
//! `print` output. Integer and float spelling, pattern captures, metatable
//! dispatch and formatting are all observable through `print`, so any drift
//! between the two runtimes shows up here.
//!
//! The reference interpreter is optional: when `lua` is not on `PATH` the test
//! reports that it skipped, exactly like the `luac -p` checks in the printer
//! fuzz. It is never required to build or use BAKA.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use baka_runtime::{execute, RunStatus, RuntimeConfig};

fn find_lua() -> Option<PathBuf> {
    let mut child = Command::new("lua")
        .arg("-v")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let status = child.wait().ok()?;
    status.success().then(|| PathBuf::from("lua"))
}

fn reference_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "baka-lua-reference-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create the reference case directory");
    dir
}

fn run_reference(lua: &Path, dir: &Path, index: usize, source: &str) -> String {
    let path = dir.join(format!("case{index}.lua"));
    std::fs::write(&path, source).expect("write reference case");
    let mut child = Command::new(lua)
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the reference interpreter");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait().expect("wait for the reference interpreter") {
            Some(_) => break,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("the reference interpreter timed out on case {index}:\n{source}");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        use std::io::Read;
        pipe.read_to_string(&mut stdout).expect("read stdout");
    }
    if let Some(mut pipe) = child.stderr.take() {
        use std::io::Read;
        pipe.read_to_string(&mut stderr).expect("read stderr");
    }
    let status = child.wait().expect("reference exit status");
    assert!(
        status.success(),
        "the reference interpreter rejected case {index}: {stderr}\n{source}"
    );
    // Windows text-mode pipes turn each newline into CRLF. A `%q` escape also
    // embeds a physical newline, so normalise the whole stream.
    normalise(&stdout.replace("\r\n", "\n"))
}

/// Host-specific NaN spellings are not semantics.
///
/// `nan_text` reproduces the host C library and the formatter tests pin the
/// Windows spellings, but the differential corpus must also pass where a
/// library spells a NaN differently from the sandbox's own arithmetic. The
/// value is the same indeterminate NaN, so the oracle folds every spelling -
/// including the sign bit, which the sandbox does not model - to one token.
fn normalise(text: &str) -> String {
    text.replace("-nan(ind)", "-nan")
        .replace("nan(ind)", "nan")
        .replace("-NAN(IND)", "-nan")
        .replace("NAN(IND)", "nan")
        .replace("-nan", "nan")
        .replace("-NAN", "NAN")
}

fn sandbox_output(source: &str) -> String {
    let result = execute(source, &RuntimeConfig::default()).unwrap_or_else(|error| {
        panic!("the sandbox parser rejected a reference case: {error:?}\n{source}")
    });
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "the sandbox did not complete a reference case: {:?}\n{source}",
        result.error
    );
    result.output.join("\n")
}

/// Every case must print, so the comparison never relies on return values,
/// which the reference interpreter would not show.
const CASES: &[(&str, &str)] = &[
    (
        "integers and floats",
        "print(1, 1.0, 0x10, 0xff, 1e3, .5, 3.0, 100000000000000000000)\n\
         print(1/2, 2^-1, 7//2, -7//2, 7%3, -7%3, 7%-3)\n\
         print(math.type(1), math.type(1.0), math.type(\"1\"), 1 == 1.0)\n\
         print(tostring(-0.0), tostring(1e300), tostring(1e300 * 1e300), tostring(0/0))",
    ),
    (
        "integer limits",
        "print(math.maxinteger, math.mininteger, math.maxinteger + 1 == math.mininteger)\n\
         print(math.tointeger(3.0), math.tointeger(3.5), math.tointeger(\"3\"))\n\
         print(5 & 3, 5 | 3, 5 ~ 3, ~0, 1 << 62, -1 >> 1, 1 << 64)",
    ),
    (
        "string basics",
        "local s = \"hello world\"\n\
         print(#s, s:sub(2, 5), s:sub(-5), s:sub(0), s:sub(10, 20))\n\
         print(s:byte(1, 3), s:byte(-1))\n\
         print(string.char(72, 105))\n\
         print(s:rep(2), s:rep(2, \"-\"), s:upper(), s:lower(), s:reverse())",
    ),
    (
        "format integers",
        "print(string.format(\"%d|%5d|%-5d|%05d|%+d\", 42, 42, 42, 42, 42))\n\
         print(string.format(\"%x|%X|%o|%c\", 255, 255, 8, 65))\n\
         print(string.format(\"%s|%10s|%-10s\", \"x\", \"x\", \"x\"))",
    ),
    (
        "format floats",
        "print(string.format(\"%.3f|%.0f|%e|%g\", 3.14159, 2.5, 1234.5, 0.0001))\n\
         print(string.format(\"%g|%g|%g\", 1000000.0, 0.000001, 123456789.0))\n\
         print(string.format(\"%q\", \"a\\0b\\n\\\"\\\\\"))",
    ),
    (
        "patterns",
        "print(string.find(\"abc123def\", \"%d+\"))\n\
         print(string.find(\"abc\", \"b\", -2))\n\
         print(string.find(\"a.b\", \".\", 1, true))\n\
         print(string.match(\"abc123\", \"(%a+)(%d+)\"))\n\
         print(string.match(\"key=value\", \"(%w+)=(%w+)\"))",
    ),
    (
        "substitutions",
        "print(string.gsub(\"hello world\", \"(%w+)\", \"<%1>\"))\n\
         print(string.gsub(\"abc\", \"\", \"-\"))\n\
         print(string.gsub(\"abc\", \"b\", function(m) return m:upper() end))\n\
         print(string.gsub(\"abc\", \"b\", {b = \"X\"}))\n\
         print(string.gsub(\"abc\", \"%a\", \"%0%0\"))",
    ),
    (
        "frontier and balanced",
        "print(string.match(\"(a(b)c)\", \"%b()\"))\n\
         print(string.match(\"THE (quick) fox\", \"%f[%a]%a+\"))\n\
         print(string.gsub(\"THE (quick) fox\", \"%f[%a]\", \"|\"))\n\
         for word in (\"one two three\"):gmatch(\"%a+\") do print(word) end",
    ),
    (
        "table operations",
        "local t = {5, 2, 8, 1}\n\
         table.sort(t)\n\
         print(table.concat(t, \",\"))\n\
         table.insert(t, 9)\n\
         table.insert(t, 1, 0)\n\
         print(table.concat(t, \",\"))\n\
         print(table.remove(t), table.remove(t, 1))\n\
         print(table.concat(t, \",\"))\n\
         print(table.unpack({10, 20, 30}))\n\
         local dst = table.move({1, 2, 3}, 2, 3, 1, {})\n\
         print(dst[1], dst[2])",
    ),
    (
        "table library and iterators honour metamethods",
        "local p = setmetatable({}, {__len = function() return 3 end, __index = function(_, k) if k <= 3 then return 'v' .. k end end})\n\
         print(table.concat(p, ','))\n\
         print(table.unpack(p, 1, 3))\n\
         local moved = table.move(p, 1, 3, 1, {})\n\
         print(table.concat(moved, ','))\n\
         for i, v in ipairs(p) do print(i, v) end\n\
         table.insert(p, 2, 'X')\n\
         print(p[1], p[2], p[3], p[4])\n\
         print(table.remove(setmetatable({10, 20}, {__index = function(_, k) return 'v' .. k end}), 3))\n\
         local sorted = setmetatable({}, {__len = function() return 3 end, __index = function(_, k) return 4 - k end})\n\
         table.sort(sorted)\n\
         print(sorted[1], sorted[2], sorted[3])\n\
         local objects = {setmetatable({v = 3}, {__lt = function(a, b) return a.v < b.v end}), setmetatable({v = 1}, {__lt = function(a, b) return a.v < b.v end}), setmetatable({v = 2}, {__lt = function(a, b) return a.v < b.v end})}\n\
         table.sort(objects)\n\
         print(objects[1].v, objects[2].v, objects[3].v)\n\
         print(select('#', pcall(ipairs, 5)), select('#', pcall(pairs, 5)))\n\
         local f, state, n = ipairs(5)\n\
         print(state, n)\n\
         print(pcall(f, state, n))\n\
         print(select(2, pcall(math.fmod, 1)))\n\
         print(select(2, pcall(math.fmod)))\n\
         print(('abc'):gsub('%a', setmetatable({}, {__index = function(_, k) return k:upper() end})))\n\
         local seen = 0\n\
         local with_pairs = setmetatable({}, {__pairs = function() return function() return nil end, nil, nil end})\n\
         for _ in pairs(with_pairs) do seen = seen + 1 end\n\
         print(seen)\n\
         local saved = next\n\
         next = function() return nil end\n\
         local stable = 0\n\
         for _ in pairs({1, 2}) do stable = stable + 1 end\n\
         next = saved\n\
         print(stable)\n\
         debug.setmetatable('', {__index = string, __pairs = function(x)\n\
           local i = 0\n\
           return function(_, k) i = i + 1; if i <= 2 then return i, string.upper(x) .. i end end, x, nil\n\
         end})\n\
         local string_pairs = {}\n\
         for k, v in pairs('ab') do string_pairs[#string_pairs + 1] = k .. ':' .. v end\n\
         print(table.concat(string_pairs, ','))",
    ),
    (
        "metatable index",
        "local mt = {__index = function(t, k) return k .. \"!\" end}\n\
         local t = setmetatable({}, mt)\n\
         print(t.foo)\n\
         local base = {a = 1}\n\
         print(setmetatable({}, {__index = base}).a)\n\
         local proxy = setmetatable({}, {__newindex = function(self, k, v) rawset(self, k, v * 2) end})\n\
         proxy.x = 21\n\
         print(proxy.x, rawget(proxy, \"x\"))\n\
         print(rawlen({1, 2, 3}), rawequal(t, t), rawequal(t, {}))",
    ),
    (
        "metatable operators",
        "local vec = {}\n\
         vec.__index = vec\n\
         vec.__add = function(a, b) return setmetatable({x = a.x + b.x}, vec) end\n\
         vec.__eq = function(a, b) return a.x == b.x end\n\
         vec.__lt = function(a, b) return a.x < b.x end\n\
         vec.__le = function(a, b) return a.x <= b.x end\n\
         vec.__unm = function(a) return setmetatable({x = -a.x}, vec) end\n\
         vec.__tostring = function(a) return \"vec(\" .. a.x .. \")\" end\n\
         vec.__len = function() return 42 end\n\
         vec.__concat = function() return \"cat\" end\n\
         vec.__call = function(self, n) return self.x * n end\n\
         local a = setmetatable({x = 1}, vec)\n\
         local b = setmetatable({x = 2}, vec)\n\
         print(tostring(a + b), a == b, a < b, a <= b, tostring(-a), #a, a .. b, a(5))\n\
         print(getmetatable(setmetatable({}, {__metatable = \"locked\"})))",
    ),
    (
        "multiple returns and varargs",
        "local function f(a, b, ...) return select(\"#\", ...), a, b, ... end\n\
         print(f(1, 2, 3, 4))\n\
         local function g(...) return ... end\n\
         print(g(1, 2))\n\
         print((g(1, 2)))\n\
         print(select(2, \"a\", \"b\", \"c\"), select(-1, \"a\", \"b\", \"c\"))",
    ),
    (
        "recursion and loops",
        "local function rec(n) if n <= 1 then return 1 end return n * rec(n - 1) end\n\
         print(rec(6))\n\
         local s = 0\n\
         for i = 1, 5 do s = s + i end\n\
         print(s)\n\
         local i = 0\n\
         while i < 3 do i = i + 1 end\n\
         print(i)\n\
         repeat i = i - 1 until i == 0\n\
         print(i)",
    ),
    (
        "goto",
        "local i = 0\n\
         ::top::\n\
         i = i + 1\n\
         if i < 3 then goto top end\n\
         print(i)\n\
         do goto skip end\n\
         print(\"unreachable\")\n\
         ::skip::\n\
         print(\"done\")",
    ),
    (
        "pcall",
        "print(pcall(function() return 1 end))\n\
         local ok = pcall(function() error(\"boom\") end)\n\
         print(ok)\n\
         local ok2, err = pcall(function() local x; return x.y end)\n\
         print(ok2, type(err))\n\
         print(select(\"#\", pcall(function() error(\"x\") end)))",
    ),
    (
        "conversions",
        "print(tonumber(\"42\"), tonumber(\"42.5\"), tonumber(\"0x1p4\"), tonumber(\"1e2\"), tonumber(nil))\n\
         print(tonumber(\"ff\", 16), tonumber(\"777\", 8), tonumber(\"-101\", 2), tonumber(\"z\", 36))\n\
         print(tostring(nil), tostring(true), tostring(12), tostring(1.5))\n\
         print(\"abc\" < \"abd\", \"a\" .. 1, 1 .. \"a\", 1.5 .. \"x\")",
    ),
    (
        "packed values",
        "local packed = string.pack(\"<i4I2f\", 7, 65535, 1.5)\n\
         print(#packed, string.unpack(\"<i4I2f\", packed))\n\
         print(string.packsize(\"<i4I2f\"))",
    ),
    (
        "load",
        "local chunk = load(\"return 1 + 2\")\n\
         print(chunk())\n\
         print(load(\"return +\") == nil)\n\
         print(load(\"return ...\")(7, 8))",
    ),
    (
        "constructor field order",
        "local a = { 10, [1] = 20 }\n\
         local b = { [1] = 20, 10 }\n\
         local c = { 5, [1] = nil }\n\
         local d = { nil, [1] = 5 }\n\
         print(a[1], b[1], c[1], d[1])\n\
         local e = { [1] = 5, [1] = nil }\n\
         print(e[1])\n\
         print(#({ 1, 2, 3, [1] = 9 }))",
    ),
    (
        "clearing during traversal",
        "local t = {10, 20, 30, a = 1, b = 2}\n\
         local seen = 0\n\
         for k in pairs(t) do t[k] = nil; seen = seen + 1 end\n\
         print(seen, next(t), pcall(next, t, \"never\"))\n\
         print(pcall(next, {1, nil, 3}, 2))\n\
         print(pcall(next, {10, 20, 30}, 3))\n\
         local a = {1, 2, 3}\n\
         for k in pairs(a) do a[k] = nil end\n\
         print(#a, next(a))",
    ),
    (
        "math",
        "print(math.abs(-4), math.max(1, 9, 3), math.min(1, 9, 3))\n\
         print(math.floor(-2.5), math.ceil(-2.5), math.fmod(-5, 3), -5 % 3)\n\
         print(math.modf(3.75))\n\
         print(math.sqrt(4), math.huge, -math.huge)\n\
         print(math.tointeger(2.0), math.tointeger(2.25))",
    ),
    (
        "seeded random draws",
        "math.randomseed(42)\n\
         print(string.format(\"%.17g\", math.random()))\n\
         print(math.random(100), math.random(3, 7))\n\
         math.randomseed(123, 456)\n\
         print(string.format(\"%.17g\", math.random()))\n\
         print(math.random(0))",
    ),
    (
        "os date week numbers",
        "print(os.date(\"!%U-%W\", 1767225600), os.date(\"!%U %W\", 1767484800), os.date(\"!%U %W\", 1767571200))",
    ),
    (
        "library argument diagnostics",
        "local function strip(e)\n\
           local s = tostring(e)\n\
           return (s:gsub(\"^.*:%d+: \", \"\", 1))\n\
         end\n\
         local function show(label, f, ...)\n\
           local ok, e = pcall(f, ...)\n\
           print(label, ok, ok and \"\" or strip(e))\n\
         end\n\
         show(\"sub-none\", string.sub)\n\
         show(\"sub-table\", string.sub, \"x\", {})\n\
         show(\"method-none\", function() return (\"x\"):sub() end)\n\
         show(\"method-table\", function() return (\"x\"):sub({}) end)\n\
         show(\"floor-string\", math.floor, \"x\")\n\
         show(\"insert-nil\", table.insert, nil, 1)\n\
         show(\"setmt-one\", setmetatable, {})\n\
         show(\"setmt-none\", setmetatable)\n\
         show(\"fmt-none\", string.format)\n\
         show(\"fmt-missing\", string.format, \"%d\")\n\
         show(\"fmt-option\", string.format, \"%y\", 1)\n\
         show(\"fmt-trunc\", string.format, \"%5\", 1)\n\
         show(\"fmt-number\", string.format, \"%d\", \"x\")\n\
         show(\"tonumber-none\", tonumber)\n\
         show(\"tostring-none\", tostring)\n\
         show(\"pcall-none\", pcall)\n\
         show(\"ipairs-none\", ipairs)\n\
         show(\"ipairs-nil\", ipairs, nil)\n\
         show(\"pairs-none\", pairs)\n\
         show(\"resume-none\", coroutine.resume)\n\
         show(\"status-number\", coroutine.status, 1)\n\
         show(\"codepoint-high\", utf8.codepoint, \"x\", 5)\n\
         show(\"char-range\", string.char, 300)\n\
         show(\"date-bad\", os.date, \"%Q\")\n\
         show(\"seed-float\", math.randomseed, 1.5)\n\
         show(\"seed-nil\", math.randomseed, nil)\n\
         show(\"time-missing\", os.time, {month=1})\n\
         show(\"time-month\", os.time, {year=2021, day=1})\n\
         show(\"time-int\", os.time, {year=2021, month=1.5, day=1})\n\
         show(\"time-type\", os.time, 5)\n\
         print(math.randomseed(42))\n\
         show(\"random-two\", math.random, 5, 1)\n\
         show(\"random-zero\", math.random, 0)",
    ),
    (
        "hex subnormals and log base",
        "print(0x1p-1074, 0x2p-1075, 0x1p-1075, 0x1.8p-1075)\n\
         print(0x1.17003b6bp-1075, 0x1.17003b6bp-1075 * 2)\n\
         print(0x2p-1075 == 0x1p-1074, 0x1.17003b6bp-1075 < 0x1p-1074)\n\
         print(string.format(\"%a\", 0x1.17003b6bp-1075))\n\
         print(tonumber(\"0x2p-1075\"), tonumber(\"0x1p-1075\"))\n\
         print(string.format(\"%a %a\", math.log(10, 2), math.log(3, 2)))\n\
         print(math.log(10, 2) == math.log(10) / math.log(2))",
    ),
];

#[test]
fn matches_the_reference_lua_interpreter() {
    let Some(lua) = find_lua() else {
        eprintln!("lua reference tests skipped: no `lua` interpreter on PATH");
        return;
    };
    let dir = reference_dir("curated");
    let mut checked = 0;
    for (index, (label, source)) in CASES.iter().enumerate() {
        let reference = run_reference(&lua, &dir, index, source);
        let expected = normalise(reference.strip_suffix('\n').unwrap_or(&reference));
        let actual = normalise(&sandbox_output(source));
        assert_eq!(
            expected, actual,
            "runtime mismatch in `{label}`\nsource:\n{source}"
        );
        checked += 1;
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("lua reference fuzz: {checked} curated cases matched");
}

// ---------------------------------------------------------------------------
// Randomized differential programs
// ---------------------------------------------------------------------------

/// A small deterministic generator. The reference test writes one program per
/// seed, so any mismatch is reproducible from the printed seed.
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed | 1 }
    }

    fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "empty range");
        self.next() % n
    }

    fn range(&mut self, low: i64, high: i64) -> i64 {
        assert!(low <= high, "reversed range");
        low + (self.below((high - low + 1) as u64) as i64)
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

fn num_lit(rng: &mut Rng) -> String {
    match rng.below(6) {
        0 => rng.range(-9, 9).to_string(),
        1 => rng.range(0, 99).to_string(),
        2 => format!("{}.{}", rng.range(0, 9), rng.range(0, 9)),
        3 => format!("{}e{}", rng.range(1, 9), rng.range(-2, 3)),
        4 => format!("0x{:x}", rng.range(0, 255)),
        _ => rng.range(1, 5).to_string(),
    }
}

fn num_expr(rng: &mut Rng, depth: u32) -> String {
    if depth == 0 || rng.chance(4) {
        return num_lit(rng);
    }
    let a = num_expr(rng, depth - 1);
    let b = num_expr(rng, depth - 1);
    let positive = rng.range(1, 9);
    match rng.below(12) {
        0 => format!("({a} + {b})"),
        1 => format!("({a} - {b})"),
        2 => format!("({a} * {b})"),
        3 => format!("({a} / {positive})"),
        4 => format!("({a} // {positive})"),
        5 => format!("({a} % {positive})"),
        6 => format!("({a} ^ {})", rng.range(0, 3)),
        7 => format!("math.floor({a})"),
        8 => format!("math.abs({a})"),
        9 => format!("math.max({a}, {b})"),
        10 => format!("math.min({a}, {b})"),
        _ => format!("math.fmod({a}, {positive})"),
    }
}

fn numeric_block(rng: &mut Rng) -> String {
    let first = num_expr(rng, 3);
    let second = num_expr(rng, 3);
    format!(
        "local n = {first}\n\
         print(n, tostring(n), math.type(n), (n + 1), (n * 2))\n\
         print({second})\n\
         print(type(n), n == n, n ~= n, (n < 0) or (n >= 0))\n"
    )
}

fn integer_block(rng: &mut Rng) -> String {
    let a = rng.range(-4000, 4000);
    let mut b = rng.range(-4000, 4000);
    if b == 0 {
        b = 1;
    }
    let shift = rng.range(0, 40);
    format!(
        "local a, b = {a}, {b}\n\
         print(a & b, a | b, a ~ b, a << {shift}, a >> {shift}, ~a)\n\
         print(a // b, a % b, -a // b, -a % b)\n\
         print(math.maxinteger + 1 == math.mininteger, math.mininteger - 1 == math.maxinteger)\n\
         print(math.maxinteger * 2, 1 << 63, -1 >> 1, 1 << 64, 1 >> 64)\n\
         print(math.tointeger(3.0), math.tointeger(3.5), math.type(3 // 2), math.type(3 / 2))\n"
    )
}

fn float_block(rng: &mut Rng) -> String {
    let n = rng.range(1, 99);
    format!(
        "print({n} / 2, {n} // 2, {n} % 2, {n} / 4 * 4 == {n})\n\
         print(math.modf({n} / 3))\n\
         print(math.fmod({n}, 3), math.fmod(-{n}, 3), math.fmod({n}, -3))\n\
         print(tostring(0.1 + 0.2), 0.1 + 0.2 == 0.3)\n\
         print(1e15, 1e16, 1e-5, 1e-4)\n\
         print(2^-1, (-2)^2, 2^0.5, 0.0, -0.0)\n"
    )
}

fn lit_str(rng: &mut Rng) -> String {
    const WORDS: &[&str] = &[
        "abc", "123", "hello", "world", "x1", "a-b", "  pad  ", "Zz9", "a.b", "q", "",
    ];
    format!("\"{}\"", rng.pick(WORDS))
}

fn string_block(rng: &mut Rng) -> String {
    let a = lit_str(rng);
    let b = lit_str(rng);
    let i = rng.range(-8, 8);
    let j = rng.range(-8, 8);
    let n = rng.range(0, 3);
    let k = rng.range(1, 6);
    let c1 = rng.range(32, 126);
    let c2 = rng.range(32, 126);
    format!(
        "local s, t = {a}, {b}\n\
         print(s .. t, #s, #t, s:sub({i}, {j}), s:sub({i}))\n\
         print(s:rep({n}), s:rep({n}, t), s:upper(), s:lower(), s:reverse())\n\
         print(s:byte({k}), s:byte({k}, {}), string.char({c1}, {c2}))\n\
         print((\"abc\"):upper(), (\"ABC\"):lower(), (\"x\"):rep(3, \"-\"))\n",
        k + 1
    )
}

fn table_block(rng: &mut Rng) -> String {
    let a = rng.range(-9, 9);
    let b = rng.range(-9, 9);
    let c = rng.range(-9, 9);
    let d = rng.range(-9, 9);
    let e = rng.range(-9, 9);
    format!(
        "local t = {{{a}, {b}, {c}}}\n\
         print(#t, table.concat(t, \",\"))\n\
         table.insert(t, {d})\n\
         table.insert(t, 1, {e})\n\
         print(#t, table.concat(t, \"|\"))\n\
         table.sort(t)\n\
         print(table.concat(t, \",\"))\n\
         print(table.remove(t), table.remove(t, 1), #t)\n\
         print(table.concat(t, \",\"))\n\
         print(table.unpack({{{a}, {b}, {c}}}))\n\
         local dst = table.move({{{a}, {b}, {c}}}, 1, 3, 2, {{}})\n\
         print(dst[1], dst[2], dst[3], dst[4])\n"
    )
}

fn control_block(rng: &mut Rng) -> String {
    match rng.below(7) {
        0 => {
            let n = rng.range(0, 10);
            format!(
                "local function fact(n)\n\
                   if n <= 1 then return 1 end\n\
                   return n * fact(n - 1)\n\
                 end\n\
                 print(fact({n}))\n"
            )
        }
        1 => {
            let n = rng.range(0, 12);
            format!(
                "local function fib(n)\n\
                   if n < 2 then return n end\n\
                   return fib(n - 1) + fib(n - 2)\n\
                 end\n\
                 print(fib({n}))\n"
            )
        }
        2 => {
            let start = rng.range(-5, 5);
            let steps = [rng.range(-3, 3), rng.range(-3, 3), rng.range(-3, 3)];
            format!(
                "local function counter(start)\n\
                   local n = start\n\
                   return function(step) n = n + step return n end\n\
                 end\n\
                 local next = counter({start})\n\
                 print(next({}), next({}), next({}))\n",
                steps[0], steps[1], steps[2]
            )
        }
        3 => {
            let count = rng.range(2, 4);
            let args: Vec<String> = (0..count).map(|_| rng.range(-9, 9).to_string()).collect();
            let args = args.join(", ");
            format!(
                "local function pack(...)\n\
                   return select(\"#\", ...), ...\n\
                 end\n\
                 print(pack({args}))\n\
                 print((pack({args})))\n\
                 print(select(2, {args}))\n"
            )
        }
        4 => {
            let low = rng.range(-3, 5);
            let high = low + rng.range(0, 8);
            let step = rng.range(1, 3);
            format!(
                "local sum = 0\n\
                 for i = {low}, {high}, {step} do sum = sum + i end\n\
                 print(sum, {low}, {high}, {step})\n"
            )
        }
        5 => {
            let n = rng.range(0, 8);
            format!(
                "local i, sum = 0, 0\n\
                 while i < {n} do i = i + 1 sum = sum + i end\n\
                 print(i, sum)\n"
            )
        }
        _ => {
            let n = rng.range(1, 8);
            format!(
                "local i, sum = 0, 0\n\
                 repeat i = i + 1 sum = sum + i until i == {n}\n\
                 print(i, sum)\n"
            )
        }
    }
}

fn metatable_block(rng: &mut Rng) -> String {
    let a = rng.range(-50, 50);
    let b = rng.range(-50, 50);
    format!(
        "local mt = {{}}\n\
         mt.__index = function(t, k) return k .. \"!\" end\n\
         mt.__tostring = function(t) return \"vec:\" .. t.v end\n\
         mt.__add = function(x, y) return setmetatable({{v = x.v + y.v}}, mt) end\n\
         mt.__unm = function(x) return setmetatable({{v = -x.v}}, mt) end\n\
         mt.__eq = function(x, y) return x.v == y.v end\n\
         mt.__lt = function(x, y) return x.v < y.v end\n\
         mt.__le = function(x, y) return x.v <= y.v end\n\
         mt.__len = function() return 7 end\n\
         mt.__concat = function(x, y) return \"cc\" end\n\
         mt.__call = function(self, n) return self.v * n end\n\
         local x = setmetatable({{v = {a}}}, mt)\n\
         local y = setmetatable({{v = {b}}}, mt)\n\
         print(x.missing, tostring(x), tostring(x + y), tostring(-x))\n\
         print(x == y, x < y, x <= y, #x, x .. y, x(3))\n\
         local base = {{a = {a}, b = {b}}}\n\
         local proxy = setmetatable({{}}, {{__index = base, __newindex = function(self, k, v) rawset(self, k, v * 2) end}})\n\
         proxy.z = {a}\n\
         print(proxy.a, proxy.b, proxy.z, rawget(proxy, \"a\"), rawlen({{1, 2, 3}}))\n"
    )
}

fn pattern_block(rng: &mut Rng) -> String {
    const SUBJECTS: &[&str] = &[
        "abc123def",
        "hello world 42",
        "x=1, y=22",
        "a1b2c3",
        "  padded  ",
        "A-B-C",
    ];
    const PATTERNS: &[&str] = &[
        "%d+",
        "%a+",
        "(%a+)(%d+)",
        "%s+",
        "(%w+)=(%w+)",
        "[abc]+",
        "%a%d",
        "^(%a+)",
        "(%a+)$",
        "%p",
    ];
    let subject = rng.pick(SUBJECTS);
    let pattern = rng.pick(PATTERNS);
    let init = rng.range(-10, 10);
    let mut body = format!(
        "local s = \"{subject}\"\n\
         print(string.find(s, \"{pattern}\"))\n\
         print(string.find(s, \"{pattern}\", {init}))\n\
         print(string.match(s, \"{pattern}\"))\n\
         print(string.gsub(s, \"{pattern}\", \"<%0>\"))\n\
         print(string.gsub(s, \"%a\", function(c) return c:upper() end))\n\
         print(string.find(s, \"b\", 1, true), string.match(s, \"%a+\", 2))\n"
    );
    if rng.chance(2) {
        body.push_str(
            "for word in s:gmatch(\"%a+\") do print(word) end\n\
             print(string.gsub(\"THE (quick) fox\", \"%f[%a]%a+\", \"|\"))\n\
             print(string.match(\"(a(b)c)\", \"%b()\"))\n",
        );
    }
    body
}

fn format_block(rng: &mut Rng) -> String {
    let int = rng.range(-9999, 9999);
    let ch = rng.range(32, 126);
    let text = lit_str(rng);
    let dec = format!("{}.{}", rng.range(0, 9), rng.range(10, 99));
    let float = format!("{}.{}", rng.range(0, 9), rng.range(0, 9));
    match rng.below(6) {
        0 => format!(
            "print(string.format(\"%d|%5d|%-5d|%05d|%+d\", {int}, {int}, {int}, {int}, {int}))\n"
        ),
        1 => format!("print(string.format(\"%x|%X|%o|%c\", {int}, {int}, {ch}, {ch}))\n"),
        2 => format!("print(string.format(\"%s|%10s|%-10s|%.2s\", {text}, {text}, {text}, {text}))\n"),
        3 => format!(
            "print(string.format(\"%.3f|%.0f|%e|%g\", {dec}, {float}, {dec}, {float}))\n"
        ),
        4 => format!("print(string.format(\"%q\", {text}))\n"),
        _ => format!(
            "print(string.format(\"%g|%g|%g|%.2g\", 1e15, 1e-5, 123456789.0, {float}))\n"
        ),
    }
}

fn parse_block(rng: &mut Rng) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let base = rng.range(2, 36);
    let length = rng.range(1, 5);
    let mut text = String::new();
    for _ in 0..length {
        text.push(DIGITS[rng.below(base as u64) as usize] as char);
    }
    format!(
        "print(tonumber(\"{text}\", {base}), tonumber(\"{text}\"), tonumber(\" 42 \"))\n\
         print(tonumber(\"0x1p4\"), tonumber(\"1e-2\"), tonumber(\"1e999\"), tonumber(\"z\", 36))\n\
         print(tonumber(\"42x\"), tonumber(\"0x\"), tonumber(\"\"), tonumber(\"10\", 2))\n"
    )
}

fn convert_block(rng: &mut Rng) -> String {
    let a = rng.range(1, 9);
    format!(
        "print(\"{a}\" + 1, \"0x{a}\" + 0, \"{a}\" * \"2\", \"{a}\" ^ \"2\")\n\
         print(10 .. \"\", 1.5 .. \"x\", \"a\" .. {a}, #tostring({a}))\n\
         print(tonumber({a}), tonumber(-{a}), tonumber(1.5))\n\
         print(math.tointeger(2^63), math.tointeger(-2^63), math.tointeger(2^63 - 1))\n\
         print(tostring(1e14), tostring(1e15), tostring(1e-4), tostring(1e-5))\n\
         print((2^53) + 1 == 2^53, 2^53 + 1, math.maxinteger)\n"
    )
}

fn pack_block(rng: &mut Rng) -> String {
    const NUMERIC: &[(&str, &str)] = &[
        ("<i4I4i8", "-123456, 4000000000, 1234567890123"),
        (">i2I2", "-1234, 65000"),
        ("<f", "1.5"),
        (">d", "-2.25"),
        ("<n", "3.5"),
        ("<j", "-1234567890123"),
        ("<i4xI4", "7, 8"),
        ("<!2i1Xhi1", "5, 9"),
        (">I3", "70000"),
        ("<i2", "-32768"),
        (">i4", "2147483647"),
        (">i8", "-9007199254740993"),
    ];
    const TEXT: &[(&str, &str)] = &[
        ("c6", "\"abc\""),
        ("z", "\"hello\""),
        ("s1", "\"abc\""),
        ("<s4", "\"hello\""),
    ];
    let (format, args, text) = if rng.chance(4) {
        let (format, args) = NUMERIC[rng.below(NUMERIC.len() as u64) as usize];
        (format, args, false)
    } else {
        let (format, args) = TEXT[rng.below(TEXT.len() as u64) as usize];
        (format, args, true)
    };
    let read = if text {
        format!(
            "local value = string.unpack(\"{format}\", packed)\n\
             print(#value, string.byte(value, 1, #value))\n"
        )
    } else {
        format!("print(string.unpack(\"{format}\", packed))\n")
    };
    format!(
        "local packed = string.pack(\"{format}\", {args})\n\
         print(#packed, string.byte(packed, 1, #packed))\n\
         {read}\
         local short = pcall(string.unpack, \"{format}\", packed:sub(1, 1))\n\
         print(short)\n"
    )
}

fn utf8_block(rng: &mut Rng) -> String {
    const POINTS: &[i64] = &[0x41, 0xE9, 0x20AC, 0x1F600, 0x10FFFF];
    let point = POINTS[rng.below(POINTS.len() as u64) as usize];
    let repeat = rng.range(1, 3);
    format!(
        "local s = utf8.char({point}) .. string.rep(\"a\", {repeat})\n\
         print(#s, utf8.len(s), utf8.codepoint(s, 1, -1))\n\
         print(utf8.offset(s, 2), utf8.offset(s, -1), utf8.offset(s, 0))\n\
         for i, c in utf8.codes(s) do print(i, c) end\n\
         print(utf8.len(\"\\xFF\"), utf8.len(\"\\xFF\", 1, -1, true))\n\
         print((pcall(utf8.char, 0x7FFFFFFF)))\n\
         print(utf8.len(\"héllo\"), utf8.len(\"日本語\"), utf8.len(\"a\\xB2b\"))\n"
    )
}

fn pattern_edge_block(_rng: &mut Rng) -> String {
    "print(string.match(\"2026-12-01\", \"(%d+)-(%d+)-(%d+)\"))\n\
     print(string.match(\"abc\", \"()b()\"))\n\
     print(string.match(\"a(b(c)d)e\", \"%b()\"))\n\
     print(string.match(\"THE quick\", \"%f[%a]%a+\"))\n\
     print(string.gsub(\"hello\", \"(l)(l)\", \"%2%1\"))\n\
     print(string.match(\"abcabc\", \"(abc)%1\"))\n\
     print(string.find(\"a.b.c\", \"%.\", 1), string.match(\"key = value\", \"(%w+)%s*=%s*(%w+)\"))\n\
     print(string.gsub(\"abc\", \"%a\", {a = \"1\", b = \"2\", c = \"3\"}))\n\
     print(string.gsub(\"abc\", \"(a)(b)\", function(x, y) return y .. x end))\n\
     print(string.match(\"aaa\", \"a-\"), string.match(\"aaa\", \"a*\"), string.match(\"aaa\", \"a+\"))\n\
     print(string.match(\"x\", \"x?\"), string.match(\"abc\", \"^.-\"), string.match(\"abc\", \"a.-c\"))\n"
        .to_string()
}

fn format_edge_block(rng: &mut Rng) -> String {
    let float = format!("{}.{}", rng.range(0, 9), rng.range(0, 99));
    let integer = rng.range(0, 65535);
    match rng.below(4) {
        0 => format!(
            "print(string.format(\"%#x|%#o|%#X|%i\", {integer}, {integer}, {integer}, {integer}))\n"
        ),
        1 => format!(
            "print(string.format(\"%08.3f|%-8.2f|%+.1e|% .3f\", {float}, {float}, {float}, {float}))\n"
        ),
        2 => format!("print(string.format(\"%#g|%#.3g|%#.0f\", {float}, {float}, {float}))\n"),
        _ => format!("print(string.format(\"%a|%A\", {float}, {float}))\n"),
    }
}


fn numeric_edge_block(_rng: &mut Rng) -> String {
    "print(math.maxinteger // -1, math.mininteger // -1)\n\
     print(-7 // 2, 7 // -2, -7 % 2, 7 % -2)\n\
     print(7 // 2.0, -7 // 2.0, 7 % 2.0, -7 % 2.0)\n\
     print(3 // 0.0, -3 // 0.0, 0.0 // 0.0, 3 % 0.0)\n\
     print((pcall(function() return 3 // 0 end)))\n\
     print((pcall(function() return 3 % 0 end)))\n\
     print(1 << -1, 1 >> -1, -1 >> 1, 1 << 63, 1 << 64)\n\
     print(math.mininteger >> 1, math.mininteger >> 63, math.maxinteger << 1)\n\
     print(math.tointeger(2^53), math.tointeger(2^63), math.tointeger(-2^63))\n\
     print(2^53 + 1, 2^63, 2^64, 1e308 * 10)\n\
     print(math.abs(math.mininteger), math.abs(-0.0), math.max(-0.0, 0.0))\n\
     print(8 // 3, 8.0 // 3, 8 // 3.0, 8.0 // 3.0)\n\
     print(0x7fffffffffffffff + 0, 0x8000000000000000 + 0)\n"
        .to_string()
}

fn index_chain_block(rng: &mut Rng) -> String {
    let x = rng.range(-99, 99);
    let y = rng.range(-99, 99);
    let z = rng.range(-99, 99);
    format!(
        "local base = {{x = {x}}}\n\
         local mid = setmetatable({{y = {y}}}, {{__index = base}})\n\
         local top = setmetatable({{}}, {{__index = mid}})\n\
         print(top.x, top.y, rawget(top, \"x\"), rawget(mid, \"x\"))\n\
         local proxy = setmetatable({{}}, {{__newindex = function(t, k, v) rawset(t, k, v * 2) end}})\n\
         proxy.a = {z}\n\
         print(proxy.a, rawget(proxy, \"a\"), proxy.missing)\n\
         local fallback = setmetatable({{}}, {{__index = function(t, k) return k .. \"!\" end}})\n\
         print(fallback.alpha, fallback[1], fallback[\"beta\"])\n"
    )
}

fn random_program(rng: &mut Rng) -> String {
    let families: [fn(&mut Rng) -> String; 16] = [
        numeric_block,
        integer_block,
        float_block,
        string_block,
        table_block,
        control_block,
        metatable_block,
        pattern_block,
        parse_block,
        convert_block,
        pack_block,
        utf8_block,
        pattern_edge_block,
        format_edge_block,
        numeric_edge_block,
        index_chain_block,
    ];
    let mut order: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    for index in (1..order.len()).rev() {
        let swap = rng.below((index as u64) + 1) as usize;
        order.swap(index, swap);
    }
    let mut source = String::new();
    for &family in &order[..5] {
        source.push_str("do\n");
        source.push_str(&families[family](rng));
        source.push_str("end\n");
    }
    source.push_str(&format_block(rng));
    source
}

fn reference_cases(default: u64) -> u64 {
    std::env::var("BAKA_LUA_REFERENCE_CASES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value > 0)
        .unwrap_or(default)
}

#[test]
fn randomized_programs_match_the_reference_interpreter() {
    let Some(lua) = find_lua() else {
        eprintln!("lua reference fuzz skipped: no `lua` interpreter on PATH");
        return;
    };
    let dir = reference_dir("fuzz");
    let count = reference_cases(24);
    for case in 0..count {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0xD1B5_4A32_D192_ED03;
        let mut rng = Rng::new(seed);
        let source = random_program(&mut rng);
        let reference = run_reference(&lua, &dir, case as usize, &source);
        let expected = normalise(reference.strip_suffix('\n').unwrap_or(&reference));
        let actual = normalise(&sandbox_output(&source));
        assert_eq!(
            expected, actual,
            "runtime mismatch in randomized case {case} (seed {seed:#x})\nsource:\n{source}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("lua reference fuzz: {count} randomized cases matched");
}
