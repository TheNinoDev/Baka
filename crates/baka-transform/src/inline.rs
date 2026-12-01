//! Inlining of single-return helper functions.
//!
//! Only closures that
//!   * capture nothing,
//!   * are never used as a value (every read is a direct call),
//!   * return exactly one expression,
//!   * use each parameter at most once,
//! are inlined. Call arguments must be non-throwing values, so moving the body
//! to the call site cannot change which error is raised first. These rules are
//! stricter than typical compiler inlining on purpose: the goal is readable
//! output with provably identical behaviour, not maximum reduction.

use baka_analysis::collect;
use baka_ir::*;
use baka_parser::UnOp;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct InlineStats {
    pub sites: u64,
    pub functions: u64,
}

struct Candidate {
    body: Expr,
    params: Vec<VarId>,
}

pub fn run(module: &mut Module) -> InlineStats {
    let facts = collect(module);
    // Direct-call use counts per candidate variable.
    let mut direct: BTreeMap<VarId, u32> = BTreeMap::new();
    for f in &module.functions {
        count_direct_calls(&f.body, &mut direct);
    }
    let mut candidates: BTreeMap<VarId, Candidate> = BTreeMap::new();
    for (v, gid) in &facts.closure_of_var {
        let g = &module.functions[*gid as usize];
        if !g.upvalues.is_empty() || g.vararg || g.params.len() > 8 {
            continue;
        }
        if g.body.stmts.len() != 1 {
            continue;
        }
        // A nested function would capture the parameter; substituting the
        // argument into a closure body is not sound.
        if block_contains_closure(&g.body) {
            continue;
        }
        let body = match &g.body.stmts[0].kind {
            StmtKind::Return { values } if values.len() == 1 => values[0].clone(),
            _ => continue,
        };
        if !params_used_at_most_once(&body, &g.params) {
            continue;
        }
        let vf = &facts.vars[*v as usize];
        if vf.captured || vf.captured_write || vf.defs != 1 {
            continue;
        }
        if vf.reads as u32 != direct.get(v).copied().unwrap_or(0) {
            continue;
        }
        candidates.insert(
            *v,
            Candidate { body, params: g.params.clone() },
        );
    }
    if candidates.is_empty() {
        return InlineStats::default();
    }
    let mut stats = InlineStats::default();
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        inline_block(&mut body, &candidates, &mut stats);
        module.functions[f].body = body;
    }
    for _ in &candidates {
        stats.functions += 1;
    }
    stats
}

fn count_direct_calls(b: &Block, out: &mut BTreeMap<VarId, u32>) {
    fn expr(e: &Expr, out: &mut BTreeMap<VarId, u32>) {
        match e {
            Expr::Call { func, args } => {
                if let Expr::Var(v) = func.as_ref() {
                    *out.entry(*v).or_default() += 1;
                }
                expr(func, out);
                for a in args {
                    expr(a, out);
                }
            }
            Expr::MethodCall { obj, args, .. } => {
                expr(obj, out);
                for a in args {
                    expr(a, out);
                }
            }
            Expr::Index(a, b) => {
                expr(a, out);
                expr(b, out);
            }
            Expr::Binary { lhs, rhs, .. } => {
                expr(lhs, out);
                expr(rhs, out);
            }
            Expr::Unary { operand, .. } => expr(operand, out),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr(inner, out),
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) => expr(v, out),
                        TableEntry::Named { value, .. } => expr(value, out),
                        TableEntry::Indexed { key, value } => {
                            expr(key, out);
                            expr(value, out);
                        }
                    }
                }
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                expr(cond, out);
                expr(then_body, out);
                expr(else_body, out);
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPartIr::Expr(x) = p {
                        expr(x, out);
                    }
                }
            }
            _ => {}
        }
    }
    fn stmt(st: &Statement, out: &mut BTreeMap<VarId, u32>) {
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    expr(e, out);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        expr(obj, out);
                        expr(key, out);
                    }
                }
                for e in values {
                    expr(e, out);
                }
            }
            StmtKind::Expr(e) => expr(e, out),
            StmtKind::Do(b) => block(b, out),
            StmtKind::If { branches, else_block } => {
                for (c, b) in branches {
                    expr(c, out);
                    block(b, out);
                }
                if let Some(b) = else_block {
                    block(b, out);
                }
            }
            StmtKind::While { cond, body } => {
                expr(cond, out);
                block(body, out);
            }
            StmtKind::Repeat { body, cond } => {
                block(body, out);
                expr(cond, out);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                expr(start, out);
                expr(limit, out);
                if let Some(s) = step {
                    expr(s, out);
                }
                block(body, out);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    expr(e, out);
                }
                block(body, out);
            }
            StmtKind::Return { values } => {
                for e in values {
                    expr(e, out);
                }
            }
            _ => {}
        }
    }
    fn block(b: &Block, out: &mut BTreeMap<VarId, u32>) {
        for st in &b.stmts {
            stmt(st, out);
        }
    }
    block(b, out);
}

fn block_contains_closure(b: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block_expr(b, &mut |e| {
        if matches!(e, Expr::Closure(_)) {
            found = true;
        }
    });
    found
}

fn params_used_at_most_once(e: &Expr, params: &[VarId]) -> bool {
    let mut counts: BTreeMap<VarId, u32> = BTreeMap::new();
    let mut ok = true;
    baka_analysis::walk::each_expr(e, &mut |x| {
        if let Expr::Var(v) = x {
            if params.contains(v) {
                *counts.entry(*v).or_default() += 1;
                if counts[v] > 1 {
                    ok = false;
                }
            }
        }
        if let Expr::Vararg = x {
            ok = false;
        }
    });
    ok
}

fn inline_block(b: &mut Block, cands: &BTreeMap<VarId, Candidate>, stats: &mut InlineStats) {
    for st in &mut b.stmts {
        inline_stmt(st, cands, stats);
    }
}

fn inline_stmt(st: &mut Statement, cands: &BTreeMap<VarId, Candidate>, stats: &mut InlineStats) {
    match &mut st.kind {
        StmtKind::Local { values, .. } => {
            for e in values.iter_mut() {
                inline_expr(e, cands, stats);
            }
        }
        StmtKind::Assign { targets, values } => {
            for e in values.iter_mut() {
                inline_expr(e, cands, stats);
            }
            for t in targets.iter_mut() {
                if let Place::Index { obj, key } = t {
                    inline_expr(obj, cands, stats);
                    inline_expr(key, cands, stats);
                }
            }
        }
        StmtKind::Expr(e) => inline_expr(e, cands, stats),
        StmtKind::Do(b) => inline_block(b, cands, stats),
        StmtKind::If { branches, else_block } => {
            for (c, b) in branches.iter_mut() {
                inline_expr(c, cands, stats);
                inline_block(b, cands, stats);
            }
            if let Some(b) = else_block {
                inline_block(b, cands, stats);
            }
        }
        StmtKind::While { cond, body } => {
            inline_expr(cond, cands, stats);
            inline_block(body, cands, stats);
        }
        StmtKind::Repeat { body, cond } => {
            inline_block(body, cands, stats);
            inline_expr(cond, cands, stats);
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            inline_expr(start, cands, stats);
            inline_expr(limit, cands, stats);
            if let Some(s) = step {
                inline_expr(s, cands, stats);
            }
            inline_block(body, cands, stats);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs.iter_mut() {
                inline_expr(e, cands, stats);
            }
            inline_block(body, cands, stats);
        }
        StmtKind::Return { values } => {
            for e in values.iter_mut() {
                inline_expr(e, cands, stats);
            }
        }
        _ => {}
    }
}

fn inline_expr(e: &mut Expr, cands: &BTreeMap<VarId, Candidate>, stats: &mut InlineStats) {
    match e {
        Expr::Call { func, args } => {
            for a in args.iter_mut() {
                inline_expr(a, cands, stats);
            }
            if let Expr::Var(v) = func.as_ref() {
                if let Some(c) = cands.get(v) {
                    if args.len() <= c.params.len() && args.iter().all(is_safe_value) {
                        let mut map: BTreeMap<VarId, Expr> = BTreeMap::new();
                        for (i, p) in c.params.iter().enumerate() {
                            map.insert(*p, args.get(i).cloned().unwrap_or_else(Expr::nil));
                        }
                        *e = substitute(&c.body, &map);
                        stats.sites += 1;
                        // The substituted expression may itself contain calls.
                        inline_expr(e, cands, stats);
                        return;
                    }
                }
            }
            inline_expr(func, cands, stats);
        }
        Expr::MethodCall { obj, args, .. } => {
            inline_expr(obj, cands, stats);
            for a in args.iter_mut() {
                inline_expr(a, cands, stats);
            }
        }
        Expr::Index(a, b) => {
            inline_expr(a, cands, stats);
            inline_expr(b, cands, stats);
        }
        Expr::Binary { lhs, rhs, .. } => {
            inline_expr(lhs, cands, stats);
            inline_expr(rhs, cands, stats);
        }
        Expr::Unary { operand, .. } => inline_expr(operand, cands, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => inline_expr(inner, cands, stats),
        Expr::Table(entries) => {
            for entry in entries.iter_mut() {
                match entry {
                    TableEntry::Value(v) => inline_expr(v, cands, stats),
                    TableEntry::Named { value, .. } => inline_expr(value, cands, stats),
                    TableEntry::Indexed { key, value } => {
                        inline_expr(key, cands, stats);
                        inline_expr(value, cands, stats);
                    }
                }
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            inline_expr(cond, cands, stats);
            inline_expr(then_body, cands, stats);
            inline_expr(else_body, cands, stats);
        }
        Expr::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPartIr::Expr(x) = p {
                    inline_expr(x, cands, stats);
                }
            }
        }
        _ => {}
    }
}

fn substitute(e: &Expr, map: &BTreeMap<VarId, Expr>) -> Expr {
    match e {
        Expr::Var(v) => map.get(v).cloned().unwrap_or_else(|| e.clone()),
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => e.clone(),
        Expr::Index(a, b) => Expr::Index(Box::new(substitute(a, map)), Box::new(substitute(b, map))),
        Expr::Call { func, args } => Expr::Call {
            func: Box::new(substitute(func, map)),
            args: args.iter().map(|a| substitute(a, map)).collect(),
        },
        Expr::MethodCall { obj, method, args } => Expr::MethodCall {
            obj: Box::new(substitute(obj, map)),
            method: method.clone(),
            args: args.iter().map(|a| substitute(a, map)).collect(),
        },
        Expr::Table(entries) => Expr::Table(
            entries
                .iter()
                .map(|entry| match entry {
                    TableEntry::Value(v) => TableEntry::Value(substitute(v, map)),
                    TableEntry::Named { name, value } => TableEntry::Named {
                        name: name.clone(),
                        value: substitute(value, map),
                    },
                    TableEntry::Indexed { key, value } => TableEntry::Indexed {
                        key: substitute(key, map),
                        value: substitute(value, map),
                    },
                })
                .collect(),
        ),
        Expr::Binary { op, lhs, rhs } => Expr::Binary {
            op: *op,
            lhs: Box::new(substitute(lhs, map)),
            rhs: Box::new(substitute(rhs, map)),
        },
        Expr::Unary { op, operand } => Expr::Unary {
            op: *op,
            operand: Box::new(substitute(operand, map)),
        },
        Expr::Truncate(inner) => Expr::Truncate(Box::new(substitute(inner, map))),
        Expr::TypeAssert(inner, ty) => Expr::TypeAssert(Box::new(substitute(inner, map)), ty.clone()),
        Expr::IfExpr { cond, then_body, else_body } => Expr::IfExpr {
            cond: Box::new(substitute(cond, map)),
            then_body: Box::new(substitute(then_body, map)),
            else_body: Box::new(substitute(else_body, map)),
        },
        Expr::Interp(parts) => Expr::Interp(
            parts
                .iter()
                .map(|p| match p {
                    InterpPartIr::Str(s) => InterpPartIr::Str(s.clone()),
                    InterpPartIr::Expr(x) => InterpPartIr::Expr(substitute(x, map)),
                })
                .collect(),
        ),
    }
}

fn is_safe_value(e: &Expr) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(v) => is_safe_value(v),
            TableEntry::Named { value, .. } => is_safe_value(value),
            TableEntry::Indexed { key, value } => is_safe_value(key) && is_safe_value(value),
        }),
        Expr::Unary { op: UnOp::Not, operand } => is_safe_value(operand),
        Expr::Unary { op: UnOp::Neg, operand } => matches!(operand.as_ref(), Expr::Const(Literal::Int(_)) | Expr::Const(Literal::Num(_))),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => is_safe_value(inner),
        _ => false,
    }
}
