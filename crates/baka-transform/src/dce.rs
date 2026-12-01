//! Dead-code elimination for structured MIR.
//!
//! The pass is intentionally conservative: a binding is only removed when the
//! whole-program facts prove it is never read and no closure can observe it.
//! Statements after an unconditional terminator are always removed, because
//! Lua cannot reach them either.

use baka_analysis::{collect, ModuleFacts};
use crate::library::{read_is_pure, LibraryKnowledge};
use baka_ir::*;

#[derive(Default)]
pub struct DceStats {
    pub unreachable: u64,
    pub unused_locals: u64,
    pub unused_assignments: u64,
    pub pure_statements: u64,
    pub libs: LibraryKnowledge,
}

pub fn run(module: &mut Module) -> DceStats {
    let facts = collect(module);
    let mut stats = DceStats::default();
    stats.libs = LibraryKnowledge::analyze(module);
    // A fresh literal table that is never read can be removed together with
    // the pure stores that fill it. This is what is left after flow-sensitive
    // table folding replaces the last read with a constant.
    let dead = dead_literal_tables(module, &facts);
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        eliminate_block(&mut body, &facts, &dead, &mut stats);
        module.functions[f].body = body;
    }
    // A flattened dispatcher leaves its handler closures in the module even
    // after the dispatch table is gone. They cannot run, so their capture
    // lists must not keep a local marked as captured: reading that flag would
    // preserve stores to a variable whose value is already constant.
    let reachable = crate::reachable_functions(module);
    for (index, function) in module.functions.iter_mut().enumerate() {
        if !reachable.get(index).copied().unwrap_or(true) {
            function.body = Block::default();
            function.upvalues.clear();
            function.params.clear();
        }
    }
    stats
}

/// Literal tables whose every use is a pure store through the table itself.
/// Such a table is never observed, so the constructor and its stores have no
/// effect. Aliasing and any other use disqualify it.
fn dead_literal_tables(module: &Module, facts: &ModuleFacts) -> std::collections::BTreeSet<VarId> {
    use std::collections::BTreeSet;
    let mut candidates: BTreeSet<VarId> = BTreeSet::new();
    for (v, writes) in crate::library::collect_definitions(module) {
        if writes.len() != 1 {
            continue;
        }
        if facts.vars[v as usize].captured || facts.vars[v as usize].captured_write {
            continue;
        }
        if let Some(Some(Expr::Table(_))) = writes.first() {
            candidates.insert(v);
        }
    }
    if candidates.is_empty() {
        return candidates;
    }
    let mut dead = candidates.clone();
    for f in &module.functions {
        scan_dead_block(&f.body, &candidates, &mut dead);
    }
    dead
}

fn scan_dead_block(block: &Block, candidates: &std::collections::BTreeSet<VarId>, dead: &mut std::collections::BTreeSet<VarId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for e in values {
                    invalidate_mentions(e, candidates, dead);
                }
                for v in vars {
                    if candidates.contains(v) && !(vars.len() == 1 && values.len() == 1) {
                        dead.remove(v);
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for e in values {
                    invalidate_mentions(e, candidates, dead);
                }
                // A store is only harmless when every target stores through a
                // single candidate table.
                let mut root: Option<VarId> = None;
                let mut all_store = !targets.is_empty();
                for target in targets {
                    match target {
                        Place::Index { obj, key } => {
                            let Some(v) = index_root_var(obj) else {
                                all_store = false;
                                break;
                            };
                            if !candidates.contains(&v) {
                                all_store = false;
                                break;
                            }
                            match root {
                                None => root = Some(v),
                                Some(r) if r == v => {}
                                Some(_) => {
                                    all_store = false;
                                    break;
                                }
                            }
                            // The store receiver itself is not a read; an
                            // index inside it (\`t[k][2] = ...\`) does read
                            // the table, so only a plain root variable is
                            // exempt.
                            let plain_root = matches!(obj, Expr::Var(v) if root == Some(*v));
                            if !plain_root {
                                invalidate_mentions(obj, candidates, dead);
                            }
                            invalidate_mentions(key, candidates, dead);
                        }
                        Place::Var(_) | Place::Global(_) => {
                            all_store = false;
                            break;
                        }
                    }
                }
                if all_store {
                    for e in values {
                        if !read_is_pure(e, &LibraryKnowledge::default()) {
                            all_store = false;
                        }
                    }
                }
                if !all_store {
                    if let Some(v) = root {
                        dead.remove(&v);
                    }
                }
            }
            StmtKind::Expr(e) => invalidate_mentions(e, candidates, dead),
            StmtKind::Do(b) => scan_dead_block(b, candidates, dead),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    invalidate_mentions(cond, candidates, dead);
                    scan_dead_block(body, candidates, dead);
                }
                if let Some(body) = else_block {
                    scan_dead_block(body, candidates, dead);
                }
            }
            StmtKind::While { cond, body } => {
                invalidate_mentions(cond, candidates, dead);
                scan_dead_block(body, candidates, dead);
            }
            StmtKind::Repeat { body, cond } => {
                scan_dead_block(body, candidates, dead);
                invalidate_mentions(cond, candidates, dead);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                invalidate_mentions(start, candidates, dead);
                invalidate_mentions(limit, candidates, dead);
                if let Some(step) = step {
                    invalidate_mentions(step, candidates, dead);
                }
                scan_dead_block(body, candidates, dead);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    invalidate_mentions(e, candidates, dead);
                }
                scan_dead_block(body, candidates, dead);
            }
            StmtKind::Return { values } => {
                for e in values {
                    invalidate_mentions(e, candidates, dead);
                }
            }
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Goto(_)
            | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => {}
        }
    }
}

fn index_root_var(e: &Expr) -> Option<VarId> {
    match e {
        Expr::Var(v) => Some(*v),
        Expr::Index(obj, _) => index_root_var(obj),
        _ => None,
    }
}

/// Any occurrence of a candidate in a value or key position observes or
/// aliases it, so the table cannot be removed.
fn invalidate_mentions(e: &Expr, candidates: &std::collections::BTreeSet<VarId>, dead: &mut std::collections::BTreeSet<VarId>) {
    baka_analysis::walk::each_expr(e, &mut |x| {
        if let Expr::Var(v) = x {
            if candidates.contains(v) {
                dead.remove(v);
            }
        }
    });
}

fn eliminate_block(
    b: &mut Block,
    facts: &ModuleFacts,
    dead_tables: &std::collections::BTreeSet<VarId>,
    stats: &mut DceStats,
) {
    let mut out: Vec<Statement> = Vec::with_capacity(b.stmts.len());
    let mut terminated = false;
    for mut st in b.stmts.drain(..) {
        if terminated {
            // A label may be the target of a goto from before the terminator,
            // so code from the next label onward is reachable again.
            if matches!(st.kind, StmtKind::Label(_)) {
                terminated = false;
            } else {
                stats.unreachable += 1;
                continue;
            }
        }
        match &mut st.kind {
            StmtKind::Local { vars, values } => {
                for e in values.iter_mut() {
                    simplify_expr(e);
                }
                let total = vars.len();
                let unused = vars
                    .iter()
                    .filter(|v| {
                        let f = &facts.vars[**v as usize];
                        f.reads == 0 && !f.captured && !f.captured_write
                    })
                    .count();
                if total == 1 && dead_tables.contains(&vars[0]) && values.iter().all(|e| read_is_pure(e, &stats.libs)) {
                    stats.unused_locals += 1;
                    continue;
                }
                if unused == total && total > 0 {
                    if values.iter().all(|e| read_is_pure(e, &stats.libs)) {
                        stats.unused_locals += 1;
                        continue;
                    }
                    // Keep side effects, drop the dead bindings. Only a call is
                    // a legal Lua expression statement; an arithmetic value
                    // that can raise must stay in its declaration. A single
                    // call value may expand to several results, so the lists
                    // must match one to one.
                    if values.len() == total && values.iter().all(is_call_expr) {
                        for e in values.drain(..) {
                            out.push(Statement::new(StmtKind::Expr(e), st.span));
                        }
                        stats.unused_locals += 1;
                        continue;
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for e in values.iter_mut() {
                    simplify_expr(e);
                }
                for t in targets.iter_mut() {
                    if let Place::Index { obj, key } = t {
                        simplify_expr(obj);
                        simplify_expr(key);
                    }
                }
                // A pure store through a table that no statement reads is
                // dead even though the table exists.
                let dead_table_store = !targets.is_empty()
                    && targets.iter().all(|t| match t {
                        Place::Index { obj, .. } => index_root_var(obj)
                            .is_some_and(|v| dead_tables.contains(&v)),
                        _ => false,
                    })
                    && values.iter().all(|e| read_is_pure(e, &stats.libs))
                    && targets.iter().all(|t| match t {
                        Place::Index { key, .. } => read_is_pure(key, &stats.libs),
                        _ => true,
                    });
                if dead_table_store {
                    stats.unused_assignments += 1;
                    continue;
                }
                let all_dead = !targets.is_empty()
                    && targets.iter().all(|t| match t {
                        Place::Var(v) => {
                            let f = &facts.vars[*v as usize];
                            f.reads == 0 && !f.captured && !f.captured_write
                        }
                        Place::Global(_) | Place::Index { .. } => false,
                    });
                if all_dead && values.iter().all(|e| read_is_pure(e, &stats.libs)) {
                    stats.unused_assignments += 1;
                    continue;
                }
            }
            StmtKind::Expr(e) => {
                simplify_expr(e);
                if read_is_pure(e, &stats.libs) {
                    stats.pure_statements += 1;
                    continue;
                }
            }
            StmtKind::Do(inner) => {
                eliminate_block(inner, facts, dead_tables, stats);
                if inner.is_empty() {
                    stats.pure_statements += 1;
                    continue;
                }
            }
            StmtKind::If { branches, else_block } => {
                for (cond, inner) in branches.iter_mut() {
                    simplify_expr(cond);
                    eliminate_block(inner, facts, dead_tables, stats);
                }
                if let Some(inner) = else_block {
                    eliminate_block(inner, facts, dead_tables, stats);
                }
            }
            StmtKind::While { cond, body } => {
                simplify_expr(cond);
                eliminate_block(body, facts, dead_tables, stats);
            }
            StmtKind::Repeat { body, cond } => {
                eliminate_block(body, facts, dead_tables, stats);
                simplify_expr(cond);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                simplify_expr(start);
                simplify_expr(limit);
                if let Some(s) = step {
                    simplify_expr(s);
                }
                eliminate_block(body, facts, dead_tables, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs.iter_mut() {
                    simplify_expr(e);
                }
                eliminate_block(body, facts, dead_tables, stats);
            }
            StmtKind::Return { values } => {
                for e in values.iter_mut() {
                    simplify_expr(e);
                }
                terminated = true;
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) => {}
            StmtKind::Label(_) | StmtKind::TypeAlias { .. } => {}
        }
        if statement_terminates(&st) {
            terminated = true;
        }
        out.push(st);
    }
    // A trailing Do that became empty carries no meaning.
    out.retain(|st| !matches!(&st.kind, StmtKind::Do(b) if b.stmts.is_empty()));
    b.stmts = out;
}

/// Only a call (or a method call) may appear as a bare Lua statement.
fn is_call_expr(e: &Expr) -> bool {
    matches!(e, Expr::Call { .. } | Expr::MethodCall { .. })
}

fn statement_terminates(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Return { .. } | StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) => true,
        StmtKind::Do(b) => block_terminates(b),
        StmtKind::If { branches, else_block } => {
            !branches.is_empty()
                && else_block.as_ref().map(block_terminates).unwrap_or(false)
                && branches.iter().all(|(_, b)| block_terminates(b))
        }
        _ => false,
    }
}

fn block_terminates(b: &Block) -> bool {
    b.stmts.last().map(statement_terminates).unwrap_or(false)
}

/// Remove pure subexpressions from a statement list without changing the
/// value of any expression that is actually evaluated.
fn simplify_expr(e: &mut Expr) {
    crate::simplify::simplify_expr(e, &mut crate::simplify::SimplifyStats::default());
}
