//! Inlining of pure helper functions.
//!
//! A closure is inlined when it
//!   * captures nothing,
//!   * is never used as a value (every read is a direct call),
//!   * has no nested closure,
//!   * uses each parameter at most once across the returned expressions it may
//!     substitute, and its body is a single `return`.
//!
//! A helper that returns one expression is inlined in any position that accepts
//! a call. A helper that returns several expressions is inlined in two ways: at
//! a place where Lua adjusts the call to one value (a single assignment target,
//! an operand, a parenthesised call) only the first value is substituted, and
//! only when every dropped return expression is a pure read that cannot raise;
//! at the last position of an expanding list (a trailing assignment list, a
//! return list, a call's final argument, a trailing table list field or a
//! generic-for expression list) the whole return list is spliced, so every
//! value is preserved. Splitting requires each parameter to occur at most once
//! across the returned list, because the argument expression would otherwise be
//! duplicated.
//!
//! Call arguments must be non-throwing values whose evaluation can move from
//! the argument list to the substituted expression: literals, closures, tables
//! of those, unary operators over those, or a local that no closure writes. A
//! local read is not movable when a closure writes it, because an expression in
//! the helper body could reassign it before the substituted read. These rules
//! are stricter than typical compiler inlining on purpose: the goal is readable
//! output with provably identical behaviour, not maximum reduction.
//!
//! Substitution removes the parameter names a runtime error can report
//! (`attempt to index a nil value (local 'p')`). When a returned expression
//! performs an operation that names an operand, the site is inlined only if the
//! substituted expression folds to a constant, which proves the operation can
//! no longer fail; otherwise the call is kept and the message stays identical.

use baka_analysis::collect;
use baka_ir::*;
use baka_parser::{BinOp, UnOp};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct InlineStats {
    pub sites: u64,
    pub functions: u64,
}

struct Candidate {
    /// Return expressions in source order. A truncating site receives only the
    /// first; an expanding tail receives every expression.
    values: Vec<Expr>,
    params: Vec<VarId>,
    /// A truncating site may keep only the first value: every other returned
    /// expression must be a pure read that cannot raise, and the first value
    /// must not repeat a parameter (which would duplicate its argument).
    single_safe: bool,
    /// Every parameter occurs at most once across all returned expressions, so
    /// splicing the whole list never duplicates an argument expression.
    expandable: bool,
    /// The returned expressions perform an operation that can name a parameter
    /// in a runtime error (an index, call, arithmetic, length or concatenation
    /// that fails). Substituting an argument whose value fails that operation
    /// would lose the name, so such a site is inlined only when the substituted
    /// return expression folds to a constant and can no longer raise.
    origin_sensitive: bool,
}

impl Candidate {
    /// The expression that replaces a call in a context with this arity.
    fn value(&self, single: bool) -> Option<&Expr> {
        if single {
            if !self.single_safe {
                return None;
            }
            self.values.first()
        } else if self.values.len() == 1 {
            self.values.first()
        } else {
            None
        }
    }
}

/// Candidates plus the variables whose reads may move into a helper body.
/// A local that no closure writes cannot be reassigned by an expression in that
/// body, so reading it at the substitution point yields the same value.
struct Candidates {
    by_var: BTreeMap<VarId, Candidate>,
    stable_vars: BTreeSet<VarId>,
}

impl Candidates {
    fn get(&self, v: &VarId) -> Option<&Candidate> {
        self.by_var.get(v)
    }

    fn insert(&mut self, v: VarId, candidate: Candidate) {
        self.by_var.insert(v, candidate);
    }

    fn is_empty(&self) -> bool {
        self.by_var.is_empty()
    }

    fn len(&self) -> usize {
        self.by_var.len()
    }
}

pub fn run(module: &mut Module) -> InlineStats {
    let facts = collect(module);
    // Direct-call use counts per candidate variable.
    let mut direct: BTreeMap<VarId, u32> = BTreeMap::new();
    for f in &module.functions {
        count_direct_calls(&f.body, &mut direct);
    }
    // A read of a local that a closure writes can observe that write after it
    // moves into the helper body, so only locals no closure writes are stable.
    let stable_vars: BTreeSet<VarId> = facts
        .vars
        .iter()
        .enumerate()
        .filter(|(_, vf)| !vf.captured_write)
        .map(|(id, _)| id as VarId)
        .collect();
    let mut candidates = Candidates {
        by_var: BTreeMap::new(),
        stable_vars,
    };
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
            StmtKind::Return { values } if !values.is_empty() => values.clone(),
            _ => continue,
        };
        // A truncating site keeps only the first value. The original helper
        // still evaluates the remaining return expressions before the caller
        // discards them, so they must be pure reads that cannot raise before
        // they can be dropped. An expanding site preserves every expression and
        // only needs each parameter to occur once across the whole list.
        let origin_sensitive =
            body.iter().any(|value| names_param_in_error(value, &g.params, false));
        let single_safe =
            body[1..].iter().all(droppable) && params_used_at_most_once(&body[0], &g.params);
        let expandable = params_used_at_most_once_across(&body, &g.params);
        if !single_safe && !expandable {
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
            Candidate {
                values: body,
                params: g.params.clone(),
                single_safe,
                expandable,
                origin_sensitive,
            },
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
    for _ in 0..candidates.len() {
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

fn inline_block(b: &mut Block, cands: &Candidates, stats: &mut InlineStats) {
    for st in &mut b.stmts {
        inline_stmt(st, cands, stats);
    }
}

/// Every parameter occurs at most once across all returned expressions, so
/// splicing the whole return list never duplicates an argument expression.
fn params_used_at_most_once_across(values: &[Expr], params: &[VarId]) -> bool {
    let mut counts: BTreeMap<VarId, u32> = BTreeMap::new();
    let mut ok = true;
    for value in values {
        baka_analysis::walk::each_expr(value, &mut |x| {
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
    }
    ok
}

fn inline_stmt(st: &mut Statement, cands: &Candidates, stats: &mut InlineStats) {
    match &mut st.kind {
        StmtKind::Local { vars, values } => {
            let targets = vars.len();
            inline_value_list(values, targets, cands, stats);
        }
        StmtKind::Assign { targets, values } => {
            // Target prefixes are evaluated before the values.
            for t in targets.iter_mut() {
                if let Place::Index { obj, key } = t {
                    inline_expr(obj, cands, stats, true);
                    inline_expr(key, cands, stats, true);
                }
            }
            let slots = targets.len();
            inline_value_list(values, slots, cands, stats);
        }
        StmtKind::Expr(e) => inline_statement(e, cands, stats),
        StmtKind::Do(b) => inline_block(b, cands, stats),
        StmtKind::If { branches, else_block } => {
            for (c, b) in branches.iter_mut() {
                inline_expr(c, cands, stats, true);
                inline_block(b, cands, stats);
            }
            if let Some(b) = else_block {
                inline_block(b, cands, stats);
            }
        }
        StmtKind::While { cond, body } => {
            inline_expr(cond, cands, stats, true);
            inline_block(body, cands, stats);
        }
        StmtKind::Repeat { body, cond } => {
            inline_block(body, cands, stats);
            inline_expr(cond, cands, stats, true);
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            inline_expr(start, cands, stats, true);
            inline_expr(limit, cands, stats, true);
            if let Some(s) = step {
                inline_expr(s, cands, stats, true);
            }
            inline_block(body, cands, stats);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            // The last expression expands into the iterator triple.
            inline_expanding_list(exprs, cands, stats);
            inline_block(body, cands, stats);
        }
        StmtKind::Return { values } => inline_expanding_list(values, cands, stats),
        _ => {}
    }
}

/// Inline a value list whose last expression is adjusted to at most one value
/// per remaining target (`local ... =` and assignment value lists).
fn inline_value_list(
    values: &mut Vec<Expr>,
    targets: usize,
    cands: &Candidates,
    stats: &mut InlineStats,
) {
    let count = values.len();
    let Some((tail, head)) = values.split_last_mut() else {
        return;
    };
    for e in head {
        inline_expr(e, cands, stats, true);
    }
    // Only a last expression with more than one target slot left may expand.
    let single = targets <= count;
    if let Some(replacement) = inline_tail(tail, cands, stats, single) {
        values.pop();
        values.extend(replacement);
    }
}

/// Inline a list whose last expression expands into several values (a return
/// list, a generic-for expression list, a call argument list or a table field).
fn inline_expanding_list(
    values: &mut Vec<Expr>,
    cands: &Candidates,
    stats: &mut InlineStats,
) {
    let Some((tail, head)) = values.split_last_mut() else {
        return;
    };
    for e in head {
        inline_expr(e, cands, stats, true);
    }
    if let Some(replacement) = inline_tail(tail, cands, stats, false) {
        values.pop();
        values.extend(replacement);
    }
}

/// Inline an expanding list tail. A multi-return helper is spliced into the list
/// so every returned value is preserved; otherwise the tail is inlined in place
/// with the adjustment implied by `single`.
fn inline_tail(
    e: &mut Expr,
    cands: &Candidates,
    stats: &mut InlineStats,
    single: bool,
) -> Option<Vec<Expr>> {
    if let Expr::Call { args, .. } = e {
        inline_args(args, cands, stats);
    }
    if !single {
        if let Some(mut replacement) = expanded_call(e, cands) {
            // Only the last spliced expression keeps the expanding adjustment;
            // every earlier one is truncated to a single value.
            let last = replacement.len().saturating_sub(1);
            for (index, value) in replacement.iter_mut().enumerate() {
                inline_expr(value, cands, stats, index < last);
            }
            stats.sites += 1;
            return Some(replacement);
        }
    }
    inline_expr(e, cands, stats, single);
    None
}

/// Inline a call argument list. The last argument expands into all of a call's
/// returns, so a multi-return helper is spliced there too.
fn inline_args(args: &mut Vec<Expr>, cands: &Candidates, stats: &mut InlineStats) {
    let Some((tail, head)) = args.split_last_mut() else {
        return;
    };
    for a in head {
        inline_expr(a, cands, stats, true);
    }
    if let Some(replacement) = inline_tail(tail, cands, stats, false) {
        args.pop();
        args.extend(replacement);
    }
}

/// Inline inside a call statement without replacing the call itself by a bare
/// value, which is not a valid Lua statement. A statement discards every
/// result, so only the first returned value would be evaluated.
fn inline_statement(e: &mut Expr, cands: &Candidates, stats: &mut InlineStats) {
    match e {
        Expr::Call { func, args } => {
            inline_args(args, cands, stats);
            inline_expr(func, cands, stats, true);
            let Some(mut replaced) = candidate_call(func, args, cands, true) else {
                return;
            };
            // The substitution may itself contain calls. Rewriting it can turn
            // it into a bare value, so trial changes are committed only when
            // the result still parses as a statement.
            let mut trial = InlineStats::default();
            inline_expr(&mut replaced, cands, &mut trial, true);
            if matches!(replaced, Expr::Call { .. } | Expr::MethodCall { .. }) {
                *e = replaced;
                stats.sites += 1 + trial.sites;
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            inline_expr(obj, cands, stats, true);
            inline_args(args, cands, stats);
        }
        _ => inline_expr(e, cands, stats, true),
    }
}

fn inline_expr(
    e: &mut Expr,
    cands: &Candidates,
    stats: &mut InlineStats,
    single: bool,
) {
    match e {
        Expr::Call { func, args } => {
            inline_args(args, cands, stats);
            if let Some(replacement) = candidate_call(func, args, cands, single) {
                *e = replacement;
                stats.sites += 1;
                // The substituted expression may itself contain calls.
                inline_expr(e, cands, stats, single);
                return;
            }
            inline_expr(func, cands, stats, true);
        }
        Expr::MethodCall { obj, args, .. } => {
            inline_expr(obj, cands, stats, true);
            inline_args(args, cands, stats);
        }
        Expr::Index(a, b) => {
            inline_expr(a, cands, stats, true);
            inline_expr(b, cands, stats, true);
        }
        Expr::Binary { lhs, rhs, .. } => {
            inline_expr(lhs, cands, stats, true);
            inline_expr(rhs, cands, stats, true);
        }
        Expr::Unary { operand, .. } => inline_expr(operand, cands, stats, true),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            inline_expr(inner, cands, stats, true);
        }
        Expr::Table(entries) => {
            let Some((tail, head)) = entries.split_last_mut() else {
                return;
            };
            for entry in head {
                match entry {
                    TableEntry::Value(v) => inline_expr(v, cands, stats, true),
                    TableEntry::Named { value, .. } => inline_expr(value, cands, stats, true),
                    TableEntry::Indexed { key, value } => {
                        inline_expr(key, cands, stats, true);
                        inline_expr(value, cands, stats, true);
                    }
                }
            }
            match tail {
                // Only a trailing list field expands to all values.
                TableEntry::Value(v) => {
                    if let Some(replacement) = inline_tail(v, cands, stats, false) {
                        entries.pop();
                        entries.extend(replacement.into_iter().map(TableEntry::Value));
                    }
                }
                TableEntry::Named { value, .. } => inline_expr(value, cands, stats, true),
                TableEntry::Indexed { key, value } => {
                    inline_expr(key, cands, stats, true);
                    inline_expr(value, cands, stats, true);
                }
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            inline_expr(cond, cands, stats, true);
            inline_expr(then_body, cands, stats, true);
            inline_expr(else_body, cands, stats, true);
        }
        Expr::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPartIr::Expr(x) = p {
                    inline_expr(x, cands, stats, true);
                }
            }
        }
        _ => {}
    }
}

/// The substituted return list for a multi-return helper whose call is the
/// final expression of an expanding list. Splicing preserves every returned
/// value and every return expression's evaluation.
fn expanded_call(e: &Expr, cands: &Candidates) -> Option<Vec<Expr>> {
    let Expr::Call { func, args } = e else {
        return None;
    };
    let Expr::Var(v) = func.as_ref() else {
        return None;
    };
    let candidate = cands.get(v)?;
    if candidate.values.len() < 2 || !candidate.expandable {
        return None;
    }
    if args.len() > candidate.params.len()
        || !args.iter().all(|arg| is_movable_value(arg, cands))
    {
        return None;
    }
    let mut map: BTreeMap<VarId, Expr> = BTreeMap::new();
    for (index, param) in candidate.params.iter().enumerate() {
        map.insert(*param, args.get(index).cloned().unwrap_or_else(Expr::nil));
    }
    let values: Vec<Expr> = candidate.values.iter().map(|value| substitute(value, &map)).collect();
    // A substituted parameter name is gone from the printed output, so a site
    // whose expression can still raise would report a different error. Only a
    // fully constant result proves the operation cannot raise.
    if candidate.origin_sensitive && values.iter().any(|value| crate::const_eval::eval(value).is_none())
    {
        return None;
    }
    Some(values)
}

/// The substituted body for a direct call to a candidate, when the argument
/// count fits and every argument is a value that cannot raise while evaluated.
fn candidate_call(
    func: &Expr,
    args: &[Expr],
    cands: &Candidates,
    single: bool,
) -> Option<Expr> {
    let Expr::Var(v) = func else {
        return None;
    };
    let candidate = cands.get(v)?;
    let value = candidate.value(single)?;
    if args.len() > candidate.params.len()
        || !args.iter().all(|arg| is_movable_value(arg, cands))
    {
        return None;
    }
    let mut map: BTreeMap<VarId, Expr> = BTreeMap::new();
    for (index, param) in candidate.params.iter().enumerate() {
        map.insert(*param, args.get(index).cloned().unwrap_or_else(Expr::nil));
    }
    let substituted = substitute(value, &map);
    if candidate.origin_sensitive && crate::const_eval::eval(&substituted).is_none() {
        return None;
    }
    Some(substituted)
}

/// Does evaluating `e` perform an operation that can raise an error naming one
/// of `params`? `origin` marks a position the reference error message reports
/// by name (`attempt to index a nil value (local 'p')`): an index receiver, a
/// call target, an arithmetic, concatenation or length operand and the receiver
/// of a method call. A comparison raises a value-type message with no origin,
/// and the boolean operators only select an operand, so neither names one.
fn names_param_in_error(e: &Expr, params: &[VarId], origin: bool) -> bool {
    match e {
        Expr::Var(v) => origin && params.contains(v),
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => false,
        Expr::Index(obj, key) => {
            names_param_in_error(obj, params, true) || names_param_in_error(key, params, false)
        }
        Expr::Call { func, args } => {
            names_param_in_error(func, params, true)
                || args.iter().any(|arg| names_param_in_error(arg, params, false))
        }
        Expr::MethodCall { obj, args, .. } => {
            names_param_in_error(obj, params, true)
                || args.iter().any(|arg| names_param_in_error(arg, params, false))
        }
        Expr::FastPow { base, .. } => names_param_in_error(base, params, true),
        Expr::Binary { op, lhs, rhs } => {
            let names = !matches!(
                op,
                BinOp::Eq
                    | BinOp::Ne
                    | BinOp::Lt
                    | BinOp::Le
                    | BinOp::Gt
                    | BinOp::Ge
                    | BinOp::And
                    | BinOp::Or
            );
            names_param_in_error(lhs, params, names) || names_param_in_error(rhs, params, names)
        }
        Expr::Unary { op, operand } => {
            names_param_in_error(operand, params, !matches!(op, UnOp::Not))
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            names_param_in_error(inner, params, origin)
        }
        Expr::Table(entries) => entries.iter().any(|entry| match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                names_param_in_error(value, params, false)
            }
            TableEntry::Indexed { key, value } => {
                names_param_in_error(key, params, false)
                    || names_param_in_error(value, params, false)
            }
        }),
        Expr::IfExpr { cond, then_body, else_body } => {
            names_param_in_error(cond, params, false)
                || names_param_in_error(then_body, params, origin)
                || names_param_in_error(else_body, params, origin)
        }
        Expr::Interp(parts) => parts.iter().any(|part| match part {
            InterpPartIr::Expr(inner) => names_param_in_error(inner, params, false),
            InterpPartIr::Str(_) => false,
        }),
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
        Expr::FastPow { base, kind } => Expr::FastPow {
            base: Box::new(substitute(base, map)),
            kind: *kind,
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

/// A value whose evaluation can move from the call's argument list to the
/// return expression that uses the parameter. It must not raise, and a local
/// read must be stable: a closure inside the helper body can reassign a local
/// it captured, so only locals that no closure writes qualify.
fn is_movable_value(e: &Expr, cands: &Candidates) -> bool {
    match e {
        Expr::Const(_) | Expr::Closure(_) => true,
        Expr::Var(v) => cands.stable_vars.contains(v),
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(v) => is_movable_value(v, cands),
            TableEntry::Named { value, .. } => is_movable_value(value, cands),
            TableEntry::Indexed { key, value } => {
                is_movable_value(key, cands) && is_movable_value(value, cands)
            }
        }),
        Expr::Unary { op: UnOp::Not, operand } => is_movable_value(operand, cands),
        Expr::Unary { op: UnOp::Neg, operand } => matches!(
            operand.as_ref(),
            Expr::Const(Literal::Int(_)) | Expr::Const(Literal::Num(_))
        ),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => is_movable_value(inner, cands),
        _ => false,
    }
}

/// A return expression that may be dropped without changing behaviour: a read
/// of an existing value, a literal, a closure, a table of those, or a unary
/// operator that cannot raise. Calls, indexing, arithmetic and concatenation
/// are not droppable because they can invoke a metamethod or raise.
fn droppable(e: &Expr) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
        Expr::Unary { op: UnOp::Not, operand } => droppable(operand),
        Expr::Unary { op: UnOp::Neg, operand } => matches!(
            operand.as_ref(),
            Expr::Const(Literal::Int(_)) | Expr::Const(Literal::Num(_))
        ),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => droppable(inner),
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(v) => droppable(v),
            TableEntry::Named { value, .. } => droppable(value),
            TableEntry::Indexed { key, value } => droppable(key) && droppable(value),
        }),
        _ => false,
    }
}
