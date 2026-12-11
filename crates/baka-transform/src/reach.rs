//! Dead-closure reachability.
//!
//! A structural rewrite can leave a closure literal in a position nothing can
//! call: a local binding that is never read, or a field of a local table that
//! no expression ever reads. The body of such a closure cannot run, so it must
//! not constrain a proof about the code that does run. Obfuscators routinely
//! plant unused decoy closures whose bodies mention `_G` or a library root;
//! scanning those bodies would refuse every library fold in the module even
//! though the decoy is unreachable.
//!
//! A closure bound directly to a local is dead when no expression in the
//! module reads that binding. A closure stored in a table field is dead when
//! the table is a local with exactly one definition, that definition is a
//! table constructor, the constructor and the contiguous field stores that
//! follow it are all literal-keyed, every other use of the table is a
//! literal-key read or a `#` length operand, and the field is not read. The
//! table must not carry a goto in its function, and a body that can run must
//! not name `debug`: `debug.getlocal` and `debug.getupvalue` can hand out a
//! binding that no source expression reads, so every deadness proof is refused
//! for the module. That includes a literal `"debug"` string, because
//! `_G.debug`, `_ENV.debug` and `getfenv().debug` all spell the same key.
//! A body that can run must also not obtain, replace or load the environment:
//! a live `_G`, `_ENV` or `getfenv` read, or a `setfenv`, `load`,
//! `loadstring` or `dofile` call, can reach `debug` under a name assembled
//! at run time. A mention inside a body that cannot run is unobservable and
//! does not count, which is what makes a decoy handler harmless.
//!
//! Reachability then starts at the main chunk. A closure created by a live
//! body is live unless its occurrence is one of the unread positions above,
//! and dead occurrences are not entered, so a helper nested inside a dead
//! closure is dead as well. The walk keys on the occurrence, not the function
//! id: a pass may duplicate one closure expression, and only the duplicate
//! that sits in an unread position is dead.
//!
//! Deadness is a permission to ignore a body, never a rewrite. A body that
//! cannot be proven dead stays live and keeps every conservative refusal.

use baka_ir::*;
use baka_parser::UnOp;
use std::collections::{BTreeMap, BTreeSet};

/// One Lua table key, canonicalised so a positional field, `t[1]` and `t[1.0]`
/// all name the same field. A nil or NaN key can never be written and is
/// refused by the constructor and store scanners.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Bool(bool),
    Int(i64),
    Num(u64),
    Str(Vec<u8>),
}

fn key_of(lit: &Literal) -> Option<Key> {
    match lit {
        Literal::Nil => None,
        Literal::Bool(b) => Some(Key::Bool(*b)),
        Literal::Int(i) => Some(Key::Int(*i)),
        Literal::Num(n) => {
            if n.is_nan() {
                None
            } else if let Some(i) = baka_ir::num::float_to_int(*n) {
                Some(Key::Int(i))
            } else {
                Some(Key::Num(n.to_bits()))
            }
        }
        Literal::Str(s) => Some(Key::Str(s.clone())),
    }
}

/// The function bodies this module cannot run.
///
/// Main is always live. A closure created inside a live body is live unless
/// its occurrence is an unread local binding or an unread field value, and
/// the walk never enters a dead occurrence. A function with no occurrence at
/// all (a leftover from an earlier pass) is dead by the same rule.
pub(crate) fn dead_functions(module: &Module) -> BTreeSet<FuncId> {
    let unread = unread_occurrences(module);
    let live = live_functions(module, &unread);
    // `debug.getlocal` can read a binding no expression names, and a
    // dynamically indexed environment can select `debug`. Both the literal name
    // and environment access are checked only in bodies that can run: a mention
    // inside a decoy body is unobservable, while a live mention voids every
    // deadness proof because that body can hand out any unread binding.
    if mentions_debug(module, &live) || environment_obtained(module, &live) {
        return BTreeSet::new();
    }
    module
        .functions
        .iter()
        .filter(|function| !live.get(function.id as usize).copied().unwrap_or(false))
        .map(|function| function.id)
        .collect()
}

/// Function bodies reachable from the main chunk without entering an unread
/// closure occurrence. A body with no occurrence at all is not created.
fn live_functions(module: &Module, unread: &BTreeSet<usize>) -> Vec<bool> {
    let mut live = vec![false; module.functions.len()];
    let mut stack = Vec::new();
    if let Some(slot) = live.get_mut(module.main as usize) {
        *slot = true;
    }
    stack.push(module.main);
    while let Some(fid) = stack.pop() {
        let Some(function) = module.functions.get(fid as usize) else {
            continue;
        };
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            let Expr::Closure(child) = e else {
                return;
            };
            if unread.contains(&(e as *const Expr as usize)) {
                return;
            }
            let Some(slot) = live.get_mut(*child as usize) else {
                return;
            };
            if !*slot {
                *slot = true;
                stack.push(*child);
            }
        });
    }
    live
}

/// Whether a body that can run can obtain, replace or load the environment.
///
/// A constant-key read such as `_G.string` is still caught here: the check is
/// deliberately blunt. Any live `_G`, `_ENV` or `getfenv` read yields the
/// environment as a value, and a `setfenv`, `load`, `loadstring` or
/// `dofile` call can install or run code with one. Every route can index the
/// environment with a name assembled at run time and select `debug`, so a
/// live mention disables deadness for the module. A mention inside a body the
/// reachability proof already marked dead cannot run and does not count.
fn environment_obtained(module: &Module, live: &[bool]) -> bool {
    let mut found = false;
    for function in &module.functions {
        if !live.get(function.id as usize).copied().unwrap_or(false) {
            continue;
        }
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            match e {
                Expr::Global(name)
                    if matches!(
                        name.as_str(),
                        "_G" | "_ENV" | "getfenv" | "setfenv" | "load" | "loadstring" | "dofile"
                    ) =>
                {
                    found = true;
                }
                Expr::Var(var)
                    if module
                        .vars
                        .get(*var as usize)
                        .is_some_and(|var| var.name == "_ENV") =>
                {
                    found = true;
                }
                _ => {}
            }
        });
    }
    found
}

/// Expression addresses of closure literals that nothing can call.
///
/// Positions only: the `debug` and environment guards are applied by
/// `dead_functions` once liveness is known.
fn unread_occurrences(module: &Module) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    unread_locals(module, &mut out);
    unread_fields(module, &mut out);
    out
}

/// Whether a body that can run names the `debug` library.
///
/// The name is either a free global or a literal string, which covers
/// `_G.debug`, `_ENV.debug`, `getfenv().debug` and a key built as a
/// literal. A name assembled at run time is not recognised here; obtaining it
/// needs a dynamic read, rebind or `load` of the environment, and
/// `environment_obtained` voids the proof for any body that can run and does
/// one of those. A mention in a body the reachability proof marked dead cannot
/// run and is ignored.
fn mentions_debug(module: &Module, live: &[bool]) -> bool {
    let mut found = false;
    for function in &module.functions {
        if !live.get(function.id as usize).copied().unwrap_or(false) {
            continue;
        }
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            match e {
                Expr::Global(name) if name == "debug" => found = true,
                Expr::Const(Literal::Str(s)) if s.as_slice() == b"debug".as_slice() => found = true,
                _ => {}
            }
        });
    }
    found
}

/// Every variable that some expression reads. A binding that is only written
/// has no reader, so a closure it holds can never be called.
fn read_vars(module: &Module) -> BTreeSet<VarId> {
    let mut out = BTreeSet::new();
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Var(var) = e {
                out.insert(*var);
            }
        });
    }
    out
}

/// Closure literals bound directly to a local that is never read.
fn unread_locals(module: &Module, out: &mut BTreeSet<usize>) {
    let referenced = read_vars(module);
    for function in &module.functions {
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for st in &block.stmts {
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    if referenced.contains(var) {
                        continue;
                    }
                    if let Some(value) = values.get(slot) {
                        if matches!(value, Expr::Closure(_)) {
                            out.insert(value as *const Expr as usize);
                        }
                    }
                }
            }
        });
    }
}

/// A local table whose construction prefix the module only reads by literal
/// key. The value of every field after the constructor and its prefix is kept
/// so an unread field can be traced to the closure it holds.
struct Candidate<'a> {
    final_values: BTreeMap<Key, &'a Expr>,
    store_counts: BTreeMap<Key, usize>,
}

/// Every use one table may see: literal reads, literal stores, and whether any
/// use could observe the table itself or a field by an unknown key.
#[derive(Default)]
struct Uses {
    reads: BTreeSet<Key>,
    stores: BTreeMap<Key, usize>,
    bad: bool,
}

/// Closure literals stored in a field no expression reads.
fn unread_fields(module: &Module, out: &mut BTreeSet<usize>) {
    let candidates = collect_candidates(module);
    if candidates.is_empty() {
        return;
    }
    let uses = collect_uses(module, &candidates);
    for (var, candidate) in &candidates {
        let Some(uses) = uses.get(var) else {
            continue;
        };
        if uses.bad || uses.stores != candidate.store_counts {
            continue;
        }
        for (key, value) in &candidate.final_values {
            if uses.reads.contains(key) {
                continue;
            }
            mark_unread_value(*value, out);
        }
    }
}

/// Record every closure literal that only the unread field can reach.
///
/// A nested constructor in an unread field is itself unobservable, so its
/// direct fields are unread as well. A closure passed to a call is not marked:
/// the call runs while the field value is built, and the callee may call it.
fn mark_unread_value(value: &Expr, out: &mut BTreeSet<usize>) {
    match value {
        Expr::Closure(_) => {
            out.insert(value as *const Expr as usize);
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => mark_unread_value(inner, out),
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        mark_unread_value(value, out)
                    }
                    TableEntry::Indexed { value, .. } => mark_unread_value(value, out),
                }
            }
        }
        _ => {}
    }
}

/// Local tables with a single constructor definition followed by a contiguous
/// run of literal field stores.
fn collect_candidates<'a>(module: &'a Module) -> BTreeMap<VarId, Candidate<'a>> {
    let writes = write_counts(module);
    let mut out: BTreeMap<VarId, Candidate<'a>> = BTreeMap::new();
    for function in &module.functions {
        if has_goto(&function.body) {
            continue;
        }
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for (index, st) in block.stmts.iter().enumerate() {
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    let Some(Expr::Table(entries)) = values.get(slot) else {
                        continue;
                    };
                    if out.contains_key(var) {
                        continue;
                    }
                    if writes.get(var).copied().unwrap_or(0) != 1 {
                        continue;
                    }
                    let Some(fields) = constructor_fields(entries) else {
                        continue;
                    };
                    let mut final_values: BTreeMap<Key, &'a Expr> = BTreeMap::new();
                    for (key, value) in fields {
                        final_values.insert(key, value);
                    }
                    let mut store_counts: BTreeMap<Key, usize> = BTreeMap::new();
                    for later in &block.stmts[index + 1..] {
                        let StmtKind::Assign { targets, values } = &later.kind else {
                            break;
                        };
                        let ([Place::Index { obj, key }], [value]) =
                            (targets.as_slice(), values.as_slice())
                        else {
                            break;
                        };
                        if !matches!(obj, Expr::Var(name) if name == var) {
                            break;
                        }
                        let Some(key) = key.as_const().and_then(key_of) else {
                            break;
                        };
                        // A store whose value names the table makes the table
                        // an observable value, so the prefix cannot start here.
                        if references(value, *var) {
                            break;
                        }
                        final_values.insert(key.clone(), value);
                        *store_counts.entry(key).or_default() += 1;
                    }
                    out.insert(*var, Candidate {
                        final_values,
                        store_counts,
                    });
                }
            }
        });
    }
    out
}

/// The fields of a constructor whose keys are all literal. A trailing
/// multi-value entry, a computed key, a nil or NaN key, and the positional
/// and keyed collision whose store order differs between dialects are
/// refused rather than guessed.
fn constructor_fields(entries: &[TableEntry]) -> Option<Vec<(Key, &Expr)>> {
    if matches!(
        entries.last(),
        Some(TableEntry::Value(
            Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg
        ))
    ) {
        return None;
    }
    let list = entries
        .iter()
        .filter(|entry| matches!(entry, TableEntry::Value(_)))
        .count() as i64;
    for entry in entries {
        if let TableEntry::Indexed { key, .. } = entry {
            if let Some(index) = key.as_const().and_then(integer_value) {
                if (1..=list).contains(&index) {
                    return None;
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut next = 1i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Named { name, value } => (Key::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => (key_of(key.as_const()?)?, value),
            TableEntry::Value(value) => {
                if matches!(value, Expr::Const(Literal::Nil)) {
                    return None;
                }
                let index = next;
                next = next.checked_add(1)?;
                (Key::Int(index), value)
            }
        };
        out.push((key, value));
    }
    Some(out)
}

fn integer_value(lit: &Literal) -> Option<i64> {
    match lit {
        Literal::Int(i) => Some(*i),
        Literal::Num(n) => baka_ir::num::float_to_int(*n),
        _ => None,
    }
}

/// How many times each binding is written in the whole module. A frozen table
/// needs exactly one write: its constructor.
fn write_counts(module: &Module) -> BTreeMap<VarId, usize> {
    fn note(out: &mut BTreeMap<VarId, usize>, var: VarId) {
        *out.entry(var).or_default() += 1;
    }
    fn walk(b: &Block, out: &mut BTreeMap<VarId, usize>) {
        for st in &b.stmts {
            match &st.kind {
                StmtKind::Local { vars, .. } => {
                    for var in vars {
                        note(out, *var);
                    }
                }
                StmtKind::Assign { targets, .. } => {
                    for target in targets {
                        if let Place::Var(var) = target {
                            note(out, *var);
                        }
                    }
                }
                StmtKind::Do(inner) => walk(inner, out),
                StmtKind::If { branches, else_block } => {
                    for (_, body) in branches {
                        walk(body, out);
                    }
                    if let Some(body) = else_block {
                        walk(body, out);
                    }
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => walk(body, out),
                StmtKind::NumericFor { var, body, .. } => {
                    note(out, *var);
                    walk(body, out);
                }
                StmtKind::GenericFor { vars, body, .. } => {
                    for var in vars {
                        note(out, *var);
                    }
                    walk(body, out);
                }
                _ => {}
            }
        }
    }
    let mut out = BTreeMap::new();
    for function in &module.functions {
        for param in &function.params {
            note(&mut out, *param);
        }
        walk(&function.body, &mut out);
    }
    out
}

fn has_goto(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |block| {
        for st in &block.stmts {
            if matches!(&st.kind, StmtKind::Goto(_) | StmtKind::Label(_)) {
                found = true;
            }
        }
    });
    found
}

/// Whether the expression names the binding anywhere outside a nested closure.
fn references(e: &Expr, var: VarId) -> bool {
    let mut found = false;
    baka_analysis::walk::each_expr(e, &mut |e| {
        if matches!(e, Expr::Var(read) if *read == var) {
            found = true;
        }
    });
    found
}

/// Classify every use of every candidate table in one pass over the module.
fn collect_uses(
    module: &Module,
    candidates: &BTreeMap<VarId, Candidate<'_>>,
) -> BTreeMap<VarId, Uses> {
    let mut uses: BTreeMap<VarId, Uses> = candidates
        .keys()
        .map(|var| (*var, Uses::default()))
        .collect();
    for function in &module.functions {
        scan_block(&function.body, candidates, &mut uses);
    }
    uses
}

fn scan_block(
    block: &Block,
    candidates: &BTreeMap<VarId, Candidate<'_>>,
    uses: &mut BTreeMap<VarId, Uses>,
) {
    for st in &block.stmts {
        scan_stmt(st, candidates, uses);
    }
}

fn scan_stmt(
    st: &Statement,
    candidates: &BTreeMap<VarId, Candidate<'_>>,
    uses: &mut BTreeMap<VarId, Uses>,
) {
    match &st.kind {
        StmtKind::Local { vars, values } => {
            for (slot, value) in values.iter().enumerate() {
                // The constructor is the definition, not a read of the table.
                if vars.get(slot).is_some_and(|var| candidates.contains_key(var)) {
                    continue;
                }
                scan_expr(value, candidates, uses);
            }
        }
        StmtKind::Assign { targets, values } => {
            for target in targets {
                match target {
                    Place::Var(var) => {
                        if candidates.contains_key(var) {
                            uses.get_mut(var).expect("candidate entry").bad = true;
                        }
                    }
                    Place::Index { obj, key } => {
                        if let Expr::Var(var) = obj {
                            if candidates.contains_key(var) {
                                match key.as_const().and_then(key_of) {
                                    Some(key) => {
                                        let entry =
                                            uses.get_mut(var).expect("candidate entry");
                                        *entry.stores.entry(key).or_default() += 1;
                                    }
                                    None => {
                                        uses.get_mut(var).expect("candidate entry").bad = true;
                                    }
                                }
                            } else {
                                scan_expr(obj, candidates, uses);
                            }
                        } else {
                            scan_expr(obj, candidates, uses);
                        }
                        scan_expr(key, candidates, uses);
                    }
                    Place::Global(_) => {}
                }
            }
            for value in values {
                scan_expr(value, candidates, uses);
            }
        }
        StmtKind::Expr(e) => scan_expr(e, candidates, uses),
        StmtKind::Do(inner) => scan_block(inner, candidates, uses),
        StmtKind::If { branches, else_block } => {
            for (cond, body) in branches {
                scan_expr(cond, candidates, uses);
                scan_block(body, candidates, uses);
            }
            if let Some(body) = else_block {
                scan_block(body, candidates, uses);
            }
        }
        StmtKind::While { cond, body } => {
            scan_expr(cond, candidates, uses);
            scan_block(body, candidates, uses);
        }
        StmtKind::Repeat { body, cond } => {
            scan_block(body, candidates, uses);
            scan_expr(cond, candidates, uses);
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            scan_expr(start, candidates, uses);
            scan_expr(limit, candidates, uses);
            if let Some(step) = step {
                scan_expr(step, candidates, uses);
            }
            scan_block(body, candidates, uses);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                scan_expr(e, candidates, uses);
            }
            scan_block(body, candidates, uses);
        }
        StmtKind::Return { values } => {
            for value in values {
                scan_expr(value, candidates, uses);
            }
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn scan_expr(
    e: &Expr,
    candidates: &BTreeMap<VarId, Candidate<'_>>,
    uses: &mut BTreeMap<VarId, Uses>,
) {
    match e {
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Var(var) => {
            if candidates.contains_key(var) {
                uses.get_mut(var).expect("candidate entry").bad = true;
            }
        }
        Expr::Index(obj, key) => {
            if let Expr::Var(var) = obj.as_ref() {
                if candidates.contains_key(var) {
                    match key.as_const().and_then(key_of) {
                        Some(key) => {
                            let entry = uses.get_mut(var).expect("candidate entry");
                            entry.reads.insert(key);
                        }
                        None => {
                            uses.get_mut(var).expect("candidate entry").bad = true;
                        }
                    }
                    scan_expr(key, candidates, uses);
                    return;
                }
            }
            scan_expr(obj, candidates, uses);
            scan_expr(key, candidates, uses);
        }
        Expr::Call { func, args } => {
            scan_expr(func, candidates, uses);
            for arg in args {
                scan_expr(arg, candidates, uses);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_expr(obj, candidates, uses);
            for arg in args {
                scan_expr(arg, candidates, uses);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_expr(value, candidates, uses)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, candidates, uses);
                        scan_expr(value, candidates, uses);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, candidates, uses);
            scan_expr(rhs, candidates, uses);
        }
        Expr::Unary { op: UnOp::Len, operand } => {
            if let Expr::Var(var) = operand.as_ref() {
                if candidates.contains_key(var) {
                    return;
                }
            }
            scan_expr(operand, candidates, uses);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, candidates, uses),
        Expr::FastPow { base, .. } => scan_expr(base, candidates, uses),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_expr(inner, candidates, uses),
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_expr(cond, candidates, uses);
            scan_expr(then_body, candidates, uses);
            scan_expr(else_body, candidates, uses);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_expr(inner, candidates, uses);
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use baka_ir::lower_chunk;
    use baka_parser::parse;

    fn module(src: &str) -> Module {
        let chunk = parse(src).expect("parse");
        lower_chunk(&chunk).expect("lower")
    }

    fn dead(src: &str) -> usize {
        dead_functions(&module(src)).len()
    }

    #[test]
    fn an_unread_field_closure_is_dead() {
        assert_eq!(
            dead(
                r#"local ops = {
                     [1] = function(v) return v + 1 end,
                     dead = function() return _G end,
                   }
                   print(ops[1])"#
            ),
            1
        );
    }

    #[test]
    fn an_unread_local_closure_is_dead() {
        assert_eq!(
            dead(r#"local dead = function() return _G end
                   print(1)"#),
            1
        );
    }

    #[test]
    fn an_escaped_table_keeps_its_fields_live() {
        assert_eq!(
            dead(
                r#"local ops = {
                     dead = function() return _G end,
                   }
                   print(ops)"#
            ),
            0
        );
    }

    #[test]
    fn a_dynamic_key_keeps_every_field_live() {
        assert_eq!(
            dead(
                r#"local ops = {
                     dead = function() return _G end,
                   }
                   local key = "dead"
                   print(ops[key])"#
            ),
            0
        );
    }

    #[test]
    fn a_live_environment_read_keeps_every_field_live() {
        // A dynamically indexed environment can select `debug`, and the
        // sandbox cannot model `debug.getlocal`. A live `_G` read therefore
        // voids the proof for the whole module.
        assert_eq!(
            dead(
                r#"local ops = {
                     k = 1,
                     dead = function() return 1 end,
                   }
                   print(ops.k, _G)"#
            ),
            0
        );
    }

    #[test]
    fn a_live_loader_keeps_every_field_live() {
        // A loaded chunk runs with the same environment and can read a binding
        // through `debug.getlocal`, so a live loader voids the proof even when
        // every name in the module itself is harmless.
        assert_eq!(
            dead(
                r#"local f = function() return 1 end
                   local g = loadstring
                   print(g("return 1"))"#
            ),
            0
        );
    }

    #[test]
    fn a_read_local_closure_stays_live() {
        assert_eq!(
            dead(r#"local f = function() return _G end
                   print(f)"#),
            0
        );
    }

    #[test]
    fn naming_debug_refuses_every_position() {
        assert_eq!(
            dead(
                r#"local ops = {
                     dead = function() return _G end,
                     k = 1,
                   }
                   local d = debug
                   print(ops.k)"#
            ),
            0
        );
        assert_eq!(
            dead(
                r#"local f = function() return _G end
                   local d = debug
                   print(1)"#
            ),
            0
        );
    }
}
