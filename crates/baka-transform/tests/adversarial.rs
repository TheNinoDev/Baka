//! Grammar-directed adversarial differential tests for the transform passes.
//!
//! The obfuscation generators exercise recovery on programs that are simple by
//! construction. This suite instead generates programs whose *observable*
//! behaviour is sensitive to the assumptions a rewrite makes: substitution
//! order, captured writes, short-circuit evaluation, truncation, expansion,
//! dead-binding side effects, aliasing and loop-carried state.
//!
//! Every generated program prints an ordered event log through `note_num` and
//! `note_str`, so a rewrite that reorders or duplicates a call changes the
//! output even when the returned values happen to match. Each case is executed
//! four ways and all four signatures must agree:
//!
//!   1. the original source,
//!   2. the module after the structural passes,
//!   3. the reprint of the structurally transformed module,
//!   4. the reprint of the fully deobfuscated module.
//!
//! `BAKA_ADVERSARIAL_CASES=N` widens the sweep. The committed default keeps CI
//! quick.

use baka_ir::{lower_chunk, Module};
use baka_parser::parse;
use baka_runtime::{execute_module, ExecResult, RuntimeConfig};
use baka_transform::{deobfuscate, transform, TransformConfig, TransformReport};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn lower(src: &str, seed: u64) -> Module {
    let chunk = parse(src)
        .unwrap_or_else(|error| panic!("parse failed (seed {seed:#x}): {error:?}\nsource:\n{src}"));
    lower_chunk(&chunk)
        .unwrap_or_else(|error| panic!("lower failed (seed {seed:#x}): {error:?}\nsource:\n{src}"))
}

fn run(src: &str, seed: u64) -> ExecResult {
    baka_runtime::execute(src, &RuntimeConfig::default())
        .unwrap_or_else(|error| panic!("parse failed (seed {seed:#x}): {error:?}\nsource:\n{src}"))
}

fn run_module(module: &Module, src: &str) -> ExecResult {
    execute_module(module, src, &RuntimeConfig::default())
}

fn value_signature(value: &baka_runtime::Value, seen: &mut Vec<usize>) -> String {
    match value {
        baka_runtime::Value::Table(table) => {
            let pointer = std::rc::Rc::as_ptr(table) as usize;
            if seen.contains(&pointer) {
                return "table<seen>".into();
            }
            seen.push(pointer);
            let table = table.borrow();
            let mut parts = Vec::new();
            for (index, item) in table.array.iter().enumerate() {
                parts.push(format!("{}={}", index + 1, value_signature(item, seen)));
            }
            for (key, item) in &table.hash {
                if item.is_nil() {
                    continue;
                }
                parts.push(format!("{key:?}={}", value_signature(item, seen)));
            }
            seen.pop();
            format!("table{{{}}}", parts.join(","))
        }
        other => format!("{other:?}"),
    }
}

fn signature(result: &ExecResult) -> String {
    let mut seen = Vec::new();
    let returns: Vec<String> = result
        .returns
        .iter()
        .map(|value| value_signature(value, &mut seen))
        .collect();
    // Only the kind and the message are compared. Line numbers and tracebacks
    // follow the rewritten source, so they would differ for a correct rewrite.
    // Which expression raises and what it raises with is observable behaviour.
    let error = result
        .error
        .as_ref()
        .map(|error| format!("{:?}:{}", error.kind, error.message));
    format!(
        "{:?}|[{}]|{:?}|{:?}",
        result.status,
        returns.join(", "),
        result.output,
        error
    )
}

fn cases(default: u64) -> u64 {
    std::env::var("BAKA_ADVERSARIAL_CASES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value > 0)
        .unwrap_or(default)
}

// ---------------------------------------------------------------------------
// Generator
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Num,
    Str,
    Bool,
}

#[derive(Clone)]
struct FnDef {
    name: String,
    params: Vec<Ty>,
    rets: Vec<Ty>,
}

struct Gen {
    rng: Rng,
    out: String,
    vars: Vec<(String, Ty)>,
    fns: Vec<FnDef>,
    fresh: u32,
    /// When set, no expression may read an upvalue or call a function, so the
    /// generated body has no captures and the inliner can accept it.
    pure_mode: bool,
}

impl Gen {
    fn new(seed: u64) -> Self {
        Gen {
            rng: Rng::new(seed),
            out: String::new(),
            vars: Vec::new(),
            fns: Vec::new(),
            fresh: 0,
            pure_mode: false,
        }
    }

    fn name(&mut self, prefix: &str) -> String {
        self.fresh += 1;
        format!("{prefix}{}", self.fresh)
    }

    fn num_lit(&mut self) -> String {
        let value = self.rng.below(40) as i64 - 10;
        format!("{value}")
    }

    fn str_lit(&mut self) -> String {
        const ALPHABET: &[u8] = b"abcxyzQRS0123456789_-";
        let len = 1 + self.rng.below(6) as usize;
        let mut text = String::new();
        for _ in 0..len {
            text.push(ALPHABET[self.rng.below(ALPHABET.len() as u64) as usize] as char);
        }
        format!("\"{text}\"")
    }

    fn bool_lit(&mut self) -> String {
        if self.rng.chance(2) {
            "true".into()
        } else {
            "false".into()
        }
    }

    fn vars_of(&self, ty: Ty) -> Vec<String> {
        self.vars
            .iter()
            .filter(|(_, var_ty)| *var_ty == ty)
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn any_var(&mut self, ty: Ty) -> Option<String> {
        let names = self.vars_of(ty);
        if names.is_empty() {
            None
        } else {
            let index = self.rng.below(names.len() as u64) as usize;
            Some(names[index].clone())
        }
    }

    /// A value that can move into a helper body: a literal or a stable read.
    fn simple_expr(&mut self, ty: Ty) -> String {
        match ty {
            Ty::Num => {
                if self.rng.chance(2) {
                    self.num_lit()
                } else {
                    self.any_var(Ty::Num).unwrap_or_else(|| self.num_lit())
                }
            }
            Ty::Str => {
                if self.rng.chance(2) {
                    self.str_lit()
                } else {
                    self.any_var(Ty::Str).unwrap_or_else(|| self.str_lit())
                }
            }
            Ty::Bool => {
                if self.rng.chance(2) {
                    self.bool_lit()
                } else {
                    self.any_var(Ty::Bool).unwrap_or_else(|| self.bool_lit())
                }
            }
        }
    }

    /// Mostly-movable arguments, with an occasional side-effecting expression
    /// so the refusal path is exercised too.
    fn arg_expr(&mut self, ty: Ty) -> String {
        if self.rng.chance(4) {
            self.expr(ty, 1)
        } else {
            self.simple_expr(ty)
        }
    }

    /// A call to a generated helper whose first result has the wanted type.
    fn call_expr(&mut self, want: Ty, _depth: u32) -> Option<String> {
        if self.pure_mode {
            return None;
        }
        let eligible: Vec<usize> = self
            .fns
            .iter()
            .enumerate()
            .filter(|(_, f)| f.rets.first() == Some(&want))
            .map(|(index, _)| index)
            .collect();
        if eligible.is_empty() {
            return None;
        }
        let index = eligible[self.rng.below(eligible.len() as u64) as usize];
        let params = self.fns[index].params.clone();
        let name = self.fns[index].name.clone();
        let mut args = Vec::new();
        for ty in params {
            args.push(self.arg_expr(ty));
        }
        Some(format!("{name}({})", args.join(", ")))
    }

    fn expr(&mut self, ty: Ty, depth: u32) -> String {
        let leaf = depth == 0;
        match ty {
            Ty::Num => {
                let variants = if leaf { 3 } else { 10 };
                match self.rng.below(variants) {
                    0 => self.num_lit(),
                    1 | 2 => self.any_var(ty).unwrap_or_else(|| self.num_lit()),
                    3 => format!("(-({}))", self.expr(Ty::Num, depth - 1)),
                    4 => format!(
                        "({} + {})",
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    5 => format!(
                        "({} * {})",
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    6 => format!(
                        "({} - {})",
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    7 => format!("({} % 7)", self.expr(Ty::Num, depth - 1)),
                    8 => format!(
                        "({} and {} or {})",
                        self.expr(Ty::Bool, depth - 1),
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    _ => {
                        if self.pure_mode {
                            format!("({} % 7)", self.expr(Ty::Num, depth - 1))
                        } else {
                            match self.call_expr(Ty::Num, depth) {
                                Some(call) => {
                                    format!("note_num(\"n{}\", {call})", self.rng.below(1000))
                                }
                                None => format!(
                                    "note_num(\"n{}\", {})",
                                    self.rng.below(1000),
                                    self.num_lit()
                                ),
                            }
                        }
                    }
                }
            }
            Ty::Str => {
                let variants = if leaf { 3 } else { 7 };
                match self.rng.below(variants) {
                    0 => self.str_lit(),
                    1 | 2 => self.any_var(ty).unwrap_or_else(|| self.str_lit()),
                    3 => format!(
                        "({} .. {})",
                        self.expr(Ty::Str, depth - 1),
                        self.expr(Ty::Str, depth - 1)
                    ),
                    4 => format!(
                        "({} .. tostring({}))",
                        self.expr(Ty::Str, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    5 => format!("string.upper({})", self.expr(Ty::Str, depth - 1)),
                    _ => {
                        if self.pure_mode {
                            format!("string.sub({}, 1, 2)", self.expr(Ty::Str, depth - 1))
                        } else {
                            match self.call_expr(Ty::Str, depth) {
                                Some(call) => {
                                    format!("note_str(\"s{}\", {call})", self.rng.below(1000))
                                }
                                None => format!(
                                    "note_str(\"s{}\", {})",
                                    self.rng.below(1000),
                                    self.str_lit()
                                ),
                            }
                        }
                    }
                }
            }
            Ty::Bool => {
                let variants = if leaf { 3 } else { 7 };
                match self.rng.below(variants) {
                    0 => self.bool_lit(),
                    1 | 2 => self.any_var(ty).unwrap_or_else(|| self.bool_lit()),
                    3 => format!(
                        "({} < {})",
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    4 => format!(
                        "({} == {})",
                        self.expr(Ty::Num, depth - 1),
                        self.expr(Ty::Num, depth - 1)
                    ),
                    5 => format!("not ({})", self.expr(Ty::Bool, depth - 1)),
                    _ => format!(
                        "({} and {})",
                        self.expr(Ty::Bool, depth - 1),
                        self.expr(Ty::Bool, depth - 1)
                    ),
                }
            }
        }
    }

    fn declare(&mut self, ty: Ty) {
        let name = self.name("v");
        let value = self.expr(ty, 2);
        self.out.push_str(&format!("local {name} = {value}\n"));
        self.vars.push((name, ty));
    }

    /// A helper with a single `return`. About half of them capture nothing, so
    /// the inliner can accept them; the rest read or write an outer local, which
    /// exercises the escape and captured-write refusals.
    fn declare_helper(&mut self) {
        let arity = self.rng.below(3) as usize;
        let param_ty = [Ty::Num, Ty::Str, Ty::Bool][self.rng.below(3) as usize];
        let params: Vec<Ty> = (0..arity).map(|_| param_ty).collect();
        let returns_two = self.rng.chance(3);
        let rets: Vec<Ty> = if returns_two {
            vec![param_ty, Ty::Num]
        } else {
            vec![param_ty]
        };
        let pure = self.rng.chance(2);

        let name = self.name("f");
        let param_names: Vec<String> = (0..arity).map(|_| self.name("p")).collect();

        self.out.push_str(&format!("local function {name}("));
        self.out.push_str(&param_names.join(", "));
        self.out.push_str(")\n");

        // A captured write is only observable when this helper runs before a
        // later read of the same outer local; the event log records the order.
        if !pure && self.rng.chance(2) {
            let capturable: Vec<String> = self
                .vars
                .iter()
                .filter(|(_, ty)| *ty == Ty::Num)
                .map(|(name, _)| name.clone())
                .collect();
            if !capturable.is_empty() {
                let target = capturable[self.rng.below(capturable.len() as u64) as usize].clone();
                let delta = self.num_lit();
                self.out
                    .push_str(&format!("  {target} = {target} + ({delta})\n"));
            }
        }

        let outer = std::mem::take(&mut self.vars);
        self.vars = param_names
            .iter()
            .cloned()
            .zip(params.iter().copied())
            .collect();
        // A call to another helper is an upvalue read too, so a pure body sees
        // no previously declared helper either.
        let outer_fns = if pure {
            Some(std::mem::take(&mut self.fns))
        } else {
            None
        };
        let saved_mode = self.pure_mode;
        self.pure_mode = pure;

        let mut values = Vec::new();
        for ty in &rets {
            let mut value = self.expr(*ty, 1);
            if !pure && self.rng.chance(3) {
                value = match ty {
                    Ty::Num => format!("note_num(\"r{}\", {value})", self.rng.below(1000)),
                    Ty::Str => format!("note_str(\"r{}\", {value})", self.rng.below(1000)),
                    Ty::Bool => value,
                };
            }
            values.push(value);
        }

        self.pure_mode = saved_mode;
        self.vars = outer;
        if let Some(fns) = outer_fns {
            self.fns = fns;
        }

        self.out
            .push_str(&format!("  return {}\nend\n", values.join(", ")));
        self.fns.push(FnDef {
            name,
            params,
            rets,
        });
    }

    /// A pure helper that always returns two values, used for expansion.
    fn declare_pair(&mut self) {
        let first = [Ty::Num, Ty::Str][self.rng.below(2) as usize];
        let name = self.name("q");
        let param = self.name("p");
        let param_ty = first;
        let a = match first {
            Ty::Num => format!("({param} + 1)"),
            Ty::Str => param.clone(),
            Ty::Bool => unreachable!(),
        };
        let b = self.num_lit();
        self.out.push_str(&format!(
            "local function {name}({param})\n  return {a}, {b}\nend\n"
        ));
        self.fns.push(FnDef {
            name,
            params: vec![param_ty],
            rets: vec![first, Ty::Num],
        });
    }

    fn statement(&mut self, depth: u32, top: bool) {
        let variant = self.rng.below(10);
        match variant {
            0 => {
                // Plain output.
                let count = 1 + self.rng.below(2);
                let mut values = Vec::new();
                for i in 0..count {
                    let ty = [Ty::Num, Ty::Str, Ty::Bool][self.rng.below(3) as usize];
                    let mut value = self.expr(ty, 2);
                    if i + 1 == count && self.rng.chance(2) {
                        if let Some((name, params)) = self.two_return_call(ty) {
                            let args = params
                                .iter()
                                .map(|ty| self.arg_expr(*ty))
                                .collect::<Vec<_>>()
                                .join(", ");
                            value = format!("{name}({args})");
                        }
                    }
                    values.push(value);
                }
                self.out.push_str(&format!("print({})\n", values.join(", ")));
            }
            1 => {
                // A declaration inside a block would leave scope at `end`, so
                // only top-level declarations join the flat variable pool.
                if top {
                    let ty = [Ty::Num, Ty::Str, Ty::Bool][self.rng.below(3) as usize];
                    self.declare(ty);
                } else {
                    let value = self.expr(Ty::Num, 1);
                    self.out
                        .push_str(&format!("print(\"block\", {value})\n"));
                }
            }
            2 => {
                // Reassign, preferring a captured local so a later helper call
                // observes the new value.
                if !self.vars.is_empty() {
                    let index = self.rng.below(self.vars.len() as u64) as usize;
                    let (name, ty) = self.vars[index].clone();
                    let value = self.expr(ty, 2);
                    self.out.push_str(&format!("{name} = {value}\n"));
                }
            }
            3 if depth > 0 => {
                let condition = self.expr(Ty::Bool, 1);
                self.out.push_str(&format!("if {condition} then\n"));
                for _ in 0..1 + self.rng.below(2) {
                    self.statement(depth - 1, false);
                }
                if self.rng.chance(2) {
                    self.out.push_str("else\n");
                    for _ in 0..1 + self.rng.below(2) {
                        self.statement(depth - 1, false);
                    }
                }
                self.out.push_str("end\n");
            }
            4 if depth > 0 => {
                let counter = self.name("w");
                let limit = 1 + self.rng.below(3);
                self.out.push_str(&format!("local {counter} = 0\n"));
                self.out
                    .push_str(&format!("while {counter} < {limit} do\n"));
                self.out
                    .push_str(&format!("  {counter} = {counter} + 1\n"));
                for _ in 0..1 + self.rng.below(2) {
                    self.statement(depth - 1, false);
                }
                self.out.push_str("end\n");
            }
            5 if depth > 0 => {
                let index = self.name("i");
                let limit = 1 + self.rng.below(3);
                self.out.push_str(&format!("for {index} = 1, {limit} do\n"));
                for _ in 0..1 + self.rng.below(2) {
                    self.statement(depth - 1, false);
                }
                self.out.push_str("end\n");
            }
            6 => {
                // Swap two locals of the same type.
                let ty = [Ty::Num, Ty::Str, Ty::Bool][self.rng.below(3) as usize];
                let names = self.vars_of(ty);
                if names.len() >= 2 {
                    let a = names[self.rng.below(names.len() as u64) as usize].clone();
                    let mut b = names[self.rng.below(names.len() as u64) as usize].clone();
                    // Avoid the no-op swap; it is harmless but weak.
                    if a == b {
                        b = names[(names.len() - 1).min(0)].clone();
                    }
                    if a != b {
                        self.out
                            .push_str(&format!("{a}, {b} = {b}, {a}\n"));
                    }
                }
            }
            7 => {
                // A call statement whose value is discarded.
                if let Some((name, params)) = self.any_call() {
                    let args = params
                        .iter()
                        .map(|ty| self.arg_expr(*ty))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.out.push_str(&format!("{name}({args})\n"));
                }
            }
            8 => {
                // A dead local whose initialiser prints: the call must survive.
                if top {
                    let name = self.name("d");
                    let value =
                        format!("note_num(\"d{}\", {})", self.rng.below(1000), self.num_lit());
                    self.out.push_str(&format!("local {name} = {value}\n"));
                } else {
                    let value = self.expr(Ty::Num, 1);
                    self.out
                        .push_str(&format!("print(\"block\", {value})\n"));
                }
            }
            _ => {
                // Multi-assignment from a two-value helper.
                if top && self.rng.chance(2) {
                    if let Some((name, params, rets)) = self.any_two_return() {
                        let args = params
                            .iter()
                            .map(|ty| self.arg_expr(*ty))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let a = self.name("v");
                        let b = self.name("v");
                        self.out
                            .push_str(&format!("local {a}, {b} = {name}({args})\n"));
                        self.vars.push((a, rets[0]));
                        self.vars.push((b, rets[1]));
                    }
                } else if top {
                    self.declare(Ty::Num);
                } else {
                    let value = self.expr(Ty::Num, 1);
                    self.out
                        .push_str(&format!("print(\"block\", {value})\n"));
                }
            }
        }
    }

    fn two_return_call(&self, first: Ty) -> Option<(String, Vec<Ty>)> {
        self.fns
            .iter()
            .filter(|f| f.rets.len() == 2 && f.rets[0] == first)
            .map(|f| (f.name.clone(), f.params.clone()))
            .next()
    }

    fn any_two_return(&self) -> Option<(String, Vec<Ty>, Vec<Ty>)> {
        if self.fns.is_empty() {
            return None;
        }
        let eligible: Vec<&FnDef> = self.fns.iter().filter(|f| f.rets.len() == 2).collect();
        if eligible.is_empty() {
            return None;
        }
        let f = eligible[0];
        Some((f.name.clone(), f.params.clone(), f.rets.clone()))
    }

    fn any_call(&self) -> Option<(String, Vec<Ty>)> {
        if self.fns.is_empty() {
            return None;
        }
        let f = &self.fns[0];
        Some((f.name.clone(), f.params.clone()))
    }
}

// ---------------------------------------------------------------------------
// Hazard templates
// ---------------------------------------------------------------------------

/// Each template targets one rewrite assumption. They are emitted before the
/// random statements so a regression names the shape directly in the source.
fn hazards(gen: &mut Gen) {
    // 1. A parameter read moved past a write performed by a call in the body.
    {
        let x = gen.name("hx");
        let bump = gen.name("hb");
        let late = gen.name("hl");
        let base = gen.num_lit();
        gen.out.push_str(&format!("local {x} = {base}\n"));
        gen.out.push_str(&format!(
            "local function {bump}()\n  {x} = {x} + 1\n  return note_num(\"haz-bump\", {x})\nend\n"
        ));
        gen.out.push_str(&format!(
            "local function {late}(p)\n  return {bump}() + p\nend\n"
        ));
        gen.out
            .push_str(&format!("print(\"haz-late\", {late}({x}))\n"));
        gen.vars.push((x, Ty::Num));
    }

    // 2. A dropped return expression prints: truncation must keep the helper.
    {
        let h = gen.name("hd");
        gen.out.push_str(&format!(
            "local function {h}(p)\n  return p + 1, note_num(\"haz-drop\", p)\nend\n"
        ));
        let target = gen.name("vd");
        gen.out
            .push_str(&format!("local {target} = {h}(5)\n"));
        gen.out
            .push_str(&format!("print(\"haz-dropped\", {target})\n"));
        gen.vars.push((target, Ty::Num));
    }

    // 3. A dead binding whose initialiser prints: the call must survive.
    {
        let dead = gen.name("hdead");
        gen.out.push_str(&format!(
            "local {dead} = note_num(\"haz-dead\", 4)\n"
        ));
    }

    // 4. A table written through an alias must not be folded by the alias read.
    {
        let table = gen.name("ht");
        let alias = gen.name("ha");
        gen.out.push_str(&format!("local {table} = {{a = 1}}\n"));
        gen.out.push_str(&format!("local {alias} = {table}\n"));
        gen.out.push_str(&format!("{table}.a = 2\n"));
        gen.out
            .push_str(&format!("print(\"haz-alias\", {alias}.a)\n"));
    }

    // 5. Short-circuit evaluation with printing operands.
    {
        let cond = gen.expr(Ty::Bool, 1);
        let value = gen.name("hs");
        gen.out.push_str(&format!(
            "local {value} = {cond} and note_num(\"haz-and\", 1) or note_num(\"haz-or\", 2)\n"
        ));
        gen.out
            .push_str(&format!("print(\"haz-short\", {value})\n"));
        gen.vars.push((value, Ty::Num));
    }

    // 6. A two-value helper whose returned expressions print in order.
    {
        let h = gen.name("he");
        gen.out.push_str(&format!(
            "local function {h}(p)\n  return note_num(\"haz-first\", p), note_num(\"haz-second\", p + 1)\nend\n"
        ));
        let a = gen.name("ve");
        let b = gen.name("ve");
        gen.out
            .push_str(&format!("local {a}, {b} = {h}(3)\n"));
        gen.out
            .push_str(&format!("print(\"haz-expand\", {a}, {b})\n"));
        gen.vars.push((a, Ty::Num));
        gen.vars.push((b, Ty::Num));
    }

    // 7. More arguments than parameters: the extra argument still evaluates.
    {
        let h = gen.name("hx2");
        gen.out.push_str(&format!(
            "local function {h}(p)\n  return p + 1\nend\n"
        ));
        gen.out.push_str(&format!(
            "print(\"haz-extra\", {h}(1, note_num(\"haz-extra-arg\", 9)))\n"
        ));
    }

    // 8. A repeated parameter at an expanding site must not duplicate the call.
    {
        let h = gen.name("hr");
        gen.out.push_str(&format!(
            "local function {h}(p)\n  return p, p + 1\nend\n"
        ));
        let a = gen.name("vr");
        let b = gen.name("vr");
        gen.out.push_str(&format!(
            "local {a}, {b} = {h}(note_num(\"haz-repeat\", 2))\n"
        ));
        gen.out
            .push_str(&format!("print(\"haz-repeated\", {a}, {b})\n"));
        gen.vars.push((a, Ty::Num));
        gen.vars.push((b, Ty::Num));
    }

    // 9. A conditional write, then a read: propagation must not cross it.
    {
        let cond = gen.bool_lit();
        let value = gen.name("hc");
        gen.out.push_str(&format!("local {value} = 1\n"));
        gen.out.push_str(&format!("if {cond} then {value} = 2 end\n"));
        gen.out
            .push_str(&format!("print(\"haz-cond\", {value})\n"));
        gen.vars.push((value, Ty::Num));
    }

    // 10. A loop-carried captured counter.
    {
        let state = gen.name("hloop");
        let step = gen.name("hstep");
        let index = gen.name("wi");
        gen.out.push_str(&format!("local {state} = 0\n"));
        gen.out.push_str(&format!(
            "local function {step}()\n  {state} = {state} + 1\n  return {state}\nend\n"
        ));
        gen.out.push_str(&format!("local {index} = 0\n"));
        gen.out.push_str(&format!("while {index} < 3 do\n"));
        gen.out.push_str(&format!("  {index} = {index} + 1\n"));
        gen.out.push_str(&format!("  print(\"haz-step\", {step}())\n"));
        gen.out.push_str("end\n");
    }

    // 11. A backward goto must pin the label and the code after it.
    {
        let index = gen.name("hg");
        gen.out.push_str(&format!("local {index} = 0\n"));
        gen.out.push_str("::haz_top::\n");
        gen.out.push_str(&format!("{index} = {index} + 1\n"));
        gen.out
            .push_str(&format!("if {index} < 3 then goto haz_top end\n"));
        gen.out
            .push_str(&format!("print(\"haz-goto\", {index})\n"));
    }
}

fn program(seed: u64) -> String {
    let mut gen = Gen::new(seed);
    gen.out.push_str(
        "local tick = 0\n\
         local function note_num(tag, value)\n\
         \x20 tick = tick + 1\n\
         \x20 print(tag, tick, tostring(value))\n\
         \x20 return value\n\
         end\n\
         local function note_str(tag, value)\n\
         \x20 tick = tick + 1\n\
         \x20 print(tag, tick, value)\n\
         \x20 return value\n\
         end\n",
    );
    hazards(&mut gen);

    let helpers = 1 + gen.rng.below(2);
    for _ in 0..helpers {
        gen.declare_helper();
    }
    gen.declare_pair();

    let local_count = 2 + gen.rng.below(3);
    for _ in 0..local_count {
        let ty = [Ty::Num, Ty::Str, Ty::Bool][gen.rng.below(3) as usize];
        gen.declare(ty);
    }

    let statements = 3 + gen.rng.below(4);
    for _ in 0..statements {
        gen.statement(2, true);
    }

    // Return a tuple; the tail may expand a two-value helper.
    let mut values = vec![gen.expr(Ty::Num, 2), gen.expr(Ty::Str, 2)];
    if gen.rng.chance(2) {
        if let Some((name, params)) = gen.two_return_call(Ty::Num) {
            let args = params
                .iter()
                .map(|ty| gen.arg_expr(*ty))
                .collect::<Vec<_>>()
                .join(", ");
            values.push(format!("{name}({args})"));
        } else {
            values.push(gen.expr(Ty::Bool, 2));
        }
    }
    gen.out.push_str(&format!("return {}\n", values.join(", ")));
    gen.out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn structural_config() -> TransformConfig {
    TransformConfig {
        whole_program: false,
        closed_prefix: false,
        ..TransformConfig::default()
    }
}

/// Aggregate pass coverage over one sweep.
///
/// A differential test that never rewrites anything proves nothing, so the
/// suite asserts that the generator actually triggers the structural passes.
#[derive(Default, Debug)]
struct Coverage {
    cases: u64,
    changed: u64,
    inlined: u64,
    substituted: u64,
    removed: u64,
    folded_branches: u64,
    unfolded_loops: u64,
}

impl Coverage {
    fn add(&mut self, report: &TransformReport) {
        self.cases += 1;
        if report.total_changes > 0 {
            self.changed += 1;
        }
        self.inlined += report.inlined_sites;
        self.substituted += report.substituted_values;
        self.removed += report.removed_statements;
        self.folded_branches += report.folded_branches;
        self.unfolded_loops += report.unrolled_loops;
    }
}

fn check_case(case: u64) -> TransformReport {
    let seed = 0x51E3_9F1B_74C2_8AD1u64
        .wrapping_mul(case + 1)
        .rotate_left(19)
        ^ 0x0AD7_E5A1;
    let source = program(seed);
    let original = run(&source, seed);
    assert_eq!(
        format!("{:?}", original.status),
        "Completed",
        "the generator produced a program that does not complete: {:?}\nsource:\n{source}",
        original.error
    );
    check_source(&source, seed)
}

/// Run the four-way comparison for one source. The caller is responsible for
/// deciding whether the source is expected to complete.
fn check_source(source: &str, seed: u64) -> TransformReport {
    let original = run(source, seed);
    let expected = signature(&original);

    let mut module = lower(source, seed);
    let report = transform(&mut module, &structural_config());
    let transformed = run_module(&module, source);
    assert_eq!(
        expected,
        signature(&transformed),
        "semantic mismatch after structural passes {report:?}\nseed: {seed:#x}\nsource:\n{source}"
    );

    let printed = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    let reprinted = run(&printed, seed);
    assert_eq!(
        expected,
        signature(&reprinted),
        "semantic mismatch after reprinting the structural output\nseed: {seed:#x}\nsource:\n{source}\noutput:\n{printed}"
    );

    let mut full = lower(source, seed);
    deobfuscate(&mut full);
    let full_code = baka_codegen::generate(&full, &baka_codegen::CodegenConfig::default()).code;
    let full_run = run(&full_code, seed);
    assert_eq!(
        expected,
        signature(&full_run),
        "semantic mismatch after full deobfuscation\nseed: {seed:#x}\nsource:\n{source}\noutput:\n{full_code}"
    );
    report
}

/// Programs that must raise the same error after every rewrite.
///
/// Each shape makes the *order* of evaluation observable: either the first
/// expression that raises changes, or a rewrite removes the raise entirely.
fn raising_program(index: u64) -> &'static str {
    match index {
        0 => "local function boom() error(\"boom\") end\n\
              local function late(p) return p + boom() end\n\
              print(late(1))",
        1 => "print(\"before\", (nil) + 1)",
        2 => "local t = {}\nprint(t.missing.deeper)",
        3 => "local x = \"text\" + 1\nprint(x)",
        4 => "local function field(p) return p.value end\nprint(field(nil))",
        5 => "local a, b = 1, error(\"second\")\nprint(a, b)",
        6 => "local table_value = {}\nprint(table_value[2].name)",
        7 => "local function pair(p) return p, error(\"dropped\") end\n\
              local first = pair(1)\nprint(first)",
        8 => "local function f(p) return p + 1 end\nprint(f(nil))",
        9 => "print({ error(\"first\"), error(\"second\") })",
        10 => "local function f(p, q) return p + q end\n\
               local n = nil\nprint(f(1, n))",
        11 => "local x = 1\n\
               if x == 1 then\n\
               \x20 error(\"taken\")\n\
               else\n\
               \x20 print(\"other\")\n\
               end",
        _ => unreachable!("no raising program {index}"),
    }
}

#[test]
fn generated_programs_preserve_observable_behaviour() {
    let mut coverage = Coverage::default();
    for case in 0..cases(120) {
        coverage.add(&check_case(case));
    }
    eprintln!("adversarial coverage: {coverage:?}");
    assert!(
        coverage.changed * 2 >= coverage.cases,
        "the sweep barely rewrote anything: {coverage:?}"
    );
    assert!(
        coverage.inlined > 0
            && coverage.substituted > 0
            && coverage.removed > 0
            && coverage.unfolded_loops > 0,
        "the sweep did not exercise every structural pass: {coverage:?}"
    );
}

#[test]
fn hazard_templates_are_semantically_stable() {
    // One case per hazard, with a fixed seed so a failure names the shape.
    for case in 0..12 {
        check_case(0x8000 + case);
    }
}

#[test]
fn raising_programs_keep_the_same_error() {
    for index in 0..12u64 {
        let source = raising_program(index);
        let seed = 0xE5A1_0000 + index;
        let original = run(source, seed);
        assert_eq!(
            format!("{:?}", original.status),
            "Error",
            "case {index} should raise: {:?}\nsource:\n{source}",
            original.error
        );
        check_source(source, seed);
    }
}
