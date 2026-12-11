//! Differential fidelity tests against the reference Luau interpreter.
//!
//! Luau is not Lua 5.4 with extra syntax: it has one number type, its own
//! number-to-text algorithm, a different library surface, a truncating
//! `string.format` and its own `%q` quoting. The sandbox is the oracle the
//! verifier trusts, so this suite runs deterministic Luau programs in both the
//! sandbox and a real `luau` binary and requires byte-identical `print` output.
//!
//! The reference binary is optional. Set `BAKA_LUAU` to its path or put `luau`
//! on `PATH`; when neither exists the test reports a skip, exactly like the
//! `luac -p` checks in the printer fuzz. It is never needed to build BAKA.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use baka_runtime::{execute_as, Language, RunStatus, RuntimeConfig};

fn find_luau() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("BAKA_LUAU") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut child = Command::new("luau")
        .arg("--help")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let status = child.wait().ok()?;
    status.success().then(|| PathBuf::from("luau"))
}

fn reference_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "baka-luau-reference-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create the reference case directory");
    dir
}

fn run_reference(luau: &Path, dir: &Path, index: usize, source: &str) -> String {
    let path = dir.join(format!("case{index}.luau"));
    std::fs::write(&path, source).expect("write reference case");
    let mut child = Command::new(luau)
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
    stdout.replace("\r\n", "\n")
}

fn sandbox_output(source: &str) -> String {
    let config = RuntimeConfig { roblox: false, ..RuntimeConfig::default() };
    let result = execute_as(source, Language::Luau, &config).unwrap_or_else(|error| {
        panic!("the union parser rejected a Luau reference case: {error:?}\n{source}")
    });
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "the sandbox did not complete a Luau reference case: {:?}\n{source}",
        result.error
    );
    result.output.join("\n")
}

/// Every case must print, so the comparison never relies on return values,
/// which the reference interpreter would not show.
const CASES: &[(&str, &str)] = &[
    (
        "numbers and formatting",
        "print(1, 1.0, -0.0, 0/0, 1/0, -1/0)\n\
         print(9007199254740993, 2^53, 2^53 + 1)\n\
         print(0xFFFFFFFFFFFFFFFF, 0x7FFFFFFFFFFFFFFF, 0b1010)\n\
         print(1e15, 1e16, 1e20, 1e21, 1e22)\n\
         print(1e-4, 1e-5, 1e-6, 1e-7, 1e-8)\n\
         print(0.1, 1/3, 1e300, 5e-324, 2^1023)\n\
         print(tostring(3.0), tostring(-0.0), tostring(1e15), tostring(1e16))\n\
         print(0.1 + 0.2, 0.1 + 0.2 == 0.3)",
    ),
    (
        "number ties",
        "print(8.1240386962890625, tostring(8.1240386962890625))\n\
         print(vector.magnitude(vector.create(4, -1, -7)))\n\
         print(0.1 + 0.2, 1 / 3)",
    ),
    (
        "arithmetic",
        "print(7 + 3, 7 - 3, 7 * 3, 7 / 2, 7 // 2, 7 % 3, 2^10)\n\
         print(-7 // 2, -7 % 3, 7 % -3, -7 % -3)\n\
         print(3 // 2, 3.5 // 2, -3.5 // 2)\n\
         print(2^0.5, 2^-1, (-2)^2, -2^2)\n\
         print(1 < 2, 1 <= 1, \"a\" < \"b\", \"a\" == \"a\")",
    ),
    (
        "math library",
        "print(math.floor(3.7), math.ceil(3.2), math.abs(-4), math.max(1, 9, 3), math.min(1, 9, 3))\n\
         print(math.fmod(7, 3), math.fmod(-7, 3), math.sqrt(9), math.log(8, 2), math.log10(1000), math.exp(0))\n\
         print(math.modf(3.75))\n\
         print(math.frexp(8))\n\
         print(math.ldexp(0.5, 4))\n\
         print(math.round(2.5), math.round(-2.5), math.round(2.4), math.sign(-2), math.sign(0), math.sign(3))\n\
         print(math.clamp(5, 0, 3), math.lerp(0, 10, 0.25))\n\
         print(math.isnan(0/0), math.isinf(1/0), math.isfinite(1), math.isfinite(1/0))\n\
         print(math.pi, math.phi, math.sqrt2, math.e, math.tau)\n\
         print(math.nan ~= math.nan, math.huge, -math.huge)",
    ),
    (
        "seeded random draws",
        "math.randomseed(42)\n\
         print(string.format(\"%.17g\", math.random()))\n\
         print(math.random(100), math.random(3, 7))\n\
         math.randomseed(123)\n\
         print(string.format(\"%.17g\", math.random()))\n\
         local ok, err = pcall(math.random, -2147483648, 2147483647)\n\
         print(ok, err)",
    ),
    (
        "library surface",
        "print(_VERSION)\n\
         print(type(math.type), type(math.tointeger), type(math.ult), math.maxinteger, math.mininteger)\n\
         print(type(load), type(loadstring), type(dofile), type(io), type(package), type(os.time), type(os.getenv))\n\
         print(type(typeof), type(gcinfo), type(table.getn), type(table.maxn), type(table.foreach), type(table.foreachi))\n\
         print(type(debug.info), type(debug.traceback), type(debug.getinfo), type(debug.sethook))\n\
         print(type(coroutine.finally), type(string.split), type(string.pack))\n\
         print(string.rep(\"ab\", 2, \"-\"), string.rep(\"ab\", 0))",
    ),
    (
        "strings",
        "local s = \"hello world\"\n\
         print(#s, s:sub(2, 5), s:sub(-5), s:sub(0), s:sub(10, 20))\n\
         print(s:byte(1, 3), s:byte(-1))\n\
         print(string.char(72, 105))\n\
         print(s:rep(2), s:upper(), s:lower(), s:reverse())\n\
         local parts = (\"a,b,,c\"):split(\",\")\n\
         print(#parts, parts[1], parts[2], parts[3], parts[4])\n\
         print(string.find(\"abc123def\", \"%d+\"))\n\
         print(string.find(\"a.b\", \".\", 1, true))\n\
         print(string.match(\"abc123\", \"(%a+)(%d+)\"))\n\
         print(string.gsub(\"hello world\", \"(%w+)\", \"<%1>\"))\n\
         print(string.gsub(\"abc\", \"b\", function(m) return m:upper() end))\n\
         local words = {}\n\
         for w in (\"one two three\"):gmatch(\"%a+\") do table.insert(words, w) end\n\
         print(table.concat(words, \"|\"))",
    ),
    (
        "format",
        "print(string.format(\"%d|%5d|%-5d|%05d|%+d\", 42, 42, 42, 42, 42))\n\
         print(string.format(\"%x|%X|%o|%c\", 255, 255, 8, 65))\n\
         print(string.format(\"%s|%10s|%-10s\", \"x\", \"x\", \"x\"))\n\
         print(string.format(\"%.3f|%.0f|%e|%g\", 3.14159, 2.5, 1234.5, 0.0001))\n\
         print(string.format(\"%g|%g|%g\", 1000000.0, 0.000001, 123456789.0))\n\
         print(string.format(\"%q|%q\", \"a\\tb\", 3.5))\n\
         print(string.format(\"%d|%d|%x|%c\", 3.9, -3.9, 3.9, 300.7))\n\
         print(string.format(\"%s|%s\", 42, -0.0))\n\
         print(string.format(\"%.17g\", 0.1))\n\
         print(pcall(string.format, \"%s\", true))\n\
         print(pcall(string.format, \"%a\", 1.5))\n\
         print(pcall(string.format, \"%d\", \"3.9\"))",
    ),
    (
        "format scanner and flags",
        "local function f(...) return string.format(...) end\n\
         print(f(\"%+u\", 7), f(\"%#c\", 65), f(\"%+s\", \"x\"))\n\
         print(f(\"%05c\", 65), f(\"%05s\", \"x\"), f(\"%5s\", \"a\\0b\"))\n\
         print(f(\"%s\", \"a\\0b\"), #f(\"%5s\", string.rep(\"y\", 100)), f(\"%.5s\", string.rep(\"y\", 100)))\n\
         print(f(\"%05.3d\", 7), f(\"%05.0d\", 0), f(\"%#05x\", 10), f(\"%#05o\", 8))\n\
         print(f(\"%+05d\", 42), f(\"%-05d\", 42), f(\"% 05d\", 42), f(\"%5.2d\", -7))\n\
         print(f(\"%6.2s\", \"a\\0b\"), f(\"%5c\", 65), f(\"%-5c\", 65), f(\"%5s\", \"\\195\\169\"))\n\
         print(f(\"%#.0f\", 3), f(\"%#.0e\", 1), f(\"%#.0g\", 1), f(\"%#.3g\", 1))\n\
         print(f(\"%.0d\", 0), f(\"%+.0d\", 0), f(\"%#.0o\", 0), f(\"%#.0x\", 0))\n\
         print(f(\"%u\", -1), f(\"%.4x\", 255), f(\"%c\", 300.7), f(\"%d\", -3.9))\n\
         print(#f(\"%c\", 1e300), string.byte(f(\"%c\", 1e300)), string.byte(f(\"%c\", -1.5)), string.byte(f(\"%c\", 4294967361)))\n\
         print(f(\"%d\", 1e300), f(\"%f\", 1/0), f(\"%+f\", 1/0), f(\"% f\", 1/0))\n\
         print(f(\"%e\", 1234.5), f(\"%g\", 0.0001), f(\"%g\", 1000000.0), f(\"%.17g\", 0.1))\n\
         print(f(\"%q\", \"\\0\\1\"), f(\"%q\", \"a\\rb\"), f(\"%5q\", \"a\"), f(\"%q\", 3.5))\n\
         local function probe(fmt, ...)\n\
           local ok, err = pcall(string.format, fmt, ...)\n\
           print(fmt, ok, ok and \"\" or err)\n\
         end\n\
         probe(\"%000000d\", 1)\n\
         probe(\"%100d\", 1)\n\
         probe(\"%.100d\", 1)\n\
         probe(\"%..d\", 1)\n\
         probe(\"%5.\", 1)\n\
         probe(\"%p\", 1)\n\
         probe(\"%a\", 1.5)\n\
         probe(\"%q\", true)\n\
         probe(\"%d\", \"x\")\n\
         probe(\"%s\", true)\n\
         probe(\"%5*\", 3)\n\
         probe(\"%*\")\n\
         probe(\"%d\")\n\
         probe(\"%100d\")\n\
         probe(\"%..d\")",
    ),
    (
        "tables",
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
         print(dst[1], dst[2])\n\
         print(table.getn({1, 2, 3}), table.maxn({[1] = 1, [5] = 2}))\n\
         local acc = {}\n\
         table.foreachi({10, 20}, function(i, v) table.insert(acc, i + v) end)\n\
         print(table.concat(acc, \",\"))\n\
         print(table.foreach({a = 1}, function(k, v) return k .. v end))\n\
         local frozen = table.freeze({1, 2})\n\
         print(table.isfrozen(frozen), #table.clone(frozen))\n\
         local created = table.create(3, \"x\")\n\
         print(#created, created[1], created[3])\n\
         print(table.find({10, 20, 30}, 20))",
    ),
    (
        "bit32",
        "print(bit32.band(0xFF, 0x0F), bit32.bor(1, 2), bit32.bxor(5, 3), bit32.bnot(0))\n\
         print(bit32.lshift(1, 31), bit32.rshift(0x80000000, 31), bit32.arshift(0x80000000, 31))\n\
         print(bit32.extract(0xABCD, 4, 8), bit32.replace(0, 0xFF, 8, 8), bit32.countlz(1), bit32.countrz(8))\n\
         print(bit32.btest(1, 3), bit32.lrotate(1, 4), bit32.rrotate(1, 4), bit32.byteswap(0x12345678))",
    ),
    (
        "buffer",
        "local b = buffer.create(8)\n\
         buffer.writeu32(b, 0, 0xDEADBEEF)\n\
         buffer.writef32(b, 4, 1.5)\n\
         print(buffer.readu32(b, 0), buffer.readf32(b, 4), buffer.len(b))\n\
         print(buffer.tostring(buffer.fromstring(\"abc\")))\n\
         buffer.fill(b, 0, 0x41, 4)\n\
         print(buffer.readstring(b, 0, 4))\n\
         buffer.copy(b, 0, buffer.fromstring(\"xyz\"), 0, 3)\n\
         print(buffer.readstring(b, 0, 3))\n\
         buffer.writebits(b, 0, 4, 0xF)\n\
         print(buffer.readu8(b, 0))",
    ),
    (
        "utf8",
        "print(utf8.len(\"h\\u{e9}llo\"), utf8.codepoint(\"\\u{e9}\"), utf8.char(0x1F600))\n\
         print(utf8.len(\"abc\"))\n\
         local codes = {}\n\
         for p, c in utf8.codes(\"a\\u{e9}\") do table.insert(codes, p .. \":\" .. c) end\n\
         print(table.concat(codes, \",\"))\n\
         print(utf8.offset(\"h\\u{e9}llo\", 3))",
    ),
    (
        "table library raw semantics",
        "local p = setmetatable({}, {__len = function() return 2 end, __index = function(_, k) return k end, __pairs = function() return function() return nil end, nil, nil end})\n\
         print(table.concat(p, ','))\n\
         print(table.unpack(p, 1, 2))\n\
         local n = 0\n\
         for _ in ipairs(p) do n = n + 1 end\n\
         print(n)\n\
         local seen = 0\n\
         for _ in pairs(p) do seen = seen + 1 end\n\
         print(seen)\n\
         print(('abc'):gsub('%a', setmetatable({}, {__index = function(_, k) return k:upper() end})))",
    ),
    (
        "metatables",
        "local mt = {__index = function(t, k) return k .. \"!\" end}\n\
         local t = setmetatable({}, mt)\n\
         print(t.foo)\n\
         local base = {a = 1}\n\
         print(setmetatable({}, {__index = base}).a)\n\
         local proxy = setmetatable({}, {__newindex = function(self, k, v) rawset(self, k, v * 2) end})\n\
         proxy.x = 21\n\
         print(proxy.x, rawget(proxy, \"x\"))\n\
         print(rawlen({1, 2, 3}), rawequal(t, t), rawequal(t, {}))\n\
         local vec = {}\n\
         vec.__index = vec\n\
         vec.__add = function(a, b) return setmetatable({x = a.x + b.x}, vec) end\n\
         vec.__eq = function(a, b) return a.x == b.x end\n\
         vec.__lt = function(a, b) return a.x < b.x end\n\
         vec.__le = function(a, b) return a.x <= b.x end\n\
         vec.__tostring = function(a) return \"vec(\" .. a.x .. \")\" end\n\
         vec.__len = function() return 42 end\n\
         vec.__concat = function() return \"cat\" end\n\
         vec.__call = function(self, n) return self.x * n end\n\
         local a = setmetatable({x = 1}, vec)\n\
         local b = setmetatable({x = 2}, vec)\n\
         print(tostring(a + b), a == b, a < b, a <= b, #a, a .. b, a(5))\n\
         print(getmetatable(setmetatable({}, {__metatable = \"locked\"})))",
    ),
    (
        "multiple returns and varargs",
        "local function f(a, b, ...) return select(\"#\", ...), a, b, ... end\n\
         print(f(1, 2, 3, 4))\n\
         local function g(...) return ... end\n\
         print(g(1, 2))\n\
         print((g(1, 2)))\n\
         print(select(2, \"a\", \"b\", \"c\"), select(-1, \"a\", \"b\", \"c\"))\n\
         print(table.pack(1, nil, 3).n)",
    ),
    (
        "control flow and Luau syntax",
        "local sum = 0\n\
         for i = 1, 10 do if i % 2 == 0 then continue end sum += i end\n\
         print(sum)\n\
         local t = {10, 20, 30}\n\
         local total = 0\n\
         for i, v in t do total += i * v end\n\
         print(total)\n\
         local x = 5\n\
         x *= 2\n\
         x -= 1\n\
         x //= 2\n\
         print(x)\n\
         print(if x > 1 then \"big\" else \"small\")\n\
         local name = \"world\"\n\
         print(`hello {name} {1 + 2}`)\n\
         local i = 0\n\
         while true do i += 1; if i >= 3 then break end end\n\
         print(i)\n\
         repeat i -= 1 until i == 0\n\
         print(i)\n\
         local function factorial(n) if n <= 1 then return 1 end return n * factorial(n - 1) end\n\
         print(factorial(6))",
    ),
    (
        "typeof",
        "print(typeof(1), typeof(\"a\"), typeof(nil), typeof(true), typeof(print), typeof({}))\n\
         print(typeof(buffer.create(1)), typeof(newproxy(true)))\n\
         print(type(buffer.create(1)), type(newproxy(true)))",
    ),
    (
        "loadstring",
        "local chunk = loadstring(\"return 1 + 2\")\n\
         print(chunk())\n\
         print(loadstring(\"return +\") == nil)\n\
         print(loadstring(\"return ...\")(7, 8))",
    ),
    (
        "string.pack",
        "local packed = string.pack(\"<i4I2f\", 7, 65535, 1.5)\n\
         print(#packed, string.unpack(\"<i4I2f\", packed))\n\
         print(string.packsize(\"<i4I2f\"))\n\
         print(string.unpack(\"<I2\", string.pack(\"<I2\", 65535)))",
    ),
    (
        "fractional argument truncation",
        "print(string.byte(\"abc\", 1.9), string.sub(\"abcdef\", 2.7, 4.2), string.rep(\"x\", 2.9))\n\
         print(string.find(\"abcabc\", \"a\", 1.8))\n\
         print(string.unpack(\"<i4\", \"\\1\\0\\0\\0\\2\\0\\0\\0\", 1.5))\n\
         print(string.unpack(\"<i4\", \"\\1\\0\\0\\0\\2\\0\\0\\0\", -6.5))\n\
         print(string.unpack(\"<i4\", string.pack(\"<i4\", 1.9)))\n\
         print(string.char(65.9), string.format(\"%d\", 3.99), string.format(\"%x\", -1.5))\n\
         print(table.concat({1, 2, 3}, \",\", 1.5), table.concat({1, 2, 3}, \",\", 1.5, 2.5))\n\
         local moved = table.move({1, 2, 3}, 1.5, 2.9, 1, {})\n\
         print(moved[1], moved[2])\n\
         local b = buffer.create(4)\n\
         buffer.writeu8(b, 1.5, 7)\n\
         print(buffer.readu8(b, 1), buffer.len(b))",
    ),
    (
        "constant power classification",
        "local function square(x) return x ^ 2 end\n\
         local function cube(x) return x ^ 3 end\n\
         local function root(x) return x ^ 0.5 end\n\
         print(square(1.1), cube(-4.7), root(2))\n\
         local constant = -4.7\n\
         print(constant ^ 3)\n\
         local exponent = 3\n\
         local function viaLocal(x) return x ^ exponent end\n\
         print(viaLocal(-4.7))\n\
         local mutable = -4.7\n\
         mutable ^= 3\n\
         print(mutable)\n\
         local late\n\
         late = 3\n\
         local function viaLate(x) return x ^ late end\n\
         print(viaLate(-4.7))\n\
         local function sum(x) return x ^ (1 + 2) end\n\
         local function length(x) return x ^ #\"abc\" end\n\
         local function selected(x) return x ^ (true and 3 or 4) end\n\
         local function dynamic(x) return x ^ math.floor(3.7) end\n\
         print(sum(-4.7), length(-4.7), selected(-4.7), dynamic(-4.7))",
    ),
    (
        "sorting",
        "local words = {\"b\", \"a\", \"c\"}\n\
         table.sort(words, function(a, b) return a > b end)\n\
         print(table.concat(words, \",\"))\n\
         local nums = {3, 1, 2}\n\
         table.sort(nums)\n\
         print(table.concat(nums, \",\"))\n\
         local recs = {{n = 2}, {n = 1}, {n = 3}}\n\
         table.sort(recs, function(a, b) return a.n < b.n end)\n\
         print(recs[1].n, recs[2].n, recs[3].n)",
    ),
    (
        "vectors",
        "local v = vector.create(1, 2, 3)\n\
         print(v, vector.zero, vector.one, vector.create(0.1, 1 / 3, 1e20))\n\
         print(v * 2, 2 * v, v / 2, 2 / v, v // 2, v + vector.one, v - vector.one)\n\
         print(-v, v * vector.create(2, 3, 4), v / vector.create(2, 3, 4))\n\
         print(vector.magnitude(v), vector.dot(v, vector.one), vector.cross(v, vector.one))\n\
         print(vector.normalize(v), vector.floor(vector.create(1.5, -1.5, 2.9)))\n\
         print(vector.ceil(vector.create(1.5, -1.5, 2.9)), vector.abs(vector.create(-1, 2, -3)))\n\
         print(vector.sign(vector.create(-2, 0, 3)), vector.clamp(vector.create(-1, 0.5, 9), vector.zero, vector.one))\n\
         print(vector.max(v, vector.one), vector.min(v, vector.one), vector.lerp(vector.zero, vector.one, 0.25))\n\
         print(vector.angle(vector.create(1, 0, 0), vector.create(0, 1, 0)))\n\
         print(type(v), typeof(v), v.x, v.X, v.y, v.z)\n\
         print(v == vector.create(1, 2, 3), v == vector.zero, vector.zero == vector.create(0, 0, 0))\n\
         print(vector.create(-0.0, 0.0, -1.0), vector.normalize(vector.zero))\n",
    ),
    (
        "generalized iteration while clearing",
        "local e = {[1] = {1}, [2] = {2}, [3] = {3}, other = 42}\n\
         local n = 0\n\
         for k, v in e do\n\
           if type(k) == \"number\" then e[k] = nil; n = n + 1 end\n\
         end\n\
         print(n, next(e), type(next(e)))\n\
         print(pcall(next, e, 9))",
    ),
    (
        "os time and week numbers",
        "print(os.time({year=2021, month=13, day=1}))\n\
         print(os.time({year=2021, month=0, day=1}), os.time({year=2021, month=1, day=32}), os.time({year=2021, month=1, day=1, hour=25}))\n\
         print(os.time({year=1971, month=-10, day=1}), os.time({year=2021, month=1, day=1, min=1.9}))\n\
         print(os.time({year=1969, month=12, day=31}), os.time({year=1970, month=1, day=1, hour=0}))\n\
         print(os.date(\"!%U-%W\", 1767225600), os.date(\"!%U %W\", 1767484800), os.date(\"!%U %W\", 1767571200))",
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
         show(\"ipairs-nil\", ipairs, nil)\n\
         show(\"ipairs-none\", ipairs)\n\
         show(\"pairs-nil\", pairs, nil)\n\
         show(\"resume-none\", coroutine.resume)\n\
         show(\"status-number\", coroutine.status, 1)\n\
         show(\"codepoint-high\", utf8.codepoint, \"x\", 5)\n\
         show(\"codepoint-low\", utf8.codepoint, \"x\", 0)\n\
         show(\"char-invalid\", string.char, 300)\n\
         show(\"date-bad\", os.date, \"%Q\")\n\
         show(\"seed-none\", math.randomseed)\n\
         show(\"seed-nil\", math.randomseed, nil)\n\
         show(\"time-missing\", os.time, {month=1})\n\
         show(\"time-month\", os.time, {year=2021, day=1})\n\
         show(\"time-text\", os.time, {year=2021, month=\"x\", day=1})\n\
         show(\"time-type\", os.time, 5)\n\
         show(\"random-two\", math.random, 5, 1)\n\
         show(\"random-zero\", math.random, 0)\n\
         show(\"utf8char-high\", utf8.char, 0x110000)",
    ),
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
        "luau sandbox state",
        "local frozen = table.freeze({1, 2})\n\
         local clone = table.clone(frozen)\n\
         clone[3] = 3\n\
         print(\"clone\", table.isfrozen(frozen), table.isfrozen(clone), #clone, clone[3])\n\
         print(\"freeze-again\", pcall(table.freeze, frozen))\n\
         print(\"setmeta-frozen\", pcall(setmetatable, frozen, {}))\n\
         print(\"rawset-frozen\", pcall(rawset, frozen, 1, 2))\n\
         print(\"frozen-libs\", table.isfrozen(string), table.isfrozen(math), table.isfrozen(getmetatable(\"\")))\n\
         print(\"setmeta-string\", pcall(setmetatable, string, {}))\n\
         print(\"rawset-math\", pcall(rawset, math, \"x\", 1))\n\
         local locked = setmetatable({}, {__metatable = \"locked\"})\n\
         print(\"setmeta-locked\", pcall(setmetatable, locked, nil))\n\
         print(\"freeze-locked\", pcall(table.freeze, locked))\n\
         print(\"clone-locked\", pcall(table.clone, locked))",
    ),
    (
        "luau number text",
        "print(\"nan\", tonumber(\"nan\") ~= tonumber(\"nan\"), tonumber(\"inf\") == math.huge, tonumber(\"infinity\") == math.huge)\n\
         print(\"hexfloat\", tonumber(\"0x1p4\"), tonumber(\"0x10\", 10), tonumber(\"10.5\", 10), tonumber(\"1e3\"))\n\
         print(\"base\", tonumber(\"-10\", 2), tonumber(10, 2), tonumber(\"0x10\", 16))\n\
         print(\"reject\", tonumber(\"0x\", 10), tonumber(\"1_0\"), tonumber(\" 10 \", 10), tonumber(\"10\", 2.5))\n\
         print(\"type\", pcall(tonumber, {}, 2))\n\
         print(\"range\", pcall(tonumber, \"10\", 99))",
    ),
    (
        "luau argument wording",
        "print(\"select-none\", pcall(select))\n\
         print(\"select-zero\", pcall(select, 0, \"x\"))\n\
         print(\"rawlen-none\", pcall(rawlen))\n\
         print(\"rawlen-nil\", pcall(rawlen, nil))\n\
         print(\"setmeta-none\", pcall(setmetatable))\n\
         print(\"setmeta-key\", pcall(setmetatable, {}))\n\
         print(\"rawset-none\", pcall(rawset))\n\
         print(\"rawset-key\", pcall(rawset, {}))\n\
         print(\"rawset-value\", pcall(rawset, {}, \"x\"))\n\
         print(\"type-none\", pcall(type))\n\
         print(\"typeof-none\", pcall(typeof))\n\
         print(\"getmeta-none\", pcall(getmetatable))\n\
         print(\"assert-none\", pcall(assert))\n\
         print(\"setfenv-type\", pcall(setfenv, print, 1))\n\
         print(\"setfenv-cfunc\", pcall(setfenv, print, {}))",
    ),
    (
        "luau buffer wording",
        "local b = buffer.create(4)\n\
         print(\"write-missing\", pcall(buffer.writei32, b, 0))\n\
         print(\"read-nil\", pcall(buffer.readu8, b, nil))\n\
         print(\"fill-missing\", pcall(buffer.fill, b, 0))\n\
         print(\"string-missing\", pcall(buffer.writestring, b, 0))\n\
         print(\"create-negative\", pcall(buffer.create, -1))",
    ),
];

#[test]
fn matches_the_reference_luau_interpreter() {
    let Some(luau) = find_luau() else {
        eprintln!("luau reference tests skipped: no `luau` interpreter on PATH and no BAKA_LUAU");
        return;
    };
    let dir = reference_dir("curated");
    let mut checked = 0;
    for (index, (label, source)) in CASES.iter().enumerate() {
        let reference = run_reference(&luau, &dir, index, source);
        let expected = reference.strip_suffix('\n').unwrap_or(&reference);
        let actual = sandbox_output(source);
        assert_eq!(
            expected, actual,
            "runtime mismatch in `{label}`\nsource:\n{source}"
        );
        checked += 1;
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("luau reference fuzz: {checked} curated cases matched");
}

// ---------------------------------------------------------------------------
// Randomized differential programs
// ---------------------------------------------------------------------------

/// Deterministic generator: the seed is printed on mismatch, so every failure
/// is reproducible without storing the program.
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
    match rng.below(14) {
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
        11 => format!("math.fmod({a}, {positive})"),
        12 => format!("math.round({a})"),
        _ => format!("math.clamp({a}, {}, {})", -rng.range(1, 9), rng.range(1, 9)),
    }
}

fn numeric_block(rng: &mut Rng) -> String {
    let first = num_expr(rng, 3);
    let second = num_expr(rng, 3);
    format!(
        "local n = {first}\n\
         print(n, tostring(n), (n + 1), (n * 2))\n\
         print({second})\n\
         print(type(n), n == n, n ~= n, n < 0, n >= 0)\n\
         print(nan ~= nil, tostring(0/0), 1/0, -1/0)\n"
    )
}

fn float_block(rng: &mut Rng) -> String {
    let n = rng.range(1, 99);
    format!(
        "print({n} / 2, {n} // 2, {n} % 2, {n} / 4 * 4 == {n})\n\
         print(math.modf({n} / 3))\n\
         print(math.fmod({n}, 3), math.fmod(-{n}, 3), math.fmod({n}, -3))\n\
         print(tostring(0.1 + 0.2), 0.1 + 0.2 == 0.3)\n\
         print(1e15, 1e16, 1e-5, 1e-4, 1e21, 1e-7)\n\
         print(2^-1, (-2)^2, 2^0.5, 0.0, -0.0, 2^53, 2^53 + 1)\n\
         print(math.isnan(0/0), math.isinf(1/0), math.isfinite(1), math.isfinite(1/0))\n"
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
         print(s:rep({n}), s:upper(), s:lower(), s:reverse())\n\
         print(s:byte({k}), s:byte({k}, {}), string.char({c1}, {c2}))\n\
         local parts = (s .. \",\" .. t):split(\",\")\n\
         print(#parts, parts[1], parts[2])\n"
        ,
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
         print(dst[1], dst[2], dst[3], dst[4])\n\
         print(table.getn({{{a}, {b}}}), table.maxn({{[1] = {c}, [7] = {d}}}))\n\
         print(table.find({{{a}, {b}, {c}}}, {c}), table.find({{{a}}}, 999))\n\
         local created = table.create(3, {a})\n\
         print(#created, created[1], created[3])\n"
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
                 local step = counter({start})\n\
                 print(step({}), step({}), step({}))\n",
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
                 for i = {low}, {high}, {step} do sum += i end\n\
                 print(sum, {low}, {high}, {step})\n\
                 local acc = 0\n\
                 for i = 1, 6 do if i % 2 == 0 then continue end acc += i end\n\
                 print(acc)\n"
            )
        }
        5 => {
            let n = rng.range(0, 8);
            format!(
                "local i, sum = 0, 0\n\
                 while i < {n} do i += 1 sum += i end\n\
                 print(i, sum)\n\
                 print(if {n} > 2 then \"big\" else \"small\")\n"
            )
        }
        _ => {
            let n = rng.range(1, 8);
            format!(
                "local i, sum = 0, 0\n\
                 repeat i += 1 sum += i until i == {n}\n\
                 print(i, sum)\n\
                 local t = {{{n}, {}}} for k, v in t do print(k + v) end\n",
                n + 1
            )
        }
    }
}

fn bit32_block(rng: &mut Rng) -> String {
    let a = rng.range(0, 0xFFFF_FFFF);
    let mut b = rng.range(0, 0xFFFF_FFFF);
    if b == 0 {
        b = 1;
    }
    let shift = rng.range(0, 33);
    format!(
        "print(bit32.band({a}, {b}), bit32.bor({a}, {b}), bit32.bxor({a}, {b}), bit32.bnot({a}))\n\
         print(bit32.lshift({a}, {shift}), bit32.rshift({a}, {shift}), bit32.arshift({a}, {shift}))\n\
         print(bit32.extract({a}, 4, 8), bit32.replace(0, {b}, 8, 16), bit32.countlz({a}), bit32.countrz({b}))\n\
         print(bit32.btest({a}, {b}), bit32.lrotate({a}, 4), bit32.rrotate({a}, 4), bit32.byteswap({a}))\n"
    )
}

fn format_block(rng: &mut Rng) -> String {
    let int = rng.range(-9999, 9999);
    let ch = rng.range(32, 126);
    let text = lit_str(rng);
    let dec = format!("{}.{}", rng.range(0, 9), rng.range(10, 99));
    let float = format!("{}.{}", rng.range(0, 9), rng.range(0, 9));
    let trunc = rng.range(0, 2000);
    match rng.below(7) {
        0 => format!(
            "print(string.format(\"%d|%5d|%-5d|%05d|%+d\", {int}, {int}, {int}, {int}, {int}))\n"
        ),
        1 => format!("print(string.format(\"%x|%X|%o|%c\", {int}, {int}, {ch}, {ch}))\n"),
        2 => format!("print(string.format(\"%s|%10s|%-10s|%.2s\", {text}, {text}, {text}, {text}))\n"),
        3 => format!(
            "print(string.format(\"%.3f|%.0f|%e|%g\", {dec}, {float}, {dec}, {float}))\n"
        ),
        4 => format!("print(string.format(\"%q|%q\", {text}, {float}))\n"),
        5 => format!(
            "print(string.format(\"%d|%x|%o|%c\", {trunc} + 0.75, {trunc} + 0.9, {trunc} + 0.1, {ch} + 0.8))\n\
             print(string.format(\"%s|%s\", {trunc}, {float}))\n"
        ),
        _ => format!(
            "print(string.format(\"%g|%g|%g|%.2g\", 1e15, 1e-5, 123456789.0, {float}))\n\
             print(string.format(\"%.17g\", {float}))\n"
        ),
    }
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
             print(string.match(\"(a(b)c)\", \"%b()\"))\n\
             print(string.gsub(\"abc\", \"%a\", {a = \"1\", b = \"2\", c = \"3\"}))\n",
        );
    }
    body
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
         print(tonumber(\"42x\"), tonumber(\"0x\"), tonumber(\"\"), tonumber(\"10\", 2))\n\
         print(tonumber(true), tonumber({{}}))\n"
    )
}

fn convert_block(rng: &mut Rng) -> String {
    let a = rng.range(1, 9);
    format!(
        "print(\"{a}\" + 1, \"0x{a}\" + 0, \"{a}\" * \"2\", \"{a}\" ^ \"2\")\n\
         print(10 .. \"\", 1.5 .. \"x\", \"a\" .. {a}, #tostring({a}))\n\
         print(tonumber({a}), tonumber(-{a}), tonumber(1.5))\n\
         print(tostring(1e14), tostring(1e15), tostring(1e-4), tostring(1e-5))\n\
         print(2^53 + 1, 2^63, 2^64)\n"
    )
}

fn pack_block(rng: &mut Rng) -> String {
    const NUMERIC: &[(&str, &str)] = &[
        ("<i4I4i8", "-123456, 4000000000, 1234567890123"),
        (">i2I2", "-1234, 65000"),
        ("<f", "1.5"),
        (">d", "-2.25"),
        ("<n", "3.5"),
        ("<j", "1234"),
        ("<l", "-1234567890123"),
        ("<J", "4000000000"),
        ("<T", "77"),
        ("<i4xI4", "7, 8"),
        ("<!2i1Xhi1", "5, 9"),
        (">I3", "70000"),
        ("<i2", "-32768"),
        (">i4", "2147483647"),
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
        format!(
            "print(string.unpack(\"{format}\", packed))\n\
             print(string.packsize(\"{format}\"))\n"
        )
    };
    format!(
        "local packed = string.pack(\"{format}\", {args})\n\
         print(#packed, string.byte(packed, 1, #packed))\n\
         {read}"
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
         print(utf8.len(\"\\xFF\"), (pcall(utf8.codepoint, \"\\xFF\")))\n\
         print(utf8.len(\"héllo\"), utf8.len(\"日本語\"))\n"
    )
}

fn buffer_block(rng: &mut Rng) -> String {
    let a = rng.range(0, 0xFFFF_FFFF);
    let b = rng.range(0, 0xFFFF);
    let f = format!("{}.{}", rng.range(0, 9), rng.range(0, 9));
    match rng.below(4) {
        0 => format!(
            "local b = buffer.create(8)\n\
             buffer.writeu32(b, 0, {a})\n\
             buffer.writei16(b, 4, {b} - 32768)\n\
             print(buffer.readu32(b, 0), buffer.readi16(b, 4), buffer.len(b))\n\
             print(buffer.readu8(b, 0), buffer.readu8(b, 7))\n"
        ),
        1 => format!(
            "local b = buffer.create(16)\n\
             buffer.writef64(b, 0, {f})\n\
             buffer.writef32(b, 8, {f})\n\
             print(buffer.readf64(b, 0), buffer.readf32(b, 8))\n\
             buffer.fill(b, 0, 0x41, 4)\n\
             print(buffer.readstring(b, 0, 4))\n"
        ),
        2 => format!(
            "local b = buffer.fromstring(\"abcdef\")\n\
             print(buffer.len(b), buffer.readstring(b, 0, 3), buffer.tostring(b))\n\
             buffer.writebits(b, 8, 4, 0xF)\n\
             print(buffer.readu8(b, 1), buffer.readbits(b, 8, 4))\n\
             buffer.copy(b, 0, buffer.fromstring(\"XY\"), 0, 2)\n\
             print(buffer.tostring(b))\n"
        ),
        _ => format!(
            "local b = buffer.create(4)\n\
             buffer.writeu8(b, 0, {})\n\
             buffer.writeu16(b, 2, {})\n\
             print(buffer.readu8(b, 0), buffer.readu16(b, 2))\n\
             print((pcall(buffer.readu32, b, 1)))\n",
            rng.range(0, 255),
            rng.range(0, 65535)
        ),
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

fn typeof_block(rng: &mut Rng) -> String {
    let n = rng.range(-5, 5);
    format!(
        "print(typeof({n}), typeof(\"{n}\"), typeof(nil), typeof(true), typeof(print), typeof({{}}))\n\
         print(typeof(buffer.create(1)), typeof(newproxy(true)), typeof(math.huge), typeof(0/0))\n\
         print(type(buffer.create(1)), type(newproxy(true)))\n\
         print(gcinfo() >= 0, _VERSION)\n\
         print(table.isfrozen(table.freeze({{}})), #table.clone({{{n}, {}}}))\n"
        ,
        n + 1
    )
}

fn sort_block(rng: &mut Rng) -> String {
    let words: Vec<String> = (0..rng.range(2, 5)).map(|_| lit_str(rng)).collect();
    let nums: Vec<String> = (0..rng.range(2, 5)).map(|_| rng.range(-99, 99).to_string()).collect();
    let recs: Vec<String> = (0..rng.range(2, 5)).map(|_| format!("{{n = {}}}", rng.range(-99, 99))).collect();
    format!(
        "local words = {{{}}}\n\
         table.sort(words, function(a, b) return a > b end)\n\
         print(table.concat(words, \",\"))\n\
         local nums = {{{}}}\n\
         table.sort(nums)\n\
         print(table.concat(nums, \",\"))\n\
         local recs = {{{}}}\n\
         table.sort(recs, function(a, b) return a.n < b.n end)\n\
         for _, r in recs do io_write(r.n) end\n",
        words.join(", "),
        nums.join(", "),
        recs.join(", "),
    )
    .replace("io_write(r.n)", "print(r.n)")
}

fn vector_block(rng: &mut Rng) -> String {
    // Small integer components keep every arithmetic result exact in `f32`,
    // so the reference and the sandbox must round identically. Transcendental
    // helpers (`normalize`, `angle`) stay out of the randomized family and are
    // covered by the curated case.
    let mk = |rng: &mut Rng| {
        format!(
            "vector.create({}, {}, {})",
            rng.range(-9, 9),
            rng.range(-9, 9),
            rng.range(-9, 9)
        )
    };
    let a = mk(rng);
    let b = mk(rng);
    let c = mk(rng);
    let scalar = rng.range(-4, 4);
    format!(
        "local a, b, c = {a}, {b}, {c}\n\
         print(a, b, c)\n\
         print(a + b, a - c, a * {scalar}, {scalar} * a, a / {scalar}, a // {scalar})\n\
         print(a * b, a / b, a // b, -a)\n\
         print(vector.magnitude(a), vector.dot(a, b), vector.cross(a, b))\n\
         print(vector.floor(a / {scalar}), vector.ceil(a / {scalar}), vector.abs(a), vector.sign(a))\n\
         print(vector.max(a, b), vector.min(a, b), vector.lerp(a, b, 0.25))\n\
         print(a == b, a == {a}, vector.zero == vector.create(0, 0, 0))\n"
    )
}

fn random_program(rng: &mut Rng) -> String {
    let families: [fn(&mut Rng) -> String; 16] = [
        numeric_block,
        float_block,
        string_block,
        table_block,
        control_block,
        bit32_block,
        pattern_block,
        parse_block,
        convert_block,
        pack_block,
        utf8_block,
        buffer_block,
        metatable_block,
        typeof_block,
        sort_block,
        vector_block,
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
    std::env::var("BAKA_LUAU_REFERENCE_CASES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value > 0)
        .unwrap_or(default)
}

#[test]
fn randomized_programs_match_the_reference_luau_interpreter() {
    let Some(luau) = find_luau() else {
        eprintln!("luau reference fuzz skipped: no `luau` interpreter on PATH and no BAKA_LUAU");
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
        let reference = run_reference(&luau, &dir, case as usize, &source);
        let expected = reference.strip_suffix('\n').unwrap_or(&reference);
        let actual = sandbox_output(&source);
        assert_eq!(
            expected, actual,
            "runtime mismatch in randomized case {case} (seed {seed:#x})\nsource:\n{source}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("luau reference fuzz: {count} randomized cases matched");
}
