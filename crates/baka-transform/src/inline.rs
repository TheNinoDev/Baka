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
//! A closure invoked in place is inlined even when it captures: a body of
//! exactly one `return` with no parameters and no vararg is the identity at
//! that position, so its expression replaces the call and keeps the same
//! evaluation order, the same visible bindings and the same number of values.
//! This does not execute anything; it only removes the frame.
//!
//! A wrapper that forwards its parameters to a captured function —
//! `function(a, b) return f(a, b) end` — becomes that inner call at a site
//! where the callee is in scope and the site passes no argument the wrapper
//! would drop. The arguments keep their order and positions; the only read the
//! rewrite moves is the callee, which has one definition and no captured write.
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
//! reads a field of an operand, the site is inlined only if the substituted
//! expression folds to a constant, which proves the operation can no longer
//! fail; otherwise the call is kept and the message stays identical. A call
//! target is the exception: an argument that is provably a function (a closure
//! literal or a local only ever assigned one) cannot fail the call, so nested
//! helpers such as `outer(inner)` still inline.

use baka_analysis::collect;
use baka_ir::*;
use baka_parser::UnOp;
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
    /// Where the returned expressions use a parameter in a position whose
    /// reference error message names the expression. Substituting an argument
    /// whose value fails that operation would lose the name, so such a site is
    /// inlined only when the substituted return expression folds to a constant
    /// and can no longer raise, or when every such use is a call target and the
    /// argument is provably a function.
    origins: OriginUse,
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
    /// Locals whose single definition is a closure literal. Such a read always
    /// yields a function, so it is safe at a substituted call target.
    callable_vars: BTreeSet<VarId>,
    /// Bodies of immediately invoked closures that reduce to a single return.
    /// A call whose callee is exactly such a closure is the expression the
    /// body returns: the closure value is pure, nothing runs before the body,
    /// and the body declares no local, so moving the return expression to the
    /// call site keeps evaluation order and the number of values.
    iife: BTreeMap<FuncId, Expr>,
    /// Wrappers that forward their parameters to a captured callee.
    forward: BTreeMap<VarId, Forward>,
}

impl Candidates {
    fn get(&self, v: &VarId) -> Option<&Candidate> {
        self.by_var.get(v)
    }

    fn insert(&mut self, v: VarId, candidate: Candidate) {
        self.by_var.insert(v, candidate);
    }

    fn is_empty(&self) -> bool {
        self.by_var.is_empty() && self.iife.is_empty() && self.forward.is_empty()
    }

    fn forward(&self, v: &VarId) -> Option<&Forward> {
        self.forward.get(v)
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
    let callable_vars: BTreeSet<VarId> = facts.closure_of_var.keys().copied().collect();
    // A forwarding wrapper is rewritten only where its callee resolves, and a
    // variable assigned more than once may name a different function at a site.
    let mut forward: BTreeMap<VarId, Forward> = BTreeMap::new();
    for (v, gid) in &facts.closure_of_var {
        let vf = &facts.vars[*v as usize];
        if vf.defs != 1 || vf.captured_write {
            continue;
        }
        if let Some(fw) = forwarding_body(&facts, &module.functions[*gid as usize], *v) {
            forward.insert(*v, fw);
        }
    }
    let mut candidates = Candidates {
        by_var: BTreeMap::new(),
        stable_vars,
        callable_vars,
        iife: immediately_invoked_bodies(module),
        forward,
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
        let mut origins = OriginUse::default();
        for value in &body {
            scan_origin_uses(value, &g.params, Origin::Value, &mut origins);
        }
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
                origins,
            },
        );
    }
    if candidates.is_empty() {
        return InlineStats::default();
    }
    let mut stats = InlineStats::default();
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        // A body resolves its parameters, its upvalues and the locals declared
        // in the blocks the walk has entered; nothing else is in scope.
        let mut scope: BTreeSet<VarId> = module.functions[f].params.iter().copied().collect();
        scope.extend(module.functions[f].upvalues.iter().copied());
        inline_block(&mut body, &candidates, &mut stats, &scope);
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

/// Every closure whose body is exactly one `return` of one expression, with
/// no parameters and no vararg, keyed by its id.
///
/// Such a closure is the identity when invoked in place:
/// `(function() return e end)()` evaluates `e` at the same point with the same
/// visible bindings. The body declares nothing, so the expression can move to
/// the call site; a parameter, a vararg or a second statement would each make
/// the move observable or need substitution, so they are refused.
fn immediately_invoked_bodies(module: &Module) -> BTreeMap<FuncId, Expr> {
    let mut bodies = BTreeMap::new();
    for (index, function) in module.functions.iter().enumerate() {
        if function.vararg || !function.params.is_empty() {
            continue;
        }
        let [stmt] = function.body.stmts.as_slice() else {
            continue;
        };
        let StmtKind::Return { values } = &stmt.kind else {
            continue;
        };
        let [value] = values.as_slice() else {
            continue;
        };
        // `...` in the returned expression names a different list at the call
        // site. A nested closure keeps its own varargs, so the scan does not
        // descend into closure bodies.
        if contains_vararg(value) {
            continue;
        }
        bodies.insert(index as FuncId, value.clone());
    }
    bodies
}

fn contains_vararg(e: &Expr) -> bool {
    let mut found = false;
    baka_analysis::walk::each_expr(e, &mut |x| {
        if matches!(x, Expr::Vararg) {
            found = true;
        }
    });
    found
}

/// The replacement for an in-place call of a single-return closure. `origin`
/// marks a position whose failure names the expression: the call carried no
/// origin, so a replacement that did would change the message.
fn iife_body<'a>(
    func: &Expr,
    args: &[Expr],
    cands: &'a Candidates,
    origin: bool,
) -> Option<&'a Expr> {
    if !args.is_empty() {
        return None;
    }
    let Expr::Closure(fid) = func else {
        return None;
    };
    let value = cands.iife.get(fid)?;
    if origin && has_printable_origin(value) {
        return None;
    }
    Some(value)
}

/// A wrapper whose whole body is one call forwarding its parameters, in order,
/// to a captured callee.
struct Forward {
    /// The captured callee; a site may only name it where it is in scope.
    callee: VarId,
    /// How many leading parameters the inner call forwards. A site that passes
    /// more arguments would lose their evaluation, so it is not rewritten.
    forwarded: usize,
    /// The body stores the call in a local and returns it, so the wrapper
    /// yields one value even where the call itself would expand.
    truncates: bool,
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

/// Recognise a wrapper that forwards its parameters to a captured callee.
///
/// One shape qualifies: a body of exactly `return f(a, b, ...)` where the call
/// passes every parameter, in declaration order, to an upvalue. A local that
/// stores the call and returns it is the same wrapper whose result is fixed to
/// one value.
///
/// The callee must have a single definition that no closure writes. Reading it
/// is then inert and yields the same function before and after the arguments
/// are evaluated, so the inner call can replace the wrapper.
fn forwarding_body(
    facts: &baka_analysis::ModuleFacts,
    g: &Function,
    wrapper: VarId,
) -> Option<Forward> {
    if g.vararg || g.params.len() > 8 {
        return None;
    }
    let (call, truncates) = match g.body.stmts.as_slice() {
        [Statement {
            kind: StmtKind::Return { values },
            ..
        }] => {
            let [value] = values.as_slice() else {
                return None;
            };
            (value, false)
        }
        [Statement {
            kind: StmtKind::Local { vars, values },
            ..
        }, Statement {
            kind: StmtKind::Return { values: returned },
            ..
        }] => {
            let [var] = vars.as_slice() else {
                return None;
            };
            let [value] = values.as_slice() else {
                return None;
            };
            let [Expr::Var(read)] = returned.as_slice() else {
                return None;
            };
            if read != var {
                return None;
            }
            // The call result must be observed only by the return: a captured
            // cell could be written after the call, and a second read would be
            // a second observation of the truncated result.
            let vf = &facts.vars[*var as usize];
            if vf.captured || vf.captured_write || vf.defs != 1 || vf.reads != 1 {
                return None;
            }
            (value, true)
        }
        _ => return None,
    };
    // A closure in the body would capture a parameter, so the wrapper is not a
    // plain forward. Only the two accepted shapes are walked here.
    if block_contains_closure(&g.body) {
        return None;
    }
    let Expr::Call { func, args } = call else {
        return None;
    };
    let Expr::Var(callee) = func.as_ref() else {
        return None;
    };
    // A recursive wrapper forwards to itself: replacing its call by the same
    // call would neither remove a frame nor terminate.
    if *callee == wrapper {
        return None;
    }
    // Every parameter is forwarded, in order. A repeated, reordered, computed
    // or literal argument would change what the inner call observes; a
    // parameter the body ignores makes the wrapper a partial application that
    // a site's arguments cannot express.
    if !g.upvalues.contains(callee) || args.len() != g.params.len() {
        return None;
    }
    if !args
        .iter()
        .zip(&g.params)
        .all(|(arg, param)| matches!(arg, Expr::Var(v) if v == param))
    {
        return None;
    }
    let vf = &facts.vars[*callee as usize];
    if vf.defs != 1 || vf.captured_write {
        return None;
    }
    Some(Forward {
        callee: *callee,
        forwarded: args.len(),
        truncates,
    })
}

/// The inner call that replaces a call to a forwarding wrapper.
///
/// The site's arguments keep their order and position, so moving the call to
/// the callee is only the removal of one frame. The callee read happens before
/// the arguments instead of inside the wrapper, which is unobservable for a
/// variable with one definition no closure writes. A site passing more
/// arguments than the wrapper forwards would drop their evaluation and is
/// refused.
fn forwarding_call(
    func: &Expr,
    args: &[Expr],
    cands: &Candidates,
    single: bool,
    scope: &BTreeSet<VarId>,
) -> Option<Expr> {
    let Expr::Var(v) = func else {
        return None;
    };
    let mut forward = cands.forward(v)?;
    // A wrapper may forward to another wrapper. Follow the chain so the rewrite
    // removes every frame in one step and a mutual pair terminates instead of
    // ping-ponging; an argument survives only while every hop forwards it.
    let mut forwarded = forward.forwarded;
    let mut truncates = forward.truncates;
    let mut seen: BTreeSet<VarId> = BTreeSet::new();
    seen.insert(*v);
    while let Some(next) = cands.forward(&forward.callee) {
        if !seen.insert(forward.callee) {
            return None;
        }
        forwarded = forwarded.min(next.forwarded);
        truncates |= next.truncates;
        forward = next;
    }
    if args.len() > forwarded || !scope.contains(&forward.callee) {
        return None;
    }
    let call = Expr::Call {
        func: Box::new(Expr::Var(forward.callee)),
        args: args.to_vec(),
    };
    if truncates && !single {
        Some(Expr::Truncate(Box::new(call)))
    } else {
        Some(call)
    }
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

fn inline_block(
    b: &mut Block,
    cands: &Candidates,
    stats: &mut InlineStats,
    scope: &BTreeSet<VarId>,
) {
    // The scope is read only by the forwarding rewrite. Without a candidate the
    // walk never tracks a local, so the base case costs nothing.
    let mut inner = if cands.forward.is_empty() {
        None
    } else {
        Some(scope.clone())
    };
    for st in &mut b.stmts {
        let visible = match &inner {
            Some(set) => set,
            None => scope,
        };
        inline_stmt(st, cands, stats, visible);
        if let Some(set) = &mut inner {
            if let StmtKind::Local { vars, .. } = &st.kind {
                set.extend(vars.iter().copied());
            }
        }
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

fn inline_stmt(
    st: &mut Statement,
    cands: &Candidates,
    stats: &mut InlineStats,
    scope: &BTreeSet<VarId>,
) {
    match &mut st.kind {
        StmtKind::Local { vars, values } => {
            let targets = vars.len();
            inline_value_list(values, targets, cands, stats, scope);
        }
        StmtKind::Assign { targets, values } => {
            // Target prefixes are evaluated before the values.
            for t in targets.iter_mut() {
                if let Place::Index { obj, key } = t {
                    // A failing store names its receiver.
                    inline_expr_at(obj, cands, stats, true, true, scope);
                    inline_expr(key, cands, stats, true, scope);
                }
            }
            let slots = targets.len();
            inline_value_list(values, slots, cands, stats, scope);
        }
        StmtKind::Expr(e) => inline_statement(e, cands, stats, scope),
        StmtKind::Do(b) => inline_block(b, cands, stats, scope),
        StmtKind::If { branches, else_block } => {
            for (c, b) in branches.iter_mut() {
                inline_expr(c, cands, stats, true, scope);
                inline_block(b, cands, stats, scope);
            }
            if let Some(b) = else_block {
                inline_block(b, cands, stats, scope);
            }
        }
        StmtKind::While { cond, body } => {
            inline_expr(cond, cands, stats, true, scope);
            inline_block(body, cands, stats, scope);
        }
        StmtKind::Repeat { body, cond } => {
            inline_block(body, cands, stats, scope);
            inline_expr(cond, cands, stats, true, scope);
        }
        StmtKind::NumericFor { var, start, limit, step, body } => {
            inline_expr(start, cands, stats, true, scope);
            inline_expr(limit, cands, stats, true, scope);
            if let Some(s) = step {
                inline_expr(s, cands, stats, true, scope);
            }
            if cands.forward.is_empty() {
                inline_block(body, cands, stats, scope);
            } else {
                let mut inner = scope.clone();
                inner.insert(*var);
                inline_block(body, cands, stats, &inner);
            }
        }
        StmtKind::GenericFor { vars, exprs, body } => {
            // The last expression expands into the iterator triple.
            inline_expanding_list(exprs, cands, stats, scope);
            if cands.forward.is_empty() {
                inline_block(body, cands, stats, scope);
            } else {
                let mut inner = scope.clone();
                inner.extend(vars.iter().copied());
                inline_block(body, cands, stats, &inner);
            }
        }
        StmtKind::Return { values } => inline_expanding_list(values, cands, stats, scope),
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
    scope: &BTreeSet<VarId>,
) {
    let count = values.len();
    let Some((tail, head)) = values.split_last_mut() else {
        return;
    };
    for e in head {
        inline_expr(e, cands, stats, true, scope);
    }
    // Only a last expression with more than one target slot left may expand.
    let single = targets <= count;
    if let Some(replacement) = inline_tail(tail, cands, stats, single, scope) {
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
    scope: &BTreeSet<VarId>,
) {
    let Some((tail, head)) = values.split_last_mut() else {
        return;
    };
    for e in head {
        inline_expr(e, cands, stats, true, scope);
    }
    if let Some(replacement) = inline_tail(tail, cands, stats, false, scope) {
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
    scope: &BTreeSet<VarId>,
) -> Option<Vec<Expr>> {
    if let Expr::Call { args, .. } = e {
        inline_args(args, cands, stats, scope);
    }
    if !single {
        if let Some(mut replacement) = expanded_call(e, cands) {
            // Only the last spliced expression keeps the expanding adjustment;
            // every earlier one is truncated to a single value.
            let last = replacement.len().saturating_sub(1);
            for (index, value) in replacement.iter_mut().enumerate() {
                inline_expr(value, cands, stats, index < last, scope);
            }
            stats.sites += 1;
            return Some(replacement);
        }
    }
    inline_expr(e, cands, stats, single, scope);
    None
}

/// Inline a call argument list. The last argument expands into all of a call's
/// returns, so a multi-return helper is spliced there too.
fn inline_args(
    args: &mut Vec<Expr>,
    cands: &Candidates,
    stats: &mut InlineStats,
    scope: &BTreeSet<VarId>,
) {
    let Some((tail, head)) = args.split_last_mut() else {
        return;
    };
    for a in head {
        inline_expr(a, cands, stats, true, scope);
    }
    if let Some(replacement) = inline_tail(tail, cands, stats, false, scope) {
        args.pop();
        args.extend(replacement);
    }
}

/// Inline inside a call statement without replacing the call itself by a bare
/// value, which is not a valid Lua statement. A statement discards every
/// result, so only the first returned value would be evaluated.
fn inline_statement(
    e: &mut Expr,
    cands: &Candidates,
    stats: &mut InlineStats,
    scope: &BTreeSet<VarId>,
) {
    match e {
        Expr::Call { func, args } => {
            inline_args(args, cands, stats, scope);
            inline_expr(func, cands, stats, true, scope);
            let replacement = candidate_call(func, args, cands, true, false)
                .or_else(|| forwarding_call(func, args, cands, true, scope))
                .or_else(|| iife_body(func, args, cands, false).cloned());
            let Some(mut replaced) = replacement else {
                return;
            };
            // The substitution may itself contain calls. Rewriting it can turn
            // it into a bare value, so trial changes are committed only when
            // the result still parses as a statement.
            let mut trial = InlineStats::default();
            inline_expr(&mut replaced, cands, &mut trial, true, scope);
            if matches!(replaced, Expr::Call { .. } | Expr::MethodCall { .. }) {
                *e = replaced;
                stats.sites += 1 + trial.sites;
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            inline_expr_at(obj, cands, stats, true, true, scope);
            inline_args(args, cands, stats, scope);
        }
        _ => inline_expr(e, cands, stats, true, scope),
    }
}

fn inline_expr(
    e: &mut Expr,
    cands: &Candidates,
    stats: &mut InlineStats,
    single: bool,
    scope: &BTreeSet<VarId>,
) {
    inline_expr_at(e, cands, stats, single, false, scope);
}

/// `origin` marks a position whose sandbox failure message names the expression
/// (an index receiver or a method receiver). Inlining a call there must not
/// replace an unnamed call result with a variable or field whose name the next
/// failure would print.
fn inline_expr_at(
    e: &mut Expr,
    cands: &Candidates,
    stats: &mut InlineStats,
    single: bool,
    origin: bool,
    scope: &BTreeSet<VarId>,
) {
    match e {
        Expr::Call { func, args } => {
            inline_args(args, cands, stats, scope);
            if let Some(replacement) = candidate_call(func, args, cands, single, origin) {
                *e = replacement;
                stats.sites += 1;
                // The substituted expression may itself contain calls.
                inline_expr_at(e, cands, stats, single, origin, scope);
                return;
            }
            if let Some(body) = iife_body(func, args, cands, origin) {
                *e = body.clone();
                stats.sites += 1;
                // The moved expression may itself hold an in-place call.
                inline_expr_at(e, cands, stats, single, origin, scope);
                return;
            }
            if let Some(inner) = forwarding_call(func, args, cands, single, scope) {
                *e = inner;
                stats.sites += 1;
                // The inner call may itself be a candidate.
                inline_expr_at(e, cands, stats, single, origin, scope);
                return;
            }
            inline_expr_at(func, cands, stats, true, true, scope);
        }
        Expr::MethodCall { obj, args, .. } => {
            inline_expr_at(obj, cands, stats, true, true, scope);
            inline_args(args, cands, stats, scope);
        }
        Expr::Index(a, b) => {
            inline_expr_at(a, cands, stats, true, true, scope);
            inline_expr_at(b, cands, stats, true, false, scope);
        }
        Expr::Binary { lhs, rhs, .. } => {
            inline_expr_at(lhs, cands, stats, true, false, scope);
            inline_expr_at(rhs, cands, stats, true, false, scope);
        }
        Expr::Unary { operand, .. } => {
            inline_expr_at(operand, cands, stats, true, false, scope);
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            inline_expr_at(inner, cands, stats, true, origin, scope);
        }
        Expr::Table(entries) => {
            let Some((tail, head)) = entries.split_last_mut() else {
                return;
            };
            for entry in head {
                match entry {
                    TableEntry::Value(v) => inline_expr_at(v, cands, stats, true, false, scope),
                    TableEntry::Named { value, .. } => {
                        inline_expr_at(value, cands, stats, true, false, scope)
                    }
                    TableEntry::Indexed { key, value } => {
                        inline_expr_at(key, cands, stats, true, false, scope);
                        inline_expr_at(value, cands, stats, true, false, scope);
                    }
                }
            }
            match tail {
                // Only a trailing list field expands to all values.
                TableEntry::Value(v) => {
                    if let Some(replacement) = inline_tail(v, cands, stats, false, scope) {
                        entries.pop();
                        entries.extend(replacement.into_iter().map(TableEntry::Value));
                    }
                }
                TableEntry::Named { value, .. } => {
                    inline_expr_at(value, cands, stats, true, false, scope)
                }
                TableEntry::Indexed { key, value } => {
                    inline_expr_at(key, cands, stats, true, false, scope);
                    inline_expr_at(value, cands, stats, true, false, scope);
                }
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            inline_expr_at(cond, cands, stats, true, false, scope);
            inline_expr_at(then_body, cands, stats, true, origin, scope);
            inline_expr_at(else_body, cands, stats, true, origin, scope);
        }
        Expr::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPartIr::Expr(x) = p {
                    inline_expr_at(x, cands, stats, true, false, scope);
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
    if !substitution_preserves_error(candidate, args, &values, &cands.callable_vars) {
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
    origin: bool,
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
    if !substitution_preserves_error(
        candidate,
        args,
        std::slice::from_ref(&substituted),
        &cands.callable_vars,
    ) {
        return None;
    }
    // The original operation reported a call result without an origin. A local,
    // global or named field in that position would be named by the next failure.
    if origin && has_printable_origin(&substituted) {
        return None;
    }
    Some(substituted)
}

/// The position of an expression relative to the operation around it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A plain value position: no operation names the expression.
    Value,
    /// The function operand of a call, where a non-function value raises a
    /// message such as `attempt to call a nil value (local 'p')`.
    Call,
    /// An index or method receiver, where the sandbox reports an origin such as
    /// `attempt to index a nil value (local 'p')`.
    Other,
}

#[derive(Clone, Default)]
struct OriginUse {
    /// At least one parameter occurs where an error names it.
    any: bool,
    /// Parameters used as a call target.
    call: BTreeSet<VarId>,
    /// A parameter occurs in an origin that is not a call target.
    non_call: bool,
}

/// Record where `e` uses one of `params` in a position whose sandbox failure
/// message names the expression: an index or method receiver. A call target is
/// tracked separately because an argument that is provably a function cannot
/// fail the call. Every other position is a plain value whose evaluation cannot
/// raise from the parameter itself.
fn scan_origin_uses(e: &Expr, params: &[VarId], origin: Origin, out: &mut OriginUse) {
    match e {
        Expr::Var(v) => {
            if origin == Origin::Value || !params.contains(v) {
                return;
            }
            out.any = true;
            match origin {
                Origin::Call => {
                    out.call.insert(*v);
                }
                Origin::Other => out.non_call = true,
                Origin::Value => {}
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Index(obj, key) => {
            scan_origin_uses(obj, params, Origin::Other, out);
            scan_origin_uses(key, params, Origin::Value, out);
        }
        Expr::Call { func, args } => {
            scan_origin_uses(func, params, Origin::Call, out);
            for arg in args {
                scan_origin_uses(arg, params, Origin::Value, out);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_origin_uses(obj, params, Origin::Other, out);
            for arg in args {
                scan_origin_uses(arg, params, Origin::Value, out);
            }
        }
        // Arithmetic, concatenation, length and exponentiation errors are not
        // modelled with an origin by the sandbox, so substituting an operand
        // there does not change an observable message.
        Expr::FastPow { base, .. } => scan_origin_uses(base, params, Origin::Value, out),
        Expr::Binary { lhs, rhs, .. } => {
            scan_origin_uses(lhs, params, Origin::Value, out);
            scan_origin_uses(rhs, params, Origin::Value, out);
        }
        Expr::Unary { operand, .. } => scan_origin_uses(operand, params, Origin::Value, out),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            scan_origin_uses(inner, params, Origin::Other, out);
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_origin_uses(value, params, Origin::Value, out);
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_origin_uses(key, params, Origin::Value, out);
                        scan_origin_uses(value, params, Origin::Value, out);
                    }
                }
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_origin_uses(cond, params, Origin::Value, out);
            scan_origin_uses(then_body, params, Origin::Other, out);
            scan_origin_uses(else_body, params, Origin::Other, out);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_origin_uses(inner, params, Origin::Value, out);
                }
            }
        }
    }
}

/// A value that is a function whenever it can be read: a closure literal, or a
/// local whose only definition is one (a reassignment would add a second
/// definition and remove the variable from the fact).
fn is_provably_callable(e: &Expr, callable: &BTreeSet<VarId>) -> bool {
    match e {
        Expr::Closure(_) => true,
        Expr::Var(v) => callable.contains(v),
        _ => false,
    }
}

/// An expression whose value, when it is nil or otherwise unusable, is reported
/// with a source origin by the reference interpreters. A call result carries no
/// origin, so substituting one of these into a position the call occupied would
/// add a name to a failure that had none.
fn has_printable_origin(e: &Expr) -> bool {
    match e {
        Expr::Var(_) | Expr::Global(_) => true,
        Expr::Index(_, key) => matches!(key.as_ref(), Expr::Const(Literal::Str(_))),
        _ => false,
    }
}

/// Substituting a parameter removes its name from the printed output, so a
/// substituted expression that can still raise would report a different error.
/// A call target is the one exception with a cheap proof: when the argument is
/// provably a function, the call cannot fail on its target, so every other use
/// of that parameter is a plain value. Every remaining origin requires the
/// substituted expression to fold to a constant, which proves it cannot raise.
fn substitution_preserves_error(
    candidate: &Candidate,
    args: &[Expr],
    values: &[Expr],
    callable: &BTreeSet<VarId>,
) -> bool {
    if !candidate.origins.any {
        return true;
    }
    if !candidate.origins.non_call {
        let every_call_is_function = candidate.origins.call.iter().all(|param| {
            candidate
                .params
                .iter()
                .position(|q| q == param)
                .and_then(|index| args.get(index))
                .is_some_and(|arg| is_provably_callable(arg, callable))
        });
        if every_call_is_function {
            return true;
        }
    }
    values
        .iter()
        .all(|value| crate::const_eval::eval(value).is_some())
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
