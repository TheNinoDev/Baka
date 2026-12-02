//! Read-only and in-place traversal utilities for the BAKA MIR.
//!
//! Every analysis and transform in the workspace uses these helpers so that a
//! new expression variant only has to be taught to one walker. Closures are
//! intentionally not entered: their bodies are separate functions in
//! `Module::functions` and are analyzed on their own.

use baka_ir::*;

pub fn each_expr<'a, F: FnMut(&'a Expr)>(e: &'a Expr, f: &mut F) {
    f(e);
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Index(obj, key) => {
            each_expr(obj, f);
            each_expr(key, f);
        }
        Expr::Call { func, args } => {
            each_expr(func, f);
            for a in args {
                each_expr(a, f);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            each_expr(obj, f);
            for a in args {
                each_expr(a, f);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => each_expr(v, f),
                    TableEntry::Named { value, .. } => each_expr(value, f),
                    TableEntry::Indexed { key, value } => {
                        each_expr(key, f);
                        each_expr(value, f);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            each_expr(lhs, f);
            each_expr(rhs, f);
        }
        Expr::FastPow { base, .. } => each_expr(base, f),
        Expr::Unary { operand, .. } => each_expr(operand, f),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => each_expr(inner, f),
        Expr::IfExpr { cond, then_body, else_body } => {
            each_expr(cond, f);
            each_expr(then_body, f);
            each_expr(else_body, f);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    each_expr(x, f);
                }
            }
        }
    }
}

pub fn each_expr_mut<F: FnMut(&mut Expr)>(e: &mut Expr, f: &mut F) {
    f(e);
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Index(obj, key) => {
            each_expr_mut(obj, f);
            each_expr_mut(key, f);
        }
        Expr::Call { func, args } => {
            each_expr_mut(func, f);
            for a in args {
                each_expr_mut(a, f);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            each_expr_mut(obj, f);
            for a in args {
                each_expr_mut(a, f);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => each_expr_mut(v, f),
                    TableEntry::Named { value, .. } => each_expr_mut(value, f),
                    TableEntry::Indexed { key, value } => {
                        each_expr_mut(key, f);
                        each_expr_mut(value, f);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            each_expr_mut(lhs, f);
            each_expr_mut(rhs, f);
        }
        Expr::FastPow { base, .. } => each_expr_mut(base, f),
        Expr::Unary { operand, .. } => each_expr_mut(operand, f),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => each_expr_mut(inner, f),
        Expr::IfExpr { cond, then_body, else_body } => {
            each_expr_mut(cond, f);
            each_expr_mut(then_body, f);
            each_expr_mut(else_body, f);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    each_expr_mut(x, f);
                }
            }
        }
    }
}

/// Visit every block in a function body, outermost first.
pub fn each_block<'a, F: FnMut(&'a Block)>(block: &'a Block, f: &mut F) {
    f(block);
    for st in &block.stmts {
        each_stmt_block(st, f);
    }
}

fn each_stmt_block<'a, F: FnMut(&'a Block)>(st: &'a Statement, f: &mut F) {
    match &st.kind {
        StmtKind::Do(b) => each_block(b, f),
        StmtKind::If { branches, else_block } => {
            for (_, b) in branches {
                each_block(b, f);
            }
            if let Some(b) = else_block {
                each_block(b, f);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => each_block(body, f),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => each_block(body, f),
        _ => {}
    }
}

pub fn each_block_mut<F: FnMut(&mut Block)>(block: &mut Block, f: &mut F) {
    f(block);
    for st in &mut block.stmts {
        each_stmt_block_mut(st, f);
    }
}

fn each_stmt_block_mut<F: FnMut(&mut Block)>(st: &mut Statement, f: &mut F) {
    match &mut st.kind {
        StmtKind::Do(b) => each_block_mut(b, f),
        StmtKind::If { branches, else_block } => {
            for (_, b) in branches {
                each_block_mut(b, f);
            }
            if let Some(b) = else_block {
                each_block_mut(b, f);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => each_block_mut(body, f),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => each_block_mut(body, f),
        _ => {}
    }
}

/// Visit every expression table in a statement, including nested blocks.
pub fn each_stmt_expr_mut<F: FnMut(&mut Expr)>(st: &mut Statement, f: &mut F) {
    match &mut st.kind {
        StmtKind::Local { values, .. } => {
            for e in values {
                each_expr_mut(e, f);
            }
        }
        StmtKind::Assign { targets, values } => {
            for t in targets {
                if let Place::Index { obj, key } = t {
                    each_expr_mut(obj, f);
                    each_expr_mut(key, f);
                }
            }
            for e in values {
                each_expr_mut(e, f);
            }
        }
        StmtKind::Expr(e) => each_expr_mut(e, f),
        StmtKind::Do(b) => each_block_expr_mut(b, f),
        StmtKind::If { branches, else_block } => {
            for (cond, b) in branches {
                each_expr_mut(cond, f);
                each_block_expr_mut(b, f);
            }
            if let Some(b) = else_block {
                each_block_expr_mut(b, f);
            }
        }
        StmtKind::While { cond, body } => {
            each_expr_mut(cond, f);
            each_block_expr_mut(body, f);
        }
        StmtKind::Repeat { body, cond } => {
            each_block_expr_mut(body, f);
            each_expr_mut(cond, f);
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            each_expr_mut(start, f);
            each_expr_mut(limit, f);
            if let Some(s) = step {
                each_expr_mut(s, f);
            }
            each_block_expr_mut(body, f);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                each_expr_mut(e, f);
            }
            each_block_expr_mut(body, f);
        }
        StmtKind::Return { values } => {
            for e in values {
                each_expr_mut(e, f);
            }
        }
        StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn each_block_expr_mut<F: FnMut(&mut Expr)>(b: &mut Block, f: &mut F) {
    for st in &mut b.stmts {
        each_stmt_expr_mut(st, f);
    }
}

/// Collect every expression in a block, including nested statements.
pub fn each_block_expr<'a>(block: &'a Block, f: &mut impl FnMut(&'a Expr)) {
    fn stmt<'a>(st: &'a Statement, f: &mut impl FnMut(&'a Expr)) {
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    each_expr(e, f);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        each_expr(obj, f);
                        each_expr(key, f);
                    }
                }
                for e in values {
                    each_expr(e, f);
                }
            }
            StmtKind::Expr(e) => each_expr(e, f),
            StmtKind::Do(b) => visit_block(b, f),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    each_expr(cond, f);
                    visit_block(b, f);
                }
                if let Some(b) = else_block {
                    visit_block(b, f);
                }
            }
            StmtKind::While { cond, body } => {
                each_expr(cond, f);
                visit_block(body, f);
            }
            StmtKind::Repeat { body, cond } => {
                visit_block(body, f);
                each_expr(cond, f);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                each_expr(start, f);
                each_expr(limit, f);
                if let Some(s) = step {
                    each_expr(s, f);
                }
                visit_block(body, f);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    each_expr(e, f);
                }
                visit_block(body, f);
            }
            StmtKind::Return { values } => {
                for e in values {
                    each_expr(e, f);
                }
            }
            _ => {}
        }
    }
    fn visit_block<'a>(b: &'a Block, f: &mut impl FnMut(&'a Expr)) {
        for st in &b.stmts {
            stmt(st, f);
        }
    }
    visit_block(block, f);
}
