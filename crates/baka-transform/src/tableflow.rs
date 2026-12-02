//! Flow-sensitive propagation of literal tables that are built by writes.
//!
//! The immutable table pass only folds a binding whose constructor is the sole
//! write. Obfuscated payloads frequently build a table cell by cell:
//!
//! ~~~lua
//! local out = {}
//! out[1] = "H"
//! out[2] = "i"
//! print(table.concat(out))
//! ~~~
//!
//! This pass tracks such a binding through straight-line stores, folds
//! `table.concat(binding)` and `#binding` at the point of use, and keeps a
//! table only while every branch agrees on its full contents. A binding is a
//! candidate only when it is defined once by a literal constructor and every
//! use is a literal-key store, a literal-key read, `#binding`, or the table
//! argument of `table.concat`. Anything else (passing, returning, capturing,
//! storing, calling, a computed key) makes the binding escape and it is never
//! folded.

use crate::const_eval::format_number;
use crate::library::LibraryKnowledge;
use crate::tables::{
    collect_definitions, literal_table, normalize_key, table_entries, Key, LiteralTable,
};
use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

const MAX_CONCAT: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub struct TableFlowStats {
    pub folded_reads: u64,
    pub folded_calls: u64,
}

pub fn run(module: &mut Module) -> TableFlowStats {
    let libs = LibraryKnowledge::analyze(module);
    let candidates = confined_literal_tables(module);
    if candidates.is_empty() {
        return TableFlowStats::default();
    }

    let mut stats = TableFlowStats::default();
    for index in 0..module.functions.len() {
        let mut body = std::mem::take(&mut module.functions[index].body);
        let mut env: BTreeMap<VarId, LiteralTable> = BTreeMap::new();
        fold_block(&mut body, &candidates, &libs, &mut env, &mut stats);
        module.functions[index].body = body;
    }
    stats
}

/// Literal-table bindings that cannot be mutated behind the pass's back: one
/// constructor definition, entirely literal contents, and no use that hands the
/// table out (passing, returning, storing, capturing, an unknown-key write).
///
/// The unroll pass reuses this as its confinement proof for a table-field loop
/// cursor: if the table can only be indexed through its own name, the forward
/// walk sees every write that can change a field.
pub(crate) fn confined_literal_tables(module: &Module) -> BTreeMap<VarId, LiteralTable> {
    let mut candidates = collect_candidates(module);
    if candidates.is_empty() {
        return candidates;
    }
    let escaped = scan_escapes(module, &candidates);
    candidates.retain(|v, _| !escaped.contains(v));
    candidates
}

fn collect_candidates(module: &Module) -> BTreeMap<VarId, LiteralTable> {
    let defs = collect_definitions(module);
    let mut out = BTreeMap::new();
    for (var, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        // `_ENV` is seeded with the global table before the chunk runs, so a
        // read before its single assignment does not observe the constructor.
        // Do not treat the implicit cell as a literal table at all.
        if module.env == Some(*var) {
            continue;
        }
        let Some(Some(value)) = writes.first() else {
            continue;
        };
        let Some(entries) = table_entries(value) else {
            continue;
        };
        if let Some(table) = literal_table(entries) {
            out.insert(*var, table);
        }
    }
    out
}

fn is_table_concat(func: &Expr) -> bool {
    match func {
        Expr::Index(obj, key) => {
            matches!(obj.as_ref(), Expr::Global(name) if name == "table")
                && matches!(key.as_ref(), Expr::Const(Literal::Str(name)) if name.as_slice() == b"concat")
        }
        _ => false,
    }
}

fn scan_escapes(
    module: &Module,
    candidates: &BTreeMap<VarId, LiteralTable>,
) -> BTreeSet<VarId> {
    let mut escaped = BTreeSet::new();
    for function in &module.functions {
        for upvalue in &function.upvalues {
            if candidates.contains_key(upvalue) {
                escaped.insert(*upvalue);
            }
        }
        scan_block(&function.body, candidates, &mut escaped);
    }
    escaped
}

fn scan_block(block: &Block, candidates: &BTreeMap<VarId, LiteralTable>, escaped: &mut BTreeSet<VarId>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { values, .. } => {
                for value in values {
                    scan_expr(value, candidates, escaped);
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    match target {
                        Place::Var(var) => {
                            if candidates.contains_key(var) {
                                escaped.insert(*var);
                            }
                        }
                        Place::Global(_) => {}
                        Place::Index { obj, key } => {
                            match obj {
                                Expr::Var(var) if candidates.contains_key(var) => {}
                                other => scan_expr(other, candidates, escaped),
                            }
                            scan_expr(key, candidates, escaped);
                        }
                    }
                }
                for value in values {
                    scan_expr(value, candidates, escaped);
                }
            }
            StmtKind::Expr(expr) => scan_expr(expr, candidates, escaped),
            StmtKind::Do(inner) => scan_block(inner, candidates, escaped),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    scan_expr(cond, candidates, escaped);
                    scan_block(body, candidates, escaped);
                }
                if let Some(body) = else_block {
                    scan_block(body, candidates, escaped);
                }
            }
            StmtKind::While { cond, body } => {
                scan_expr(cond, candidates, escaped);
                scan_block(body, candidates, escaped);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block(body, candidates, escaped);
                scan_expr(cond, candidates, escaped);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                scan_expr(start, candidates, escaped);
                scan_expr(limit, candidates, escaped);
                if let Some(step) = step {
                    scan_expr(step, candidates, escaped);
                }
                scan_block(body, candidates, escaped);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs {
                    scan_expr(expr, candidates, escaped);
                }
                scan_block(body, candidates, escaped);
            }
            StmtKind::Return { values } => {
                for value in values {
                    scan_expr(value, candidates, escaped);
                }
            }
            _ => {}
        }
    }
}

fn scan_expr(expr: &Expr, candidates: &BTreeMap<VarId, LiteralTable>, escaped: &mut BTreeSet<VarId>) {
    match expr {
        Expr::Var(var) => {
            if candidates.contains_key(var) {
                escaped.insert(*var);
            }
        }
        Expr::Index(obj, key) => {
            match obj.as_ref() {
                Expr::Var(var) if candidates.contains_key(var) => {}
                other => scan_expr(other, candidates, escaped),
            }
            scan_expr(key, candidates, escaped);
        }
        Expr::FastPow { base, .. } => scan_expr(base, candidates, escaped),
        Expr::Unary { op: baka_parser::UnOp::Len, operand } => {
            if !matches!(operand.as_ref(), Expr::Var(var) if candidates.contains_key(var)) {
                scan_expr(operand, candidates, escaped);
            }
        }
        Expr::Call { func, args } => {
            if is_table_concat(func) {
                if let Some(Expr::Var(var)) = args.first() {
                    if candidates.contains_key(var) {
                        for arg in &args[1..] {
                            scan_expr(arg, candidates, escaped);
                        }
                        return;
                    }
                }
            }
            scan_expr(func, candidates, escaped);
            for arg in args {
                scan_expr(arg, candidates, escaped);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_expr(obj, candidates, escaped);
            for arg in args {
                scan_expr(arg, candidates, escaped);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_expr(value, candidates, escaped)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, candidates, escaped);
                        scan_expr(value, candidates, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, candidates, escaped);
            scan_expr(rhs, candidates, escaped);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, candidates, escaped),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_expr(inner, candidates, escaped),
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_expr(cond, candidates, escaped);
            scan_expr(then_body, candidates, escaped);
            scan_expr(else_body, candidates, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_expr(inner, candidates, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

fn fold_block(
    block: &mut Block,
    candidates: &BTreeMap<VarId, LiteralTable>,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, LiteralTable>,
    stats: &mut TableFlowStats,
) {
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Local { vars, values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, libs, env, stats);
                }
                for (index, var) in vars.iter().enumerate() {
                    if !candidates.contains_key(var) {
                        continue;
                    }
                    let Some(value) = values.get(index) else {
                        continue;
                    };
                    if let Some(entries) = table_entries(value) {
                        if let Some(table) = literal_table(entries) {
                            env.insert(*var, table);
                        }
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, libs, env, stats);
                }
                for target in targets.iter_mut() {
                    if let Place::Index { obj, key } = target {
                        fold_expr(obj, candidates, libs, env, stats);
                        fold_expr(key, candidates, libs, env, stats);
                    }
                }
                apply_writes(targets, values, libs, env, stats);
            }
            StmtKind::Expr(expr) => fold_expr(expr, candidates, libs, env, stats),
            StmtKind::Do(inner) => fold_block(inner, candidates, libs, env, stats),
            StmtKind::If { branches, else_block } => {
                let incoming = env.clone();
                let mut states: Vec<BTreeMap<VarId, LiteralTable>> = Vec::new();
                for (cond, body) in branches.iter_mut() {
                    fold_expr(cond, candidates, libs, env, stats);
                    let mut branch_env = env.clone();
                    fold_block(body, candidates, libs, &mut branch_env, stats);
                    if !terminates(body) {
                        states.push(branch_env);
                    }
                }
                match else_block {
                    Some(body) => {
                        let mut branch_env = env.clone();
                        fold_block(body, candidates, libs, &mut branch_env, stats);
                        if !terminates(body) {
                            states.push(branch_env);
                        }
                    }
                    None => states.push(incoming),
                }
                if let Some(joined) = join(states) {
                    *env = joined;
                }
            }
            StmtKind::While { cond, body } => {
                // The condition is evaluated at the top of every iteration,
                // including after the body wrote to a tracked table. Drop those
                // bindings before folding the condition; loop_body removes them
                // again for the body itself.
                for var in written_tables(body) {
                    env.remove(&var);
                }
                fold_expr(cond, candidates, libs, env, stats);
                loop_body(body, candidates, libs, env, stats);
            }
            StmtKind::Repeat { body, cond } => {
                loop_body(body, candidates, libs, env, stats);
                fold_expr(cond, candidates, libs, env, stats);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                fold_expr(start, candidates, libs, env, stats);
                fold_expr(limit, candidates, libs, env, stats);
                if let Some(step) = step {
                    fold_expr(step, candidates, libs, env, stats);
                }
                loop_body(body, candidates, libs, env, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs.iter_mut() {
                    fold_expr(expr, candidates, libs, env, stats);
                }
                loop_body(body, candidates, libs, env, stats);
            }
            StmtKind::Return { values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, libs, env, stats);
                }
            }
            _ => {}
        }
    }
}

fn apply_writes(
    targets: &[Place],
    values: &[Expr],
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, LiteralTable>,
    _stats: &mut TableFlowStats,
) {
    let mut seen: BTreeSet<(VarId, Key)> = BTreeSet::new();
    let mut poisoned: BTreeSet<VarId> = BTreeSet::new();
    for (index, target) in targets.iter().enumerate() {
        match target {
            Place::Var(var) => {
                env.remove(var);
            }
            Place::Global(_) => {}
            Place::Index { obj, key } => {
                let Expr::Var(var) = obj else {
                    continue;
                };
                if poisoned.contains(var) {
                    continue;
                }
                let Some(key) = resolve_literal(key, libs).and_then(|literal| normalize_key(&literal)) else {
                    env.remove(var);
                    poisoned.insert(*var);
                    continue;
                };
                let Some(value) = assigned_value(values, targets.len(), index)
                    .and_then(|expr| resolve_literal(expr, libs))
                else {
                    env.remove(var);
                    poisoned.insert(*var);
                    continue;
                };
                if !seen.insert((*var, key.clone())) {
                    env.remove(var);
                    poisoned.insert(*var);
                    continue;
                }
                if let Some(table) = env.get_mut(var) {
                    table.insert(key, value);
                }
            }
        }
    }
}

/// The value bound to target `index`. A short value list whose last entry is a
/// call may expand to several results, so only the entries before it are known.
fn assigned_value(values: &[Expr], targets: usize, index: usize) -> Option<&Expr> {
    if index >= values.len() {
        None
    } else if values.len() >= targets || index + 1 < values.len() {
        values.get(index)
    } else {
        None
    }
}

fn loop_body(
    body: &mut Block,
    candidates: &BTreeMap<VarId, LiteralTable>,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, LiteralTable>,
    stats: &mut TableFlowStats,
) {
    let written = written_tables(body);
    let mut inner = env.clone();
    for var in &written {
        inner.remove(var);
    }
    fold_block(body, candidates, libs, &mut inner, stats);
    for var in written {
        env.remove(&var);
    }
}

fn written_tables(block: &Block) -> BTreeSet<VarId> {
    let mut out = BTreeSet::new();
    collect_writes(block, &mut out);
    out
}

fn collect_writes(block: &Block, out: &mut BTreeSet<VarId>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    match target {
                        Place::Var(var) => {
                            out.insert(*var);
                        }
                        Place::Index { obj, .. } => {
                            if let Some(var) = obj.as_var() {
                                out.insert(var);
                            }
                        }
                        Place::Global(_) => {}
                    }
                }
            }
            StmtKind::Do(inner) => collect_writes(inner, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_writes(body, out);
                }
                if let Some(body) = else_block {
                    collect_writes(body, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_writes(body, out)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_writes(body, out)
            }
            _ => {}
        }
    }
}

fn terminates(block: &Block) -> bool {
    match block.stmts.last().map(|stmt| &stmt.kind) {
        Some(StmtKind::Return { .. } | StmtKind::Break | StmtKind::Continue) => true,
        Some(StmtKind::If { branches, else_block: Some(else_block) }) => {
            branches.iter().all(|(_, body)| terminates(body)) && terminates(else_block)
        }
        _ => false,
    }
}

fn join(states: Vec<BTreeMap<VarId, LiteralTable>>) -> Option<BTreeMap<VarId, LiteralTable>> {
    let mut iter = states.into_iter();
    let mut out = iter.next()?;
    for state in iter {
        out.retain(|var, table| state.get(var) == Some(table));
    }
    Some(out)
}

fn fold_expr(
    expr: &mut Expr,
    candidates: &BTreeMap<VarId, LiteralTable>,
    libs: &LibraryKnowledge,
    env: &BTreeMap<VarId, LiteralTable>,
    stats: &mut TableFlowStats,
) {
    if let Expr::Index(obj, key) = expr {
        fold_expr(obj, candidates, libs, env, stats);
        fold_expr(key, candidates, libs, env, stats);
        if let Some(value) = resolve_index(obj, key, libs, env) {
            *expr = Expr::Const(value);
            stats.folded_reads += 1;
        }
        return;
    }
    if let Expr::Unary { op: baka_parser::UnOp::Len, operand } = expr {
        if let Expr::Var(var) = operand.as_ref() {
            if let Some(items) = env.get(var).and_then(clean_array) {
                *expr = Expr::int(items.len() as i64);
                stats.folded_reads += 1;
                return;
            }
        }
    }
    if libs.pristine {
        if let Some(text) = fold_concat(expr, env, libs.luau) {
            *expr = Expr::str(text);
            stats.folded_calls += 1;
            return;
        }
    }
    match expr {
        Expr::Call { func, args } => {
            fold_expr(func, candidates, libs, env, stats);
            for arg in args {
                fold_expr(arg, candidates, libs, env, stats);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            fold_expr(obj, candidates, libs, env, stats);
            for arg in args {
                fold_expr(arg, candidates, libs, env, stats);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        fold_expr(value, candidates, libs, env, stats)
                    }
                    TableEntry::Indexed { key, value } => {
                        fold_expr(key, candidates, libs, env, stats);
                        fold_expr(value, candidates, libs, env, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            fold_expr(lhs, candidates, libs, env, stats);
            fold_expr(rhs, candidates, libs, env, stats);
        }
        Expr::Unary { operand, .. } => fold_expr(operand, candidates, libs, env, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            fold_expr(inner, candidates, libs, env, stats)
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            fold_expr(cond, candidates, libs, env, stats);
            fold_expr(then_body, candidates, libs, env, stats);
            fold_expr(else_body, candidates, libs, env, stats);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    fold_expr(inner, candidates, libs, env, stats);
                }
            }
        }
        _ => {}
    }
}

fn resolve_index(
    obj: &Expr,
    key: &Expr,
    libs: &LibraryKnowledge,
    env: &BTreeMap<VarId, LiteralTable>,
) -> Option<Literal> {
    let table = env.get(&obj.as_var()?)?;
    let key = normalize_key(&resolve_literal(key, libs)?)?;
    Some(table.get(&key).cloned().unwrap_or(Literal::Nil))
}

fn resolve_literal(expr: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    expr.as_literal()
        .or_else(|| crate::const_eval::eval_with(expr, libs))
}

/// The table contents when it is a clean array `1..n` without holes or extra
/// keys. `#t` and `table.concat(t)` are only folded for that shape.
fn clean_array(table: &LiteralTable) -> Option<Vec<Literal>> {
    let n = table.len() as i64;
    let mut out = Vec::with_capacity(table.len());
    for index in 1..=n {
        let value = table.get(&Key::Int(index))?;
        if matches!(value, Literal::Nil) {
            return None;
        }
        out.push(value.clone());
    }
    Some(out)
}

fn fold_concat(expr: &Expr, env: &BTreeMap<VarId, LiteralTable>, luau: bool) -> Option<Vec<u8>> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    if !is_table_concat(func) {
        return None;
    }
    let table = env.get(&args.first()?.as_var()?)?;
    let items = clean_array(table)?;
    let separator: Vec<u8> = match args.get(1) {
        None | Some(Expr::Const(Literal::Nil)) => Vec::new(),
        Some(Expr::Const(Literal::Str(text))) => text.clone(),
        Some(_) => return None,
    };
    let count = items.len() as i64;
    let first = match args.get(2) {
        None | Some(Expr::Const(Literal::Nil)) => 1,
        Some(value) => integer(value)?,
    };
    let last = match args.get(3) {
        None | Some(Expr::Const(Literal::Nil)) => count,
        Some(value) => integer(value)?,
    };
    if first > last {
        return Some(Vec::new());
    }
    if first < 1 || last > count {
        return None;
    }
    let mut out = Vec::new();
    for index in first..=last {
        if index > first {
            out.extend_from_slice(&separator);
        }
        match &items[(index - 1) as usize] {
            Literal::Str(text) => out.extend_from_slice(text),
            Literal::Int(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Literal::Num(value) => {
                let text = if luau { format_number(*value) } else { crate::const_eval::format_number_lua(*value) };
                out.extend_from_slice(text.as_bytes());
            }
            _ => return None,
        }
        if out.len() > MAX_CONCAT {
            return None;
        }
    }
    Some(out)
}

fn integer(expr: &Expr) -> Option<i64> {
    match expr.as_const()? {
        Literal::Int(value) => Some(*value),
        Literal::Num(value) => baka_ir::num::float_to_int(*value),
        _ => None,
    }
}
