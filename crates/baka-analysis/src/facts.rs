//! Whole-program binding facts used by naming, inlining, dead-code removal and
//! constant propagation.
//!
//! The counts are deliberately conservative: a binding captured by a closure
//! is never treated as a constant by later passes unless the analysis can
//! prove the closure cannot run before every use.

use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default)]
pub struct VarFacts {
    pub defs: u32,
    pub reads: u32,
    pub is_param: bool,
    pub captured: bool,
    pub captured_write: bool,
    pub assigned_in_loop: bool,
    pub assigned_conditionally: bool,
    pub assigned_from_call: bool,
}

impl VarFacts {
    /// A single-assignment local that no closure can mutate is safe to replace
    /// with its defining expression when that expression is pure.
    pub fn is_single_assignment(&self) -> bool {
        self.defs <= 1 && !self.captured_write && !self.captured
    }
}

#[derive(Clone, Debug)]
pub struct CallSite {
    pub target: CallTarget,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallTarget {
    Local(VarId),
    Global(String),
    Method(String),
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct FuncFacts {
    pub calls: Vec<CallSite>,
    pub direct_calls: BTreeSet<FuncId>,
    pub callers: BTreeSet<FuncId>,
    pub statement_count: u32,
    pub expression_count: u32,
    pub max_depth: u32,
    pub loop_count: u32,
    pub branch_count: u32,
    pub returns: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ModuleFacts {
    pub vars: Vec<VarFacts>,
    pub funcs: Vec<FuncFacts>,
    /// Local variable initialised with a closure literal.
    pub closure_of_var: BTreeMap<VarId, FuncId>,
    /// Local table whose literal-key fields hold closure literals and can
    /// never be rewritten after construction. The field list keeps one entry
    /// per key, the last constructor or store wins.
    pub table_fields: BTreeMap<VarId, Vec<(Literal, FuncId)>>,
    /// Functions only referenced through a closure literal, never by name.
    pub anonymous_functions: BTreeSet<FuncId>,
    pub has_dynamic_code: bool,
}

impl ModuleFacts {
    /// The closure literal stored in a proven stable table field.
    pub fn field_closure(&self, table: VarId, key: &Literal) -> Option<FuncId> {
        self.table_fields
            .get(&table)?
            .iter()
            .find_map(|(stored, fid)| same_key(stored, key).then_some(*fid))
    }
}

/// Functions reachable through closure literals from the main chunk.
fn reachable_functions(module: &Module) -> BTreeSet<FuncId> {
    let mut seen: BTreeSet<FuncId> = BTreeSet::new();
    let mut stack = vec![module.main];
    while let Some(fid) = stack.pop() {
        if !seen.insert(fid) {
            continue;
        }
        let Some(function) = module.functions.get(fid as usize) else {
            continue;
        };
        crate::walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Closure(inner) = e {
                let inner: FuncId = *inner;
                if !seen.contains(&inner) {
                    stack.push(inner);
                }
            }
        });
    }
    seen
}

pub fn collect(module: &Module) -> ModuleFacts {
    let mut f = ModuleFacts {
        vars: vec![VarFacts::default(); module.vars.len()],
        funcs: vec![FuncFacts::default(); module.functions.len()],
        ..Default::default()
    };
    for var in &module.vars {
        f.vars[var.id as usize].is_param = var.is_param;
    }
    // Upvalues are capture reads by definition, but only while the capturing
    // function is reachable from the main chunk. A closure that was removed by
    // dead-code elimination must not keep its captures alive.
    let reachable = reachable_functions(module);
    for function in &module.functions {
        if !reachable.contains(&function.id) {
            continue;
        }
        for up in &function.upvalues {
            if let Some(v) = f.vars.get_mut(*up as usize) {
                v.captured = true;
            }
        }
    }
    // Pre-pass: local name -> closure literal, so forward references resolve.
    for function in &module.functions {
        scan_closures(&function.body, &mut f);
    }
    collect_table_closure_aliases(module, &mut f);
    for function in &module.functions {
        let mut ctx = Ctx {
            module,
            facts: &mut f,
            func: function.id,
            loop_depth: 0,
            cond_depth: 0,
            depth: 0,
        };
        for p in &function.params {
            ctx.def(*p, false, false);
        }
        ctx.block(&function.body);
    }
    // A closure-of-var fact is only meaningful when the binding has a single
    // definition in the whole program. A reassigned variable may hold a
    // different closure at different calls, so folding every call through the
    // last definition would rewrite an earlier call to the wrong body.
    f.closure_of_var.retain(|v, _| {
        let vf = &f.vars[*v as usize];
        vf.defs == 1 && !vf.is_param
    });
    // A direct call is only meaningful once every closure binding is known.
    let mut edges: Vec<(FuncId, FuncId)> = Vec::new();
    for function in &module.functions {
        for call in &f.funcs[function.id as usize].calls {
            if let CallTarget::Local(v) = call.target {
                if let Some(target) = f.closure_of_var.get(&v) {
                    edges.push((function.id, *target));
                }
            }
        }
    }
    for (from, to) in edges {
        f.funcs[from as usize].direct_calls.insert(to);
        f.funcs[to as usize].callers.insert(from);
    }
    f
}

/// Resolve closure calls and `local f = t.field` aliases through a stable
/// local table.
///
/// A table is frozen when the whole module only ever reads it with literal
/// keys and its fields are installed by the constructor or by the consecutive
/// single-target stores directly after the declaration. No other statement can
/// run before that prefix ends, so every later read names the stored closure.
/// The fact feeds `closure_of_var` for aliases and `table_fields` for direct
/// `t.field(args)` calls.
///
/// Preconditions, checked before a table is frozen:
///   * `t` is never captured, so no closure can mutate its fields and only
///     the function that declares it can name it;
///   * `t` has exactly one definition, a table constructor;
///   * every constructor key is a literal and a positional field does not
///     collide with a keyed field, whose store order differs by dialect;
///   * a field store is a single-target `t[literal] = value` statement in the
///     prefix directly after the declaration, and its value cannot reach `t`;
///   * every other use of `t` is a literal-key index read;
///   * no goto or label can jump over the store prefix;
///   * a recorded field is a closure literal in the constructor or prefix.
fn collect_table_closure_aliases(module: &Module, f: &mut ModuleFacts) {
    let defs = collect_defs(module);
    let mut stable: BTreeMap<VarId, Vec<(Literal, FuncId)>> = BTreeMap::new();
    for function in &module.functions {
        if has_goto(&function.body) {
            continue;
        }
        crate::walk::each_block(&function.body, &mut |block| {
            for (index, st) in block.stmts.iter().enumerate() {
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    if stable.contains_key(var) || f.vars[*var as usize].captured {
                        continue;
                    }
                    if defs.get(var).is_none_or(|writes| writes.len() != 1) {
                        continue;
                    }
                    let Some(Expr::Table(entries)) = values.get(slot) else {
                        continue;
                    };
                    let Some(mut fields) = constructor_fields(entries) else {
                        continue;
                    };
                    let mut allowed: BTreeSet<u32> = BTreeSet::new();
                    for later in &block.stmts[index + 1..] {
                        let StmtKind::Assign { targets, values } = &later.kind else {
                            break;
                        };
                        let ([Place::Index { obj, key }], [value]) =
                            (targets.as_slice(), values.as_slice())
                        else {
                            break;
                        };
                        if !matches!(obj, Expr::Var(target) if target == var) {
                            break;
                        }
                        let Some(key) = key.as_literal() else {
                            break;
                        };
                        if key_of(&key).is_none() || mentions_var(value, *var) {
                            break;
                        }
                        let fid = match value {
                            Expr::Closure(fid) => Some(*fid),
                            _ => None,
                        };
                        set_field(&mut fields, key, fid);
                        allowed.insert(later.span.start);
                    }
                    let closures: Vec<(Literal, FuncId)> = fields
                        .into_iter()
                        .filter_map(|(key, fid)| fid.map(|fid| (key, fid)))
                        .collect();
                    if closures.is_empty() {
                        continue;
                    }
                    // A captured table is rejected above, so no other
                    // function can name this variable. The declaring
                    // function is the only body the check has to walk.
                    if stable_block(&function.body, *var, &allowed) {
                        stable.insert(*var, closures);
                    }
                }
            }
        });
    }
    if stable.is_empty() {
        return;
    }
    f.table_fields = stable.clone();
    for function in &module.functions {
        scan_alias_block(&function.body, &stable, f);
    }
}

pub(crate) fn has_goto(block: &Block) -> bool {
    let mut found = false;
    crate::walk::each_block(block, &mut |inner| {
        if inner
            .stmts
            .iter()
            .any(|st| matches!(st.kind, StmtKind::Goto(_) | StmtKind::Label(_)))
        {
            found = true;
        }
    });
    found
}

pub(crate) fn mentions_var(expr: &Expr, var: VarId) -> bool {
    let mut found = false;
    crate::walk::each_expr(expr, &mut |e| {
        if matches!(e, Expr::Var(v) if *v == var) {
            found = true;
        }
    });
    found
}

/// Literal-key fields of a table constructor in source order. A positional
/// field gets its list key. A computed key or an expanding positional tail
/// refuses the constructor: the fields would depend on runtime values.
fn constructor_fields(entries: &[TableEntry]) -> Option<Vec<(Literal, Option<FuncId>)>> {
    // A trailing call or vararg expands to an unknown number of fields.
    if matches!(
        entries.last(),
        Some(TableEntry::Value(
            Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg
        ))
    ) {
        return None;
    }
    // `{ 10, [1] = 20 }` stores 20 in Luau and 10 in PUC Lua, because Lua
    // flushes the buffered list after the keyed field. Refuse the collision.
    let list = entries
        .iter()
        .filter(|entry| matches!(entry, TableEntry::Value(_)))
        .count() as i64;
    for entry in entries {
        if let TableEntry::Indexed { key, .. } = entry {
            if let Some(index) = key.as_literal().as_ref().and_then(integer_key) {
                if (1..=list).contains(&index) {
                    return None;
                }
            }
        }
    }
    let mut fields: Vec<(Literal, Option<FuncId>)> = Vec::new();
    let mut next = 1i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Named { name, value } => (Literal::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => (key.as_literal()?, value),
            TableEntry::Value(value) => {
                let index = next;
                next = next.checked_add(1)?;
                (Literal::Int(index), value)
            }
        };
        key_of(&key)?;
        let fid = match value {
            Expr::Closure(fid) => Some(*fid),
            _ => None,
        };
        set_field(&mut fields, key, fid);
    }
    Some(fields)
}

fn integer_key(literal: &Literal) -> Option<i64> {
    match literal {
        Literal::Int(i) => Some(*i),
        Literal::Num(n) => baka_ir::num::float_to_int(*n),
        _ => None,
    }
}

fn set_field(fields: &mut Vec<(Literal, Option<FuncId>)>, key: Literal, fid: Option<FuncId>) {
    if let Some(slot) = fields
        .iter_mut()
        .find(|(stored, _)| same_key(stored, &key))
    {
        slot.1 = fid;
    } else {
        fields.push((key, fid));
    }
}

fn same_key(a: &Literal, b: &Literal) -> bool {
    match (key_of(a), key_of(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn collect_defs(module: &Module) -> BTreeMap<VarId, Vec<Option<Expr>>> {
    let mut defs: BTreeMap<VarId, Vec<Option<Expr>>> = BTreeMap::new();
    for function in &module.functions {
        for param in &function.params {
            defs.entry(*param).or_default().push(None);
        }
        collect_defs_block(&function.body, &mut defs);
    }
    defs
}

fn collect_defs_block(block: &Block, defs: &mut BTreeMap<VarId, Vec<Option<Expr>>>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, var) in vars.iter().enumerate() {
                    defs.entry(*var).or_default().push(values.get(index).cloned());
                }
            }
            StmtKind::Assign { targets, values } => {
                for (index, target) in targets.iter().enumerate() {
                    if let Place::Var(var) = target {
                        defs.entry(*var).or_default().push(values.get(index).cloned());
                    }
                }
            }
            StmtKind::Do(inner) => collect_defs_block(inner, defs),
            StmtKind::If { branches, else_block } => {
                for (_, branch) in branches {
                    collect_defs_block(branch, defs);
                }
                if let Some(inner) = else_block {
                    collect_defs_block(inner, defs);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_defs_block(body, defs)
            }
            StmtKind::NumericFor { var, body, .. } => {
                defs.entry(*var).or_default().push(None);
                collect_defs_block(body, defs);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                for var in vars {
                    defs.entry(*var).or_default().push(None);
                }
                collect_defs_block(body, defs);
            }
            _ => {}
        }
    }
}

/// Every use of the table is a literal-key read and the only writes are the
/// proven construction stores. `allowed` holds the start offset of those
/// single-target store statements.
fn stable_block(block: &Block, table: VarId, allowed: &BTreeSet<u32>) -> bool {
    block.stmts.iter().all(|st| match &st.kind {
        StmtKind::Local { values, .. } => values.iter().all(|e| stable_expr(e, table)),
        StmtKind::Assign { targets, values } => {
            // A construction store installs a field of the frozen table; any
            // other direct write is a later mutation. A write through a
            // nested value is fine: the field this analysis reads holds a
            // closure, not that subtable.
            targets.iter().all(|target| match target {
                Place::Index { obj: Expr::Var(v), .. }
                    if *v == table && allowed.contains(&st.span.start) =>
                {
                    true
                }
                Place::Index { obj, key } => {
                    !matches!(obj, Expr::Var(v) if *v == table)
                        && stable_expr(obj, table)
                        && stable_expr(key, table)
                }
                _ => true,
            }) && values.iter().all(|e| stable_expr(e, table))
        }
        StmtKind::Expr(e) => stable_expr(e, table),
        StmtKind::Do(inner) => stable_block(inner, table, allowed),
        StmtKind::If { branches, else_block } => {
            branches
                .iter()
                .all(|(cond, inner)| stable_expr(cond, table) && stable_block(inner, table, allowed))
                && else_block
                    .as_ref()
                    .map(|inner| stable_block(inner, table, allowed))
                    .unwrap_or(true)
        }
        StmtKind::While { cond, body } => {
            stable_expr(cond, table) && stable_block(body, table, allowed)
        }
        StmtKind::Repeat { body, cond } => {
            stable_block(body, table, allowed) && stable_expr(cond, table)
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            stable_expr(start, table)
                && stable_expr(limit, table)
                && step.as_ref().map(|e| stable_expr(e, table)).unwrap_or(true)
                && stable_block(body, table, allowed)
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            exprs.iter().all(|e| stable_expr(e, table)) && stable_block(body, table, allowed)
        }
        StmtKind::Return { values } => values.iter().all(|e| stable_expr(e, table)),
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => true,
    })
}

fn stable_expr(e: &Expr, table: VarId) -> bool {
    match e {
        Expr::Const(_) | Expr::Global(_) | Expr::Vararg | Expr::Closure(_) => true,
        // The table value itself may only appear as the base of a literal-key
        // read. Any other occurrence lets it escape or be indexed dynamically.
        Expr::Var(v) => *v != table,
        Expr::Index(obj, key) => {
            if matches!(obj.as_ref(), Expr::Var(v) if *v == table) {
                return matches!(key.as_ref(), Expr::Const(_));
            }
            stable_expr(obj, table) && stable_expr(key, table)
        }
        Expr::Call { func, args } => {
            stable_expr(func, table) && args.iter().all(|a| stable_expr(a, table))
        }
        Expr::MethodCall { obj, args, .. } => {
            stable_expr(obj, table) && args.iter().all(|a| stable_expr(a, table))
        }
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(value) => stable_expr(value, table),
            TableEntry::Named { value, .. } => stable_expr(value, table),
            TableEntry::Indexed { key, value } => {
                stable_expr(key, table) && stable_expr(value, table)
            }
        }),
        Expr::Binary { lhs, rhs, .. } => stable_expr(lhs, table) && stable_expr(rhs, table),
        Expr::FastPow { base, .. } => stable_expr(base, table),
        Expr::Unary { operand, .. } => stable_expr(operand, table),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => stable_expr(inner, table),
        Expr::IfExpr { cond, then_body, else_body } => {
            stable_expr(cond, table) && stable_expr(then_body, table) && stable_expr(else_body, table)
        }
        Expr::Interp(parts) => parts.iter().all(|part| match part {
            InterpPartIr::Str(_) => true,
            InterpPartIr::Expr(inner) => stable_expr(inner, table),
        }),
    }
}

fn scan_alias_block(
    block: &Block,
    tables: &BTreeMap<VarId, Vec<(Literal, FuncId)>>,
    facts: &mut ModuleFacts,
) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, var) in vars.iter().enumerate() {
                    if let Some(value) = values.get(index) {
                        if let Some(fid) = alias_target(value, tables) {
                            facts.closure_of_var.entry(*var).or_insert(fid);
                        }
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for (index, target) in targets.iter().enumerate() {
                    if let (Place::Var(var), Some(value)) = (target, values.get(index)) {
                        if let Some(fid) = alias_target(value, tables) {
                            facts.closure_of_var.entry(*var).or_insert(fid);
                        }
                    }
                }
            }
            StmtKind::Do(inner) => scan_alias_block(inner, tables, facts),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    scan_alias_block(inner, tables, facts);
                }
                if let Some(inner) = else_block {
                    scan_alias_block(inner, tables, facts);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                scan_alias_block(body, tables, facts)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                scan_alias_block(body, tables, facts)
            }
            _ => {}
        }
    }
}

/// `t.field` where `t` is a stable table and the field holds a closure
/// literal.
fn alias_target(value: &Expr, tables: &BTreeMap<VarId, Vec<(Literal, FuncId)>>) -> Option<FuncId> {
    let Expr::Index(obj, key) = value else {
        return None;
    };
    let Expr::Var(root) = obj.as_ref() else {
        return None;
    };
    let Expr::Const(read_key) = key.as_ref() else {
        return None;
    };
    tables
        .get(root)?
        .iter()
        .find_map(|(stored, fid)| same_key(stored, read_key).then_some(*fid))
}

#[derive(PartialEq, Eq)]
enum Key {
    Bool(bool),
    Int(i64),
    Num(u64),
    Str(Vec<u8>),
}

fn key_of(literal: &Literal) -> Option<Key> {
    match literal {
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

fn scan_closures(block: &Block, f: &mut ModuleFacts) {
    for st in &block.stmts {
        if let StmtKind::Local { vars, values } = &st.kind {
            for (i, v) in vars.iter().enumerate() {
                if let Some(Expr::Closure(fid)) = values.get(i) {
                    f.closure_of_var.insert(*v, *fid);
                }
                if let Some(Expr::Truncate(inner)) = values.get(i) {
                    if let Expr::Closure(fid) = inner.as_ref() {
                        f.closure_of_var.insert(*v, *fid);
                    }
                }
            }
        }
        if let StmtKind::Assign { targets, values } = &st.kind {
            for (i, t) in targets.iter().enumerate() {
                if let (Place::Var(v), Some(Expr::Closure(fid))) = (t, values.get(i)) {
                    f.closure_of_var.insert(*v, *fid);
                }
            }
        }
        match &st.kind {
            StmtKind::Do(b) => scan_closures(b, f),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    scan_closures(b, f);
                }
                if let Some(b) = else_block {
                    scan_closures(b, f);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => scan_closures(body, f),
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                scan_closures(body, f)
            }
            _ => {}
        }
    }
}

struct Ctx<'a> {
    module: &'a Module,
    facts: &'a mut ModuleFacts,
    func: FuncId,
    loop_depth: u32,
    cond_depth: u32,
    depth: u32,
}

impl<'a> Ctx<'a> {
    fn def(&mut self, v: VarId, conditional: bool, from_call: bool) {
        let owner = self.module.vars[v as usize].func;
        let base = &mut self.facts.vars[v as usize];
        base.defs = base.defs.saturating_add(1);
        if owner != self.func {
            base.captured_write = true;
            return;
        }
        if self.loop_depth > 0 {
            base.assigned_in_loop = true;
        }
        if conditional || self.loop_depth > 0 || self.cond_depth > 0 {
            base.assigned_conditionally = true;
        }
        if from_call {
            base.assigned_from_call = true;
        }
    }

    fn read(&mut self, v: VarId) {
        self.facts.vars[v as usize].reads = self.facts.vars[v as usize].reads.saturating_add(1);
    }

    fn expr(&mut self, e: &Expr) {
        let ff = &mut self.facts.funcs[self.func as usize];
        ff.expression_count = ff.expression_count.saturating_add(1);
        match e {
            Expr::Var(v) => self.read(*v),
            Expr::Global(g) => {
                if matches!(
                    g.as_str(),
                    "load" | "loadstring" | "loadfile" | "dofile" | "getfenv" | "setfenv" | "newproxy"
                ) {
                    self.facts.has_dynamic_code = true;
                }
            }
            Expr::Closure(fid) => {
                self.facts.funcs[*fid as usize].callers.insert(self.func);
            }
            Expr::Index(obj, key) => {
                self.expr(obj);
                self.expr(key);
            }
            Expr::Call { func, args } => {
                let target = match func.as_ref() {
                    Expr::Var(v) => CallTarget::Local(*v),
                    Expr::Global(g) => CallTarget::Global(g.clone()),
                    _ => CallTarget::Unknown,
                };
                self.facts.funcs[self.func as usize].calls.push(CallSite { target, line: 0 });
                self.expr(func);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::MethodCall { obj, method, args } => {
                self.facts.funcs[self.func as usize].calls.push(CallSite {
                    target: CallTarget::Method(String::from_utf8_lossy(method).into_owned()),
                    line: 0,
                });
                self.expr(obj);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) => self.expr(v),
                        TableEntry::Named { value, .. } => self.expr(value),
                        TableEntry::Indexed { key, value } => {
                            self.expr(key);
                            self.expr(value);
                        }
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::FastPow { base, .. } => self.expr(base),
            Expr::Unary { operand, .. } => self.expr(operand),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => self.expr(inner),
            Expr::IfExpr { cond, then_body, else_body } => {
                self.expr(cond);
                self.expr(then_body);
                self.expr(else_body);
            }
            Expr::Interp(parts) => {
                for part in parts {
                    if let InterpPartIr::Expr(x) = part {
                        self.expr(x);
                    }
                }
            }
            Expr::Const(_) | Expr::Vararg => {}
        }
    }

    fn block(&mut self, b: &Block) {
        self.depth += 1;
        let d = self.depth;
        let ff = &mut self.facts.funcs[self.func as usize];
        ff.max_depth = ff.max_depth.max(d);
        for st in &b.stmts {
            self.stmt(st);
        }
        self.depth -= 1;
    }

    fn stmt(&mut self, st: &Statement) {
        let ff = &mut self.facts.funcs[self.func as usize];
        ff.statement_count = ff.statement_count.saturating_add(1);
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for v in values {
                    self.expr(v);
                }
                for (i, var) in vars.iter().enumerate() {
                    let from_call = values.get(i).map(|e| e.is_call()).unwrap_or(false);
                    self.def(*var, false, from_call);
                }
            }
            StmtKind::Assign { targets, values } => {
                for e in values {
                    self.expr(e);
                }
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        self.expr(obj);
                        self.expr(key);
                    }
                }
                for (i, t) in targets.iter().enumerate() {
                    if let Place::Var(v) = t {
                        let from_call = values.get(i).map(|e| e.is_call()).unwrap_or(false);
                        self.def(*v, false, from_call);
                    }
                }
            }
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Do(b) => self.block(b),
            StmtKind::If { branches, else_block } => {
                self.facts.funcs[self.func as usize].branch_count += branches.len() as u32;
                for (cond, b) in branches {
                    self.expr(cond);
                    self.cond_depth += 1;
                    self.block(b);
                    self.cond_depth -= 1;
                }
                if let Some(b) = else_block {
                    self.cond_depth += 1;
                    self.block(b);
                    self.cond_depth -= 1;
                }
            }
            StmtKind::While { cond, body } => {
                self.facts.funcs[self.func as usize].loop_count += 1;
                self.expr(cond);
                self.loop_depth += 1;
                self.cond_depth += 1;
                self.block(body);
                self.cond_depth -= 1;
                self.loop_depth -= 1;
            }
            StmtKind::Repeat { body, cond } => {
                self.facts.funcs[self.func as usize].loop_count += 1;
                self.loop_depth += 1;
                self.cond_depth += 1;
                self.block(body);
                self.cond_depth -= 1;
                self.loop_depth -= 1;
                self.expr(cond);
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                self.facts.funcs[self.func as usize].loop_count += 1;
                self.expr(start);
                self.expr(limit);
                if let Some(s) = step {
                    self.expr(s);
                }
                self.loop_depth += 1;
                self.def(*var, false, false);
                self.facts.vars[*var as usize].assigned_in_loop = true;
                self.block(body);
                self.loop_depth -= 1;
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                self.facts.funcs[self.func as usize].loop_count += 1;
                for e in exprs {
                    self.expr(e);
                }
                self.loop_depth += 1;
                for v in vars {
                    self.def(*v, false, false);
                    self.facts.vars[*v as usize].assigned_in_loop = true;
                }
                self.block(body);
                self.loop_depth -= 1;
            }
            StmtKind::Return { values } => {
                self.facts.funcs[self.func as usize].returns += 1;
                for e in values {
                    self.expr(e);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => {}
        }
    }
}
