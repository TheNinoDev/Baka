//! Evidence about what a local holds, expressed as Luau source.
//!
//! The renamer never looks at the original spelling of a name to decide what
//! it means. For every local it collects the expressions that give the local
//! its value and the expressions that read it, prints them back to source with
//! the regular printer, and hands the result to a namer. Locals without
//! evidence (synthetic temporaries, unread or never-written locals) keep the
//! deterministic name.

use std::collections::BTreeMap;

use baka_codegen::{generate_expression, CodegenConfig, Dialect, OutputMode};
use baka_ir::{Block, Expr, FuncId, Module, Place, StmtKind, VarId};

/// Maximum number of evidence lines offered for one local.
pub const MAX_EVIDENCE: usize = 8;
/// Longest printed evidence line before it is cut.
const MAX_LINE: usize = 160;

/// What a local is used for, in source form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    /// `local x = <init>` initialisers, in order.
    pub initialised_from: Vec<String>,
    /// Values assigned later (`x = <value>`).
    pub assigned_from: Vec<String>,
    /// Function bound to this local (`local x = function` / `local function x`).
    pub function: Option<FuncId>,
    /// Calls made through this local (`x(...)`).
    pub calls: Vec<String>,
    /// Calls made on this local (`x:Method(...)`).
    pub method_calls: Vec<String>,
    /// Field reads through this local (`x.Health`).
    pub member_reads: Vec<String>,
    /// Statements that read the local, printed with a placeholder for the local.
    pub read_sites: Vec<String>,
    pub is_param: bool,
    pub is_loop_var: bool,
    pub is_closure_capture: bool,
    pub read_count: u32,
}

impl Evidence {
    /// True when a namer has nothing to work with.
    pub fn is_empty(&self) -> bool {
        self.initialised_from.is_empty()
            && self.assigned_from.is_empty()
            && self.function.is_none()
            && self.calls.is_empty()
            && self.method_calls.is_empty()
            && self.member_reads.is_empty()
            && self.read_sites.is_empty()
    }
}

/// Printer used to turn MIR expressions back into source for the evidence.
fn config() -> CodegenConfig {
    CodegenConfig {
        indent: 2,
        mode: OutputMode::Clean,
        dialect: Dialect::Luau,
        emit_types: false,
        blank_lines: false,
    }
}

/// Collect evidence for every local in `module`.
pub fn collect_evidence(module: &Module) -> BTreeMap<VarId, Evidence> {
    let cfg = config();
    let mut out: BTreeMap<VarId, Evidence> = BTreeMap::new();
    for var in &module.vars {
        if var.synthetic || var.name == "_ENV" {
            continue;
        }
        let e = out.entry(var.id).or_default();
        e.is_param = var.is_param;
    }
    let facts = baka_analysis::facts::collect(module);
    for (id, f) in facts.vars.iter().enumerate() {
        if let Some(e) = out.get_mut(&(id as VarId)) {
            e.read_count = f.reads;
            e.is_closure_capture = f.captured;
        }
    }
    for (var, func) in &facts.closure_of_var {
        if let Some(e) = out.get_mut(var) {
            e.function = Some(*func);
        }
    }
    for func in &module.functions {
        walk_block(module, &func.body, &cfg, &mut out);
        collect_uses(module, &func.body, &cfg, &mut out);
        collect_read_sites(module, &func.body, &cfg, &mut out);
    }
    for e in out.values_mut() {
        for v in [
            &mut e.initialised_from,
            &mut e.assigned_from,
            &mut e.calls,
            &mut e.method_calls,
            &mut e.member_reads,
            &mut e.read_sites,
        ] {
            prune(v);
        }
    }
    out.retain(|_, e| !e.is_empty() || e.is_param);
    out
}

fn prune(v: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|s| seen.insert(s.clone()));
    v.truncate(MAX_EVIDENCE);
    for s in v.iter_mut() {
        if s.len() > MAX_LINE {
            let mut cut = MAX_LINE;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            s.truncate(cut);
            s.push_str(" ...");
        }
    }
}

fn print(module: &Module, expr: &Expr, cfg: &CodegenConfig) -> String {
    generate_expression(module, expr, cfg).replace('\n', " ")
}

/// Describe an expression with every occurrence of `local` replaced by `?`.
fn describe(expr: &Expr, module: &Module, local: VarId, cfg: &CodegenConfig) -> Option<String> {
    let mut clone = expr.clone();
    let mut hit = false;
    baka_analysis::walk::each_expr_mut(&mut clone, &mut |e| {
        if let Expr::Var(v) = e {
            if *v == local {
                hit = true;
                *e = Expr::Global("?".to_string());
            }
        }
    });
    hit.then(|| print(module, &clone, cfg))
}

fn walk_block(
    module: &Module,
    block: &Block,
    cfg: &CodegenConfig,
    out: &mut BTreeMap<VarId, Evidence>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                for (i, v) in vars.iter().enumerate() {
                    let Some(e) = out.get_mut(v) else { continue };
                    match values.get(i) {
                        Some(expr) => e.initialised_from.push(print(module, expr, cfg)),
                        None if values.len() == 1 && vars.len() > 1 => {
                            // `local a, b = f()` keeps only a note, the call is in vars[0]
                        }
                        None => {}
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for (i, t) in targets.iter().enumerate() {
                    let Place::Var(v) = t else { continue };
                    let Some(e) = out.get_mut(v) else { continue };
                    match values.get(i) {
                        Some(expr) => e.assigned_from.push(print(module, expr, cfg)),
                        None if values.len() == 1 && targets.len() > 1 => {}
                        None => {}
                    }
                }
            }
            StmtKind::NumericFor { var, body, .. } => {
                if let Some(e) = out.get_mut(var) {
                    e.is_loop_var = true;
                }
                walk_block(module, body, cfg, out);
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                for v in vars {
                    if let Some(e) = out.get_mut(v) {
                        e.is_loop_var = true;
                        for x in exprs {
                            e.initialised_from.push(format!("in {}", print(module, x, cfg)));
                        }
                    }
                }
                walk_block(module, body, cfg, out);
            }
            StmtKind::Do(b) => walk_block(module, b, cfg, out),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    walk_block(module, b, cfg, out);
                }
                if let Some(b) = else_block {
                    walk_block(module, b, cfg, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                walk_block(module, body, cfg, out)
            }
            _ => {}
        }
    }
}

/// Collect calls, method calls and constant member reads for the whole block in
/// one traversal. The previous shape rescanned the block once per statement,
/// which made evidence collection quadratic in the statement count.
fn collect_uses(
    module: &Module,
    block: &Block,
    cfg: &CodegenConfig,
    out: &mut BTreeMap<VarId, Evidence>,
) {
    baka_analysis::walk::each_block_expr(block, &mut |expr: &Expr| match expr {
        Expr::Call { func, args } => {
            if let Expr::Var(v) = func.as_ref() {
                if let Some(e) = out.get_mut(v) {
                    e.calls.push(format!(
                        "({})",
                        args.iter().map(|a| print(module, a, cfg)).collect::<Vec<_>>().join(", ")
                    ));
                }
            }
        }
        Expr::MethodCall { obj, method, .. } => {
            if let Expr::Var(v) = obj.as_ref() {
                if let Some(e) = out.get_mut(v) {
                    e.method_calls.push(format!(":{}", String::from_utf8_lossy(method)));
                }
            }
        }
        Expr::Index(obj, key) => {
            if let (Expr::Var(v), Expr::Const(baka_ir::Literal::Str(key))) = (obj.as_ref(), key.as_ref()) {
                if let Some(e) = out.get_mut(v) {
                    e.member_reads.push(format!(".{}", String::from_utf8_lossy(key)));
                }
            }
        }
        _ => {}
    });
}

/// Collect one read site per root expression that mentions a local, so a chain
/// like `a.b.c.d` does not produce one entry per suffix.
fn collect_read_sites(
    module: &Module,
    block: &Block,
    cfg: &CodegenConfig,
    out: &mut BTreeMap<VarId, Evidence>,
) {
    let mut sites: Vec<(VarId, String)> = Vec::new();
    walk_root_expressions(block, &mut |expr| {
        let mut mentions: Vec<VarId> = Vec::new();
        baka_analysis::walk::each_expr(expr, &mut |e| {
            if let Expr::Var(v) = e {
                mentions.push(*v);
            }
        });
        mentions.sort_unstable();
        mentions.dedup();
        mentions.truncate(MAX_EVIDENCE);
        for v in mentions {
            if out.get(&v).is_some_and(|e| e.function.is_none()) {
                if let Some(d) = describe(expr, module, v, cfg) {
                    sites.push((v, d));
                }
            }
        }
    });
    for (v, d) in sites {
        if let Some(e) = out.get_mut(&v) {
            e.read_sites.push(d);
        }
    }
}

/// Visit the outermost expression of every statement, including nested blocks.
fn walk_root_expressions<'a>(block: &'a Block, f: &mut impl FnMut(&'a Expr)) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { values, .. } | StmtKind::Return { values } => {
                for e in values {
                    f(e);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        f(obj);
                        f(key);
                    }
                }
                for e in values {
                    f(e);
                }
            }
            StmtKind::Expr(e) => f(e),
            StmtKind::Do(b) => walk_root_expressions(b, f),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    f(cond);
                    walk_root_expressions(b, f);
                }
                if let Some(b) = else_block {
                    walk_root_expressions(b, f);
                }
            }
            StmtKind::While { cond, body } => {
                f(cond);
                walk_root_expressions(body, f);
            }
            StmtKind::Repeat { body, cond } => {
                walk_root_expressions(body, f);
                f(cond);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                f(start);
                f(limit);
                if let Some(s) = step {
                    f(s);
                }
                walk_root_expressions(body, f);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    f(e);
                }
                walk_root_expressions(body, f);
            }
            _ => {}
        }
    }
}
