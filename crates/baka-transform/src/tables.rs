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
//! * that definition is a table constructor whose keys are literals; a value
//!   that is not a literal only makes its own key unknown, so the surrounding
//!   literal keys stay foldable;
//! * no index assignment ever targets the binding;
//! * every other use of the binding is the receiver of an index expression.
//!
//! A local whose sole definition is a bare reference to a proving binding is
//! modelled as an alias of the same immutable table. The alias initializer is
//! not an escape, but any value use of the alias invalidates the root.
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

/// A table whose literal keys are modelled even when some values are not
/// literals. `None` means "this key exists, but its value is not provably a
/// literal"; a key that is absent from the map was never written and therefore
/// reads as nil. Constructor expressions with a non-literal key disable the
/// whole model, because the key could collide with any read.
pub(crate) type PartialTable = BTreeMap<Key, Option<Literal>>;

/// Every literal-table binding that may be folded, plus the locals that only
/// alias one of them. Aliases are names for the same immutable table, so an
/// escape through any name invalidates the root.
#[derive(Default)]
struct KnownTables {
    roots: BTreeMap<VarId, PartialTable>,
    aliases: BTreeMap<VarId, VarId>,
}

impl KnownTables {
    fn canonical(&self, v: VarId) -> Option<VarId> {
        if self.roots.contains_key(&v) {
            Some(v)
        } else {
            self.aliases.get(&v).copied()
        }
    }

    /// Read a literal key. `Some(Nil)` is a proven absent key, and `None` means
    /// the value at that key is not a compile-time literal.
    fn read(&self, v: VarId, key: &Key) -> Option<Literal> {
        let root = self.canonical(v)?;
        match self.roots.get(&root)?.get(key) {
            Some(Some(lit)) => Some(lit.clone()),
            Some(None) => None,
            None => Some(Literal::Nil),
        }
    }
}

pub fn run(module: &mut Module) -> TableStats {
    let mut stats = TableStats::default();
    let defs = collect_definitions(module);
    let mut group = KnownTables::default();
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
            if let Some(table) = partial_literal_table(entries) {
                group.roots.insert(*v, table);
            }
        }
    }
    if group.roots.is_empty() {
        return stats;
    }
    group.aliases = collect_aliases(&defs, &group.roots);
    let mut escaped: BTreeSet<VarId> = BTreeSet::new();
    for f in &module.functions {
        scan_block(&f.body, &group, &mut escaped);
    }
    group.roots.retain(|v, _| !escaped.contains(v));
    let live: BTreeSet<VarId> = group.roots.keys().copied().collect();
    group.aliases.retain(|_, root| live.contains(root));
    if group.roots.is_empty() {
        return stats;
    }
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        fold_block(&mut body, &group, &mut stats);
        module.functions[f].body = body;
    }
    stats
}

/// Resolve `local alias = table` chains to the immutable constructor binding.
/// A binding qualifies only when its single definition is a bare read of a
/// root or of another proven alias, so no branch, call or store can change
/// what it names. The fixpoint makes alias order irrelevant.
fn collect_aliases(
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    roots: &BTreeMap<VarId, PartialTable>,
) -> BTreeMap<VarId, VarId> {
    let mut aliases: BTreeMap<VarId, VarId> = BTreeMap::new();
    loop {
        let mut changed = false;
        for (v, writes) in defs {
            if roots.contains_key(v) || aliases.contains_key(v) || writes.len() != 1 {
                continue;
            }
            let Some(Some(Expr::Var(src))) = writes.first() else {
                continue;
            };
            let root = match roots.get(src) {
                Some(_) => *src,
                None => match aliases.get(src) {
                    Some(root) => *root,
                    None => continue,
                },
            };
            aliases.insert(*v, root);
            changed = true;
        }
        if !changed {
            return aliases;
        }
    }
}

pub(crate) fn table_entries(e: &Expr) -> Option<&Vec<TableEntry>> {
    match e {
        Expr::Table(entries) => Some(entries),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => table_entries(inner),
        _ => None,
    }
}

pub(crate) fn literal_table(entries: &[TableEntry]) -> Option<LiteralTable> {
    partial_literal_table(entries)?
        .into_iter()
        .map(|(key, value)| Some((key, value?)))
        .collect()
}

/// Construct the table model even when some values are not literals. A
/// non-literal key still disables the whole model, because it could collide
/// with any future read; a non-literal value only makes that one key unknown.
pub(crate) fn partial_literal_table(entries: &[TableEntry]) -> Option<PartialTable> {
    // A trailing positional call expands to an unknown number of entries, so
    // the array part has no static length and even "missing" keys cannot be
    // proven nil. A later pass expands the call into literal fields, after
    // which the table can be modelled again.
    if let Some(TableEntry::Value(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)) =
        entries.last()
    {
        return None;
    }
    let mut out = BTreeMap::new();
    let mut next = 1i64;
    for entry in entries {
        match entry {
            TableEntry::Value(v) => {
                out.insert(Key::Int(next), v.as_literal());
                next = next.checked_add(1)?;
            }
            TableEntry::Named { name, value } => {
                out.insert(Key::Str(name.clone()), value.as_literal());
            }
            TableEntry::Indexed { key, value } => {
                let key = normalize_key(&key.as_literal()?)?;
                out.insert(key, value.as_literal());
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

/// Whether `local u = t` is the alias declaration itself, which must not count
/// as the table escaping by value.
fn is_alias_init(group: &KnownTables, var: Option<&VarId>, value: &Expr) -> bool {
    let Some(var) = var else {
        return false;
    };
    let Some(root) = group.aliases.get(var) else {
        return false;
    };
    matches!(value, Expr::Var(src) if group.canonical(*src) == Some(*root))
}

fn scan_block(block: &Block, group: &KnownTables, escaped: &mut BTreeSet<VarId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, e) in values.iter().enumerate() {
                    // `local u = t` copies a name for the same immutable
                    // table; the initializer is not an escape. If `u` is used
                    // as a value anywhere, that use marks the root escaped.
                    if is_alias_init(group, vars.get(index), e) {
                        continue;
                    }
                    scan_expr(e, group, escaped);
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
                            scan_expr(obj, group, escaped);
                            scan_expr(key, group, escaped);
                        }
                    }
                }
                for e in values {
                    scan_expr(e, group, escaped);
                }
            }
            StmtKind::Expr(e) => scan_expr(e, group, escaped),
            StmtKind::Do(inner) => scan_block(inner, group, escaped),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    scan_expr(cond, group, escaped);
                    scan_block(b, group, escaped);
                }
                if let Some(b) = else_block {
                    scan_block(b, group, escaped);
                }
            }
            StmtKind::While { cond, body } => {
                scan_expr(cond, group, escaped);
                scan_block(body, group, escaped);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block(body, group, escaped);
                scan_expr(cond, group, escaped);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                scan_expr(start, group, escaped);
                scan_expr(limit, group, escaped);
                if let Some(e) = step {
                    scan_expr(e, group, escaped);
                }
                scan_block(body, group, escaped);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    scan_expr(e, group, escaped);
                }
                scan_block(body, group, escaped);
            }
            StmtKind::Return { values } => {
                for e in values {
                    scan_expr(e, group, escaped);
                }
            }
            _ => {}
        }
    }
}

fn scan_expr(e: &Expr, group: &KnownTables, escaped: &mut BTreeSet<VarId>) {
    match e {
        Expr::Var(v) => {
            if let Some(root) = group.canonical(*v) {
                // A bare reference can be passed, stored, returned or
                // captured; any of those lets another scope mutate it. An
                // alias is the same table, so the root is what escapes.
                escaped.insert(root);
            }
        }
        Expr::Index(obj, key) => {
            match obj.as_ref() {
                Expr::Var(v) if group.canonical(*v).is_some() => {}
                other => scan_expr(other, group, escaped),
            }
            scan_expr(key, group, escaped);
        }
        Expr::FastPow { base, .. } => scan_expr(base, group, escaped),
        Expr::Call { func, args } => {
            scan_expr(func, group, escaped);
            for a in args {
                scan_expr(a, group, escaped);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_expr(obj, group, escaped);
            for a in args {
                scan_expr(a, group, escaped);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        scan_expr(v, group, escaped)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, group, escaped);
                        scan_expr(value, group, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, group, escaped);
            scan_expr(rhs, group, escaped);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, group, escaped),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_expr(inner, group, escaped),
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_expr(cond, group, escaped);
            scan_expr(then_body, group, escaped);
            scan_expr(else_body, group, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    scan_expr(x, group, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

fn fold_block(block: &mut Block, group: &KnownTables, stats: &mut TableStats) {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    fold_expr(e, group, stats);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        fold_expr_at(obj, group, stats, false);
                        fold_expr(key, group, stats);
                    }
                }
                for e in values {
                    fold_expr(e, group, stats);
                }
            }
            StmtKind::Expr(e) => fold_expr(e, group, stats),
            StmtKind::Do(inner) => fold_block(inner, group, stats),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    fold_expr(cond, group, stats);
                    fold_block(b, group, stats);
                }
                if let Some(b) = else_block {
                    fold_block(b, group, stats);
                }
            }
            StmtKind::While { cond, body } => {
                fold_expr(cond, group, stats);
                fold_block(body, group, stats);
            }
            StmtKind::Repeat { body, cond } => {
                fold_block(body, group, stats);
                fold_expr(cond, group, stats);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                fold_expr(start, group, stats);
                fold_expr(limit, group, stats);
                if let Some(e) = step {
                    fold_expr(e, group, stats);
                }
                fold_block(body, group, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    fold_expr(e, group, stats);
                }
                fold_block(body, group, stats);
            }
            StmtKind::Return { values } => {
                for e in values {
                    fold_expr(e, group, stats);
                }
            }
            _ => {}
        }
    }
}

fn fold_expr(e: &mut Expr, group: &KnownTables, stats: &mut TableStats) {
    fold_expr_at(e, group, stats, true);
}

/// `allow_read` is false for the receiver of an index or call. A read that is
/// proven nil would fold to `nil`, but the reference runtime names that read in
/// the error (`attempt to index a nil value (field 'missing')`), so replacing
/// it would change an observable message. The receiver chain stays intact and
/// only the expressions inside it are folded.
fn fold_expr_at(e: &mut Expr, group: &KnownTables, stats: &mut TableStats, allow_read: bool) {
    if let Expr::Index(obj, key) = e {
        if allow_read {
            let literal_key = key.as_literal().and_then(|lit| normalize_key(&lit));
            let replacement = match (obj.as_ref(), literal_key) {
                (Expr::Var(v), Some(key)) => group.read(*v, &key),
                _ => None,
            };
            if let Some(lit) = replacement {
                *e = Expr::Const(lit);
                stats.folded_reads += 1;
                return;
            }
        }
        fold_expr_at(obj, group, stats, false);
        fold_expr(key, group, stats);
        return;
    }
    match e {
        Expr::Call { func, args } => {
            fold_expr_at(func, group, stats, false);
            for a in args {
                fold_expr(a, group, stats);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            fold_expr_at(obj, group, stats, false);
            for a in args {
                fold_expr(a, group, stats);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        fold_expr(v, group, stats)
                    }
                    TableEntry::Indexed { key, value } => {
                        fold_expr(key, group, stats);
                        fold_expr(value, group, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            fold_expr(lhs, group, stats);
            fold_expr(rhs, group, stats);
        }
        Expr::Unary { operand, .. } => fold_expr(operand, group, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => fold_expr(inner, group, stats),
        Expr::IfExpr { cond, then_body, else_body } => {
            fold_expr(cond, group, stats);
            fold_expr(then_body, group, stats);
            fold_expr(else_body, group, stats);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    fold_expr(x, group, stats);
                }
            }
        }
        _ => {}
    }
}


