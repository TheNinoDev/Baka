//! Dead-code elimination for structured MIR.
//!
//! The pass is intentionally conservative: a binding is only removed when the
//! whole-program facts prove it is never read and no closure can observe it.
//! Statements after an unconditional terminator are always removed, because
//! Lua cannot reach them either.

use baka_analysis::{collect, ModuleFacts};
use crate::library::{read_is_pure, safe_table_key, LibraryKnowledge};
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
    let dead = dead_literal_tables(module, &facts, &stats.libs);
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
fn dead_literal_tables(
    module: &Module,
    facts: &ModuleFacts,
    libs: &LibraryKnowledge,
) -> std::collections::BTreeSet<VarId> {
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
        scan_dead_block(&f.body, &candidates, libs, &mut dead);
    }
    dead
}

fn scan_dead_block(
    block: &Block,
    candidates: &std::collections::BTreeSet<VarId>,
    libs: &LibraryKnowledge,
    dead: &mut std::collections::BTreeSet<VarId>,
) {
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
                // A store is only harmless when every target stores through
                // candidate tables with literal keys and pure values. Every
                // candidate the statement touches is collected so a rejected
                // store keeps all of them alive, not just the first.
                let mut roots: Vec<VarId> = Vec::new();
                let mut all_store = !targets.is_empty();
                for target in targets {
                    match target {
                        Place::Index { obj, key } => {
                            match index_root_var(obj) {
                                Some(v) if candidates.contains(&v) => {
                                    if !roots.contains(&v) {
                                        roots.push(v);
                                    }
                                    // The store receiver itself is not a read;
                                    // an index inside it (`t[k][2] = ...`) does
                                    // read the table, so only a plain root
                                    // variable is exempt.
                                    let plain_root =
                                        matches!(obj, Expr::Var(x) if *x == v);
                                    if !plain_root {
                                        invalidate_mentions(obj, candidates, dead);
                                    }
                                }
                                _ => {
                                    all_store = false;
                                    invalidate_mentions(obj, candidates, dead);
                                }
                            }
                            invalidate_mentions(key, candidates, dead);
                            if !safe_table_key(key) {
                                all_store = false;
                            }
                        }
                        Place::Var(_) | Place::Global(_) => all_store = false,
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
                    for v in roots {
                        dead.remove(&v);
                    }
                }
            }
            StmtKind::Expr(e) => {
                // A modelled mutation writes one candidate in place. Its
                // receiver is a store target, not a read; the remaining
                // arguments are still ordinary uses.
                match mutation_receiver(e, candidates, libs) {
                    Some(receiver) => {
                        if let Expr::Call { func, args } = e {
                            for arg in args.iter().skip(1) {
                                invalidate_mentions(arg, candidates, dead);
                            }
                            // Installing a metatable changes how later stores
                            // behave. A metatable that may define __newindex
                            // or __gc keeps the table alive.
                            if matches!(func.as_ref(), Expr::Global(name) if name == "setmetatable")
                                && !store_safe_metatable(&args[1])
                            {
                                dead.remove(&receiver);
                            }
                        }
                    }
                    None => invalidate_mentions(e, candidates, dead),
                }
            }
            StmtKind::Do(b) => scan_dead_block(b, candidates, libs, dead),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    invalidate_mentions(cond, candidates, dead);
                    scan_dead_block(body, candidates, libs, dead);
                }
                if let Some(body) = else_block {
                    scan_dead_block(body, candidates, libs, dead);
                }
            }
            StmtKind::While { cond, body } => {
                invalidate_mentions(cond, candidates, dead);
                scan_dead_block(body, candidates, libs, dead);
            }
            StmtKind::Repeat { body, cond } => {
                scan_dead_block(body, candidates, libs, dead);
                invalidate_mentions(cond, candidates, dead);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                invalidate_mentions(start, candidates, dead);
                invalidate_mentions(limit, candidates, dead);
                if let Some(step) = step {
                    invalidate_mentions(step, candidates, dead);
                }
                scan_dead_block(body, candidates, libs, dead);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    invalidate_mentions(e, candidates, dead);
                }
                scan_dead_block(body, candidates, libs, dead);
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

/// A statement call that writes one candidate table in place through a
/// modelled member and cannot raise. The receiver is a store target, not a
/// read; removing the call is safe once the table itself is dead.
fn mutation_receiver(
    e: &Expr,
    candidates: &std::collections::BTreeSet<VarId>,
    libs: &LibraryKnowledge,
) -> Option<VarId> {
    if !libs.pristine {
        return None;
    }
    let Expr::Call { func, args } = e else {
        return None;
    };
    let Some(Expr::Var(receiver)) = args.first() else {
        return None;
    };
    if !candidates.contains(receiver) {
        return None;
    }
    match func.as_ref() {
        Expr::Global(name) if name == "rawset" && args.len() == 3 => {
            if !safe_table_key(&args[1]) {
                return None;
            }
            if !args[1..].iter().all(|a| read_is_pure(a, libs)) {
                return None;
            }
            Some(*receiver)
        }
        Expr::Global(name) if name == "setmetatable" && args.len() == 2 => {
            let Expr::Table(entries) = &args[1] else {
                return None;
            };
            if metatable_finalizes(entries) || !read_is_pure(&args[1], libs) {
                return None;
            }
            Some(*receiver)
        }
        Expr::Index(obj, key) if matches!(obj.as_ref(), Expr::Global(g) if g == "table") => {
            let Expr::Const(Literal::Str(member)) = key.as_ref() else {
                return None;
            };
            if member.as_slice() == b"move" && args.len() == 4 && args[1..].iter().all(small_int) {
                return Some(*receiver);
            }
            None
        }
        _ => None,
    }
}

/// A statement call whose only effect is on a freshly constructed table no
/// other value can reference: setting its metatable, storing one literal-keyed
/// cell or moving cells inside it. All such calls are unobservable once the
/// statement ends, and none of these shapes can raise.
fn unobserved_call(e: &Expr, libs: &LibraryKnowledge) -> bool {
    if !libs.pristine {
        return false;
    }
    let Expr::Call { func, args } = e else {
        return false;
    };
    let fresh = |a: &Expr| matches!(a, Expr::Table(_)) && read_is_pure(a, libs);
    match func.as_ref() {
        Expr::Global(name) if name == "rawset" && args.len() == 3 => {
            fresh(&args[0]) && safe_table_key(&args[1]) && read_is_pure(&args[2], libs)
        }
        Expr::Global(name) if name == "setmetatable" && args.len() == 2 => {
            let Expr::Table(entries) = &args[1] else {
                return false;
            };
            !metatable_finalizes(entries) && fresh(&args[0]) && read_is_pure(&args[1], libs)
        }
        Expr::Index(obj, key) if matches!(obj.as_ref(), Expr::Global(g) if g == "table") => {
            let Expr::Const(Literal::Str(member)) = key.as_ref() else {
                return false;
            };
            member.as_slice() == b"move"
                && args.len() == 4
                && fresh(&args[0])
                && args[1..].iter().all(small_int)
        }
        _ => false,
    }
}

/// Whether a metatable enables finalization. A finalizer is an observable
/// effect even when the table itself is never read, so such a metatable is
/// never dropped.
fn metatable_finalizes(entries: &[TableEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        TableEntry::Named { name, .. } => name.as_slice() == b"__gc",
        TableEntry::Indexed { key, .. } => match key.as_literal() {
            Some(Literal::Str(s)) => s.as_slice() == b"__gc",
            // A computed key can evaluate to __gc at run time, so such a
            // metatable is treated as finalizing rather than dropped.
            Some(_) => false,
            None => true,
        },
        TableEntry::Value(_) => false,
    })
}

/// Whether a metatable installed on a dead table leaves its later stores
/// unobservable. The store of an absent key dispatches `__newindex`, and a
/// finalizer observes the table contents, so either one keeps the table alive.
/// Only a nil metatable or a literal one whose keys are all known and
/// harmless qualifies.
fn store_safe_metatable(meta: &Expr) -> bool {
    match meta {
        Expr::Const(Literal::Nil) => true,
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(_) => true,
            TableEntry::Named { name, .. } => {
                name.as_slice() != b"__newindex" && name.as_slice() != b"__gc"
            }
            TableEntry::Indexed { key, .. } => match key.as_literal() {
                Some(Literal::Str(s)) => {
                    s.as_slice() != b"__newindex" && s.as_slice() != b"__gc"
                }
                Some(_) => true,
                None => false,
            },
        }),
        _ => false,
    }
}

fn small_int(e: &Expr) -> bool {
    matches!(e.as_literal(), Some(Literal::Int(v)) if v.abs() < (1 << 20))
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
                // A local that is written again cannot be dropped here:
                // removing the declaration would turn the surviving store into
                // a global write. Only a binding whose sole definition is this
                // declaration is unused.
                let unused = vars
                    .iter()
                    .filter(|v| {
                        let f = &facts.vars[**v as usize];
                        f.reads == 0 && f.defs <= 1 && !f.captured && !f.captured_write
                    })
                    .count();
                if total == 1
                    && dead_tables.contains(&vars[0])
                    && values
                        .iter()
                        .all(|e| read_is_pure(e, &stats.libs) || unobserved_call(e, &stats.libs))
                {
                    stats.unused_locals += 1;
                    continue;
                }
                if unused == total && total > 0 {
                    if values
                        .iter()
                        .all(|e| read_is_pure(e, &stats.libs) || unobserved_call(e, &stats.libs))
                    {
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
                        Place::Index { key, .. } => safe_table_key(key),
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
                if read_is_pure(e, &stats.libs)
                    || unobserved_call(e, &stats.libs)
                    || mutation_receiver(e, dead_tables, &stats.libs).is_some()
                {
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
