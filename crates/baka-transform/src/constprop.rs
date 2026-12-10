//! Flow-sensitive constant propagation for structured MIR.
//!
//! Locals that are captured by a closure are never propagated, because any
//! call may mutate them. Everything else follows the standard abstract
//! interpretation rules: branches are joined by keeping only constants that
//! agree on every live path, and loops invalidate every binding assigned in
//! the body.

use crate::const_eval;
use crate::library::LibraryKnowledge;
use baka_ir::*;
use baka_parser::BinOp;
use std::collections::{BTreeMap, BTreeSet};

pub struct Propagator<'a> {
    module: &'a mut Module,
    pinned: Vec<bool>,
    libs: LibraryKnowledge,
    /// No reachable code can obtain the shared string metatable. A string
    /// receiver can then be replaced by its literal, because indexing or
    /// calling a method on a string is the stock builtin lookup. When the
    /// program can reach `getmetatable`, `debug` or `_G`, the metatable may
    /// be replaced and a failure message may also name the receiver local.
    string_metatable_stock: bool,
    pub substitutions: u64,
}

type Env = BTreeMap<VarId, Literal>;

impl<'a> Propagator<'a> {
    pub fn new(module: &'a mut Module) -> Self {
        let mut pinned = vec![false; module.vars.len()];
        // Upvalues are captured. The lowering records them per function, which
        // is cheaper and more reliable than a second lexical scan here.
        //
        // Only functions reachable from the main chunk can run. A dispatcher
        // that has been flattened leaves its handler closures behind as dead
        // module entries; their capture lists must not freeze the locals they
        // used to read, or the linearised copy of their body could never be
        // constant folded.
        let reachable = crate::reachable_functions(module);
        for (index, f) in module.functions.iter().enumerate() {
            if !reachable.get(index).copied().unwrap_or(true) {
                continue;
            }
            for v in &f.upvalues {
                if let Some(p) = pinned.get_mut(*v as usize) {
                    *p = true;
                }
            }
        }
        let libs = LibraryKnowledge::analyze(module);
        let string_metatable_stock = !module.functions.iter().enumerate().any(|(index, f)| {
            if !reachable.get(index).copied().unwrap_or(true) {
                return false;
            }
            let mut reached = false;
            baka_analysis::walk::each_block_expr(&f.body, &mut |e| {
                if let Expr::Global(name) = e {
                    if matches!(name.as_str(), "getmetatable" | "debug" | "_G") {
                        reached = true;
                    }
                }
            });
            reached
        });
        Self { module, pinned, libs, string_metatable_stock, substitutions: 0 }
    }

    pub fn run(&mut self) -> u64 {
        let main = self.module.main;
        self.propagate_function(main);
        for f in 0..self.module.functions.len() as FuncId {
            if f != main {
                self.propagate_function(f);
            }
        }
        self.substitutions
    }

    fn propagate_function(&mut self, fid: FuncId) {
        // The borrow checker cannot see that bodies are disjoint; split the
        // module into a raw pointer for the duration of the walk. The body is
        // never reallocated while a propagator is alive.
        let body = self.module.functions[fid as usize].body.clone();
        let mut body = body;
        let mut env = Env::new();
        self.block(&mut body, &mut env);
        self.module.functions[fid as usize].body = body;
    }

    fn block(&mut self, b: &mut Block, env: &mut Env) {
        for st in &mut b.stmts {
            self.stmt(st, env);
        }
    }

    fn stmt(&mut self, st: &mut Statement, env: &mut Env) {
        match &mut st.kind {
            StmtKind::Local { vars, values } => {
                for v in values.iter_mut() {
                    self.expr(v, env);
                }
                let bind: Vec<Option<Literal>> = (0..vars.len())
                    .map(|i| values.get(i).and_then(|e| e.as_literal()))
                    .collect();
                for (i, var) in vars.iter().enumerate() {
                    env.remove(var);
                    if let Some(lit) = &bind[i] {
                        if !self.pinned.get(*var as usize).copied().unwrap_or(true) {
                            env.insert(*var, lit.clone());
                        }
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for v in values.iter_mut() {
                    self.expr(v, env);
                }
                for t in targets.iter_mut() {
                    if let Place::Index { obj, key } = t {
                        // A failing store names its receiver, e.g.
                        // `attempt to index a nil value (local 't')`.
                        self.expr_at(obj, env, true);
                        self.expr_at(key, env, false);
                    }
                }
                let bind: Vec<Option<Literal>> = (0..targets.len())
                    .map(|i| values.get(i).and_then(|e| e.as_literal()))
                    .collect();
                // A variable written twice in one statement keeps the leftmost
                // value in Lua and the rightmost in Luau, so no single value
                // is safe to propagate. Drop the binding instead of picking
                // one dialect's store order.
                let mut seen: BTreeSet<VarId> = BTreeSet::new();
                let mut repeated: BTreeSet<VarId> = BTreeSet::new();
                for t in targets.iter() {
                    if let Place::Var(v) = t {
                        if !seen.insert(*v) {
                            repeated.insert(*v);
                        }
                    }
                }
                for (i, t) in targets.iter().enumerate() {
                    if let Place::Var(v) = t {
                        env.remove(v);
                        if repeated.contains(v) {
                            continue;
                        }
                        if let Some(lit) = &bind[i] {
                            if !self.pinned.get(*v as usize).copied().unwrap_or(true) {
                                env.insert(*v, lit.clone());
                            }
                        }
                    }
                }
            }
            StmtKind::Expr(e) => self.expr(e, env),
            StmtKind::Do(inner) => self.block(inner, env),
            StmtKind::If { branches, else_block } => {
                self.if_stmt(branches, else_block, env);
            }
            StmtKind::While { cond, body } => {
                // A while condition runs again after every iteration. A
                // binding assigned in the body therefore has no single value
                // at the condition, even though the value before the loop is
                // known. Remove those bindings before touching the condition;
                // otherwise a counter-based loop would be rewritten into an
                // infinite loop over its initial value.
                let assigned = assigned_vars(body);
                let mut inner = env.clone();
                for v in &assigned {
                    inner.remove(v);
                }
                self.expr(cond, &mut inner);
                if let Some(lit) = cond.as_literal() {
                    if !lit.truthy() {
                        // Leave removal to the simplification pass; there is no
                        // state to propagate through a loop that never runs.
                        return;
                    }
                }
                self.block(body, &mut inner);
                for v in assigned {
                    env.remove(&v);
                }
            }
            StmtKind::Repeat { body, cond } => {
                let assigned = assigned_vars(body);
                let mut inner = env.clone();
                for v in &assigned {
                    inner.remove(v);
                }
                self.block(body, &mut inner);
                self.expr(cond, &mut inner);
                for v in assigned {
                    env.remove(&v);
                }
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                self.expr(start, env);
                self.expr(limit, env);
                if let Some(s) = step {
                    self.expr(s, env);
                }
                env.remove(var);
                let assigned = assigned_vars(body);
                let mut inner = env.clone();
                for v in &assigned {
                    inner.remove(v);
                }
                inner.remove(var);
                self.block(body, &mut inner);
                for v in assigned {
                    env.remove(&v);
                }
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                for e in exprs.iter_mut() {
                    self.expr(e, env);
                }
                for v in vars.iter() {
                    env.remove(v);
                }
                let assigned = assigned_vars(body);
                let mut inner = env.clone();
                for v in &assigned {
                    inner.remove(v);
                }
                self.block(body, &mut inner);
                for v in assigned {
                    env.remove(&v);
                }
                for v in vars.iter() {
                    env.remove(v);
                }
            }
            StmtKind::Return { values } => {
                for e in values.iter_mut() {
                    self.expr(e, env);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) => {}
            StmtKind::Label(_) => {
                // Control can arrive from anywhere; no binding is trustworthy.
                env.clear();
            }
            StmtKind::TypeAlias { .. } => {}
        }
    }

    fn if_stmt(
        &mut self,
        branches: &mut Vec<(Expr, Block)>,
        else_block: &mut Option<Block>,
        env: &mut Env,
    ) {
        // Fold conditions and drop provably false branches.
        let mut kept: Vec<(Expr, Block)> = Vec::new();
        let mut taken: Option<Block> = None;
        for (mut cond, block) in branches.drain(..) {
            self.expr(&mut cond, env);
            match cond.as_literal() {
                Some(lit) if !lit.truthy() => continue,
                Some(_) => {
                    taken = Some(block);
                    break;
                }
                None => kept.push((cond, block)),
            }
        }
        if let Some(mut block) = taken {
            *branches = Vec::new();
            *else_block = None;
            self.block(&mut block, env);
            // Replace the whole statement with the taken block.
            // The caller owns the Statement, so record it via a marker: an
            // empty branch list plus else means "execute else".
            *else_block = Some(block);
            return;
        }
        *branches = kept;
        if branches.is_empty() {
            if let Some(mut b) = else_block.take() {
                self.block(&mut b, env);
                *else_block = Some(b);
            }
            return;
        }
        // Analyze each branch with its refinement, then join.
        let mut joined: Option<Env> = None;
        let mut saw_fallthrough = false;
        for (cond, block) in branches.iter_mut() {
            let mut inner = env.clone();
            self.refine(cond, &mut inner);
            self.block(block, &mut inner);
            if terminates(block) {
                continue;
            }
            saw_fallthrough = true;
            joined = Some(match joined {
                None => inner,
                Some(prev) => intersect(prev, inner),
            });
        }
        match else_block {
            Some(b) => {
                let mut inner = env.clone();
                self.block(b, &mut inner);
                if !terminates(b) {
                    saw_fallthrough = true;
                    joined = Some(match joined {
                        None => inner,
                        Some(prev) => intersect(prev, inner),
                    });
                }
            }
            None => {
                saw_fallthrough = true;
                joined = Some(match joined {
                    None => env.clone(),
                    Some(prev) => intersect(prev, env.clone()),
                });
            }
        }
        if saw_fallthrough {
            *env = joined.unwrap_or_default();
        }
    }

    fn expr(&mut self, e: &mut Expr, env: &Env) {
        self.expr_at(e, env, false);
    }

    /// The receiver of a read index or method call. A string literal is the
    /// only value that can be substituted safely: indexing a string and
    /// calling a method on it are the stock string lookup and cannot raise.
    /// A table, number, boolean or nil receiver can raise, and that failure
    /// message may name the local, so those keep the variable.
    fn read_receiver(&mut self, e: &mut Expr, env: &Env) {
        if !self.string_metatable_stock {
            self.expr_at(e, env, true);
            return;
        }
        if let Expr::Var(v) = e {
            if let Some(lit @ Literal::Str(_)) = env.get(v) {
                *e = Expr::Const(lit.clone());
                self.substitutions += 1;
                return;
            }
        }
        self.expr_at(e, env, true);
    }

    /// `origin` marks a position whose sandbox failure message names the
    /// expression: an index receiver, a method receiver or an assignment target
    /// receiver. Replacing a variable there with its literal value would drop
    /// the name from a failure message, so the read is kept; everywhere else the
    /// substitution is observable-free.
    fn expr_at(&mut self, e: &mut Expr, env: &Env, origin: bool) {
        match e {
            Expr::Var(v) => {
                if !origin {
                    if let Some(lit) = env.get(v) {
                        *e = Expr::Const(lit.clone());
                        self.substitutions += 1;
                        return;
                    }
                }
            }
            Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => return,
            Expr::Index(obj, key) => {
                self.read_receiver(obj, env);
                self.expr_at(key, env, false);
            }
            Expr::Call { func, args } => {
                self.expr_at(func, env, true);
                for a in args.iter_mut() {
                    self.expr_at(a, env, false);
                }
            }
            Expr::MethodCall { obj, args, .. } => {
                self.read_receiver(obj, env);
                for a in args.iter_mut() {
                    self.expr_at(a, env, false);
                }
            }
            Expr::Table(entries) => {
                for entry in entries.iter_mut() {
                    match entry {
                        TableEntry::Value(v) => self.expr_at(v, env, false),
                        TableEntry::Named { value, .. } => self.expr_at(value, env, false),
                        TableEntry::Indexed { key, value } => {
                            self.expr_at(key, env, false);
                            self.expr_at(value, env, false);
                        }
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                // Arithmetic and concatenation errors are not modelled with an
                // origin by the sandbox, so an operand substitution cannot
                // change an observable message.
                self.expr_at(lhs, env, false);
                self.expr_at(rhs, env, false);
            }
            Expr::FastPow { base, .. } => self.expr_at(base, env, false),
            Expr::Unary { operand, .. } => self.expr_at(operand, env, false),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
                self.expr_at(inner, env, origin)
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                self.expr_at(cond, env, false);
                self.expr_at(then_body, env, origin);
                self.expr_at(else_body, env, origin);
            }
            Expr::Interp(parts) => {
                for part in parts.iter_mut() {
                    if let InterpPartIr::Expr(x) = part {
                        self.expr_at(x, env, false);
                    }
                }
            }
        }
        if let Some(lit) = const_eval::eval_with(e, &self.libs) {
            let same = e.as_literal().map(|l| l.key_bits() == lit.key_bits()).unwrap_or(false);
            if !same {
                *e = Expr::Const(lit);
                self.substitutions += 1;
            }
        }
    }
}

impl<'a> Propagator<'a> {
    /// Refining a variable from an equality test is only sound for literals
    /// that have no cross-type ambiguity and no metamethod involvement.
    /// Numbers are excluded because a test like x == 1 does not reveal whether
    /// x was an integer or a float in Lua 5.3+, and that difference is visible
    /// through math.type.
    fn refine(&self, cond: &Expr, env: &mut Env) {
        if let Expr::Binary { op: BinOp::Eq, lhs, rhs } = cond {
            let (var, lit) = match (lhs.as_ref(), rhs.as_ref()) {
                (Expr::Var(v), Expr::Const(l)) => (*v, l),
                (Expr::Const(l), Expr::Var(v)) => (*v, l),
                _ => return,
            };
            if matches!(lit, Literal::Str(_) | Literal::Bool(_) | Literal::Nil)
                && !self.pinned.get(var as usize).copied().unwrap_or(true)
            {
                env.insert(var, lit.clone());
            }
        }
    }
}

fn intersect(a: Env, b: Env) -> Env {
    let mut out = Env::new();
    for (k, v) in a {
        if let Some(w) = b.get(&k) {
            if v.key_bits() == w.key_bits() {
                out.insert(k, v);
            }
        }
    }
    out
}

fn terminates(b: &Block) -> bool {
    match b.stmts.last() {
        None => false,
        Some(st) => match &st.kind {
            StmtKind::Return { .. } | StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) => true,
            StmtKind::Do(inner) => terminates(inner),
            StmtKind::If { branches, else_block } => {
                else_block.as_ref().map(|b| terminates(b)).unwrap_or(false)
                    && branches.iter().all(|(_, b)| terminates(b))
            }
            _ => false,
        },
    }
}

pub fn assigned_vars(b: &Block) -> BTreeSet<VarId> {
    let mut out = BTreeSet::new();
    collect_assigned(b, &mut out);
    out
}

/// Collect every local written by one statement, including writes in nested
/// blocks. Used by the unflattening pass to invalidate state candidates.
pub fn assigned_vars_in_stmt(st: &Statement, out: &mut BTreeSet<VarId>) {
    match &st.kind {
        StmtKind::Local { vars, .. } => out.extend(vars.iter().copied()),
        StmtKind::Assign { targets, .. } => {
            for t in targets {
                if let Place::Var(v) = t {
                    out.insert(*v);
                }
            }
        }
        StmtKind::Do(inner) => collect_assigned(inner, out),
        StmtKind::If { branches, else_block } => {
            for (_, b) in branches {
                collect_assigned(b, out);
            }
            if let Some(b) = else_block {
                collect_assigned(b, out);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => collect_assigned(body, out),
        StmtKind::NumericFor { var, body, .. } => {
            out.insert(*var);
            collect_assigned(body, out);
        }
        StmtKind::GenericFor { vars, body, .. } => {
            out.extend(vars.iter().copied());
            collect_assigned(body, out);
        }
        _ => {}
    }
}

fn collect_assigned(b: &Block, out: &mut BTreeSet<VarId>) {
    for st in &b.stmts {
        match &st.kind {
            StmtKind::Local { vars, .. } => out.extend(vars.iter().copied()),
            StmtKind::Assign { targets, .. } => {
                for t in targets {
                    if let Place::Var(v) = t {
                        out.insert(*v);
                    }
                }
            }
            StmtKind::Do(inner) => collect_assigned(inner, out),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    collect_assigned(b, out);
                }
                if let Some(b) = else_block {
                    collect_assigned(b, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => collect_assigned(body, out),
            StmtKind::NumericFor { var, body, .. } => {
                out.insert(*var);
                collect_assigned(body, out);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                out.extend(vars.iter().copied());
                collect_assigned(body, out);
            }
            _ => {}
        }
    }
}
