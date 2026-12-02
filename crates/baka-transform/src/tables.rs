//! Literal table folding.
//!
//! A local table constructed entirely from literals and proven not to escape
//! behaves as a fixed map. Reading a literal key from it yields the stored
//! literal, or nil when the key is absent. This recovers lookup tables that
//! obfuscators use to hide strings and numbers:
//!
//! ~~~lua
//! local t = { [1] = "He", [2] = "llo" }
//! return t[1] .. t[2]
//! ~~~
//!
//! Preconditions, all proved by scanning the whole module:
//!
//! * the binding has exactly one definition;
//! * that definition is a table constructor whose keys and values are literals;
//! * no index assignment ever targets the binding;
//! * every other use of the binding is the receiver of an index expression.
//!
//! The last rule rejects passing, returning, storing or iterating the table by
//! value, because a callee could hold or mutate it. Duplicate keys are resolved
//! in constructor order, matching Lua's last-field-wins rule.

use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct TableStats {
    pub folded_reads: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Int(i64),
    Str(Vec<u8>),
    Bool(bool),
}

pub(crate) type LiteralTable = BTreeMap<Key, Literal>;

pub fn run(module: &mut Module) -> TableStats {
    let mut stats = TableStats::default();
    let defs = collect_definitions(module);
    let mut tables: BTreeMap<VarId, LiteralTable> = BTreeMap::new();
    for (v, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        // The synthetic `_ENV` cell exists before its first write: at chunk
        // entry it holds the real global table. A read that precedes the
        // assignment therefore sees globals, not the literal table. The
        // immutable pass has no flow position, so it must not treat the cell as
        // that table.
        if module.env == Some(*v) {
            continue;
        }
        let value = match writes.first() {
            Some(Some(e)) => e,
            _ => continue,
        };
        if let Some(entries) = table_entries(value) {
            if let Some(table) = literal_table(entries) {
                tables.insert(*v, table);
            }
        }
    }
    if tables.is_empty() {
        return stats;
    }
    let mut escaped: BTreeSet<VarId> = BTreeSet::new();
    for f in &module.functions {
        scan_block(&f.body, &tables, &mut escaped);
    }
    for v in &escaped {
        tables.remove(v);
    }
    if tables.is_empty() {
        return stats;
    }
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        fold_block(&mut body, &tables, &mut stats);
        module.functions[f].body = body;
    }
    stats
}

pub(crate) fn table_entries(e: &Expr) -> Option<&Vec<TableEntry>> {
    match e {
        Expr::Table(entries) => Some(entries),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => table_entries(inner),
        _ => None,
    }
}

pub(crate) fn literal_table(entries: &[TableEntry]) -> Option<LiteralTable> {
    let mut out = BTreeMap::new();
    let mut next = 1i64;
    for entry in entries {
        match entry {
            TableEntry::Value(v) => {
                let value = v.as_literal()?;
                out.insert(Key::Int(next), value);
                next = next.checked_add(1)?;
            }
            TableEntry::Named { name, value } => {
                let value = value.as_literal()?;
                out.insert(Key::Str(name.clone()), value);
            }
            TableEntry::Indexed { key, value } => {
                let key = normalize_key(&key.as_literal()?)?;
                let value = value.as_literal()?;
                out.insert(key, value);
            }
        }
    }
    Some(out)
}

/// Lua treats 1 and 1.0 as the same table key; integral floats are normalised
/// to integers. The upper bound is exclusive, so 2^63 stays a float key
/// instead of collapsing onto `i64::MAX`. Non-integral, out-of-range and nil
/// keys are not folded.
pub(crate) fn normalize_key(lit: &Literal) -> Option<Key> {
    match lit {
        Literal::Int(i) => Some(Key::Int(*i)),
        Literal::Num(n) => baka_ir::num::float_to_int(*n).map(Key::Int),
        Literal::Str(s) => Some(Key::Str(s.clone())),
        Literal::Bool(b) => Some(Key::Bool(*b)),
        _ => None,
    }
}

pub(crate) fn collect_definitions(module: &Module) -> BTreeMap<VarId, Vec<Option<Expr>>> {
    let mut defs: BTreeMap<VarId, Vec<Option<Expr>>> = BTreeMap::new();
    for f in &module.functions {
        for p in &f.params {
            defs.entry(*p).or_default().push(None);
        }
        collect_block_defs(&f.body, &mut defs);
    }
    defs
}

fn collect_block_defs(block: &Block, defs: &mut BTreeMap<VarId, Vec<Option<Expr>>>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (i, v) in vars.iter().enumerate() {
                    defs.entry(*v).or_default().push(values.get(i).cloned());
                }
            }
            StmtKind::Assign { targets, values } => {
                for (i, t) in targets.iter().enumerate() {
                    if let Place::Var(v) = t {
                        defs.entry(*v).or_default().push(values.get(i).cloned());
                    }
                }
            }
            StmtKind::Do(inner) => collect_block_defs(inner, defs),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    collect_block_defs(b, defs);
                }
                if let Some(b) = else_block {
                    collect_block_defs(b, defs);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_block_defs(body, defs)
            }
            StmtKind::NumericFor { var, body, .. } => {
                defs.entry(*var).or_default().push(None);
                collect_block_defs(body, defs);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                for v in vars {
                    defs.entry(*v).or_default().push(None);
                }
                collect_block_defs(body, defs);
            }
            _ => {}
        }
    }
}

fn scan_block(block: &Block, tables: &BTreeMap<VarId, LiteralTable>, escaped: &mut BTreeSet<VarId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    scan_expr(e, tables, escaped);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    match t {
                        Place::Var(_) => {}
                        Place::Global(_) => {}
                        Place::Index { obj, key } => {
                            // Writing through the table, or through a value
                            // stored in it, invalidates the literal model.
                            scan_expr(obj, tables, escaped);
                            scan_expr(key, tables, escaped);
                        }
                    }
                }
                for e in values {
                    scan_expr(e, tables, escaped);
                }
            }
            StmtKind::Expr(e) => scan_expr(e, tables, escaped),
            StmtKind::Do(inner) => scan_block(inner, tables, escaped),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    scan_expr(cond, tables, escaped);
                    scan_block(b, tables, escaped);
                }
                if let Some(b) = else_block {
                    scan_block(b, tables, escaped);
                }
            }
            StmtKind::While { cond, body } => {
                scan_expr(cond, tables, escaped);
                scan_block(body, tables, escaped);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block(body, tables, escaped);
                scan_expr(cond, tables, escaped);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                scan_expr(start, tables, escaped);
                scan_expr(limit, tables, escaped);
                if let Some(e) = step {
                    scan_expr(e, tables, escaped);
                }
                scan_block(body, tables, escaped);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    scan_expr(e, tables, escaped);
                }
                scan_block(body, tables, escaped);
            }
            StmtKind::Return { values } => {
                for e in values {
                    scan_expr(e, tables, escaped);
                }
            }
            _ => {}
        }
    }
}

fn scan_expr(e: &Expr, tables: &BTreeMap<VarId, LiteralTable>, escaped: &mut BTreeSet<VarId>) {
    match e {
        Expr::Var(v) => {
            if tables.contains_key(v) {
                // A bare reference can be passed, stored, returned or
                // captured; any of those lets another scope mutate it.
                escaped.insert(*v);
            }
        }
        Expr::Index(obj, key) => {
            match obj.as_ref() {
                Expr::Var(v) if tables.contains_key(v) => {}
                other => scan_expr(other, tables, escaped),
            }
            scan_expr(key, tables, escaped);
        }
        Expr::FastPow { base, .. } => scan_expr(base, tables, escaped),
        Expr::Call { func, args } => {
            scan_expr(func, tables, escaped);
            for a in args {
                scan_expr(a, tables, escaped);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_expr(obj, tables, escaped);
            for a in args {
                scan_expr(a, tables, escaped);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        scan_expr(v, tables, escaped)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, tables, escaped);
                        scan_expr(value, tables, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, tables, escaped);
            scan_expr(rhs, tables, escaped);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, tables, escaped),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_expr(inner, tables, escaped),
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_expr(cond, tables, escaped);
            scan_expr(then_body, tables, escaped);
            scan_expr(else_body, tables, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    scan_expr(x, tables, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

fn fold_block(block: &mut Block, tables: &BTreeMap<VarId, LiteralTable>, stats: &mut TableStats) {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    fold_expr(e, tables, stats);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        fold_expr(obj, tables, stats);
                        fold_expr(key, tables, stats);
                    }
                }
                for e in values {
                    fold_expr(e, tables, stats);
                }
            }
            StmtKind::Expr(e) => fold_expr(e, tables, stats),
            StmtKind::Do(inner) => fold_block(inner, tables, stats),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    fold_expr(cond, tables, stats);
                    fold_block(b, tables, stats);
                }
                if let Some(b) = else_block {
                    fold_block(b, tables, stats);
                }
            }
            StmtKind::While { cond, body } => {
                fold_expr(cond, tables, stats);
                fold_block(body, tables, stats);
            }
            StmtKind::Repeat { body, cond } => {
                fold_block(body, tables, stats);
                fold_expr(cond, tables, stats);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                fold_expr(start, tables, stats);
                fold_expr(limit, tables, stats);
                if let Some(e) = step {
                    fold_expr(e, tables, stats);
                }
                fold_block(body, tables, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    fold_expr(e, tables, stats);
                }
                fold_block(body, tables, stats);
            }
            StmtKind::Return { values } => {
                for e in values {
                    fold_expr(e, tables, stats);
                }
            }
            _ => {}
        }
    }
}

fn fold_expr(e: &mut Expr, tables: &BTreeMap<VarId, LiteralTable>, stats: &mut TableStats) {
    if let Expr::Index(obj, key) = e {
        let replacement = match obj.as_ref() {
            Expr::Var(v) => tables.get(v).and_then(|table| {
                let key = normalize_key(&key.as_literal()?)?;
                Some(table.get(&key).cloned().unwrap_or(Literal::Nil))
            }),
            _ => None,
        };
        if let Some(lit) = replacement {
            *e = Expr::Const(lit);
            stats.folded_reads += 1;
            return;
        }
        fold_expr(obj, tables, stats);
        fold_expr(key, tables, stats);
        return;
    }
    match e {
        Expr::Call { func, args } => {
            fold_expr(func, tables, stats);
            for a in args {
                fold_expr(a, tables, stats);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            fold_expr(obj, tables, stats);
            for a in args {
                fold_expr(a, tables, stats);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        fold_expr(v, tables, stats)
                    }
                    TableEntry::Indexed { key, value } => {
                        fold_expr(key, tables, stats);
                        fold_expr(value, tables, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            fold_expr(lhs, tables, stats);
            fold_expr(rhs, tables, stats);
        }
        Expr::Unary { operand, .. } => fold_expr(operand, tables, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => fold_expr(inner, tables, stats),
        Expr::IfExpr { cond, then_body, else_body } => {
            fold_expr(cond, tables, stats);
            fold_expr(then_body, tables, stats);
            fold_expr(else_body, tables, stats);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    fold_expr(x, tables, stats);
                }
            }
        }
        _ => {}
    }
}
