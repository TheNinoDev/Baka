//! Structural metrics used by the UI, the API and the suspicious-script
//! scorer. All values are derived from the MIR, never guessed from file names.

use baka_ir::*;
use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize)]
pub struct FuncMetrics {
    pub id: FuncId,
    pub name: Option<String>,
    pub statements: u32,
    pub expressions: u32,
    pub max_depth: u32,
    pub branches: u32,
    pub loops: u32,
    pub returns: u32,
    pub calls: u32,
    pub string_literals: u32,
    pub literal_bytes: u64,
    pub cyclomatic: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ProgramMetrics {
    pub functions: Vec<FuncMetrics>,
    pub lines: u64,
    pub bytes: u64,
    pub statements: u64,
    pub expressions: u64,
    pub loops: u64,
    pub branches: u64,
    pub calls: u64,
    pub string_literals: u64,
    pub literal_bytes: u64,
    pub max_depth: u32,
    pub cyclomatic: u32,
    pub obfuscation_score: u8,
}

pub fn measure(module: &Module, source: &str) -> ProgramMetrics {
    let mut out = ProgramMetrics {
        lines: source.lines().count() as u64,
        bytes: source.len() as u64,
        ..Default::default()
    };
    for f in &module.functions {
        let mut m = FuncMetrics { id: f.id, name: f.name.clone(), ..Default::default() };
        if f.vararg {
            m.expressions += 0;
        }
        measure_block(&f.body, 0, &mut m);
        m.cyclomatic = 1 + m.branches + m.loops;
        out.statements += m.statements as u64;
        out.expressions += m.expressions as u64;
        out.loops += m.loops as u64;
        out.branches += m.branches as u64;
        out.calls += m.calls as u64;
        out.string_literals += m.string_literals as u64;
        out.literal_bytes += m.literal_bytes;
        out.max_depth = out.max_depth.max(m.max_depth);
        out.cyclomatic += m.cyclomatic;
        out.functions.push(m);
    }
    out.obfuscation_score = score(module, &out);
    out
}

fn measure_block(b: &Block, depth: u32, m: &mut FuncMetrics) {
    m.max_depth = m.max_depth.max(depth);
    for st in &b.stmts {
        m.statements += 1;
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    measure_expr(e, m);
                }
            }
            StmtKind::Assign { targets, values } => {
                for e in values {
                    measure_expr(e, m);
                }
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        measure_expr(obj, m);
                        measure_expr(key, m);
                    }
                }
            }
            StmtKind::Expr(e) => measure_expr(e, m),
            StmtKind::Do(inner) => measure_block(inner, depth + 1, m),
            StmtKind::If { branches, else_block } => {
                m.branches += (branches.len().max(1) - 1) as u32;
                for (cond, inner) in branches {
                    measure_expr(cond, m);
                    measure_block(inner, depth + 1, m);
                }
                if let Some(inner) = else_block {
                    measure_block(inner, depth + 1, m);
                }
            }
            StmtKind::While { cond, body } => {
                m.loops += 1;
                measure_expr(cond, m);
                measure_block(body, depth + 1, m);
            }
            StmtKind::Repeat { body, cond } => {
                m.loops += 1;
                measure_block(body, depth + 1, m);
                measure_expr(cond, m);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                m.loops += 1;
                measure_expr(start, m);
                measure_expr(limit, m);
                if let Some(s) = step {
                    measure_expr(s, m);
                }
                measure_block(body, depth + 1, m);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                m.loops += 1;
                for e in exprs {
                    measure_expr(e, m);
                }
                measure_block(body, depth + 1, m);
            }
            StmtKind::Return { values } => {
                m.returns += 1;
                for e in values {
                    measure_expr(e, m);
                }
            }
            _ => {}
        }
    }
}

fn measure_expr(e: &Expr, m: &mut FuncMetrics) {
    m.expressions += 1;
    match e {
        Expr::Const(Literal::Str(s)) => {
            m.string_literals += 1;
            m.literal_bytes += s.len() as u64;
        }
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Index(a, b) => {
            measure_expr(a, m);
            measure_expr(b, m);
        }
        Expr::Call { func, args } => {
            m.calls += 1;
            measure_expr(func, m);
            for a in args {
                measure_expr(a, m);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            m.calls += 1;
            measure_expr(obj, m);
            for a in args {
                measure_expr(a, m);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => measure_expr(v, m),
                    TableEntry::Named { value, .. } => measure_expr(value, m),
                    TableEntry::Indexed { key, value } => {
                        measure_expr(key, m);
                        measure_expr(value, m);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            measure_expr(lhs, m);
            measure_expr(rhs, m);
        }
        Expr::FastPow { base, .. } => measure_expr(base, m),
        Expr::Unary { operand, .. } => measure_expr(operand, m),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => measure_expr(inner, m),
        Expr::IfExpr { cond, then_body, else_body } => {
            measure_expr(cond, m);
            measure_expr(then_body, m);
            measure_expr(else_body, m);
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPartIr::Expr(x) = p {
                    measure_expr(x, m);
                }
            }
        }
    }
}

fn score(module: &Module, m: &ProgramMetrics) -> u8 {
    let mut score = 0i32;
    let var_count = module.vars.len().max(1);
    let short = module
        .vars
        .iter()
        .filter(|v| !v.is_param && v.name.len() <= 2 && !v.name.is_empty())
        .count();
    if short * 10 > var_count * 7 && var_count > 20 {
        score += 18;
    }
    let line_density = if m.lines == 0 { 0.0 } else { m.statements as f64 / m.lines as f64 };
    if line_density > 3.5 {
        score += 12;
    }
    if m.literal_bytes > 4096 {
        score += 12;
    }
    if m.max_depth >= 6 {
        score += 8;
    }
    if m.loops > 10 {
        score += 6;
    }
    if m.functions.len() > 40 {
        score += 6;
    }
    if m.bytes > 200_000 {
        score += 6;
    }
    if module.warnings.iter().any(|w| w.kind == WarningKind::Semantics) {
        score += 4;
    }
    score.clamp(0, 100) as u8
}
