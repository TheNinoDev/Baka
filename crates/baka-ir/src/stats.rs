use crate::mir::*;

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IrStats {
    pub functions: usize,
    pub blocks: usize,
    pub statements: usize,
    pub expressions: usize,
    pub variables: usize,
    pub globals: usize,
    pub calls: usize,
    pub closures: usize,
    pub loops: usize,
    pub branches: usize,
    pub tables: usize,
    pub max_depth: usize,
}

pub fn ir_stats(module: &Module) -> IrStats {
    let mut s = IrStats {
        functions: module.functions.len(),
        variables: module.vars.len(),
        globals: module.globals.len(),
        ..Default::default()
    };
    for f in &module.functions {
        walk_block(&f.body, 0, &mut s);
    }
    s
}

fn walk_block(b: &Block, depth: usize, s: &mut IrStats) {
    s.blocks += 1;
    s.max_depth = s.max_depth.max(depth);
    for st in &b.stmts {
        s.statements += 1;
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    walk_expr(e, depth + 1, s);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        walk_expr(obj, depth + 1, s);
                        walk_expr(key, depth + 1, s);
                        s.expressions += 2;
                    }
                }
                for e in values {
                    walk_expr(e, depth + 1, s);
                }
            }
            StmtKind::Expr(e) => walk_expr(e, depth + 1, s),
            StmtKind::Do(b) => walk_block(b, depth + 1, s),
            StmtKind::If { branches, else_block } => {
                s.branches += 1;
                for (c, b) in branches {
                    walk_expr(c, depth + 1, s);
                    walk_block(b, depth + 1, s);
                }
                if let Some(b) = else_block {
                    walk_block(b, depth + 1, s);
                }
            }
            StmtKind::While { cond, body } => {
                s.loops += 1;
                walk_expr(cond, depth + 1, s);
                walk_block(body, depth + 1, s);
            }
            StmtKind::Repeat { body, cond } => {
                s.loops += 1;
                walk_block(body, depth + 1, s);
                walk_expr(cond, depth + 1, s);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                s.loops += 1;
                walk_expr(start, depth + 1, s);
                walk_expr(limit, depth + 1, s);
                if let Some(st) = step {
                    walk_expr(st, depth + 1, s);
                }
                walk_block(body, depth + 1, s);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                s.loops += 1;
                for e in exprs {
                    walk_expr(e, depth + 1, s);
                }
                walk_block(body, depth + 1, s);
            }
            StmtKind::Return { values } => {
                for e in values {
                    walk_expr(e, depth + 1, s);
                }
            }
            _ => {}
        }
    }
}

fn walk_expr(e: &Expr, depth: usize, s: &mut IrStats) {
    s.expressions += 1;
    s.max_depth = s.max_depth.max(depth);
    match e {
        Expr::Call { func, args } => {
            s.calls += 1;
            walk_expr(func, depth + 1, s);
            for a in args {
                walk_expr(a, depth + 1, s);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            s.calls += 1;
            walk_expr(obj, depth + 1, s);
            for a in args {
                walk_expr(a, depth + 1, s);
            }
        }
        Expr::Index(obj, key) => {
            walk_expr(obj, depth + 1, s);
            walk_expr(key, depth + 1, s);
        }
        Expr::Closure(f) => {
            s.closures += 1;
            let _ = f;
        }
        Expr::Table(entries) => {
            s.tables += 1;
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => walk_expr(v, depth + 1, s),
                    TableEntry::Named { value, .. } => walk_expr(value, depth + 1, s),
                    TableEntry::Indexed { key, value } => {
                        walk_expr(key, depth + 1, s);
                        walk_expr(value, depth + 1, s);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, depth + 1, s);
            walk_expr(rhs, depth + 1, s);
        }
        Expr::Unary { operand, .. } => walk_expr(operand, depth + 1, s),
        Expr::Truncate(inner) => walk_expr(inner, depth + 1, s),
        Expr::IfExpr { cond, then_body, else_body } => {
            walk_expr(cond, depth + 1, s);
            walk_expr(then_body, depth + 1, s);
            walk_expr(else_body, depth + 1, s);
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPartIr::Expr(e) = p {
                    walk_expr(e, depth + 1, s);
                }
            }
        }
        Expr::TypeAssert(inner, _) => walk_expr(inner, depth + 1, s),
        _ => {}
    }
}
