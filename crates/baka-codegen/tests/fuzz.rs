//! Deterministic grammar-directed parser/printer robustness fuzzing.
//!
//! Every case is a syntactically valid Lua or Luau chunk built from a fixed
//! seed. A case is accepted only when the whole pipeline is stable:
//!
//! 1. `baka_parser::parse` accepts the generated source (a parser panic or
//!    rejection is a hard failure, because the generator only emits valid
//!    syntax);
//! 2. `baka_ir::lower_chunk` either succeeds or reports a lowering error
//!    together with the source, which is counted and printed but does not fail
//!    the run;
//! 3. `baka_codegen::generate` prints the module;
//! 4. the printed text parses again;
//! 5. re-lowering and printing the printed text is a byte-for-byte fixed point.
//!
//! The generator is grammar directed instead of mutation based: it only emits
//! statement and expression forms the union grammar accepts, so a rejected
//! case points at a real parser bug rather than at random byte soup.
//!
//! A small sample of plain-Lua outputs is additionally compiled with
//! `luac -p` when the compiler is on `PATH`. Generated code is never
//! executed: arbitrary generated code can loop forever.

use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use baka_codegen::{generate, CodegenConfig};
use baka_ir::lower_chunk;
use baka_parser::parse;

const FUZZ_SEED: u64 = 0x5EED_BA4A_1234_5678;
const STRESS_SEED: u64 = 0x0BAD_F00D_CAFE_2468;

#[test]
fn fuzz_roundtrip() {
    let stats = run_fuzz(1500, FUZZ_SEED, 50);
    assert_eq!(stats.cases, 1500, "every generated case must be checked");
}

#[test]
#[ignore]
fn fuzz_stress() {
    let stats = run_fuzz(20_000, STRESS_SEED, 0);
    assert_eq!(stats.cases, 20_000, "every generated case must be checked");
}

#[derive(Default)]
struct Stats {
    cases: usize,
    luau_cases: usize,
    plain_cases: usize,
    lowered: usize,
    lower_errors: usize,
    lua_checked: usize,
}

fn run_fuzz(cases: usize, seed: u64, lua_checks: usize) -> Stats {
    let luac = if lua_checks > 0 {
        match find_luac() {
            Some(path) => {
                eprintln!("fuzz: luac -p compile checks enabled");
                Some(path)
            }
            None => {
                eprintln!("fuzz: luac not on PATH, skipping compile checks");
                None
            }
        }
    } else {
        None
    };
    let repro = repro_dir();
    std::fs::create_dir_all(&repro).expect("create fuzz repro directory");

    let mut stats = Stats::default();
    for index in 0..cases {
        let case_seed = seed ^ (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let (src, luau) = generate_case(case_seed);
        stats.cases += 1;
        if luau {
            stats.luau_cases += 1;
        } else {
            stats.plain_cases += 1;
        }

        let printed = check_case(index, case_seed, &src, &mut stats);
        if !luau && stats.lua_checked < lua_checks {
            if let (Some(printed), Some(luac)) = (printed.as_deref(), luac.as_deref()) {
                check_with_luac(index, case_seed, &src, printed, luac, &repro);
                stats.lua_checked += 1;
            }
        }
    }

    eprintln!(
        "fuzz: {} cases ({} Luau, {} plain Lua), {} lowered, {} lowering errors, {} luac checks",
        stats.cases,
        stats.luau_cases,
        stats.plain_cases,
        stats.lowered,
        stats.lower_errors,
        stats.lua_checked
    );
    stats
}

fn generate_case(seed: u64) -> (String, bool) {
    let mut generator = Generator::new(seed);
    generator.chunk();
    (generator.src, generator.luau)
}

fn check_case(index: usize, seed: u64, src: &str, stats: &mut Stats) -> Option<String> {
    let cfg = CodegenConfig::default();

    let chunk = match catch(|| parse(src)) {
        Ok(Ok(chunk)) => chunk,
        Ok(Err(e)) => fail_case(
            index,
            seed,
            src,
            None,
            None,
            &format!("generated chunk rejected by the parser: {e}"),
        ),
        Err(panic) => fail_case(
            index,
            seed,
            src,
            None,
            None,
            &format!("parser panicked on generated chunk: {panic}"),
        ),
    };

    let module = match catch(|| lower_chunk(&chunk)) {
        Ok(Ok(module)) => module,
        Ok(Err(e)) => {
            stats.lower_errors += 1;
            eprintln!(
                "fuzz case {index} (seed 0x{seed:016x}) lowering error: {e}\n--- source ---\n{src}\n--- end ---"
            );
            return None;
        }
        Err(panic) => fail_case(
            index,
            seed,
            src,
            None,
            None,
            &format!("lowering panicked on generated chunk: {panic}"),
        ),
    };
    stats.lowered += 1;

    let first = match catch(|| generate(&module, &cfg)) {
        Ok(generated) => generated,
        Err(panic) => fail_case(
            index,
            seed,
            src,
            None,
            None,
            &format!("codegen panicked: {panic}"),
        ),
    };
    let printed = first.code;

    let chunk2 = match catch(|| parse(&printed)) {
        Ok(Ok(chunk)) => chunk,
        Ok(Err(e)) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            None,
            &format!("printed output does not parse: {e}"),
        ),
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            None,
            &format!("parser panicked on printed output: {panic}"),
        ),
    };

    let module2 = match catch(|| lower_chunk(&chunk2)) {
        Ok(Ok(module)) => module,
        Ok(Err(e)) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            None,
            &format!("printed output does not lower: {e}"),
        ),
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            None,
            &format!("lowering panicked on printed output: {panic}"),
        ),
    };

    let second = match catch(|| generate(&module2, &cfg)) {
        Ok(generated) => generated.code,
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            None,
            &format!("codegen panicked on reprinted module: {panic}"),
        ),
    };

    let chunk3 = match catch(|| parse(&second)) {
        Ok(Ok(chunk)) => chunk,
        Ok(Err(e)) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &second)),
            &format!("second print does not parse: {e}"),
        ),
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &second)),
            &format!("parser panicked on second print: {panic}"),
        ),
    };

    let module3 = match catch(|| lower_chunk(&chunk3)) {
        Ok(Ok(module)) => module,
        Ok(Err(e)) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &second)),
            &format!("second print does not lower: {e}"),
        ),
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &second)),
            &format!("lowering panicked on second print: {panic}"),
        ),
    };

    let third = match catch(|| generate(&module3, &cfg)) {
        Ok(generated) => generated.code,
        Err(panic) => fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &second)),
            &format!("codegen panicked on third module: {panic}"),
        ),
    };

    if second != third {
        fail_case(
            index,
            seed,
            src,
            Some(&printed),
            Some((&second, &third)),
            "printer is not a fixed point: second and third prints differ",
        );
    }

    Some(printed)
}

fn fail_case(
    index: usize,
    seed: u64,
    src: &str,
    printed: Option<&str>,
    second: Option<(&str, &str)>,
    detail: &str,
) -> ! {
    let dir = repro_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("failure-{index}-source.lua")), src);
    if let Some(text) = printed {
        let _ = std::fs::write(dir.join(format!("failure-{index}-printed.lua")), text);
    }
    if let Some((second, third)) = second {
        let _ = std::fs::write(dir.join(format!("failure-{index}-second.lua")), second);
        let _ = std::fs::write(dir.join(format!("failure-{index}-third.lua")), third);
    }

    let mut message = format!(
        "fuzz case {index} (seed 0x{seed:016x}) failed: {detail}\n--- source ---\n{src}\n"
    );
    if let Some(text) = printed {
        message.push_str("--- printed ---\n");
        message.push_str(text);
        message.push('\n');
    }
    if let Some((second, third)) = second {
        message.push_str("--- second print ---\n");
        message.push_str(second);
        message.push_str("\n--- third print ---\n");
        message.push_str(third);
        message.push('\n');
    }
    message.push_str("--- end ---");
    panic!("{message}");
}

fn catch<T, F: FnOnce() -> T>(f: F) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|payload| {
        if let Some(text) = payload.downcast_ref::<&'static str>() {
            (*text).to_string()
        } else if let Some(text) = payload.downcast_ref::<String>() {
            text.clone()
        } else {
            "non-string panic payload".to_string()
        }
    })
}

fn repro_dir() -> PathBuf {
    // std::env::temp_dir() is C:\\Users\\nikla\\AppData\\Local\\Temp on this host.
    std::env::temp_dir().join("opencode").join("fuzz-repro")
}

fn find_luac() -> Option<PathBuf> {
    let path = PathBuf::from("luac");
    match Command::new(&path)
        .arg("-v")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Some(path),
        _ => None,
    }
}

fn check_with_luac(index: usize, seed: u64, src: &str, printed: &str, luac: &Path, dir: &Path) {
    let path = dir.join("case.lua");
    std::fs::write(&path, printed).expect("write case.lua for luac");
    match run_compile_check(luac, &path) {
        Ok(()) => {}
        Err(e) => fail_case(
            index,
            seed,
            src,
            Some(printed),
            None,
            &format!("luac -p rejected the printed Lua: {e}"),
        ),
    }
}

fn run_compile_check(luac: &Path, script: &Path) -> Result<(), String> {
    let mut child = Command::new(luac)
        .arg("-p")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start luac: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut output = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_string(&mut output);
                }
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut output);
                }
                if status.success() {
                    return Ok(());
                }
                return Err(if output.trim().is_empty() {
                    format!("luac exited with {status}")
                } else {
                    output.trim().to_string()
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("luac timed out after 5 seconds".to_string());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("waiting for luac failed: {e}")),
        }
    }
}

// -- deterministic PRNG ----------------------------------------------------

/// xorshift64* with a fixed seed. The sequence is fully determined by the
/// seed, so every failure is reproducible from the reported case number.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % n.max(1) as u64) as u32
    }

    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, values: &'a [T]) -> &'a T {
        &values[self.below(values.len() as u32) as usize]
    }

    fn range(&mut self, low: i64, high: i64) -> i64 {
        debug_assert!(high >= low);
        let span = (high as i128 - low as i128 + 1) as u128;
        (low as i128 + (self.next_u64() as u128 % span) as i128) as i64
    }
}

// -- grammar vocabulary -----------------------------------------------------

const GLOBALS: &[&str] = &[
    "print", "tostring", "tonumber", "type", "pairs", "ipairs", "next", "select", "assert", "error",
    "pcall", "xpcall", "rawget", "rawset", "setmetatable", "getmetatable", "math", "string", "table",
    "coroutine", "os", "data0", "data1", "obj0", "obj1", "obj2", "f0", "f1",
];

const FIELDS: &[&str] = &[
    "x", "y", "z", "name", "value", "field", "item", "next", "first", "last", "key", "kind", "count",
    "size", "data", "run", "get", "set", "update", "apply", "call", "handler", "self", "left", "right",
];

const METHODS: &[&str] = &[
    "run", "get", "set", "update", "apply", "call", "find", "push", "pop", "map", "each", "next",
    "format", "sub", "upper", "lower", "split", "join",
];

const BIN_OPS: &[&str] = &[
    "+", "-", "*", "/", "//", "%", "^", "..", "==", "~=", "<", "<=", ">", ">=", "and", "or", "&", "|",
    "~", "<<", ">>",
];

const COMPOUND_OPS: &[&str] = &["+=", "-=", "*=", "/=", "//=", "%=", "^=", "..="];

const TYPE_TEXTS: &[&str] = &[
    "number",
    "string",
    "boolean",
    "any",
    "unknown",
    "never",
    "nil",
    "number?",
    "number | string",
    "number & string",
    "{number}",
    "{string}",
    "{ x: number, y: string }",
    "{ [string]: number }",
    "(number) -> string",
    "(number, string) -> boolean",
    "() -> ()",
    "typeof(print)",
    "Vector3",
    "Array<number>",
];

const SPECIAL_STRINGS: &[&str] = &[
    r#""\65\066\x43\u{44}""#,
    r#""\0""#,
    r#""\0001""#,
    r#""\255\254\127\128""#,
    r#""\u{1F600}\u{10FFFF}""#,
    r#""\z   ignored""#,
    r#""back\\slash\"quote""#,
    r#""line\nbreak\tand\rcarriage""#,
    r#""\a\b\f\v""#,
    r#"[=[a ]] b]=]"#,
    r#"[==[raw ]] and ]=] text]==]"#,
    "[[long\nstring]]",
    r#""\x00""#,
    r#""\0\1\2\3""#,
];

// -- generator --------------------------------------------------------------

struct Generator {
    rng: Rng,
    luau: bool,
    src: String,
    indent: usize,
    /// Block nesting including function bodies. Used to bound closure nesting.
    level: u32,
    scopes: Vec<Vec<String>>,
    vararg: Vec<bool>,
    next_local: u32,
}

impl Generator {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let luau = rng.chance(40);
        Generator {
            rng,
            luau,
            src: String::new(),
            indent: 0,
            level: 0,
            scopes: vec![Vec::new()],
            vararg: vec![true],
            next_local: 0,
        }
    }

    fn chunk(&mut self) {
        if self.luau {
            self.src.push_str("--!strict\n");
        }
        self.level += 1;
        let count = 2 + self.rng.below(4);
        for _ in 0..count {
            self.stmt(false, 0, true);
        }
        self.terminator(false, 0);
        self.level -= 1;
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.src.push_str("  ");
        }
    }

    fn line(&mut self, text: &str) {
        self.write_indent();
        self.src.push_str(text);
        self.src.push('\n');
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop().expect("scope stack underflow");
    }

    fn current_scope(&mut self) -> &mut Vec<String> {
        self.scopes.last_mut().expect("current scope")
    }

    fn visible_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for scope in self.scopes.iter().rev() {
            for name in scope.iter().rev() {
                if !out.contains(name) {
                    out.push(name.clone());
                }
            }
        }
        out
    }

    fn name_ref(&mut self) -> String {
        let locals = self.visible_names();
        if !locals.is_empty() && self.rng.chance(65) {
            self.rng.pick(&locals).clone()
        } else {
            self.rng.pick(GLOBALS).to_string()
        }
    }

    fn fresh_name(&mut self) -> String {
        self.next_local += 1;
        format!("v{}", self.next_local)
    }

    fn new_local_name(&mut self) -> String {
        let locals = self.visible_names();
        if !locals.is_empty() && self.rng.chance(22) {
            self.rng.pick(&locals).clone()
        } else {
            self.fresh_name()
        }
    }

    fn current_vararg(&self) -> bool {
        *self.vararg.last().unwrap_or(&false)
    }

    fn expr_depth(&self, statement_depth: u32) -> u32 {
        3u32.saturating_sub(statement_depth).max(1)
    }

    // -- statements ---------------------------------------------------------

    fn stmt(&mut self, in_loop: bool, depth: u32, top: bool) {
        if depth >= 2 {
            let roll = self.rng.below(100);
            if roll < 40 {
                self.local_stmt(depth);
            } else if roll < 70 {
                self.assign_stmt(depth);
            } else if roll < 92 {
                self.call_stmt(depth);
            } else if self.luau {
                self.compound_stmt(depth);
            } else {
                self.call_stmt(depth);
            }
            return;
        }

        let roll = self.rng.below(100);
        if roll < 14 {
            self.local_stmt(depth);
        } else if roll < 25 {
            self.assign_stmt(depth);
        } else if roll < 38 {
            self.call_stmt(depth);
        } else if roll < 45 {
            self.do_stmt(in_loop, depth);
        } else if roll < 55 {
            self.if_stmt(in_loop, depth);
        } else if roll < 63 {
            self.while_stmt(depth);
        } else if roll < 70 {
            self.repeat_stmt(depth);
        } else if roll < 78 {
            self.numeric_for(depth);
        } else if roll < 86 {
            self.generic_for(depth);
        } else if roll < 91 {
            self.function_decl(depth);
        } else if roll < 96 {
            self.local_function(depth);
        } else if self.luau && top && self.rng.chance(50) {
            self.type_alias_stmt();
        } else if self.luau {
            self.compound_stmt(depth);
        } else {
            self.call_stmt(depth);
        }
    }

    fn block_body(&mut self, max_stmts: u32, in_loop: bool, depth: u32) {
        self.push_scope();
        self.level += 1;
        let count = 1 + self.rng.below(max_stmts.max(1));
        for _ in 0..count {
            self.stmt(in_loop, depth, false);
        }
        self.terminator(in_loop, depth);
        self.level -= 1;
        self.pop_scope();
    }

    fn terminator(&mut self, in_loop: bool, depth: u32) {
        let roll = self.rng.below(100);
        if in_loop && roll < 14 {
            if self.luau && roll >= 7 {
                self.line("continue");
            } else {
                self.line("break");
            }
            return;
        }
        if roll < 55 {
            let values = if self.rng.chance(65) {
                let count = 1 + self.rng.below(3);
                let ed = self.expr_depth(depth);
                self.expr_list(count, ed)
            } else {
                Vec::new()
            };
            if values.is_empty() {
                self.line("return");
            } else {
                self.line(&format!("return {}", values.join(", ")));
            }
        }
    }

    fn local_stmt(&mut self, depth: u32) {
        let count = 1 + self.rng.below(3);
        let mut names: Vec<String> = Vec::new();
        for _ in 0..count {
            let mut name = self.new_local_name();
            if names.contains(&name) {
                name = self.fresh_name();
            }
            names.push(name);
        }

        // Initializers are evaluated before the new names enter scope, so a
        // generated 'local x = x' reads the outer or global x, like Lua.
        let values = if self.rng.chance(85) {
            let count = 1 + self.rng.below(3);
            let ed = self.expr_depth(depth);
            self.expr_list(count, ed)
        } else {
            Vec::new()
        };

        let mut rendered: Vec<String> = Vec::new();
        for name in &names {
            let mut text = name.clone();
            if self.luau && self.rng.chance(35) {
                let ty = self.type_text();
                text.push_str(": ");
                text.push_str(&ty);
            }
            rendered.push(text);
        }

        let mut stmt = String::from("local ");
        stmt.push_str(&rendered.join(", "));
        if !values.is_empty() {
            stmt.push_str(" = ");
            stmt.push_str(&values.join(", "));
        }
        self.line(&stmt);

        for name in names {
            self.current_scope().push(name);
        }
    }

    fn assign_stmt(&mut self, depth: u32) {
        let count = 1 + self.rng.below(3);
        let mut targets = Vec::new();
        for _ in 0..count {
            targets.push(self.place(depth));
        }
        let value_count = 1 + self.rng.below(3);
        let values = self.expr_list(value_count, self.expr_depth(depth));
        self.line(&format!("{} = {}", targets.join(", "), values.join(", ")));
    }

    fn call_stmt(&mut self, depth: u32) {
        let ed = self.expr_depth(depth).saturating_sub(1);
        // A statement must not start with '('. In Lua an opening parenthesis
        // on a new line continues the previous expression as a call, so a
        // local assignment followed by "(g)()" would parse as a call of the
        // previous value and the following '=' would be a syntax error.
        // Starting from a name keeps every statement unambiguous.
        let mut call = self.name_ref();
        call.push_str(&self.call_args(ed));
        let extra = self.rng.below(3);
        for _ in 0..extra {
            match self.rng.below(3) {
                0 => {
                    let args = self.call_args(ed.saturating_sub(1));
                    call.push_str(&args);
                }
                1 => {
                    let field = self.rng.pick(FIELDS).to_string();
                    call.push('.');
                    call.push_str(&field);
                    let args = self.call_args(ed.saturating_sub(1));
                    call.push_str(&args);
                }
                _ => {
                    let method = self.rng.pick(METHODS).to_string();
                    call.push(':');
                    call.push_str(&method);
                    let args = self.call_args(ed.saturating_sub(1));
                    call.push_str(&args);
                }
            }
        }
        self.line(&call);
    }

    fn compound_stmt(&mut self, depth: u32) {
        let target = self.place(depth);
        let op = *self.rng.pick(COMPOUND_OPS);
        let value = self.expr(self.expr_depth(depth).saturating_sub(1));
        self.line(&format!("{target} {op} {value}"));
    }

    fn do_stmt(&mut self, in_loop: bool, depth: u32) {
        self.line("do");
        self.indent += 1;
        self.block_body(2, in_loop, depth + 1);
        self.indent -= 1;
        self.line("end");
    }

    fn if_stmt(&mut self, in_loop: bool, depth: u32) {
        let cond = self.expr(self.expr_depth(depth));
        self.line(&format!("if {cond} then"));
        self.indent += 1;
        self.block_body(2, in_loop, depth + 1);
        self.indent -= 1;

        if self.rng.chance(35) {
            let cond = self.expr(self.expr_depth(depth));
            self.line(&format!("elseif {cond} then"));
            self.indent += 1;
            self.block_body(2, in_loop, depth + 1);
            self.indent -= 1;
        }
        if self.rng.chance(55) {
            self.line("else");
            self.indent += 1;
            self.block_body(2, in_loop, depth + 1);
            self.indent -= 1;
        }
        self.line("end");
    }

    fn while_stmt(&mut self, depth: u32) {
        let cond = self.expr(self.expr_depth(depth));
        self.line(&format!("while {cond} do"));
        self.indent += 1;
        self.block_body(2, true, depth + 1);
        self.indent -= 1;
        self.line("end");
    }

    fn repeat_stmt(&mut self, depth: u32) {
        self.line("repeat");
        self.push_scope();
        self.level += 1;
        self.indent += 1;
        let count = 1 + self.rng.below(3);
        for _ in 0..count {
            self.stmt(true, depth + 1, false);
        }
        self.terminator(true, depth + 1);
        // Lua scoping: locals declared in the body are visible in the
        // until-condition, so the condition is generated before the scope is
        // popped.
        let cond = self.expr(self.expr_depth(depth));
        self.indent -= 1;
        self.level -= 1;
        self.pop_scope();
        self.line(&format!("until {cond}"));
    }

    fn numeric_for(&mut self, depth: u32) {
        let ed = self.expr_depth(depth);
        let start = self.expr(ed);
        let limit = self.expr(ed);
        let step = if self.rng.chance(50) {
            Some(self.expr(ed))
        } else {
            None
        };
        let var = self.new_local_name();
        let ty = if self.luau && self.rng.chance(30) {
            Some(self.type_text())
        } else {
            None
        };
        let mut header = format!("for {var}");
        if let Some(ty) = ty {
            header.push_str(": ");
            header.push_str(&ty);
        }
        header.push_str(" = ");
        header.push_str(&start);
        header.push_str(", ");
        header.push_str(&limit);
        if let Some(step) = step {
            header.push_str(", ");
            header.push_str(&step);
        }
        header.push_str(" do");
        self.line(&header);

        self.push_scope();
        self.current_scope().push(var);
        self.indent += 1;
        self.block_body(2, true, depth + 1);
        self.indent -= 1;
        self.pop_scope();
        self.line("end");
    }

    fn generic_for(&mut self, depth: u32) {
        let name_count = 1 + self.rng.below(2);
        let mut names: Vec<String> = Vec::new();
        for _ in 0..name_count {
            let mut name = self.new_local_name();
            if names.contains(&name) {
                name = self.fresh_name();
            }
            names.push(name);
        }
        let expr_count = 1 + self.rng.below(2);
        let exprs = self.expr_list(expr_count, self.expr_depth(depth));

        let mut rendered: Vec<String> = Vec::new();
        for name in &names {
            let mut text = name.clone();
            if self.luau && self.rng.chance(30) {
                let ty = self.type_text();
                text.push_str(": ");
                text.push_str(&ty);
            }
            rendered.push(text);
        }

        self.line(&format!(
            "for {} in {} do",
            rendered.join(", "),
            exprs.join(", ")
        ));
        self.push_scope();
        for name in names {
            self.current_scope().push(name);
        }
        self.indent += 1;
        self.block_body(2, true, depth + 1);
        self.indent -= 1;
        self.pop_scope();
        self.line("end");
    }

    fn function_decl(&mut self, depth: u32) {
        let base = format!("obj{}", self.rng.below(3));
        let mut target = base;
        let field_count = self.rng.below(3);
        for _ in 0..field_count {
            let field = self.rng.pick(FIELDS).to_string();
            target.push('.');
            target.push_str(&field);
        }
        if self.rng.chance(30) {
            let method = self.rng.pick(METHODS).to_string();
            target.push(':');
            target.push_str(&method);
        }

        let params = self.params_list();
        let generic = self.luau && self.rng.chance(15);
        let ret = if self.luau && self.rng.chance(25) {
            Some(self.type_text())
        } else {
            None
        };
        let mut header = format!("function {target}");
        if generic {
            header.push_str("<T>");
        }
        header.push('(');
        header.push_str(&params.src);
        header.push(')');
        if let Some(ret) = ret {
            header.push_str(": ");
            header.push_str(&ret);
        }
        self.line(&header);
        self.function_body(&params.names, params.vararg, depth);
    }

    fn local_function(&mut self, depth: u32) {
        // The name is visible inside its own body, so it is added to the
        // current scope before the body is generated.
        let name = self.new_local_name();
        let params = self.params_list();
        let generic = self.luau && self.rng.chance(15);
        let ret = if self.luau && self.rng.chance(25) {
            Some(self.type_text())
        } else {
            None
        };
        let mut header = format!("local function {name}");
        if generic {
            header.push_str("<T>");
        }
        header.push('(');
        header.push_str(&params.src);
        header.push(')');
        if let Some(ret) = ret {
            header.push_str(": ");
            header.push_str(&ret);
        }
        self.line(&header);
        self.current_scope().push(name);
        self.function_body(&params.names, params.vararg, depth);
    }

    fn function_body(&mut self, params: &[String], is_vararg: bool, depth: u32) {
        self.indent += 1;
        self.vararg.push(is_vararg);
        self.push_scope();
        for name in params {
            self.current_scope().push(name.clone());
        }
        self.block_body(2, false, depth + 1);
        self.pop_scope();
        self.vararg.pop();
        self.indent -= 1;
        self.line("end");
    }

    fn type_alias_stmt(&mut self) {
        let exported = self.rng.chance(20);
        self.next_local += 1;
        let name = format!("Alias{}", self.next_local);
        let ty = self.type_text();
        let prefix = if exported { "export " } else { "" };
        self.line(&format!("{prefix}type {name} = {ty}"));
    }

    // -- names and places ---------------------------------------------------

    fn place(&mut self, depth: u32) -> String {
        // Rooted at a name for the same reason as call_stmt: an assignment may
        // not begin with '(' without being parsed as a continuation of the
        // previous statement.
        let mut base = self.name_ref();
        let links = self.rng.below(4);
        let ed = self.expr_depth(depth).min(2);
        for _ in 0..links {
            if self.rng.chance(55) {
                let field = self.rng.pick(FIELDS).to_string();
                base.push('.');
                base.push_str(&field);
            } else {
                let key = if self.rng.chance(20) {
                    self.string_literal()
                } else {
                    let key_depth = ed.saturating_sub(1);
                    self.expr(key_depth)
                };
                // Spaces keep a long-string key from being lexed as the start
                // of a long bracket immediately after the opening bracket.
                base.push_str("[ ");
                base.push_str(&key);
                base.push_str(" ]");
            }
        }
        base
    }

    fn prefix(&mut self, depth: u32) -> String {
        if depth == 0 {
            return self.name_ref();
        }
        let roll = self.rng.below(100);
        if roll < 45 {
            self.name_ref()
        } else if roll < 61 {
            let obj = self.prefix(depth - 1);
            let field = self.rng.pick(FIELDS).to_string();
            format!("{obj}.{field}")
        } else if roll < 75 {
            let obj = self.prefix(depth - 1);
            let key = self.expr(depth - 1);
            format!("{obj}[ {key} ]")
        } else if roll < 89 {
            self.call_expr(depth - 1)
        } else {
            let inner = self.expr(depth - 1);
            format!("({inner})")
        }
    }

    // -- expressions --------------------------------------------------------

    fn expr_list(&mut self, count: u32, depth: u32) -> Vec<String> {
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            out.push(self.expr(depth));
        }
        out
    }

    fn expr(&mut self, depth: u32) -> String {
        if depth == 0 {
            return self.atom();
        }
        let roll = self.rng.below(100);
        if roll < 10 {
            self.atom()
        } else if roll < 20 {
            self.number_literal()
        } else if roll < 29 {
            self.string_literal()
        } else if roll < 41 {
            self.binary_expr(depth - 1)
        } else if roll < 47 {
            self.unary_expr(depth - 1)
        } else if roll < 56 {
            self.table_expr(depth - 1)
        } else if roll < 64 {
            self.call_expr(depth - 1)
        } else if roll < 71 {
            self.suffixed(depth - 1)
        } else if roll < 78 {
            self.closure_expr()
        } else if roll < 84 {
            let inner = self.expr(depth - 1);
            format!("({inner})")
        } else if roll < 88 && self.luau {
            self.if_expr(depth - 1)
        } else if roll < 92 && self.luau {
            self.interp_expr(depth - 1)
        } else if roll < 95 && self.luau {
            let inner = self.expr(depth - 1);
            let ty = self.type_text();
            format!("({inner} :: {ty})")
        } else {
            self.vararg_or_atom()
        }
    }

    fn atom(&mut self) -> String {
        let roll = self.rng.below(100);
        if roll < 45 {
            self.name_ref()
        } else if roll < 54 {
            "nil".to_string()
        } else if roll < 63 {
            if self.rng.chance(50) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        } else if roll < 72 {
            self.number_literal()
        } else if roll < 81 {
            self.string_literal()
        } else if roll < 90 {
            "{}".to_string()
        } else if self.current_vararg() && self.rng.chance(50) {
            "...".to_string()
        } else {
            self.name_ref()
        }
    }

    fn vararg_or_atom(&mut self) -> String {
        if self.current_vararg() && self.rng.chance(35) {
            "...".to_string()
        } else {
            self.atom()
        }
    }

    fn binary_expr(&mut self, depth: u32) -> String {
        let op = *self.rng.pick(BIN_OPS);
        let lhs = self.expr(depth);
        let rhs = self.expr(depth);
        let text = format!("{lhs} {op} {rhs}");
        if self.rng.chance(45) {
            format!("({text})")
        } else {
            text
        }
    }

    fn unary_expr(&mut self, depth: u32) -> String {
        let operand = self.expr(depth);
        match self.rng.below(4) {
            0 => format!("not {operand}"),
            // The space keeps a negative literal from becoming a comment.
            1 => format!("- {operand}"),
            2 => format!("#{operand}"),
            _ => format!("~{operand}"),
        }
    }

    fn suffixed(&mut self, depth: u32) -> String {
        let mut base = self.prefix(depth);
        let count = 1 + self.rng.below(2);
        for _ in 0..count {
            if self.rng.chance(45) {
                let field = self.rng.pick(FIELDS).to_string();
                base = format!("{base}.{field}");
            } else {
                let key = self.expr(depth.saturating_sub(1));
                base = format!("{base}[ {key} ]");
            }
            if self.rng.chance(20) {
                let method = self.rng.pick(METHODS).to_string();
                let args = self.arg_list(depth.saturating_sub(1));
                base = format!("{base}:{method}({})", args.join(", "));
            }
        }
        base
    }

    fn call_expr(&mut self, depth: u32) -> String {
        let base = self.prefix(depth);
        let method = if self.rng.chance(28) {
            Some(self.rng.pick(METHODS).to_string())
        } else {
            None
        };
        let args = self.call_args(depth);
        let mut call = match method {
            Some(method) => format!("{base}:{method}{args}"),
            None => format!("{base}{args}"),
        };
        if depth > 0 && self.rng.chance(30) {
            let args = self.call_args(depth - 1);
            match self.rng.below(3) {
                0 => call = format!("{call}{args}"),
                1 => {
                    let field = self.rng.pick(FIELDS).to_string();
                    call = format!("{call}.{field}{args}");
                }
                _ => {
                    let method = self.rng.pick(METHODS).to_string();
                    call = format!("{call}:{method}{args}");
                }
            }
        }
        call
    }

    fn call_args(&mut self, depth: u32) -> String {
        let roll = self.rng.below(100);
        if roll < 70 {
            let args = self.arg_list(depth);
            format!("({})", args.join(", "))
        } else if roll < 85 {
            self.table_expr(depth)
        } else {
            self.string_literal()
        }
    }

    fn arg_list(&mut self, depth: u32) -> Vec<String> {
        let count = self.rng.below(4);
        self.expr_list(count, depth)
    }

    fn multi_value_expr(&mut self, depth: u32) -> String {
        if self.current_vararg() && self.rng.chance(30) {
            "...".to_string()
        } else {
            self.call_expr(depth)
        }
    }

    fn capture<F: FnOnce(&mut Self)>(&mut self, f: F) -> String {
        let saved = std::mem::take(&mut self.src);
        f(self);
        std::mem::replace(&mut self.src, saved)
    }
}

struct Params {
    src: String,
    names: Vec<String>,
    vararg: bool,
}

impl Generator {
    fn params_list(&mut self) -> Params {
        let count = self.rng.below(3);
        let mut names: Vec<String> = Vec::new();
        let mut parts: Vec<String> = Vec::new();
        for _ in 0..count {
            let name = self.fresh_name();
            let mut text = name.clone();
            if self.luau && self.rng.chance(35) {
                let ty = self.type_text();
                text.push_str(": ");
                text.push_str(&ty);
            }
            names.push(name);
            parts.push(text);
        }
        let vararg = self.rng.chance(25);
        if vararg {
            if self.luau && self.rng.chance(30) {
                parts.push("...: any".to_string());
            } else {
                parts.push("...".to_string());
            }
        }
        Params {
            src: parts.join(", "),
            names,
            vararg,
        }
    }
}

impl Generator {
    fn table_expr(&mut self, depth: u32) -> String {
        let count = self.rng.below(6);
        if count == 0 {
            return "{}".to_string();
        }
        let mut fields: Vec<String> = Vec::new();
        for index in 0..count {
            let roll = self.rng.below(100);
            let field = if roll < 40 {
                if index + 1 == count && self.rng.chance(35) {
                    self.multi_value_expr(depth)
                } else {
                    self.expr(depth)
                }
            } else if roll < 75 {
                let name = self.rng.pick(FIELDS).to_string();
                let value = self.expr(depth);
                format!("{name} = {value}")
            } else {
                let key = self.expr(depth);
                let value = self.expr(depth);
                // Spaces around the key keep a long-string key unambiguous.
                format!("[ {key} ] = {value}")
            };
            fields.push(field);
        }
        let separator = if self.rng.chance(85) { ", " } else { "; " };
        let mut out = String::from("{ ");
        out.push_str(&fields.join(separator));
        if self.rng.chance(50) {
            out.push_str(separator.trim_end());
        }
        out.push_str(" }");
        out
    }

    fn closure_expr(&mut self) -> String {
        if self.level >= 3 {
            // Keep nesting bounded while still producing valid closures.
            return if self.rng.chance(50) {
                "function() return nil end".to_string()
            } else {
                "function(...) return ... end".to_string()
            };
        }

        let params = self.params_list();
        let ret = if self.luau && self.rng.chance(25) {
            Some(self.type_text())
        } else {
            None
        };
        let mut header = String::from("function(");
        header.push_str(&params.src);
        header.push(')');
        if let Some(ret) = ret {
            header.push_str(": ");
            header.push_str(&ret);
        }
        header.push('\n');

        let body = self.capture(|generator| {
            generator.indent += 1;
            generator.vararg.push(params.vararg);
            generator.push_scope();
            for name in &params.names {
                generator.current_scope().push(name.clone());
            }
            generator.block_body(2, false, 1);
            generator.pop_scope();
            generator.vararg.pop();
            generator.indent -= 1;
        });

        let mut out = String::new();
        out.push_str(&header);
        out.push_str(&body);
        for _ in 0..self.indent {
            out.push_str("  ");
        }
        out.push_str("end");
        out
    }

    fn if_expr(&mut self, depth: u32) -> String {
        let cond = self.expr(depth);
        let then_body = self.expr(depth);
        let else_body = self.expr(depth);
        if self.rng.chance(15) {
            let cond2 = self.expr(depth);
            let then2 = self.expr(depth);
            format!("(if {cond} then {then_body} elseif {cond2} then {then2} else {else_body})")
        } else {
            format!("(if {cond} then {then_body} else {else_body})")
        }
    }

    fn interp_expr(&mut self, depth: u32) -> String {
        let count = 1 + self.rng.below(3);
        let mut text = String::from("\x60");
        for _ in 0..count {
            if self.rng.chance(75) {
                let piece = self.interp_text();
                text.push_str(&piece);
            }
            let part = self.interp_part(depth);
            text.push('{');
            text.push_str(&part);
            text.push('}');
        }
        if self.rng.chance(70) {
            let piece = self.interp_text();
            text.push_str(&piece);
        }
        text.push('\x60');
        text
    }

    fn interp_text(&mut self) -> String {
        let words = [
            "alpha", "beta", "gamma", " x ", " 42 ", " ok ", "-", " + ", " : ", " / ", " ? ", " ! ",
            " [ok] ", " (x) ",
        ];
        let count = self.rng.below(3);
        let mut out = String::new();
        for _ in 0..count {
            let word = *self.rng.pick(&words);
            out.push_str(word);
        }
        out
    }

    fn interp_part(&mut self, _depth: u32) -> String {
        let roll = self.rng.below(100);
        if roll < 46 {
            self.name_ref()
        } else if roll < 66 {
            self.number_literal()
        } else if roll < 86 {
            let op = *self.rng.pick(BIN_OPS);
            let lhs = self.name_ref();
            let rhs = self.number_literal();
            format!("({lhs} {op} {rhs})")
        } else {
            let base = self.name_ref();
            let key = self.number_literal();
            format!("{base}[ {key} ]")
        }
    }

    // -- literals -----------------------------------------------------------

    fn number_literal(&mut self) -> String {
        let roll = self.rng.below(100);
        if roll < 19 {
            let value = self.rng.range(-1000, 1000);
            format!("{value}")
        } else if roll < 30 {
            let value = self.rng.next_u64();
            format!("0x{value:X}")
        } else if roll < 38 {
            let text = *self.rng.pick(&[
                "9223372036854775807",
                "9007199254740993",
                "9223372036854775808",
                "0xFFFFFFFFFFFFFFFF",
                "0x8000000000000000",
            ]);
            text.to_string()
        } else if roll < 50 {
            let whole = self.rng.range(0, 9_999);
            let fraction = self.rng.range(0, 9_999);
            format!("{whole}.{fraction}")
        } else if roll < 60 {
            let mantissa = 1 + self.rng.below(9);
            let exponent = self.rng.range(-30, 30);
            format!("{mantissa}e{exponent}")
        } else if roll < 68 {
            let digits = 1 + self.rng.below(999);
            if self.rng.chance(50) {
                format!(".{digits}")
            } else {
                format!("{digits}.")
            }
        } else if roll < 76 {
            if self.luau {
                let whole = self.rng.range(0, 999);
                let fraction = self.rng.range(0, 999);
                format!("{whole}.{fraction}")
            } else {
                let nibble = self.rng.below(16);
                let exponent = self.rng.range(-4, 4);
                format!("0x1.{nibble:X}p{exponent}")
            }
        } else if roll < 84 {
            let text = *self.rng.pick(&[
                "1e308",
                "1e-308",
                "1.7976931348623157e308",
                "2.2250738585072014e-308",
                "4.9e-324",
            ]);
            text.to_string()
        } else if roll < 92 {
            if self.luau {
                let bits = self.rng.below(16);
                let mut out = String::from("0b");
                for _ in 0..=bits {
                    out.push(if self.rng.chance(50) { '1' } else { '0' });
                }
                out
            } else {
                let value = self.rng.range(-9_999, 9_999);
                format!("{value}")
            }
        } else {
            let value = self.rng.range(0, 255);
            format!("{value}")
        }
    }

    fn string_literal(&mut self) -> String {
        let roll = self.rng.below(100);
        if roll < 30 {
            let bytes = self.random_string_bytes();
            short_string_from_bytes(&bytes)
        } else if roll < 48 {
            self.long_string_literal()
        } else if roll < 65 {
            self.rng.pick(SPECIAL_STRINGS).to_string()
        } else {
            let bytes = self.random_string_bytes();
            short_string_from_bytes(&bytes)
        }
    }

    fn random_string_bytes(&mut self) -> Vec<u8> {
        let len = self.rng.below(14) as usize;
        let pool: &[u8] = b"abczXYZ019 _-+=:.,;()[]{}'\"\\\n\t\r";
        let mut bytes = Vec::with_capacity(len + 4);
        for _ in 0..len {
            if self.rng.chance(18) {
                let specials: [u8; 10] = [0, 1, 7, 8, 11, 12, 0x7f, 0x80, 0xC3, 0xFF];
                bytes.push(*self.rng.pick(&specials));
            } else {
                bytes.push(*self.rng.pick(pool));
            }
        }
        if self.rng.chance(20) {
            bytes.extend_from_slice(b"\x0012");
        }
        if self.rng.chance(10) {
            bytes.extend_from_slice("é".as_bytes());
        }
        bytes
    }

    fn long_string_literal(&mut self) -> String {
        let level = self.rng.below(3) as usize;
        let open = format!("[{}[", "=".repeat(level));
        let close = format!("]{}]", "=".repeat(level));
        let words = [
            "alpha",
            "beta",
            " gamma ",
            "123",
            " line\n",
            "\"quote\"",
            "'single'",
            "\\raw",
            " = ",
            " { ",
            " } ",
            "-",
        ];
        let count = 1 + self.rng.below(5) as usize;
        let mut content = String::new();
        if self.rng.chance(20) {
            content.push('\n');
        }
        for _ in 0..count {
            let word = *self.rng.pick(&words);
            content.push_str(word);
        }
        if level >= 1 && self.rng.chance(30) {
            content.push_str("]]");
        }
        if level >= 2 && self.rng.chance(20) {
            content.push_str("]=]");
        }
        format!("{open}{content}{close}")
    }

    fn type_text(&mut self) -> String {
        self.rng.pick(TYPE_TEXTS).to_string()
    }
}

fn short_string_from_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            7 => out.push_str("\\a"),
            8 => out.push_str("\\b"),
            11 => out.push_str("\\v"),
            12 => out.push_str("\\f"),
            0x20..=0x7e => out.push(byte as char),
            0 => {
                // A following digit would otherwise be swallowed by a
                // decimal escape.
                if bytes.get(index + 1).map_or(false, |next| next.is_ascii_digit()) {
                    out.push_str("\\x00");
                } else {
                    out.push_str("\\0");
                }
            }
            _ => {
                if index % 2 == 0 {
                    out.push_str(&format!("\\x{byte:02X}"));
                } else {
                    out.push_str(&format!("\\{byte:03}"));
                }
            }
        }
    }
    out.push('"');
    out
}
