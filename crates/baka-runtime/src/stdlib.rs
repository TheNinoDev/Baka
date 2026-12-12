//! Standard library for the analysis runtime.
//!
//! Semantics follow Lua 5.4 with Luau extensions where the language is Luau.
//! Host I/O, process control and dynamic code loading are intentionally absent:
//! functions that would touch the host return a descriptive unsupported error
//! and are recorded in the trace instead of being silently stubbed.

use crate::chunkid::chunk_id;
use crate::error::*;
use crate::pattern;
use crate::rng::Rng;
use crate::trace::TraceKind;
use crate::value::*;
use crate::interp::{CallInfo, CoroExit, Interp};
use baka_parser::Language;
use std::cell::RefCell;
use std::rc::Rc;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

/// How Lua names an argument in a `bad argument #n` message: an absent
/// argument is "no value", a present one is its type name.
fn arg_description(args: &[Value], i: usize) -> String {
    match args.get(i) {
        None => "no value".to_string(),
        Some(v) => v.type_name().to_string(),
    }
}

/// Error for a required numeric argument that was never passed.
///
/// Lua reports "got no value", Luau reports a missing argument; neither may be
/// confused with an explicit nil.
fn number_argument_error(luau: bool, fname: &str, arg: usize) -> Flow {
    if luau {
        lua_err(format!("missing argument #{arg} to '{fname}' (number expected)"))
    } else {
        lua_err(format!(
            "bad argument #{arg} to '{fname}' (number expected, got no value)"
        ))
    }
}

fn arg_str(args: &[Value], i: usize, fname: &str) -> LuaResult<Rc<[u8]>> {
    expect_string(&arg(args, i), fname, i + 1)
}

fn arg_num(args: &[Value], i: usize, fname: &str) -> LuaResult<f64> {
    expect_number(&arg(args, i), fname, i + 1)
}

fn arg_int(interp: &Interp<'_>, args: &[Value], i: usize, fname: &str) -> LuaResult<i64> {
    match args.get(i) {
        Some(v) => interp.check_int(v, fname, i + 1),
        // An absent argument is not an explicit nil: Lua reports "got no
        // value", Luau reports a missing argument.
        None if interp.luau => Err(lua_err(format!(
            "missing argument #{} to '{fname}' (number expected)",
            i + 1
        ))),
        None => Err(lua_err(format!(
            "bad argument #{} to '{fname}' (number expected, got no value)",
            i + 1
        ))),
    }
}

fn arg_table(args: &[Value], i: usize, fname: &str) -> LuaResult<TableRef> {
    expect_table(&arg(args, i), fname, i + 1)
}

fn opt_int(interp: &Interp<'_>, args: &[Value], i: usize, fname: &str, default: i64) -> LuaResult<i64> {
    match args.get(i) {
        None | Some(Value::Nil) => Ok(default),
        Some(v) => interp.check_int(v, fname, i + 1),
    }
}

fn one(v: Value) -> LuaResult<Vec<Value>> {
    Ok(vec![v])
}

pub fn install(interp: &mut Interp) {
    interp.register("print", l_print);
    interp.register("warn", l_warn);
    interp.register("type", l_type);
    interp.register("tostring", l_tostring);
    interp.register("tonumber", l_tonumber);
    interp.register("ipairs", l_ipairs);
    interp.register("pairs", l_pairs);
    interp.register("next", l_next);
    interp.register("select", l_select);
    interp.register("rawget", l_rawget);
    interp.register("rawset", l_rawset);
    interp.register("rawequal", l_rawequal);
    interp.register("rawlen", l_rawlen);
    interp.register("setmetatable", l_setmetatable);
    interp.register("getmetatable", l_getmetatable);
    interp.register("assert", l_assert);
    interp.register("error", l_error);
    interp.register("pcall", l_pcall);
    interp.register("xpcall", l_xpcall);
    interp.register("unpack", l_unpack);
    interp.register("collectgarbage", l_collectgarbage);
    interp.register("require", l_require);
    interp.register("getfenv", l_getfenv);
    interp.register("setfenv", l_setfenv);
    interp.register("load", l_load);
    interp.register("loadstring", l_loadstring);
    interp.register("loadfile", l_loadfile);
    interp.register("dofile", l_dofile);
    interp.register("newproxy", l_newproxy);
    interp.set_global("_VERSION", Value::from_str("Lua 5.4"));
    interp.set_global("_G", Value::Table(interp.globals.clone()));

    let string_lib = interp.string_library();
    interp.register_in(&string_lib, "len", s_len);
    interp.register_in(&string_lib, "sub", s_sub);
    interp.register_in(&string_lib, "upper", s_upper);
    interp.register_in(&string_lib, "lower", s_lower);
    interp.register_in(&string_lib, "rep", s_rep);
    interp.register_in(&string_lib, "reverse", s_reverse);
    interp.register_in(&string_lib, "byte", s_byte);
    interp.register_in(&string_lib, "char", s_char);
    interp.register_in(&string_lib, "format", s_format);
    interp.register_in(&string_lib, "find", s_find);
    interp.register_in(&string_lib, "match", s_match);
    interp.register_in(&string_lib, "gmatch", s_gmatch);
    interp.register_in(&string_lib, "gsub", s_gsub);
    interp.register_in(&string_lib, "split", s_split);
    interp.register_in(&string_lib, "pack", crate::pack::s_pack);
    interp.register_in(&string_lib, "unpack", crate::pack::s_unpack);
    interp.register_in(&string_lib, "packsize", crate::pack::s_packsize);
    interp.register_in(&string_lib, "dump", s_dump);
    let buffer_lib = interp.table_ref(vec![]);
    for (name, f) in [
        ("create", crate::buffer::b_create as fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>),
        ("fromstring", crate::buffer::b_fromstring),
        ("tostring", crate::buffer::b_tostring),
        ("len", crate::buffer::b_len),
        ("copy", crate::buffer::b_copy),
        ("fill", crate::buffer::b_fill),
        ("readstring", crate::buffer::b_readstring),
        ("writestring", crate::buffer::b_writestring),
        ("readbits", crate::buffer::b_readbits),
        ("writebits", crate::buffer::b_writebits),
        ("readi8", crate::buffer::b_readi8),
        ("readu8", crate::buffer::b_readu8),
        ("readi16", crate::buffer::b_readi16),
        ("readu16", crate::buffer::b_readu16),
        ("readi32", crate::buffer::b_readi32),
        ("readu32", crate::buffer::b_readu32),
        ("readf32", crate::buffer::b_readf32),
        ("readf64", crate::buffer::b_readf64),
        ("writei8", crate::buffer::b_writei8),
        ("writeu8", crate::buffer::b_writeu8),
        ("writei16", crate::buffer::b_writei16),
        ("writeu16", crate::buffer::b_writeu16),
        ("writei32", crate::buffer::b_writei32),
        ("writeu32", crate::buffer::b_writeu32),
        ("writef32", crate::buffer::b_writef32),
        ("writef64", crate::buffer::b_writef64),
    ] {
        interp.register_in(&buffer_lib, name, f);
    }
    interp.set_global("buffer", Value::Table(buffer_lib));
    crate::vector::install(interp);

    let str_value = Value::Table(string_lib.clone());
    interp.set_global("string", str_value);

    let table_lib = interp.table_ref(vec![]);
    interp.register_in(&table_lib, "insert", t_insert);
    interp.register_in(&table_lib, "remove", t_remove);
    interp.register_in(&table_lib, "concat", t_concat);
    interp.register_in(&table_lib, "sort", t_sort);
    interp.register_in(&table_lib, "unpack", l_unpack);
    interp.register_in(&table_lib, "pack", t_pack);
    interp.register_in(&table_lib, "move", t_move);
    interp.register_in(&table_lib, "create", t_create);
    interp.register_in(&table_lib, "find", t_find);
    interp.register_in(&table_lib, "clear", t_clear);
    interp.register_in(&table_lib, "freeze", t_freeze);
    interp.register_in(&table_lib, "isfrozen", t_isfrozen);
    interp.register_in(&table_lib, "clone", t_clone);
    interp.set_global("table", Value::Table(table_lib));

    let math_lib = interp.table_ref(vec![]);
    for (name, f) in [
        ("abs", m_abs as fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>),
        ("ceil", m_ceil),
        ("floor", m_floor),
        ("sqrt", m_sqrt),
        ("sin", m_sin),
        ("cos", m_cos),
        ("tan", m_tan),
        ("sinh", m_sinh),
        ("cosh", m_cosh),
        ("tanh", m_tanh),
        ("asin", m_asin),
        ("acos", m_acos),
        ("atan", m_atan),
        ("atan2", m_atan2),
        ("exp", m_exp),
        ("log", m_log),
        ("log10", m_log10),
        ("pow", m_pow),
        ("fmod", m_fmod),
        ("modf", m_modf),
        ("max", m_max),
        ("min", m_min),
        ("round", m_round),
        ("sign", m_sign),
        ("clamp", m_clamp),
        ("map", m_map),
        ("noise", m_noise),
        ("rad", m_rad),
        ("deg", m_deg),
        ("tointeger", m_tointeger),
        ("tofloat", m_tofloat),
        ("type", m_type),
        ("ult", m_ult),
        ("frexp", m_frexp),
        ("ldexp", m_ldexp),
        ("random", m_random),
        ("randomseed", m_randomseed),
    ] {
        interp.register_in(&math_lib, name, f);
    }
    math_lib.borrow_mut().set_str("pi", Value::Num(std::f64::consts::PI));
    math_lib.borrow_mut().set_str("huge", Value::Num(f64::INFINITY));
    math_lib.borrow_mut().set_str("maxinteger", Value::Int(i64::MAX));
    math_lib.borrow_mut().set_str("mininteger", Value::Int(i64::MIN));
    math_lib.borrow_mut().set_str("e", Value::Num(std::f64::consts::E));
    math_lib.borrow_mut().set_str("tau", Value::Num(std::f64::consts::TAU));
    interp.set_global("math", Value::Table(math_lib));

    let os_lib = interp.table_ref(vec![]);
    interp.register_in(&os_lib, "time", o_time);
    interp.register_in(&os_lib, "clock", o_clock);
    interp.register_in(&os_lib, "date", o_date);
    interp.register_in(&os_lib, "difftime", o_difftime);
    interp.register_in(&os_lib, "getenv", o_getenv);
    interp.register_in(&os_lib, "exit", o_exit);
    interp.register_in(&os_lib, "tmpname", o_unsupported);
    // The host process and filesystem are out of reach for the sandbox; these
    // exist as functions so a Lua script sees its real library shape, and they
    // record an unsupported note instead of pretending to succeed.
    for name in ["execute", "remove", "rename", "setlocale"] {
        interp.register_in(&os_lib, name, o_unsupported);
    }
    interp.set_global("os", Value::Table(os_lib));

    let coroutine_lib = interp.table_ref(vec![]);
    interp.register_in(&coroutine_lib, "create", c_create);
    interp.register_in(&coroutine_lib, "resume", c_resume);
    interp.register_in(&coroutine_lib, "yield", c_yield);
    interp.register_in(&coroutine_lib, "status", c_status);
    interp.register_in(&coroutine_lib, "wrap", c_wrap);
    interp.register_in(&coroutine_lib, "running", c_running);
    interp.register_in(&coroutine_lib, "isyieldable", c_isyieldable);
    interp.register_in(&coroutine_lib, "close", c_close);
    interp.set_global("coroutine", Value::Table(coroutine_lib));

    let utf8_lib = interp.table_ref(vec![]);
    interp.register_in(&utf8_lib, "char", u_char);
    interp.register_in(&utf8_lib, "codepoint", u_codepoint);
    interp.register_in(&utf8_lib, "len", u_len);
    interp.register_in(&utf8_lib, "offset", u_offset);
    interp.register_in(&utf8_lib, "codes", u_codes);
    interp.register_in(&utf8_lib, "graphemes", u_graphemes);
    utf8_lib.borrow_mut().set_str("charpattern", Value::str(&b"[\x00-\x7F\xC2-\xFD][\x80-\xBF]*"[..]));
    interp.set_global("utf8", Value::Table(utf8_lib));

    let bit32_lib = interp.table_ref(vec![]);
    for (name, f) in [
        ("band", b_band as fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>),
        ("bor", b_bor),
        ("bxor", b_bxor),
        ("bnot", b_bnot),
        ("lshift", b_lshift),
        ("rshift", b_rshift),
        ("lrotate", b_lrotate),
        ("rrotate", b_rrotate),
        ("arshift", b_arshift),
        ("extract", b_extract),
        ("replace", b_replace),
        ("btest", b_btest),
        ("countlz", b_countlz),
        ("countrz", b_countrz),
        ("byteswap", b_byteswap),
    ] {
        interp.register_in(&bit32_lib, name, f);
    }
    interp.set_global("bit32", Value::Table(bit32_lib));

    let debug_lib = interp.table_ref(vec![]);
    interp.register_in(&debug_lib, "traceback", d_traceback);
    interp.register_in(&debug_lib, "getinfo", d_getinfo);
    interp.register_in(&debug_lib, "sethook", d_unsupported);
    interp.register_in(&debug_lib, "gethook", d_unsupported);
    interp.register_in(&debug_lib, "getlocal", d_unsupported);
    interp.register_in(&debug_lib, "setlocal", d_unsupported);
    interp.register_in(&debug_lib, "getupvalue", d_getupvalue);
    interp.register_in(&debug_lib, "setupvalue", d_setupvalue);
    interp.register_in(&debug_lib, "upvalueid", d_upvalueid);
    interp.register_in(&debug_lib, "upvaluejoin", d_upvaluejoin);
    interp.register_in(&debug_lib, "getregistry", d_getregistry);
    interp.register_in(&debug_lib, "getmetatable", d_getmetatable);
    interp.register_in(&debug_lib, "setmetatable", d_setmetatable);
    interp.set_global("debug", Value::Table(debug_lib));

    let io_lib = interp.table_ref(vec![]);
    for name in ["open", "close", "lines", "input", "output", "flush", "popen", "tmpfile", "type"] {
        interp.register_in(&io_lib, name, io_unsupported);
    }
    interp.register_in(&io_lib, "read", io_read);
    interp.register_in(&io_lib, "write", io_write);
    // `io.stdout` is a real userdata handle. Its identity is stable, its
    // writes land in the captured byte stream, and its method table follows
    // the reference file surface for the standard output stream.
    let file_methods = interp.table_ref(vec![]);
    interp.register_in(&file_methods, "write", file_write);
    interp.register_in(&file_methods, "flush", file_flush);
    interp.register_in(&file_methods, "close", file_close);
    let file_metatable = interp.table_ref(vec![("__index", Value::Table(file_methods))]);
    let stdout_file = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Opaque {
            kind: "FILE*".into(),
            fields: RefCell::new(Default::default()),
        },
        metatable: RefCell::new(Some(file_metatable)),
    }));
    interp.stdout_file = stdout_file.clone();
    io_lib.borrow_mut().set_str("stdin", Value::Nil);
    io_lib.borrow_mut().set_str("stdout", stdout_file);
    io_lib.borrow_mut().set_str("stderr", Value::Nil);
    interp.set_global("io", Value::Table(io_lib));

    interp.set_global("package", Value::table());
}

/// Shape the library tables to the detected dialect.
///
/// The base installation is the union of Lua 5.1-5.4 and Roblox Luau, because
/// a syntactically ambiguous chunk may come from either runtime. A script can
/// observe the difference (`type(math.type)`, `if typeof then`), so the dialect
/// decides what the global environment actually contains. `Language::Unknown`
/// keeps the union: such a chunk used no dialect-specific name, so it cannot
/// tell the difference and gains the widest execution surface.
pub(crate) fn shape_surface(interp: &mut Interp) {
    match interp.root_module.language {
        Language::Luau => install_luau_surface(interp),
        Language::Lua => install_lua_surface(interp),
        // An ambiguous chunk used no dialect-specific name, so removing an
        // alias could only break it. The union keeps every release's names.
        Language::Unknown => install_lua_legacy_aliases(interp),
    }
}

/// Add the members that existed in a Lua release before 5.4.
///
/// The parser accepts the 5.1-5.4 union and reports a single `Lua` dialect, so
/// a script that calls `table.getn`, `table.foreach`, `string.gfind` or
/// `math.mod` must still run. These are extra names for a 5.4 script, never a
/// changed definition: `string.gfind` aliases `gmatch`, `math.mod` aliases
/// `fmod`, and the table helpers are the same functions Luau exposes. A chunk
/// whose dialect is unknown keeps the widest surface for the same reason.
fn install_lua_legacy_aliases(interp: &mut Interp) {
    if let Some(string) = global_table(interp, "string") {
        interp.register_in(&string, "gfind", s_gmatch);
    }
    if let Some(table) = global_table(interp, "table") {
        for (name, f) in [
            ("getn", t_getn as fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>),
            ("maxn", t_maxn),
            ("foreach", t_foreach),
            ("foreachi", t_foreachi),
        ] {
            interp.register_in(&table, name, f);
        }
    }
    if let Some(math) = global_table(interp, "math") {
        interp.register_in(&math, "mod", m_fmod);
    }
}

/// Remove the Luau-only additions from a chunk that is known to be Lua.
///
/// Names that existed in *some* Lua 5.1-5.4 release stay: `bit32` (5.2/5.3),
/// `newproxy`, `getfenv`, `setfenv`, `unpack` and `loadstring` (5.1), and the
/// deprecated math helpers. Removing those would break an older Lua script,
/// which the union parser accepts.
fn install_lua_surface(interp: &mut Interp) {
    install_lua_legacy_aliases(interp);
    if let Some(string) = global_table(interp, "string") {
        string.borrow_mut().set_str("split", Value::Nil);
    }
    if let Some(table) = global_table(interp, "table") {
        for name in ["clear", "clone", "create", "find", "freeze", "isfrozen"] {
            table.borrow_mut().set_str(name, Value::Nil);
        }
    }
    if let Some(math) = global_table(interp, "math") {
        let mut math = math.borrow_mut();
        for name in ["clamp", "map", "noise", "round", "sign"] {
            math.set_str(name, Value::Nil);
        }
        // `math.e` and `math.tau` are Luau constants; no Lua release defines
        // them.
        math.set_str("e", Value::Nil);
        math.set_str("tau", Value::Nil);
    }
    if let Some(utf8) = global_table(interp, "utf8") {
        // Grapheme iteration is a Roblox extension; the reference `utf8` has
        // only the byte-oriented functions.
        utf8.borrow_mut().set_str("graphemes", Value::Nil);
    }
    if let Some(debug) = global_table(interp, "debug") {
        // `debug.info` is Luau; Lua 5.4 keeps `debug.getinfo` and the raw
        // metatable and userdata accessors. The introspection hooks that would
        // expose interpreter internals stay unsupported functions so the
        // library shape matches while the sandbox refuses the action.
        debug.borrow_mut().set_str("info", Value::Nil);
        for name in ["debug", "getuservalue", "setcstacklimit", "setuservalue"] {
            interp.register_in(&debug, name, d_unsupported);
        }
    }
    if let Some(coroutine) = global_table(interp, "coroutine") {
        coroutine.borrow_mut().set_str("finally", Value::Nil);
    }
    // `typeof` is a Luau/Roblox global, `buffer` and `vector` are Luau value
    // types.
    for name in ["buffer", "typeof", "vector"] {
        interp.globals.borrow_mut().set_str(name, Value::Nil);
    }
}

/// Shape the library tables to the Luau surface.
///
/// The sandbox starts from the union of Lua 5.4 and Luau, because a syntactically
/// ambiguous chunk may come from either runtime. A Luau script can observe the
/// difference (`type(math.type)`, `if io then`), so the dialect decides what the
/// global environment actually contains: Luau has no `io`, `package`, `load`,
/// `loadfile` or `dofile`, no integer bounds or integer-only math helpers, and a
/// smaller `os`, `utf8` and `debug`. Its own additions (`typeof`, `gcinfo`,
/// deprecated `table` helpers, floating-point math constants) are installed
/// here. Extra globals from the optional Roblox layer are set afterwards.
fn install_luau_surface(interp: &mut Interp) {
    interp.set_global("_VERSION", Value::from_str("Luau"));
    for name in ["load", "loadfile", "dofile", "io", "package"] {
        interp.globals.borrow_mut().set_str(name, Value::Nil);
    }
    // The Roblox layer registers its own `typeof`, which knows the simulated
    // Roblox types; only add the plain Luau version when there is none.
    if interp.globals.borrow().get_str("typeof").is_nil() {
        interp.register("typeof", l_typeof);
    }
    interp.register("gcinfo", l_gcinfo);

    if let Some(string) = global_table(interp, "string") {
        // Luau has no binary chunk dumping.
        string.borrow_mut().set_str("dump", Value::Nil);
    }

    if let Some(math) = global_table(interp, "math") {
        interp.register_in(&math, "lerp", m_lerp);
        interp.register_in(&math, "isnan", m_isnan);
        interp.register_in(&math, "isinf", m_isinf);
        interp.register_in(&math, "isfinite", m_isfinite);
        let mut math = math.borrow_mut();
        for name in ["type", "tointeger", "tofloat", "ult", "maxinteger", "mininteger"] {
            math.set_str(name, Value::Nil);
        }
        math.set_str("nan", Value::Num(f64::NAN));
        math.set_str("phi", Value::Num(1.618_033_988_749_895));
        math.set_str("sqrt2", Value::Num(std::f64::consts::SQRT_2));
    }

    if let Some(os) = global_table(interp, "os") {
        let mut os = os.borrow_mut();
        for name in [
            "execute",
            "exit",
            "getenv",
            "remove",
            "rename",
            "setlocale",
            "tmpname",
        ] {
            os.set_str(name, Value::Nil);
        }
    }

    if let Some(utf8) = global_table(interp, "utf8") {
        if interp.config.roblox {
            // Roblox extends `utf8` with grapheme iteration and the two
            // normalization helpers. They are installed here, after the base
            // library, because the Roblox layer runs before surface shaping.
            interp.register_in(&utf8, "graphemes", u_graphemes);
            interp.register_in(&utf8, "nfcnormalize", u_nfcnormalize);
            interp.register_in(&utf8, "nfdnormalize", u_nfdnormalize);
        } else {
            // Standalone Luau implements the Lua 5.4 byte-oriented API only.
            utf8.borrow_mut().set_str("graphemes", Value::Nil);
        }
    }

    if let Some(table) = global_table(interp, "table") {
        for (name, f) in [
            ("getn", t_getn as fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>),
            ("maxn", t_maxn),
            ("foreach", t_foreach),
            ("foreachi", t_foreachi),
        ] {
            interp.register_in(&table, name, f);
        }
    }

    if let Some(debug) = global_table(interp, "debug") {
        // Luau's debug library is only `info` and `traceback`; the Lua hook,
        // metatable and local/upvalue introspection entry points do not exist.
        for name in [
            "debug",
            "getinfo",
            "gethook",
            "getlocal",
            "getmetatable",
            "getregistry",
            "getupvalue",
            "getuservalue",
            "setcstacklimit",
            "sethook",
            "setlocal",
            "setmetatable",
            "setupvalue",
            "setuservalue",
            "upvalueid",
            "upvaluejoin",
        ] {
            debug.borrow_mut().set_str(name, Value::Nil);
        }
        interp.register_in(&debug, "info", d_info);
    }

    if let Some(coroutine) = global_table(interp, "coroutine") {
        interp.register_in(&coroutine, "finally", c_finally);
    }
}

fn global_table(interp: &Interp, name: &str) -> Option<TableRef> {
    interp.globals.borrow().get_str(name).as_table()
}

/// Freeze the standard library tables of a Luau sandbox.
///
/// Luau's sandbox makes every library table read-only; a script observes this
/// through `table.isfrozen`, through `rawset`/`setmetatable` and through a
/// plain store, all of which raise `attempt to modify a readonly table`. A
/// plain Lua interpreter leaves its libraries writable, so this runs only for
/// a chunk proven to be Luau. `_G` stays writable: it is the shared globals
/// table a Roblox script is allowed to extend.
pub(crate) fn freeze_sandbox(interp: &Interp) {
    for name in [
        "string",
        "table",
        "math",
        "os",
        "coroutine",
        "utf8",
        "debug",
        "bit32",
        "buffer",
        "vector",
    ] {
        if let Some(table) = global_table(interp, name) {
            table.borrow_mut().readonly = true;
        }
    }
    // The shared string metatable is frozen too; `getmetatable("")` exposes
    // it, and the reference refuses a write through it.
    for metatable in interp.type_metatables.borrow().values() {
        metatable.borrow_mut().readonly = true;
    }
}

// ---------------------------------------------------------------------------
// Base library
// ---------------------------------------------------------------------------

fn l_print(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut line = String::new();
    for (n, v) in args.iter().enumerate() {
        if n > 0 {
            line.push('\t');
        }
        line.push_str(&i.tostring_value(v)?);
    }
    line.push('\n');
    i.trace.borrow_mut().push(TraceKind::Stdlib, i.line, "print", None);
    i.write_stdout(line.as_bytes())?;
    Ok(vec![])
}

fn l_warn(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut line = String::from("[warn] ");
    for (n, v) in args.iter().enumerate() {
        if n > 0 {
            line.push('\t');
        }
        line.push_str(&i.tostring_value(v)?);
    }
    line.push('\n');
    i.write_stdout(line.as_bytes())?;
    Ok(vec![])
}

fn l_type(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'type' (value expected)"
        }));
    }
    let v = arg(&args, 0);
    let name = match &v {
        // A Luau vector is a first-class value type, not a generic userdata.
        Value::UserData(u) if matches!(&u.kind, UserDataKind::Vector(..)) => "vector",
        Value::UserData(_) => "userdata",
        other => other.type_name(),
    };
    one(Value::from_str(name))
}

/// Luau's `typeof`. Unlike `type`, it reports the `__type` metafield and the
/// Roblox class of an instance, which is how a script distinguishes a
/// `Vector3` from any other userdata.
fn l_typeof(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        // The reference reports a bare missing argument, exactly like `type`.
        return Err(lua_err("missing argument #1"));
    }
    let name = i.typeof_value(&args[0]);
    one(Value::string(name))
}

/// Luau keeps `gcinfo` as a deprecated memory reading. The sandbox has no
/// collector to read, so the number is a deterministic stand-in and every run
/// that calls it is marked as simulated.
fn l_gcinfo(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    i.note_simulated("gcinfo is a deterministic sandbox reading");
    one(Value::Num(0.0))
}

fn l_tostring(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        // Luau omits both the function name and the expected type here.
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'tostring' (value expected)"
        }));
    }
    let s = i.tostring_value(&args[0])?;
    one(Value::string(s))
}

fn l_tonumber(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        // Luau reports a bare missing argument; Lua names the check.
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'tonumber' (value expected)"
        }));
    }
    let v = arg(&args, 0);
    let base = match args.get(1) {
        None | Some(Value::Nil) => None,
        Some(b) => Some(i.check_int(b, "tonumber", 2)?),
    };
    match base {
        None => match &v {
            Value::Int(n) => one(Value::Int(*n)),
            Value::Num(n) => one(Value::Num(*n)),
            Value::Str(s) => {
                let parsed = if i.luau {
                    parse_number_bytes_luau(s)
                } else {
                    parse_number_bytes(s)
                };
                one(parsed.map(|n| n.to_value()).unwrap_or(Value::Nil))
            }
            _ => one(Value::Nil),
        },
        Some(base) => {
            if !(2..=36).contains(&base) {
                return Err(lua_err(if i.luau {
                    "invalid argument #2 to 'tonumber' (base out of range)"
                } else {
                    "bad argument #2 to 'tonumber' (base out of range)"
                }));
            }
            // Lua checks the type, not merely convertibility; a number is
            // not accepted as the first argument when a base is supplied.
            // Luau converts a number to its text first, so `tonumber(10, 2)`
            // reads the binary digits and returns 2.
            let s = match &v {
                Value::Str(s) => s.clone(),
                Value::Int(_) | Value::Num(_) if i.luau => {
                    Rc::from(tostring(&v, true).into_bytes().into_boxed_slice())
                }
                other => {
                    return Err(lua_err(format!(
                        "{} argument #1 to 'tonumber' (string expected, got {})",
                        if i.luau { "invalid" } else { "bad" },
                        other.type_name()
                    )))
                }
            };
            // With base ten Luau parses through the C numeral grammar, so
            // `tonumber("10.5", 10)` is a float and `tonumber("nan", 10)` is
            // NaN. Any other base accumulates digits, and a leading `0x` is
            // accepted for base sixteen.
            let parsed = if i.luau && base == 10 {
                parse_number_bytes_luau(&s)
            } else {
                parse_digits_bytes(&s, base as u32, i.luau)
            };
            one(parsed.map(|n| n.to_value()).unwrap_or(Value::Nil))
        }
    }
}

fn l_ipairs(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Luau validates the table up front; Lua 5.4 only checks that some value
    // was passed (luaL_checkany) and lets the iterator raise on a non-table.
    if i.luau {
        expect_table(&arg(&args, 0), "ipairs", 1)?;
    } else if args.is_empty() {
        return Err(lua_err("bad argument #1 to 'ipairs' (value expected)"));
    }
    let t = arg(&args, 0);
    let iter = builtin("ipairs_iter", vec![], ipairs_iter);
    Ok(vec![iter, t, Value::Int(0)])
}

fn ipairs_iter(i: &mut Interp, _state: &mut Vec<Value>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg(&args, 0);
    let n = i.check_int(&arg(&args, 1), "ipairs iterator", 2)? + 1;
    // Lua 5.4's ipairsaux reads through lua_geti, so __index is consulted and
    // a non-table raises the indexing error. Luau reads the raw slot after a
    // table check.
    let v = if i.luau {
        let tab = expect_table(&t, "ipairs iterator", 1)?;
        let value = tab.borrow().get(&LuaKey::Int(n));
        value
    } else {
        i.get_index(&t, &Value::Int(n))?
    };
    if v.is_nil() {
        Ok(vec![Value::Nil])
    } else {
        Ok(vec![Value::Int(n), v])
    }
}

fn l_pairs(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Luau validates the table up front; Lua 5.4 uses luaL_checkany, so a
    // non-table is returned untouched and the eventual next() call raises.
    if i.luau {
        expect_table(&arg(&args, 0), "pairs", 1)?;
    } else if args.is_empty() {
        return Err(lua_err("bad argument #1 to 'pairs' (value expected)"));
    }
    let t = arg(&args, 0);
    // Lua 5.4 honours __pairs; Luau's pairs ignores the metamethod.
    // luaL_getmetafield consults the metatable of any value, so a string,
    // number or userdata with __pairs takes the hook too.
    if !i.luau {
        if let Some(mm) = i.metafield(&t, "__pairs")? {
            let mut r = i.call_value(&mm, vec![t.clone()])?;
            while r.len() < 3 {
                r.push(Value::Nil);
            }
            r.truncate(3);
            return Ok(r);
        }
    }
    // Lua pushes its own next function, not the global, so reassigning the
    // global 'next' never changes pairs.
    let next = native("next", l_next);
    Ok(vec![next, t, Value::Nil])
}

fn l_next(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "next")?;
    let key = arg(&args, 1);
    let next = t.borrow().next_key(&key)?;
    match next {
        Some((k, v)) => Ok(vec![k, v]),
        None => Ok(vec![Value::Nil]),
    }
}

fn l_select(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let Some(first) = args.first().cloned() else {
        return Err(number_argument_error(i.luau, "select", 1));
    };
    if let Value::Str(s) = &first {
        if s.as_ref() == b"#" {
            return one(Value::Int((args.len() - 1) as i64));
        }
    }
    let n = i.check_int(&first, "select", 1)?;
    let count = (args.len() - 1) as i64;
    let start = if n < 0 { count + n + 1 } else { n };
    if start < 1 {
        return Err(lua_err(if i.luau {
            "invalid argument #1 to 'select' (index out of range)"
        } else {
            "bad argument #1 to 'select' (index out of range)"
        }));
    }
    if start > count {
        return Ok(vec![]);
    }
    Ok(args[start as usize..].to_vec())
}

fn l_rawget(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "rawget")?;
    let k = LuaKey::from_value(&arg(&args, 1));
    match k {
        Some(k) => one(t.borrow().get(&k)),
        None => one(Value::Nil),
    }
}

fn l_rawset(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "rawset")?;
    // Both the key and the value are required; an explicit nil is a valid
    // value but an absent one is not. Luau reports a bare missing argument,
    // Lua names the `value expected` check.
    if args.len() < 2 {
        return Err(lua_err(if i.luau {
            "missing argument #2"
        } else {
            "bad argument #2 to 'rawset' (value expected)"
        }));
    }
    if args.len() < 3 {
        return Err(lua_err(if i.luau {
            "missing argument #3"
        } else {
            "bad argument #3 to 'rawset' (value expected)"
        }));
    }
    // A frozen table is refused before the key is inspected: the reference
    // reports the readonly table even when the key itself would be invalid.
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    let key = arg(&args, 1);
    let value = arg(&args, 2);
    let k = LuaKey::from_value(&key).ok_or_else(|| lua_err("table index is nil"))?;
    if t.borrow().len_hint() >= i.config.max_table_entries && value.is_nil() == false {
        return Err(LuaError::fatal(ErrorKind::Budget, "table entry budget exceeded").into());
    }
    t.borrow_mut().set(k, value);
    one(Value::Table(t))
}

fn l_rawequal(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Bool(arg(&args, 0).raw_eq(&arg(&args, 1))))
}

fn l_rawlen(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0) {
        Value::Str(s) => one(Value::Int(s.len() as i64)),
        Value::Table(t) => {
            if t.borrow().has_holes() {
                i.note_simulated("length of a table with holes");
            }
            one(Value::Int(t.borrow().length()))
        }
        // Luau's check names only the accepted types; Lua appends the value it
        // actually observed.
        _ if i.luau => Err(lua_err("bad argument #1 to 'rawlen' (table or string expected)")),
        other => {
            Err(lua_err(format!(
                "bad argument #1 to 'rawlen' (table or string expected, got {})",
                other.type_name()
            )))
        }
    }
}

fn l_setmetatable(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "setmetatable")?;
    // Lua and Luau both require the second argument to be present; only an
    // explicit nil clears the metatable.
    let mt = match args.get(1) {
        Some(v) => v.clone(),
        None => {
            return Err(lua_err(format!(
                "bad argument #2 to 'setmetatable' (nil or table expected, got {})",
                arg_description(&args, 1)
            )))
        }
    };
    // The second argument is checked before the table: a frozen table with an
    // invalid second argument reports the argument error first.
    let mt = match mt {
        Value::Nil => None,
        Value::Table(mt) => Some(mt),
        other => {
            return Err(lua_err(format!(
                "{} argument #2 to 'setmetatable' (nil or table expected, got {})",
                if i.luau { "invalid" } else { "bad" },
                other.type_name()
            )))
        }
    };
    // The protection check precedes the frozen check: the reference refuses to
    // expose a protected metatable before it even looks at whether the table
    // can be modified.
    if let Some(existing) = t.borrow().metatable.clone() {
        if !existing.borrow().get_str("__metatable").is_nil() {
            return Err(lua_err("cannot change a protected metatable"));
        }
    }
    // Replacing the metatable of a frozen table is a table modification, so
    // the reference refuses it whether the new metatable is a table or nil.
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    t.borrow_mut().metatable = mt;
    one(Value::Table(t))
}

fn l_getmetatable(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'getmetatable' (value expected)"
        }));
    }
    let v = arg(&args, 0);
    match i.raw_metatable(&v) {
        Some(mt) => {
            let protected = mt.borrow().get_str("__metatable");
            if !protected.is_nil() {
                one(protected)
            } else {
                one(Value::Table(mt))
            }
        }
        None => one(Value::Nil),
    }
}

fn l_assert(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'assert' (value expected)"
        }));
    }
    if arg(&args, 0).truthy() {
        return Ok(args);
    }
    let value = if i.luau {
        // Luau's assert requires its message to be a string or number. An
        // absent or nil message becomes the default text; any other type is a
        // reference argument error and is positioned at the caller.
        match args.get(1) {
            None | Some(Value::Nil) => Value::from_str("assertion failed!"),
            Some(value @ (Value::Str(_) | Value::Int(_) | Value::Num(_))) => match value {
                Value::Int(_) | Value::Num(_) => {
                    Value::string(safe_error_text(value, true))
                }
                _ => value.clone(),
            },
            Some(other) => {
                return Err(lua_err(format!(
                    "bad argument #2 to 'assert' (string expected, got {})",
                    other.type_name()
                )));
            }
        }
    } else {
        // PUC Lua raises the second argument itself, including nil, false and
        // tables, and substitutes "assertion failed!" only when it is absent.
        match args.get(1) {
            Some(value) => value.clone(),
            None => Value::from_str("assertion failed!"),
        }
    };
    let mut error = make_error(i, value);
    error.settle(i.where_position(1), i.config.position_mode);
    Err(Flow::Error(error))
}

/// Build the error object a Lua `error` or `assert` would raise. Only a
/// string carries a position; every other value keeps its identity, so a
/// protected call observes the same object the script raised.
fn make_error(i: &Interp<'_>, value: Value) -> LuaError {
    let message = safe_error_text(&value, i.luau);
    let mut error = LuaError::new(message);
    error.value = value;
    error
}

pub fn error_value(i: &mut Interp, v: Value) -> Flow {
    Flow::Error(make_error(i, v))
}

fn l_error(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // `luaL_optinteger(L, 2, 1)`: nil means level 1, and both dialects accept
    // a numeric string. Lua rejects a fractional number while Luau truncates.
    let level = match args.get(1) {
        None | Some(Value::Nil) => 1,
        Some(value) => i.check_int(value, "error", 2)?,
    };
    let mut value = arg(&args, 0);
    // Luau's error path converts a number through `lua_tostring`, so the
    // object becomes the prefixed text; PUC Lua keeps the number unchanged.
    if i.luau && level > 0 {
        if matches!(value, Value::Int(_) | Value::Num(_)) {
            value = Value::string(safe_error_text(&value, true));
        }
    }
    let mut error = make_error(i, value);
    let position = usize::try_from(level)
        .ok()
        .and_then(|level| i.where_position(level));
    error.settle(position, i.config.position_mode);
    Err(Flow::Error(error))
}

fn l_pcall(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Lua requires at least the value to call; a missing argument raises
    // before the protected call starts, so `pcall()` itself fails.
    if args.is_empty() {
        // Luau reports a bare missing argument; Lua names the check.
        return Err(lua_err(if i.luau {
            "missing argument #1"
        } else {
            "bad argument #1 to 'pcall' (value expected)"
        }));
    }
    let f = arg(&args, 0);
    let call_args: Vec<Value> = args.iter().skip(1).cloned().collect();
    let epoch = i.native_epoch.get() + 1;
    let argc = call_args.len();
    match i.call_value(&f, call_args) {
        Ok(mut vals) => {
            let mut out = vec![Value::Bool(true)];
            out.append(&mut vals);
            Ok(out)
        }
        Err(Flow::Error(mut e)) if !e.fatal => {
            // A protected call has no call-site name, so Lua names the
            // function through the loaded module table (`string.find`).
            // Luau is finished at the native boundary.
            if !i.luau
                && e.native_epoch == epoch
                && matches!(f, Value::Native(_) | Value::Builtin(_))
            {
                if let Some(name) = i.global_func_name(&f) {
                    e.retarget_argument_error(&name, false, argc);
                }
            }
            // The message is the host runtime's diagnostic text, which Lua
            // and BAKA do not word identically.
            i.note_simulated("captured error message");
            Ok(vec![Value::Bool(false), e.value])
        }
        Err(other) => Err(other),
    }
}

fn l_xpcall(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let f = arg(&args, 0);
    let handler = arg(&args, 1);
    // Lua type-checks the message handler before running the protected call,
    // so a nil or non-function handler is an error even when `f` succeeds.
    if handler.as_function().is_none() {
        return Err(lua_err(format!(
            "bad argument #2 to 'xpcall' (function expected, got {})",
            arg_description(&args, 1)
        )));
    }
    let call_args: Vec<Value> = args.iter().skip(2).cloned().collect();
    let epoch = i.native_epoch.get() + 1;
    let argc = call_args.len();
    match i.call_value(&f, call_args) {
        Ok(mut vals) => {
            let mut out = vec![Value::Bool(true)];
            out.append(&mut vals);
            Ok(out)
        }
        Err(Flow::Error(mut e)) if !e.fatal => {
            if !i.luau
                && e.native_epoch == epoch
                && matches!(f, Value::Native(_) | Value::Builtin(_))
            {
                if let Some(name) = i.global_func_name(&f) {
                    e.retarget_argument_error(&name, false, argc);
                }
            }
            i.note_simulated("captured error message");
            // The reference calls the message handler with luaD_callnoyield:
            // it runs inside the yieldable xpcall frame but may not suspend.
            i.yield_barrier += 1;
            let handled = i.call_value(&handler, vec![e.value]);
            i.yield_barrier -= 1;
            match handled {
                Ok(mut vals) => {
                    let mut out = vec![Value::Bool(false)];
                    out.append(&mut vals);
                    Ok(out)
                }
                // The reference replaces an error raised inside the message
                // handler with its own fixed text; the handler's value never
                // reaches the caller.
                Err(Flow::Error(e2)) if !e2.fatal => Ok(vec![
                    Value::Bool(false),
                    Value::from_str("error in error handling"),
                ]),
                Err(other) => Err(other),
            }
        }
        Err(other) => Err(other),
    }
}

fn l_unpack(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "unpack")?;
    let i0 = opt_int(i, &args, 1, "unpack", 1)?;
    let i1 = match args.get(2) {
        None | Some(Value::Nil) => table_len(i, &t)?,
        Some(v) => i.check_int(v, "unpack", 3)?,
    };
    // Lua rejects both absurdly large ranges and ranges whose element count
    // does not fit an int; it reports a normal (catchable) error.
    let span = i1 as i128 - i0 as i128;
    if span >= 1_000_000 || span > i32::MAX as i128 {
        return Err(lua_err("too many results to unpack"));
    }
    let mut out = Vec::new();
    for n in i0..=i1 {
        out.push(table_get(i, &t, n)?);
    }
    Ok(out)
}

fn l_collectgarbage(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let opt = arg(&args, 0);
    match opt.as_string_lossy().as_deref() {
        Some("count") => one(Value::Num(256.0)),
        Some("isrunning") => one(Value::Bool(true)),
        Some("step") => one(Value::Bool(true)),
        _ => one(Value::Int(0)),
    }
}

fn l_require(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let name = arg(&args, 0);
    let label = name.as_string_lossy().unwrap_or_default();
    i.note_unsupported(&format!("require({label})"));
    one(Value::table())
}

/// Resolve a numeric environment target. Luau rejects a negative level and a
/// level past the end of the live stack instead of silently snapping to one.
fn env_level(i: &Interp, value: &Value, fname: &str) -> LuaResult<usize> {
    let level = i.check_int(value, fname, 1)?;
    if level < 0 {
        return Err(lua_err(format!(
            "invalid argument #1 to '{fname}' (level must be non-negative)"
        )));
    }
    Ok(level as usize)
}

fn l_getfenv(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let env = match args.first() {
        // Luau treats a missing or nil target as level 1, the caller.
        None | Some(Value::Nil) => i
            .env_at_level(1)
            .ok_or_else(|| lua_err("invalid argument #1 to 'getfenv' (invalid level)"))?,
        Some(Value::Function(f)) => i.function_env(f),
        // A C function resolves globals against the thread environment.
        Some(Value::Native(_) | Value::Builtin(_)) => i.thread_env.clone(),
        Some(other) => {
            let level = env_level(i, other, "getfenv")?;
            if level == 0 {
                i.thread_env.clone()
            } else {
                i.env_at_level(level)
                    .ok_or_else(|| lua_err("invalid argument #1 to 'getfenv' (invalid level)"))?
            }
        }
    };
    one(Value::Table(env))
}

fn l_setfenv(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let Some(target) = args.first().cloned() else {
        return Err(lua_err(
            "missing argument #1 to 'setfenv' (function or number expected)",
        ));
    };
    let Some(table) = args.get(1).and_then(|value| value.as_table()) else {
        // The Lua form is rewritten for Luau at the native boundary, which is
        // where a missing slot becomes `missing argument` and a present one an
        // `invalid argument`.
        return Err(lua_err(format!(
            "bad argument #2 to 'setfenv' (table expected, got {})",
            arg_description(&args, 1)
        )));
    };
    match &target {
        Value::Function(f) => {
            *f.global_env.borrow_mut() = Some(table.clone());
            // A function can change its own environment while it is running;
            // every active frame of that function must see the write at once.
            for (index, owner) in i.active_funcs.iter().enumerate() {
                if owner.as_ref().is_some_and(|active| Rc::ptr_eq(active, f)) {
                    i.frame_envs[index] = table.clone();
                }
            }
            one(Value::Function(f.clone()))
        }
        Value::Native(_) | Value::Builtin(_) => Err(lua_err(
            "'setfenv' cannot change environment of given object",
        )),
        other => {
            let level = env_level(i, other, "setfenv")?;
            if level == 0 {
                // The thread environment is what C functions and a later
                // getfenv(0) observe; the running Lua frame keeps its own.
                i.thread_env = table;
                return Ok(Vec::new());
            }
            let Some(index) = i.env_index_at_level(level) else {
                return Err(lua_err("invalid argument #1 to 'setfenv' (invalid level)"));
            };
            let Some(function) = i.active_funcs[index].clone() else {
                return Err(lua_err(
                    "'setfenv' cannot change environment of given object",
                ));
            };
            i.frame_envs[index] = table.clone();
            *function.global_env.borrow_mut() = Some(table);
            one(Value::Function(function))
        }
    }
}

fn l_load(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let result = loaded_function(i, args, "load");
    note_load_failure(i, &result);
    result
}

fn l_loadstring(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let result = loaded_function(i, args, "loadstring");
    note_load_failure(i, &result);
    result
}

/// A failed `load` returns the parser's diagnostic text as a value. BAKA and
/// Lua word the same syntax error differently, so a fold that captured that
/// string would not be portable.
fn note_load_failure(i: &mut Interp, result: &LuaResult<Vec<Value>>) {
    if let Ok(values) = result {
        if matches!(values.first(), Some(Value::Nil)) {
            i.note_simulated("load returned an error message");
        }
    }
}

/// The default environment of a loaded chunk.
///
/// `load` sets the new closure's `_ENV` upvalue to the global environment when
/// the caller passes no fourth argument (Lua 5.2+ semantics); it does *not*
/// copy the calling function's environment. `loadstring` follows Lua 5.1 and
/// Luau instead: the chunk resolves against the thread environment, which
/// `setfenv(0, t)` replaces. Resolving the root case at call time keeps a
/// chunk from pinning the standard library after the interpreter has finished.
fn default_load_env(i: &Interp, thread: bool) -> LoadedEnv {
    let table = if thread {
        i.thread_env.clone()
    } else {
        i.root_globals.clone()
    };
    if Rc::ptr_eq(&table, &i.root_globals) {
        LoadedEnv::Root
    } else {
        LoadedEnv::Table(table)
    }
}

/// Result of collecting a `load` reader.
enum ReaderSource {
    Text(Vec<u8>),
    /// `load` reports this as its second return value, not as an error. The
    /// reader may raise any value, and the reference returns that object
    /// unchanged, so the value is kept rather than flattened to text.
    Failed(Value),
}

/// Collect the pieces a reader function returns, mirroring `generic_reader`.
///
/// The reader is called until it returns nil or an empty string; every other
/// string is concatenated. A number becomes its string form, exactly as
/// `lua_tolstring` converts it. A non-string return and an error raised inside
/// the reader both make `load` return nil plus that value, while a sandbox
/// abort (step or time limit) propagates.
fn read_chunk_source(i: &mut Interp, reader: &Value) -> LuaResult<ReaderSource> {
    let mut source = Vec::new();
    loop {
        let values = match i.call_value(reader, Vec::new()) {
            Ok(values) => values,
            Err(Flow::Error(error)) if error.fatal => return Err(Flow::Error(error)),
            Err(Flow::Error(error)) => return Ok(ReaderSource::Failed(error.value)),
            Err(other) => return Err(other),
        };
        let value = values.into_iter().next().unwrap_or(Value::Nil);
        match &value {
            Value::Nil => break,
            Value::Str(text) => {
                // An empty piece ends the chunk just like nil, as in luaZ_fill.
                if text.is_empty() {
                    break;
                }
                source.extend_from_slice(text);
            }
            Value::Int(_) | Value::Num(_) => {
                source.extend_from_slice(tostring(&value, i.luau).as_bytes());
            }
            _ => {
                return Ok(ReaderSource::Failed(Value::from_str(
                    "reader function must return a string",
                )));
            }
        }
        if source.len() > i.config().max_string_len {
            return Ok(ReaderSource::Failed(Value::from_str(
                "loaded chunk exceeds the sandbox string limit",
            )));
        }
    }
    Ok(ReaderSource::Text(source))
}

/// The argument error `load`/`loadstring` raises for a value that is neither a
/// source string nor (for `load`) a reader function.
///
/// `load` names the reader type because any non-string is treated as a reader;
/// `loadstring` is Lua 5.1/Luau compatible, including their different wording.
fn load_source_error(luau: bool, which: &str, got: Option<&str>) -> Flow {
    if which == "load" {
        let got = got.unwrap_or("no value");
        return LuaError::new(format!(
            "bad argument #1 to 'load' (function expected, got {got})"
        ))
        .into();
    }
    if luau {
        return match got {
            Some(got) => LuaError::new(format!(
                "invalid argument #1 to 'loadstring' (string expected, got {got})"
            ))
            .into(),
            None => LuaError::new("missing argument #1 to 'loadstring' (string expected)").into(),
        };
    }
    let got = got.unwrap_or("no value");
    LuaError::new(format!(
        "bad argument #1 to 'loadstring' (string expected, got {got})"
    ))
    .into()
}

/// Create a callable value for a text chunk, mirroring Lua's load/loadstring.
///
/// Validation happens here so a syntax error returns nil plus a message, as in
/// Lua, instead of raising. `load` accepts a source string, a number or a
/// reader function, honours the `mode` string and applies an optional
/// environment table. `loadstring` mirrors Lua 5.1/Luau: string or number
/// source only, the optional second argument is the chunk name, and there is
/// no mode or environment slot.
fn loaded_function(i: &mut Interp, args: Vec<Value>, which: &str) -> LuaResult<Vec<Value>> {
    // Lua resolves the mode before it decides whether argument 1 is a string,
    // a reader or invalid, so a bad mode wins over a bad source.
    let mode = if which == "load" {
        match args.get(2) {
            Some(Value::Str(m)) => String::from_utf8_lossy(m).into_owned(),
            Some(Value::Nil) | None => "bt".to_string(),
            Some(other) => {
                return Err(lua_err(format!(
                    "bad argument #3 to '{}' (string expected, got {})",
                    which,
                    other.type_name()
                )));
            }
        }
    } else {
        "bt".to_string()
    };
    // The name is resolved before the source is called or parsed. A string
    // chunk defaults its name to its own text, while a reader chunk defaults
    // to `=(load)`, exactly like `luaB_load`; Lua 5.1's `loadstring` takes
    // the same optional chunk name.
    let default_name = match args.first() {
        Some(Value::Str(text)) => text.to_vec(),
        Some(value @ (Value::Int(_) | Value::Num(_))) => tostring(value, i.luau).into_bytes(),
        _ => b"=(load)".to_vec(),
    };
    let raw_name = match args.get(1) {
        Some(Value::Str(name)) => name.to_vec(),
        Some(value @ (Value::Int(_) | Value::Num(_))) => tostring(value, i.luau).into_bytes(),
        Some(Value::Nil) | None => default_name,
        Some(other) => {
            return Err(lua_err(format!(
                "bad argument #2 to '{which}' (string expected, got {})",
                other.type_name()
            )));
        }
    };
    let source = match args.first() {
        Some(Value::Str(text)) => text.to_vec(),
        Some(value @ (Value::Int(_) | Value::Num(_))) => tostring(value, i.luau).into_bytes(),
        Some(reader @ (Value::Function(_) | Value::Native(_) | Value::Builtin(_)))
            if which == "load" =>
        {
            match read_chunk_source(i, reader)? {
                ReaderSource::Text(text) => text,
                // The reader raised an object; `load` returns it unchanged.
                ReaderSource::Failed(value) => return Ok(vec![Value::Nil, value]),
            }
        }
        Some(other) => return Err(load_source_error(i.luau, which, Some(other.type_name()))),
        None => return Err(load_source_error(i.luau, which, None)),
    };
    let display: Rc<str> = Rc::from(chunk_id(
        &raw_name,
        if i.luau { Language::Luau } else { Language::Lua },
    ));
    // Lua's checkmode inspects only the first byte of the chunk.
    let binary = source.first() == Some(&0x1b);
    if binary && !mode.contains('b') {
        return Ok(vec![
            Value::Nil,
            Value::string(format!("attempt to load a binary chunk (mode is '{mode}')")),
        ]);
    }
    if !binary && !mode.contains('t') {
        return Ok(vec![
            Value::Nil,
            Value::string(format!("attempt to load a text chunk (mode is '{mode}')")),
        ]);
    }
    if binary {
        // A chunk produced by this run's `string.dump` is restored from its
        // prototype handle. `load` applies its environment argument exactly as
        // it does to a text chunk; `loadstring` uses the thread environment.
        // Other binary chunks cannot be undumped: bytecode has no interpreter
        // here, so they are refused rather than parsed as text.
        if let Some(proto) = i.restore_dumped(&source) {
            let env = if which == "load" {
                match args.get(3) {
                    None => i.root_globals.clone(),
                    Some(Value::Table(table)) => table.clone(),
                    Some(Value::Nil) => {
                        // A nil environment only exists on a loaded chunk in the
                        // sandbox; a closure value cannot carry one, so the
                        // approximation is refused instead of being replaced.
                        i.note_unsupported("binary chunk with a nil environment");
                        return Ok(vec![
                            Value::Nil,
                            Value::from_str(
                                "a dumped function cannot be loaded with a nil environment in the analysis runtime",
                            ),
                        ]);
                    }
                    Some(other) => {
                        return Ok(vec![
                            Value::Nil,
                            Value::string(format!(
                                "bad argument #4 to '{which}' (table expected, got {})",
                                other.type_name()
                            )),
                        ]);
                    }
                }
            } else {
                i.thread_env.clone()
            };
            return Ok(vec![Value::Function(Rc::new(LuaFunction {
                id: i.next_func_id(),
                func: proto.func,
                env: Frame::root(),
                global_env: RefCell::new(Some(env)),
                captures: RefCell::new(Vec::new()),
                name: proto.name,
                chunk: proto.chunk,
            }))]);
        }
        i.note_unsupported("binary chunks");
        return Ok(vec![
            Value::Nil,
            Value::from_str("binary chunks are not supported in the analysis runtime"),
        ]);
    }
    let text = match std::str::from_utf8(&source) {
        Ok(t) => t,
        Err(_) => {
            return Ok(vec![
                Value::Nil,
                Value::from_str("chunk is not valid UTF-8"),
            ]);
        }
    };
    let map = baka_parser::SourceMap::new(text);
    let parsed = match baka_parser::parse(text) {
        Ok(c) => c,
        Err(e) => {
            i.trace.borrow_mut().capture_chunk(text, which == "load", false);
            return Ok(vec![
                Value::Nil,
                Value::string(format!("{}:{}: {}", display, e.line, e.message)),
            ]);
        }
    };
    let module = match baka_ir::lower_chunk(&parsed) {
        Ok(m) => m,
        Err(e) => {
            i.trace.borrow_mut().capture_chunk(text, which == "load", false);
            let line = map.line_col(e.span.start).0;
            return Ok(vec![
                Value::Nil,
                Value::string(format!("{}:{}: {}", display, line, e.message)),
            ]);
        }
    };
    i.trace.borrow_mut().capture_chunk(text, which == "load", true);
    // The environment is applied only after a successful load, as in Lua. An
    // explicit nil installs nil as the chunk environment, so the chunk runs
    // until it touches a global and then raises; a non-table value cannot be
    // modelled and is refused instead of silently substituting the root
    // environment.
    let env = if which == "load" {
        match args.get(3) {
            None => default_load_env(i, false),
            Some(Value::Table(table)) => LoadedEnv::Table(table.clone()),
            Some(Value::Nil) => LoadedEnv::Nil,
            Some(other) => {
                return Ok(vec![
                    Value::Nil,
                    Value::string(format!(
                        "bad argument #4 to '{which}' (table expected, got {})",
                        other.type_name()
                    )),
                ]);
            }
        }
    } else {
        default_load_env(i, true)
    };
    if i.loaded_chunks.get() >= i.config().max_loaded_chunks {
        return Ok(vec![
            Value::Nil,
            Value::from_str("loaded chunk limit reached in the analysis runtime"),
        ]);
    }
    // When the chunk assigns `_ENV`, the implicit environment is a genuine
    // upvalue of its main closure: create the cell once here so every call
    // shares it. A chunk that rebinds `_ENV` then keeps the new table across
    // calls, and every closure it returns resolves through the same cell.
    let env_capture = module.env.map(|env_var| {
        let value = match &env {
            LoadedEnv::Root => Value::Table(i.root_globals.clone()),
            LoadedEnv::Nil => Value::Nil,
            LoadedEnv::Table(table) => Value::Table(table.clone()),
        };
        (env_var, Rc::new(RefCell::new(value)))
    });
    let loaded = Rc::new(LoadedChunk {
        ops: RefCell::new(Default::default()),
        module: Box::new(module),
        source: Rc::new(text.to_string()),
        name: Rc::new(String::from_utf8_lossy(&raw_name).into_owned()),
        display,
        map,
        env,
    });
    i.loaded_chunks.set(i.loaded_chunks.get() + 1);
    // The main function is a real closure over the loaded module. Closures and
    // global functions created inside it keep the module alive through Rc.
    Ok(vec![Value::Function(Rc::new(LuaFunction {
        id: i.next_func_id(),
        func: loaded.module.main,
        env: Frame::root(),
        global_env: RefCell::new(None),
        captures: RefCell::new(env_capture.into_iter().collect()),
        name: Some("loaded chunk".to_string()),
        chunk: Some(loaded),
    }))])
}

fn l_loadfile(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    i.note_unsupported("loadfile");
    Ok(vec![Value::Nil, Value::from_str("filesystem access is not available in the analysis runtime")])
}

fn l_dofile(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Err(i.unsupported_api("dofile"))
}

fn l_newproxy(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(UserData::new(UserDataKind::Opaque { kind: "userdata".into(), fields: RefCell::new(Default::default()) }))
}

fn io_unsupported(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let _ = args;
    Err(i.unsupported_api("io"))
}

/// `io.write(...)`: convert every argument in order into the captured
/// standard output and return the `io.stdout` handle.
///
/// Only strings and numbers are accepted. A number uses the C conversion the
/// reference performs: integers print as integers and floats use `%.14g`
/// without `tostring`'s trailing `.0`. No `__tostring` is consulted.
fn io_write(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    require_open_stdout(i)?;
    write_arguments(i, &args, "io.write", 1)?;
    Ok(vec![i.stdout_file.clone()])
}

/// The method form `file:write(...)`. The diagnostic counts the receiver as
/// argument #1, and the call-site rewrite drops it for a method call, exactly
/// like `luaL_argerror`.
fn file_write(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    stdout_handle(&args, "write")?;
    require_open_stdout(i)?;
    write_arguments(i, &args[1..], "write", 2)?;
    Ok(vec![i.stdout_file.clone()])
}

fn file_flush(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    stdout_handle(&args, "flush")?;
    require_open_stdout(i)?;
    Ok(vec![Value::Bool(true)])
}

fn file_close(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    stdout_handle(&args, "close")?;
    require_open_stdout(i)?;
    i.stdout_closed.set(true);
    Ok(vec![Value::Bool(true)])
}

/// Check that `self` is the sandbox's `io.stdout` handle.
fn stdout_handle(args: &[Value], method: &str) -> LuaResult<()> {
    if matches!(
        arg(args, 0),
        Value::UserData(u)
            if matches!(&u.kind, UserDataKind::Opaque { kind, .. } if kind == "FILE*")
    ) {
        Ok(())
    } else {
        Err(lua_err(format!(
            "bad argument #1 to '{}' (FILE* expected, got {})",
            method,
            arg_description(args, 0)
        )))
    }
}

fn require_open_stdout(i: &Interp<'_>) -> LuaResult<()> {
    if i.stdout_closed.get() {
        Err(lua_err("attempt to use a closed file"))
    } else {
        Ok(())
    }
}

/// Write each value in order. Bytes already written by earlier arguments stay
/// in the stream when a later argument is rejected, matching `g_write`.
fn write_arguments(
    i: &mut Interp,
    args: &[Value],
    fname: &str,
    first_argno: usize,
) -> LuaResult<()> {
    for (offset, value) in args.iter().enumerate() {
        let argno = first_argno + offset;
        match value {
            Value::Str(bytes) => i.write_stdout(bytes)?,
            Value::Int(n) => i.write_stdout(n.to_string().as_bytes())?,
            Value::Num(n) => i.write_stdout(format_g(*n, 14, false, false).as_bytes())?,
            other => {
                return Err(lua_err(format!(
                    "bad argument #{} to '{}' (string expected, got {})",
                    argno,
                    fname,
                    other.type_name()
                )))
            }
        }
    }
    Ok(())
}

/// Reading standard input.
///
/// Verification may approximate an empty standard input so a program that
/// probes the host can still be compared; end-of-file returns nil, exactly as a
/// reader with no data does. Rewriting keeps the approximation off, so a
/// compile-time fold never observes a value that only the verifier invented.
fn io_read(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if !i.config().simulate_host_io {
        return Err(i.unsupported_api("io"));
    }
    // Count the reads; the result carries the total in its simulation set. The
    // verifier compares that set between the original and the output, so a
    // rewrite that adds or drops a read cannot pass as the same approximation.
    i.io_reads.set(i.io_reads.get() + 1);
    // The modelled stream holds no bytes, so it is at end of file from the
    // start. Every format fails with nil except "a"/"*a", which returns an
    // empty string, and processing stops at the first failure exactly like
    // Lua's g_read loop.
    if args.is_empty() {
        return Ok(vec![Value::Nil]);
    }
    let mut out = Vec::with_capacity(args.len());
    for (index, value) in args.iter().enumerate() {
        match value {
            Value::Str(s) => {
                let text = String::from_utf8_lossy(s);
                let format = text.strip_prefix('*').unwrap_or(text.as_ref());
                match format {
                    "a" => out.push(Value::str("")),
                    "l" | "L" | "n" => {
                        out.push(Value::Nil);
                        return Ok(out);
                    }
                    _ => {
                        return Err(lua_err(format!(
                            "bad argument #{} to 'read' (invalid format)",
                            index + 1
                        )))
                    }
                }
            }
            Value::Int(_) => {
                out.push(Value::Nil);
                return Ok(out);
            }
            Value::Num(n) => {
                if n.is_finite() && n.fract() == 0.0 {
                    out.push(Value::Nil);
                    return Ok(out);
                }
                return Err(lua_err(format!(
                    "bad argument #{} to 'read' (number has no integer representation)",
                    index + 1
                )));
            }
            other => {
                return Err(lua_err(format!(
                    "bad argument #{} to 'read' (string expected, got {})",
                    index + 1,
                    other.type_name()
                )))
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// String library
// ---------------------------------------------------------------------------

fn s_len(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "len")?;
    one(Value::Int(s.len() as i64))
}

fn clamp_range(len: usize, i0: i64, i1: i64) -> (usize, usize) {
    let n = len as i64;
    let mut start = if i0 < 0 { n + i0 + 1 } else { i0 };
    let mut end = if i1 < 0 { n + i1 + 1 } else { i1 };
    if start < 1 {
        start = 1;
    }
    if end > n {
        end = n;
    }
    if start > end || start > n {
        return (0, 0);
    }
    ((start - 1) as usize, end as usize)
}

fn s_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "sub")?;
    let i0 = arg_int(i, &args, 1, "sub")?;
    let i1 = match args.get(2) {
        None | Some(Value::Nil) => -1,
        Some(v) => i.check_int(v, "sub", 3)?,
    };
    let (a, b) = clamp_range(s.len(), i0, i1);
    one(Value::str(&s[a..b]))
}

fn s_upper(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "upper")?;
    one(Value::str(s.iter().map(|b| b.to_ascii_uppercase()).collect::<Vec<u8>>()))
}

fn s_lower(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "lower")?;
    one(Value::str(s.iter().map(|b| b.to_ascii_lowercase()).collect::<Vec<u8>>()))
}

fn s_rep(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "rep")?;
    let n = arg_int(i, &args, 1, "rep")?;
    // Luau's `string.rep` only takes the count: a third argument is ignored,
    // not a separator. Lua 5.4 joins the copies with it.
    let sep = if i.luau {
        Rc::from(Vec::new().into_boxed_slice())
    } else {
        match args.get(2) {
            None | Some(Value::Nil) => Rc::from(Vec::new().into_boxed_slice()),
            Some(v) => expect_string(v, "rep", 3)?,
        }
    };
    if n <= 0 {
        return one(Value::str(Vec::new()));
    }
    let total = s.len() as i128 * n as i128 + sep.len() as i128 * (n as i128 - 1);
    if total > 64 * 1024 * 1024 {
        return Err(LuaError::fatal(ErrorKind::Budget, "string.rep result too large").into());
    }
    let mut out = Vec::with_capacity(total as usize);
    for k in 0..n {
        if k > 0 {
            out.extend_from_slice(&sep);
        }
        out.extend_from_slice(&s);
    }
    one(Value::str(out))
}

fn s_reverse(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "reverse")?;
    let mut v = s.to_vec();
    v.reverse();
    one(Value::str(v))
}

fn s_byte(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "byte")?;
    let i0 = opt_int(i, &args, 1, "byte", 1)?;
    let i1 = match args.get(2) {
        None | Some(Value::Nil) => i0,
        Some(v) => i.check_int(v, "byte", 3)?,
    };
    let (a, b) = clamp_range(s.len(), i0, i1);
    Ok(s[a..b].iter().map(|b| Value::Int(*b as i64)).collect())
}

fn s_char(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut out = Vec::with_capacity(args.len());
    for (n, v) in args.iter().enumerate() {
        // `luaL_checkinteger`: Lua 5.4 rejects a value without an exact integer
        // representation, Luau casts the double and truncates.
        let c = i.check_int(v, "char", n + 1)?;
        if !(0..=255).contains(&c) {
            // Luau words this as an invalid value, while Lua reports a range.
            let detail = if i.luau { "invalid value" } else { "value out of range" };
            return Err(lua_err(format!(
                "bad argument #{} to 'string.char' ({detail})",
                n + 1
            )));
        }
        out.push(c as u8);
    }
    one(Value::str(out))
}

fn s_format(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let fmt = arg_str(&args, 0, "format")?;
    let luau = i.luau;
    let mut notes = Vec::new();
    let out = {
        let mut render = |v: &Value| i.tostring_value(v).map(String::into_bytes);
        format_values(&fmt, &args, luau, &mut render, &mut notes)?
    };
    for note in notes {
        i.note_simulated(&note);
    }
    one(Value::str(out))
}

/// Printf-style formatting shared by the sandbox builtin and compile-time
/// constant folding, so a folded `string.format` can never disagree with the
/// runtime that verifies it. `render` converts a non-string `%s` value;
/// `notes` collects environmental texts (currently NaN) whose spelling is not
/// portable across hosts.
pub fn format_values(
    fmt: &[u8],
    args: &[Value],
    luau: bool,
    render: &mut dyn FnMut(&Value) -> LuaResult<Vec<u8>>,
    notes: &mut Vec<String>,
) -> LuaResult<Vec<u8>> {
    if luau {
        return format_values_luau(fmt, args, render, notes);
    }
    let mut out: Vec<u8> = Vec::with_capacity(fmt.len() + 16);
    let mut argi = 1usize;
    let mut k = 0usize;
    while k < fmt.len() {
        let c = fmt[k];
        if c != b'%' {
            out.push(c);
            k += 1;
            continue;
        }
        k += 1;
        let spec_start = k - 1;
        // Lua claims the value before it validates the conversion, so a
        // missing argument is reported even for an incomplete conversion.
        if k < fmt.len() && fmt[k] == b'%' {
            out.push(b'%');
            k += 1;
            continue;
        }
        // Luau's `%*` formats any value like `tostring` and accepts no flags,
        // width or precision. A form such as `%5*` is rejected below.
        if luau && k < fmt.len() && fmt[k] == b'*' {
            k += 1;
            if argi >= args.len() {
                return Err(lua_err(format!("missing argument #{}", argi + 1)));
            }
            let v = arg(&args, argi);
            argi += 1;
            out.extend_from_slice(&render(&v)?);
            continue;
        }
        if argi >= args.len() {
            // Luau words a missing format value as a bare missing argument.
            return Err(lua_err(if luau {
                format!("missing argument #{}", argi + 1)
            } else {
                format!("bad argument #{} to 'string.format' (no value)", argi + 1)
            }));
        }
        if k >= fmt.len() {
            // Luau's message ends at the absent conversion byte, so its quote
            // never closes.
            return Err(lua_err(if luau {
                "invalid option '%"
            } else {
                "invalid conversion '%' to 'format'"
            }));
        }
        // Lua's getformat accepts any run of flags, digits and dots and then
        // takes the next byte as the conversion, even when it is '.', a digit,
        // '%' or the end of the string. The value has already been claimed
        // above, so a missing argument wins over an invalid conversion.
        let scan_start = k;
        while k < fmt.len()
            && matches!(fmt[k], b'-' | b'+' | b'#' | b'0' | b' ' | b'.' | b'1'..=b'9')
        {
            k += 1;
        }
        if k - scan_start + 1 >= MAX_FORMAT - 10 {
            return Err(lua_err("invalid format (too long)"));
        }
        let spec = fmt.get(k).copied();
        if spec.is_some() {
            k += 1;
        }
        let form = &fmt[spec_start..k];
        let spec = match spec {
            Some(spec) => spec,
            None => {
                // Luau names only the conversion byte and its C string ends
                // there, so an absent byte truncates the message after '%'.
                return Err(lua_err(if luau {
                    "invalid option '%".to_string()
                } else {
                    format!(
                        "invalid conversion '{}' to 'format'",
                        String::from_utf8_lossy(form)
                    )
                }));
            }
        };
        // Re-read the (now complete) specification. Flags, width and precision
        // are only used after the conversion-specific validator has accepted
        // the shape, so an invalid form can never be applied to a value.
        let mut parse = 1; // skip '%'
        let flag_start = parse;
        while parse < form.len() && matches!(form[parse], b'-' | b'+' | b'#' | b'0' | b' ') {
            parse += 1;
        }
        let flags = &form[flag_start..parse];
        let width_start = parse;
        while parse < form.len() && form[parse].is_ascii_digit() {
            parse += 1;
        }
        let width: usize = std::str::from_utf8(&form[width_start..parse])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut precision: Option<usize> = None;
        if parse + 1 < form.len() && form[parse] == b'.' {
            let pstart = parse + 1;
            parse = pstart;
            while parse < form.len() && form[parse].is_ascii_digit() {
                parse += 1;
            }
            // A bare '.' is an explicit precision of zero: C's printf reads
            // `%.d` that way, so zero integers print no digits.
            precision = Some(
                std::str::from_utf8(&form[pstart..parse])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
            );
        }
        let left = flags.contains(&b'-');
        let plus = flags.contains(&b'+');
        let space = flags.contains(&b' ');
        let alt = flags.contains(&b'#');
        // For the integer conversions C ignores '0' padding whenever a
        // precision is given; the precision itself supplies leading zeros.
        let integer_conversion = matches!(spec, b'd' | b'i' | b'u' | b'o' | b'x' | b'X');
        let mut zero = flags.contains(&b'0') && !left && !(integer_conversion && precision.is_some());
        let v = arg(&args, argi);
        argi += 1;
        // Lua's stack index of this value (the format string is argument 1).
        let argno = argi;
        let mut text = match spec {
            b'd' | b'i' => {
                // Lua checks the argument before the specification for the
                // integer conversions, so a wrong type wins over `%#d`.
                let n = format_integer_arg(&v, argno, luau)?;
                check_format_spec(form, b"-+0 ", true)?;
                // C prints no digits at all for a zero value with an explicit
                // precision of zero; the sign and width still apply.
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    n.unsigned_abs().to_string()
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if n < 0 {
                    s.insert(0, '-');
                } else if plus {
                    s.insert(0, '+');
                } else if space {
                    s.insert(0, ' ');
                }
                s
            }
            b'u' => {
                let n = format_integer_arg(&v, argno, luau)? as u64;
                check_format_spec(form, b"-0", true)?;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    n.to_string()
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                s
            }
            b'o' => {
                let n = format_integer_arg(&v, argno, luau)? as u64;
                check_format_spec(form, b"-#0", true)?;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:o}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                // The alternate form guarantees a leading octal zero; add it
                // only when the digits (including precision padding) do not
                // already start with one, so `%#.3o` stays three digits.
                if alt && !s.starts_with('0') {
                    s.insert(0, '0');
                }
                s
            }
            b'x' => {
                let n = format_integer_arg(&v, argno, luau)? as u64;
                check_format_spec(form, b"-#0", true)?;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:x}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if alt && n != 0 {
                    s.insert_str(0, "0x");
                }
                s
            }
            b'X' => {
                let n = format_integer_arg(&v, argno, luau)? as u64;
                check_format_spec(form, b"-#0", true)?;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:X}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if alt && n != 0 {
                    s.insert_str(0, "0X");
                }
                s
            }
            b'c' => {
                // c validates first: the only flag is '-'.
                check_format_spec(form, b"-", false)?;
                // C's %c converts the integer to an unsigned char and prints
                // that byte; it does not range check, so 300 prints ','.
                let n = format_integer_arg(&v, argno, luau)?;
                let mut bytes = vec![n as u8];
                pad_bytes(&mut bytes, width, left, b' ');
                out.extend_from_slice(&bytes);
                continue;
            }
            b'f' => {
                let n = format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // C pads infinity and NaN with spaces even under `0`.
                    zero = false;
                }
                check_format_spec(form, b"-+#0 ", true)?;
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_fixed(n, precision.unwrap_or(6));
                if alt && precision == Some(0) && s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
                    s.push('.');
                }
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'e' | b'E' => {
                let n = format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // C pads infinity and NaN with spaces even under `0`.
                    zero = false;
                }
                check_format_spec(form, b"-+#0 ", true)?;
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_exp(n, precision.unwrap_or(6), spec == b'E');
                // '#' keeps the radix point even when the precision removes
                // every fractional digit: `%#.0e` prints `1.e+00`.
                if alt && precision == Some(0) {
                    if let Some(pos) = s.find(['e', 'E']) {
                        s.insert(pos, '.');
                    }
                }
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'g' | b'G' => {
                let n = format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // C pads infinity and NaN with spaces even under `0`.
                    zero = false;
                }
                check_format_spec(form, b"-+#0 ", true)?;
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_g(n, precision.unwrap_or(6), alt, spec == b'G');
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'a' | b'A' => {
                if luau {
                    return Err(lua_err(format!("invalid option '%{}' to 'format'", spec as char)));
                }
                // Lua validates the shape first, then delegates `%a` to its
                // own formatter, which refuses any flag, width or precision:
                // the C library cannot be trusted with the length modifier.
                // Value-less `%a`/`%A` are the only forms Lua accepts.
                check_format_spec(form, b"-+#0 ", true)?;
                if form.len() > 2 {
                    return Err(lua_err("modifiers for format '%a'/'%A' not implemented"));
                }
                let n = format_number_arg(&v, argno)?;
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                // C's %A uppercases the whole conversion, including the 0X
                // prefix, the hex digits, the P exponent and the spelling of
                // a non-finite value (`INF`, `-NAN(IND)`).
                if spec == b'A' {
                    hex_float(n).to_ascii_uppercase()
                } else {
                    hex_float(n)
                }
            }
            b's' => {
                // %s is byte oriented. Building a String here would replace
                // invalid UTF-8 sequences and truncate inside a character.
                let mut bytes = if luau {
                    // Luau's `%s` is `luaL_checklstring`: strings and numbers,
                    // nothing else.
                    match &v {
                        Value::Str(s) => s.to_vec(),
                        Value::Int(_) | Value::Num(_) => render(&v)?,
                        other => {
                            return Err(lua_err(format!(
                                "invalid argument #{} to 'format' (string expected, got {})",
                                argno,
                                other.type_name()
                            )))
                        }
                    }
                } else {
                    match &v {
                        // Preserve raw bytes; tostring_value returns text,
                        // which would replace invalid UTF-8 sequences.
                        Value::Str(s) => s.to_vec(),
                        _ => render(&v)?,
                    }
                };
                if form.len() > 2 && bytes.contains(&0) {
                    return Err(lua_err(format!(
                        "bad argument #{} to 'string.format' (string contains zeros)",
                        argno
                    )));
                }
                // s validates after tostring, and only when it has modifiers:
                // the flags are '-' and a precision is allowed.
                if form.len() > 2 {
                    check_format_spec(form, b"-", true)?;
                }
                if let Some(p) = precision {
                    bytes.truncate(p);
                }
                pad_bytes(&mut bytes, width, left, b' ');
                out.extend_from_slice(&bytes);
                continue;
            }
            b'q' => {
                // Luau accepts and ignores modifiers on %q; Lua rejects them.
                if !luau && form.len() > 2 {
                    return Err(lua_err("specifier '%q' cannot have modifiers"));
                }
                let mut quoted = Vec::new();
                if luau {
                    quote_luau(&v, &mut quoted, argno)?;
                } else {
                    quote_lua(&v, &mut quoted, luau, argno)?;
                }
                out.extend_from_slice(&quoted);
                continue;
            }
            b'p' => {
                if luau {
                    return Err(lua_err("invalid option '%p' to 'format'"));
                }
                // p accepts only '-', and has no precision. The exact text of
                // a pointer is defined by the C library, so the sandbox uses
                // its own identity in the same 0x form as `tostring`. Values
                // that Lua's topointer rejects print `(null)`.
                check_format_spec(form, b"-", false)?;
                notes.push("pointer text".to_string());
                pointer_text(&v)
            }
            b'*' if luau => {
                // Only a bare `%*` is accepted; the parser above handles it.
                return Err(lua_err("'%*' does not take a form"));
            }
            _ => {
                // Lua reports the whole unconsumed specification, including
                // any flags and width, not only the final character: `"% y"`
                // and `"%y"` are different messages. Luau names only the
                // conversion byte.
                return Err(lua_err(if luau {
                    format!("invalid option '%{}' to 'format'", spec as char)
                } else {
                    format!(
                        "invalid conversion '{}' to 'format'",
                        String::from_utf8_lossy(form)
                    )
                }));
            }
        };
        if width > text.chars().count() {
            let pad = width - text.chars().count();
            if left {
                text.push_str(&" ".repeat(pad));
            } else if zero && spec != b's' {
                // A leading space is a sign position for `% d`, so zero
                // padding goes after it exactly like after '-' and '+'.
                let sign_len =
                    usize::from(text.starts_with('-') || text.starts_with('+') || text.starts_with(' '));
                let (sign, rest) = text.split_at(sign_len);
                let hex_prefix = matches!(spec, b'x' | b'X')
                    && alt
                    && (rest.starts_with("0x") || rest.starts_with("0X"));
                if hex_prefix {
                    let (prefix, digits) = rest.split_at(2);
                    text = format!("{sign}{prefix}{}{digits}", "0".repeat(pad));
                } else {
                    text = format!("{sign}{}{rest}", "0".repeat(pad));
                }
            } else {
                text = format!("{}{}", " ".repeat(pad), text);
            }
        }
        out.extend_from_slice(text.as_bytes());
    }
    Ok(out)
}

/// Luau 0.749's `string.format`. Its implementation is a thin wrapper over the
/// host C library: the scan accepts any run of the five C flags (until a sixth),
/// at most two width digits, an optional dot with at most two precision digits,
/// and then passes the form to `snprintf`. Flags a conversion does not use are
/// therefore ignored by the C library, `%s` is formatted as a C string when it
/// has modifiers (so an embedded zero truncates it and the width pads it), and a
/// string of 100 bytes or more with no precision is appended whole even when a
/// width is present. Lua 5.4 validates flags per conversion instead, which is why
/// the two dialects need separate scanners.
fn format_values_luau(
    fmt: &[u8],
    args: &[Value],
    render: &mut dyn FnMut(&Value) -> LuaResult<Vec<u8>>,
    notes: &mut Vec<String>,
) -> LuaResult<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(fmt.len() + 16);
    let mut k = 0usize;
    let mut argi = 1usize;
    while k < fmt.len() {
        let c = fmt[k];
        if c != b'%' {
            out.push(c);
            k += 1;
            continue;
        }
        k += 1;
        if k < fmt.len() && fmt[k] == b'%' {
            out.push(b'%');
            k += 1;
            continue;
        }
        if k < fmt.len() && fmt[k] == b'*' {
            k += 1;
            if argi >= args.len() {
                return Err(lua_err(format!("missing argument #{}", argi + 1)));
            }
            let v = arg(args, argi);
            argi += 1;
            out.extend_from_slice(&render(&v)?);
            continue;
        }
        // The reference claims the value before it scans the specification, so a
        // missing argument wins over an invalid conversion.
        if argi >= args.len() {
            return Err(lua_err(format!("missing argument #{}", argi + 1)));
        }
        let v = arg(args, argi);
        argi += 1;
        let argno = argi;
        let scan_start = k;
        let mut p = k;
        let mut flag_count = 0usize;
        while p < fmt.len() && matches!(fmt[p], b'-' | b'+' | b' ' | b'#' | b'0') {
            p += 1;
            flag_count += 1;
        }
        // sizeof(FLAGS) includes the terminator, so six flags are one too many.
        if flag_count >= 6 {
            return Err(lua_err("invalid format (repeated flags)"));
        }
        let flags_end = p;
        let width_start = p;
        let mut digits = 0usize;
        while p < fmt.len() && fmt[p].is_ascii_digit() && digits < 2 {
            p += 1;
            digits += 1;
        }
        let width_end = p;
        let mut precision: Option<usize> = None;
        if p < fmt.len() && fmt[p] == b'.' {
            p += 1;
            let pstart = p;
            digits = 0;
            while p < fmt.len() && fmt[p].is_ascii_digit() && digits < 2 {
                p += 1;
                digits += 1;
            }
            // A bare dot is an explicit precision of zero.
            precision = Some(
                std::str::from_utf8(&fmt[pstart..p])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
            );
        }
        if p < fmt.len() && fmt[p].is_ascii_digit() {
            return Err(lua_err("invalid format (width or precision too long)"));
        }
        let spec = match fmt.get(p) {
            Some(spec) => *spec,
            // The reference reads the terminating zero as the conversion byte
            // and its message is a C string, so only the percent sign shows.
            None => return Err(lua_err("invalid option '%")),
        };
        k = p + 1;
        let flags = &fmt[scan_start..flags_end];
        let width: usize = std::str::from_utf8(&fmt[width_start..width_end])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let left = flags.contains(&b'-');
        // C ignores the zero flag for the integer conversions when a precision
        // is present; the precision already supplies leading zeros.
        let integer_conversion = matches!(spec, b'd' | b'i' | b'u' | b'o' | b'x' | b'X');
        let mut zero = flags.contains(&b'0') && !left && !(integer_conversion && precision.is_some());
        let plus = flags.contains(&b'+');
        let space = flags.contains(&b' ');
        let alt = flags.contains(&b'#');
        let mut text = match spec {
            b'c' => {
                // C converts the number with (int) and prints its low byte; the
                // precision is not applicable, the width and the zero flag are.
                // A value outside the int range, or NaN, is the C conversion's
                // indefinite value (INT_MIN on the reference host).
                let n = luau_format_number_arg(&v, argno)?;
                let t = n.trunc();
                let in_range =
                    t.is_finite() && (-2_147_483_648.0..2_147_483_648.0).contains(&t);
                if !in_range {
                    notes.push("text of an out-of-range C int".to_string());
                }
                let int = if in_range { t as i32 } else { i32::MIN };
                let mut bytes = vec![int as u8];
                pad_bytes(&mut bytes, width, left, if zero { b'0' } else { b' ' });
                out.extend_from_slice(&bytes);
                continue;
            }
            b'd' | b'i' => {
                let n = luau_format_integer_arg(&v, argno)?;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    n.unsigned_abs().to_string()
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if n < 0 {
                    s.insert(0, '-');
                } else if plus {
                    s.insert(0, '+');
                } else if space {
                    s.insert(0, ' ');
                }
                s
            }
            b'u' => {
                let n = luau_format_integer_arg(&v, argno)? as u64;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    n.to_string()
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                s
            }
            b'o' => {
                let n = luau_format_integer_arg(&v, argno)? as u64;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:o}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if alt && !s.starts_with('0') {
                    s.insert(0, '0');
                }
                s
            }
            b'x' => {
                let n = luau_format_integer_arg(&v, argno)? as u64;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:x}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if alt && n != 0 {
                    s.insert_str(0, "0x");
                }
                s
            }
            b'X' => {
                let n = luau_format_integer_arg(&v, argno)? as u64;
                let mut s = if n == 0 && precision == Some(0) {
                    String::new()
                } else {
                    format!("{n:X}")
                };
                if let Some(p) = precision {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                if alt && n != 0 {
                    s.insert_str(0, "0X");
                }
                s
            }
            b'f' => {
                let n = luau_format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // The host C library pads infinity and NaN with spaces
                    // even when the format asks for zero padding.
                    zero = false;
                }
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_fixed(n, precision.unwrap_or(6));
                if alt && precision == Some(0) && s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
                    s.push('.');
                }
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'e' | b'E' => {
                let n = luau_format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // The host C library pads infinity and NaN with spaces
                    // even when the format asks for zero padding.
                    zero = false;
                }
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_exp(n, precision.unwrap_or(6), spec == b'E');
                if alt && precision == Some(0) {
                    if let Some(pos) = s.find(['e', 'E']) {
                        s.insert(pos, '.');
                    }
                }
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'g' | b'G' => {
                let n = luau_format_number_arg(&v, argno)?;
                if !n.is_finite() {
                    // The host C library pads infinity and NaN with spaces
                    // even when the format asks for zero padding.
                    zero = false;
                }
                if n.is_nan() {
                    notes.push("text of a NaN value".to_string());
                }
                let mut s = format_g(n, precision.unwrap_or(6), alt, spec == b'G');
                if !s.starts_with('-') {
                    if plus {
                        s.insert(0, '+');
                    } else if space {
                        s.insert(0, ' ');
                    }
                }
                s
            }
            b'q' => {
                // addquoted ignores the form entirely and accepts strings and
                // numbers only.
                quote_luau(&v, &mut out, argno)?;
                continue;
            }
            b's' => {
                // luaL_checklstring: strings and numbers, nothing else.
                let mut bytes = match &v {
                    Value::Str(s) => s.to_vec(),
                    Value::Int(_) | Value::Num(_) => render(&v)?,
                    other => {
                        return Err(lua_err(format!(
                            "invalid argument #{} to 'format' (string expected, got {})",
                            argno,
                            other.type_name()
                        )))
                    }
                };
                // A bare %s, or any form without a precision over a string of
                // at least 100 bytes, is appended whole; the width is ignored.
                if p == scan_start || (precision.is_none() && bytes.len() >= 100) {
                    out.extend_from_slice(&bytes);
                    continue;
                }
                if let Some(pos) = bytes.iter().position(|b| *b == 0) {
                    bytes.truncate(pos);
                }
                if let Some(pr) = precision {
                    bytes.truncate(pr.min(bytes.len()));
                }
                pad_bytes(&mut bytes, width, left, if zero { b'0' } else { b' ' });
                out.extend_from_slice(&bytes);
                continue;
            }
            b'*' => {
                // Only a bare %* is handled above.
                return Err(lua_err("'%*' does not take a form"));
            }
            _ => {
                return Err(lua_err(if spec == 0 {
                    "invalid option '%".to_string()
                } else {
                    format!("invalid option '%{}' to 'format'", spec as char)
                }));
            }
        };
        if width > text.chars().count() {
            let pad = width - text.chars().count();
            if left {
                text.push_str(&" ".repeat(pad));
            } else if zero {
                let sign_len = usize::from(
                    text.starts_with('-') || text.starts_with('+') || text.starts_with(' '),
                );
                let (sign, rest) = text.split_at(sign_len);
                let hex_prefix = matches!(spec, b'x' | b'X')
                    && alt
                    && (rest.starts_with("0x") || rest.starts_with("0X"));
                if hex_prefix {
                    let (prefix, digits) = rest.split_at(2);
                    text = format!("{sign}{prefix}{}{digits}", "0".repeat(pad));
                } else {
                    text = format!("{sign}{}{rest}", "0".repeat(pad));
                }
            } else {
                text = format!("{}{}", " ".repeat(pad), text);
            }
        }
        out.extend_from_slice(text.as_bytes());
    }
    Ok(out)
}

/// Format arguments that are already primitive values, for compile-time
/// constant folding. The text is deterministic for every accepted value; the
/// caller refuses NaN arguments before this point.
pub fn format_literals(fmt: &[u8], args: &[Value], luau: bool) -> LuaResult<Vec<u8>> {
    let mut notes = Vec::new();
    let mut render = |v: &Value| {
        if matches!(
            v,
            Value::Nil | Value::Bool(_) | Value::Int(_) | Value::Num(_) | Value::Str(_)
        ) {
            Ok(crate::value::tostring(v, luau).into_bytes())
        } else {
            Err(lua_err("bad argument to 'format' (invalid value)"))
        }
    };
    let out = format_values(fmt, args, luau, &mut render, &mut notes);
    // A note means the text depends on the host (a pointer or a NaN spelling),
    // so it must never become a literal in reconstructed source.
    if !notes.is_empty() {
        return Err(lua_err("format text is not portable"));
    }
    out
}

/// Right or left pad a byte string to `width` bytes.
fn pad_bytes(bytes: &mut Vec<u8>, width: usize, left: bool, fill: u8) {
    if width <= bytes.len() {
        return;
    }
    let pad = width - bytes.len();
    if left {
        bytes.extend(std::iter::repeat(fill).take(pad));
    } else {
        let mut padded = vec![fill; pad];
        padded.extend_from_slice(bytes);
        *bytes = padded;
    }
}

/// Lua's MAX_FORMAT: a specification that needs more bytes than this after
/// `getformat`'s scan is refused before the conversion is even read.
const MAX_FORMAT: usize = 32;

/// Lua's checkformat: only the flags a conversion accepts may appear, a width
/// may have at most two digits, the precision (when accepted) may have at
/// most two digits, and the conversion character must follow.
fn check_format_spec(form: &[u8], flags: &[u8], allow_precision: bool) -> LuaResult<()> {
    let invalid = || {
        lua_err(format!(
            "invalid conversion specification: '{}'",
            String::from_utf8_lossy(form)
        ))
    };
    let mut i = 1; // skip '%'
    while i < form.len() && flags.contains(&form[i]) {
        i += 1;
    }
    if i < form.len() && form[i] != b'0' {
        let mut digits = 0;
        while i < form.len() && form[i].is_ascii_digit() && digits < 2 {
            i += 1;
            digits += 1;
        }
        if allow_precision && i < form.len() && form[i] == b'.' {
            i += 1;
            digits = 0;
            while i < form.len() && form[i].is_ascii_digit() && digits < 2 {
                i += 1;
                digits += 1;
            }
        }
    }
    // The remaining byte must be the alphabetic conversion specifier.
    if !form.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return Err(invalid());
    }
    Ok(())
}

/// Text for Lua's `%p`. The manual gives the exact spelling to the C library,
/// so the sandbox prints its own identity in the same `0x` form as
/// `tostring`. Values Lua's `lua_topointer` returns NULL for print `(null)`;
/// a string is a reference value and gets its address.
fn pointer_text(v: &Value) -> String {
    match v {
        Value::Nil | Value::Bool(_) | Value::Int(_) | Value::Num(_) => "(null)".into(),
        other => format!("0x{:08x}", other.identity()),
    }
}

/// Lua's `luaL_checkinteger` view of a format argument: numbers and numeric
/// strings are accepted only when they have an exact integer representation.
fn format_integer_arg(v: &Value, argno: usize, luau: bool) -> LuaResult<i64> {
    if luau {
        return luau_format_integer_arg(v, argno);
    }
    let no_integer = || {
        lua_err(format!(
            "bad argument #{} to 'string.format' (number has no integer representation)",
            argno
        ))
    };
    match v {
        Value::Int(n) => Ok(*n),
        Value::Num(n) => exact_integer(*n).ok_or_else(no_integer),
        Value::Str(s) => match parse_number_bytes(s) {
            Some(Number::Int(n)) => Ok(n),
            Some(Number::Num(n)) => exact_integer(n).ok_or_else(no_integer),
            None => Err(format_arg_type_error(argno, "string")),
        },
        other => Err(format_arg_type_error(argno, other.type_name())),
    }
}

/// Luau has one number type, so its integer conversions truncate any number
/// toward zero with C's `(int64_t)` cast semantics instead of requiring an
/// exact integer.
fn luau_format_integer_arg(v: &Value, argno: usize) -> LuaResult<i64> {
    let n = match v {
        Value::Int(n) => return Ok(*n),
        Value::Num(n) => *n,
        Value::Str(s) => match parse_number_bytes(s) {
            Some(number) => number.as_f64(),
            None => {
                return Err(lua_err(format!(
                    "invalid argument #{} to 'format' (number expected, got string)",
                    argno
                )))
            }
        },
        other => {
            return Err(lua_err(format!(
                "invalid argument #{} to 'format' (number expected, got {})",
                argno,
                other.type_name()
            )))
        }
    };
    Ok(crate::value::luau_number_to_int(n))
}

/// `luaL_checknumber` for a Luau format argument: numbers and numeric strings,
/// with the dialect's own wording for everything else.
fn luau_format_number_arg(v: &Value, argno: usize) -> LuaResult<f64> {
    let invalid = |got: &str| {
        lua_err(format!(
            "invalid argument #{} to 'format' (number expected, got {})",
            argno, got
        ))
    };
    match v {
        Value::Int(n) => Ok(*n as f64),
        Value::Num(n) => Ok(*n),
        Value::Str(s) => match parse_number_bytes(s) {
            Some(number) => Ok(number.as_f64()),
            None => Err(invalid("string")),
        },
        other => Err(invalid(other.type_name())),
    }
}

fn format_arg_type_error(argno: usize, got: &str) -> crate::error::Flow {
    lua_err(format!(
        "bad argument #{} to 'string.format' (number expected, got {})",
        argno, got
    ))
}

/// `luaL_checknumber` for a format argument, accepting numeric strings.
fn format_number_arg(v: &Value, argno: usize) -> LuaResult<f64> {
    v.as_f64()
        .ok_or_else(|| format_arg_type_error(argno, v.type_name()))
}

fn hex_float(n: f64) -> String {
    if n.is_nan() {
        return nan_text(n, false);
    }
    if n.is_infinite() {
        return if n < 0.0 { "-inf".into() } else { "inf".into() };
    }
    if n == 0.0 {
        return if n.is_sign_negative() { "-0x0p+0".into() } else { "0x0p+0".into() };
    }
    let bits = n.to_bits();
    let sign = if bits >> 63 == 1 { "-" } else { "" };
    let exp_field = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    // Lua's own hex formatter (used by both `%a` and `%q`) normalises the
    // leading digit to 1 even for subnormals, so the smallest double prints
    // as `0x1p-1074` instead of C's `0x0.0000000000001p-1022`.
    let (mut rem, exp) = if exp_field != 0 {
        (frac, exp_field - 1023)
    } else {
        let top = 63 - frac.leading_zeros() as i32; // highest set bit, 0..=51
        let rem = (frac - (1u64 << top)) << (52 - top);
        (rem, top - 1074)
    };
    let mut out = format!("{sign}0x1");
    if rem != 0 {
        out.push('.');
        while rem != 0 {
            let shifted = rem << 4;
            let digit = (shifted >> 52) as u32;
            rem = shifted & 0x000f_ffff_ffff_ffff;
            out.push(char::from_digit(digit, 16).expect("hex digit"));
        }
    }
    out.push_str(&format!("p{exp:+}"));
    out
}

/// Luau's `%q`: quote a string or a number. Only `"`, `\`, newline, carriage
/// return and NUL are escaped; every other byte, including other control
/// bytes, is emitted literally.
fn quote_luau(v: &Value, out: &mut Vec<u8>, argno: usize) -> LuaResult<()> {
    let bytes = match v {
        Value::Str(s) => s.to_vec(),
        Value::Int(_) | Value::Num(_) => crate::value::tostring(v, true).into_bytes(),
        other => {
            return Err(lua_err(format!(
                "invalid argument #{} to 'format' (string expected, got {})",
                argno,
                other.type_name()
            )))
        }
    };
    out.push(b'"');
    for b in bytes {
        match b {
            b'"' | b'\\' | b'\n' => {
                out.push(b'\\');
                out.push(b);
            }
            b'\r' => out.extend_from_slice(b"\\r"),
            0 => out.extend_from_slice(b"\\000"),
            _ => out.push(b),
        }
    }
    out.push(b'"');
    Ok(())
}

fn quote_lua(v: &Value, out: &mut Vec<u8>, _luau: bool, argno: usize) -> LuaResult<()> {
    match v {
        Value::Nil => out.extend_from_slice(b"nil"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Int(n) => {
            if *n == i64::MIN {
                out.extend_from_slice(format!("0x{:x}", *n as u64).as_bytes());
            } else {
                out.extend_from_slice(n.to_string().as_bytes());
            }
        }
        Value::Num(n) => {
            if n.is_nan() {
                out.extend_from_slice(b"(0/0)");
            } else if n.is_infinite() {
                out.extend_from_slice(if *n > 0.0 { b"1e9999" } else { b"-1e9999" });
            } else {
                out.extend_from_slice(hex_float(*n).as_bytes());
            }
        }
        Value::Str(s) => {
            out.push(b'"');
            let mut k = 0usize;
            while k < s.len() {
                let b = s[k];
                match b {
                    b'"' | b'\\' | b'\n' => {
                        out.push(b'\\');
                        out.push(b);
                    }
                    0..=31 | 127 => {
                        let next_digit = s.get(k + 1).map(|c| c.is_ascii_digit()).unwrap_or(false);
                        if next_digit {
                            out.extend_from_slice(format!("\\{b:03}").as_bytes());
                        } else {
                            out.extend_from_slice(format!("\\{b}").as_bytes());
                        }
                    }
                    _ => out.push(b),
                }
                k += 1;
            }
            out.push(b'"');
        }
        _ => {
            return Err(lua_err(format!(
                "bad argument #{} to 'string.format' (value has no literal form)",
                argno
            )));
        }
    }
    Ok(())
}

fn format_fixed(n: f64, precision: usize) -> String {
    if n.is_nan() {
        return nan_text(n, false);
    }
    if n.is_infinite() {
        return if n < 0.0 { "-inf".into() } else { "inf".into() };
    }
    format!("{:.*}", precision, n)
}

fn format_exp(n: f64, precision: usize, upper: bool) -> String {
    if n.is_nan() {
        return nan_text(n, upper);
    }
    if n.is_infinite() {
        return if n < 0.0 { "-inf".into() } else { "inf".into() };
    }
    let neg = n.is_sign_negative();
    let sci = format!("{:.*e}", precision, n.abs());
    let (mantissa, exp_text) = sci.split_once('e').expect("scientific format");
    let exp: i32 = exp_text.parse().expect("exponent");
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(mantissa);
    out.push(if upper { 'E' } else { 'e' });
    out.push(if exp < 0 { '-' } else { '+' });
    if exp.abs() < 10 {
        out.push('0');
    }
    out.push_str(&exp.abs().to_string());
    out
}

fn s_find(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "find")?;
    let pat = arg_str(&args, 1, "find")?;
    let init = opt_int(i, &args, 2, "find", 1)?;
    let plain = arg(&args, 3).truthy();
    let start = if init < 0 {
        (s.len() as i64 + init + 1).max(1) as usize
    } else {
        init.max(1) as usize
    };
    if start > s.len() + 1 {
        return one(Value::Nil);
    }
    let begin = start - 1;
    if plain {
        let needle = &pat[..];
        if needle.is_empty() {
            return Ok(vec![Value::Int(start as i64), Value::Int(start as i64 - 1)]);
        }
        let hay = &s[begin..];
        if hay.len() >= needle.len() {
            for off in 0..=(hay.len() - needle.len()) {
                if &hay[off..off + needle.len()] == needle {
                    let a = begin + off + 1;
                    return Ok(vec![Value::Int(a as i64), Value::Int((begin + off + needle.len()) as i64)]);
                }
            }
        }
        return one(Value::Nil);
    }
    match pattern::find(&s, &pat, begin)? {
        Some(m) => {
            let mut out = vec![Value::Int(m.start as i64 + 1), Value::Int(m.end as i64)];
            if !m.captures.is_empty() {
                out.extend(pattern::capture_values(&m)?);
            }
            Ok(out)
        }
        None => one(Value::Nil),
    }
}

fn s_match(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "match")?;
    let pat = arg_str(&args, 1, "match")?;
    let init = opt_int(i, &args, 2, "match", 1)?;
    let start = if init < 0 {
        (s.len() as i64 + init + 1).max(1) as usize
    } else {
        init.max(1) as usize
    };
    if start > s.len() + 1 {
        return one(Value::Nil);
    }
    match pattern::find(&s, &pat, start - 1)? {
        Some(m) => {
            if m.captures.is_empty() {
                one(Value::str(m.whole(&s).to_vec()))
            } else {
                pattern::capture_values(&m)
            }
        }
        None => one(Value::Nil),
    }
}

fn s_gmatch(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "gmatch")?;
    let pat = arg_str(&args, 1, "gmatch")?;
    let iter = builtin(
        "gmatch_iter",
        vec![Value::Str(s), Value::Str(pat), Value::Int(0), Value::Nil],
        gmatch_iter,
    );
    one(iter)
}

fn gmatch_iter(i: &mut Interp, state: &mut Vec<Value>, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = state.first().cloned().unwrap_or(Value::Nil).as_bytes().unwrap_or_else(|| Rc::from(Vec::new().into_boxed_slice()));
    let pat = state.get(1).cloned().unwrap_or(Value::Nil).as_bytes().unwrap_or_else(|| Rc::from(Vec::new().into_boxed_slice()));
    let mut pos = state.get(2).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
    let last_match = state.get(3).and_then(|v| v.as_i64());
    if pos > s.len() {
        return one(Value::Nil);
    }
    // Lua's gmatch also refuses an empty match whose end equals the previous
    // match end, advancing one position instead of yielding it. Luau yields
    // that empty match, so the guard only applies to the Lua dialect.
    let found = loop {
        match pattern::find_raw(&s, &pat, pos)? {
            Some(m) if !i.luau && m.end == m.start && Some(m.end as i64) == last_match => {
                if m.end >= s.len() {
                    break None;
                }
                pos = m.end + 1;
            }
            other => break other,
        }
    };
    match found {
        Some(m) => {
            state[2] = Value::Int(if m.end == m.start { m.end as i64 + 1 } else { m.end as i64 });
            state[3] = Value::Int(m.end as i64);
            if m.captures.is_empty() {
                i.trace.borrow_mut().counters.stdlib_calls += 1;
                one(Value::str(m.whole(&s).to_vec()))
            } else {
                pattern::capture_values(&m)
            }
        }
        None => {
            state[2] = Value::Int(s.len() as i64 + 1);
            one(Value::Nil)
        }
    }
}

fn s_gsub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "gsub")?;
    let pat = arg_str(&args, 1, "gsub")?;
    let repl = arg(&args, 2);
    // Lua reads the replacement type before the limit but reports a bad
    // limit first, and it type-checks the replacement even when the pattern
    // never matches.
    let max = match args.get(3) {
        None | Some(Value::Nil) => i64::MAX,
        Some(v) => i.check_int(v, "gsub", 4)?,
    };
    match &repl {
        Value::Str(_)
        | Value::Int(_)
        | Value::Num(_)
        | Value::Table(_)
        | Value::Function(_)
        | Value::Native(_)
        | Value::Builtin(_) => {}
        _ => {
            return Err(lua_err(format!(
                "bad argument #3 to 'gsub' (string/function/table expected, got {})",
                arg_description(&args, 2)
            )))
        }
    }
    if max <= 0 {
        return Ok(vec![Value::Str(s), Value::Int(0)]);
    }
    let anchor = pat.first() == Some(&b'^');
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut pos = 0usize;
    let mut last_match: Option<usize> = None;
    let mut count = 0i64;
    while pos <= s.len() && count < max {
        let m = match pattern::find(&s, &pat, pos)? {
            Some(m) => m,
            None => break,
        };
        // Lua refuses an empty match that ends where the previous match
        // ended; the character is copied and scanning continues. Luau has no
        // such guard and replaces the empty match that immediately follows a
        // non-empty one, so the check is dialect-specific.
        if !i.luau && m.end == m.start && Some(m.end) == last_match {
            if pos < s.len() {
                out.push(s[pos]);
                pos += 1;
                continue;
            }
            break;
        }
        out.extend_from_slice(&s[pos..m.start]);
        let whole = m.whole(&s).to_vec();
        // Lua only pushes captures when the replacement actually asks for
        // one, so `gsub("abc", "(", "x")` succeeds with an empty match even
        // though the capture is never closed.
        let needs_captures = match &repl {
            Value::Str(t) => replacement_uses_captures(t),
            Value::Int(_) | Value::Num(_) => false,
            _ => true,
        };
        let caps = if needs_captures {
            pattern::capture_values(&m)?
        } else {
            Vec::new()
        };
        let replacement: Vec<u8> = match &repl {
            Value::Str(t) => substitute(t, &whole, &caps, i.luau)?,
            Value::Int(_) | Value::Num(_) => substitute(tostring(&repl, false).as_bytes(), &whole, &caps, i.luau)?,
            Value::Table(t) => {
                let key = caps.first().cloned().unwrap_or_else(|| Value::str(whole.clone()));
                // Lua's add_value performs an ordinary lua_gettable, so a
                // prototype __index drives the replacement map.
                let got = match LuaKey::from_value(&key) {
                    Some(_) => i.get_index(&Value::Table(t.clone()), &key)?,
                    None => Value::Nil,
                };
                if got.is_nil() || matches!(got, Value::Bool(false)) {
                    whole.clone()
                } else {
                    gsub_replacement_value(i, &got)?
                }
            }
            Value::Function(_) | Value::Native(_) | Value::Builtin(_) => {
                let call_args = if caps.is_empty() { vec![Value::str(whole.clone())] } else { caps.clone() };
                let r = i.call_value(&repl, call_args)?;
                let first = r.into_iter().next().unwrap_or(Value::Nil);
                if first.is_nil() || matches!(first, Value::Bool(false)) {
                    whole.clone()
                } else {
                    gsub_replacement_value(i, &first)?
                }
            }
            _ => return Err(lua_err("bad argument #3 to 'gsub' (string/function/table expected)")),
        };
        out.extend_from_slice(&replacement);
        if m.end == m.start {
            if m.start < s.len() {
                out.push(s[m.start]);
            }
            pos = m.start + 1;
        } else {
            pos = m.end;
        }
        last_match = Some(m.end);
        count += 1;
        if anchor {
            break;
        }
    }
    if pos < s.len() {
        out.extend_from_slice(&s[pos..]);
    }
    Ok(vec![Value::str(out), Value::Int(count)])
}

/// A gsub replacement may be a string or a number; Lua does not consult
/// `__tostring` and rejects any other result type.
fn gsub_replacement_value(i: &mut Interp, value: &Value) -> LuaResult<Vec<u8>> {
    match value {
        Value::Str(s) => Ok(s.to_vec()),
        Value::Int(_) | Value::Num(_) => Ok(tostring(value, i.luau).into_bytes()),
        other => Err(lua_err(format!("invalid replacement value (a {})", other.type_name()))),
    }
}

/// Whether a gsub replacement string refers to a capture (`%1`..`%9`).
fn replacement_uses_captures(t: &[u8]) -> bool {
    let mut k = 0;
    while k < t.len() {
        if t[k] == b'%' {
            if k + 1 < t.len() && (b'1'..=b'9').contains(&t[k + 1]) {
                return true;
            }
            k += 2;
        } else {
            k += 1;
        }
    }
    false
}

fn substitute(t: &[u8], whole: &[u8], caps: &[Value], luau: bool) -> LuaResult<Vec<u8>> {
    let mut out = Vec::with_capacity(t.len());
    let mut k = 0;
    while k < t.len() {
        if t[k] == b'%' {
            if k + 1 >= t.len() {
                return Err(lua_err("invalid use of '%' in replacement string"));
            }
            let c = t[k + 1];
            if c == b'%' {
                out.push(b'%');
                k += 2;
                continue;
            }
            if c == b'0' {
                out.extend_from_slice(whole);
                k += 2;
                continue;
            }
            if c.is_ascii_digit() {
                let idx = (c - b'1') as usize;
                // Lua's push_onecapture treats capture index zero as the whole
                // match, and a replacement `%1` on a pattern with no captures
                // lands on that index: it substitutes the whole match instead
                // of raising. `%2` and above stay invalid.
                if caps.is_empty() && idx == 0 {
                    out.extend_from_slice(whole);
                    k += 2;
                    continue;
                }
                if let Some(Value::Str(s)) = caps.get(idx) {
                    out.extend_from_slice(s);
                } else if let Some(v) = caps.get(idx) {
                    out.extend_from_slice(tostring(v, false).as_bytes());
                } else {
                    // Luau's replacement expansion drops the capture number
                    // from the message; Lua names it.
                    return Err(lua_err(if luau {
                        "invalid capture index".to_string()
                    } else {
                        format!("invalid capture index %{}", c as char)
                    }));
                }
                k += 2;
                continue;
            }
            return Err(lua_err("invalid use of '%' in replacement string"));
        }
        out.push(t[k]);
        k += 1;
    }
    Ok(out)
}

fn s_split(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "split")?;
    let sep = arg_str(&args, 1, "split")?;
    // Luau accepts an optional cap on the number of returned parts; the last
    // part then holds the unsplit remainder. -1 means no cap.
    let max_parts = opt_int(i, &args, 2, "split", -1)?;
    let mut parts: Vec<Value> = Vec::new();
    if sep.is_empty() {
        for b in s.iter() {
            parts.push(Value::str(vec![*b]));
        }
    } else {
        let mut start = 0usize;
        let mut k = 0usize;
        while k + sep.len() <= s.len() {
            if max_parts >= 0 && parts.len() as i64 + 1 >= max_parts {
                break;
            }
            if &s[k..k + sep.len()] == &sep[..] {
                parts.push(Value::str(&s[start..k]));
                k += sep.len();
                start = k;
            } else {
                k += 1;
            }
        }
        parts.push(Value::str(&s[start..]));
    }
    // Luau returns one table, not one value per part.
    let mut table = Table::new();
    table.array = parts;
    one(Value::Table(Rc::new(RefCell::new(table))))
}

/// `string.dump(f [, strip])`.
///
/// A Lua closure is serialised into an opaque chunk that `load` accepts back.
/// The sandbox has no bytecode compiler, so the chunk is a synthetic prototype
/// handle rather than reference bytecode: it is stable for one prototype within
/// a run and distinct prototypes serialise to distinct strings. A C function
/// cannot be dumped, exactly as in the reference. Luau has no `string.dump`,
/// so its library surface removes the field.
fn s_dump(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let function = match args.first() {
        Some(Value::Function(f)) => f.clone(),
        Some(Value::Native(_)) | Some(Value::Builtin(_)) => {
            return Err(lua_err("unable to dump given function"));
        }
        Some(other) => {
            return Err(lua_err(format!(
                "bad argument #1 to 'dump' (function expected, got {})",
                other.type_name()
            )));
        }
        None => {
            return Err(lua_err(
                "bad argument #1 to 'dump' (function expected, got no value)",
            ));
        }
    };
    Ok(vec![Value::str(i.dump_function(&function))])
}



// ---------------------------------------------------------------------------
// Table library
// ---------------------------------------------------------------------------

/// Length of a table-library subject.
///
/// Lua 5.4's `aux_getn` uses the `#` operator, so a `__len` metamethod is
/// honoured and its result must be an integer. Luau's table library uses the
/// raw length instead, matching `lua_objlen`.
fn table_len(i: &mut Interp, t: &TableRef) -> LuaResult<i64> {
    if !i.luau {
        let mm = t.borrow().get_metamethod("__len");
        if let Some(mm) = mm {
            let r = i.call_value(&mm, vec![Value::Table(t.clone())])?;
            let value = r.into_iter().next().unwrap_or(Value::Nil);
            return match value {
                Value::Int(n) => Ok(n),
                Value::Num(n)
                    if n.fract() == 0.0
                        && n >= i64::MIN as f64
                        && n < 9_223_372_036_854_775_808.0 =>
                {
                    Ok(n as i64)
                }
                _ => Err(lua_err("object length is not an integer")),
            };
        }
    }
    if t.borrow().has_holes() {
        i.note_simulated("length of a table with holes");
    }
    Ok(t.borrow().length())
}

/// Read one integer-keyed cell for the table library.
///
/// Lua 5.4 indexes through `lua_geti`, which follows `__index`; Luau reads the
/// raw slot. A proxy table therefore supports the library functions in Lua
/// mode exactly as it does in the reference interpreter.
fn table_get(i: &mut Interp, t: &TableRef, key: i64) -> LuaResult<Value> {
    if i.luau {
        Ok(t.borrow().get(&LuaKey::Int(key)))
    } else {
        i.get_index(&Value::Table(t.clone()), &Value::Int(key))
    }
}

/// Write one integer-keyed cell for the table library.
///
/// Lua 5.4 writes through `lua_seti`, so `__newindex` is honoured; Luau writes
/// the raw slot. Library tables the sandbox marks readonly stay protected.
fn table_set(i: &mut Interp, t: &TableRef, key: i64, value: Value) -> LuaResult<()> {
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    if i.luau {
        t.borrow_mut().set(LuaKey::Int(key), value);
        Ok(())
    } else {
        i.set_index(&Value::Table(t.clone()), &Value::Int(key), value)
    }
}

fn t_insert(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "table.insert")?;
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    let n = table_len(i, &t)?;
    if args.len() == 2 {
        let v = arg(&args, 1);
        table_set(i, &t, n + 1, v)?;
        return Ok(vec![]);
    }
    if args.len() != 3 {
        // Lua accepts exactly table+value or table+position+value.
        return Err(lua_err("wrong number of arguments to 'insert'"));
    }
    let pos = i.check_int(&args[1], "table.insert", 2)?;
    let v = arg(&args, 2);
    if i.luau {
        // Luau truncates the position and only shifts when it names an
        // existing slot; a negative or too-large position is stored directly
        // and may leave a hole. Lua rejects it instead.
        if pos >= 1 && pos <= n {
            for k in (pos..=n).rev() {
                let prev = table_get(i, &t, k)?;
                table_set(i, &t, k + 1, prev)?;
            }
        }
        table_set(i, &t, pos, v)?;
        return Ok(vec![]);
    }
    if pos < 1 || pos > n + 1 {
        return Err(lua_err(
            "bad argument #2 to 'table.insert' (position out of bounds)",
        ));
    }
    for k in (pos..=n).rev() {
        let prev = table_get(i, &t, k)?;
        table_set(i, &t, k + 1, prev)?;
    }
    table_set(i, &t, pos, v)?;
    Ok(vec![])
}

fn t_remove(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "remove")?;
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    let n = table_len(i, &t)?;
    let pos = match args.get(1) {
        None | Some(Value::Nil) => n,
        Some(v) => i.check_int(v, "table.remove", 2)?,
    };
    if i.luau {
        // Luau returns no values for a position outside the array; Lua raises.
        if pos < 1 || pos > n {
            return Ok(vec![]);
        }
    } else if pos != n && (pos < 1 || pos > n + 1) {
        // Lua 5.4 accepts `pos == size` without bounds checking, which makes
        // `table.remove(t, 0)` legal for an empty table.
        return Err(lua_err(
            "bad argument #2 to 'table.remove' (position out of bounds)",
        ));
    }
    // Lua reads the removed slot first, shifts the tail down and finally
    // writes nil at the position the loop stopped at. For `pos == size + 1`
    // that final write is at `size + 1`, and the returned value is whatever
    // the read produced (possibly through __index).
    let removed = table_get(i, &t, pos)?;
    let mut at = pos;
    while at < n {
        let next = table_get(i, &t, at + 1)?;
        table_set(i, &t, at, next)?;
        at += 1;
    }
    table_set(i, &t, at, Value::Nil)?;
    one(removed)
}

fn t_concat(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "concat")?;
    // Lua strings are byte sequences, not UTF-8. Building the result as bytes
    // is required: a lossy conversion would replace every byte in 0x80..=0xFF
    // with U+FFFD, so a decoder that concatenates binary chunks would produce
    // a different string than the interpreter it was extracted from.
    let sep: Vec<u8> = match args.get(1) {
        None | Some(Value::Nil) => Vec::new(),
        Some(v) => expect_string(v, "concat", 2)
            .map(|bytes| bytes.to_vec())
            .map_err(|_| {
                lua_err(format!(
                    "bad argument #2 to 'table.concat' (string expected, got {})",
                    v.type_name()
                ))
            })?,
    };
    let i0 = opt_int(i, &args, 2, "concat", 1)?;
    let i1 = match args.get(3) {
        None | Some(Value::Nil) => table_len(i, &t)?,
        Some(v) => i.check_int(v, "concat", 4)?,
    };
    let mut out: Vec<u8> = Vec::new();
    for k in i0..=i1 {
        if k > i0 {
            out.extend_from_slice(&sep);
        }
        let v = table_get(i, &t, k)?;
        match &v {
            Value::Str(s) => out.extend_from_slice(s),
            Value::Int(_) | Value::Num(_) => {
                if matches!(&v, Value::Num(n) if n.is_nan()) {
                    i.note_simulated("text of a NaN value");
                }
                out.extend_from_slice(tostring(&v, i.luau).as_bytes())
            }
            other => {
                return Err(lua_err(format!(
                    "invalid value ({}) at index {} in table for 'concat'",
                    other.type_name(),
                    k
                )))
            }
        }
    }
    one(Value::str(out))
}

fn t_sort(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "sort")?;
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    let comp = args.get(1).cloned().filter(|v| !v.is_nil());
    if let Some(c) = &comp {
        if !matches!(c, Value::Function(_) | Value::Native(_) | Value::Builtin(_)) {
            return Err(lua_err(format!(
                "bad argument #2 to 'table.sort' (function expected, got {})",
                c.type_name()
            )));
        }
    }
    let n = table_len(i, &t)?;
    if n > 1_000_000 {
        return Err(LuaError::fatal(ErrorKind::Budget, "table too large to sort").into());
    }
    let mut items: Vec<Value> = Vec::new();
    for k in 1..=n {
        items.push(table_get(i, &t, k)?);
    }
    if n > 1 {
        sort_aux(i, &mut items, 1, n as usize, comp.as_ref())?;
    }
    for (idx, v) in items.into_iter().enumerate() {
        table_set(i, &t, idx as i64 + 1, v)?;
    }
    Ok(vec![])
}

fn sort_comp_value(i: &mut Interp, a: &Value, b: &Value, comp: Option<&Value>) -> LuaResult<bool> {
    match comp {
        Some(c) => {
            let r = i.call_value(c, vec![a.clone(), b.clone()])?;
            Ok(r.first().map(|v| v.truthy()).unwrap_or(false))
        }
        None => i.less_than(a, b),
    }
}

/// Lua 5.4's quicksort (ltablib.c). The exact pivot/partition sequence is kept
/// because it determines when an inconsistent comparator is reported:
/// "invalid order function for sorting".
fn sort_aux(
    i: &mut Interp,
    items: &mut [Value],
    lo: usize,
    up: usize,
    comp: Option<&Value>,
) -> LuaResult<()> {
    let mut lo = lo;
    let mut up = up;
    while lo < up {
        if sort_comp_value(i, &items[up - 1], &items[lo - 1], comp)? {
            items.swap(lo - 1, up - 1);
        }
        if up - lo == 1 {
            return Ok(());
        }
        let mut p = (lo + up) / 2;
        if sort_comp_value(i, &items[p - 1], &items[lo - 1], comp)? {
            items.swap(p - 1, lo - 1);
        } else if sort_comp_value(i, &items[up - 1], &items[p - 1], comp)? {
            items.swap(p - 1, up - 1);
        }
        if up - lo == 2 {
            return Ok(());
        }
        items.swap(p - 1, up - 2);
        p = sort_partition(i, items, lo, up, comp)?;
        if p - lo < up - p {
            sort_aux(i, items, lo, p - 1, comp)?;
            lo = p + 1;
        } else {
            sort_aux(i, items, p + 1, up, comp)?;
            up = p - 1;
        }
    }
    Ok(())
}

fn sort_partition(
    i: &mut Interp,
    items: &mut [Value],
    lo: usize,
    up: usize,
    comp: Option<&Value>,
) -> LuaResult<usize> {
    // a[up - 1] (1-based) is the pivot, i.e. index up - 2 in the vector.
    let pivot = items[up - 2].clone();
    let mut a = lo;
    let mut b = up - 1;
    loop {
        loop {
            a += 1;
            if !sort_comp_value(i, &items[a - 1], &pivot, comp)? {
                break;
            }
            if a == up - 1 {
                return Err(lua_err("invalid order function for sorting"));
            }
        }
        loop {
            b -= 1;
            if !sort_comp_value(i, &pivot, &items[b - 1], comp)? {
                break;
            }
            if b < a {
                return Err(lua_err("invalid order function for sorting"));
            }
        }
        if b < a {
            items.swap(up - 2, a - 1);
            return Ok(a);
        }
        items.swap(a - 1, b - 1);
    }
}

fn t_pack(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Like lua_createtable(L, n, 1): the array part is sized to n even when
    // an argument is nil, so '#' is n when the last slot is non-nil.
    let mut t = Table::new();
    t.array.resize(args.len(), Value::Nil);
    for (k, v) in args.iter().enumerate() {
        if !v.is_nil() {
            t.array[k] = v.clone();
        }
    }
    t.set_str("n", Value::Int(args.len() as i64));
    one(Value::Table(Rc::new(RefCell::new(t))))
}

fn t_move(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a1 = arg_table(&args, 0, "move")?;
    let f = arg_int(i, &args, 1, "move")?;
    let e = arg_int(i, &args, 2, "move")?;
    let t = arg_int(i, &args, 3, "move")?;
    let a2 = match args.get(4) {
        None | Some(Value::Nil) => a1.clone(),
        Some(v) => expect_table(v, "move", 5)?,
    };
    if e >= f {
        // Lua's own overflow guards, evaluated without overflowing the host:
        // f > 0 || e < LUA_MAXINTEGER + f, then the destination-range check.
        if f <= 0 && e as i128 >= i64::MAX as i128 + f as i128 {
            return Err(lua_err("bad argument #3 to 'table.move' (too many elements to move)"));
        }
        let count = e as i128 - f as i128 + 1;
        if t as i128 > i64::MAX as i128 - count + 1 {
            return Err(lua_err("bad argument #4 to 'table.move' (destination wrap around)"));
        }
        // The sandbox keeps a tighter bound than Lua's address space; this is
        // a resource limit, so it stays fatal rather than being catchable.
        if count > 1_000_000 {
            return Err(LuaError::fatal(ErrorKind::Budget, "too many elements to move").into());
        }
        if a2.borrow().readonly {
            return Err(lua_err("attempt to modify a readonly table"));
        }
        let count = count as i64;
        if Rc::ptr_eq(&a1, &a2) && t > f && t <= e {
            for k in (0..count).rev() {
                let v = table_get(i, &a1, f + k)?;
                table_set(i, &a2, t + k, v)?;
            }
        } else {
            for k in 0..count {
                let v = table_get(i, &a1, f + k)?;
                table_set(i, &a2, t + k, v)?;
            }
        }
    }
    one(Value::Table(a2))
}

/// Luau's deprecated `table.getn`: the length operator.
fn t_getn(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "getn")?;
    let n = t.borrow().length();
    one(Value::Int(n))
}

/// Luau's deprecated `table.maxn`: the largest positive numeric key, as a
/// number, or zero when there is none.
fn t_maxn(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "maxn")?;
    let t = t.borrow();
    let mut max = 0f64;
    for (key, value) in t.entries() {
        if value.is_nil() {
            continue;
        }
        let key = match key {
            Value::Int(n) => n as f64,
            Value::Num(n) => n,
            _ => continue,
        };
        if key > max {
            max = key;
        }
    }
    // Lua 5.1 has only doubles, but the engine follows the Lua 5.3+ number
    // model and reports an integral result as an integer on the Lua surface.
    one(num_value(i, max))
}

/// Luau's deprecated `table.foreach`: call `f(key, value)` for every entry and
/// return the first non-nil result.
fn t_foreach(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "foreach")?;
    let f = arg(&args, 1);
    if f.as_function().is_none() && !matches!(f, Value::Native(_) | Value::Builtin(_)) {
        return Err(lua_err("bad argument #2 to 'foreach' (function expected)"));
    }
    let entries = t.borrow().entries();
    for (key, value) in entries {
        let result = i.call_value(&f, vec![key, value])?;
        if let Some(first) = result.into_iter().next() {
            if !first.is_nil() {
                return Ok(vec![first]);
            }
        }
    }
    Ok(Vec::new())
}

/// Luau's deprecated `table.foreachi`: the same contract over `1..#t`.
fn t_foreachi(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "foreachi")?;
    let f = arg(&args, 1);
    if f.as_function().is_none() && !matches!(f, Value::Native(_) | Value::Builtin(_)) {
        return Err(lua_err("bad argument #2 to 'foreachi' (function expected)"));
    }
    let n = t.borrow().length();
    for index in 1..=n {
        let value = t.borrow().get(&LuaKey::Int(index));
        let result = i.call_value(&f, vec![Value::Int(index), value])?;
        if let Some(first) = result.into_iter().next() {
            if !first.is_nil() {
                return Ok(vec![first]);
            }
        }
    }
    Ok(Vec::new())
}

fn t_create(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = opt_int(i, &args, 0, "create", 0)?;
    if n < 0 || n > 16_000_000 {
        return Err(lua_err("table.create: size out of range"));
    }
    let fill = arg(&args, 1);
    let mut t = Table::new();
    if !fill.is_nil() {
        for k in 1..=n {
            t.set_int(k, fill.clone());
        }
    }
    one(Value::Table(Rc::new(RefCell::new(t))))
}

fn t_find(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "find")?;
    let needle = arg(&args, 1);
    let init = opt_int(i, &args, 2, "find", 1)?;
    let n = t.borrow().length();
    let start = if init < 0 { n + init + 1 } else { init }.max(1);
    for k in start..=n {
        if t.borrow().get(&LuaKey::Int(k)).raw_eq(&needle) {
            return one(Value::Int(k));
        }
    }
    one(Value::Nil)
}

fn t_clear(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "clear")?;
    if t.borrow().readonly {
        return Err(lua_err("attempt to modify a readonly table"));
    }
    t.borrow_mut().array.clear();
    t.borrow_mut().hash.clear();
    Ok(vec![])
}

/// Whether a table's metatable hides itself behind `__metatable`.
///
/// `table.freeze` and `table.clone` refuse such a table in the reference,
/// because either operation would make the protected metatable observable.
fn protected_metatable(t: &TableRef) -> bool {
    match t.borrow().metatable.clone() {
        Some(mt) => !mt.borrow().get_str("__metatable").is_nil(),
        None => false,
    }
}

fn t_freeze(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "freeze")?;
    // The reference refuses a second freeze instead of quietly succeeding, so
    // a script that guards with `if not table.isfrozen(t)` observes the same
    // control flow here.
    if t.borrow().readonly {
        return Err(lua_err("invalid argument #1 to 'freeze' (table is already frozen)"));
    }
    // A protected metatable is not exposed through freezing either.
    if protected_metatable(&t) {
        return Err(lua_err(
            "invalid argument #1 to 'freeze' (table has a protected metatable)",
        ));
    }
    t.borrow_mut().readonly = true;
    one(Value::Table(t))
}

fn t_isfrozen(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "isfrozen")?;
    let frozen = t.borrow().readonly;
    one(Value::Bool(frozen))
}

fn t_clone(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = arg_table(&args, 0, "clone")?;
    // A protected metatable is never copied out, so the reference refuses the
    // clone instead of exposing it.
    if protected_metatable(&t) {
        return Err(lua_err(
            "invalid argument #1 to 'clone' (table has a protected metatable)",
        ));
    }
    // A clone is always mutable, even when the source is frozen: the Luau
    // manual states that `table.clone` produces a writable shallow copy with
    // the same metatable.
    let mut snap = t.borrow().clone();
    snap.readonly = false;
    one(Value::Table(Rc::new(RefCell::new(snap))))
}

// ---------------------------------------------------------------------------
// Math library
// ---------------------------------------------------------------------------

fn num_value(i: &Interp, n: f64) -> Value {
    // Lua's pushnumint() converts an integral result whenever
    // lua_numbertointeger() accepts it: the whole lua_Integer range
    // [-2^63, 2^63), not only the range where an f64 is an exact decimal
    // integer. 2^53 is a representation limit, not the subtype limit.
    if !i.luau {
        if let Some(n) = baka_ir::num::float_to_int(n) {
            return Value::Int(n);
        }
    }
    Value::Num(n)
}

fn m_abs(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0) {
        Value::Int(n) => one(Value::Int(n.wrapping_abs())),
        v => {
            let n = expect_number(&v, "abs", 1)?;
            one(Value::Num(n.abs()))
        }
    }
}

fn m_ceil(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0) {
        Value::Int(n) => one(Value::Int(n)),
        v => {
            let n = expect_number(&v, "ceil", 1)?;
            one(num_value(i, n.ceil()))
        }
    }
}

fn m_floor(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0) {
        Value::Int(n) => one(Value::Int(n)),
        v => {
            let n = expect_number(&v, "floor", 1)?;
            one(num_value(i, n.floor()))
        }
    }
}

macro_rules! math1 {
    ($name:ident, $label:literal, $f:expr) => {
        fn $name(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
            let n = arg_num(&args, 0, $label)?;
            let f: fn(f64) -> f64 = $f;
            one(Value::Num(f(n)))
        }
    };
}

math1!(m_sqrt, "sqrt", |n| n.sqrt());
math1!(m_sin, "sin", |n| n.sin());
math1!(m_cos, "cos", |n| n.cos());
math1!(m_sinh, "sinh", |n| n.sinh());
math1!(m_cosh, "cosh", |n| n.cosh());
math1!(m_tanh, "tanh", |n| n.tanh());
math1!(m_tan, "tan", |n| n.tan());
math1!(m_asin, "asin", |n| n.asin());
math1!(m_acos, "acos", |n| n.acos());

math1!(m_exp, "exp", |n| n.exp());

fn m_atan(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let y = arg_num(&args, 0, "atan")?;
    match args.get(1) {
        None | Some(Value::Nil) => one(Value::Num(y.atan())),
        Some(x) => one(Value::Num(y.atan2(expect_number(x, "atan", 2)?))),
    }
}

fn m_atan2(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let y = arg_num(&args, 0, "atan2")?;
    let x = arg_num(&args, 1, "atan2")?;
    one(Value::Num(y.atan2(x)))
}

fn m_log(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = arg_num(&args, 0, "log")?;
    match args.get(1) {
        None | Some(Value::Nil) => one(Value::Num(x.ln())),
        Some(b) => {
            let base = expect_number(b, "log", 2)?;
            one(Value::Num(log_with_base(x, base, i.luau)))
        }
    }
}

/// `math.log(x, base)` exactly as the reference computes it.
///
/// On Windows PUC Lua's `luaconf.h` defines `LUA_USE_C89` ("broadly, Windows
/// is C89"), which compiles out the `log2` shortcut, so a base-2 logarithm is
/// the expression `log(x)/log(2)`. That expression differs by one ulp from the
/// C `log2` for inputs such as 10, and the difference is observable through
/// equality and `string.format("%a")`. Every other platform keeps the
/// shortcut, and Luau keeps it on Windows too because it does not inherit the
/// PUC Lua configuration. Reproduce the reference expression for the dialect
/// and platform instead of picking one "more accurate" form everywhere.
fn log_with_base(x: f64, base: f64, luau: bool) -> f64 {
    if base == 2.0 {
        if luau {
            x.log2()
        } else {
            #[cfg(windows)]
            {
                x.ln() / 2f64.ln()
            }
            #[cfg(not(windows))]
            {
                x.log2()
            }
        }
    } else if base == 10.0 {
        x.log10()
    } else {
        x.ln() / base.ln()
    }
}

fn m_log10(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Num(arg_num(&args, 0, "log10")?.log10()))
}

fn m_pow(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a = arg_num(&args, 0, "pow")?;
    let b = arg_num(&args, 1, "pow")?;
    one(Value::Num(a.powf(b)))
}

fn m_fmod(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Indexing args directly would panic on a missing operand instead of
    // raising a catchable Lua error.
    if let (Some(Value::Int(a)), Some(Value::Int(b))) = (args.first(), args.get(1)) {
        if *b == 0 {
            return Err(lua_err("bad argument #2 to 'math.fmod' (zero)"));
        }
        if *b == -1 {
            return one(Value::Int(0));
        }
        return one(Value::Int(a % b));
    }
    // The reference implementation evaluates its two luaL_checknumber calls
    // as C arguments, which is right-to-left on the Windows builds BAKA
    // targets: a missing second operand is reported even when both are absent.
    let b = match args.get(1) {
        Some(v) => expect_number(v, "math.fmod", 2)?,
        None => return Err(number_argument_error(i.luau, "math.fmod", 2)),
    };
    let a = match args.first() {
        Some(v) => expect_number(v, "math.fmod", 1)?,
        None => return Err(number_argument_error(i.luau, "math.fmod", 1)),
    };
    one(Value::Num(a % b))
}

fn m_modf(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(n) = arg(&args, 0).as_i64() {
        return Ok(vec![Value::Int(n), Value::Num(0.0)]);
    }
    let n = arg_num(&args, 0, "modf")?;
    let ip = if n < 0.0 { n.ceil() } else { n.floor() };
    let frac = if n == ip { 0.0 } else { n - ip };
    Ok(vec![num_value(i, ip), Value::Num(frac)])
}

/// `math.max` and `math.min` compare with the language's `<`, so strings
/// order lexicographically, `__lt` is obeyed, and a mixed comparison raises
/// the same order error as the operator with the operands in argument order.
fn m_max(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return Err(lua_err("bad argument #1 to 'max' (value expected)"));
    }
    let mut best = args[0].clone();
    for v in &args[1..] {
        if i.less_than(&best, v)? {
            best = v.clone();
        }
    }
    one(best)
}

fn m_min(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return Err(lua_err("bad argument #1 to 'min' (value expected)"));
    }
    let mut best = args[0].clone();
    for v in &args[1..] {
        if i.less_than(v, &best)? {
            best = v.clone();
        }
    }
    one(best)
}

fn m_round(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = arg_num(&args, 0, "round")?;
    // C's `round`: halfway cases away from zero, and an exact identity for
    // values that are already integral (including the huge ones).
    one(num_value(i, n.round()))
}

fn m_isnan(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Bool(arg_num(&args, 0, "isnan")?.is_nan()))
}

fn m_isinf(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Bool(arg_num(&args, 0, "isinf")?.is_infinite()))
}

fn m_isfinite(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Bool(arg_num(&args, 0, "isfinite")?.is_finite()))
}

fn m_sign(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = arg_num(&args, 0, "sign")?;
    one(Value::Num(if n > 0.0 { 1.0 } else if n < 0.0 { -1.0 } else { 0.0 }))
}

fn m_clamp(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = arg_num(&args, 0, "clamp")?;
    let lo = arg_num(&args, 1, "clamp")?;
    let hi = arg_num(&args, 2, "clamp")?;
    // Luau demands `min <= max`; a NaN bound fails that comparison and raises.
    if i.luau && !(lo <= hi) {
        return Err(lua_err("invalid argument #3 to 'clamp' (max must be greater than or equal to min)"));
    }
    // Comparisons, not `f64::max`/`min`: a NaN value has to pass through, and
    // the Rust helpers would replace it with a bound.
    let mut r = if n < lo { lo } else { n };
    r = if r > hi { hi } else { r };
    one(num_value(i, r))
}

fn m_map(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = arg_num(&args, 0, "map")?;
    let in0 = arg_num(&args, 1, "map")?;
    let in1 = arg_num(&args, 2, "map")?;
    let out0 = arg_num(&args, 3, "map")?;
    let out1 = arg_num(&args, 4, "map")?;
    // No special case for an empty input range: Luau divides and lets the
    // result be an infinity or a NaN, which a script can observe.
    one(Value::Num(out0 + (n - in0) * (out1 - out0) / (in1 - in0)))
}

fn m_lerp(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a = arg_num(&args, 0, "lerp")?;
    let b = arg_num(&args, 1, "lerp")?;
    let t = arg_num(&args, 2, "lerp")?;
    // Luau returns b exactly at t == 1, which matters for values where
    // a + (b - a) would round differently.
    let r = if t == 1.0 { b } else { a + (b - a) * t };
    one(Value::Num(r))
}

/// Luau's Perlin permutation and gradient tables. `math.noise` is a pure,
/// deterministic function of its coordinates, so the sandbox reproduces the
/// reference stream exactly instead of hashing the inputs.
const PERLIN_HASH: [u8; 257] = [
    151, 160, 137, 91, 90, 15, 131, 13, 201, 95, 96, 53, 194, 233, 7, 225,
    140, 36, 103, 30, 69, 142, 8, 99, 37, 240, 21, 10, 23, 190, 6, 148,
    247, 120, 234, 75, 0, 26, 197, 62, 94, 252, 219, 203, 117, 35, 11, 32,
    57, 177, 33, 88, 237, 149, 56, 87, 174, 20, 125, 136, 171, 168, 68, 175,
    74, 165, 71, 134, 139, 48, 27, 166, 77, 146, 158, 231, 83, 111, 229, 122,
    60, 211, 133, 230, 220, 105, 92, 41, 55, 46, 245, 40, 244, 102, 143, 54,
    65, 25, 63, 161, 1, 216, 80, 73, 209, 76, 132, 187, 208, 89, 18, 169,
    200, 196, 135, 130, 116, 188, 159, 86, 164, 100, 109, 198, 173, 186, 3, 64,
    52, 217, 226, 250, 124, 123, 5, 202, 38, 147, 118, 126, 255, 82, 85, 212,
    207, 206, 59, 227, 47, 16, 58, 17, 182, 189, 28, 42, 223, 183, 170, 213,
    119, 248, 152, 2, 44, 154, 163, 70, 221, 153, 101, 155, 167, 43, 172, 9,
    129, 22, 39, 253, 19, 98, 108, 110, 79, 113, 224, 232, 178, 185, 112, 104,
    218, 246, 97, 228, 251, 34, 242, 193, 238, 210, 144, 12, 191, 179, 162, 241,
    81, 51, 145, 235, 249, 14, 239, 107, 49, 192, 214, 31, 181, 199, 106, 157,
    184, 84, 204, 176, 115, 121, 50, 45, 127, 4, 150, 254, 138, 236, 205, 93,
    222, 114, 67, 29, 24, 72, 243, 141, 128, 195, 78, 66, 215, 61, 156, 180,
    151,
];

const PERLIN_GRAD: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

fn perlin_fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn perlin_lerp(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

fn perlin_grad(hash: u8, x: f32, y: f32, z: f32) -> f32 {
    let g = &PERLIN_GRAD[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

/// The interpolated Perlin value Luau's `math.noise` returns, computed in
/// single precision exactly like the reference implementation.
fn perlin(x: f32, y: f32, z: f32) -> f32 {
    let xflr = x.floor();
    let yflr = y.floor();
    let zflr = z.floor();
    let xi = (xflr as i32 & 255) as usize;
    let yi = (yflr as i32 & 255) as usize;
    let zi = (zflr as i32 & 255) as usize;
    let xf = x - xflr;
    let yf = y - yflr;
    let zf = z - zflr;
    let u = perlin_fade(xf);
    let v = perlin_fade(yf);
    let w = perlin_fade(zf);
    let p = &PERLIN_HASH;
    let a = (p[xi] as usize + yi) & 255;
    let aa = (p[a] as usize + zi) & 255;
    let ab = (p[a + 1] as usize + zi) & 255;
    let b = (p[xi + 1] as usize + yi) & 255;
    let ba = (p[b] as usize + zi) & 255;
    let bb = (p[b + 1] as usize + zi) & 255;
    let la = perlin_lerp(u, perlin_grad(p[aa], xf, yf, zf), perlin_grad(p[ba], xf - 1.0, yf, zf));
    let lb = perlin_lerp(
        u,
        perlin_grad(p[ab], xf, yf - 1.0, zf),
        perlin_grad(p[bb], xf - 1.0, yf - 1.0, zf),
    );
    let la1 = perlin_lerp(
        u,
        perlin_grad(p[aa + 1], xf, yf, zf - 1.0),
        perlin_grad(p[ba + 1], xf - 1.0, yf, zf - 1.0),
    );
    let lb1 = perlin_lerp(
        u,
        perlin_grad(p[ab + 1], xf, yf - 1.0, zf - 1.0),
        perlin_grad(p[bb + 1], xf - 1.0, yf - 1.0, zf - 1.0),
    );
    perlin_lerp(w, perlin_lerp(v, la, lb), perlin_lerp(v, la1, lb1))
}

fn m_noise(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = arg_num(&args, 0, "noise")?;
    // `math.noise(x)` is a 2D slice of the same 3D field: an absent or nil y
    // and z are zero, matching Luau's `lua_tonumberx`.
    let y = match args.get(1) {
        None | Some(Value::Nil) => 0.0,
        Some(_) => arg_num(&args, 1, "noise")?,
    };
    let z = match args.get(2) {
        None | Some(Value::Nil) => 0.0,
        Some(_) => arg_num(&args, 2, "noise")?,
    };
    one(Value::Num(perlin(x as f32, y as f32, z as f32) as f64))
}

fn m_rad(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Num(arg_num(&args, 0, "rad")?.to_radians()))
}

fn m_deg(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Num(arg_num(&args, 0, "deg")?.to_degrees()))
}

fn m_tointeger(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = arg(&args, 0);
    let converted = match &v {
        Value::Int(n) => Some(*n),
        Value::Num(n) => exact_integer(*n),
        Value::Str(s) => match parse_number_bytes(s) {
            Some(Number::Int(n)) => Some(n),
            Some(Number::Num(n)) => exact_integer(n),
            None => None,
        },
        _ => None,
    };
    match converted {
        Some(n) => one(Value::Int(n)),
        None => one(Value::Nil),
    }
}

fn exact_integer(n: f64) -> Option<i64> {
    baka_ir::num::float_to_int(n)
}

fn m_tofloat(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0).as_f64() {
        Some(n) => one(Value::Num(n)),
        None => one(Value::Nil),
    }
}

fn m_type(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match arg(&args, 0) {
        Value::Int(_) => one(Value::from_str("integer")),
        Value::Num(_) => one(Value::from_str("float")),
        _ => one(Value::Nil),
    }
}

fn m_ult(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a = arg_int(i, &args, 0, "ult")? as u64;
    let b = arg_int(i, &args, 1, "ult")? as u64;
    one(Value::Bool(a < b))
}

/// Portable `frexp`: split a finite number into a mantissa in `[0.5, 1)` and a
/// binary exponent without relying on the host C library. Subnormals are
/// scaled into the normal range first, so the result is exact for every finite
/// input, including powers of two.
fn frexp_parts(n: f64) -> (f64, i64) {
    if n == 0.0 {
        return (n, 0);
    }
    let (value, adjust) = if n.abs() < f64::MIN_POSITIVE { (n * 2f64.powi(64), 64) } else { (n, 0) };
    let bits = value.to_bits();
    let sign = bits & (1u64 << 63);
    let exp_raw = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let mantissa = f64::from_bits(sign | (1022u64 << 52) | frac);
    (mantissa, exp_raw - 1022 - adjust)
}

fn m_frexp(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = arg_num(&args, 0, "frexp")?;
    if !n.is_finite() {
        // C leaves the exponent of a non-finite value unspecified; the host
        // library returns an arbitrary value here, so the sandbox fixes it at
        // zero and reports the difference instead of inventing a stream.
        i.note_simulated("math.frexp exponent of a non-finite value");
        return Ok(vec![Value::Num(n), Value::Int(0)]);
    }
    let (m, e) = frexp_parts(n);
    Ok(vec![Value::Num(m), Value::Int(e)])
}

/// Portable `ldexp`, scaled in representable steps. Multiplying by a power of
/// two is exact except for the single final rounding into the subnormal range,
/// which is the same rounding C performs.
fn ldexp_value(m: f64, e: i64) -> f64 {
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    // Far outside the binary64 range for any possible mantissa; clamp so a
    // hostile exponent cannot force a long loop.
    if e > 5000 {
        return if m.is_sign_negative() { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    if e < -5000 {
        return if m.is_sign_negative() { -0.0 } else { 0.0 };
    }
    let mut x = m;
    let mut e = e;
    while e > 1023 {
        x *= 2f64.powi(1023);
        e -= 1023;
        if x.is_infinite() {
            return x;
        }
    }
    while e < -1022 {
        x *= 2f64.powi(-1022);
        e += 1022;
        if x == 0.0 {
            return x;
        }
    }
    x * 2f64.powi(e as i32)
}

fn m_ldexp(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let m = arg_num(&args, 0, "ldexp")?;
    let e = arg_int(i, &args, 1, "ldexp")?;
    one(Value::Num(ldexp_value(m, e)))
}

fn m_random(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if i.luau {
        return luau_random(i, args);
    }
    // PUC Lua draws the next value before it validates its arguments, so a
    // call that raises a protected error still advances the generator.
    let ran = i.rng_next();
    match args.len() {
        0 => one(Value::Num(Rng::lua_float(ran))),
        1 => {
            let n = arg_int(i, &args, 0, "random")?;
            // A single zero is a full random integer, not an interval.
            if n == 0 {
                return one(Value::Int(ran as i64));
            }
            if n < 1 {
                return Err(lua_err("bad argument #1 to 'random' (interval is empty)"));
            }
            one(Value::Int(i.rng.borrow_mut().lua_int_from(ran, 1, n)))
        }
        2 => {
            let lo = arg_int(i, &args, 0, "random")?;
            let hi = arg_int(i, &args, 1, "random")?;
            if lo > hi {
                return Err(lua_err(
                    "bad argument #1 to 'random' (interval is empty)",
                ));
            }
            one(Value::Int(i.rng.borrow_mut().lua_int_from(ran, lo, hi)))
        }
        _ => Err(lua_err("wrong number of arguments")),
    }
}

fn luau_random(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match args.len() {
        0 => one(Value::Num(i.rng.borrow_mut().luau_float())),
        1 => {
            let n = arg_int(i, &args, 0, "random")?;
            if n < 1 {
                return Err(lua_err("bad argument #1 to 'random' (interval is empty)"));
            }
            one(Value::Int(i.rng.borrow_mut().luau_int(1, n)))
        }
        2 => {
            let lo = arg_int(i, &args, 0, "random")?;
            let hi = arg_int(i, &args, 1, "random")?;
            if lo > hi {
                // Luau numbers the two-argument interval error by its upper
                // bound.
                return Err(lua_err(
                    "bad argument #2 to 'random' (interval is empty)",
                ));
            }
            if crate::rng::luau_interval_too_large(lo, hi) {
                return Err(lua_err(
                    "bad argument #2 to 'random' (interval is too large)",
                ));
            }
            one(Value::Int(i.rng.borrow_mut().luau_int(lo, hi)))
        }
        _ => Err(lua_err("wrong number of arguments")),
    }
}

fn m_randomseed(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if i.luau {
        // Luau's `math.randomseed` takes one integer, seeds PCG32 and returns
        // nothing.
        let seed = arg_int(i, &args, 0, "randomseed")?;
        *i.rng.borrow_mut() = Rng::luau(seed);
        return Ok(vec![]);
    }
    // Lua 5.4's `math.randomseed([x [, y]])` returns the two seed halves it
    // used. With no argument it folds the clock and the stack address into the
    // seed; the sandbox substitutes deterministic values and records that.
    let (n1, n2) = if args.is_empty() {
        i.note_simulated("deterministic math.randomseed seed");
        let n1 = EPOCH_BASE + i.world.borrow().clock as i64;
        let n2 = (i.steps.get() as i64 & i64::MAX).wrapping_add(1);
        (n1, n2)
    } else {
        let n1 = arg_int(i, &args, 0, "math.randomseed")?;
        let n2 = opt_int(i, &args, 1, "math.randomseed", 0)?;
        (n1, n2)
    };
    *i.rng.borrow_mut() = Rng::lua(n1, n2);
    Ok(vec![Value::Int(n1), Value::Int(n2)])
}

// ---------------------------------------------------------------------------
// OS library (virtual, deterministic)
// ---------------------------------------------------------------------------

pub(crate) const EPOCH_BASE: i64 = 1_767_225_600; // 2026-01-01T00:00:00Z, deterministic run base.

fn o_time(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = match args.first() {
        None | Some(Value::Nil) => {
            let stamp = EPOCH_BASE + i.world.borrow().clock as i64;
            return one(Value::Int(stamp));
        }
        Some(Value::Table(t)) => t.clone(),
        Some(other) => {
            // `luaL_checktype` names the value it got; a nil first argument is
            // the "current time" form and never reaches this check.
            return Err(lua_err(if i.luau {
                format!(
                    "invalid argument #1 to 'time' (table expected, got {})",
                    other.type_name()
                )
            } else {
                format!(
                    "bad argument #1 to 'os.time' (table expected, got {})",
                    other.type_name()
                )
            }));
        }
    };
    if i.luau {
        // Luau reads the fields in its own order, defaults hour to 12, and
        // returns nil when its `os_timegm` refuses a date before the epoch.
        let sec = luau_time_field(&t, "sec", Some(0))?;
        let min = luau_time_field(&t, "min", Some(0))?;
        let hour = luau_time_field(&t, "hour", Some(12))?;
        let day = luau_time_field(&t, "day", None)?;
        let month = luau_time_field(&t, "month", None)?;
        let year = luau_time_field(&t, "year", None)?;
        return match luau_timestamp(year, month, day, hour, min, sec) {
            Some(stamp) => one(Value::Int(stamp)),
            None => one(Value::Nil),
        };
    }
    // Lua 5.4 reads year, month and day before the optional time fields, and
    // reports the first fault it reaches in that order.
    let year = lua_time_field(i, &t, "year", None, 1900)?;
    let month = lua_time_field(i, &t, "month", None, 1)?;
    let day = lua_time_field(i, &t, "day", None, 0)?;
    let hour = lua_time_field(i, &t, "hour", Some(12), 0)?;
    let min = lua_time_field(i, &t, "min", Some(0), 0)?;
    let sec = lua_time_field(i, &t, "sec", Some(0), 0)?;
    // `getboolfield` also reads the flag through `lua_getfield`; the UTC model
    // always normalizes it to false, so only the read itself is observable.
    let _ = i.get_index(&Value::Table(t.clone()), &Value::str("isdst"))?;
    let stamp = normalized_timestamp(year, month, day, hour, min, sec);
    // The reference's mktime writes the normalized fields back into the date
    // table through `lua_setfield`, which honours `__newindex`; Luau's
    // os_timegm does not write anything back.
    let (y, m, d, h, mi, s, wday, yday) = civil_from_unix(stamp);
    let fields = [
        ("year", y),
        ("month", m as i64),
        ("day", d as i64),
        ("hour", h as i64),
        ("min", mi as i64),
        ("sec", s as i64),
        ("yday", yday as i64 + 1),
        ("wday", wday as i64 + 1),
    ];
    for (name, value) in fields {
        i.set_index(&Value::Table(t.clone()), &Value::from_str(name), Value::Int(value))?;
    }
    i.set_index(&Value::Table(t.clone()), &Value::from_str("isdst"), Value::Bool(false))?;
    one(Value::Int(stamp))
}

/// One field of a Lua-dialect `os.time` date table. `getfield` reads through
/// `lua_getfield`, so an `__index` table or function is followed, and a value
/// without an exact integer representation is an error instead of a cast. A
/// required field (`default` is `None`) must be present.
fn lua_time_field(
    i: &mut Interp,
    t: &TableRef,
    name: &str,
    default: Option<i64>,
    delta: i64,
) -> LuaResult<i64> {
    let key = Value::str(name);
    let value = i.get_index(&Value::Table(t.clone()), &key)?;
    if value.is_nil() {
        return default
            .ok_or_else(|| lua_err(format!("field '{name}' missing in date table")));
    }
    let n = match &value {
        Value::Int(n) => *n,
        Value::Num(n) => match Number::Num(*n).as_i64() {
            Some(n) => n,
            None => return Err(lua_err(format!("field '{name}' is not an integer"))),
        },
        Value::Str(s) => match parse_number_bytes(s).and_then(|n| n.as_i64()) {
            Some(n) => n,
            None => return Err(lua_err(format!("field '{name}' is not an integer"))),
        },
        _ => return Err(lua_err(format!("field '{name}' is not an integer"))),
    };
    // `getfield` keeps the tm-relative value inside an int.
    let adjusted = n as i128 - delta as i128;
    if adjusted < i32::MIN as i128 || adjusted > i32::MAX as i128 {
        return Err(lua_err(format!("field '{name}' is out-of-bound")));
    }
    Ok(n)
}

/// One field of a Luau `os.time` date table. Luau's `getfield` reads the field
/// raw, accepts any number or numeric string, and truncates it with a C `(int)`
/// cast; a non-number is treated like an absent field.
fn luau_time_field(t: &TableRef, name: &str, default: Option<i32>) -> LuaResult<i32> {
    let value = t.borrow().get_str(name);
    let number = match &value {
        Value::Int(n) => Some(*n as f64),
        Value::Num(n) => Some(*n),
        Value::Str(s) => parse_number_bytes(s).map(|n| n.as_f64()),
        _ => None,
    };
    match number {
        Some(n) => Ok(luau_number_to_int32(n)),
        None => default.ok_or_else(|| lua_err(format!("field '{name}' missing in date table"))),
    }
}

/// C's `(int)` cast of a double as Luau performs it: truncation toward zero,
/// and INT_MIN for NaN or a value outside the int range.
fn luau_number_to_int32(n: f64) -> i32 {
    let t = n.trunc();
    if t.is_finite() && (-2_147_483_648.0..2_147_483_648.0).contains(&t) {
        t as i32
    } else {
        i32::MIN
    }
}

/// Luau's own `os_timegm`, which is not a proper `timegm`: the year adjustment
/// uses C truncating division of `tm_mon`, so a negative month can land on a
/// neighbouring day, and a date whose calendar day is before the epoch is
/// refused even when its time of day would carry it past the epoch. The
/// reference computes in C `int`, so every step wraps like two's complement.
fn luau_timestamp(year: i32, month: i32, day: i32, hour: i32, min: i32, sec: i32) -> Option<i64> {
    let tm_mon = month.wrapping_sub(1);
    let mut a = if tm_mon % 12 < 2 { 1 } else { 0 };
    a -= tm_mon / 12;
    let y = year.wrapping_add(4800).wrapping_sub(a);
    let m = month.wrapping_add(12i32.wrapping_mul(a)).wrapping_sub(3);
    let jd = day
        .wrapping_add(153i32.wrapping_mul(m).wrapping_add(2) / 5)
        .wrapping_add(365i32.wrapping_mul(y))
        .wrapping_add(y / 4)
        .wrapping_sub(y / 100)
        .wrapping_add(y / 400)
        .wrapping_sub(32045);
    // `utcstartasjulianday` is Jan 1 1970 in the Julian calendar.
    const UTC_START_JD: i32 = 2_440_588;
    if jd < UTC_START_JD {
        return None;
    }
    let day_seconds = hour as i64 * 3600 + min as i64 * 60 + sec as i64;
    let julian_seconds = jd as i64 * 86_400 + day_seconds;
    const UTC_START_SECONDS: i64 = 2_440_588 * 86_400;
    if julian_seconds < UTC_START_SECONDS {
        return None;
    }
    Some(julian_seconds - UTC_START_SECONDS)
}

/// A Lua-dialect UTC timestamp from date-table fields. Every field is normalized
/// the way `mktime` normalizes a `struct tm`: month 13 is January of the next
/// year, month 0 is December of the previous one, day 0 is the last day of the
/// previous month, and an out-of-range time rolls into the neighbouring day.
fn normalized_timestamp(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> i64 {
    let month_index = month as i128 - 1;
    let year_shift = month_index.div_euclid(12) as i64;
    let month0 = month_index.rem_euclid(12) as u32;
    let days = days_from_civil(year + year_shift, month0 + 1, 1) + (day - 1);
    days * 86400 + hour * 3600 + min * 60 + sec
}

fn o_clock(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Num(i.steps.get() as f64 / 10_000_000.0 + i.world.borrow().clock))
}

fn o_date(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let fmt = match args.first() {
        None | Some(Value::Nil) => "%c".to_string(),
        Some(v) => String::from_utf8_lossy(&expect_string(v, "date", 1)?).into_owned(),
    };
    let stamp = match args.get(1) {
        None | Some(Value::Nil) => EPOCH_BASE + i.world.borrow().clock as i64,
        Some(v) => i.check_int(v, "date", 2)?,
    };
    let (format, _utc) = match fmt.strip_prefix('!') {
        Some(f) => (f.to_string(), true),
        None => (fmt, false),
    };
    // The sandbox has no timezone database; local time equals UTC.
    let (year, month, day, hour, minute, second, weekday, yday) = civil_from_unix(stamp);
    if format == "*t" || format == "!*t" {
        let mut t = Table::new();
        t.set_str("year", Value::Int(year));
        t.set_str("month", Value::Int(month as i64));
        t.set_str("day", Value::Int(day as i64));
        t.set_str("hour", Value::Int(hour as i64));
        t.set_str("min", Value::Int(minute as i64));
        t.set_str("sec", Value::Int(second as i64));
        t.set_str("wday", Value::Int(weekday as i64 + 1));
        t.set_str("yday", Value::Int(yday as i64 + 1));
        t.set_str("isdst", Value::Bool(false));
        return one(Value::Table(Rc::new(RefCell::new(t))));
    }
    // Lua validates the format itself against the specifiers its C library
    // accepts, so an unsupported specifier is an argument error rather than
    // literal text.
    if let Some(bad) = first_invalid_date_specifier(&format) {
        // Luau omits the offending specifier from the message.
        return Err(lua_err(if i.luau {
            "bad argument #1 to 'os.date' (invalid conversion specifier)".to_string()
        } else {
            format!("bad argument #1 to 'os.date' (invalid conversion specifier '{bad}')")
        }));
    }
    one(Value::string(format_time(&format, stamp)))
}

/// The `os.date` conversions the Windows C runtime accepts. `e`, `g`, `n`,
/// `r`, `t`, `u`, `v`, `D`, `F`, `G`, `R` and `T` are glibc extensions that
/// Windows Lua rejects, so BAKA rejects them too.
fn first_invalid_date_specifier(format: &str) -> Option<String> {
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some(spec) if "aAbBcdHIjmMpSUwWxXyYzZ%".contains(spec) => {}
            Some(spec) => return Some(format!("%{spec}")),
            None => return Some("%".to_string()),
        }
    }
    None
}

pub(crate) fn format_time(format: &str, stamp: i64) -> String {
    let (year, month, day, hour, minute, second, weekday, yday) = civil_from_unix(stamp);
    let month_names = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let day_names = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let hour12 = if hour % 12 == 0 { 12 } else { hour % 12 };
    let mut out = String::new();
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&format!("{year:04}")),
            Some('y') => out.push_str(&format!("{:02}", year % 100)),
            Some('m') => out.push_str(&format!("{month:02}")),
            Some('d') => out.push_str(&format!("{day:02}")),
            Some('H') => out.push_str(&format!("{hour:02}")),
            Some('I') => out.push_str(&format!("{hour12:02}")),
            Some('M') => out.push_str(&format!("{minute:02}")),
            Some('S') => out.push_str(&format!("{second:02}")),
            Some('j') => out.push_str(&format!("{:03}", yday + 1)),
            Some('A') => out.push_str(day_names[weekday as usize]),
            Some('a') => out.push_str(&day_names[weekday as usize][..3]),
            Some('B') => out.push_str(month_names[(month - 1) as usize]),
            Some('b') => out.push_str(&month_names[(month - 1) as usize][..3]),
            Some('p') => out.push_str(if hour < 12 { "AM" } else { "PM" }),
            // Sunday is day zero for `%w`; `%U` counts Sunday-first weeks and
            // `%W` Monday-first weeks, both from the first day of the year and
            // both zero-padded to two digits like the C library.
            Some('w') => out.push_str(&format!("{weekday}")),
            Some('U') => out.push_str(&format!("{:02}", (yday + 7 - weekday) / 7)),
            Some('W') => {
                let monday_first = (weekday + 6) % 7;
                out.push_str(&format!("{:02}", (yday + 7 - monday_first) / 7));
            }
            Some('c') => out.push_str(&format!(
                "{} {} {:2} {:02}:{:02}:{:02} {year}",
                &day_names[weekday as usize][..3],
                &month_names[(month - 1) as usize][..3],
                day,
                hour,
                minute,
                second
            )),
            Some('x') => out.push_str(&format!("{:02}/{:02}/{:02}", month, day, year % 100)),
            Some('X') => out.push_str(&format!("{hour:02}:{minute:02}:{second:02}")),
            Some('z') => out.push_str("+0000"),
            Some('Z') => out.push_str("UTC"),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

fn o_difftime(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a = arg_num(&args, 0, "difftime")?;
    let b = arg_num(&args, 1, "difftime")?;
    one(Value::Num(a - b))
}

fn o_getenv(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Nil)
}

fn o_exit(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Err(i.unsupported_api("os.exit"))
}

fn o_unsupported(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Err(i.unsupported_api("os"))
}

pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m as i64 + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_unix(stamp: i64) -> (i64, u32, u32, u32, u32, u32, u32, u32) {
    let days = stamp.div_euclid(86400);
    let secs = stamp.rem_euclid(86400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let weekday = (days + 4).rem_euclid(7) as u32;
    let yday = (days - days_from_civil(year, 1, 1)) as u32;
    (year, m as u32, d as u32, (secs / 3600) as u32, ((secs % 3600) / 60) as u32, (secs % 60) as u32, weekday, yday)
}

// ---------------------------------------------------------------------------
// Coroutines (stackful fibers; yield really suspends)
// ---------------------------------------------------------------------------

fn c_create(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = create_thread(i, args, "coroutine.create")?;
    one(Value::Thread(co))
}

fn create_thread(
    i: &mut Interp,
    args: Vec<Value>,
    who: &str,
) -> LuaResult<Rc<RefCell<Thread>>> {
    let f = arg(&args, 0);
    if f.as_function().is_none() {
        return Err(lua_err(format!(
            "bad argument #1 to '{who}' (function expected, got {})",
            arg_description(&args, 0)
        )));
    }
    i.create_thread(f)
}

/// Resume a coroutine thread and translate its fiber result into the
/// reference return protocol: `true, ...` on yield or return, `false, error`
/// for a refused resume or a catchable body error.
fn resume_thread(
    i: &mut Interp,
    co: &Rc<RefCell<Thread>>,
    args: Vec<Value>,
) -> LuaResult<Vec<Value>> {
    match co.borrow().status {
        ThreadStatus::Suspended => {}
        ThreadStatus::Dead => {
            return Ok(vec![
                Value::Bool(false),
                Value::from_str("cannot resume dead coroutine"),
            ]);
        }
        ThreadStatus::Running => {
            let message = if i.luau {
                "cannot resume running coroutine"
            } else {
                "cannot resume non-suspended coroutine"
            };
            return Ok(vec![Value::Bool(false), Value::from_str(message)]);
        }
        ThreadStatus::Normal => {
            let message = if i.luau {
                "cannot resume normal coroutine"
            } else {
                "cannot resume non-suspended coroutine"
            };
            return Ok(vec![Value::Bool(false), Value::from_str(message)]);
        }
    }
    // Take the suspended fiber out of the thread. The thread cell stays
    // unborrowed for the whole switch, so the body can read its own status and
    // the resumer can touch the same thread when control comes back.
    let mut coro = match co.borrow_mut().coro.take() {
        Some(coro) => coro,
        None => {
            return Ok(vec![
                Value::Bool(false),
                Value::from_str("cannot resume dead coroutine"),
            ]);
        }
    };
    // A resume starts a fresh execution context with its own call depth, so the
    // per-context stack limit cannot see the resumer chain. Count the suspended
    // resumers in the shared budget; without this a body that resumes itself
    // allocates one fiber per level instead of ending at the sandbox limit.
    if i.resume_depth.get() >= i.config.max_depth {
        co.borrow_mut().coro = Some(coro);
        // The reference raises a catchable `C stack overflow` when a resume
        // chain exhausts the native stack. Keep the fiber suspended and raise
        // the same program-visible error so a caller can fall back instead of
        // the whole run being aborted; the sandbox budget is still the limit.
        i.note_simulated("sandbox stack limit reached");
        let mut error = LuaError::new("C stack overflow");
        error.kind = ErrorKind::Budget;
        return Err(error.into());
    }
    let resumer = i.current_thread.borrow().clone();
    {
        let mut thread = resumer.borrow_mut();
        if thread.status == ThreadStatus::Running {
            thread.status = ThreadStatus::Normal;
        }
    }
    {
        let mut thread = co.borrow_mut();
        thread.status = ThreadStatus::Running;
        thread.started = true;
        thread.resumed = true;
    }
    *i.current_thread.borrow_mut() = co.clone();
    i.resume_depth.set(i.resume_depth.get() + 1);
    let result = coro.fiber.resume(args);
    i.resume_depth.set(i.resume_depth.get() - 1);
    *i.current_thread.borrow_mut() = resumer.clone();
    {
        let mut thread = resumer.borrow_mut();
        if thread.status == ThreadStatus::Normal {
            thread.status = ThreadStatus::Running;
        }
    }
    match result {
        corosensei::CoroutineResult::Yield(values) => {
            {
                let mut thread = co.borrow_mut();
                thread.status = ThreadStatus::Suspended;
                thread.coro = Some(coro);
            }
            let mut out = vec![Value::Bool(true)];
            out.extend(values);
            Ok(out)
        }
        corosensei::CoroutineResult::Return(exit) => finish_thread(i, co, exit),
    }
}

/// Record that a coroutine body ended and run its registered finalizer once.
fn finish_thread(
    i: &mut Interp,
    co: &Rc<RefCell<Thread>>,
    exit: CoroExit,
) -> LuaResult<Vec<Value>> {
    {
        let mut thread = co.borrow_mut();
        thread.status = ThreadStatus::Dead;
        thread.dead = true;
        thread.coro = None;
    }
    let finisher = co.borrow_mut().finally.take();
    if let Some(finisher) = finisher {
        i.call_value(&finisher, Vec::new())?;
    }
    match exit {
        CoroExit::Return(mut values) => {
            let mut out = vec![Value::Bool(true)];
            out.append(&mut values);
            Ok(out)
        }
        CoroExit::Error(e) if !e.fatal => {
            // A failed thread keeps its error for coroutine.close.
            co.borrow_mut().error = Some(e.value.clone());
            Ok(vec![Value::Bool(false), e.value])
        }
        CoroExit::Error(e) => Err(Flow::Error(e)),
    }
}

fn c_resume(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = match arg(&args, 0) {
        Value::Thread(t) => t,
        _ => {
            return Err(lua_err(format!(
                "bad argument #1 to 'coroutine.resume' (thread expected, got {})",
                arg_description(&args, 0)
            )))
        }
    };
    let call_args = args.iter().skip(1).cloned().collect();
    resume_thread(i, &co, call_args)
}

fn c_yield(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    i.trace.borrow_mut().push(TraceKind::Yield, i.line, "yield", None);
    let Some(fiber) = i.fiber else {
        // Only a coroutine body owns a yielder. Both references refuse a
        // yield from the main thread with this message.
        return Err(lua_err("attempt to yield from outside a coroutine"));
    };
    // A native function without a continuation cannot pass a yield to its
    // caller, so the reference refuses a yield across one. The message is
    // raised at the C frame and therefore carries no source position.
    if i.yield_barrier > 0 || i.yield_across_native_boundary() {
        let message = if i.luau {
            "attempt to yield across metamethod/C-call boundary"
        } else {
            "attempt to yield across a C-call boundary"
        };
        return Err(Flow::Error(LuaError::raw_runtime(message)));
    }
    // The pointer is valid while this body runs on its own fiber stack; a
    // suspension never returns through this frame until the next resume.
    let incoming = unsafe { (*fiber.yielder).suspend(args) };
    Ok(incoming)
}

fn c_status(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = match arg(&args, 0) {
        Value::Thread(t) => t,
        _ => {
            return Err(lua_err(format!(
                "bad argument #1 to 'coroutine.status' (thread expected, got {})",
                arg_description(&args, 0)
            )))
        }
    };
    let status = match co.borrow().status {
        ThreadStatus::Suspended => "suspended",
        ThreadStatus::Running => "running",
        ThreadStatus::Normal => "normal",
        ThreadStatus::Dead => "dead",
    };
    one(Value::from_str(status))
}

fn c_wrap(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = create_thread(i, args, "coroutine.wrap")?;
    one(builtin(
        "coroutine.wrap",
        vec![Value::Thread(co)],
        wrap_body,
    ))
}

fn wrap_body(i: &mut Interp, state: &mut Vec<Value>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = state.first().cloned().unwrap_or(Value::Nil);
    let mut call = vec![co];
    call.extend(args);
    let mut r = c_resume(i, call)?;
    let ok = r.first().map(|v| v.truthy()).unwrap_or(false);
    if !ok {
        let err = r.get(1).cloned().unwrap_or(Value::Nil);
        // The coroutine already raised this object with its own position; a
        // wrapped rethrow must not add the wrapper's call site a second time.
        let mut error = make_error(i, err);
        error.keep_raised_value();
        return Err(Flow::Error(error));
    }
    r.remove(0);
    Ok(r)
}

fn c_running(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Lua reports the thread plus whether it is the main one; Luau returns the
    // thread alone. Both use the same object for every call in one state, so
    // identity comparisons work.
    let co = i.current_thread.borrow().clone();
    let is_main = Rc::ptr_eq(&co, &i.main_thread);
    if i.luau {
        one(Value::Thread(co))
    } else {
        Ok(vec![Value::Thread(co), Value::Bool(is_main)])
    }
}

fn c_isyieldable(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // Luau reports the main thread as yieldable; Lua 5.4 does not, because the
    // main thread is permanently inside the non-yieldable base level.
    one(Value::Bool(i.luau || i.fiber.is_some()))
}

fn c_close(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = match arg(&args, 0) {
        Value::Thread(t) => t,
        _ => {
            return Err(lua_err(format!(
                "bad argument #1 to 'coroutine.close' (thread expected, got {})",
                arg_description(&args, 0)
            )))
        }
    };
    let status = co.borrow().status;
    match status {
        ThreadStatus::Running => {
            let message = if i.luau {
                "cannot close running coroutine"
            } else {
                "cannot close a running coroutine"
            };
            return Err(lua_err(message));
        }
        ThreadStatus::Normal => {
            let message = if i.luau {
                "cannot close normal coroutine"
            } else {
                "cannot close a normal coroutine"
            };
            return Err(lua_err(message));
        }
        ThreadStatus::Suspended | ThreadStatus::Dead => {}
    }
    // Dropping a suspended fiber force-unwinds its stack: the parked body is
    // discarded without executing another instruction, exactly like the
    // reference closing a thread.
    let coro = co.borrow_mut().coro.take();
    drop(coro);
    // Closing a failed thread reports its stored error once; closing an
    // ordinary or already closed one succeeds. A registered finalizer runs at
    // the close, like the reference does when a suspended thread is discarded.
    let finisher = co.borrow_mut().finally.take();
    if let Some(finisher) = finisher {
        match i.call_value(&finisher, Vec::new()) {
            Ok(_) => {}
            Err(Flow::Error(e)) if !e.fatal => {
                co.borrow_mut().dead = true;
                co.borrow_mut().status = ThreadStatus::Dead;
                return Ok(vec![Value::Bool(false), e.value]);
            }
            Err(other) => return Err(other),
        }
    }
    let error = co.borrow_mut().error.take();
    co.borrow_mut().dead = true;
    co.borrow_mut().status = ThreadStatus::Dead;
    match error {
        Some(value) => Ok(vec![Value::Bool(false), value]),
        None => one(Value::Bool(true)),
    }
}

/// Luau's `coroutine.finally`: register a handler that runs once when the
/// thread finishes. A handler registered on an already dead thread runs
/// immediately, as the reference does for a discarded coroutine.
fn c_finally(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let co = match arg(&args, 0) {
        Value::Thread(t) => t,
        _ => {
            return Err(lua_err(format!(
                "bad argument #1 to 'finally' (thread expected, got {})",
                arg_description(&args, 0)
            )))
        }
    };
    let handler = arg(&args, 1);
    if handler.as_function().is_none()
        && !matches!(handler, Value::Native(_) | Value::Builtin(_))
    {
        return Err(lua_err(format!(
            "bad argument #2 to 'finally' (function expected, got {})",
            arg_description(&args, 1)
        )));
    }
    if co.borrow().dead {
        i.call_value(&handler, Vec::new())?;
    } else {
        co.borrow_mut().finally = Some(handler);
    }
    Ok(Vec::new())
}
// ---------------------------------------------------------------------------
// UTF-8 library
// ---------------------------------------------------------------------------

const MAXUTF: u32 = 0x7FFF_FFFF;

fn is_cont(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// Lua's strings carry an implicit NUL at `len`, which is never a
/// continuation byte; reading that position must not go out of bounds.
fn is_cont_at(s: &[u8], i: i64) -> bool {
    i >= 0 && (i as usize) < s.len() && is_cont(s[i as usize])
}

/// Lua 5.4's utf8_decode: sequences of 1 to 6 bytes, encoded value at most
/// 0x7FFFFFFF, overlong forms rejected. `strict` additionally rejects values
/// above 0x10FFFF and UTF-16 surrogates (the default for utf8.len/codepoint).
fn decode_utf8(bytes: &[u8], pos: usize, strict: bool) -> Option<(u32, usize)> {
    let b0 = *bytes.get(pos)?;
    if b0 < 0x80 {
        return Some((b0 as u32, pos + 1));
    }
    let (len, mut cp, min) = if b0 & 0xE0 == 0xC0 {
        (2, (b0 & 0x1F) as u32, 0x80)
    } else if b0 & 0xF0 == 0xE0 {
        (3, (b0 & 0x0F) as u32, 0x800)
    } else if b0 & 0xF8 == 0xF0 {
        (4, (b0 & 0x07) as u32, 0x10000)
    } else if b0 & 0xFC == 0xF8 {
        (5, (b0 & 0x03) as u32, 0x20_0000)
    } else if b0 & 0xFE == 0xFC {
        (6, (b0 & 0x01) as u32, 0x400_0000)
    } else {
        return None;
    };
    if pos + len > bytes.len() {
        return None;
    }
    for k in 1..len {
        let b = bytes[pos + k];
        if !is_cont(b) {
            return None;
        }
        cp = (cp << 6) | (b & 0x3F) as u32;
    }
    if cp < min || cp > MAXUTF {
        return None;
    }
    if strict && (cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp)) {
        return None;
    }
    Some((cp, pos + len))
}

/// Lua's luaO_utf8esc: encode up to 0x7FFFFFFF as 1 to 6 bytes. Surrogates and
/// values above 0x10FFFF are legal here; only utf8.len/codepoint are strict.
fn encode_utf8(cp: u32, out: &mut Vec<u8>) -> bool {
    if cp > MAXUTF {
        return false;
    }
    if cp < 0x80 {
        out.push(cp as u8);
        return true;
    }
    let mut bytes = [0u8; 6];
    let mut n = 0usize;
    let mut mfb: u32 = 0x3F;
    let mut x = cp;
    loop {
        bytes[n] = 0x80 | (x & 0x3F) as u8;
        n += 1;
        x >>= 6;
        mfb >>= 1;
        if x <= mfb {
            break;
        }
    }
    bytes[n] = (((!mfb) << 1) | x) as u8;
    n += 1;
    for k in (0..n).rev() {
        out.push(bytes[k]);
    }
    true
}

/// Lua's u_posrelat: a negative index counts back from the end.
fn utf8_posrelat(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if (0u64).wrapping_sub(pos as u64) > len as u64 {
        0
    } else {
        len as i64 + pos + 1
    }
}

fn utf8_lax(args: &[Value], i: usize) -> bool {
    args.get(i).map(|v| v.truthy()).unwrap_or(false)
}

fn u_char(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut out = Vec::with_capacity(args.len());
    for (n, v) in args.iter().enumerate() {
        let cp = i.check_int(v, "char", n + 1)?;
        // Lua's MAXUTF covers the whole six-byte encoding; Luau stops at the
        // Unicode range, so a code point above U+10FFFF is refused.
        let max = if i.luau { 0x10FFFF } else { MAXUTF as i64 };
        if cp < 0 || cp > max || !encode_utf8(cp as u32, &mut out) {
            return Err(lua_err(format!(
                "bad argument #{} to 'utf8.char' (value out of range)",
                n + 1
            )));
        }
    }
    one(Value::str(out))
}

fn u_codepoint(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "codepoint")?;
    let len = s.len() as i64;
    let i0 = opt_int(i, &args, 1, "codepoint", 1)?;
    let posi = utf8_posrelat(i0, s.len());
    let i1 = match args.get(2) {
        None | Some(Value::Nil) => posi,
        Some(v) => utf8_posrelat(i.check_int(v, "codepoint", 3)?, s.len()),
    };
    let range_detail = if i.luau { "out of range" } else { "out of bounds" };
    if posi < 1 {
        return Err(lua_err(format!(
            "bad argument #2 to 'utf8.codepoint' ({range_detail})"
        )));
    }
    if i1 > len {
        return Err(lua_err(format!(
            "bad argument #3 to 'utf8.codepoint' ({range_detail})"
        )));
    }
    if posi > i1 {
        return Ok(Vec::new());
    }
    let lax = utf8_lax(&args, 3);
    let mut out = Vec::new();
    let mut pos = (posi - 1) as usize;
    let end = i1 as usize;
    while pos < end {
        match decode_utf8(&s, pos, !lax) {
            Some((cp, next)) => {
                out.push(Value::Int(cp as i64));
                pos = next;
            }
            None => return Err(lua_err("invalid UTF-8 code")),
        }
    }
    Ok(out)
}

fn u_len(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "len")?;
    let len = s.len() as i64;
    let i0 = opt_int(i, &args, 1, "len", 1)?;
    let posi = utf8_posrelat(i0, s.len());
    let i1 = match args.get(2) {
        None | Some(Value::Nil) => utf8_posrelat(-1, s.len()),
        Some(v) => utf8_posrelat(i.check_int(v, "len", 3)?, s.len()),
    };
    if posi < 1 || posi - 1 > len {
        return Err(lua_err("bad argument #2 to 'utf8.len' (initial position out of bounds)"));
    }
    if i1 - 1 >= len {
        return Err(lua_err("bad argument #3 to 'utf8.len' (final position out of bounds)"));
    }
    let lax = utf8_lax(&args, 3);
    let mut pos = posi - 1;
    let end = i1 - 1;
    let mut count = 0i64;
    while pos <= end {
        match decode_utf8(&s, pos as usize, !lax) {
            Some((_, next)) => {
                pos = next as i64;
                count += 1;
            }
            None => return Ok(vec![Value::Nil, Value::Int(pos + 1)]),
        }
    }
    one(Value::Int(count))
}

fn u_offset(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "offset")?;
    let len = s.len() as i64;
    let n = arg_int(i, &args, 1, "offset")?;
    let default_init: i64 = if n >= 0 { 1 } else { len + 1 };
    let init = opt_int(i, &args, 2, "offset", default_init)?;
    let mut posi = utf8_posrelat(init, s.len());
    if posi < 1 || posi - 1 > len {
        return Err(lua_err("bad argument #3 to 'utf8.offset' (position out of bounds)"));
    }
    posi -= 1; // zero-based, like the C implementation
    let mut n = n;
    if n == 0 {
        while posi > 0 && is_cont_at(&s, posi) {
            posi -= 1;
        }
    } else {
        if is_cont_at(&s, posi) {
            return Err(lua_err("initial position is a continuation byte"));
        }
        if n < 0 {
            while n < 0 && posi > 0 {
                loop {
                    posi -= 1;
                    if posi == 0 || !is_cont_at(&s, posi) {
                        break;
                    }
                }
                n += 1;
            }
        } else {
            n -= 1;
            while n > 0 && posi < len {
                loop {
                    posi += 1;
                    if posi >= len || !is_cont_at(&s, posi) {
                        break;
                    }
                }
                n -= 1;
            }
        }
    }
    if n == 0 {
        one(Value::Int(posi + 1))
    } else {
        one(Value::Nil)
    }
}

fn u_codes(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "codes")?;
    if s.first().map(|b| is_cont(*b)).unwrap_or(false) {
        return Err(lua_err("invalid UTF-8 code"));
    }
    let lax = utf8_lax(&args, 1);
    let iter = builtin(
        "utf8.codes",
        vec![Value::Str(s), Value::Int(0), Value::Bool(lax)],
        codes_iter,
    );
    Ok(vec![iter, Value::Nil, Value::Nil])
}

fn codes_iter(_i: &mut Interp, state: &mut Vec<Value>, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = state.first().cloned().unwrap_or(Value::Nil).as_bytes().unwrap_or_else(|| Rc::from(Vec::new().into_boxed_slice()));
    let pos = state.get(1).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
    let lax = state.get(2).map(|v| v.truthy()).unwrap_or(false);
    if pos >= s.len() {
        return one(Value::Nil);
    }
    match decode_utf8(&s, pos, !lax) {
        Some((cp, next)) if next >= s.len() || !is_cont(s[next]) => {
            state[1] = Value::Int(next as i64);
            Ok(vec![Value::Int(pos as i64 + 1), Value::Int(cp as i64)])
        }
        _ => Err(lua_err("invalid UTF-8 code")),
    }
}

fn u_graphemes(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "graphemes")?;
    let len = s.len();
    let i0 = match arg(&args, 1) {
        Value::Nil => 1,
        v => i.check_int(&v, "graphemes", 2)?,
    };
    let posi = utf8_posrelat(i0, len);
    if posi < 1 || posi > len as i64 + 1 {
        return Err(lua_err("bad argument #2 to 'utf8.graphemes' (initial position out of bounds)"));
    }
    let j0 = match arg(&args, 2) {
        Value::Nil => -1,
        v => i.check_int(&v, "graphemes", 3)?,
    };
    let pose = utf8_posrelat(j0, len);
    if pose > len as i64 {
        return Err(lua_err("bad argument #3 to 'utf8.graphemes' (final position out of bounds)"));
    }
    // Byte offsets are zero-based internally and inclusive on both ends in the
    // API; an empty or reversed range simply yields nothing.
    let start = (posi - 1) as usize;
    let stop = pose.max(posi - 1) as usize;
    let state = vec![Value::Str(s), Value::Int(start as i64), Value::Int(stop as i64)];
    let iter = builtin("utf8.graphemes", state, graphemes_iter);
    Ok(vec![iter, Value::Nil, Value::Nil])
}

fn graphemes_iter(_i: &mut Interp, state: &mut Vec<Value>, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = state.first().cloned().unwrap_or(Value::Nil).as_bytes().unwrap_or_else(|| Rc::from(Vec::new().into_boxed_slice()));
    let pos = state.get(1).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
    let stop = state.get(2).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
    if pos >= stop || pos >= s.len() {
        return one(Value::Nil);
    }
    // Grapheme clusters are defined over a well-formed UTF-8 stream; an
    // invalid byte sequence is the same error the other `utf8` functions raise.
    let text = std::str::from_utf8(&s[pos..stop]).map_err(|_| lua_err("invalid UTF-8 code"))?;
    let cluster = text.graphemes(true).next().unwrap_or("");
    let end = pos + cluster.len();
    state[1] = Value::Int(end as i64);
    Ok(vec![Value::Int(pos as i64 + 1), Value::Int(end as i64)])
}

/// Roblox's `utf8.nfcnormalize`: canonical composition.
fn u_nfcnormalize(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "nfcnormalize")?;
    let text = std::str::from_utf8(&s).map_err(|_| lua_err("invalid UTF-8 code"))?;
    one(Value::string(text.nfc().collect()))
}

/// Roblox's `utf8.nfdnormalize`: canonical decomposition.
fn u_nfdnormalize(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let s = arg_str(&args, 0, "nfdnormalize")?;
    let text = std::str::from_utf8(&s).map_err(|_| lua_err("invalid UTF-8 code"))?;
    one(Value::string(text.nfd().collect()))
}

// ---------------------------------------------------------------------------
// bit32
// ---------------------------------------------------------------------------

fn bit_u32(v: &Value, fname: &str, n: usize) -> LuaResult<u32> {
    let num = match v {
        Value::Int(i) => return Ok(*i as u32),
        Value::Num(x) => *x,
        Value::Str(s) => match parse_number_bytes(s) {
            Some(x) => x.as_f64(),
            None => return Err(lua_err(format!("bad argument #{n} to '{fname}' (number expected)"))),
        },
        _ => return Err(lua_err(format!("bad argument #{n} to '{fname}' (number expected)"))),
    };
    if !num.is_finite() {
        return Err(lua_err(format!("bad argument #{n} to '{fname}' (number expected)")));
    }
    // Luau converts through a C cast to a 64-bit integer and then truncates.
    Ok((num as i64) as u32)
}

fn bits(args: &[Value], n: usize, fname: &str) -> LuaResult<u32> {
    bit_u32(&arg(args, n), fname, n + 1)
}

fn b_band(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut v: u32 = 0xFFFF_FFFF;
    for (n, a) in args.iter().enumerate() {
        v &= bit_u32(a, "band", n + 1)?;
    }
    one(Value::Int(v as i64))
}

fn b_bor(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut v: u32 = 0;
    for (n, a) in args.iter().enumerate() {
        v |= bit_u32(a, "bor", n + 1)?;
    }
    one(Value::Int(v as i64))
}

fn b_bxor(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut v: u32 = 0;
    for (n, a) in args.iter().enumerate() {
        v ^= bit_u32(a, "bxor", n + 1)?;
    }
    one(Value::Int(v as i64))
}

fn b_bnot(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Int(!bits(&args, 0, "bnot")? as i64 & 0xFFFF_FFFF))
}

fn b_lshift(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "lshift")?;
    let d = arg_int(i, &args, 1, "lshift")?;
    let r = if d >= 32 || d <= -32 { 0 } else if d >= 0 { x << d } else { x >> (-d) };
    one(Value::Int(r as i64))
}

fn b_rshift(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "rshift")?;
    let d = arg_int(i, &args, 1, "rshift")?;
    let r = if d >= 32 || d <= -32 { 0 } else if d >= 0 { x >> d } else { x << (-d) };
    one(Value::Int(r as i64))
}

fn b_arshift(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "arshift")? as i32;
    let d = arg_int(i, &args, 1, "arshift")?;
    let r = if d <= -32 {
        0
    } else if d < 0 {
        ((x as u32) << (-d) as u32) as i32
    } else if d >= 32 {
        if x < 0 { -1 } else { 0 }
    } else {
        x >> d
    };
    one(Value::Int(r as u32 as i64))
}

fn b_lrotate(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "lrotate")?;
    let d = arg_int(i, &args, 1, "lrotate")?;
    one(Value::Int(x.rotate_left(d.rem_euclid(32) as u32) as i64))
}

fn b_rrotate(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "rrotate")?;
    let d = arg_int(i, &args, 1, "rrotate")?;
    one(Value::Int(x.rotate_right(d.rem_euclid(32) as u32) as i64))
}

fn b_extract(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "extract")?;
    let field = arg_int(i, &args, 1, "extract")?;
    let width = opt_int(i, &args, 2, "extract", 1)?;
    if field < 0 || width <= 0 || field + width > 32 {
        return Err(lua_err("trying to access non-existent bits"));
    }
    let mask = if width >= 32 { 0xFFFF_FFFF } else { (1u32 << width) - 1 };
    one(Value::Int(((x >> field) & mask) as i64))
}

fn b_replace(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "replace")?;
    let v = bits(&args, 1, "replace")?;
    let field = arg_int(i, &args, 2, "replace")?;
    let width = opt_int(i, &args, 3, "replace", 1)?;
    if field < 0 || width <= 0 || field + width > 32 {
        return Err(lua_err("trying to access non-existent bits"));
    }
    let mask = if width >= 32 { 0xFFFF_FFFF } else { ((1u32 << width) - 1) << field };
    one(Value::Int(((x & !mask) | ((v << field) & mask)) as i64))
}

fn b_btest(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut v: u32 = 0xFFFF_FFFF;
    for (n, a) in args.iter().enumerate() {
        v &= bit_u32(a, "btest", n + 1)?;
    }
    one(Value::Bool(v != 0))
}

fn b_countlz(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "countlz")?;
    one(Value::Int(if x == 0 { 32 } else { x.leading_zeros() as i64 }))
}

fn b_countrz(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = bits(&args, 0, "countrz")?;
    one(Value::Int(if x == 0 { 32 } else { x.trailing_zeros() as i64 }))
}

fn b_byteswap(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::Int(bits(&args, 0, "byteswap")?.swap_bytes() as i64))
}

// ---------------------------------------------------------------------------
// debug
// ---------------------------------------------------------------------------

fn d_traceback(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let message = match args.first() {
        Some(v) if !v.is_nil() => i.tostring_value(v)?,
        _ => String::new(),
    };
    let frames = i.traceback();
    let mut out = message;
    if !frames.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("stack traceback:");
        for f in frames {
            out.push_str("\n\t");
            out.push_str(&f);
        }
    }
    one(Value::string(out))
}

/// The upvalue slots `debug` exposes for a closure, in the order the IR
/// recorded them (first use in the source). `captures` also carries every other
/// visible cell so an intermediate closure can ferry a deeper capture; only the
/// function's own upvalue list is observable. A slot the closure did not
/// capture gets a cell of its own and keeps it, so repeated calls name the same
/// upvalue instead of a fresh temporary.
fn closure_upvalues(i: &Interp<'_>, v: &Value) -> Vec<(u32, Cell)> {
    let Value::Function(f) = v else {
        // A native or builtin function is a C function and has no upvalues.
        return Vec::new();
    };
    let func = i.module.function(f.func);
    let mut captures = f.captures.borrow_mut();
    let mut out = Vec::with_capacity(func.upvalues.len());
    for id in &func.upvalues {
        if let Some((_, cell)) = captures.iter().find(|(captured, _)| captured == id) {
            out.push((*id, cell.clone()));
        } else {
            let cell: Cell = Rc::new(RefCell::new(Value::Nil));
            captures.push((*id, cell.clone()));
            out.push((*id, cell));
        }
    }
    out
}

/// `luaL_checktype(L, arg, LUA_TFUNCTION)` with the reference message.
fn function_arg(args: &[Value], index: usize, fname: &str) -> LuaResult<Value> {
    match args.get(index) {
        Some(v @ (Value::Function(_) | Value::Native(_) | Value::Builtin(_))) => Ok(v.clone()),
        _ => Err(lua_err(format!(
            "bad argument #{} to '{fname}' (function expected, got {})",
            index + 1,
            arg_description(args, index)
        ))),
    }
}

/// The upvalue at the 1-based index `n`, or `None` when it is out of range.
fn upvalue_slot(ups: &[(u32, Cell)], n: i64) -> Option<(u32, Cell)> {
    if n < 1 {
        return None;
    }
    ups.get((n - 1) as usize).cloned()
}

/// `debug.getupvalue(f, n)`: the upvalue name and current value. An invalid
/// index, or a C function, returns no values, matching the reference.
fn d_getupvalue(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let function = function_arg(&args, 0, "debug.getupvalue")?;
    let n = arg_int(i, &args, 1, "debug.getupvalue")?;
    let ups = closure_upvalues(i, &function);
    match upvalue_slot(&ups, n) {
        Some((id, cell)) => Ok(vec![
            Value::string(i.module.var(id).name.clone()),
            cell.borrow().clone(),
        ]),
        None => Ok(Vec::new()),
    }
}

/// `debug.setupvalue(f, n, value)`: replace the upvalue's cell contents. An
/// invalid index leaves the closure untouched and returns no values.
fn d_setupvalue(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.len() < 3 {
        return Err(lua_err("bad argument #3 to 'debug.setupvalue' (value expected)"));
    }
    let function = function_arg(&args, 0, "debug.setupvalue")?;
    let n = arg_int(i, &args, 1, "debug.setupvalue")?;
    let value = args[2].clone();
    let ups = closure_upvalues(i, &function);
    match upvalue_slot(&ups, n) {
        Some((id, cell)) => {
            *cell.borrow_mut() = value;
            Ok(vec![Value::string(i.module.var(id).name.clone())])
        }
        None => Ok(Vec::new()),
    }
}

/// `debug.upvalueid(f, n)`: a light userdata naming the shared upvalue cell.
/// Two handles for the same cell compare equal and act as the same table key.
fn d_upvalueid(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let function = function_arg(&args, 0, "debug.upvalueid")?;
    let n = arg_int(i, &args, 1, "debug.upvalueid")?;
    let ups = closure_upvalues(i, &function);
    match upvalue_slot(&ups, n) {
        Some((_, cell)) => {
            let id = Rc::as_ptr(&cell) as *const u8 as usize;
            one(UserData::new(UserDataKind::Upvalue(id)))
        }
        // The reference pushes a nil value for an invalid index (the light
        // userdata is NULL), so it is one return value, not zero.
        None => one(Value::Nil),
    }
}

/// `debug.upvaluejoin(f1, n1, f2, n2)`: make the first closure's upvalue refer
/// to the second closure's cell, so writes through either name are shared.
fn d_upvaluejoin(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let first = function_arg(&args, 0, "debug.upvaluejoin")?;
    let n1 = arg_int(i, &args, 1, "debug.upvaluejoin")?;
    let first_ups = closure_upvalues(i, &first);
    let Some((id1, _)) = upvalue_slot(&first_ups, n1) else {
        return Err(lua_err("bad argument #2 to 'debug.upvaluejoin' (invalid upvalue index)"));
    };
    let second = function_arg(&args, 2, "debug.upvaluejoin")?;
    let n2 = arg_int(i, &args, 3, "debug.upvaluejoin")?;
    let second_ups = closure_upvalues(i, &second);
    let Some((_, cell2)) = upvalue_slot(&second_ups, n2) else {
        return Err(lua_err("bad argument #4 to 'debug.upvaluejoin' (invalid upvalue index)"));
    };
    if let Value::Function(first_fn) = &first {
        {
            let mut captures = first_fn.captures.borrow_mut();
            if let Some(entry) = captures.iter_mut().find(|(captured, _)| *captured == id1) {
                entry.1 = cell2.clone();
            }
        }
        // A running closure has already bound its upvalue cells into its live
        // frame. The reference retargets the closure's upvalue slot, so a read
        // later in the same call observes the joined cell; retarget the active
        // frame as well. (A suspended caller keeps its bound cells, which is the
        // documented limitation.)
        let running = i.active_funcs.iter().rev().find_map(|entry| entry.as_ref());
        if let Some(active) = running {
            if Rc::ptr_eq(active, first_fn) {
                if let Some(slot) = i.frame.slots.borrow_mut().get_mut(&id1) {
                    *slot = cell2;
                }
            }
        }
    }
    Ok(Vec::new())
}

/// Raw `source` and printable `short_src` for a closure. A root chunk
/// without a configured name keeps the sandbox's historical placeholder, so an
/// unpositioned run still reports a distinguishable identity.
fn function_sources(i: &Interp<'_>, f: &Rc<LuaFunction>) -> (Value, Value) {
    match i.function_chunk_identity(f) {
        (Some(name), Some(display), _) => (
            Value::string((*name).clone()),
            Value::string(display.to_string()),
        ),
        _ => (
            Value::string(format!("@script:{}", f.id)),
            Value::string(format!("script:{}", f.id)),
        ),
    }
}

/// Raw `source` and printable `short_src` for a live call frame.
fn frame_sources(frame: &CallInfo) -> (Value, Value) {
    match (frame.source(), frame.display()) {
        (Some(name), Some(display)) => (
            Value::string((**name).clone()),
            Value::string(display.to_string()),
        ),
        _ => (Value::from_str("@script"), Value::from_str("script")),
    }
}

fn d_getinfo(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let first = arg(&args, 0);
    let mut t = Table::new();
    match &first {
        Value::Function(f) => {
            let module = i.function_module(f);
            let func = module.function(f.func);
            let main = func.id == module.main;
            let (source, short) = function_sources(i, f);
            let (line, last) = if main {
                (0, 0)
            } else {
                (
                    i.function_line_of(f, func.span.start),
                    i.function_line_of(f, func.span.end),
                )
            };
            let root = i.function_chunk_identity(f).2;
            t.set_str("what", Value::from_str(if main { "main" } else { "Lua" }));
            t.set_str("source", source);
            t.set_str("short_src", short);
            t.set_str("linedefined", Value::Int(i.displayed_line(line, root) as i64));
            t.set_str(
                "lastlinedefined",
                Value::Int(i.displayed_line(last, root) as i64),
            );
            t.set_str("currentline", Value::Int(-1));
            t.set_str("nparams", Value::Int(func.params.len() as i64));
            t.set_str("isvararg", Value::Bool(func.vararg));
            t.set_str("nups", Value::Int(func.upvalues.len() as i64));
            t.set_str("name", func.name.clone().map(Value::string).unwrap_or(Value::Nil));
            t.set_str("func", first.clone());
        }
        Value::Native(n) => {
            t.set_str("what", Value::from_str("C"));
            t.set_str("source", Value::from_str("=[C]"));
            t.set_str("short_src", Value::from_str("[C]"));
            t.set_str("currentline", Value::Int(-1));
            t.set_str("linedefined", Value::Int(-1));
            t.set_str("name", Value::string(n.name.to_string()));
            t.set_str("func", first.clone());
        }
        Value::Builtin(b) => {
            t.set_str("what", Value::from_str("C"));
            t.set_str("source", Value::from_str("=[C]"));
            t.set_str("short_src", Value::from_str("[C]"));
            t.set_str("currentline", Value::Int(-1));
            t.set_str("linedefined", Value::Int(-1));
            t.set_str("name", Value::string(b.name.to_string()));
            t.set_str("func", first.clone());
        }
        Value::Int(_) | Value::Num(_) => {
            let level = i.check_int(&first, "getinfo", 1)?;
            // A negative or too-deep level names no active function; the
            // reference returns nil rather than raising.
            let Ok(level) = usize::try_from(level) else {
                return one(Value::Nil);
            };
            let Some(frame) = i.frame_level(level) else {
                return one(Value::Nil);
            };
            if !frame.is_lua() {
                t.set_str("what", Value::from_str("C"));
                t.set_str("source", Value::from_str("=[C]"));
                t.set_str("short_src", Value::from_str("[C]"));
                t.set_str("currentline", Value::Int(-1));
                t.set_str("linedefined", Value::Int(-1));
                if let Some(function) = frame.function() {
                    t.set_str("func", function.clone());
                }
            } else {
                let (source, short) = frame_sources(frame);
                let root = frame.is_root();
                let main = frame.defined() == Some(0);
                t.set_str("what", Value::from_str(if main { "main" } else { "Lua" }));
                t.set_str("source", source);
                t.set_str("short_src", short);
                t.set_str(
                    "currentline",
                    Value::Int(i.displayed_line(frame.line(), root) as i64),
                );
                t.set_str(
                    "linedefined",
                    Value::Int(i.displayed_line(frame.defined().unwrap_or(0), root) as i64),
                );
                t.set_str(
                    "lastlinedefined",
                    Value::Int(
                        i.displayed_line(frame.last_defined().unwrap_or(0), root) as i64,
                    ),
                );
                if let Some(function) = frame.function() {
                    t.set_str("func", function.clone());
                    if let Value::Function(f) = function {
                        let module = i.function_module(f);
                        let body = module.function(f.func);
                        t.set_str("nparams", Value::Int(body.params.len() as i64));
                        t.set_str("isvararg", Value::Bool(body.vararg));
                        t.set_str("nups", Value::Int(body.upvalues.len() as i64));
                    }
                }
            }
        }
        _ => return one(Value::Nil),
    }
    one(Value::Table(Rc::new(RefCell::new(t))))
}

fn d_getregistry(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(Value::table())
}

/// Luau's `debug.info(subject, options)`: the option letters select the values
/// returned, in order: `s` source, `l` line, `n` name, `f` function, `a`
/// arity (parameter count then vararg flag). A numeric subject is a stack
/// level, zero being `info` itself.
fn d_info(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let options = arg_str(&args, 1, "info")?;
    let options = String::from_utf8_lossy(&options).into_owned();
    if options.is_empty() || !options.bytes().all(|b| matches!(b, b's' | b'l' | b'n' | b'f' | b'a')) {
        return Err(lua_err("invalid argument #2 to 'info' (invalid option)"));
    }

    // `lua_isnumber` accepts a numeric string, and `lua_tointeger` truncates
    // toward zero before the range check; a NaN or an out-of-range double
    // becomes the indefinite value and is therefore negative.
    let level = match &args[0] {
        Value::Int(level) => Some(*level),
        Value::Num(level) => Some(luau_number_to_int(*level)),
        Value::Str(s) => parse_number_bytes_luau(s).map(|n| luau_number_to_int(n.as_f64())),
        _ => None,
    };
    let (source, line, name, func, nparams, isvararg) = match &args[0] {
        _ if level.is_some() => {
            let level = level.unwrap_or_default();
            // The range check runs after the truncation, and a level that is
            // merely too deep names no active function: the reference then
            // returns no values rather than raising.
            if level < 0 {
                return Err(lua_err("invalid argument #1 to 'info' (level can't be negative)"));
            }
            let Some(frame) = i.frame_level(level as usize) else {
                return Ok(Vec::new());
            };
            let source = if frame.is_lua() {
                frame_sources(frame).1
            } else {
                Value::from_str("[C]")
            };
            let root = frame.is_root();
            let (nparams, isvararg) = match frame.function() {
                Some(Value::Function(f)) => {
                    let module = i.function_module(f);
                    let body = module.function(f.func);
                    (body.params.len() as i64, body.vararg)
                }
                _ => (0, false),
            };
            (
                source,
                Value::Int(if frame.is_lua() {
                    i.displayed_line(frame.line(), root) as i64
                } else {
                    -1
                }),
                Value::string(frame.name().to_string()),
                frame.function().cloned().unwrap_or(Value::Nil),
                Value::Int(nparams),
                Value::Bool(isvararg),
            )
        }
        Value::Function(f) => {
            let f = f.clone();
            let module = i.function_module(&f);
            let body = module.function(f.func);
            let main = body.id == module.main;
            let root = i.function_chunk_identity(&f).2;
            // Luau reports the main function's definition as line one, not
            // zero like PUC Lua's debug.getinfo.
            let line = if main {
                1
            } else {
                i.function_line_of(&f, body.span.start)
            };
            // Read everything out of the borrowed body before the function
            // value moves into the result.
            let name = body.name.clone().map(Value::string).unwrap_or(Value::Nil);
            let nparams = body.params.len() as i64;
            let vararg = body.vararg;
            let source = function_sources(i, &f).1;
            (
                source,
                Value::Int(i.displayed_line(line, root) as i64),
                name,
                Value::Function(f),
                Value::Int(nparams),
                Value::Bool(vararg),
            )
        }
        Value::Native(n) => (
            Value::from_str("[C]"),
            Value::Int(-1),
            Value::string(n.name.to_string()),
            args[0].clone(),
            Value::Int(0),
            Value::Bool(false),
        ),
        Value::Builtin(b) => (
            Value::from_str("[C]"),
            Value::Int(-1),
            Value::string(b.name.to_string()),
            args[0].clone(),
            Value::Int(0),
            Value::Bool(false),
        ),
        _ => return Err(lua_err("invalid argument #1 to 'info' (function or level expected)")),
    };

    let mut out = Vec::new();
    for option in options.bytes() {
        match option {
            b's' => out.push(source.clone()),
            b'l' => out.push(line.clone()),
            b'n' => out.push(name.clone()),
            b'f' => out.push(func.clone()),
            b'a' => {
                out.push(nparams.clone());
                out.push(isvararg.clone());
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `debug.getmetatable(v)`: the raw metatable of any value, ignoring a
/// `__metatable` guard. Unlike the base `getmetatable`, it also exposes the
/// shared metatable of a primitive type.
fn d_getmetatable(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match i.raw_metatable(&arg(&args, 0)) {
        Some(mt) => one(Value::Table(mt)),
        None => one(Value::Nil),
    }
}

/// `debug.setmetatable(v, mt)`: installs or removes a metatable without
/// honouring `__metatable`. Tables and userdata keep a per-value metatable;
/// every other value shares one per type, exactly like the reference
/// interpreter, so setting it for `1` also affects `2.5`.
fn d_setmetatable(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = arg(&args, 0);
    let mt = match arg(&args, 1) {
        Value::Nil => None,
        Value::Table(t) => Some(t),
        other => {
            return Err(lua_err(format!(
                "bad argument #2 to 'setmetatable' (nil or table expected, got {})",
                other.type_name()
            )))
        }
    };
    match &v {
        Value::Table(t) => t.borrow_mut().metatable = mt,
        Value::UserData(u) => *u.metatable.borrow_mut() = mt,
        other => i.set_type_metatable(other.type_name(), mt),
    }
    one(v)
}

fn d_unsupported(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    i.note_unsupported("debug hook/upvalue manipulation");
    one(Value::Nil)
}


