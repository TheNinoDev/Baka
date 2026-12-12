use baka_runtime::{execute, execute_as, ExecResult, Language, RunStatus, RuntimeConfig, Value};

fn run(source: &str) -> ExecResult {
    let config = RuntimeConfig::default();
    execute(source, &config).expect("parse").clone()
}

fn returns(source: &str) -> Vec<serde_json::Value> {
    let result = run(source);
    assert!(
        result.error.is_none(),
        "unexpected error: {:?} (output: {:?}, unsupported: {:?})",
        result.error,
        result.output,
        result.unsupported
    );
    result.returned_json()
}

fn luau_returns(source: &str) -> Vec<serde_json::Value> {
    let result = execute_as(source, Language::Luau, &RuntimeConfig::default()).expect("parse");
    assert!(
        result.error.is_none(),
        "unexpected error: {:?} (output: {:?}, unsupported: {:?})",
        result.error,
        result.output,
        result.unsupported
    );
    result.returned_json()
}

fn lua_returns(source: &str) -> Vec<serde_json::Value> {
    let result = execute_as(source, Language::Lua, &RuntimeConfig::default()).expect("parse");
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
fn arithmetic_and_strings() {
    let r = returns(r#"local a = 1 + 2 * 3; local s = "x" .. a; return s, a, 7 // 2, 7 % 2"#);
    assert_eq!(r[0], "x7");
    assert_eq!(r[1], 7);
    assert_eq!(r[2], 3.0);
    assert_eq!(r[3], 1);
}

#[test]
fn closures_and_upvalues() {
    let r = returns(
        r#"local function counter()
             local n = 0
             return function() n = n + 1; return n end
           end
           local c = counter()
           c(); c()
           return c()"#,
    );
    assert_eq!(r[0], 3);
}

#[test]
fn assignment_target_prefixes_run_before_the_values() {
    let r = returns(
        r#"local log = {}
           local function key() log[#log + 1] = "key" return 1 end
           local function value() log[#log + 1] = "value" return 9 end
           local t = {}
           t[key()] = value()
           return table.concat(log, ","), t[1]"#,
    );
    assert_eq!(r[0], "key,value");
    assert_eq!(r[1], 9);
}

#[test]
fn multiple_assignment_targets_evaluate_left_to_right() {
    let r = returns(
        r#"local log = {}
           local function a() log[#log + 1] = "a" return 1 end
           local function b() log[#log + 1] = "b" return 2 end
           local function x() log[#log + 1] = "x" return 10 end
           local function y() log[#log + 1] = "y" return 20 end
           local t, u = {}, {}
           t[a()], u[b()] = x(), y()
           return table.concat(log, ","), t[1], u[2]"#,
    );
    assert_eq!(r[0], "a,b,x,y");
    assert_eq!(r[1], 10);
    assert_eq!(r[2], 20);
}

#[test]
fn assignment_stores_follow_the_dialect_order() {
    // PUC Lua emits the store for the last variable first and unwinds, so a
    // duplicated target keeps the leftmost value. Luau's compileStatAssign
    // assigns left to right, so it keeps the rightmost one. Oracle: Lua 5.4.5
    // and luau-lang/luau Compiler/src/Compiler.cpp.
    let duplicates = r#"local z = 0
z, z = 1, 2
local t = { 0 }
t[1], t[1] = 10, 20
return z, t[1]"#;
    let lua = lua_returns(duplicates);
    assert_eq!(lua[0].as_i64(), Some(1), "lua local: {lua:?}");
    assert_eq!(lua[1].as_i64(), Some(10), "lua index: {lua:?}");
    let luau = luau_returns(duplicates);
    assert_eq!(luau[0].as_f64(), Some(2.0), "luau local: {luau:?}");
    assert_eq!(luau[1].as_f64(), Some(20.0), "luau index: {luau:?}");

    // The store order is observable through `__newindex` as well.
    let order = r#"local seen = {}
        local sink = setmetatable({}, { __newindex = function(_, k) seen[#seen + 1] = tostring(k) end })
        sink[1], sink[2] = "a", "b"
        return table.concat(seen, ",")"#;
    assert_eq!(lua_returns(order)[0].as_str(), Some("2,1"));
    assert_eq!(luau_returns(order)[0].as_str(), Some("1,2"));
}
#[test]
fn a_target_prefix_triggers_index_metamethods_before_the_value() {
    let r = returns(
        r#"local log = {}
           local inner = { slot = 0 }
           local outer = setmetatable({}, { __index = function(_, k) log[#log + 1] = "index:" .. k return inner end })
           local function value() log[#log + 1] = "value" return 7 end
           outer.inner.slot = value()
           return table.concat(log, ","), inner.slot"#,
    );
    assert_eq!(r[0], "index:inner,value");
    assert_eq!(r[1], 7);
}

#[test]
fn string_pack_round_trips_integers_and_floats() {
    let r = returns(
        r#"local s = string.pack("<i4i4f>d", 1, 256, 1.5, 2.25)
           local a, b, c, d, pos = string.unpack("<i4i4f>d", s)
           return #s, a, b, c, d, pos"#,
    );
    assert_eq!(r[0], 20);
    assert_eq!(r[1], 1);
    assert_eq!(r[2], 256);
    assert_eq!(r[3], 1.5);
    assert_eq!(r[4], 2.25);
    assert_eq!(r[5], 21);
}

#[test]
fn string_pack_respects_endianness() {
    let r = returns(
        r#"local a = string.pack(">I2", 0x0102)
           local b = string.pack("<I2", 0x0102)
           return #a, a == "\1\2", #b, b == "\2\1""#,
    );
    assert_eq!(r[0], 2);
    assert_eq!(r[1], true);
    assert_eq!(r[2], 2);
    assert_eq!(r[3], true);
}

#[test]
fn string_pack_signs_and_widths() {
    let r = returns(
        r#"local small = string.pack("<i1", -1)
           local wide = string.pack("<i16", -1)
           local a = string.unpack("<i1", small)
           local b = string.unpack("<i16", wide)
           local c = string.unpack("<I1", "\255")
           return #wide, a, b, c"#,
    );
    assert_eq!(r[0], 16);
    assert_eq!(r[1], -1);
    assert_eq!(r[2], -1);
    assert_eq!(r[3], 255);
}

#[test]
fn string_pack_builds_length_prefixed_and_terminated_strings() {
    let r = returns(
        r#"local s = string.pack("<s2z", "abc", "de")
           local a, b, pos = string.unpack("<s2z", s)
           return s == "\3\0abcde\0", a, b, pos, #s"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], "abc");
    assert_eq!(r[2], "de");
    assert_eq!(r[3], 9);
    assert_eq!(r[4], 8);
}

#[test]
fn string_pack_pads_fixed_strings_and_supports_alignment() {
    let r = returns(
        r#"local c = string.pack("c5", "ab")
           local size = string.packsize("!4bi4")
           local s = string.pack("!4bi4", 1, 2)
           local a, b, pos = string.unpack("!4bi4", s)
           return c == "ab\0\0\0", size, #s, a, b, pos"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], 8);
    assert_eq!(r[2], 8);
    assert_eq!(r[3], 1);
    assert_eq!(r[4], 2);
    assert_eq!(r[5], 9);
}

#[test]
fn string_unpack_starts_at_the_requested_position() {
    let r = returns(r#"local v, pos = string.unpack("B", "\1\2\3", 2) return v, pos"#);
    assert_eq!(r[0], 2);
    assert_eq!(r[1], 3);
}

#[test]
fn string_pack_reports_out_of_range_values() {
    let r = returns(
        r#"local ok1 = pcall(string.pack, "B", 256)
           local ok2 = pcall(string.pack, "i1", 128)
           local ok3 = pcall(string.pack, "c2", "abc")
           local ok4 = pcall(string.pack, "z", "a\0b")
           return ok1, ok2, ok3, ok4"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
    assert_eq!(r[3], false);
}

#[test]
fn string_unpack_reports_bad_data() {
    let r = returns(
        r#"local ok1 = pcall(string.unpack, "i4", "ab")
           local ok2 = pcall(string.unpack, "z", "abc")
           local ok3 = pcall(string.unpack, "s2", "\5\0ab")
           local ok4 = pcall(string.unpack, "i16", "\0\0\0\0\0\0\0\0\1\0\0\0\0\0\0\0")
           return ok1, ok2, ok3, ok4"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
    assert_eq!(r[3], false);
}

#[test]
fn string_packsize_refuses_variable_length_formats() {
    let r = returns(
        r#"local okz = pcall(string.packsize, "z")
           local oks = pcall(string.packsize, "s4")
           local okb = pcall(string.packsize, "q")
           return okz, oks, okb"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
}

#[test]
fn luau_buffers_read_and_write_scalars() {
    let r = returns(
        r#"local b = buffer.create(24)
           buffer.writeu8(b, 0, 255)
           buffer.writei8(b, 1, -1)
           buffer.writeu16(b, 2, 0x1234)
           buffer.writei32(b, 4, -123456)
           buffer.writef32(b, 8, 1.5)
           buffer.writef64(b, 12, 2.25)
           return type(b), buffer.len(b), buffer.readu8(b, 0), buffer.readi8(b, 1),
                  buffer.readu16(b, 2), buffer.readi32(b, 4), buffer.readf32(b, 8),
                  buffer.readf64(b, 12)"#,
    );
    assert_eq!(r[0], "buffer");
    assert_eq!(r[1], 24);
    assert_eq!(r[2], 255);
    assert_eq!(r[3], -1);
    assert_eq!(r[4], 0x1234);
    assert_eq!(r[5], -123456);
    assert_eq!(r[6], 1.5);
    assert_eq!(r[7], 2.25);
}

#[test]
fn luau_buffer_writes_truncate_to_the_target_width() {
    let r = returns(
        r#"local b = buffer.create(4)
           buffer.writeu8(b, 0, 300)
           buffer.writei16(b, 1, 0x12345)
           buffer.writeu8(b, 3, -1)
           return buffer.readu8(b, 0), buffer.readi16(b, 1), buffer.readu8(b, 3)"#,
    );
    assert_eq!(r[0], 44);
    assert_eq!(r[1], 0x2345);
    assert_eq!(r[2], 255);
}

#[test]
fn luau_buffers_support_strings_copy_and_fill() {
    let r = returns(
        r#"local a = buffer.create(6)
           buffer.fill(a, 0, 65)
           buffer.fill(a, 1, 66, 2)
           local c = buffer.create(6)
           buffer.copy(c, 0, a)
           buffer.copy(c, 2, c, 0, 2)
           local text = buffer.create(8)
           buffer.writestring(text, 1, "hello")
           local from = buffer.fromstring("xyz")
           return buffer.tostring(a), buffer.tostring(c), buffer.tostring(text),
                  buffer.readstring(text, 1, 5), buffer.len(from), buffer.tostring(from)"#,
    );
    assert_eq!(r[0], "ABBAAA");
    assert_eq!(r[1], "ABABAA");
    assert_eq!(r[2], "\u{0}hello\u{0}\u{0}");
    assert_eq!(r[3], "hello");
    assert_eq!(r[4], 3);
    assert_eq!(r[5], "xyz");
}

#[test]
fn luau_buffers_support_bit_fields() {
    let r = returns(
        r#"local b = buffer.create(4)
           buffer.writebits(b, 1, 3, 5)
           local first = buffer.readbits(b, 1, 3)
           local byte = buffer.readu8(b, 0)
           buffer.writebits(b, 1, 3, 0)
           return first, byte, buffer.readu8(b, 0)"#,
    );
    assert_eq!(r[0], 5.0);
    assert_eq!(r[1], 10);
    assert_eq!(r[2], 0);
}

#[test]
fn luau_buffers_are_reference_values_with_bounds_errors() {
    let r = returns(
        r#"local a = buffer.create(4)
           local b = buffer.create(4)
           local ok1 = pcall(buffer.readu32, a, 1)
           local ok2 = pcall(buffer.readstring, a, 0, 5)
           local ok3 = pcall(buffer.writeu8, a, 4, 1)
           local ok4 = pcall(buffer.readbits, a, 30, 4)
           local ok5 = pcall(buffer.create, -1)
           local ok6 = pcall(buffer.copy, a, 3, b)
           local ok7 = pcall(function() return a[0] end)
           local ok8 = pcall(function() return #a end)
           return a == a, a == b, rawequal(a, a), rawequal(a, b),
                  string.sub(tostring(a), 1, 6), ok1, ok2, ok3, ok4, ok5, ok6, ok7, ok8"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], true);
    assert_eq!(r[3], false);
    assert_eq!(r[4], "buffer");
    for value in &r[5..] {
        assert_eq!(value, false);
    }
}

#[test]
fn varargs_and_multiple_returns() {
    let r = returns(
        r#"local function f(a, ...)
             return select('#', ...), a, ...
           end
           local n, a, b, c = f(10, 20, 30, 40)
           return n, a, b, c"#,
    );
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 10);
    assert_eq!(r[2], 20);
    assert_eq!(r[3], 30);
}

#[test]
fn tables_pairs_and_ipairs() {
    let r = returns(
        r#"local t = {10, 20, 30, x = 5}
           local sum = 0
           for i, v in ipairs(t) do sum = sum + v * i end
           local keys = 0
           for k, v in pairs(t) do keys = keys + 1 end
           return sum, keys, #t"#,
    );
    assert_eq!(r[0], 140);
    assert_eq!(r[1], 4);
    assert_eq!(r[2], 3.0);
}

#[test]
fn lua_54_table_library_honours_metamethods() {
    // Lua 5.4's table library routes its length and integer accesses through
    // the '#' and indexing operators, so a proxy with __len/__index works.
    // Luau instead reads raw slots, which luau_table_library_stays_raw pins
    // separately.
    let r = lua_returns(
        r#"local proxy = setmetatable({}, {
             __len = function() return 3 end,
             __index = function(_, k) if k <= 3 then return "v" .. k end end,
           })
           local concatenated = table.concat(proxy, ",")
           local unpacked = table.concat({ table.unpack(proxy, 1, 3) }, ",")
           local moved = table.move(proxy, 1, 3, 1, {})
           local iterated = {}
           for i, v in ipairs(proxy) do iterated[#iterated + 1] = i .. ":" .. v end
           table.insert(proxy, 2, "X")
           local inserted = proxy[1] .. "," .. proxy[2] .. "," .. proxy[3] .. "," .. proxy[4]
           local removed = table.remove(setmetatable({10, 20, 30}, { __len = function() return 3 end }), 1)
           local removed_proxy = table.remove(setmetatable({10, 20}, { __index = function(_, k) return "v" .. k end }), 3)
           local sorted = setmetatable({}, {
             __len = function() return 3 end,
             __index = function(_, k) return 4 - k end,
           })
           table.sort(sorted)
           local order = table.concat({ sorted[1], sorted[2], sorted[3] }, ",")
           local objects = {
             setmetatable({ v = 3 }, { __lt = function(a, b) return a.v < b.v end }),
             setmetatable({ v = 1 }, { __lt = function(a, b) return a.v < b.v end }),
             setmetatable({ v = 2 }, { __lt = function(a, b) return a.v < b.v end }),
           }
           table.sort(objects)
           return concatenated, unpacked, table.concat(moved, ","), table.concat(iterated, ","),
                  inserted, removed, removed_proxy, order,
                  objects[1].v .. "," .. objects[2].v .. "," .. objects[3].v"#,
    );
    assert_eq!(r[0], "v1,v2,v3");
    assert_eq!(r[1], "v1,v2,v3");
    assert_eq!(r[2], "v1,v2,v3");
    assert_eq!(r[3], "1:v1,2:v2,3:v3");
    assert_eq!(r[4], "v1,X,v2,v3");
    assert_eq!(r[5], 10);
    assert_eq!(r[6], "v3");
    assert_eq!(r[7], "1,2,3");
    assert_eq!(r[8], "1,2,3");
}

#[test]
fn lua_54_ipairs_and_pairs_accept_any_value() {
    // luaL_checkany: a non-table is returned as the state and only the
    // iterator/next call raises. __pairs is honourd in Lua mode.
    let r = lua_returns(
        r#"local ok_i = pcall(ipairs, 5)
           local ok_p = pcall(pairs, 5)
           local f, t, s = ipairs(5)
           local later = pcall(f, t, s)
           local p = setmetatable({}, { __pairs = function()
             local state = { only = true }
             return function(st, k)
               if k == nil then return "only", st.only end
             end, state, nil
           end })
           local seen = 0
           for _ in pairs(p) do seen = seen + 1 end
           local hits = 0
           local virtual = setmetatable({}, { __index = function(_, k)
             if k == 1 then return "one" end
           end })
           for _ in ipairs(virtual) do hits = hits + 1 end
           local saved = next
           next = function() return nil end
           local stable = 0
           for _ in pairs({ 1, 2 }) do stable = stable + 1 end
           next = saved
           -- luaL_getmetafield reads the metatable of any value, so the
           -- shared string metatable can supply __pairs.
           debug.setmetatable("", { __index = string, __pairs = function(x)
             local n = 0
             return function(_, k)
               n = n + 1
               if n <= 2 then return n, string.upper(x) .. n end
             end, x, nil
           end })
           local got = {}
           for k, v in pairs("ab") do got[#got + 1] = k .. ":" .. v end
           -- luaL_getmetafield reads through lua_getfield, so the metatable's
           -- own __index can supply __pairs.
           local indirect = setmetatable({}, setmetatable({}, {
             __index = { __pairs = function() return next, { z = 7 }, nil end },
           }))
           local indirect_value = nil
           for _, v in pairs(indirect) do indirect_value = v end
           return ok_i, ok_p, later, seen, hits, stable, table.concat(got, ","), indirect_value"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], 1);
    assert_eq!(r[4], 1);
    assert_eq!(r[5], 2);
    assert_eq!(r[6], "1:AB1,2:AB2");
    assert_eq!(r[7], 7);
}

#[test]
fn luau_table_library_stays_raw() {
    // Luau's table library uses lua_objlen and raw slots; __index/__len must
    // not leak into it, and pairs ignores __pairs.
    let r = luau_returns(
        r#"local proxy = setmetatable({}, {
             __index = function(_, k) return k end,
             __len = function() return 2 end,
             __pairs = function()
               local state = { only = true }
               return function(st, k)
                 if k == nil then return "only", st.only end
               end, state, nil
             end,
           })
           local n = 0
           for _ in ipairs(proxy) do n = n + 1 end
           local pairs_n = 0
           for _ in pairs(proxy) do pairs_n = pairs_n + 1 end
           return n, pairs_n, table.concat(proxy, ","), table.unpack(proxy, 1, 2)"#,
    );
    assert_eq!(r[0], 0.0);
    assert_eq!(r[1], 0.0);
    assert_eq!(r[2], "");
    assert_eq!(r[3], serde_json::Value::Null);
    assert_eq!(r[4], serde_json::Value::Null);
}

#[test]
fn gsub_replacement_tables_honour_index() {
    // Lua and Luau both query the replacement table with lua_gettable, so a
    // prototype __index drives the substitution.
    let r = lua_returns(
        r#"local upper = setmetatable({}, { __index = function(_, k) return k:upper() end })
           local brackets = setmetatable({}, { __index = function(_, k) return "[" .. k .. "]" end })
           local a, na = ("abc"):gsub("%a", upper)
           local b, nb = ("abc"):gsub("%a", brackets)
           local c, nc = ("abc"):gsub("%a", { a = false })
           return a, na, b, nb, c, nc"#,
    );
    assert_eq!(r[0], "ABC");
    assert_eq!(r[1], 3);
    assert_eq!(r[2], "[a][b][c]");
    assert_eq!(r[3], 3);
    assert_eq!(r[4], "abc");
    assert_eq!(r[5], 3);

    let luau = luau_returns(
        r#"local upper = setmetatable({}, { __index = function(_, k) return k:upper() end })
           local s, count = ("abc"):gsub("%a", upper)
           return s, count"#,
    );
    assert_eq!(luau[0], "ABC");
    assert_eq!(luau[1], 3);
}

#[test]
fn fmod_missing_operands_raise_catchable_errors() {
    let r = lua_returns(
        r#"local ok1, err1 = pcall(math.fmod, 1)
           local ok2, err2 = pcall(math.fmod)
           local ok3, err3 = pcall(math.fmod, 1, 0)
           return ok1, string.find(err1, "number expected") ~= nil, ok2,
                  string.find(err2, "number expected") ~= nil, ok3, err3"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], true);
    assert_eq!(r[4], false);
    assert_eq!(r[5], "bad argument #2 to 'math.fmod' (zero)");

    let luau = luau_returns(
        r#"local ok, err = pcall(math.fmod, 1)
           return ok, string.find(err, "missing argument #2 to 'fmod'") ~= nil"#,
    );
    assert_eq!(luau[0], false);
    assert_eq!(luau[1], true);

}

#[test]
fn luau_argument_diagnostics_use_the_reference_wording() {
    let r = luau_returns(
        r#"local function err(f)
             local ok, e = pcall(f)
             return e
           end
           local cases = {
             function() return ("x"):sub({}) end,
             function() return ("x"):sub() end,
             function() return string.sub() end,
             function() return math.floor("x") end,
             function() return table.insert(nil, 1) end,
             function() return setmetatable(nil, {}) end,
             function() return setmetatable({}) end,
             function() return string.format("%d") end,
             function() return string.format("%y", 1) end,
             function() return string.format("%5", 1) end,
             function() return tonumber() end,
             function() return tostring() end,
             function() return pcall() end,
             function() return ipairs(nil) end,
             function() return coroutine.resume() end,
             function() return coroutine.status(1) end,
             function() return utf8.codepoint("x", 5) end,
             function() return string.char(300) end,
           }
           local out = {}
           for _, f in ipairs(cases) do
             out[#out + 1] = err(f)
           end
           return table.unpack(out)"#,
    );
    let expected = [
        "invalid argument #2 to 'sub' (number expected, got table)",
        "missing argument #2 to 'sub' (number expected)",
        "missing argument #1 to 'sub' (string expected)",
        "invalid argument #1 to 'floor' (number expected, got string)",
        "invalid argument #1 to 'insert' (table expected, got nil)",
        "invalid argument #1 to 'setmetatable' (table expected, got nil)",
        "missing argument #2 to 'setmetatable' (nil or table expected)",
        "missing argument #2",
        "invalid option '%y' to 'format'",
        "invalid option '%",
        "missing argument #1",
        "missing argument #1",
        "missing argument #1",
        "invalid argument #1 to 'ipairs' (table expected, got nil)",
        "missing argument #1 to 'resume' (thread expected)",
        "invalid argument #1 to 'status' (thread expected, got number)",
        "invalid argument #3 to 'codepoint' (out of range)",
        "invalid argument #1 to 'char' (invalid value)",
    ];
    assert_eq!(r.len(), expected.len());
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(r[i], *want, "case {i}");
    }
}

#[test]
fn lua_argument_diagnostics_keep_the_lua_wording() {
    let r = lua_returns(
        r#"local function err(f)
             local ok, e = pcall(f)
             return e
           end
           return err(function() return ("x"):sub({}) end),
                  err(function() return string.sub() end),
                  err(function() return string.format() end),
                  err(function() return setmetatable({}) end),
                  err(function() return math.random(5, 1) end),
                  err(function() return coroutine.resume() end),
                  err(function() return tonumber() end),
                  err(function() return tostring() end),
                  err(function() return pcall() end),
                  err(function() return table.insert(nil, 1) end),
                  err(function() return string.char(300) end),
                  err(function() return os.date("%Q") end)"#,
    );
    let expected = [
        "bad argument #1 to 'sub' (number expected, got table)",
        "bad argument #1 to 'sub' (string expected, got no value)",
        "bad argument #1 to 'format' (string expected, got no value)",
        "bad argument #2 to 'setmetatable' (nil or table expected, got no value)",
        "bad argument #1 to 'random' (interval is empty)",
        "bad argument #1 to 'resume' (thread expected, got no value)",
        "bad argument #1 to 'tonumber' (value expected)",
        "bad argument #1 to 'tostring' (value expected)",
        "bad argument #1 to 'pcall' (value expected)",
        "bad argument #1 to 'insert' (table expected, got nil)",
        "bad argument #1 to 'char' (value out of range)",
        "bad argument #1 to 'date' (invalid conversion specifier '%Q')",
    ];
    assert_eq!(r.len(), expected.len());
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(r[i], *want, "case {i}");
    }
}

#[test]
fn dialect_specific_argument_checks_match_the_reference() {
    let luau = luau_returns(
        r#"local ok1, e1 = pcall(ipairs, nil)
           local ok2, e2 = pcall(pairs, 1)
           local ok3 = pcall(utf8.char, 0x110000)
           local ok4, e4 = pcall(setmetatable, {})
           local ok5 = pcall(setmetatable, {}, nil)
           local ok6 = pcall(string.format, "%5q", "a")
           local ok7 = pcall(table.remove, {}, 9)
           return ok1, e1, ok2, e2, ok3, ok4, e4, ok5, ok6, ok7,
                  string.format("%5q", "AB") == '"AB"', utf8.char(0x10FFFF):len()"#,
    );
    assert_eq!(luau[0], false);
    assert_eq!(luau[1], "invalid argument #1 to 'ipairs' (table expected, got nil)");
    assert_eq!(luau[2], false);
    assert_eq!(luau[3], "invalid argument #1 to 'pairs' (table expected, got number)");
    assert_eq!(luau[4], false);
    assert_eq!(luau[5], false);
    assert_eq!(luau[6], "missing argument #2 to 'setmetatable' (nil or table expected)");
    assert_eq!(luau[7], true);
    assert_eq!(luau[8], true);
    assert_eq!(luau[9], true);
    assert_eq!(luau[10], true);
    assert_eq!(luau[11], 4);

    let lua = lua_returns(
        r#"local ok1 = pcall(ipairs, nil)
           local ok2 = pcall(utf8.char, 0x110000)
           local ok3, e3 = pcall(setmetatable, {})
           local ok4 = pcall(setmetatable, {}, nil)
           local ok5 = pcall(string.format, "%5q", "a")
           local ok6 = pcall(table.remove, {}, 9)
           return ok1, ok2, ok3, e3, ok4, ok5, ok6"#,
    );
    assert_eq!(lua[0], true);
    assert_eq!(lua[1], true);
    assert_eq!(lua[2], false);
    assert_eq!(lua[3], "bad argument #2 to 'setmetatable' (nil or table expected, got no value)");
    assert_eq!(lua[4], true);
    assert_eq!(lua[5], false);
    assert_eq!(lua[6], false);
}

#[test]
fn random_argument_shapes_follow_the_reference_dialects() {
    // Lua 5.4 answers a single zero with a full-width integer; Luau calls the
    // same shape an empty interval. Both refuse a third argument.
    let lua = lua_returns(
        r#"local ok = pcall(math.random, 0)
           local zero = math.random(0)
           local ok_neg, e_neg = pcall(math.random, -1)
           local ok_many, e_many = pcall(math.random, 1, 2, 3)
           return ok, math.type(zero), ok_neg, e_neg, ok_many, e_many"#,
    );
    assert_eq!(lua[0], true);
    assert_eq!(lua[1], "integer");
    assert_eq!(lua[2], false);
    assert_eq!(lua[3], "bad argument #1 to 'math.random' (interval is empty)");
    assert_eq!(lua[4], false);
    assert_eq!(lua[5], "wrong number of arguments");

    let luau = luau_returns(
        r#"local ok_zero, e_zero = pcall(math.random, 0)
           local ok_many, e_many = pcall(math.random, 1, 2, 3)
           return ok_zero, e_zero, ok_many, e_many"#,
    );
    assert_eq!(luau[0], false);
    assert_eq!(luau[1], "invalid argument #1 to 'random' (interval is empty)");
    assert_eq!(luau[2], false);
    assert_eq!(luau[3], "wrong number of arguments");
}

#[test]
fn pcall_and_error() {
    let r = returns(
        r#"local ok, err = pcall(function() error("boom") end)
           local ok2 = pcall(function() return 1 end)
           return ok, string.find(err, "boom") ~= nil, ok2"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], true);
    assert_eq!(r[2], true);
}

#[test]
fn coroutine_yield_suspends_until_the_next_resume() {
    // A real suspension: the first resume reports the yielded values and
    // leaves the thread suspended, the second resume sends its arguments back
    // as the result of `yield`, and only the third call sees a dead thread.
    let r = returns(
        r#"local co = coroutine.create(function(a)
             local b, c = coroutine.yield(a + 1, a + 2)
             return b + c
           end)
           local ok1, y1, y2 = coroutine.resume(co, 10)
           local st1 = coroutine.status(co)
           local ok2, sum = coroutine.resume(co, 20, 30)
           local st2 = coroutine.status(co)
           local ok3, err3 = coroutine.resume(co)
           local w = coroutine.wrap(function(a)
             local b = coroutine.yield(a * 2)
             return b
           end)
           local w1 = w(4)
           local w2 = w(7)
           local wok, werr = pcall(w, 99)
           local running, main = coroutine.running()
           return ok1, y1, y2, st1, ok2, sum, st2, ok3, err3,
                  w1, w2, wok, werr, coroutine.isyieldable(), running, main"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], 11);
    assert_eq!(r[2], 12);
    assert_eq!(r[3], "suspended");
    assert_eq!(r[4], true);
    assert_eq!(r[5], 50);
    assert_eq!(r[6], "dead");
    assert_eq!(r[7], false);
    assert_eq!(r[8], "cannot resume dead coroutine");
    assert_eq!(r[9], 8);
    assert_eq!(r[10], 7);
    assert_eq!(r[11], false);
    let werr = r[12].as_str().unwrap_or_default();
    assert!(
        werr.contains("cannot resume dead coroutine"),
        "unexpected wrap error: {werr:?}"
    );
    assert_eq!(r[13], false, "the main thread is not yieldable in Lua 5.4");
    assert_eq!(r[14], "thread", "running reports the main thread object");
    assert_eq!(r[15], true, "the main thread reports itself as main");
}

#[test]
fn coroutine_status_tracks_suspension_and_the_normal_resumer() {
    let r = returns(
        r#"local main = coroutine.running()
           local seen = {}
           local outer
           local inner
           inner = coroutine.create(function()
             seen[1] = coroutine.status(coroutine.running())
             seen[2] = coroutine.status(outer)
             seen[3] = coroutine.status(main)
             seen[4] = coroutine.isyieldable()
             coroutine.yield()
             seen[7] = coroutine.status(main)
           end)
           outer = coroutine.create(function()
             coroutine.resume(inner)
             seen[5] = coroutine.status(inner)
             seen[6] = coroutine.status(outer)
             coroutine.resume(inner)
           end)
           coroutine.resume(outer)
           seen[8] = coroutine.status(outer)
           seen[9] = coroutine.status(main)
           return seen[1], seen[2], seen[3], seen[4], seen[5], seen[6],
                  seen[7], seen[8], seen[9]"#,
    );
    assert_eq!(r[0], "running");
    assert_eq!(r[1], "normal");
    assert_eq!(r[2], "normal");
    assert_eq!(r[3], true);
    assert_eq!(r[4], "suspended");
    assert_eq!(r[5], "running");
    assert_eq!(r[6], "normal");
    assert_eq!(r[7], "dead");
    assert_eq!(r[8], "running");
}

#[test]
fn coroutine_running_inside_a_body_reports_that_thread() {
    let r = returns(
        r#"local co
           co = coroutine.create(function()
             local running, main = coroutine.running()
             return running == co, main, coroutine.isyieldable()
           end)
           local ok, same, ismain, yieldable = coroutine.resume(co)
           return ok, same, ismain, yieldable"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], true);
}

#[test]
fn coroutine_yield_is_allowed_inside_pcall() {
    // pcall and xpcall are yieldable in both references: the suspension may
    // cross their native frame.
    let r = returns(
        r#"local co = coroutine.create(function()
             local ok, a, b = pcall(function()
               return coroutine.yield(1, 2)
             end)
             return ok, a, b
           end)
           local ok1, y1, y2 = coroutine.resume(co)
           local ok2, pok, a, b = coroutine.resume(co, 7, 8)
           return ok1, y1, y2, ok2, pok, a, b"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], 1);
    assert_eq!(r[2], 2);
    assert_eq!(r[3], true);
    assert_eq!(r[4], true);
    assert_eq!(r[5], 7);
    assert_eq!(r[6], 8);
}

#[test]
fn a_yield_across_a_native_library_callback_is_refused() {
    // The reference only lets a yield cross a C function that installed a
    // continuation. A sort comparator, a gsub replacement and a metamethod
    // reached from a host routine are hard boundaries, so the yield raises
    // and the coroutine dies instead of parking the native frame.
    let r = returns(
        r#"local function capture(body)
             local co = coroutine.create(body)
             local ok, err = coroutine.resume(co)
             return ok, err, coroutine.status(co)
           end
           local s_ok, s_err, s_st = capture(function()
             table.sort({3, 1, 2}, function(a, b)
               coroutine.yield("cmp")
               return a < b
             end)
           end)
           local g_ok, g_err, g_st = capture(function()
             ("ab"):gsub(".", function(c)
               coroutine.yield("g")
               return c
             end)
           end)
           local t_ok, t_err, t_st = capture(function()
             tostring(setmetatable({}, { __tostring = function()
               coroutine.yield("ts")
               return "x"
             end }))
           end)
           return s_ok, s_err, s_st, g_ok, g_err, g_st, t_ok, t_err, t_st"#,
    );
    for base in [0, 3, 6] {
        assert_eq!(r[base], false);
        assert_eq!(r[base + 1], "attempt to yield across a C-call boundary");
        assert_eq!(r[base + 2], "dead");
    }
}

#[test]
fn a_yield_across_a_native_library_callback_uses_the_luau_wording() {
    let r = luau_returns(
        r#"local co = coroutine.create(function()
             local t = {3, 1, 2}
             table.sort(t, function(a, b)
               coroutine.yield("cmp")
               return a < b
             end)
           end)
           local ok, err = coroutine.resume(co)
           return ok, err, coroutine.status(co)"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "attempt to yield across metamethod/C-call boundary"
    );
    assert_eq!(r[2], "dead");
}

#[test]
fn a_yield_inside_the_load_reader_is_refused() {
    // load calls its reader through luaD_callnoyield: the reader's error is
    // caught and returned as load's second value, so the body can keep going
    // after the attempt, exactly like the reference.
    let r = lua_returns(
        r#"local co = coroutine.create(function()
             local f, err = load(function()
               coroutine.yield("reader")
               return nil
             end)
             return f, err
           end)
           local ok, f, err = coroutine.resume(co)
           local second_ok, second_err = coroutine.resume(co)
           return ok, f, err, second_ok, second_err"#,
    );
    assert_eq!(r[0], true);
    assert!(r[1].is_null());
    assert_eq!(r[2], "attempt to yield across a C-call boundary");
    assert_eq!(r[3], false);
    assert_eq!(r[4], "cannot resume dead coroutine");
}

#[test]
fn a_luau_yield_inside_a_vm_metamethod_is_refused() {
    // Luau's VM calls every metamethod as a C function, so a suspension in
    // one raises the metamethod/C-call boundary error and kills the thread.
    // `__call` is the exception: it is dispatched like an ordinary call.
    let r = luau_returns(
        r#"local function probe(body)
             local co = coroutine.create(body)
             local ok, msg = coroutine.resume(co)
             return ok, msg, coroutine.status(co)
           end
           local i_ok, i_msg, i_st = probe(function()
             local t = setmetatable({}, { __index = function(_, k)
               coroutine.yield("idx")
               return k
             end })
             return t.x
           end)
           local a_ok, a_msg, a_st = probe(function()
             return setmetatable({}, { __add = function()
               coroutine.yield("add")
               return 7
             end }) + 1
           end)
           local e_ok, e_msg, e_st = probe(function()
             local mt = { __eq = function()
               coroutine.yield("eq")
               return true
             end }
             return setmetatable({}, mt) == setmetatable({}, mt)
           end)
           local n_ok, n_msg, n_st = probe(function()
             local t = setmetatable({}, { __newindex = function(t, k, v)
               coroutine.yield("ni")
               rawset(t, k, v)
             end })
             t.x = 5
             return rawget(t, "x")
           end)
           local c_ok, c_msg, c_st = probe(function()
             return setmetatable({}, { __concat = function()
               coroutine.yield("cat")
               return "joined"
             end }) .. "x"
           end)
           local l_ok, l_msg, l_st = probe(function()
             return #setmetatable({}, { __len = function()
               coroutine.yield("len")
               return 3
             end })
           end)
           local co = coroutine.create(function()
             local t = setmetatable({}, { __call = function(_, x)
               coroutine.yield("call")
               return x
             end })
             return t(9)
           end)
           local call_ok, call_y = coroutine.resume(co)
           local call_done, call_v = coroutine.resume(co)
           return i_ok, i_msg, i_st, a_ok, a_msg, a_st,
                  e_ok, e_msg, e_st, n_ok, n_msg, n_st,
                  c_ok, c_msg, c_st, l_ok, l_msg, l_st,
                  call_ok, call_y, call_done, call_v"#,
    );
    for base in [0, 3, 6, 9, 12, 15] {
        assert_eq!(r[base], false);
        assert_eq!(
            r[base + 1],
            "attempt to yield across metamethod/C-call boundary"
        );
        assert_eq!(r[base + 2], "dead");
    }
    assert_eq!(r[18], true);
    assert_eq!(r[19], "call");
    assert_eq!(r[20], true);
    assert_eq!(r[21], 9.0);
}

#[test]
fn a_lua_yield_inside_a_vm_metamethod_is_allowed() {
    // Lua's VM calls a metamethod as an ordinary Lua call and installs the
    // continuation, so the same suspension is legal in the Lua dialect.
    let r = lua_returns(
        r#"local co = coroutine.create(function()
             return setmetatable({}, { __add = function()
               coroutine.yield("add")
               return 7
             end }) + 1
           end)
           local first_ok, first_y = coroutine.resume(co)
           local second_ok, second_v = coroutine.resume(co)
           local co2 = coroutine.create(function()
             local t = setmetatable({}, { __index = function(_, k)
               coroutine.yield("idx")
               return k
             end })
             return t.x
           end)
           local third_ok, third_y = coroutine.resume(co2)
           local fourth_ok, fourth_v = coroutine.resume(co2)
           return first_ok, first_y, second_ok, second_v,
                  third_ok, third_y, fourth_ok, fourth_v"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], "add");
    assert_eq!(r[2], true);
    assert_eq!(r[3], 7);
    assert_eq!(r[4], true);
    assert_eq!(r[5], "idx");
    assert_eq!(r[6], true);
    assert_eq!(r[7], "x");
}

#[test]
fn a_yield_inside_the_xpcall_message_handler_is_refused() {
    // xpcall is yieldable, but the reference calls its message handler with
    // luaD_callnoyield, so a suspension there becomes "error in error
    // handling" like any other handler failure.
    let r = returns(
        r#"local co = coroutine.create(function()
             return xpcall(function() error("x") end, function(msg)
               coroutine.yield("handler")
               return msg
             end)
           end)
           local ok, handled, err = coroutine.resume(co)
           return ok, handled, err"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], "error in error handling");
}

#[test]
fn coroutine_wrap_propagates_the_body_error() {
    let r = returns(
        r#"local w = coroutine.wrap(function() error("kaput") end)
           local ok, err = pcall(w)
           return ok, string.find(err, "kaput", 1, true) ~= nil"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], true);
}

#[test]
fn coroutine_close_discards_a_suspended_body() {
    let r = returns(
        r#"local ran = false
           local co = coroutine.create(function()
             coroutine.yield()
             ran = true
           end)
           coroutine.resume(co)
           local before = coroutine.status(co)
           local ok = coroutine.close(co)
           return before, ok, coroutine.status(co), ran"#,
    );
    assert_eq!(r[0], "suspended");
    assert_eq!(r[1], true);
    assert_eq!(r[2], "dead");
    assert_eq!(r[3], false);
}

#[test]
fn suspended_coroutine_body_is_not_executed_at_end_of_run() {
    let result = run(
        r#"local co = coroutine.create(function()
             print("before")
             coroutine.yield()
             print("after")
           end)
           coroutine.resume(co)
           print("main")"#,
    );
    assert!(result.error.is_none(), "unexpected error: {:?}", result.error);
    assert_eq!(result.stdout, b"before\nmain\n");
    assert_eq!(result.status, RunStatus::Completed);
}

#[test]
fn coroutine_step_budget_is_shared_with_the_run() {
    let config = RuntimeConfig::default().with_step_limit(10_000);
    let result = execute(
        r#"local co = coroutine.create(function() while true do end end)
           coroutine.resume(co)
           return "unreachable""#,
        &config,
    )
    .expect("parse")
    .clone();
    assert_eq!(
        result.status,
        RunStatus::BudgetExceeded,
        "unexpected result: {:?}",
        result.error
    );
    assert!(result.steps >= 10_000);
}

#[test]
fn a_recursive_resume_chain_reports_a_catchable_overflow() {
    // A resume runs its body in a fresh execution context with its own call
    // depth, so the per-context stack limit cannot see the resumer chain. The
    // shared resume count stops the chain at the same budget instead of
    // allocating one fiber per level until the process stack dies. The
    // reference raises a catchable `C stack overflow` there, so a protected
    // caller recovers instead of the whole run being aborted.
    let result = run(
        r#"local function nest(n)
             if n <= 0 then return 0 end
             local co = coroutine.create(function() return nest(n - 1) end)
             local ok, value = coroutine.resume(co)
             if not ok then error(value) end
             return value
           end
           local ok, err = pcall(nest, 400)
           return ok, tostring(err):find("C stack overflow") ~= nil"#,
    );
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "unexpected result: {:?}",
        result.error
    );
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(values[1], true);
}

#[test]
fn a_coroutine_body_reaches_the_depth_limit_before_its_native_stack() {
    // A resume runs its body on a fiber, so the call-depth gate must trip
    // before that fiber's native stack does. The fiber reserves native stack
    // sized for the permitted call depth for exactly this reason; a body that
    // recurses past the limit reports the reference `stack overflow` error
    // through resume instead of faulting the process. This runs at the
    // default depth, so the test proves the real limit fits the reservation
    // in a debug build.
    let result = run(
        r#"local function nest(n)
             if n == 0 then return 0 end
             return nest(n - 1) + 1
           end
           local co = coroutine.create(function() return nest(500) end)
           local ok, value = coroutine.resume(co)
           return ok, tostring(value):find("stack overflow") ~= nil, coroutine.status(co)"#,
    );
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "unexpected result: {:?}",
        result.error
    );
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(values[1], true);
    assert_eq!(values[2], "dead");
}

#[test]
fn proper_tail_calls_reuse_the_frame() {
    // Lua and Luau both replace the calling frame for `return f(...)`. A
    // tail-recursive function is therefore bounded by the step budget rather
    // than by the call-depth limit, even when the chain is far deeper than the
    // default 180-frame sandbox limit.
    let values = returns(
        r#"local function count(n)
             if n == 0 then return 0 end
             return count(n - 1)
           end
           return count(5000)"#,
    );
    assert_eq!(values[0], 0);
}

#[test]
fn mutual_tail_calls_reuse_the_frame() {
    let values = returns(
        r#"local even, odd
           function even(n)
             if n == 0 then return true end
             return odd(n - 1)
           end
           function odd(n)
             if n == 0 then return false end
             return even(n - 1)
           end
           return even(5000)"#,
    );
    assert_eq!(values[0], true);
}

#[test]
fn callable_table_tail_calls_reuse_the_frame() {
    // `return self(n - 1)` calls a table through `__call`. The reference VM
    // reaches the handler through the same tail-call path, so the handler's
    // frame is replaced for every link instead of growing the native stack.
    let values = returns(
        r#"local callable = {}
           callable.__call = function(self, n)
             if n == 0 then return 0 end
             return self(n - 1)
           end
           setmetatable(callable, callable)
           return callable(5000)"#,
    );
    assert_eq!(values[0], 0);
}

#[test]
fn method_tail_calls_reuse_the_frame() {
    let values = returns(
        r#"local counter = { value = 0 }
           function counter:step(n)
             if n == 0 then return self.value end
             self.value = self.value + 1
             return self:step(n - 1)
           end
           return counter:step(5000)"#,
    );
    assert_eq!(values[0], 5000);
}

#[test]
fn a_protected_tail_call_keeps_every_return_value() {
    let values = returns(
        r#"local function many() return 1, 2, 3 end
           local function wrap() return many() end
           local ok, a, b, c = pcall(wrap)
           return ok, a, b, c"#,
    );
    assert_eq!(values, vec![serde_json::json!(true), serde_json::json!(1), serde_json::json!(2), serde_json::json!(3)]);
}

#[test]
fn a_parenthesised_tail_position_call_keeps_one_value() {
    // `return (f())` lowers to a truncation wrapper and is not a proper tail
    // call: the callee could return several values, but the parentheses keep
    // only the first. A tail-recursive dispatcher reaches it after 1000
    // frame replacements.
    let values = returns(
        r#"local function many() return 1, 2, 3 end
           local function wrap() return (many()) end
           local function dispatch(n)
             if n == 0 then return wrap() end
             return dispatch(n - 1)
           end
           return dispatch(1000)"#,
    );
    assert_eq!(values, vec![serde_json::json!(1)]);
}

#[test]
fn a_tail_call_expands_a_trailing_multi_return_argument() {
    let values = returns(
        r#"local function many() return 1, 2, 3 end
           local function collect(a, b, c) return a, b, c end
           local function wrap() return collect(many()) end
           local function dispatch(n)
             if n == 0 then return wrap() end
             return dispatch(n - 1)
           end
           return dispatch(1000)"#,
    );
    assert_eq!(values, vec![serde_json::json!(1), serde_json::json!(2), serde_json::json!(3)]);
}

#[test]
fn nested_recursion_still_hits_the_depth_limit() {
    // Only a call in tail position replaces the frame; a call whose result is
    // consumed by the caller is still a nested frame and must be refused at
    // the configured limit.
    let mut config = RuntimeConfig::default();
    config.max_depth = 24;
    let result = execute(
        r#"local function nest(n)
             if n == 0 then return 0 end
             return 1 + nest(n - 1)
           end
           return nest(100)"#,
        &config,
    )
    .expect("parse")
    .clone();
    assert_eq!(result.status, RunStatus::BudgetExceeded);
    let message = result
        .error
        .as_ref()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        message.contains("stack overflow"),
        "unexpected error: {message}"
    );
}

#[test]
fn pcall_catches_a_stack_overflow_and_the_depth_recovers() {
    // The reference raises a catchable runtime error when the call stack is
    // exhausted, so a protected loader can observe it and take another path.
    // Unwinding restores the depth budget, so a later call still runs.
    let mut config = RuntimeConfig::default();
    config.max_depth = 24;
    let result = execute(
        r#"local function nest(n)
             if n == 0 then return 0 end
             return 1 + nest(n - 1)
           end
           local ok, err = pcall(nest, 100)
           local function probe(n)
             if n == 0 then return 0 end
             return 1 + probe(n - 1)
           end
           return ok, type(err), tostring(err):find("stack overflow") ~= nil,
                  probe(10)"#,
        &config,
    )
    .expect("parse")
    .clone();
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "unexpected result: {:?}",
        result.error
    );
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(values[1], "string");
    assert_eq!(values[2], true);
    assert_eq!(values[3], 10);
}

#[test]
fn xpcall_hands_the_overflow_to_the_message_handler() {
    // xpcall runs the message handler after the overflowing frames have
    // unwound and passes it the same settled error value pcall would return.
    // The limit is lowered because a test thread has far less stack than the
    // 64 MiB interpreter thread the default limit is sized for.
    let mut config = RuntimeConfig::default();
    config.max_depth = 24;
    let result = execute(
        r#"local function nest(n) return 1 + nest(n + 1) end
           local ok, message = xpcall(nest, function(err)
             return "handled " .. tostring(err)
           end, 1)
           return ok, message:sub(1, 8), message:find("stack overflow") ~= nil"#,
        &config,
    )
    .expect("parse")
    .clone();
    assert_eq!(
        result.status,
        RunStatus::Completed,
        "unexpected result: {:?}",
        result.error
    );
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(values[1], "handled ");
    assert_eq!(values[2], true);
}

#[test]
fn coroutine_running_reports_the_dialect_shape() {
    // Lua 5.4 reports the main thread plus an ismain flag and refuses to
    // call itself yieldable; Luau returns the thread alone and reports
    // the main thread as yieldable. Both answer "running" for its status.
    let lua = lua_returns(
        r##"local co, main = coroutine.running()
           return type(co), main, coroutine.status(co),
                  coroutine.isyieldable(), select("#", coroutine.running())"##,
    );
    assert_eq!(lua[0], "thread");
    assert_eq!(lua[1], true);
    assert_eq!(lua[2], "running");
    assert_eq!(lua[3], false);
    assert_eq!(lua[4], 2);

    let luau = luau_returns(
        r##"local co = coroutine.running()
           return type(co), coroutine.status(co), coroutine.isyieldable(),
                  select("#", coroutine.running())"##,
    );
    assert_eq!(luau[0], "thread");
    assert_eq!(luau[1], "running");
    assert_eq!(luau[2], true);
    assert_eq!(luau[3], 1);
}

#[test]
fn coroutine_status_separates_running_from_normal() {
    // While a nested resume runs its body, that body is running and every
    // thread below it in the chain (including the main thread) is normal.
    let r = returns(
        r#"local main = coroutine.running()
           local seen
           local after
           local resumer
           local inner
           inner = coroutine.create(function()
             seen = { coroutine.status(coroutine.running()),
                      coroutine.status(resumer), coroutine.status(main) }
           end)
           resumer = coroutine.create(function()
             coroutine.resume(inner)
             after = coroutine.status(resumer)
           end)
           coroutine.resume(resumer)
           return seen[1], seen[2], seen[3], after, coroutine.status(main)"#,
    );
    assert_eq!(r[0], "running");
    assert_eq!(r[1], "normal");
    assert_eq!(r[2], "normal");
    assert_eq!(r[3], "running");
    assert_eq!(r[4], "running");
}

#[test]
fn resuming_a_running_or_normal_coroutine_uses_the_dialect_message() {
    let body = r#"local ok, err
        local a
        local b = coroutine.create(function() ok, err = coroutine.resume(a) end)
        a = coroutine.create(function() coroutine.resume(b) end)
        coroutine.resume(a)
        return ok, err"#;
    let lua = lua_returns(body);
    assert_eq!(lua[0], false);
    assert_eq!(lua[1], "cannot resume non-suspended coroutine");
    let luau = luau_returns(body);
    assert_eq!(luau[0], false);
    assert_eq!(luau[1], "cannot resume normal coroutine");
    // Resuming the thread that is executing the resume reports the running
    // wording, which Luau distinguishes from a normal resumer.
    // The body must return the message itself: a body that returns the
    // whole failed resume would hand its `false` back as the second value
    // of the successful outer resume.
    let self_resume = r#"local co
        co = coroutine.create(function()
          local ok, err = coroutine.resume(co)
          return err
        end)
        local ok, msg = coroutine.resume(co)
        return msg"#;
    assert_eq!(lua_returns(self_resume)[0], "cannot resume non-suspended coroutine");
    assert_eq!(luau_returns(self_resume)[0], "cannot resume running coroutine");
}

#[test]
fn coroutine_close_refuses_running_and_normal_threads() {
    let lua = lua_returns(
        r#"local main = coroutine.running()
           local ok1, e1 = pcall(coroutine.close, main)
           local ok2, e2 = pcall(coroutine.close, 5)
           return ok1, string.find(e1, "cannot close a running coroutine", 1, true) ~= nil,
                  ok2, string.find(e2, "thread expected", 1, true) ~= nil"#,
    );
    assert_eq!(lua[0], false);
    assert_eq!(lua[1], true);
    assert_eq!(lua[2], false);
    assert_eq!(lua[3], true);

    let luau = luau_returns(
        r#"local main = coroutine.running()
           local ok, err = pcall(coroutine.close, main)
           return ok, string.find(err, "cannot close running coroutine", 1, true) ~= nil"#,
    );
    assert_eq!(luau[0], false);
    assert_eq!(luau[1], true);

    // A library function passed as a value is not retargeted to a short call
    // name, so the diagnostic keeps the qualified global spelling, exactly as
    // the reference does when pcall invokes the function directly.
    let indirect = lua_returns(
        r#"local ok, err = pcall(coroutine.status)
           return ok, err"#
    );
    assert_eq!(indirect[0], false);
    assert_eq!(
        indirect[1],
        "bad argument #1 to 'coroutine.status' (thread expected, got no value)"
    );
    let indirect_luau = luau_returns(
        r#"local ok, err = pcall(coroutine.status)
           return ok, err"#
    );
    assert_eq!(indirect_luau[0], false);
    assert_eq!(indirect_luau[1], "missing argument #1 to 'status' (thread expected)");

    // A resumer is normal while its callee runs and cannot be closed either.
    let normal = lua_returns(
        r#"local main = coroutine.running()
           local err
           local inner = coroutine.create(function()
             local _, e = pcall(coroutine.close, main)
             err = e
           end)
           coroutine.resume(inner)
           return string.find(err, "cannot close a normal coroutine", 1, true) ~= nil"#,
    );
    assert_eq!(normal[0], true);
}

#[test]
fn coroutine_close_reports_a_failed_body_once() {
    let r = returns(
        r#"local co = coroutine.create(function() error("bad") end)
           local ok1, e1 = coroutine.resume(co)
           local ok2, e2 = coroutine.close(co)
           local ok3 = coroutine.close(co)
           return ok1, string.find(e1, "bad", 1, true) ~= nil,
                  ok2, string.find(e2, "bad", 1, true) ~= nil, ok3,
                  coroutine.status(co)"#
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], true);
    assert_eq!(r[4], true);
    assert_eq!(r[5], "dead");
}
#[test]
fn pcall_and_xpcall_validate_their_arguments() {
    let r = returns(
        r#"local ok1, e1 = pcall(xpcall, function() return 1 end)
           local ok2, e2 = pcall(xpcall, function() return 1 end, nil)
           local ok3, e3 = pcall(xpcall, function() return 1 end, 7)
           local ok4, e4 = pcall(pcall)
           local ok5, e5 = pcall(coroutine.create, 1)
           local ok6, e6 = pcall(coroutine.wrap, "x")
           local ok7, e7 = xpcall(function() return 4, 5 end, print)
           return ok1, e1, ok2, e2, ok3, e3, ok4, e4, ok5, e5, ok6, e6, ok7, e7"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "bad argument #2 to 'xpcall' (function expected, got no value)"
    );
    assert_eq!(r[2], false);
    assert_eq!(
        r[3],
        "bad argument #2 to 'xpcall' (function expected, got nil)"
    );
    assert_eq!(r[4], false);
    assert_eq!(
        r[5],
        "bad argument #2 to 'xpcall' (function expected, got number)"
    );
    assert_eq!(r[6], false);
    assert_eq!(r[7], "bad argument #1 to 'pcall' (value expected)");
    assert_eq!(r[8], false);
    assert_eq!(
        r[9],
        "bad argument #1 to 'coroutine.create' (function expected, got number)"
    );
    assert_eq!(r[10], false);
    assert_eq!(
        r[11],
        "bad argument #1 to 'coroutine.wrap' (function expected, got string)"
    );
    assert_eq!(r[12], true);
    assert_eq!(r[13], 4);
}

#[test]
fn strings_share_a_mutable_metatable() {
    let r = returns(
        r#"local mt = getmetatable("abc")
           local same = mt == getmetatable("def")
           local lib = mt.__index == string
           local missing = ("abc").missing
           local number_mt = getmetatable(1) == nil
           string.custom = function(self) return self .. "!" end
           local custom = ("hi"):custom()
           mt.__metatable = "locked"
           local protected = getmetatable("xyz")
           return same, lib, missing, number_mt, custom, protected"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], serde_json::Value::Null);
    assert_eq!(r[3], true);
    assert_eq!(r[4], "hi!");
    assert_eq!(r[5], "locked");
}

#[test]
fn debug_metatable_access_is_raw_and_per_type() {
    // `debug.getmetatable`/`setmetatable` ignore the `__metatable` guard, and
    // a metatable installed for a primitive type is shared by every value of
    // that type, so indexing a number consults it.
    let r = returns(
        r#"local locked = { __metatable = "locked" }
           local t = setmetatable({}, locked)
           local raw = debug.getmetatable(t)
           local ok, err = pcall(setmetatable, t, {})
           local plain = {}
           debug.setmetatable(t, plain)
           local after = getmetatable(t) == plain
           debug.setmetatable(t, nil)
           local removed = getmetatable(t) == nil

           local nmt = { __index = function(_, k) return "num:" .. k end }
           local ret = debug.setmetatable(1, nmt)
           local same = debug.getmetatable(1) == debug.getmetatable(2.5)
           local n = 5
           local indexed = n.foo
           local bad = select(2, pcall(debug.setmetatable, t, 3))
           debug.setmetatable(1, nil)
           return raw == locked, ok, err, after, removed, ret, same, indexed, bad,
                  debug.getmetatable(1)"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], "cannot change a protected metatable");
    assert_eq!(r[3], true);
    assert_eq!(r[4], true);
    assert_eq!(r[5], 1);
    assert_eq!(r[6], true);
    assert_eq!(r[7], "num:foo");
    assert_eq!(
        r[8],
        "bad argument #2 to 'debug.setmetatable' (nil or table expected, got number)"
    );
    assert_eq!(r[9], serde_json::Value::Null);
}

#[test]
fn lua_argument_errors_name_the_call_site() {
    // `luaL_argerror` names a library function from the instruction that
    // called it: a field or local name at a direct call site, and the loaded
    // module name (`string.find`) when a C function is called indirectly.
    // A method call does not count its receiver, so its numbers are one
    // lower and a bad receiver is reported as a bad self.
    let r = lua_returns(
        r#"local function caught(f)
             local _, err = pcall(f)
             return err
           end
           local alias = string.find
           local direct = caught(function() return string.find("x", "x", true) end)
           local indirect = select(2, pcall(string.find, "x", "x", true))
           local through_alias = select(2, pcall(alias, "x", "x", true))
           local alias_site = caught(function() return alias("x", "x", true) end)
           local method = caught(function() return ("x"):find("%d", true) end)
           local missing = caught(function() return ("x"):rep() end)
           local short = caught(function() return ("x"):sub({}) end)
           local self_bad = caught(function()
             return setmetatable({}, { __index = string }):sub(1)
           end)
           local format = caught(function() return string.format("%d", "x") end)
           local concat = caught(function() return table.concat({}, {}) end)
           local substitute = caught(function() return string.gsub("abc", "z", true) end)
           local method_gsub = caught(function() return ("abc"):gsub("z", true) end)
           local bad_limit = caught(function() return string.gsub("abc", "z", true, "x") end)
           local debug_name = select(2, pcall(debug.setmetatable, {}, 3))
           return direct, indirect, through_alias, alias_site, method, missing,
                  short, self_bad, format, concat, substitute, method_gsub,
                  bad_limit, debug_name"#,
    );
    assert_eq!(r[0], "bad argument #3 to 'find' (number expected, got boolean)");
    assert_eq!(
        r[1],
        "bad argument #3 to 'string.find' (number expected, got boolean)"
    );
    assert_eq!(
        r[2],
        "bad argument #3 to 'string.find' (number expected, got boolean)"
    );
    assert_eq!(
        r[3],
        "bad argument #3 to 'alias' (number expected, got boolean)"
    );
    assert_eq!(r[4], "bad argument #2 to 'find' (number expected, got boolean)");
    assert_eq!(
        r[5],
        "bad argument #1 to 'rep' (number expected, got no value)"
    );
    assert_eq!(r[6], "bad argument #1 to 'sub' (number expected, got table)");
    assert_eq!(
        r[7],
        "calling 'sub' on bad self (string expected, got table)"
    );
    assert_eq!(
        r[8],
        "bad argument #2 to 'format' (number expected, got string)"
    );
    assert_eq!(
        r[9],
        "bad argument #2 to 'concat' (string expected, got table)"
    );
    assert_eq!(
        r[10],
        "bad argument #3 to 'gsub' (string/function/table expected, got boolean)"
    );
    assert_eq!(
        r[11],
        "bad argument #2 to 'gsub' (string/function/table expected, got boolean)"
    );
    assert_eq!(
        r[12],
        "bad argument #4 to 'gsub' (number expected, got string)"
    );
    assert_eq!(
        r[13],
        "bad argument #2 to 'debug.setmetatable' (nil or table expected, got number)"
    );
}

#[test]
fn lua_user_errors_that_quote_an_argument_diagnostic_keep_their_text() {
    // `error` and `assert` may raise any string. A user message that looks
    // like a library argument diagnostic is not one, so no call site may
    // rewrite it, not even the `error` frame that delivered it.
    let r = lua_returns(
        r#"local function strip(e)
             return (tostring(e):gsub("^.*:%d+: ", "", 1))
           end
           local quoted = "bad argument #1 to 'x' (y)"
           local function caught(f)
             local _, err = pcall(f)
             return strip(err)
           end
           return caught(function() error(quoted) end),
                  caught(function() assert(false, quoted) end),
                  strip(select(2, pcall(error, quoted))),
                  strip(select(2, pcall(assert, false, quoted)))"#,
    );
    for value in &r {
        assert_eq!(value.as_str(), Some("bad argument #1 to 'x' (y)"));
    }
}

#[test]
fn luau_has_no_raw_metatable_access() {
    // Luau's debug library is only `info` and `traceback`, even under Roblox.
    let r = luau_returns(r#"return type(debug.getmetatable), type(debug.setmetatable)"#);
    assert_eq!(r[0], "nil");
    assert_eq!(r[1], "nil");
}

#[test]
fn comparison_metamethods_prefer_le_and_support_the_lt_fallback() {
    let r = returns(
        r#"local calls = {}
           local both = { __lt = function(a, b) calls[#calls + 1] = "lt" return a.v < b.v end,
                          __le = function(a, b) calls[#calls + 1] = "le" return a.v <= b.v end }
           local a = setmetatable({ v = 1 }, both)
           local b = setmetatable({ v = 2 }, both)
           local le = a <= b
           local ge = b >= a
           local gt = b > a
           local lt = a < b
           local only_lt = { __lt = function(x, y) calls[#calls + 1] = "fallback" return x.v < y.v end }
           local c = setmetatable({ v = 1 }, only_lt)
           local d = setmetatable({ v = 2 }, only_lt)
           local fallback = pcall(function() return c <= d end)
           return le, ge, gt, lt, fallback, table.concat(calls, ",")"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], true);
    assert_eq!(r[3], true);
    // Lua 5.4 refuses `<=` when only __lt exists; no fallback call happens.
    assert_eq!(r[4], false);
    assert_eq!(r[5], "le,le,lt,lt");
}

#[test]
fn luau_uses_the_lt_fallback_for_le() {
    // `+=` marks the chunk as Luau, which keeps Lua 5.1's `not (b < a)`
    // fallback for `<=` when __le is absent.
    let r = returns(
        r#"local counter = 0
           counter += 1
           local only_lt = { __lt = function(a, b) return a.v < b.v end }
           local c = setmetatable({ v = 1 }, only_lt)
           local d = setmetatable({ v = 2 }, only_lt)
           return counter, c <= d, d <= c"#,
    );
    assert_eq!(r[0], 1.0);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
}

#[test]
fn metatables() {
    let r = returns(
        r#"local mt = {__index = function(_, k) return k .. "!" end,
                       __add = function(a, b) return a.v + b.v end}
           local a = setmetatable({v = 2}, mt)
           local b = setmetatable({v = 3}, mt)
           return a.hello, a + b"#,
    );
    assert_eq!(r[0], "hello!");
    assert_eq!(r[1], 5);
}

#[test]
fn string_patterns() {
    // A non-final call in a return list is truncated to one value; gsub is final and expands.
    let r = returns(r#"return string.match("abc123", "(%a+)(%d+)"), string.gsub("a-b-c", "%-", "+")"#);
    assert_eq!(r[0], "abc");
    assert_eq!(r[1], "a+b+c");
    assert_eq!(r[2], 2);
}

#[test]
fn goto_loop() {
    let r = returns(
        r#"local i = 0
           ::again::
           i = i + 1
           if i < 4 then goto again end
           return i"#,
    );
    assert_eq!(r[0], 4);
}

#[test]
fn luau_continue() {
    let r = returns(
        r#"local sum = 0
           for i = 1, 6 do
             if i % 2 == 0 then continue end
             sum = sum + i
           end
           return sum"#,
    );
    assert_eq!(r[0], 9.0);
}

#[test]
fn roblox_instances() {
    let r = returns(
        r#"local p = Instance.new("Part")
           p.Name = "TestPart"
           p.Parent = workspace
           local found = workspace:FindFirstChild("TestPart")
           return p:GetFullName(), found == p, typeof(p), p.Position.X, p.Anchored"#,
    );
    assert_eq!(r[0], "Workspace.TestPart");
    assert_eq!(r[1], true);
    assert_eq!(r[2], "Part");
    assert_eq!(r[3], 0.0);
    assert_eq!(r[4], false);
}

#[test]
fn roblox_signals() {
    let r = returns(
        r#"local ev = Instance.new("BindableEvent")
           local got = 0
           local conn = ev.Event:Connect(function(v) got = v end)
           ev:Fire(42)
           conn:Disconnect()
           ev:Fire(7)
           return got"#,
    );
    assert_eq!(r[0], 42.0);
}

#[test]
fn roblox_tasks() {
    let r = returns(
        r#"local x = 0
           task.spawn(function() x = 5 end)
           task.wait()
           local y = 0
           task.delay(0.1, function() y = 9 end)
           task.wait(0.2)
           return x, y, math.floor(time() * 1000)"#,
    );
    assert_eq!(r[0], 5.0);
    assert_eq!(r[1], 9.0);
}

#[test]
fn roblox_json() {
    let r = returns(
        r#"local http = game:GetService("HttpService")
           local text = http:JSONEncode({a = 1, b = {true, false}})
           local back = http:JSONDecode(text)
           return back.a, back.b[1], back.b[2], typeof(back)"#,
    );
    assert_eq!(r[0], 1.0);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], "table");
}

#[test]
fn roblox_game_identity_is_configurable() {
    let config = RuntimeConfig {
        place_id: 424_242,
        game_id: 987_654_321,
        ..RuntimeConfig::default()
    };
    let result = execute("return game.PlaceId, game.GameId", &config).expect("parse");
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(values[0], 424242.0);
    assert_eq!(values[1], 987654321.0);
}

#[test]
fn roblox_utf8_graphemes_and_normalization() {
    // Roblox extends the Luau surface with UAX #29 grapheme clusters and
    // canonical normalization. The cluster boundaries are byte positions and
    // stay inclusive on both ends.
    let r = luau_returns(
        r##"local function clusters(s, i, j)
             local out = {}
             for first, last in utf8.graphemes(s, i, j) do
               out[#out + 1] = first .. "," .. last
             end
             return table.concat(out, " ")
           end
           local combining = "ae\u{0301}b"
           local crlf = "a\r\nb"
           local family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}"
           local flag = "\u{1F1E9}\u{1F1EA}"
           local composed = "\u{00E9}"
           local decomposed = "e\u{0301}"
           local ok_i, err_i = pcall(utf8.graphemes, "abc", 5)
           local ok_j, err_j = pcall(utf8.graphemes, "abc", 1, 4)
           local ok_u, err_u = pcall(function()
             for _ in utf8.graphemes("\xFF") do end
           end)
           return clusters(combining), clusters(crlf), clusters(family), clusters(flag),
                  clusters("abc", 2, 3), clusters("", 1, -1),
                  utf8.nfcnormalize(decomposed) == composed,
                  utf8.nfdnormalize(composed) == decomposed,
                  #utf8.nfdnormalize(composed), #utf8.nfcnormalize(decomposed),
                  utf8.char(utf8.codepoint(composed)),
                  ok_i, err_i, ok_j, err_j, ok_u, err_u"##,
    );
    assert_eq!(r[0], "1,1 2,4 5,5");
    assert_eq!(r[1], "1,1 2,3 4,4");
    assert_eq!(r[2], "1,25");
    assert_eq!(r[3], "1,8");
    assert_eq!(r[4], "2,2 3,3");
    assert_eq!(r[5], "");
    assert_eq!(r[6], true);
    assert_eq!(r[7], true);
    assert_eq!(r[8], 3);
    assert_eq!(r[9], 2);
    assert_eq!(r[10], "\u{00E9}");
    assert_eq!(r[11], false);
    assert_eq!(
        r[12],
        "invalid argument #2 to 'graphemes' (initial position out of bounds)"
    );
    assert_eq!(r[13], false);
    assert_eq!(
        r[14],
        "invalid argument #3 to 'graphemes' (final position out of bounds)"
    );
    assert_eq!(r[15], false);
    assert_eq!(r[16], "invalid UTF-8 code");

    // Standalone Luau has no grapheme or normalization extensions at all; the
    // Roblox layer is what adds them.
    let plain = RuntimeConfig { roblox: false, ..RuntimeConfig::default() };
    let result = execute_as(
        "return type(utf8.graphemes), type(utf8.nfcnormalize), type(utf8.nfdnormalize)",
        Language::Luau,
        &plain,
    )
    .expect("parse");
    assert!(result.error.is_none(), "unexpected error: {:?}", result.error);
    let values = result.returned_json();
    for value in &values {
        assert_eq!(value, "nil");
    }
}

#[test]
fn vector_math() {
    let r = returns(
        r#"local a = Vector3.new(1, 0, 0)
           local b = Vector3.new(0, 1, 0)
           local c = a + b
           return c.X, c.Y, (a * 3).X, a:Dot(b), (a:Cross(b)).Z"#,
    );
    assert_eq!(r[0], 1.0);
    assert_eq!(r[1], 1.0);
    assert_eq!(r[2], 3.0);
    assert_eq!(r[3], 0.0);
    assert_eq!(r[4], 1.0);
}

#[test]
fn roblox_sequences_and_rect() {
    let r = returns(
        r#"local ns = NumberSequence.new(0, 2)
           local ns2 = NumberSequence.new({
             NumberSequenceKeypoint.new(0, 0),
             NumberSequenceKeypoint.new(1, 2),
           })
           local cs = ColorSequence.new({
             ColorSequenceKeypoint.new(0, Color3.fromRGB(255, 0, 0)),
             ColorSequenceKeypoint.new(1, Color3.fromRGB(0, 0, 255)),
           })
           local cs2 = ColorSequence.new(Color3.fromRGB(255, 0, 0), Color3.fromRGB(0, 0, 255))
           local rect = Rect.new(0, 0, 10, 20)
           return ns.Keypoints[2].Value, #ns.Keypoints, ns == ns2,
                  cs.Keypoints[2].Value.B, cs == cs2,
                  rect.Width, rect.Height,
                  rect:Contains(Vector2.new(5, 10)), rect:Contains(Vector2.new(11, 10)),
                  typeof(ns), typeof(rect), tostring(rect)"#,
    );
    assert_eq!(r[0], 2.0);
    assert_eq!(r[1], 2);
    assert_eq!(r[2], true);
    assert_eq!(r[3], 1.0);
    assert_eq!(r[4], true);
    assert_eq!(r[5], 10.0);
    assert_eq!(r[6], 20.0);
    assert_eq!(r[7], true);
    assert_eq!(r[8], false);
    assert_eq!(r[9], "NumberSequence");
    assert_eq!(r[10], "Rect");
    assert_eq!(r[11], "0, 0, 10, 20");
}

#[test]
fn roblox_path2d_control_point() {
    let r = returns(
        r#"local empty = Path2DControlPoint.new()
           local only = Path2DControlPoint.new(UDim2.new(0, 10, 0, 20))
           local full = Path2DControlPoint.new(
               UDim2.new(0, 10, 0, 20),
               UDim2.new(0, 1, 0, 2),
               UDim2.new(0, 3, 0, 4)
           )
           local twin = Path2DControlPoint.new(
               UDim2.new(0, 10, 0, 20),
               UDim2.new(0, 1, 0, 2),
               UDim2.new(0, 3, 0, 4)
           )
           return empty.Position.X.Offset, only.Position.Y.Offset,
                  only.LeftTangent.X.Scale, only.RightTangent.Y.Scale,
                  full.Position.Y.Offset, full.LeftTangent.Y.Offset,
                  full.RightTangent.X.Offset, typeof(full), full == twin,
                  full == only"#,
    );
    assert_eq!(r[0], 0.0);
    assert_eq!(r[1], 20.0);
    assert_eq!(r[2], 0.0);
    assert_eq!(r[3], 0.0);
    assert_eq!(r[4], 20.0);
    assert_eq!(r[5], 2.0);
    assert_eq!(r[6], 3.0);
    assert_eq!(r[7], "Path2DControlPoint");
    assert_eq!(r[8], true);
    assert_eq!(r[9], false);
}

#[test]
fn roblox_tween_info_font_and_physical_properties() {
    let r = returns(
        r#"local font = Font.new("SourceSans", Enum.FontWeight.Bold, Enum.FontStyle.Italic)
           local props = PhysicalProperties.new(0.7, 0.3, 0.5, 1, 0.5)
           local label = Instance.new("TextLabel")
           local image = Instance.new("ImageLabel")
           label.FontFace = font
           image.SliceCenter = Rect.new(0, 0, 32, 32)
           return font.Family, font.Weight.Name, font.Bold, font.Style.Name,
                  props.Density, props.FrictionWeight,
                  typeof(label.FontFace), label.FontFace.Weight.Name,
                  image.SliceCenter.Width, image.SliceCenter:Contains(Vector2.new(5, 5)),
                  font == Font.new("SourceSans", Enum.FontWeight.Bold, Enum.FontStyle.Italic)"#,
    );
    assert_eq!(r[0], "SourceSans");
    assert_eq!(r[1], "Bold");
    assert_eq!(r[2], true);
    assert_eq!(r[3], "Italic");
    assert_eq!(r[4], 0.7);
    assert_eq!(r[5], 1.0);
    assert_eq!(r[6], "Font");
    assert_eq!(r[7], "Bold");
    assert_eq!(r[8], 32.0);
    assert_eq!(r[9], true);
    assert_eq!(r[10], true);
}

#[test]
fn roblox_tween_info_fields_and_playback() {
    let r = returns(
        r#"local part = Instance.new("Part")
           local info = TweenInfo.new(2, Enum.EasingStyle.Quad, Enum.EasingDirection.Out, 3, true, 0.5)
           local tween = game:GetService("TweenService"):Create(part, info, {
             Transparency = 1,
             Anchored = true,
           })
           local before = tween.PlaybackState.Name
           local fired = "none"
           tween.Completed:Connect(function(state) fired = state.Name end)
           tween:Play()
           return info.Time, info.EasingStyle.Name, info.EasingDirection.Name,
                  info.RepeatCount, info.Reverses, info.DelayTime,
                  typeof(tween.TweenInfo), tween.TweenInfo.Time,
                  part.Transparency, part.Anchored,
                  before, tween.PlaybackState.Name, fired"#,
    );
    assert_eq!(r[0], 2.0);
    assert_eq!(r[1], "Quad");
    assert_eq!(r[2], "Out");
    assert_eq!(r[3], 3);
    assert_eq!(r[4], true);
    assert_eq!(r[5], 0.5);
    assert_eq!(r[6], "TweenInfo");
    assert_eq!(r[7], 2.0);
    assert_eq!(r[8], 1.0);
    assert_eq!(r[9], true);
    assert_eq!(r[10], "Begin");
    assert_eq!(r[11], "Completed");
    assert_eq!(r[12], "Completed");
}

#[test]
fn roblox_tween_create_requires_a_tween_info() {
    let r = returns(
        r#"local part = Instance.new("Part")
           local ok, err = pcall(function()
             game:GetService("TweenService"):Create(part, {}, { Transparency = 1 })
           end)
           return ok, type(err), pcall(function()
             game:GetService("TweenService"):Create(part, TweenInfo.new(), "nope")
           end)"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "string");
    assert_eq!(r[2], false);
}

#[test]
fn roblox_sequence_properties_and_custom_physical_properties() {
    let r = returns(
        r#"local beam = Instance.new("Beam")
           local emitter = Instance.new("ParticleEmitter")
           emitter.Speed = NumberRange.new(4, 8)
           emitter.Size = NumberSequence.new(2)
           local part = Instance.new("Part")
           part.CustomPhysicalProperties = PhysicalProperties.new(1, 2, 3, 1, 1)
           local bad, err = pcall(function() part.CustomPhysicalProperties = true end)
           return typeof(beam.Color), typeof(beam.Transparency), #beam.Color.Keypoints,
                  beam.Transparency.Keypoints[2].Value,
                  typeof(emitter.Color), emitter.Speed.Min, emitter.Speed.Max,
                  emitter.Size.Keypoints[1].Value,
                  part.CustomPhysicalProperties.Density, bad, type(err)"#,
    );
    assert_eq!(r[0], "ColorSequence");
    assert_eq!(r[1], "NumberSequence");
    assert_eq!(r[2], 2);
    assert_eq!(r[3], 0.0);
    assert_eq!(r[4], "ColorSequence");
    assert_eq!(r[5], 4.0);
    assert_eq!(r[6], 8.0);
    assert_eq!(r[7], 2.0);
    assert_eq!(r[8], 1.0);
    assert_eq!(r[9], false);
    assert_eq!(r[10], "string");
}

#[test]
fn roblox_integer_vectors() {
    let r = returns(
        r#"local a = Vector3int16.new(1, 2, 3)
           local b = Vector3int16.new(10, 20, 30)
           local sum = a + b
           local scaled = a * 2
           local v2 = Vector2int16.new(4, 5)
           return sum.X, sum.Z, scaled.Y, (-a).X, tostring(a), typeof(a),
                  v2.X, (v2 + Vector2int16.new(1, 1)).Y, tostring(v2),
                  a == Vector3int16.new(1, 2, 3), a + Vector3int16.new(1, 1, 1) == b"#,
    );
    assert_eq!(r[0], 11);
    assert_eq!(r[1], 33);
    assert_eq!(r[2], 4);
    assert_eq!(r[3], -1);
    assert_eq!(r[4], "1, 2, 3");
    assert_eq!(r[5], "Vector3int16");
    assert_eq!(r[6], 4);
    assert_eq!(r[7], 6);
    assert_eq!(r[8], "4, 5");
    assert_eq!(r[9], true);
    assert_eq!(r[10], false);
}

#[test]
fn roblox_regions() {
    let r = returns(
        r#"local region = Region3.new(Vector3.new(-2, -4, -6), Vector3.new(2, 4, 6))
           local int = Region3int16.new(Vector3int16.new(1, 2, 3), Vector3int16.new(4, 5, 6))
           local ok, err = pcall(function()
             Region3.new(Vector3.new(1, 0, 0), Vector3.new(0, 0, 0))
           end)
           return region.CFrame.Position.X, region.Size.X, region.Size.Y, region.Size.Z,
                  int.Min.X, int.Max.Z, typeof(region), typeof(int), ok, type(err),
                  region == Region3.new(Vector3.new(-2, -4, -6), Vector3.new(2, 4, 6))"#,
    );
    assert_eq!(r[0], 0.0);
    assert_eq!(r[1], 4.0);
    assert_eq!(r[2], 8.0);
    assert_eq!(r[3], 12.0);
    assert_eq!(r[4], 1);
    assert_eq!(r[5], 6);
    assert_eq!(r[6], "Region3");
    assert_eq!(r[7], "Region3int16");
    assert_eq!(r[8], false);
    assert_eq!(r[9], "string");
    assert_eq!(r[10], true);
}

#[test]
fn roblox_datetime() {
    let r = returns(
        r#"local dt = DateTime.fromUniversalTime(2026, 12, 2, 10, 30, 15, 250)
           local parsed = DateTime.fromIsoDate("2020-02-29T23:59:58.5Z")
           local badDay, badDayErr = pcall(function()
             DateTime.fromIsoDate("2020-02-30T00:00:00Z")
           end)
           local badYear, badYearErr = pcall(function()
             DateTime.fromUniversalTime(1000, 1, 1)
           end)
           local table = dt:ToUniversalTime()
           return dt.Year, dt.Month, dt.Day, dt.Hour, dt.Minute, dt.Second,
                  dt.Millisecond, dt.UnixTimestamp, dt.UnixTimestampMillis,
                  dt:ToIsoDate(), parsed:ToIsoDate(),
                  dt:FormatUniversalTime("%Y-%m-%d %H:%M:%S %A"),
                  typeof(dt), tostring(dt) == dt:ToIsoDate(),
                  table.Year, table.Millisecond, typeof(table),
                  badDay, type(badDayErr), badYear, type(badYearErr),
                  DateTime.now().Year"#,
    );
    assert_eq!(r[0], 2026);
    assert_eq!(r[1], 12);
    assert_eq!(r[2], 2);
    assert_eq!(r[3], 10);
    assert_eq!(r[4], 30);
    assert_eq!(r[5], 15);
    assert_eq!(r[6], 250);
    assert_eq!(r[7], 1796207415);
    assert_eq!(r[8], 1796207415250i64);
    assert_eq!(r[9], "2026-12-02T10:30:15.250Z");
    assert_eq!(r[10], "2020-02-29T23:59:58.500Z");
    assert_eq!(r[11], "2026-12-02 10:30:15 Wednesday");
    assert_eq!(r[12], "DateTime");
    assert_eq!(r[13], true);
    assert_eq!(r[14], 2026);
    assert_eq!(r[15], 250);
    assert_eq!(r[16], "table");
    assert_eq!(r[17], false);
    assert_eq!(r[18], "string");
    assert_eq!(r[19], false);
    assert_eq!(r[20], "string");
    assert_eq!(r[21], 2026);
}

#[test]
fn roblox_faces_and_axes() {
    let r = returns(
        r#"local faces = Faces.new(Enum.NormalId.Top, Enum.NormalId.Bottom)
           local axes = Axes.new(Enum.Axis.X, Enum.Axis.Z)
           local fromNormal = Axes.new(Enum.NormalId.Top)
           local badFace, faceErr = pcall(function() Faces.new(Enum.Axis.X) end)
           local badAxis, axisErr = pcall(function() Axes.new(Enum.Material.Plastic) end)
           return faces.Top, faces.Bottom, faces.Front, typeof(faces), tostring(faces),
                  faces == Faces.new(Enum.NormalId.Top, Enum.NormalId.Bottom),
                  axes.X, axes.Y, axes.Z, axes.Top, axes.Left, axes.Front,
                  typeof(axes), tostring(axes), fromNormal.Y,
                  badFace, type(faceErr), badAxis, type(axisErr)"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], false);
    assert_eq!(r[3], "Faces");
    assert_eq!(r[4], "Faces(Top, Bottom)");
    assert_eq!(r[5], true);
    assert_eq!(r[6], true);
    assert_eq!(r[7], false);
    assert_eq!(r[8], true);
    assert_eq!(r[9], false);
    assert_eq!(r[10], true);
    assert_eq!(r[11], true);
    assert_eq!(r[12], "Axes");
    assert_eq!(r[13], "Axes(X, Z)");
    assert_eq!(r[14], true);
    assert_eq!(r[15], false);
    assert_eq!(r[16], "string");
    assert_eq!(r[17], false);
    assert_eq!(r[18], "string");
}

#[test]
fn roblox_ray_queries() {
    let r = returns(
        r#"local ray = Ray.new(Vector3.new(0, 0, 0), Vector3.new(0, 0, 10))
           local closest = ray:ClosestPoint(Vector3.new(3, 4, 5))
           local behind = ray:ClosestPoint(Vector3.new(3, 4, -5))
           return ray.Origin.X, ray.Direction.Z, ray.Unit.Z,
                  closest.X, closest.Y, closest.Z,
                  ray:Distance(Vector3.new(3, 4, 5)),
                  behind.Z, ray:Distance(Vector3.new(3, 4, -5)),
                  typeof(ray),
                  ray == Ray.new(Vector3.new(), Vector3.new(0, 0, 10)),
                  ray == Ray.new(Vector3.new(), Vector3.new(0, 0, 20))"#,
    );
    assert_eq!(r[0], 0.0);
    assert_eq!(r[1], 10.0);
    assert_eq!(r[2], 1.0);
    assert_eq!(r[3], 0.0);
    assert_eq!(r[4], 0.0);
    assert_eq!(r[5], 5.0);
    assert!((r[6].as_f64().unwrap() - 5.0).abs() < 1e-9);
    assert_eq!(r[7], 0.0);
    assert!((r[8].as_f64().unwrap() - 50.0_f64.sqrt()).abs() < 1e-9);
    assert_eq!(r[9], "Ray");
    assert_eq!(r[10], true);
    assert_eq!(r[11], false);
}

#[test]
fn load_executes_text_chunks() {
    let r = returns(r#"local f = load("return 1 + 2") return f()"#);
    assert_eq!(r[0], 3);
}

#[test]
fn load_passes_varargs_and_shares_globals() {
    let r = returns(
        r#"local f = load("x = (x or 0) + 1 return ...")
           local a, b = f(10, 20)
           f(0)
           return a, b, x"#,
    );
    assert_eq!(r[0], 10);
    assert_eq!(r[1], 20);
    assert_eq!(r[2], 2);
}

#[test]
fn load_reports_syntax_errors_without_raising() {
    let r = returns(r#"local f, err = load("return )") return f == nil, type(err)"#);
    assert_eq!(r[0], true);
    assert_eq!(r[1], "string");
}

#[test]
fn load_allows_chunks_that_define_functions() {
    let r = returns(
        r#"local f = load("return function() return 1 end")
           return f()()"#,
    );
    assert_eq!(r[0], 1);
}

#[test]
fn load_closures_keep_their_chunk_and_upvalues_alive() {
    let r = returns(
        r#"local mk = load("local n = 0 return function() n = n + 1 return n end")
           local counter = mk()
           counter()
           return counter()"#,
    );
    assert_eq!(r[0], 2);
}

#[test]
fn load_callback_crosses_back_into_the_root_chunk() {
    let r = returns(
        r#"local f = load("local cb = ... return cb(41) + 1")
           return f(function(x) return x * 2 end)"#,
    );
    assert_eq!(r[0], 83);
}

#[test]
fn loaded_closure_calls_a_root_closure() {
    let r = returns(
        r#"local scale = 3
           local make = load("local cb = ... return function(n) return cb(n) + 1 end")
           local f = make(function(n) return n * scale end)
           return f(9)"#,
    );
    assert_eq!(r[0], 28);
}

#[test]
fn load_can_define_global_functions() {
    let r = returns(
        r#"load("function loaded(x) return x * 3 end")()
           return loaded(7)"#,
    );
    assert_eq!(r[0], 21);
}

#[test]
fn load_supports_recursive_local_functions() {
    let r = returns(
        r#"local f = load("local function fact(n) if n <= 1 then return 1 end return n * fact(n - 1) end return fact(5)")
           return f()"#,
    );
    assert_eq!(r[0], 120);
}

#[test]
fn a_returned_loaded_function_owns_its_module_and_ops() {
    // The interpreter is gone before the returned value is inspected. The
    // chunk must own both its lowered module and the operations compiled
    // against it; a leak or a dangling borrow would show up here.
    let result = run(
        r#"local mk = load("local n = 0 return function() n = n + 1 return n end")
           local f = mk()
           f()
           return f"#,
    );
    assert!(result.error.is_none(), "unexpected error: {:?}", result.error);
    match &result.returns[0] {
        Value::Function(f) => {
            let chunk = f.chunk.as_ref().expect("loaded chunk");
            assert_eq!(chunk.cached_op_count(), 2, "cached operations are missing");
            let text = format!("{chunk:?}");
            assert!(text.contains("functions:"), "module was not kept alive: {text}");
        }
        other => panic!("expected a function, got {other:?}"),
    }
}

#[test]
fn load_uses_a_custom_environment() {
    let r = returns(
        r#"local env = {}
           env.result = 41
           local f = load("result = result + 1 return result", "custom", "t", env)
           local v = f()
           return v, env.result"#,
    );
    assert_eq!(r[0], 42);
    assert_eq!(r[1], 42);
}

#[test]
fn a_table_environment_index_chain_and_newindex_are_followed() {
    // A global read is `_ENV.name`: a table-valued `__index` must be followed
    // as a chain, not called. A global write must honour `__newindex`. Lua 5.4
    // oracle: 15  5  15.
    let r = returns(
        r#"local base = { x = 10 }
           local env = setmetatable({}, {
             __index = base,
             __newindex = function(_, k, v) base[k] = v end,
           })
           local f = load("y = 5 result = x + y return result", "custom", "t", env)
           local result = f()
           return result, base.y, base.result"#,
    );
    assert_eq!(r[0], 15);
    assert_eq!(r[1], 5);
    assert_eq!(r[2], 15);
}

#[test]
fn a_custom_environment_does_not_see_root_globals() {
    let r = returns(
        r#"MARKER = 7
           local env = {}
           local f = load("return MARKER", "custom", "t", env)
           return f(), MARKER"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], 7);
}

#[test]
fn a_root_closure_called_from_a_custom_environment_sees_root_globals() {
    let r = returns(
        r#"GLOBAL = 3
           local env = { cb = function() return GLOBAL end }
           local f = load("return cb()", "custom", "t", env)
           return f()"#,
    );
    assert_eq!(r[0], 3);
}

#[test]
fn a_nested_load_uses_the_global_environment() {
    // Lua 5.4 `load` without a fourth argument sets the chunk's `_ENV` to the
    // global environment, not to the calling function's environment. The
    // oracle prints `nil 7`: the inner chunk cannot see `z` in the outer
    // chunk's environment.
    let r = returns(
        r#"local env = { load = load }
           local f = load("local g = load('return z') z = 7 return g()", "outer", "t", env)
           return f(), env.z"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], 7);
}

#[test]
fn load_concatenates_reader_pieces() {
    // A reader function is called until it returns nil; numbers are converted
    // to their string form, as lua_tolstring does (Lua 5.4 oracle: 3 4).
    let r = returns(
        r#"local parts = {"return ", "1 + ", "2"}
           local n = 0
           local f = load(function()
             n = n + 1
             return parts[n]
           end)
           return f(), n"#,
    );
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 4);
}

#[test]
fn load_stops_at_an_empty_reader_piece() {
    let r = returns(
        r#"local n = 0
           local f = load(function()
             n = n + 1
             if n == 1 then return "return 5" end
             if n == 2 then return "" end
             return "error('ran past the end')"
           end)
           return f(), n"#,
    );
    assert_eq!(r[0], 5);
    assert_eq!(r[1], 2);
}

#[test]
fn load_converts_a_numeric_reader_piece() {
    let r = returns(
        r#"local n = 0
           local f = load(function()
             n = n + 1
             if n == 1 then return "return " end
             if n == 2 then return 7 end
           end)
           return f(), n"#,
    );
    assert_eq!(r[0], 7);
    assert_eq!(r[1], 3);
}

#[test]
fn load_reports_a_reader_that_returns_a_non_string() {
    // Lua catches the reader failure inside the loader: pcall succeeds and the
    // loader returns nil plus the message (Lua 5.4 oracle).
    let r = returns(
        r#"local ok, f, err = pcall(load, function() return {} end)
           return ok, f, err"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], serde_json::Value::Null);
    assert_eq!(r[2], "reader function must return a string");
}

#[test]
fn load_returns_an_error_raised_inside_the_reader() {
    let r = returns(
        r#"local ok, f, err = pcall(load, function() error("reader boom") end)
           return ok, f, tostring(err):find("reader boom") ~= nil"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], serde_json::Value::Null);
    assert_eq!(r[2], true);
}

#[test]
fn load_reports_the_mode_mismatch_for_each_chunk_kind() {
    // Lua's checkmode names the actual kind, read from the first byte.
    let text = returns(r#"local f, err = load("return 1", nil, "b") return f, err"#);
    assert_eq!(text[0], serde_json::Value::Null);
    assert_eq!(text[1], "attempt to load a text chunk (mode is 'b')");
    let binary = returns(
        r#"local f, err = load(string.char(27) .. "Lua", nil, "t") return f, err"#,
    );
    assert_eq!(binary[0], serde_json::Value::Null);
    assert_eq!(binary[1], "attempt to load a binary chunk (mode is 't')");
}

#[test]
fn load_refuses_an_executable_binary_chunk() {
    let result = run(r#"local f, err = load(string.char(27) .. "Lua") return f, err"#);
    assert!(result.error.is_none(), "{:?}", result.error);
    let r = result.returned_json();
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(
        r[1],
        "binary chunks are not supported in the analysis runtime"
    );
    assert!(result.unsupported.iter().any(|name| name == "binary chunks"));
}

#[test]
fn string_dump_round_trips_through_load() {
    // The sandbox has no bytecode compiler, so a dump is a synthetic handle.
    // It must still look like a binary chunk and load back into a callable
    // closure with fresh upvalues.
    let r = returns(
        r#"local f = function(a) return a * 3 end
           local dump = string.dump(f)
           local g = load(dump)
           return type(dump), #dump >= 12, string.byte(dump, 1), g(14), g == f"#,
    );
    assert_eq!(r[0], "string");
    assert_eq!(r[1], serde_json::Value::Bool(true));
    assert_eq!(r[2], 27);
    assert_eq!(r[3], 42);
    assert_eq!(r[4], serde_json::Value::Bool(false));
}

#[test]
fn string_dump_is_stable_for_one_prototype() {
    let r = returns(
        r#"local f = function() return 1 end
           local g = function() return 2 end
           return string.dump(f) == string.dump(f),
                  string.dump(f) == string.dump(g),
                  string.dump(g) == string.dump(g)"#,
    );
    assert_eq!(r[0], serde_json::Value::Bool(true));
    assert_eq!(r[1], serde_json::Value::Bool(false));
    assert_eq!(r[2], serde_json::Value::Bool(true));
}

#[test]
fn string_dump_refuses_c_functions_and_non_functions() {
    let r = returns(
        r#"local ok, err = pcall(string.dump, print)
           local ok2, err2 = pcall(string.dump, 1)
           return ok, err:find("unable to dump given function") ~= nil,
                  ok2, err2:find("function expected, got number") ~= nil"#,
    );
    assert_eq!(r[0], serde_json::Value::Bool(false));
    assert_eq!(r[1], serde_json::Value::Bool(true));
    assert_eq!(r[2], serde_json::Value::Bool(false));
    assert_eq!(r[3], serde_json::Value::Bool(true));
}

#[test]
fn a_restored_dumped_function_has_fresh_upvalues() {
    // Bytecode does not carry upvalue values: the reference loads the
    // prototype and leaves every captured local nil.
    let r = returns(
        r#"local captured = 41
           local f = function() return captured end
           local g = load(string.dump(f))
           return g()"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
}

#[test]
fn load_restores_a_dumped_function_with_a_custom_environment() {
    // `load` applies its environment argument to a restored prototype, so a
    // global read resolves through the new table instead of the root one.
    let r = returns(
        r#"marker = 41
           local f = function() return marker end
           local g = load(string.dump(f), "chunk", "b", {marker = 42})
           return g(), marker"#,
    );
    assert_eq!(r[0], 42);
    assert_eq!(r[1], 41);
}

#[test]
fn load_restores_a_dumped_function_from_a_loaded_chunk() {
    // The prototype belongs to a chunk that `load` compiled; the chunk must
    // stay alive through the dump and be re-entered for the restored call.
    let r = returns(
        r#"local maker = load("return function(x) return x + 1 end")()
           local restored = load(string.dump(maker))
           return restored(41)"#,
    );
    assert_eq!(r[0], 42);
}

#[test]
fn load_rejects_a_dump_in_text_mode() {
    let r = returns(
        r#"local dump = string.dump(function() return 1 end)
           local f, err = load(dump, nil, "t")
           return f == nil, err"#,
    );
    assert_eq!(r[0], serde_json::Value::Bool(true));
    assert_eq!(r[1], "attempt to load a binary chunk (mode is 't')");
}

#[test]
fn luau_removes_string_dump() {
    // Luau has no binary chunk dumping, so its library surface omits the field.
    let r = luau_returns(r#"return string.dump == nil"#);
    assert_eq!(r[0], serde_json::Value::Bool(true));
}
#[test]
fn load_accepts_an_explicit_nil_environment() {
    // Lua 5.4 accepts nil and installs a nil `_ENV`. A chunk that reads no
    // global runs normally; the first global access raises instead of using
    // the root table.
    let r = returns(r#"local f, err = load("return 1", "x", "t", nil) return f(), err"#);
    assert_eq!(r[0], 1);
    assert_eq!(r[1], serde_json::Value::Null);
}

#[test]
fn load_argument_errors_match_lua() {
    let r = returns(
        r#"local ok, err = pcall(load, {})
           return ok, err"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "bad argument #1 to 'load' (function expected, got table)"
    );
    let r = returns(r#"local ok, err = pcall(load) return ok, err"#);
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "bad argument #1 to 'load' (function expected, got no value)"
    );
}

#[test]
fn load_accepts_a_number_as_source() {
    // lua_tolstring converts the number before compiling; the chunk is then a
    // syntax error, not an argument error.
    let r = returns(r#"local f, err = load(123) return f, type(err)"#);
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], "string");
}

#[test]
fn luau_loadstring_uses_the_thread_environment() {
    // Luau has no `load`; `loadstring` inherits the thread environment, which
    // setfenv(0, t) replaces (Luau 0.748 oracle: 7).
    let r = luau_returns(
        r#"local env = { x = 7, loadstring = loadstring }
           setfenv(0, env)
           local f = loadstring("return x")
           return f()"#,
    );
    assert_eq!(r[0], 7.0);
}

#[test]
fn a_luau_loadstring_inside_a_custom_environment_still_uses_the_thread_environment() {
    // The function's own setfenv(1, env) does not change the thread
    // environment (Luau 0.748 oracle: nil).
    let r = luau_returns(
        r#"local env = { x = 7, loadstring = loadstring }
           local function g()
             setfenv(1, env)
             local f = loadstring("return x")
             return f()
           end
           return g()"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
}

#[test]
fn luau_loadstring_rejects_a_reader_function() {
    let r = luau_returns(
        r#"local ok, err = pcall(loadstring, function() return "return 1" end)
           return ok, err"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "invalid argument #1 to 'loadstring' (string expected, got function)"
    );
}

#[test]
fn luau_has_no_load() {
    let r = luau_returns(r#"return type(load), type(loadstring)"#);
    assert_eq!(r[0], "nil");
    assert_eq!(r[1], "function");
}

#[test]
fn load_refuses_a_non_table_environment() {
    let r = returns(r#"local f, err = load("return 1", "x", "t", 5) return f, err"#);
    assert_eq!(r[0], serde_json::Value::Null);
    assert!(
        r[1].as_str().unwrap_or_default().contains("table expected"),
        "{:?}",
        r[1]
    );
}

#[test]
fn load_accepts_an_explicit_nil_environment_for_a_chunk_without_globals() {
    let r = returns(r#"local f = load("return 1 + 2", "chunk", "t", nil) return f()"#);
    assert_eq!(r[0], 3);
}

#[test]
fn a_nil_environment_makes_a_global_read_raise() {
    let r = returns(
        r#"local f = load("return x + 1", "chunk", "t", nil)
           local ok, err = pcall(f)
           return ok, tostring(err)"#,
    );
    assert_eq!(r[0], false);
    assert!(
        r[1].as_str().unwrap_or_default().contains("_ENV"),
        "unexpected message: {:?}",
        r[1]
    );
}

#[test]
fn a_nil_environment_makes_a_global_write_raise() {
    let r = returns(
        r#"local f = load("x = 1", "chunk", "t", nil)
           local ok = pcall(f)
           return ok"#,
    );
    assert_eq!(r[0], false);
}

#[test]
fn a_nil_environment_chunk_can_rebind_its_env() {
    let r = returns(
        r#"local f = load("_ENV = { x = 41 } return x + 1", "chunk", "t", nil)
           return f()"#,
    );
    assert_eq!(r[0], 42);
}

#[test]
fn a_custom_environment_controls_access_to_the_standard_library() {
    let r = returns(
        r#"local env = {}
           local f = load("return string.rep('a', 2)", "x", "t", env)
           local ok, err = pcall(f)
           return ok, type(err)"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "string");
}

#[test]
fn load_shares_the_step_budget() {
    let config = RuntimeConfig { max_steps: 50_000, ..Default::default() };
    let result = execute(
        r#"local f = load("while true do end")
           f()
           return 1"#,
        &config,
    )
    .expect("parse");
    assert_eq!(result.status, RunStatus::BudgetExceeded, "steps={}", result.steps);
}

#[test]
fn load_errors_propagate_through_pcall() {
    let r = returns(
        r#"local f = load("error('boom')")
           local ok, err = pcall(f)
           return ok, tostring(err):find("boom") ~= nil"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], true);
}

#[test]
fn loadstring_second_argument_is_a_chunk_name() {
    let r = returns(
        r#"local f = loadstring("return 5", "=chunkname")
           local info = debug.getinfo(f, "S")
           return f(), info.source, info.short_src"#,
    );
    assert_eq!(r[0], 5.0);
    assert_eq!(r[1], "=chunkname");
    assert_eq!(r[2], "chunkname");
}

#[test]
fn load_accepts_a_table_environment() {
    let r = returns(
        r#"local f = load("return x", "chunk", "t", { x = 1 })
           return f()"#,
    );
    assert_eq!(r[0], 1);
}

#[test]
fn luau_generalized_table_iteration() {
    let r = returns(
        r#"local t = { 10, 20, 30 }
           local sum = 0
           for i, v in t do
             sum += i + v
           end
           return sum"#,
    );
    assert_eq!(r[0], 66.0);
}

#[test]
fn luau_iter_metamethod_supplies_an_iterator() {
    let r = returns(
        r#"local t = setmetatable({}, {
             __iter = function(self)
               local i = 0
               return function()
                 i += 1
                 if i <= 3 then return i, i * 2 end
               end
             end,
           })
           local sum = 0
           for k, v in t do sum += k + v end
           return sum"#,
    );
    assert_eq!(r[0], 18.0);
}

#[test]
fn math_boundary_integers_wrap_like_lua_54() {
    let r = returns(
        r#"return math.type(math.maxinteger), math.maxinteger + 1 == math.mininteger,
                 math.mininteger - 1 == math.maxinteger, math.maxinteger * 2"#,
    );
    assert_eq!(r[0], "integer");
    assert_eq!(r[1], true);
    assert_eq!(r[2], true);
    assert_eq!(r[3], -2);
}

#[test]
fn table_remove_validates_the_position() {
    let r = returns(
        r#"local t = {1, 2, 3}
           local ok0 = pcall(table.remove, t, 0)
           local ok5 = pcall(table.remove, t, 5)
           local ok4 = pcall(table.remove, t, 4)
           return ok0, ok5, ok4, #t"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], true);
    assert_eq!(r[3], 3);
}

#[test]
fn collectgarbage_count_is_a_positive_estimate() {
    let r = returns(r#"return collectgarbage("count") > 0"#);
    assert_eq!(r[0], true);
}

#[test]
fn bit32_rotations_and_arithmetic_shift_return_unsigned_values() {
    let r = returns(
        r#"return bit32.lrotate(1, 1), bit32.rrotate(2, 1),
                 bit32.arshift(0x80000000, 4), bit32.arshift(0x80000000, 32),
                 bit32.arshift(1, -2), bit32.extract(0xF0, 4, 4),
                 bit32.replace(0, 0xF, 4, 4), bit32.countlz(1), bit32.countrz(8)"#,
    );
    assert_eq!(r[0], 2);
    assert_eq!(r[1], 1);
    assert_eq!(r[2], 4160749568u32 as i64);
    assert_eq!(r[3], 4294967295u32 as i64);
    assert_eq!(r[4], 4);
    assert_eq!(r[5], 15);
    assert_eq!(r[6], 240);
    assert_eq!(r[7], 31);
    assert_eq!(r[8], 3);
}

#[test]
fn lua_floats_print_like_printf_g() {
    let r = returns(
        r#"return tostring(1.0), tostring(-0.0), tostring(1/3), tostring(1e14),
                 tostring(1e-5), tostring(math.huge), tostring(2^63),
                 tostring(0.1), 1.0 .. "x", tostring(100.0)"#,
    );
    assert_eq!(r[0], "1.0");
    assert_eq!(r[1], "-0.0");
    assert_eq!(r[2], "0.33333333333333");
    assert_eq!(r[3], "1e+14");
    assert_eq!(r[4], "1e-05");
    assert_eq!(r[5], "inf");
    assert_eq!(r[6], "9.2233720368548e+18");
    assert_eq!(r[7], "0.1");
    assert_eq!(r[8], "1.0x");
    assert_eq!(r[9], "100.0");
}

#[test]
fn luau_floats_print_without_the_float_suffix() {
    let r = returns(
        r#"local a: number = 1.0
           local b: number = -0.0
           return tostring(a), tostring(b), a .. "x", tostring(1/3)"#,
    );
    assert_eq!(r[0], "1");
    assert_eq!(r[1], "-0");
    assert_eq!(r[2], "1x");
    assert_eq!(r[3], "0.3333333333333333");
}

#[test]
fn string_format_uses_c_printf_forms() {
    let r = returns(
        r#"return string.format("%.14g", 1/3), string.format("%e", 1.5),
                 string.format("%.2e", 1234.5678), string.format("%#08x", 255),
                 string.format("%#o", 8), string.format("%#.0f", 3.0),
                 string.format("%q", "a\nb"), string.format("%q", "\0\1"),
                 string.format("%q", 1.0), string.format("%q", -0.0),
                 string.format("%q", nil), string.format("%q", true)"#,
    );
    assert_eq!(r[0], "0.33333333333333");
    assert_eq!(r[1], "1.500000e+00");
    assert_eq!(r[2], "1.23e+03");
    assert_eq!(r[3], "0x0000ff");
    assert_eq!(r[4], "010");
    assert_eq!(r[5], "3.");
    assert_eq!(r[6], "\"a\\\nb\"");
    assert_eq!(r[7], "\"\\0\\1\"");
    assert_eq!(r[8], "0x1p+0");
    assert_eq!(r[9], "-0x0p+0");
    assert_eq!(r[10], "nil");
    assert_eq!(r[11], "true");
}

#[test]
fn math_atan_fmod_tointeger_and_modf_follow_lua_54() {
    let r = returns(
        r#"local ip, frac = math.modf(1/0)
           return math.atan(-21.77777777777778, 2), math.atan(1),
                 math.fmod(17, 9), math.fmod(-7, 3), math.fmod(7.5, 2),
                 math.tointeger("3"), math.tointeger("3.0"), math.tointeger(3.5),
                 ip, frac"#,
    );
    assert!((r[0].as_f64().unwrap() - (-1.47921647665)).abs() < 1e-10);
    assert!((r[1].as_f64().unwrap() - std::f64::consts::FRAC_PI_4).abs() < 1e-12);
    assert_eq!(r[2], 8);
    assert_eq!(r[3], -1);
    assert_eq!(r[4], 1.5);
    assert_eq!(r[5], 3);
    assert_eq!(r[6], 3);
    assert_eq!(r[7], serde_json::Value::Null);
    assert_eq!(r[8], "inf");
    assert_eq!(r[9], 0.0);
}

#[test]
fn utf8_offset_and_gsub_replacement_details() {
    // A replacement `%1` on a pattern with no captures substitutes the whole
    // match: Lua indexes captures from zero there, and index zero is the match.
    let r = returns(
        r#"local ok, text, count = pcall(string.gsub, "abc", "b", "%1")
           local ok2, err2 = pcall(string.gsub, "abc", "b", "%2")
           return utf8.offset("abc", 2), utf8.offset("abc", 4), utf8.offset("abc", -1),
                 ok, text, count, ok2, err2"#,
    );
    assert_eq!(r[0], 2);
    assert_eq!(r[1], 4);
    assert_eq!(r[2], 3.0);
    assert_eq!(r[3], true);
    assert_eq!(r[4], "abc");
    assert_eq!(r[5], 1);
    assert_eq!(r[6], false);
    assert_eq!(r[7], "invalid capture index %2");
}

#[test]
fn order_errors_name_types_and_the_whole_match_replacement() {
    let r = returns(
        r#"local whole, whole_count = string.gsub("abc", "a*", "<%1>")
           local same = select(2, pcall(function() return {} < {} end))
           local mixed = select(2, pcall(function() return {} < 1 end))
           local named = select(2, pcall(function()
             return setmetatable({}, { __name = "Point" }) < setmetatable({}, { __name = "Point" })
           end))
           local named_le = select(2, pcall(function()
             return setmetatable({}, { __name = "Point" }) <= setmetatable({}, { __name = "Point" })
           end))
           local cross = select(2, pcall(function()
             return setmetatable({}, { __name = "Point" }) < setmetatable({}, { __name = "Vec" })
           end))
           local max_string = math.max("a", "b", "ab")
           local min_string = math.min("b", "a", "ab")
           local mixed_max = select(2, pcall(math.max, 1, "2"))
           local max_table = select(2, pcall(math.max, 1, {}))
           local min_table = select(2, pcall(math.min, {}, 1))
           return whole, whole_count, same, mixed, named, named_le, cross,
                  max_string, min_string, mixed_max, max_table, min_table"#,
    );
    assert_eq!(r[0], "<a>b<>c<>");
    assert_eq!(r[1], 3);
    assert_eq!(r[2], "attempt to compare two table values");
    assert_eq!(r[3], "attempt to compare table with number");
    assert_eq!(r[4], "attempt to compare two Point values");
    assert_eq!(r[5], "attempt to compare two Point values");
    assert_eq!(r[6], "attempt to compare Point with Vec");
    assert_eq!(r[7], "b");
    assert_eq!(r[8], "a");
    assert_eq!(r[9], "attempt to compare number with string");
    assert_eq!(r[10], "attempt to compare number with table");
    assert_eq!(r[11], "attempt to compare number with table");
}

#[test]
fn type_errors_use_a_named_metatable_and_bitwise_wording() {
    let r = returns(
        r#"local p = setmetatable({}, { __name = "Point" })
           local call = select(2, pcall(function() return p(1) end))
           local arith = select(2, pcall(function() return p + 1 end))
           local concat = select(2, pcall(function() return p .. "x" end))
           local length = select(2, pcall(function() return #1 end))
           local band = select(2, pcall(function() return 1 & {} end))
           local band_left = select(2, pcall(function() return {} & 1 end))
           local fraction = select(2, pcall(function() return 1.5 & 1 end))
           local frac_unm = select(2, pcall(function() return ~1.5 end))
           return call, arith, concat, length, band, band_left, fraction, frac_unm"#,
    );
    assert_eq!(r[0], "attempt to call a Point value");
    assert_eq!(r[1], "attempt to perform arithmetic on a Point value");
    assert_eq!(r[2], "attempt to concatenate a Point value");
    assert_eq!(r[3], "attempt to get length of a number value");
    assert_eq!(r[4], "attempt to perform bitwise operation on a table value");
    assert_eq!(r[5], "attempt to perform bitwise operation on a table value");
    assert_eq!(r[6], "number has no integer representation");
    assert_eq!(r[7], "number has no integer representation");
}

#[test]
fn luau_replaces_empty_matches_after_a_non_empty_one() {
    // Luau has no "same position as the previous match" guard, so the empty
    // match that ends a non-empty one is replaced; Lua skips it.
    let r = luau_returns(
        r#"local text, count = string.gsub("abc", "a*", "-")
           local named, named_count = string.gsub("abc", "a*", "<%1>")
           local out = {}
           for m in string.gmatch("aaa", "a*") do out[#out + 1] = "<" .. m .. ">" end
           local whole, whole_count = string.gsub("abc", "b", "%1")
           local ok, err = pcall(string.gsub, "abc", "b", "%2")
           return text, count, named, named_count, table.concat(out),
                  whole, whole_count, ok, err"#,
    );
    assert_eq!(r[0], "--b-c-");
    assert_eq!(r[1], 4);
    assert_eq!(r[2], "<a><>b<>c<>");
    assert_eq!(r[3], 4);
    assert_eq!(r[4], "<aaa><>");
    assert_eq!(r[5], "abc");
    assert_eq!(r[6], 1);
    assert_eq!(r[7], false);
    assert_eq!(r[8], "invalid capture index");
}

#[test]
fn closures_bind_the_cells_of_their_iteration() {
    let r = returns(
        r#"local numeric = {}
           for i = 1, 3 do numeric[i] = function() return i end end
           local generic = {}
           for _, v in ipairs({1, 2, 3}) do generic[#generic + 1] = function() return v end end
           local locals = {}
           for k = 1, 3 do local x = k * 10; locals[k] = function() return x end end
           -- A while counter is one shared cell, not one cell per iteration.
           local shared = {}
           local n = 1
           while n <= 3 do shared[n] = function() return n end; n = n + 1 end
           local nested = {}
           for k = 1, 3 do
             local z = k * 100
             nested[k] = function() return function() return z end end
           end
           return numeric[1]() + numeric[2]() + numeric[3](),
                  generic[1]() + generic[2]() + generic[3](),
                  locals[1]() + locals[2]() + locals[3](),
                  shared[1]() + shared[2]() + shared[3](),
                  nested[1]()() + nested[2]()() + nested[3]()()"#,
    );
    assert_eq!(r[0], 6);
    assert_eq!(r[1], 6);
    assert_eq!(r[2], 60);
    assert_eq!(r[3], 12);
    assert_eq!(r[4], 600);
}

#[test]
fn a_closure_still_shares_a_mutable_upvalue_with_its_sibling() {
    let r = returns(
        r#"local api = {}
           do
             local count = 0
             api.bump = function() count = count + 1; return count end
             api.read = function() return count end
           end
           api.bump()
           api.bump()
           return api.read()"#,
    );
    assert_eq!(r[0], 2);
}

#[test]
fn string_format_precision_zero_matches_c_printf() {
    // C suppresses every digit of a zero value when the precision is explicit
    // zero. The sign and width still apply, and the alternate octal form keeps
    // one leading zero. Older code printed "0" for all of these.
    let r = returns(
        r#"return string.format("[%.0d]", 0),
                  string.format("[%+.0d]", 0),
                  string.format("[% .0d]", 0),
                  string.format("[%5.0d]", 0),
                  string.format("[%-5.0d]", 0),
                  string.format("[%05.0d]", 0),
                  string.format("[%.0u]", 0),
                  string.format("[%.0o]", 0),
                  string.format("[%#.0o]", 0),
                  string.format("[%#.3o]", 0),
                  string.format("[%#.0x]", 0),
                  string.format("[%#.3x]", 0),
                  string.format("[%.0d]", 5)"#,
    );
    assert_eq!(r[0], "[]");
    assert_eq!(r[1], "[+]");
    assert_eq!(r[2], "[ ]");
    assert_eq!(r[3], "[     ]");
    assert_eq!(r[4], "[     ]");
    assert_eq!(r[5], "[     ]");
    assert_eq!(r[6], "[]");
    assert_eq!(r[7], "[]");
    assert_eq!(r[8], "[0]");
    assert_eq!(r[9], "[000]");
    assert_eq!(r[10], "[]");
    assert_eq!(r[11], "[000]");
    assert_eq!(r[12], "[5]");
}

#[test]
fn string_format_hex_float_matches_lua_normalisation() {
    // Lua formats `%a` itself: the leading digit is always 1, including for
    // subnormals, and only `%a`/`%A` without any modifier is accepted.
    let r = returns(
        r#"local sub = 5e-324
           local maxsub = 2.2250738585072009e-308
           local ok1, e1 = pcall(string.format, "%5a", 1)
           local ok2, e2 = pcall(string.format, "%#a", 1)
           return string.format("%a", sub),
                  string.format("%A", sub),
                  string.format("%a", maxsub),
                  string.format("%a", 0x1.8p+0),
                  string.format("%q", sub),
                  string.format("%#.0e", 1),
                  string.format("%#.0g", 1),
                  string.format("%#.0g", 0),
                  string.format("%#.3g", 1),
                  ok1, e1, ok2, e2"#,
    );
    assert_eq!(r[0], "0x1p-1074");
    assert_eq!(r[1], "0X1P-1074");
    assert_eq!(r[2], "0x1.ffffffffffffep-1023");
    assert_eq!(r[3], "0x1.8p+0");
    assert_eq!(r[4], "0x1p-1074");
    assert_eq!(r[5], "1.e+00");
    assert_eq!(r[6], "1.");
    assert_eq!(r[7], "0.");
    assert_eq!(r[8], "1.00");
    assert_eq!(r[9], false);
    assert_eq!(r[10], "modifiers for format '%a'/'%A' not implemented");
    assert_eq!(r[11], false);
    assert_eq!(r[12], "modifiers for format '%a'/'%A' not implemented");
}

#[test]
fn string_format_validation_and_error_order_match_lua() {
    // Every expected message below is the one Lua 5.4.5 raises. The order in
    // which the argument and the specification are checked is part of the
    // observable behaviour: an integer conversion checks the value first,
    // while `c` and `p` validate the specification first.
    let r = returns(
        r#"local function e(...)
               local ok, m = pcall(string.format, ...)
               return ok, m
           end
           local ok1, m1 = e("%5s", "a\0b")
           local ok2, m2 = e("%#d", "x")
           local ok3, m3 = e("%#d", 1)
           local ok4, m4 = e("%#c", 65)
           local ok5, m5 = e("%#s", {})
           local ok6, m6 = e("%..d", 0)
           local ok7, m7 = e("%.", 1)
           local ok8, m8 = e("%5", 1)
           local ok9, m9 = e("%.2q", 1)
           local ok10, m10 = e("%q", {})
           local ok11, m11 = e("%.0F", 1.5)
           local ok12, m12 = e("%" .. string.rep("0", 40) .. "d", 1)
           local ok13, m13 = e("%100a", 1)
           local ok14, m14 = e("%#a", 1)
           return ok1, m1, ok2, m2, ok3, m3, ok4, m4, ok5, m5,
                  ok6, m6, ok7, m7, ok8, m8, ok9, m9, ok10, m10,
                  ok11, m11, ok12, m12, ok13, m13, ok14, m14,
                  string.format("% 05d", 0), string.format("% 05d", 42),
                  string.format("%p", nil), string.format("%q", 1)"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "bad argument #2 to 'string.format' (string contains zeros)");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "bad argument #2 to 'string.format' (number expected, got string)");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid conversion specification: '%#d'");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "invalid conversion specification: '%#c'");
    assert_eq!(r[8], false);
    assert_eq!(r[9], "invalid conversion specification: '%#s'");
    assert_eq!(r[10], false);
    assert_eq!(r[11], "invalid conversion specification: '%..d'");
    assert_eq!(r[12], false);
    assert_eq!(r[13], "invalid conversion '%.' to 'format'");
    assert_eq!(r[14], false);
    assert_eq!(r[15], "invalid conversion '%5' to 'format'");
    assert_eq!(r[16], false);
    assert_eq!(r[17], "specifier '%q' cannot have modifiers");
    assert_eq!(r[18], false);
    assert_eq!(r[19], "bad argument #2 to 'string.format' (value has no literal form)");
    assert_eq!(r[20], false);
    assert_eq!(r[21], "invalid conversion '%.0F' to 'format'");
    assert_eq!(r[22], false);
    assert_eq!(r[23], "invalid format (too long)");
    assert_eq!(r[24], false);
    assert_eq!(r[25], "invalid conversion specification: '%100a'");
    assert_eq!(r[26], false);
    assert_eq!(r[27], "modifiers for format '%a'/'%A' not implemented");
    assert_eq!(r[28], " 0000");
    assert_eq!(r[29], " 0042");
    assert_eq!(r[30], "(null)");
    assert_eq!(r[31], "1");
}

#[test]
fn string_format_treats_a_bare_precision_as_zero() {
    // Lua's validator accepts a precision with no digits, and C's printf
    // reads it as precision zero, not as "use the default".
    let r = returns(
        r#"return string.format("[%.d]", 0),
                  string.format("[%5.d]", 0),
                  string.format("[%.f]", 1.5),
                  string.format("[%.e]", 1.5),
                  string.format("[%.g]", 1.5),
                  string.format("[%.s]", "abc"),
                  string.format("[%.0d]", 0)"#,
    );
    assert_eq!(r[0], "[]");
    assert_eq!(r[1], "[     ]");
    assert_eq!(r[2], "[2]");
    assert_eq!(r[3], "[2e+00]");
    assert_eq!(r[4], "[2]");
    assert_eq!(r[5], "[]");
    assert_eq!(r[6], "[]");
}

#[test]
fn string_format_reports_the_whole_invalid_conversion() {
    let r = returns(
        r#"local ok1, e1 = pcall(string.format, "% y", 1)
           local ok2, e2 = pcall(string.format, "%#+z", 1)
           local ok3, e3 = pcall(string.format, "%100d", 1)
           return ok1, e1, ok2, e2, ok3, e3"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "invalid conversion '% y' to 'format'");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "invalid conversion '%#+z' to 'format'");
    // A three-digit width is rejected by Lua's format validator.
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid conversion specification: '%100d'");
}

#[test]
fn string_format_handles_integer_edges_and_raw_bytes() {
    let r = returns(
        r#"local c1 = string.format("%c", 300)
           local c2 = string.format("%c", 200)
           local s1 = string.format("%s", "\255")
           return string.format("%d", math.mininteger),
                  string.format("%08.3d", 5),
                  string.format("%#x", 0),
                  string.format("%u", -1),
                  string.format("%.4x", 255),
                  c1:byte(), c2:byte(), s1:byte()"#,
    );
    assert_eq!(r[0], "-9223372036854775808");
    assert_eq!(r[1], "     005");
    assert_eq!(r[2], "0");
    assert_eq!(r[3], "18446744073709551615");
    assert_eq!(r[4], "00ff");
    assert_eq!(r[5], 44);
    assert_eq!(r[6], 200);
    assert_eq!(r[7], 255);
}

#[test]
fn string_format_reports_lua_conversion_errors() {
    let r = returns(
        r#"local ok1, e1 = pcall(string.format, "%d", 3.5)
           local ok2, e2 = pcall(string.format, "%d")
           local ok3, e3 = pcall(string.format, "%05c", 65)
           local ok4, e4 = pcall(string.format, "%+u", 1)
           local ok5, e5 = pcall(string.format, "%5s", "a\0b")
           return ok1, e1, ok2, e2, ok3, e3, ok4, e4, ok5, e5"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "bad argument #2 to 'string.format' (number has no integer representation)"
    );
    assert_eq!(r[2], false);
    assert_eq!(r[3], "bad argument #2 to 'string.format' (no value)");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid conversion specification: '%05c'");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "invalid conversion specification: '%+u'");
    assert_eq!(r[8], false);
    assert_eq!(
        r[9],
        "bad argument #2 to 'string.format' (string contains zeros)"
    );
}

#[test]
fn lazy_captures_reopen_on_backtracking() {
    // Lua's `end_capture` restores a capture to "unfinished" when the rest of
    // the pattern fails, which is what makes a lazy capture work in front of
    // any following element. Closing it permanently produced
    // "invalid pattern capture" instead.
    let r = returns(
        r#"local a = string.match("  trim  ", "^%s*(.-)%s*$")
           local b = string.match("abc", "(.-)$")
           local c = string.match("aXbXc", "(.-)X")
           local d, e = string.match("abc", "(.-)b(.-)")
           local f, g, h = string.match("abc", "(a)(.-)(c)")
           local i, n = string.gsub("abc", "(.-)b", "[%1]")
           local missing = string.match("abc", "(.-)z")
           local literal = string.match("abc", "((.-)$)")
           return a, b, c, d, e, f, g, h, i, n, missing, literal"#,
    );
    assert_eq!(r[0], "trim");
    assert_eq!(r[1], "abc");
    assert_eq!(r[2], "a");
    assert_eq!(r[3], "a");
    assert_eq!(r[4], "");
    assert_eq!(r[5], "a");
    assert_eq!(r[6], "b");
    assert_eq!(r[7], "c");
    assert_eq!(r[8], "[a]c");
    assert_eq!(r[9], 1);
    assert_eq!(r[10], serde_json::Value::Null);
    assert_eq!(r[11], serde_json::Value::Null);
}

#[test]
fn string_patterns_match_lua_edge_cases() {
    let r = returns(
        r#"local text, count = string.gsub("abc", "(", "x")
           local empty, ecount = string.gsub("abc", "b*", "-")
           local ok, err = pcall(string.gsub, "abc", "%1", "x")
           local ok2, err2 = pcall(string.match, "abc", "(()")
           local matches = {}
           for m in string.gmatch("abc", "b*") do matches[#matches + 1] = m end
           local start, finish = string.find("abc", "%f[%z]")
           local zstart = string.find("a\0b", "%z")
           return text, count, empty, ecount, ok, err, ok2, err2,
                  start, finish, zstart, #matches,
                  matches[1], matches[2], matches[3]"#,
    );
    assert_eq!(r[0], "xaxbxcx");
    assert_eq!(r[1], 4);
    assert_eq!(r[2], "-a-c-");
    assert_eq!(r[3], 3);
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid capture index %1");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "unfinished capture");
    assert_eq!(r[8], 4);
    assert_eq!(r[9], 3);
    assert_eq!(r[10], 2);
    assert_eq!(r[11], 3);
    assert_eq!(r[12], "");
    assert_eq!(r[13], "b");
    assert_eq!(r[14], "");
}

#[test]
fn plus_quantifier_never_matches_zero_repetitions() {
    // Lua consumes the mandatory first repetition before `max_expand` runs.
    // Treating `+` as `*` made `a+[a-z]` match the `a` with `[a-z]` alone and
    // let frontier patterns match at a position the quantifier never reached.
    let r = returns(
        r#"local a, b = string.find("a-b_c", "a+[a-z]")
           local c, d = string.find("xxaaabyy", "%a+%wx")
           local e, f = string.gsub("  x y  ", "(%s[%s%d]+[%s%d]+)", "-")
           local g = string.find("a-b_c", "(a+[a-z])")
           local h, i = string.find("aaab", "a+")
           local j = string.match("aaab", "a+b")
           return a, b, c, d, e, f, g, h, i, j"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], serde_json::Value::Null);
    assert_eq!(r[2], serde_json::Value::Null);
    assert_eq!(r[3], serde_json::Value::Null);
    assert_eq!(r[4], "  x y  ");
    assert_eq!(r[5], 0);
    assert_eq!(r[6], serde_json::Value::Null);
    assert_eq!(r[7], 1);
    assert_eq!(r[8], 3);
    assert_eq!(r[9], "aaab");
}

#[test]
fn table_unpack_reports_a_catchable_budget_error() {
    let r = returns(
        r#"local ok, err = pcall(table.unpack, {1}, 1, math.maxinteger)
           return ok, err"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "too many results to unpack");
}

#[test]
fn tonumber_rejects_rust_names_and_wraps_hex_integers() {
    let r = returns(
        r#"return tostring(tonumber("inf")), tostring(tonumber("nan")),
                 tonumber("0xFFFFFFFFFFFFFFFF"),
                 tonumber("-9223372036854775808"),
                 tostring(tonumber("0xp4")),
                 tonumber(" ff ", 16),
                 tostring(math.tointeger(2^63))"#,
    );
    assert_eq!(r[0], "nil");
    assert_eq!(r[1], "nil");
    assert_eq!(r[2], -1);
    assert_eq!(r[3], i64::MIN);
    assert_eq!(r[4], "nil");
    assert_eq!(r[5], 255);
    assert_eq!(r[6], "nil");
}

#[test]
fn numeric_strings_are_accepted_where_lua_accepts_them() {
    let r = returns(
        r#"local a, b = string.byte("abc", 2, "3")
           return a, b, string.sub("abcdef", "2", "4"),
                  string.rep("ab", "3"), utf8.offset("abc", "2"),
                  string.char("65")"#,
    );
    assert_eq!(r[0], 98);
    assert_eq!(r[1], 99);
    assert_eq!(r[2], "bcd");
    assert_eq!(r[3], "ababab");
    assert_eq!(r[4], 2);
    assert_eq!(r[5], "A");
}

#[test]
fn a_non_numeric_string_argument_gets_the_type_error() {
    let r = returns(
        r#"local ok, err = pcall(string.byte, "abc", "x")
           return ok, err"#,
    );
    assert_eq!(r[0], false);
    assert!(
        r[1].as_str().unwrap_or_default().contains("number expected, got string"),
        "{:?}",
        r[1]
    );
}

#[test]
fn utf8_char_encodes_lua_54_values_and_codepoint_is_bounds_checked() {
    let r = returns(
        r#"local a = utf8.char(0x110000)
           local b = utf8.char(0xD800)
           local c = utf8.char(0x7FFFFFFF)
           local ok1, e1 = pcall(utf8.codepoint, "a", 2)
           local ok2, e2 = pcall(utf8.codepoint, "a", 1, 2)
           local ok3, e3 = pcall(utf8.len, "abc", 1, 4)
           local n, pos = utf8.len("\255")
           return #a, a:byte(1), a:byte(2), a:byte(3), a:byte(4),
                  #b, b:byte(1), b:byte(3),
                  #c, c:byte(1), c:byte(6),
                  utf8.len("héllo"), ok1, e1, ok2, e2, ok3, e3, n, pos"#,
    );
    assert_eq!(r[0], 4);
    assert_eq!(r[1], 244);
    assert_eq!(r[2], 144);
    assert_eq!(r[3], 128);
    assert_eq!(r[4], 128);
    assert_eq!(r[5], 3);
    assert_eq!(r[6], 237);
    assert_eq!(r[7], 128);
    assert_eq!(r[8], 6);
    assert_eq!(r[9], 253);
    assert_eq!(r[10], 191);
    assert_eq!(r[11], 5);
    assert_eq!(r[12], false);
    assert_eq!(
        r[13],
        "bad argument #3 to 'utf8.codepoint' (out of bounds)"
    );
    assert_eq!(r[14], false);
    assert_eq!(
        r[15],
        "bad argument #3 to 'utf8.codepoint' (out of bounds)"
    );
    assert_eq!(r[16], false);
    assert_eq!(
        r[17],
        "bad argument #3 to 'utf8.len' (final position out of bounds)"
    );
    assert_eq!(r[18], serde_json::Value::Null);
    assert_eq!(r[19], 1);
}

#[test]
fn string_pack_errors_match_lua_54() {
    let r = returns(
        r#"local ok1, e1 = pcall(string.pack, "q")
           local ok2, e2 = pcall(string.pack, "c", "x")
           local ok3, e3 = pcall(string.pack, "i1", 128)
           local ok4, e4 = pcall(string.pack, "I1", 256)
           local ok5, e5 = pcall(string.packsize, "s")
           local ok6, e6 = pcall(string.unpack, "i4", "ab")
           local ok7, e7 = pcall(string.unpack, "z", "abc")
           return ok1, e1, ok2, e2, ok3, e3, ok4, e4,
                  ok5, e5, ok6, e6, ok7, e7"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "invalid format option 'q'");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "missing size for format option 'c'");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "bad argument #2 to 'string.pack' (integer overflow)");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "bad argument #2 to 'string.pack' (unsigned overflow)");
    assert_eq!(r[8], false);
    assert_eq!(
        r[9],
        "bad argument #1 to 'string.packsize' (variable-length format)"
    );
    assert_eq!(r[10], false);
    assert_eq!(
        r[11],
        "bad argument #2 to 'string.unpack' (data string too short)"
    );
    assert_eq!(r[12], false);
    assert_eq!(
        r[13],
        "bad argument #2 to 'string.unpack' (unfinished string for format 'z')"
    );
}

#[test]
fn table_pack_sizes_its_array_like_lua() {
    let r = returns(r#"local p = table.pack(1, nil, 3) return p.n, #p, p[1], p[2], p[3]"#);
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 3);
    assert_eq!(r[2], 1);
    assert_eq!(r[3], serde_json::Value::Null);
    assert_eq!(r[4], 3);
}

#[test]
fn load_mode_returns_luas_syntax_error_text() {
    let r = returns(
        r#"local f, err = load("return 1", "chunk", "b")
           return f, err"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], "attempt to load a text chunk (mode is 'b')");
}

#[test]
fn next_rejects_an_invalid_key_and_select_rejects_a_non_number() {
    let r = returns(
        r#"local ok1, e1 = pcall(next, {}, "bad")
           local ok2, e2 = pcall(select, "x", 1)
           return ok1, e1, ok2, e2"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "invalid key to 'next'");
    assert_eq!(r[2], false);
    assert!(
        r[3].as_str().unwrap_or_default().contains("number expected, got string"),
        "{:?}",
        r[3]
    );
}

#[test]
fn next_continues_from_a_key_cleared_during_traversal() {
    let r = returns(
        r#"local t = {10, 20, 30, a = 1, b = 2}
           local seen = 0
           for k in pairs(t) do
             t[k] = nil
             seen = seen + 1
           end
           local absent_ok = pcall(next, t, "never")
           local outside_ok = pcall(next, {10, 20, 30}, 4)
           return seen, next(t), absent_ok, outside_ok,
                  (next({10, 20, 30}, 2)), (next({1, nil, 3}, 2)),
                  (next({10, 20, 30}, 3))"#,
    );
    assert_eq!(r[0], 5);
    assert_eq!(r[1], serde_json::Value::Null);
    assert_eq!(r[2], false);
    assert_eq!(r[3], false);
    assert_eq!(r[4], 3);
    assert_eq!(r[5], 3);
    assert_eq!(r[6], serde_json::Value::Null);
    assert_eq!(r.len(), 7);
}

#[test]
fn luau_generalized_iteration_survives_clearing_the_current_key() {
    let r = luau_returns(
        r#"local e = {[1] = {1}, [2] = {2}, [3] = {3}, other = 42}
           local n = 0
           for k, v in e do
             if type(k) == "number" then
               e[k] = nil
               n = n + 1
             end
           end
           return n, next(e), type(next(e))"#,
    );
    // Luau has one number type, so the counter is a double here.
    assert_eq!(r[0].as_f64().unwrap(), 3.0);
    assert_eq!(r[1], "other");
    assert_eq!(r[2], "string");
}

#[test]
fn a_drained_array_has_a_single_border() {
    let result = run(
        r#"local t = {1, 2, 3}
           local seen = {}
           while #t > 0 do
             seen[#seen + 1] = table.remove(t)
           end
           return #t, #seen, seen[1], seen[3]"#,
    );
    assert!(result.error.is_none(), "unexpected error: {:?}", result.error);
    assert!(
        result.simulated.is_empty(),
        "a drained array has one border, but the run recorded {:?}",
        result.simulated
    );
    let r = result.returned_json();
    assert_eq!(r[0], 0);
    assert_eq!(r[1], 3);
    assert_eq!(r[2], 3);
    assert_eq!(r[3], 1);
}

#[test]
fn table_constructors_keep_nil_holes_in_the_array_part() {
    let r = returns(
        r#"local a = {1, nil, 3}
           local b = {1, nil}
           local c = {nil, nil, 3}
           local d = {nil}
           local ok, err = pcall(table.concat, a, ",")
           return #a, #b, #c, #d, ok, err"#,
    );
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 1);
    assert_eq!(r[2], 3.0);
    assert_eq!(r[3], 0);
    assert_eq!(r[4], false);
    assert_eq!(
        r[5],
        "invalid value (nil) at index 2 in table for 'concat'"
    );
}

#[test]
fn table_insert_checks_its_argument_count_and_position() {
    let r = returns(
        r#"local t = {1, 2}
           local ok1, e1 = pcall(table.insert, t, 1, 9, 8)
           local ok2, e2 = pcall(table.insert, t, 5, 9)
           local ok3 = pcall(table.insert, t, 2, 7)
           return ok1, e1, ok2, e2, ok3, #t, t[2], t[3]"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "wrong number of arguments to 'insert'");
    assert_eq!(r[2], false);
    assert_eq!(
        r[3],
        "bad argument #2 to 'table.insert' (position out of bounds)"
    );
    assert_eq!(r[4], true);
    assert_eq!(r[5], 3);
    assert_eq!(r[6], 7);
    assert_eq!(r[7], 2);
}

#[test]
fn table_move_and_sort_report_luas_errors() {
    let r = returns(
        r#"local t = {1, 2, 3}
           local ok1, e1 = pcall(table.move, t, 1, 3, math.maxinteger)
           local ok2, e2 = pcall(table.sort, {3, 2, 1, 5, 4, 8, 7, 6},
                                   function() return true end)
           return ok1, e1, ok2, e2"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(
        r[1],
        "bad argument #4 to 'table.move' (destination wrap around)"
    );
    assert_eq!(r[2], false);
    assert_eq!(r[3], "invalid order function for sorting");
}

#[test]
fn gmatch_treats_a_caret_as_a_literal_and_ignores_it_as_an_anchor() {
    let r = returns(
        r#"local n = 0
           for _ in string.gmatch("a^b", "^") do n = n + 1 end
           return n"#,
    );
    assert_eq!(r[0], 1);
}

#[test]
fn mixed_integer_float_comparisons_are_exact_above_two_pow_53() {
    let r = returns(
        r#"local x = 9007199254740993
           return x > 9007199254740992.0,
                  x == 9007199254740992.0,
                  x < 9007199254740992.0,
                  9007199254740993 == 9007199254740992,
                  math.max(x, 9007199254740992.0)"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
    assert_eq!(r[3], false);
    assert_eq!(r[4], 9_007_199_254_740_993i64);
}

#[test]
fn float_modulus_matches_lua_for_infinity() {
    let r = returns(
        r#"return string.format("%.1f", 5 % (1/0)),
                  string.format("%.1f", 5 % math.huge),
                  math.type(math.floor(2^63)),
                  math.fmod(17, 9),
                  math.type(math.fmod(17, 9))"#,
    );
    assert_eq!(r[0], "5.0");
    assert_eq!(r[1], "5.0");
    assert_eq!(r[2], "float");
    assert_eq!(r[3], 8);
    assert_eq!(r[4], "integer");
}

#[test]
fn floor_and_ceil_push_integers_across_the_lua_integer_range() {
    // Lua's pushnumint() accepts every integral result in [-2^63, 2^63), not
    // only the values an f64 can spell exactly. 2^53 is not the subtype limit.
    let r = returns(
        r#"return math.type(math.floor(1e16)), math.floor(1e16),
                  math.type(math.ceil(-1e16)), math.ceil(-1e16),
                  math.type(math.floor(-2^63)), math.floor(-2^63),
                  math.type(math.floor(9007199254740994.0)),
                  math.floor(9007199254740994.0)"#,
    );
    assert_eq!(r[0], "integer");
    assert_eq!(r[1], 10_000_000_000_000_000i64);
    assert_eq!(r[2], "integer");
    assert_eq!(r[3], -10_000_000_000_000_000i64);
    assert_eq!(r[4], "integer");
    assert_eq!(r[5], i64::MIN);
    assert_eq!(r[6], "integer");
    assert_eq!(r[7], 9_007_199_254_740_994i64);
}

#[test]
fn results_outside_the_lua_integer_range_stay_floats() {
    let r = returns(
        r#"return math.type(math.floor(2^63)), math.floor(2^63) == 2^63,
                  math.type(math.ceil(2^63)),
                  math.type(math.floor(1e19)),
                  math.type(math.floor(-1e19)),
                  math.type(math.floor(math.huge)),
                  math.type(math.floor(0/0))"#,
    );
    assert_eq!(r[0], "float");
    assert_eq!(r[1], true);
    assert_eq!(r[2], "float");
    assert_eq!(r[3], "float");
    assert_eq!(r[4], "float");
    assert_eq!(r[5], "float");
    assert_eq!(r[6], "float");
}

#[test]
fn a_float_key_of_two_pow_63_does_not_alias_max_integer() {
    let r = returns(
        r#"local t = {}
           t[2^63] = "big"
           return t[0x7FFFFFFFFFFFFFFF], t[2^63]"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], "big");
}

#[test]
fn table_concat_preserves_non_utf8_bytes() {
    // Lua strings are byte strings. A lossy UTF-8 conversion here would turn
    // every byte above 0x7F into the three bytes of U+FFFD, so a decoded chunk
    // built with table.concat would no longer match the interpreter.
    let r = returns(
        r#"local parts = { string.char(0x80), string.char(0xFF) }
           local joined = table.concat(parts, string.char(0x00))
           return #joined, joined:byte(1), joined:byte(2), joined:byte(3)"#,
    );
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 128);
    assert_eq!(r[2], 0);
    assert_eq!(r[3], 255);
}

#[test]
fn hosted_stdin_is_simulated_only_when_requested() {
    let source = "local a = io.read() local b = io.read() return a, b";
    let strict = execute(source, &RuntimeConfig::default()).expect("parse");
    assert!(
        strict.unsupported.iter().any(|name| name == "io"),
        "strict run did not report io: {:?}",
        strict.unsupported
    );
    let mut config = RuntimeConfig::default();
    config.simulate_host_io = true;
    let simulated = execute(source, &config).expect("parse");
    assert!(simulated.error.is_none(), "{:?}", simulated.error);
    assert_eq!(
        simulated.returned_json(),
        vec![serde_json::Value::Null, serde_json::Value::Null]
    );
    assert!(
        simulated.simulated.iter().any(|s| s.contains("io.read called 2")),
        "{:?}",
        simulated.simulated
    );
}
#[test]
fn simulated_hosted_stdin_follows_the_read_formats() {
    // An empty stream is at end of file immediately: "a"/"*a" yields an empty
    // string, every other format yields nil, and reading stops at the first
    // failed format.
    let mut config = RuntimeConfig::default();
    config.simulate_host_io = true;
    let result = execute(
        r#"return io.read("*a"), io.read("*l"), io.read(0), io.read("*a", "*a")"#,
        &config,
    )
    .expect("parse");
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(
        values,
        vec![
            serde_json::Value::String(String::new()),
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::String(String::new()),
            serde_json::Value::String(String::new()),
        ]
    );
}
#[test]
fn host_dependent_observations_are_marked_simulated() {
    // A fold that bakes any of these strings or numbers into source would not
    // be portable: the spellings and the border chosen by '#' are host
    // properties, not language guarantees.
    let nan = run("return tostring(0/0)");
    assert!(nan.simulated.iter().any(|s| s.contains("NaN")), "{:?}", nan.simulated);
    let hole = run("local t = { 1, 2, 3 } t[2] = nil return #t");
    assert!(hole.simulated.iter().any(|s| s.contains("holes")), "{:?}", hole.simulated);
    let err = run("local ok, msg = pcall(function() error('x') end) return ok, msg");
    assert!(err.simulated.iter().any(|s| s.contains("error")), "{:?}", err.simulated);
    let load = run("local f, msg = load('return )') return f, msg");
    assert!(load.simulated.iter().any(|s| s.contains("load")), "{:?}", load.simulated);
}

#[test]
fn format_uppercase_hex_float_and_rejects_capital_f() {
    let r = returns(r#"return string.format("%A", 1.5), string.format("%a", 1.5)"#);
    assert_eq!(r[0], "0X1.8P+0");
    assert_eq!(r[1], "0x1.8p+0");
    // Lua 5.4 does not accept %F even though C printf does.
    let err = run(r#"return string.format("%F", 1.5)"#);
    assert!(err.error.is_some(), "%%F was accepted: {:?}", err.returns);
}

#[test]
fn string_split_returns_one_table() {
    let r = returns(
        r#"local parts = string.split("a,b,c", ",")
           return type(parts), #parts, parts[1], parts[3], table.concat(parts, "|")"#,
    );
    assert_eq!(r[0], "table");
    assert_eq!(r[1], 3);
    assert_eq!(r[2], "a");
    assert_eq!(r[3], "c");
    assert_eq!(r[4], "a|b|c");
}

#[test]
fn string_split_keeps_empty_parts_and_honours_a_cap() {
    let r = returns(
        r#"local a = string.split("a,,b", ",")
           local b = string.split("a,b,c", ",", 2)
           local c = string.split("abc", "")
           return #a, a[2], #b, table.concat(b, "/"), #c, c[2]"#,
    );
    assert_eq!(r[0], 3);
    assert_eq!(r[1], "");
    assert_eq!(r[2], 2);
    assert_eq!(r[3], "a/b,c");
    assert_eq!(r[4], 3);
    assert_eq!(r[5], "b");
}

#[test]
fn string_split_returns_no_extra_values() {
    // The old implementation returned the parts as multiple return values,
    // so a call in a final position expanded into several results.
    let r = returns(r##"local function count(...) return select("#", ...) end
                       return count(string.split("a,b", ","))"##);
    assert_eq!(r[0], 1);
}

#[test]
fn tostring_metamethods_follow_lua() {
    let r = returns(
        r#"local numeric = setmetatable({}, { __tostring = function() return 42 end })
           local named = setmetatable({}, { __name = "MyType" })
           local both = setmetatable({}, { __name = "Ignored", __tostring = function() return "T" end })
           local ok, err = pcall(tostring, setmetatable({}, { __tostring = function() return {} end }))
           return tostring(numeric), tostring(named):sub(1, 8), tostring(both), ok, err"#,
    );
    // A numeric `__tostring` result is accepted and converted, matching
    // `lua_isstring`; only a non-string, non-number result is an error.
    assert_eq!(r[0], "42");
    // `__name` prefixes the default rendering, `__tostring` wins over it.
    assert_eq!(r[1], "MyType: ");
    assert_eq!(r[2], "T");
    assert_eq!(r[3], false);
    assert_eq!(r[4], "'__tostring' must return a string");
}

#[test]
fn os_time_validates_and_normalizes_the_date_table() {
    let r = lua_returns(
        r#"local t = {year=2021, month=13, day=1}
           local stamp = os.time(t)
           local missing = select(2, pcall(os.time, {month=1}))
           local month_missing = select(2, pcall(os.time, {year=2021, day=1}))
           local not_int = select(2, pcall(os.time, {year=2021, month=1.5, day=1}))
           local not_table = select(2, pcall(os.time, 5))
           local index = setmetatable({}, {__index = {year=2021, month=1, day=1}})
           local via_index = os.time(index)
           local seen = {}
           local proxied = setmetatable({year=2021, month=1, day=1}, {
             __newindex = function(tab, k, v) rawset(tab, k, v); seen[#seen + 1] = k end,
           })
           local proxied_stamp = os.time(proxied)
           local written = table.concat(seen, ",")
           local reads = {}
           local tracked = setmetatable({}, {__index = function(_, k)
             reads[#reads + 1] = k
             if k == "year" then return 2021 end
             if k == "month" then return 1 end
             if k == "day" then return 1 end
           end})
           local tracked_stamp = os.time(tracked)
           local read_order = table.concat(reads, ",")
           local fields = table.concat({t.year, t.month, t.day, t.hour, t.min, t.sec, t.wday, t.yday, tostring(t.isdst)}, ",")
           return stamp, missing, month_missing, not_int, not_table, via_index, fields, proxied_stamp, written, tracked_stamp, read_order"#,
    );
    // The table is read through `lua_getfield` and every field is normalized
    // like `mktime`: month 13 is January of the next year and the input table
    // receives the normalized result.
    assert_eq!(r[0], 1641038400);
    assert_eq!(r[1], "field 'year' missing in date table");
    assert_eq!(r[2], "field 'month' missing in date table");
    assert_eq!(r[3], "field 'month' is not an integer");
    assert_eq!(
        r[4],
        "bad argument #1 to 'os.time' (table expected, got number)"
    );
    assert_eq!(r[5], 1609502400);
    assert_eq!(r[6], "2022,1,1,12,0,0,7,1,false");
    // The writeback goes through `lua_setfield`, so an absent key reaches
    // `__newindex`; the reference writes yday before wday.
    assert_eq!(r[7], 1609502400);
    assert_eq!(r[8], "hour,min,sec,yday,wday,isdst");
    // `getboolfield` reads `isdst` last, after the six fields `mktime` uses.
    assert_eq!(r[9], 1609502400);
    assert_eq!(r[10], "year,month,day,hour,min,sec,isdst");
}

#[test]
fn os_time_normalizes_out_of_range_fields() {
    let r = lua_returns(
        r#"return os.time({year=2021, month=0, day=1}),
                  os.time({year=2021, month=1, day=0}),
                  os.time({year=2021, month=1, day=32}),
                  os.time({year=2021, month=1, day=1, hour=25}),
                  os.time({year=2021, month=-1, day=1}),
                  select(2, pcall(os.time, {year=3000000000, month=1, day=1}))"#,
    );
    assert_eq!(r[0], 1606824000);
    assert_eq!(r[1], 1609416000);
    assert_eq!(r[2], 1612180800);
    assert_eq!(r[3], 1609549200);
    assert_eq!(r[4], 1604232000);
    assert_eq!(r[5], "field 'year' is out-of-bound");
}

#[test]
fn luau_os_time_validates_in_its_own_order() {
    let r = luau_returns(
        r#"local missing = select(2, pcall(os.time, {month=1}))
           local month = select(2, pcall(os.time, {year=2021, day=1}))
           local day = select(2, pcall(os.time, {year=2021, month=1}))
           local text = select(2, pcall(os.time, {year=2021, month="x", day=1}))
           local kind = select(2, pcall(os.time, 5))
           local trunc = os.time({year=2021, month=1, day=1, min=1.5})
           local normalized = os.time({year=2021, month=13, day=1})
           local t = {year=2021, month=13, day=1}
           os.time(t)
           return missing, month, day, text, kind, trunc, normalized, t.year, t.month"#,
    );
    // Luau reads sec through year and treats a non-number as absent, and its
    // int fields truncate rather than requiring an exact integer.
    assert_eq!(r[0], "field 'day' missing in date table");
    assert_eq!(r[1], "field 'month' missing in date table");
    assert_eq!(r[2], "field 'day' missing in date table");
    assert_eq!(r[3], "field 'month' missing in date table");
    assert_eq!(
        r[4],
        "invalid argument #1 to 'time' (table expected, got number)"
    );
    assert_eq!(r[5], 1609502460);
    assert_eq!(r[6], 1641038400);
    assert_eq!(r[7], 2021.0);
    assert_eq!(r[8], 13.0);
}

#[test]
fn luau_os_time_uses_its_own_timegm() {
    let r = luau_returns(
        r##"return os.time({year=1971, month=-10, day=1}),
                  os.time({year=2021, month=-1, day=1}),
                  os.time({year=1971, month=-11, day=1}),
                  os.time({year=1969, month=12, day=31}) == nil,
                  os.time({year=2021, month=1, day=1, hour=25}),
                  os.time({year=2021, month=1, day=1, min=1.9}),
                  os.time({year=1970, month=1, day=1, hour=0}),
                  select("#", os.time({year=1969, month=12, day=31}))"##,
    );
    // Luau's `os_timegm` adjusts the year with truncating division of an
    // unnormalized `tm_mon`, so month -10 lands on 1970-01-30 rather than
    // February 1, and any calendar day before the epoch is refused.
    assert_eq!(r[0], 2548800);
    assert_eq!(r[1], 1604232000);
    assert_eq!(r[2], 43200);
    assert_eq!(r[3], true);
    assert_eq!(r[4], 1609549200);
    assert_eq!(r[5], 1609502460);
    assert_eq!(r[6], 0);
    assert_eq!(r[7], 1);
}

#[test]
fn os_date_pads_the_week_number() {
    let r = lua_returns(
        r#"return os.date("!%U-%W", 1767225600),
                  os.date("!%U %W", 1767484800),
                  os.date("!%U %W", 1767571200)"#,
    );
    assert_eq!(r[0], "00-00");
    assert_eq!(r[1], "01 00");
    assert_eq!(r[2], "01 01");
}

#[test]
fn lua_randomseed_returns_the_two_halves() {
    let r = lua_returns(
        r##"local a, b = math.randomseed(42)
           local c, d = math.randomseed(42, 7)
           local e, f = math.randomseed(-1)
           local ok, err = pcall(math.randomseed, 1.5)
           local ok2, err2 = pcall(math.randomseed, nil)
           local n = select("#", math.randomseed())
           return a, b, c, d, e, f, ok, err, ok2, err2, n"##,
    );
    assert_eq!(r[0], 42);
    assert_eq!(r[1], 0);
    assert_eq!(r[2], 42);
    assert_eq!(r[3], 7);
    assert_eq!(r[4], -1);
    assert_eq!(r[5], 0);
    assert_eq!(r[6], false);
    assert_eq!(
        r[7],
        "bad argument #1 to 'math.randomseed' (number has no integer representation)"
    );
    assert_eq!(r[8], false);
    assert_eq!(
        r[9],
        "bad argument #1 to 'math.randomseed' (number expected, got nil)"
    );
    assert_eq!(r[10], 2);
}

#[test]
fn luau_randomseed_is_silent_and_truncates() {
    let r = luau_returns(
        r##"local n = select("#", math.randomseed(42))
           local f = select("#", math.randomseed(1.5))
           local s = select("#", math.randomseed("42"))
           local ok, err = pcall(math.randomseed)
           local ok2, err2 = pcall(math.randomseed, nil)
           return n, f, s, ok, err, ok2, err2"##,
    );
    assert_eq!(r[0], 0);
    assert_eq!(r[1], 0);
    assert_eq!(r[2], 0);
    assert_eq!(r[3], false);
    assert_eq!(r[4], "missing argument #1 to 'randomseed' (number expected)");
    assert_eq!(r[5], false);
    assert_eq!(
        r[6],
        "invalid argument #1 to 'randomseed' (number expected, got nil)"
    );
}

#[test]
fn lua_random_sequence_matches_the_reference() {
    // Draws recorded from PUC Lua 5.4.5 on Windows: xoshiro256** seeded by
    // setseed, the rejection projection for a non-power-of-two interval and
    // the masked projection for a power-of-two interval.
    let r = lua_returns(
        r##"math.randomseed(42)
           local a = string.format("%.17g", math.random())
           local b = math.random(100)
           local c = math.random(3, 7)
           math.randomseed(123, 456)
           local d = string.format("%.17g", math.random())
           local e = math.random(0)
           return a, b, c, d, e"##,
    );
    assert_eq!(r[0], "0.93081217803956817");
    assert_eq!(r[1], 50);
    assert_eq!(r[2], 6);
    assert_eq!(r[3], "0.59438554497681495");
    assert_eq!(r[4], -4076395480158212337i64);
}

#[test]
fn luau_random_sequence_matches_the_reference() {
    // Draws recorded from Luau 0.749: two PCG32 words fill the double, and an
    // integer interval scales one word with a 32.32 multiply.
    let r = luau_returns(
        r##"math.randomseed(42)
           local a = string.format("%.17g", math.random())
           local b = math.random(100)
           local c = math.random(3, 7)
           math.randomseed(123)
           local d = string.format("%.17g", math.random())
           local ok, err = pcall(math.random, -2147483648, 2147483647)
           return a, b, c, d, ok, err"##,
    );
    assert_eq!(r[0], "0.22072993115387124");
    assert_eq!(r[1], 5);
    assert_eq!(r[2], 7);
    assert_eq!(r[3], "0.55763420027724708");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid argument #2 to 'random' (interval is too large)");
}

#[test]
fn lua_random_argument_errors_advance_the_stream() {
    // PUC Lua draws the next value before it validates the arguments, so a
    // protected failure consumes one draw. Luau validates first and consumes
    // nothing.
    let lua = lua_returns(
        r##"math.randomseed(42)
           pcall(math.random, 5, 1)
           local a = string.format("%.17g", math.random())
           math.randomseed(42)
           pcall(math.random, 1, 2, 3)
           local b = string.format("%.17g", math.random())
           return a, b"##,
    );
    assert_eq!(lua[0], "0.45178389935924312");
    assert_eq!(lua[1], "0.45178389935924312");

    let luau = luau_returns(
        r##"math.randomseed(42)
           pcall(math.random, 0)
           return string.format("%.17g", math.random())"##,
    );
    assert_eq!(luau[0], "0.22072993115387124");
}



#[test]
fn os_date_matches_the_windows_specifiers() {
    let r = returns(
        r#"local stamp = 1700000000
           local ok, err = pcall(os.date, "!%Q", stamp)
           local trailing = select(2, pcall(os.date, "!%", stamp))
           return os.date("!%w %U %W %I %z %Z %j %p", stamp), ok, err, trailing"#,
    );
    // Local time is UTC, so `%z` is +0000 and `%Z` is UTC.
    assert_eq!(r[0], "2 46 46 10 +0000 UTC 318 PM");
    assert_eq!(r[1], false);
    assert_eq!(
        r[2],
        "bad argument #1 to 'os.date' (invalid conversion specifier '%Q')"
    );
    assert_eq!(
        r[3],
        "bad argument #1 to 'os.date' (invalid conversion specifier '%')"
    );
}

#[test]
fn library_surface_follows_the_dialect() {
    // A chunk proven to be plain Lua must not expose the Luau-only globals,
    // members or the Roblox environment: environment probes are otherwise a
    // reliable way for a script to branch between runtimes.
    let lua = lua_returns(
        r#"return type(math.round), type(math.type), type(table.freeze),
                 type(table.concat), type(typeof), type(buffer), type(debug.info),
                 type(debug.getmetatable), type(coroutine.finally), type(utf8.graphemes),
                 type(os.execute), _VERSION, type(game), type(math.cosh)"#,
    );
    assert_eq!(lua[0], "nil");
    assert_eq!(lua[1], "function");
    assert_eq!(lua[2], "nil");
    assert_eq!(lua[3], "function");
    assert_eq!(lua[4], "nil");
    assert_eq!(lua[5], "nil");
    assert_eq!(lua[6], "nil");
    assert_eq!(lua[7], "function");
    assert_eq!(lua[8], "nil");
    assert_eq!(lua[9], "nil");
    assert_eq!(lua[10], "function");
    assert_eq!(lua[11], "Lua 5.4");
    assert_eq!(lua[12], "nil");
    // Lua 5.1 had the hyperbolic functions, so the 5.1-5.4 union keeps them.
    assert_eq!(lua[13], "function");

    let luau = luau_returns(
        r#"return type(math.type), type(table.freeze), type(typeof), type(buffer),
                 type(debug.getinfo), type(debug.info), type(os.execute), type(io),
                 _VERSION, type(math.cosh), type(math.nan), type(game)"#,
    );
    assert_eq!(luau[0], "nil");
    assert_eq!(luau[1], "function");
    assert_eq!(luau[2], "function");
    assert_eq!(luau[3], "table");
    assert_eq!(luau[4], "nil");
    assert_eq!(luau[5], "function");
    assert_eq!(luau[6], "nil");
    assert_eq!(luau[7], "nil");
    assert_eq!(luau[8], "Luau");
    assert_eq!(luau[9], "function");
    assert_eq!(luau[10], "number");
    assert_eq!(luau[11], "userdata");
}

#[test]
fn luau_debug_info_reports_the_c_function_source() {
    // Luau spells the source of a C function `[C]`, not Lua 5.4's `=[C]`.
    // Scripts probe this exact string to tell the environments apart, so both
    // the value and its length are observable behaviour.
    let luau = luau_returns(
        r#"local source, line = debug.info(print, "sl")
           return source, line, #source, debug.info(print, "s")"#,
    );
    assert_eq!(luau[0], "[C]");
    assert_eq!(luau[1], -1);
    assert_eq!(luau[2], 3);
    assert_eq!(luau[3], "[C]");

    // The Lua accessor keeps the two spellings it documents: `source` carries
    // the leading `=` and `short_src` does not.
    let lua = lua_returns(
        r#"local info = debug.getinfo(print, "S")
           return info.source, info.short_src, info.currentline"#,
    );
    assert_eq!(lua[0], "=[C]");
    assert_eq!(lua[1], "[C]");
    assert_eq!(lua[2], -1);
}

#[test]
fn lua_legacy_aliases_follow_the_surface() {
    // The parser reports one Lua dialect for 5.1-5.4. A 5.1 script that calls
    // table.getn, table.foreach, string.gfind or math.mod must still run, and an
    // ambiguous chunk must keep the widest surface. Luau has no gfind or
    // math.mod, so those stay absent from its surface.
    let lua = lua_returns(
        r#"local seen = {}
           table.foreach({ "a" }, function(k, v) seen[#seen + 1] = tostring(k) .. v end)
           return type(table.getn), type(table.maxn), type(table.foreachi),
                  type(string.gfind), type(math.mod),
                  table.getn({ 1, 2, 3 }), table.maxn({ [5] = true }),
                  math.mod(7, 4), string.gfind("ab", ".")(), seen[1]"#,
    );
    assert_eq!(lua[0], "function");
    assert_eq!(lua[1], "function");
    assert_eq!(lua[2], "function");
    assert_eq!(lua[3], "function");
    assert_eq!(lua[4], "function");
    assert_eq!(lua[5], 3);
    assert_eq!(lua[6], 5);
    assert_eq!(lua[7], 3);
    assert_eq!(lua[8], "a");
    assert_eq!(lua[9], "1a");

    let unknown = returns(
        r#"return type(table.getn), type(string.gfind), type(math.mod),
                 table.getn({ 1, 2 }), math.mod(9, 5)"#,
    );
    assert_eq!(unknown[0], "function");
    assert_eq!(unknown[1], "function");
    assert_eq!(unknown[2], "function");
    assert_eq!(unknown[3], 2);
    assert_eq!(unknown[4], 4);

    let luau = luau_returns(
        r#"return type(table.getn), type(table.maxn), type(string.gfind), type(math.mod)"#,
    );
    assert_eq!(luau[0], "function");
    assert_eq!(luau[1], "function");
    assert_eq!(luau[2], "nil");
    assert_eq!(luau[3], "nil");
}

#[test]
fn insert_and_remove_follow_the_dialect() {
    // Luau truncates the position and only shifts inside the array, while an
    // out-of-range remove returns no values instead of raising.
    let luau = luau_returns(
        r##"local ins = {10, 20}
           table.insert(ins, 4, "x")
           local rem = {10, 20, 30}
           local gone = table.remove(rem, 5)
           local empty = {}
           local count = select("#", table.remove(empty))
           local frac = table.remove({10, 20, 30}, 2.9)
           local zero = {}
           table.insert(zero, 0, "z")
           return ins[4], ins[3], gone, count, #rem, frac, zero[0], #zero"##,
    );
    assert_eq!(luau[0], "x");
    assert_eq!(luau[1], serde_json::Value::Null);
    assert_eq!(luau[2], serde_json::Value::Null);
    assert_eq!(luau[3], 0);
    assert_eq!(luau[4], 3);
    assert_eq!(luau[5], 20.0);
    assert_eq!(luau[6], "z");
    assert_eq!(luau[7], 0);

    // Lua 5.4 rejects an out-of-range insertion, but accepts `pos == size`
    // without a bounds check, which makes `table.remove({}, 0)` legal.
    let lua = lua_returns(
        r#"local ins = pcall(table.insert, {1, 2}, 4, "x")
           local zero = pcall(table.remove, {}, 0)
           local ok, err = pcall(table.remove, {1}, 2.5)
           local done = table.remove({})
           return ins, zero, ok, err, type(done)"#,
    );
    assert_eq!(lua[0], false);
    assert_eq!(lua[1], true);
    assert_eq!(lua[2], false);
    assert_eq!(
        lua[3],
        "bad argument #2 to 'table.remove' (number has no integer representation)"
    );
    assert_eq!(lua[4], "nil");
}

#[test]
fn luau_format_star_formats_any_value() {
    // Luau's `%*` is a tostring conversion for any value. It takes exactly
    // one argument and no flags, width or precision.
    let r = luau_returns(
        r#"local ok1, e1 = pcall(string.format, "%5*", 3)
           local ok2, e2 = pcall(string.format, "%*")
           return string.format("%*", 5), string.format("%*|%*", "a", 1.5),
                  string.format("%*", true), string.format("%*", nil),
                  ok1, e1, ok2, e2"#,
    );
    assert_eq!(r[0], "5");
    assert_eq!(r[1], "a|1.5");
    assert_eq!(r[2], "true");
    assert_eq!(r[3], "nil");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "'%*' does not take a form");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "missing argument #2");
}

#[test]
fn luau_format_accepts_the_reference_scanner() {
    // Luau 0.749 scans the form and hands it to the C library: flags a
    // conversion does not use are ignored instead of rejected, %s becomes a
    // C string as soon as the form has modifiers, and a string of 100 bytes or
    // more is appended whole when no precision is given.
    let r = luau_returns(
        r#"local function f(...) return string.format(...) end
           local long = string.rep("y", 100)
           return f("%+u", 7), f("%#c", 65), f("%+s", "x"),
                  f("%05c", 65), f("%05s", "x"), f("%5s", "a\0b"),
                  f("%s", "a\0b"), f("%5s", long), f("%.5s", long),
                  f("%#d", 5), f("%#u", 5), f("%+o", 8), f("%+x", 255),
                  f("%0d", 5)"#,
    );
    assert_eq!(r[0], "7");
    assert_eq!(r[1], "A");
    assert_eq!(r[2], "x");
    assert_eq!(r[3], "0000A");
    assert_eq!(r[4], "0000x");
    assert_eq!(r[5], "    a");
    assert_eq!(r[6], "a\u{0}b");
    assert_eq!(r[7], "y".repeat(100));
    assert_eq!(r[8], "yyyyy");
    assert_eq!(r[9], "5");
    assert_eq!(r[10], "5");
    assert_eq!(r[11], "10");
    assert_eq!(r[12], "ff");
    assert_eq!(r[13], "5");
}

#[test]
fn luau_format_width_and_precision_follow_c_printf() {
    let r = luau_returns(
        r#"local function f(...) return string.format(...) end
           return f("%05.3d", 7), f("%08.3d", 5), f("%05.0d", 0),
                  f("%#05x", 10), f("%#05o", 8), f("%+05d", 42),
                  f("%-05d", 42), f("% 05d", 42), f("%5.2d", -7),
                  f("%6.2s", "a\0b"), f("%5c", 65), f("%-5c", 65),
                  f("%5s", "\195\169")"#,
    );
    assert_eq!(r[0], "  007");
    assert_eq!(r[1], "     005");
    assert_eq!(r[2], "     ");
    assert_eq!(r[3], "0x00a");
    assert_eq!(r[4], "00010");
    assert_eq!(r[5], "+0042");
    assert_eq!(r[6], "42   ");
    assert_eq!(r[7], " 0042");
    assert_eq!(r[8], "  -07");
    assert_eq!(r[9], "     a");
    assert_eq!(r[10], "    A");
    assert_eq!(r[11], "A    ");
    assert_eq!(r[12], "   \u{e9}");
}

#[test]
fn luau_format_c_uses_the_c_int_cast() {
    // C converts the %c argument with (int) and prints its low byte. A value
    // outside the int range, or NaN, gives the indefinite INT_MIN on the
    // reference host; the reference is probed for each byte.
    let r = luau_returns(
        r#"local function f(...) return string.format(...) end
           return #f("%c", 1e300), string.byte(f("%c", 1e300)),
                  string.byte(f("%c", -1.5)), string.byte(f("%c", 4294967361)),
                  #f("%c", 0/0), string.byte(f("%c", 0/0)),
                  string.byte(f("%c", 65)), string.byte(f("%c", -2147483648.5))"#,
    );
    assert_eq!(r[0], 1);
    assert_eq!(r[1], 0);
    assert_eq!(r[2], 255);
    assert_eq!(r[3], 0);
    assert_eq!(r[4], 1);
    assert_eq!(r[5], 0);
    assert_eq!(r[6], 65);
    assert_eq!(r[7], 0);
}

#[test]
fn luau_format_reports_the_reference_diagnostics() {
    let source = r#"local function probe(...)
        local ok, err = pcall(string.format, ...)
        print(ok, err)
    end
    probe("%000000d", 1)
    probe("%100d", 1)
    probe("%.100d", 1)
    probe("%..d", 1)
    probe("%5.", 1)
    probe("%p", 1)
    probe("%a", 1.5)
    probe("%q", true)
    probe("%d", "x")
    probe("%s", true)
    probe("%5*", 3)
    probe("%*")
    probe("%d")
    probe("%100d")
    probe("%..d")"#;
    let result = execute_as(source, Language::Luau, &RuntimeConfig::default()).expect("parse");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.output,
        vec![
            "false\tinvalid format (repeated flags)",
            "false\tinvalid format (width or precision too long)",
            "false\tinvalid format (width or precision too long)",
            "false\tinvalid option '%.' to 'format'",
            "false\tinvalid option '%",
            "false\tinvalid option '%p' to 'format'",
            "false\tinvalid option '%a' to 'format'",
            "false\tinvalid argument #2 to 'format' (string expected, got boolean)",
            "false\tinvalid argument #2 to 'format' (number expected, got string)",
            "false\tinvalid argument #2 to 'format' (string expected, got boolean)",
            "false\t'%*' does not take a form",
            "false\tmissing argument #2",
            "false\tmissing argument #2",
            "false\tmissing argument #2",
            "false\tmissing argument #2",
        ]
    );
}

#[test]
fn lua_format_rejects_the_star_conversion() {
    let r = lua_returns(
        r#"local ok, err = pcall(string.format, "%*", 5)
           return ok, err"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "invalid conversion '%*' to 'format'");
}

#[test]
fn luau_math_noise_matches_the_reference_stream() {
    // `math.noise` is pure and deterministic: the sandbox reproduces Luau's
    // Perlin field exactly instead of hashing the coordinates.
    let r = luau_returns(
        r#"return math.noise(0.5), math.noise(1.5, 2.5, 3.5),
                  math.noise(-0.25, 0.75, 0), math.noise(300.5, 0, 0),
                  pcall(math.noise, nil)"#,
    );
    assert_eq!(r[0], 0.0);
    assert_eq!(r[1], 0.125);
    assert_eq!(r[2], -0.4018421173095703);
    assert_eq!(r[3], 0.5);
    assert_eq!(r[4], false);
}

#[test]
fn frexp_and_ldexp_are_exact_at_the_range_edges() {
    let r = luau_returns(
        r#"local m1, e1 = math.frexp(1.5)
           local m2, e2 = math.frexp(0.5)
           local tiny = 4.9406564584124654e-324
           local m3, e3 = math.frexp(tiny)
           local m4, e4 = math.frexp(1.7976931348623157e308)
           local z, ze = math.frexp(-0.0)
           return m1, e1, m2, e2, m3, e3, m4, e4,
                  math.ldexp(0.5, -1073) == tiny,
                  tostring(math.ldexp(1, 5000)),
                  math.ldexp(1, -5000) == 0.0,
                  math.ldexp(-1, 5000) < 0, z, ze"#,
    );
    assert_eq!(r[0], 0.75);
    assert_eq!(r[1], 1);
    assert_eq!(r[2], 0.5);
    assert_eq!(r[3], 0);
    assert_eq!(r[4], 0.5);
    assert_eq!(r[5], -1073);
    assert_eq!(r[6], 0.9999999999999999);
    assert_eq!(r[7], 1024);
    assert_eq!(r[8], true);
    assert_eq!(r[9], "inf");
    assert_eq!(r[10], true);
    assert_eq!(r[11], true);
    assert_eq!(r[12], -0.0);
    assert_eq!(r[13], 0);
}

#[test]
fn stable_strings_refuses_object_renderings() {
    let mut config = RuntimeConfig::default();
    config.stable_strings = true;
    let primitives = execute(
        r#"return tostring(12), tostring("x"), tostring(true), tostring(nil), string.format("%d:%s", 7, "y")"#,
        &config,
    )
    .expect("parse")
    .clone();
    assert_eq!(primitives.status, RunStatus::Completed, "{:?}", primitives.error);
    assert_eq!(primitives.returned_json()[0], "12");
    assert_eq!(primitives.returned_json()[4], "7:y");

    // A default rendering embeds an address, so the certificate run aborts
    // instead of capturing text that differs on every host.
    for source in [
        r#"return tostring({})"#,
        r#"return string.format("%s", {})"#,
        r#"local s = tostring({}) return #s"#,
        r#"local f = function() end return tostring(f)"#,
    ] {
        let result = execute(source, &config).expect("parse").clone();
        assert!(
            result.error.is_some(),
            "an object rendering was accepted: {source}"
        );
    }

    // The default configuration still renders objects for the terminal and UI.
    let default = execute(r#"return tostring({})"#, &RuntimeConfig::default())
        .expect("parse")
        .clone();
    assert!(default.error.is_none(), "{:?}", default.error);
}

// ---------------------------------------------------------------------------
// Function environments (Luau `getfenv` / `setfenv`)
// ---------------------------------------------------------------------------

/// `setfenv(1, env)` changes global resolution inside the *calling* function
/// only, and the function value it returns is the caller.
#[test]
fn setfenv_replaces_the_calling_functions_globals() {
    let r = luau_returns(
        r#"local getfenv, setfenv = getfenv, setfenv
           local function f()
             local gf = getfenv
             local env = { x = 7 }
             setfenv(1, env)
             return x, gf(1) == env
           end
           return f()"#,
    );
    assert_eq!(r[0], 7.0);
    assert_eq!(r[1], true);
}

/// Level 0 is the thread environment: `getfenv(0)` reads it and
/// `setfenv(0, t)` replaces it without touching the running chunk's globals.
#[test]
fn setfenv_level_zero_changes_the_thread_environment_only() {
    let r = luau_returns(
        r#"local getfenv, setfenv = getfenv, setfenv
           local before = getfenv(0)
           local env = { mark = 3 }
           setfenv(0, env)
           return getfenv(0) == env, getfenv(1) == before, env.mark"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], 3.0);
}

/// A closure inherits the environment of the function that creates it, so a
/// closure made before `setfenv` keeps the old one and a later one sees the new.
#[test]
fn closures_created_after_setfenv_inherit_the_new_environment() {
    let r = luau_returns(
        r#"local getfenv, setfenv = getfenv, setfenv
           local before = function() return x end
           local env = { x = 41 }
           setfenv(1, env)
           local after = function() return x + 1 end
           return getfenv(after) == env, getfenv(before) == env, before() == nil, after()"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], true);
    assert_eq!(r[3], 42.0);
}

/// `setfenv(f, t)` persists the environment on the function value and returns
/// that same function, and later calls resolve globals through `t`.
#[test]
fn setfenv_on_a_function_value_persists_and_returns_the_function() {
    let r = luau_returns(
        r#"local getfenv, setfenv = getfenv, setfenv
           local function f() return y end
           local env = { y = 9 }
           local returned = setfenv(f, env)
           return returned == f, getfenv(f) == env, f()"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], 9.0);
}

/// A function that changes its own environment sees the new table for the rest
/// of the current invocation, not only on the next call.
#[test]
fn setfenv_on_the_running_function_takes_effect_immediately() {
    let r = luau_returns(
        r#"local setfenv = setfenv
           local f
           f = function()
             local st = setfenv
             st(f, { v = 5 })
             return v
           end
           return f()"#,
    );
    assert_eq!(r[0], 5.0);
}

/// Stack levels count C frames: `pcall(setfenv, 2, t)` is called from `pcall`,
/// so level 2 is the main chunk, exactly like the reference interpreter.
#[test]
fn setfenv_levels_count_native_call_frames() {
    let r = luau_returns(
        r#"local pcall, setfenv = pcall, setfenv
           local ok = pcall(setfenv, 2, { q = 11 })
           return ok, q"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], 11.0);
}

/// A missing or nil target means level 1, the function calling `getfenv`.
#[test]
fn getfenv_defaults_to_the_calling_function() {
    let r = luau_returns(
        r#"local getfenv, setfenv = getfenv, setfenv
           local function f()
             local gf = getfenv
             local env = {}
             setfenv(1, env)
             return gf() == env, gf(nil) == env
           end
           return f()"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
}

/// C functions resolve globals against the thread environment; `setfenv` must
/// refuse them and invalid levels must not silently clamp.
#[test]
fn environment_errors_match_the_reference_contract() {
    let r = luau_returns(
        r#"local pcall, getfenv, setfenv, print = pcall, getfenv, setfenv, print
           return pcall(getfenv, -1) and true or false,
                  pcall(getfenv, 100) and true or false,
                  pcall(setfenv, print, {}) and true or false"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
}

// -- Lua 5.2+ `_ENV` -------------------------------------------------------

#[test]
fn env_local_redirects_free_names() {
    let r = returns(
        r#"local _ENV = { x = 41 }
           local function bump() x = x + 1 return x end
           return bump(), x, _ENV.x"#,
    );
    assert_eq!(r[0], 42);
    assert_eq!(r[1], 42);
    assert_eq!(r[2], 42);
}

#[test]
fn env_local_can_fall_back_to_the_globals() {
    let r = returns(
        r#"local _ENV = setmetatable({ x = 1 }, { __index = _G })
           return type(string), x, _ENV == _G"#,
    );
    assert_eq!(r[0], "table");
    assert_eq!(r[1], 1);
    assert_eq!(r[2], false);
}

#[test]
fn env_local_is_captured_by_nested_closures() {
    let r = returns(
        r#"local _ENV = { x = 7 }
           local function outer()
             local function inner() return x end
             return inner()
           end
           return outer()"#,
    );
    assert_eq!(r[0], 7);
}

#[test]
fn env_assignment_rebinds_the_shared_chunk_cell() {
    // Lua 5.4 oracle: a closure created before the assignment sees the new
    // table because both close over the same `_ENV` cell.
    let r = returns(
        r#"local function read() return x end
           _ENV = { x = 9 }
           return read(), _ENV.x"#,
    );
    assert_eq!(r[0], 9);
    assert_eq!(r[1], 9);
}

#[test]
fn a_local_env_shadows_the_chunk_cell() {
    let result = run(
        r#"local _ENV = { x = 1, print = print }
           do
             local _ENV = { x = 2, print = print }
             print(x)
           end
           return x"#,
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.output, vec!["2".to_string()]);
    assert_eq!(result.returned_json()[0], 1);
}

#[test]
fn env_read_is_the_active_environment() {
    let r = returns(
        r#"local f = load("return _ENV")
           return _ENV == _G, f() == _ENV, f() == _G"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    assert_eq!(r[2], true);
}

#[test]
fn a_free_env_field_write_lands_in_the_global_table() {
    let r = returns(r#"_ENV.baka_env_probe = 3 return baka_env_probe, _G.baka_env_probe"#);
    assert_eq!(r[0], 3);
    assert_eq!(r[1], 3);
}

#[test]
fn env_local_without_a_table_errors_on_use() {
    let result = run("local _ENV = nil\nreturn x");
    assert!(result.error.is_some(), "indexing a nil environment must raise");
}

#[test]
fn luau_treats_env_as_an_ordinary_local() {
    // Luau has no implicit `_ENV`: a local named `_ENV` does not redirect free
    // names (Luau 0.748 oracle: nil, 5).
    let r = luau_returns("local _ENV = { x = 5 }\nreturn x, _ENV.x");
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], 5.0);
}

/// `_ENV` is a genuine upvalue of a loaded chunk, not a per-call local:
/// rebinding it persists across calls and every closure the chunk returns
/// shares the same cell (Lua 5.4.6 oracle: 1, 2 and then 2, 2).
#[test]
fn a_loaded_chunk_env_upvalue_persists_across_calls() {
    let r = returns(
        r#"local f = load("_ENV = { x = (_ENV.x or 0) + 1 }; return _ENV.x")
           local a, b = f(), f()
           local g = load("_ENV = { x = (_ENV.x or 0) + 1 }; return function() return _ENV.x end")
           local h1, h2 = g(), g()
           return a, b, h1(), h2()"#,
    );
    assert_eq!(r[0], 1);
    assert_eq!(r[1], 2);
    assert_eq!(r[2], 2);
    assert_eq!(r[3], 2);
}

// ---------------------------------------------------------------------------
// Luau vector
// ---------------------------------------------------------------------------

// The expected strings below were captured from the reference `luau.exe`
// (Luau 0.6xx) by running the same expressions. The vector is a new Luau value
// type: `f32` components, `tostring` in `x, y, z` form, `type` returning
// "vector", and component names that are errors rather than nil fields.

#[test]
fn luau_vectors_are_single_precision_values() {
    let r = luau_returns(
        r#"local v = vector.create(1, 2, 3)
           return type(v), typeof(v), tostring(v),
                  tostring(vector.create(0.1, 1/3, 1e20)),
                  tostring(vector.create(-0.0, 0.0, -1.0)),
                  v.x, v.X, v.y, v.z,
                  vector.zero == vector.zero,
                  vector.zero == vector.create(0, 0, 0),
                  vector.one == vector.create(1, 1, 1)"#,
    );
    assert_eq!(r[0], "vector");
    assert_eq!(r[1], "vector");
    assert_eq!(r[2], "1, 2, 3");
    assert_eq!(
        r[3],
        "0.10000000149011612, 0.3333333432674408, 100000002004087730000"
    );
    assert_eq!(r[4], "-0, 0, -1");
    assert_eq!(r[5], 1.0);
    assert_eq!(r[6], 1.0);
    assert_eq!(r[7], 2.0);
    assert_eq!(r[8], 3.0);
    assert_eq!(r[9], true);
    assert_eq!(r[10], true);
    assert_eq!(r[11], true);
}

#[test]
fn luau_vector_arithmetic_is_component_wise() {
    let r = luau_returns(
        r#"local v = vector.create(1, 2, 3)
           return tostring(v * 2), tostring(2 * v), tostring(v / 2), tostring(2 / v),
                  tostring(v // 2), tostring(vector.create(-1, 1, 3) // 2),
                  tostring(vector.create(-1, 1, 3) // -2), tostring(-v),
                  tostring(v + vector.one), tostring(v - vector.one),
                  tostring(v // 0), tostring(0 / v),
                  tostring(v * vector.create(2, 3, 4)),
                  tostring(v / vector.create(2, 3, 4))"#,
    );
    assert_eq!(r[0], "2, 4, 6");
    assert_eq!(r[1], "2, 4, 6");
    assert_eq!(r[2], "0.5, 1, 1.5");
    assert_eq!(r[3], "2, 1, 0.6666666865348816");
    assert_eq!(r[4], "0, 1, 1");
    assert_eq!(r[5], "-1, 0, 1");
    assert_eq!(r[6], "0, -1, -2");
    assert_eq!(r[7], "-1, -2, -3");
    assert_eq!(r[8], "2, 3, 4");
    assert_eq!(r[9], "0, 1, 2");
    assert_eq!(r[10], "inf, inf, inf");
    assert_eq!(r[11], "0, 0, 0");
    assert_eq!(r[12], "2, 6, 12");
    assert_eq!(r[13], "0.5, 0.6666666865348816, 0.75");
}

#[test]
fn luau_vector_library_matches_the_reference() {
    let r = luau_returns(
        r#"return vector.magnitude(vector.create(1, 1, 1)),
                  vector.magnitude(vector.create(3, 4, 0)),
                  tostring(vector.normalize(vector.create(1, 1, 1))),
                  vector.dot(vector.create(1, 2, 3), vector.one),
                  tostring(vector.cross(vector.create(1, 2, 3), vector.one)),
                  vector.angle(vector.create(1, 0, 0), vector.create(0, 1, 0)),
                  vector.angle(vector.create(1, 0, 0), vector.create(0, 1, 0), vector.create(0, 0, 1)),
                  vector.angle(vector.create(1, 1, 1), vector.create(1, 2, 3)),
                  tostring(vector.floor(vector.create(1.5, -1.5, 2.9))),
                  tostring(vector.ceil(vector.create(1.5, -1.5, 2.9))),
                  tostring(vector.abs(vector.create(-1, 2, -3))),
                  tostring(vector.sign(vector.create(-2, 0, 3))),
                  tostring(vector.clamp(vector.create(-1, 0.5, 9), vector.zero, vector.one)),
                  tostring(vector.max(vector.create(1, 2, 3), vector.one)),
                  tostring(vector.min(vector.create(1, 2, 3), vector.one)),
                  tostring(vector.lerp(vector.zero, vector.one, 0.25)),
                  tostring(vector.normalize(vector.zero)),
                  tostring(vector.max(vector.create(0/0, 1, 1), vector.one)),
                  tostring(vector.min(vector.one, vector.create(0/0, 1, 1))),
                  tostring(vector.max(vector.create(-0.0, -0.0, 0.0), vector.create(0.0, -0.0, -0.0)))"#,
    );
    assert_eq!(r[0].as_f64().unwrap(), 1.7320507764816284);
    assert_eq!(r[1].as_f64().unwrap(), 5.0);
    assert_eq!(
        r[2],
        "0.5773502588272095, 0.5773502588272095, 0.5773502588272095"
    );
    assert_eq!(r[3].as_f64().unwrap(), 6.0);
    assert_eq!(r[4], "-1, 2, -1");
    assert_eq!(r[5].as_f64().unwrap(), std::f64::consts::FRAC_PI_2);
    assert_eq!(r[6].as_f64().unwrap(), std::f64::consts::FRAC_PI_2);
    assert_eq!(r[7].as_f64().unwrap(), 0.3875966866551806);
    assert_eq!(r[8], "1, -2, 2");
    assert_eq!(r[9], "2, -1, 3");
    assert_eq!(r[10], "1, 2, 3");
    assert_eq!(r[11], "-1, 0, 1");
    assert_eq!(r[12], "0, 0.5, 1");
    assert_eq!(r[13], "1, 2, 3");
    assert_eq!(r[14], "1, 1, 1");
    assert_eq!(r[15], "0.25, 0.25, 0.25");
    assert_eq!(r[16], "nan, nan, nan");
    // Luau's component `max`/`min` keep the first operand when the comparison
    // is false, so a NaN survives in the first position and is discarded in
    // the second; `-0` also wins over `+0` when it is the first operand.
    assert_eq!(r[17], "nan, 1, 1");
    assert_eq!(r[18], "1, 1, 1");
    assert_eq!(r[19], "-0, -0, 0");
}

#[test]
fn luau_vector_errors_match_the_reference() {
    let r = luau_returns(
        r#"local v = vector.create(1, 2, 3)
           local function e(f, ...)
             local ok, message = pcall(f, ...)
             return ok, message
           end
           local i1, m1 = e(function() return v.w end)
           local i2, m2 = e(function() return v[1] end)
           local i3, m3 = e(function() return v[true] end)
           local i4, m4 = e(function() v.x = 5 end)
           local i5, m5 = e(vector.create)
           local i6, m6 = e(vector.create, "x", 2, 3)
           local i7, m7 = e(vector.dot, v)
           local i8, m8 = e(vector.magnitude, 1)
           local i9, m9 = e(vector.clamp, v, vector.one, vector.zero)
           local i10, m10 = e(vector.angle, v, vector.one, 1)
           local i11, m11 = e(function() return #v end)
           local i12, m12 = e(function() return v < v end)
           local i13, m13 = e(function() return v() end)
           local i14, m14 = e(function() return v .. "!" end)
           local i15, m15 = e(function() return "!" .. v end)
           local i16, m16 = e(function() return v % 2 end)
           local i17, m17 = e(function() return v ^ 2 end)
           return i1, m1, i2, m2, i3, m3, i4, m4, i5, m5, i6, m6,
                  i7, m7, i8, m8, i9, m9, i10, m10, i11, m11, i12, m12,
                  i13, m13, i14, m14, i15, m15, i16, m16, i17, m17"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "attempt to index vector with 'w'");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "attempt to index vector with '1'");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "invalid argument #2 (string expected, got boolean)");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "attempt to index vector with 'x'");
    assert_eq!(r[8], false);
    assert_eq!(r[9], "missing argument #1 to 'create' (number expected)");
    assert_eq!(r[10], false);
    assert_eq!(
        r[11],
        "invalid argument #1 to 'create' (number expected, got string)"
    );
    assert_eq!(r[12], false);
    assert_eq!(r[13], "missing argument #2 to 'dot' (vector expected)");
    assert_eq!(r[14], false);
    assert_eq!(
        r[15],
        "invalid argument #1 to 'magnitude' (vector expected, got number)"
    );
    assert_eq!(r[16], false);
    assert_eq!(
        r[17],
        "invalid argument #3 to 'clamp' (max.x must be greater than or equal to min.x)"
    );
    assert_eq!(r[18], false);
    assert_eq!(
        r[19],
        "invalid argument #3 to 'angle' (vector expected, got number)"
    );
    assert_eq!(r[20], false);
    assert_eq!(r[21], "attempt to get length of a vector value");
    assert_eq!(r[22], false);
    assert_eq!(r[23], "attempt to compare vector < vector");
    assert_eq!(r[24], false);
    assert_eq!(r[25], "attempt to call a vector value");
    assert_eq!(r[26], false);
    assert_eq!(r[27], "attempt to concatenate vector with string");
    assert_eq!(r[28], false);
    assert_eq!(r[29], "attempt to concatenate string with vector");
    assert_eq!(r[30], false);
    assert_eq!(
        r[31],
        "attempt to perform arithmetic (mod) on vector and number"
    );
    assert_eq!(r[32], false);
    assert_eq!(
        r[33],
        "attempt to perform arithmetic (pow) on vector and number"
    );
}

#[test]
fn luau_vector_is_absent_from_the_lua_surface() {
    let r = lua_returns(r#"return type(vector)"#);
    assert_eq!(r[0], "nil");
}

#[test]
fn luau_vectors_are_value_keys_and_compare_components() {
    let r = luau_returns(
        r#"local a = vector.create(1, 2, 3)
           local b = vector.create(1, 2, 3)
           local nan = vector.create(0/0, 0, 0)
           local t = {}
           t[a] = "first"
           t[b] = "second"
           local z = {}
           z[vector.create(-0.0, 0.0, 0.0)] = 1
           local ok, message = pcall(function() t[nan] = 1 end)
           local key = next(t)
           return rawequal(a, b), a == b, table.find({a}, b), t[b],
                  z[vector.create(0.0, -0.0, -0.0)], nan == nan,
                  rawequal(nan, nan), ok, message, tostring(key)"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], true);
    // Luau has a single number type, so the literal `1` in the script is a
    // double while `table.find` produces an integer index; compare values.
    assert_eq!(r[2].as_f64().unwrap(), 1.0);
    assert_eq!(r[3], "second");
    assert_eq!(r[4].as_f64().unwrap(), 1.0);
    assert_eq!(r[5], false);
    assert_eq!(r[6], false);
    assert_eq!(r[7], false);
    assert_eq!(r[8], "table index is NaN");
    assert_eq!(r[9], "1, 2, 3");
}

#[test]
fn lua_index_errors_name_the_origin() {
    let r = returns(
        r#"local t
           local u = {}
           local function e(f) local ok, message = pcall(f) return ok, message end
           local i1, m1 = e(function() return t.x end)
           local i2, m2 = e(function() return u.a.b end)
           local i3, m3 = e(function() return u[1].b end)
           local i4, m4 = e(function() return _G.missing.field end)
           return i1, m1, i2, m2, i3, m3, i4, m4"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "attempt to index a nil value (upvalue 't')");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "attempt to index a nil value (field 'a')");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "attempt to index a nil value (field 'integer index')");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "attempt to index a nil value (field 'missing')");
}

#[test]
fn luau_index_errors_name_the_key() {
    let r = luau_returns(
        r#"local t
           local function e(f) local ok, message = pcall(f) return ok, message end
           local i1, m1 = e(function() return t.x end)
           local i2, m2 = e(function() return t[1] end)
           local i3, m3 = e(function() return t[true] end)
           local i4, m4 = e(function() return t:m() end)
           local n = 5
           local i5, m5 = e(function() return n.x end)
           return i1, m1, i2, m2, i3, m3, i4, m4, i5, m5"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "attempt to index nil with 'x'");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "attempt to index nil with number");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "attempt to index nil with boolean");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "attempt to index nil with 'm'");
    assert_eq!(r[8], false);
    assert_eq!(r[9], "attempt to index number with 'x'");
}

#[test]
fn runtime_errors_report_the_failing_column() {
    let result = run("local t\nreturn t.x\n");
    let error = result.error.expect("the run must fail");
    assert_eq!(error.line, 2);
    assert!(error.column > 0, "expected a column, got {error:?}");
    assert_eq!(error.message, "attempt to index a nil value (local 't')");
    assert!(!error.traceback.is_empty());
}

#[test]
fn debug_upvalues_expose_and_mutate_the_captured_cell() {
    let r = lua_returns(
        r#"local x = 10
           local function g() return x end
           local function h() return x end
           local name, value = debug.getupvalue(g, 1)
           local missing = select('#', debug.getupvalue(g, 2))
           local c_missing = select('#', debug.getupvalue(print, 1))
           local id_shared = debug.upvalueid(g, 1) == debug.upvalueid(h, 1)
           local id_other = debug.upvalueid(g, 1) == debug.upvalueid(function() return name end, 1)
           local before = g()
           local setname = debug.setupvalue(h, 1, 99)
           local after = g()
           local ids = {}
           ids[debug.upvalueid(g, 1)] = "cell"
           local keyed = ids[debug.upvalueid(h, 1)]
           local ok_join = pcall(debug.upvaluejoin, g, 1, function() return 7 end, 1)
           return name, value, missing, c_missing, id_shared, id_other, before,
                  setname, after, keyed, ok_join, type(debug.upvalueid(g, 1))"#,
    );
    assert_eq!(r[0], "x");
    assert_eq!(r[1], 10);
    assert_eq!(r[2], 0);
    assert_eq!(r[3], 0);
    assert_eq!(r[4], true);
    assert_eq!(r[5], false);
    assert_eq!(r[6], 10);
    assert_eq!(r[7], "x");
    assert_eq!(r[8], 99);
    assert_eq!(r[9], "cell");
    assert_eq!(r[10], false);
    assert_eq!(r[11], "userdata");
}

#[test]
fn debug_upvaluejoin_shares_the_cell() {
    let r = lua_returns(
        r#"local a, b = 1, 2
           local function f() return a end
           local function g() return b end
           debug.upvaluejoin(f, 1, g, 1)
           local first = f()
           local name = debug.getupvalue(f, 1)
           local same = debug.upvalueid(f, 1) == debug.upvalueid(g, 1)
           b = 42
           return first, name, same, f()"#,
    );
    assert_eq!(r[0], 2);
    assert_eq!(r[1], "a");
    assert_eq!(r[2], true);
    assert_eq!(r[3], 42);
}

#[test]
fn debug_upvalue_errors_match_the_reference() {
    let r = lua_returns(
        r#"local function e(...) local ok, message = pcall(...) return ok, message end
           local function f() return 1 end
           local x = 1
           local function g() return x end
           local a, b = e(debug.getupvalue, 1, 1)
           local c, d = e(debug.getupvalue, f)
           local i, j = e(debug.setupvalue, f, 1)
           local k, l = e(debug.upvaluejoin, f, 1, f, 2)
           local m, n = e(debug.upvaluejoin, g, 1, g, 2)
           local invalid = debug.upvalueid(g, 2)
           local o = select('#', invalid)
           return a, b, c, d, i, j, k, l, m, n, o, type(invalid)"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], "bad argument #1 to 'debug.getupvalue' (function expected, got number)");
    assert_eq!(r[2], false);
    assert_eq!(r[3], "bad argument #2 to 'debug.getupvalue' (number expected, got no value)");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "bad argument #3 to 'debug.setupvalue' (value expected)");
    assert_eq!(r[6], false);
    assert_eq!(r[7], "bad argument #2 to 'debug.upvaluejoin' (invalid upvalue index)");
    assert_eq!(r[8], false);
    assert_eq!(r[9], "bad argument #4 to 'debug.upvaluejoin' (invalid upvalue index)");
    assert_eq!(r[10], 1);
    assert_eq!(r[11], "nil");
}

#[test]
fn luau_has_no_upvalue_introspection() {
    let r = luau_returns("return type(debug.getupvalue), type(debug.setupvalue), type(debug.upvalueid), type(debug.upvaluejoin)");
    assert_eq!(r[0], "nil");
    assert_eq!(r[1], "nil");
    assert_eq!(r[2], "nil");
    assert_eq!(r[3], "nil");
}

#[test]
fn trace_names_a_global_read_through_a_captured_environment() {
    // A VM resolves globals through a table captured from getfenv, so the read
    // is an ordinary index at the MIR level. The runtime log must still name it.
    let config = RuntimeConfig {
        trace: baka_runtime::TraceLevel::Full,
        ..Default::default()
    };
    let result = execute(
        "local env = getfenv()\nreturn env.math.pi",
        &config,
    )
    .expect("parse");
    assert!(result.error.is_none(), "unexpected error: {:?}", result.error);
    assert!(
        result
            .trace
            .events
            .iter()
            .any(|event| event.kind == baka_runtime::TraceKind::GlobalRead
                && event.detail == "math"),
        "no global read for math: {:?}",
        result.trace.events
    );
}

#[test]
fn trace_names_the_nil_read_that_a_failed_index_came_from() {
    // A copied environment table is ordinary data at the MIR level, so only the
    // nil-producing read can name the key a VM tried to index next.
    let config = RuntimeConfig {
        trace: baka_runtime::TraceLevel::Full,
        ..Default::default()
    };
    let result = execute_as(
        "local env = { known = {} }\nlocal class = env['AbsentClass']\nreturn class.new",
        Language::Luau,
        &config,
    )
    .expect("parse");
    assert!(result.error.is_some(), "expected an index error");
    let events: Vec<_> = result.trace.events.iter().collect();
    assert!(
        events.iter().any(|event| event.kind == baka_runtime::TraceKind::TableRead
            && event.detail == "'AbsentClass' -> nil"),
        "no nil read for the absent class: {events:?}"
    );
    let last = events.last().expect("trace event");
    assert_eq!(last.kind, baka_runtime::TraceKind::Error);
    assert_eq!(last.detail, "attempt to index nil with 'new'");
}

#[test]
fn luau_prints_an_exact_shortest_decimal_tie_toward_even() {
    // 8.1240386962890625 sits exactly halfway between the two 16-digit
    // decimals. Luau's Schubfach prints the even one; Rust's Display rounds the
    // tie away from zero, which used to leak into tostring and print.
    assert_eq!(
        luau_returns("return tostring(8.1240386962890625)")[0].as_str(),
        Some("8.124038696289062")
    );
    // The f32 magnitude of (4, -1, -7) is exactly that value, so the vector
    // library exposes the same tie.
    assert_eq!(
        luau_returns("return tostring(vector.magnitude(vector.create(4, -1, -7)))")[0].as_str(),
        Some("8.124038696289062")
    );
    // A non-tie value keeps the shortest form.
    assert_eq!(
        luau_returns("return tostring(0.1 + 0.2)")[0].as_str(),
        Some("0.30000000000000004")
    );
}

#[test]
fn constructors_assign_fields_in_the_dialect_order() {
    // Verified against Lua 5.4.5 and Luau 0.749. PUC Lua buffers the list
    // fields and flushes a batch after the keyed field that follows, so a list
    // field written before a colliding key still wins; Luau stores in source
    // order, so the later keyed field wins.
    let source = r#"local a = { 10, [1] = 20 }
local b = { [1] = 20, 10 }
local c = { [1] = 20, [1] = 30 }
local d = { 5, [1] = nil }
local e = { nil, [1] = 5 }
return d[1], e[1], a[1], b[1], c[1]"#;
    let lua = lua_returns(source);
    assert_eq!(lua[0].as_i64(), Some(5), "lua d: {lua:?}");
    assert_eq!(lua[1], serde_json::Value::Null, "lua e: {lua:?}");
    assert_eq!(lua[2].as_i64(), Some(10), "lua a: {lua:?}");
    assert_eq!(lua[3].as_i64(), Some(10), "lua b: {lua:?}");
    assert_eq!(lua[4].as_i64(), Some(30), "lua c: {lua:?}");

    // Luau has one number type, so every returned number is a float.
    let luau = luau_returns(source);
    assert_eq!(luau[0], serde_json::Value::Null, "luau d: {luau:?}");
    assert_eq!(luau[1].as_f64(), Some(5.0), "luau e: {luau:?}");
    assert_eq!(luau[2].as_f64(), Some(20.0), "luau a: {luau:?}");
    assert_eq!(luau[3].as_f64(), Some(10.0), "luau b: {luau:?}");
    assert_eq!(luau[4].as_f64(), Some(30.0), "luau c: {luau:?}");

    // PUC Lua flushes a full batch of 50 list fields before the following
    // field, so the boundary sits between 49 and 50. Luau has no batch.
    let list = |n: usize| (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    let boundary =
        |n: usize| format!("local t = {{ {}, [1] = 99 }} return t[1]", list(n));
    assert_eq!(lua_returns(&boundary(49))[0].as_i64(), Some(1));
    assert_eq!(lua_returns(&boundary(50))[0].as_i64(), Some(99));
    assert_eq!(lua_returns(&boundary(51))[0].as_i64(), Some(99));
    assert_eq!(luau_returns(&boundary(49))[0].as_f64(), Some(99.0));
    assert_eq!(luau_returns(&boundary(50))[0].as_f64(), Some(99.0));
}

#[test]
fn a_nil_constructor_field_removes_the_key_it_names() {
    // A keyed nil field is a store of nil, not an absent field: it removes an
    // earlier keyed value. The list flush order decides whether a list field
    // wins over it, which the dialect-order test covers.
    let source = "local t = { [1] = 5, [1] = nil } return type(t[1])";
    assert_eq!(lua_returns(source)[0].as_str(), Some("nil"));
    assert_eq!(luau_returns(source)[0].as_str(), Some("nil"));
}

#[test]
fn luau_arg_checks_report_a_missing_argument() {
    let r = luau_returns(
        r#"return select(2, pcall(type)),
                  select(2, pcall(select)),
                  select(2, pcall(rawlen, 1)),
                  select(2, pcall(getmetatable)),
                  select(2, pcall(assert))"#,
    );
    assert_eq!(r[0], "missing argument #1");
    assert_eq!(r[1], "missing argument #1 to 'select' (number expected)");
    assert_eq!(r[2], "invalid argument #1 to 'rawlen' (table or string expected)");
    assert_eq!(r[3], "missing argument #1");
    assert_eq!(r[4], "missing argument #1");
}

#[test]
fn luau_buffer_checks_name_the_library_function() {
    let r = luau_returns(
        r#"local b = buffer.create(4)
           return select(2, pcall(buffer.readu8, b)),
                  select(2, pcall(buffer.readu8, b, nil)),
                  select(2, pcall(buffer.fill, b, 0)),
                  select(2, pcall(buffer.writestring, b, 0)),
                  select(2, pcall(buffer.create, -1))"#,
    );
    assert_eq!(r[0], "missing argument #2 to 'readu8' (number expected)");
    assert_eq!(r[1], "invalid argument #2 to 'readu8' (number expected, got nil)");
    assert_eq!(r[2], "missing argument #3 to 'fill' (number expected)");
    assert_eq!(r[3], "missing argument #3 to 'writestring' (string expected)");
    assert_eq!(r[4], "invalid argument #1 to 'create' (size)");
}

#[test]
fn a_frozen_table_refuses_every_write_path() {
    let r = luau_returns(
        r#"local t = table.freeze({ 1 })
           local again = select(1, pcall(table.freeze, t))
           local meta = select(1, pcall(setmetatable, t, {}))
           local cleared = select(1, pcall(setmetatable, t, nil))
           local raw = select(1, pcall(rawset, t, 1, 2))
           return again, meta, cleared, raw, table.isfrozen(t), t[1]"#,
    );
    assert_eq!(r[0], false);
    assert_eq!(r[1], false);
    assert_eq!(r[2], false);
    assert_eq!(r[3], false);
    assert_eq!(r[4], true);
    assert_eq!(r[5], 1.0);
}

#[test]
fn a_clone_of_a_frozen_table_is_writable() {
    let r = luau_returns(
        r#"local frozen = table.freeze({ 1, 2 })
           local clone = table.clone(frozen)
           clone[3] = 3
           return table.isfrozen(frozen), table.isfrozen(clone), #clone, clone[3]"#,
    );
    assert_eq!(r[0], true);
    assert_eq!(r[1], false);
    assert_eq!(r[2], 3.0);
    assert_eq!(r[3], 3.0);
}

#[test]
fn a_luau_sandbox_freezes_its_library_tables() {
    let source = r#"local names = {
             "string", "table", "math", "os", "coroutine",
             "utf8", "debug", "bit32", "buffer", "vector",
           }
           local open = {}
           for _, name in ipairs(names) do
             if not table.isfrozen(_G[name]) then open[#open + 1] = name end
           end
           return table.concat(open, ","), table.isfrozen(getmetatable(""))"#;
    let result = execute_as(source, Language::Luau, &RuntimeConfig::default()).expect("parse");
    assert!(result.error.is_none(), "{:?}", result.error);
    let r = result.returned_json();
    assert_eq!(r[0], "");
    assert_eq!(r[1], true);
}

#[test]
fn a_lua_library_table_stays_writable() {
    let result = execute_as(
        r#"string.custom = 1
           return string.custom, type(string.custom)"#,
        Language::Lua,
        &RuntimeConfig::default(),
    )
    .expect("parse");
    assert!(result.error.is_none(), "{:?}", result.error);
    let r = result.returned_json();
    assert_eq!(r[0], 1);
    assert_eq!(r[1], "number");
}

#[test]
fn luau_number_text_uses_the_c_grammar() {
    let r = luau_returns(
        r#"return tonumber("nan") ~= tonumber("nan"),
                  tonumber("inf") == math.huge,
                  tonumber("infinity") == math.huge,
                  tonumber("-0", 10) == 0 and 1 / tonumber("-0", 10) == -math.huge,
                  tonumber("0x1p4") == 16,
                  tonumber("0x10", 10) == 16,
                  tonumber("10.5", 10) == 10.5,
                  tonumber("1e3") == 1000,
                  tonumber(10, 2) == 2,
                  tonumber(-10, 2) > 1e19,
                  tonumber("FFFFFFFFFFFFFFFF", 16) > 1e19,
                  tonumber("0x10", 16) == 16,
                  tonumber("0x", 10) == nil,
                  tonumber("1_0") == nil,
                  tonumber(" 10 ", 10) == 10,
                  tonumber("nan(1)") ~= tonumber("nan(1)")"#,
    );
    for (index, value) in r.iter().enumerate() {
        assert_eq!(*value, true, "case {index}");
    }
}

#[test]
fn lua_number_text_keeps_the_lua_grammar() {
    let r = lua_returns(
        r#"return tonumber("nan"), tonumber("inf"), tonumber("1e3"),
                  tonumber("0xFFFFFFFFFFFFFFFF"), tonumber("10", 2),
                  pcall(tonumber, {}, 2)"#,
    );
    assert_eq!(r[0], serde_json::Value::Null);
    assert_eq!(r[1], serde_json::Value::Null);
    assert_eq!(r[2], 1000.0);
    assert_eq!(r[3], -1i64);
    assert_eq!(r[4], 2i64);
    assert_eq!(r[5], false);
    assert_eq!(r[6], "bad argument #1 to 'tonumber' (string expected, got table)");
}

#[test]
fn luau_argument_errors_use_the_reference_wording() {
    let r = luau_returns(
        r#"return select(2, pcall(tonumber, {}, 2)),
                  select(2, pcall(tonumber, "10", 99)),
                  select(2, pcall(select, 0, "x")),
                  select(2, pcall(rawlen, nil)),
                  select(2, pcall(setfenv, print, 1)),
                  select(2, pcall(table.freeze, table.freeze({}))),
                  select(1, pcall(rawset, table.freeze({}), nil, 1))"#,
    );
    assert_eq!(r[0], "invalid argument #1 to 'tonumber' (string expected, got table)");
    assert_eq!(r[1], "invalid argument #2 to 'tonumber' (base out of range)");
    assert_eq!(r[2], "invalid argument #1 to 'select' (index out of range)");
    assert_eq!(r[3], "invalid argument #1 to 'rawlen' (table or string expected)");
    assert_eq!(r[4], "invalid argument #2 to 'setfenv' (table expected, got number)");
    assert_eq!(r[5], "invalid argument #1 to 'freeze' (table is already frozen)");
    assert_eq!(r[6], false);
}

#[test]
fn luau_rawset_and_rawlen_report_the_reference_wording() {
    let r = luau_returns(
        r#"return select(2, pcall(rawset)),
                  select(2, pcall(rawset, {})),
                  select(2, pcall(rawset, {}, "x")),
                  select(2, pcall(setmetatable)),
                  select(2, pcall(setmetatable, {})),
                  select(2, pcall(rawlen))"#,
    );
    assert_eq!(r[0], "missing argument #1 to 'rawset' (table expected)");
    assert_eq!(r[1], "missing argument #2");
    assert_eq!(r[2], "missing argument #3");
    assert_eq!(r[3], "missing argument #1 to 'setmetatable' (table expected)");
    assert_eq!(r[4], "missing argument #2 to 'setmetatable' (nil or table expected)");
    assert_eq!(r[5], "invalid argument #1 to 'rawlen' (table or string expected)");
}

#[test]
fn lua_argument_errors_keep_the_lua_wording() {
    let r = lua_returns(
        r#"return select(2, pcall(rawset, {})),
                  select(2, pcall(rawset, {}, "x")),
                  select(2, pcall(rawlen)),
                  select(2, pcall(setmetatable)),
                  select(2, pcall(select)),
                  select(2, pcall(type))"#,
    );
    assert_eq!(r[0], "bad argument #2 to 'rawset' (value expected)");
    assert_eq!(r[1], "bad argument #3 to 'rawset' (value expected)");
    assert_eq!(r[2], "bad argument #1 to 'rawlen' (table or string expected, got no value)");
    assert_eq!(r[3], "bad argument #1 to 'setmetatable' (table expected, got no value)");
    assert_eq!(r[4], "bad argument #1 to 'select' (number expected, got no value)");
    assert_eq!(r[5], "bad argument #1 to 'type' (value expected)");
}

#[test]
fn a_protected_metatable_blocks_freeze_and_clone() {
    let r = luau_returns(
        r#"local t = setmetatable({}, { __metatable = "locked" })
           return select(2, pcall(table.freeze, t)),
                  select(2, pcall(table.clone, t)),
                  select(2, pcall(setmetatable, t, nil)),
                  select(2, pcall(setmetatable, t, {})),
                  table.isfrozen(t), getmetatable(t), t.__metatable"#,
    );
    assert_eq!(
        r[0],
        "invalid argument #1 to 'freeze' (table has a protected metatable)"
    );
    assert_eq!(
        r[1],
        "invalid argument #1 to 'clone' (table has a protected metatable)"
    );
    assert_eq!(r[2], "cannot change a protected metatable");
    assert_eq!(r[3], "cannot change a protected metatable");
    assert_eq!(r[4], false);
    assert_eq!(r[5], "locked");
    assert_eq!(r[6], serde_json::Value::Null);
}

#[test]
fn hex_float_tonumber_follows_the_reference_conversion() {
    let r = lua_returns(
        r#"return tonumber("0x2p-1075"),
                  tonumber("0x1p-1074"),
                  tonumber("0x1p-1075"),
                  tonumber("0x1.0000000000001p-1075"),
                  tonumber("0x1000000000000080000000000000000001p0")"#,
    );
    assert_eq!(r[0], f64::from_bits(1));
    assert_eq!(r[1], f64::from_bits(1));
    assert_eq!(r[2], 0.0);
    // Half a quantum plus the smallest possible bit rounds up.
    assert_eq!(r[3], f64::from_bits(1));
    // Lua 5.4 converts at most 30 significant digits and scales once, so the
    // 34-digit tail is not part of the result: the value is 2^132, while the
    // correctly rounded literal would be 2^132 + 2^80. The sandbox is the
    // verifier's oracle and must agree with the reference, not with a
    // perfect conversion.
    assert_eq!(r[4], f64::from_bits(0x4830_0000_0000_0000));
}

#[test]
fn lua_math_log_base_two_matches_the_reference_expression() {
    // `luaconf.h` defines LUA_USE_C89 on Windows, so Lua 5.4 computes a
    // base-2 logarithm as log(x)/log(2); that is one ulp below `log2(10)` and
    // the difference is observable.
    let r = lua_returns(
        r#"return math.log(10, 2),
                  math.log(3, 2),
                  math.log(10, 2) == math.log(10) / math.log(2)"#,
    );
    #[cfg(windows)]
    {
        assert_eq!(r[0], f64::from_bits(0x400a_934f_0979_a372));
        assert_eq!(r[1], f64::from_bits(0x3ff9_5c01_a39f_bd69));
    }
    #[cfg(not(windows))]
    {
        // The non-Windows reference keeps Lua's log2 shortcut.
        assert_eq!(r[0], 10f64.log2());
        assert_eq!(r[1], 3f64.log2());
    }
    assert_eq!(r[2], true);
}

#[test]
fn luau_math_log_keeps_the_log2_shortcut() {
    // Luau does not inherit PUC Lua's Windows C89 configuration, so it keeps
    // the `log2` shortcut for base two on every platform. The oracle prints
    // log2(10) where the Lua-dialect sandbox prints log(10)/log(2).
    let r = luau_returns(
        r#"return math.log(10, 2),
                  math.log(3, 2),
                  math.log(1000, 10),
                  math.log(10, 2) == math.log(10) / math.log(2)"#,
    );
    assert_eq!(r[0], 10f64.log2());
    assert_eq!(r[1], 3f64.log2());
    // Both references take the `log10` shortcut for base ten.
    assert_eq!(r[2], 1000f64.log10());
    assert_eq!(r[3], false);
}

#[test]
fn lua_nan_text_and_formatting_match_the_host_c_library() {
    let r = lua_returns(
        r#"local neg = 0/0
           local pos = string.unpack("d", string.pack("I8", 0x7FF8000000000000))
           local snan = string.unpack("d", string.pack("I8", 0x7FF0000000000001))
           return tostring(neg), tostring(pos), tostring(snan),
                  string.format("%f", neg), string.format("%+ f", pos),
                  string.format("%E", neg), string.format("%G", snan),
                  string.format("%A", neg), string.format("%A", math.huge)"#,
    );
    #[cfg(windows)]
    {
        // The UCRT names the indefinite NaN and a signaling NaN; the sign bit
        // is the one the division produced.
        assert_eq!(r[0], "-nan(ind)");
        assert_eq!(r[1], "nan");
        assert_eq!(r[2], "nan(snan)");
        assert_eq!(r[3], "-nan(ind)");
        assert_eq!(r[4], "+nan");
        assert_eq!(r[5], "-NAN(IND)");
        assert_eq!(r[6], "NAN(SNAN)");
        assert_eq!(r[7], "-NAN(IND)");
        assert_eq!(r[8], "INF");
    }
    #[cfg(not(windows))]
    {
        // A C99 library prints only the sign and `nan`.
        assert_eq!(r[1], "nan");
        assert_eq!(r[3], "-nan");
        assert_eq!(r[4], "+nan");
        assert_eq!(r[5], "-NAN");
        assert_eq!(r[6], "NAN");
        let neg = r[0].as_str().expect("text");
        assert!(neg == "-nan" || neg == "nan", "{neg}");
        let snan = r[2].as_str().expect("text");
        assert!(snan == "-nan" || snan == "nan", "{snan}");
        let neg_upper = r[7].as_str().expect("text");
        assert!(neg_upper == "-NAN" || neg_upper == "NAN", "{neg_upper}");
        assert_eq!(r[8], "INF");
    }
}

#[test]
fn string_format_pads_non_finite_values_with_spaces() {
    let r = lua_returns(
        r#"return string.format("%010f", math.huge),
                  string.format("%+010f", -math.huge),
                  string.format("%010g", math.huge),
                  string.format("%010e", -math.huge),
                  string.format("%010f", 0/0)"#,
    );
    assert_eq!(r[0], "       inf");
    assert_eq!(r[1], "      -inf");
    assert_eq!(r[2], "       inf");
    assert_eq!(r[3], "      -inf");
    // C ignores the zero flag for infinity and NaN, so the NaN is space padded
    // too; its spelling only changes the text.
    let nan = r[4].as_str().expect("text");
    assert_eq!(nan.len(), 10);
    assert!(nan.starts_with(' '), "{nan}");
}

#[test]
fn luau_tonumber_rounds_a_hexadecimal_float_once() {
    let r = luau_returns(
        r#"return tonumber("0x1000000000000080000000000000000001p0"),
                  tonumber("0x2p-1075"),
                  tonumber("0x1p-1075")"#,
    );
    // The correctly rounded value keeps the bit Lua's `lua_strx2number`
    // drops; the two dialects deliberately differ here.
    assert_eq!(r[0], f64::from_bits(0x4830_0000_0000_0001));
    assert_eq!(r[1], f64::from_bits(1));
    assert_eq!(r[2], 0.0);
}

#[test]
fn luau_format_pads_non_finite_values_with_spaces() {
    let r = luau_returns(
        r#"return tostring(0/0), string.format("%010f", 0/0),
                  string.format("%f", math.huge), string.format("%010f", math.huge)"#,
    );
    assert_eq!(r[0], "nan");
    let nan = r[1].as_str().expect("text");
    assert_eq!(nan.len(), 10);
    assert!(nan.starts_with(' '), "{nan}");
    assert_eq!(r[2], "inf");
    assert_eq!(r[3], "       inf");
}

#[test]
fn print_and_io_write_interleave_into_exact_stdout_bytes() {
    let result = run("print(\"x\")\nio.write(\"y\")\nprint(\"z\")");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.stdout, b"x\nyz\n");
    assert_eq!(result.output, vec!["x".to_string(), "yz".to_string()]);
}

#[test]
fn io_write_uses_the_reference_number_text() {
    let result = run("io.write(1, \"|\", 2.0, \"|\", 3.5, \"|\", 2^63)");
    assert!(result.error.is_none(), "{:?}", result.error);
    // Integers print as integers, floats use %.14g without tostring's .0.
    assert_eq!(result.stdout, b"1|2|3.5|9.2233720368548e+18");
}

#[test]
fn io_write_rejects_a_non_string_after_writing_earlier_arguments() {
    let result = run(r#"local ok, err = pcall(io.write, "a", {})
return ok, err"#);
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(
        values[1],
        "bad argument #2 to 'io.write' (string expected, got table)"
    );
    assert_eq!(result.stdout, b"a");
}

#[test]
fn io_stdout_is_a_stable_userdata_with_file_methods() {
    let result = run(
        r#"local same = io.write("") == io.stdout
local kind = type(io.stdout)
local written = io.stdout:write("x")
local flushed = io.stdout:flush()
return same, kind, written == io.stdout, flushed, io.write() == io.stdout"#,
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(values[0], true);
    assert_eq!(values[1], "userdata");
    assert_eq!(values[2], true);
    assert_eq!(values[3], true);
    assert_eq!(values[4], true);
    assert_eq!(result.stdout, b"x");
}

#[test]
fn print_with_no_arguments_writes_one_newline() {
    let result = run("print()");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.stdout, b"\n");
    assert_eq!(result.output, vec![String::new()]);
}

#[test]
fn file_write_argument_errors_skip_the_receiver() {
    // A method call drops the receiver from the reported argument number, so
    // the first data argument is #1 and the function is named without io.
    let result = run(
        r#"local ok, err = pcall(function() io.stdout:write({}) end)
return ok, err"#,
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(values[0], false);
    assert_eq!(
        values[1],
        "bad argument #1 to 'write' (string expected, got table)"
    );
    assert_eq!(result.stdout, b"");
}

#[test]
fn a_closed_stdout_file_refuses_further_writes() {
    let result = run(
        r#"local closed = io.stdout:close()
local ok, err = pcall(io.stdout.write, io.stdout, "x")
return closed, ok, err"#,
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let values = result.returned_json();
    assert_eq!(values[0], true);
    assert_eq!(values[1], false);
    assert_eq!(values[2], "attempt to use a closed file");
    assert_eq!(result.stdout, b"");
}
