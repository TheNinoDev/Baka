//! Closed-prefix evaluation.
//!
//! An obfuscated script usually starts with a deterministic computation - decode
//! a string, build a table, run a small bytecode interpreter - and only then
//! touches the host: it loads the payload, reads `game` or prints. Whole-program
//! evaluation cannot replace such a chunk because its tail is runtime-dependent,
//! and a call-folding pass cannot see a loop written directly in the main chunk.
//!
//! This pass executes the longest *prefix* of the main chunk that is provably
//! closed and deterministic in the sandbox, then replaces it with the literal
//! values its live locals held at the boundary. The rewrite keeps what the
//! removed statements could observe:
//!
//! * printed lines are replayed as literal `print` calls, in order, before the
//!   reconstructed locals;
//! * a live table is rebuilt from its final contents, but only when it is fully
//!   literal and no two live variables share one table (identity is preserved by
//!   emitting one constructor per distinct table);
//! * a live variable that aliases a pristine library path (`local S = string`)
//!   is rebuilt from that path rather than from its runtime value.
//!
//! Anything a prefix could do outside its own locals (a global or library
//! write, an unknown global, a `setmetatable`, a non-`ipairs` iteration, a
//! nondeterministic member) ends the prefix before the statement that does it.
//! The statement is never executed speculatively, and a run that errors, times
//! out, reports an unsupported feature or depends on simulation refuses the
//! rewrite. This is a witness for one region, not a proof of the whole program:
//! the normal differential verification still checks the result.

use crate::evalcalls::{ABORT_GLOBALS, ALLOWED_GLOBALS};
use crate::library::{collect_definitions, path_with, LibraryKnowledge};
use baka_ir::*;
use baka_parser::BinOp;
use baka_runtime::{LuaKey, RunStatus, RuntimeConfig, Table, TraceLevel, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_STEPS: u64 = 2_000_000;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_LINES: usize = 512;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_CLOSURE_DEPTH: u32 = 12;

#[derive(Default)]
pub struct PrefixStats {
    pub prefixes: u64,
}

pub fn run(module: &mut Module, allow: bool) -> PrefixStats {
    let mut stats = PrefixStats::default();
    if !allow {
        return stats;
    }
    let main = module.main as usize;
    let stmts = module.functions[main].body.stmts.clone();
    if stmts.is_empty() {
        return stats;
    }
    let libs = LibraryKnowledge::analyze(module);
    let defs = collect_definitions(module);
    // A `pairs` loop may run inside a prefix only when its fold is proven
    // order-independent. The proof is the same one whole-program evaluation
    // uses: a recognised accumulator shape over a subject that never escapes.
    // The runtime Int certificate is checked after the probe executes.
    let captured = crate::reduction::captured(module);
    let sanctioned = sanctioned_reductions(module, &defs, &captured);

    // Longest syntactically closed prefix. Nested scopes are cloned, so the
    // scope left over is exactly the set of top-level locals the suffix can see.
    let mut check = Check {
        module,
        libs: &libs,
        defs: &defs,
        captured: &captured,
        sanctioned: &sanctioned,
        executed: BTreeSet::new(),
        visited: BTreeSet::new(),
        dispatch_tables: BTreeSet::new(),
    };
    let mut declared = BTreeSet::new();
    let mut len = 0usize;
    for st in &stmts {
        if !check.stmt_ok(st, &mut declared, 0) {
            break;
        }
        len += 1;
    }
    let executed = std::mem::take(&mut check.executed);
    drop(check);
    if len == 0 {
        return stats;
    }
    let prefix = &stmts[..len];
    if !prefix.iter().any(statement_computes) {
        return stats;
    }

    // A label in the removed prefix would dangle for a suffix jump, and a
    // prefix jump into the suffix cannot be executed by the probe. Both cross
    // the replacement boundary, so keep the whole chunk.
    if jumps_cross_boundary(prefix, &stmts[len..]) {
        return stats;
    }

    let live = live_after(&stmts[len..], module, &declared);
    // A live value that is directly a closure can never be rebuilt from
    // literals. Refusing before the sandbox run keeps a repeated fixpoint round
    // from re-executing the same prefix.
    for v in &live {
        if let Some(writes) = defs.get(v) {
            if writes.len() == 1 {
                if let Some(Some(value)) = writes.first() {
                    if contains_closure(value) {
                        return stats;
                    }
                }
            }
        }
    }

    let span = module.functions[main].span;
    let mut body: Vec<Statement> = prefix.to_vec();
    if !live.is_empty() {
        body.push(Statement::new(
            StmtKind::Return {
                values: live.iter().map(|v| Expr::Var(*v)).collect(),
            },
            span,
        ));
    }
    let mut probe = module.clone();
    probe.functions[main].body = Block::new(body);
    let config = RuntimeConfig {
        max_steps: MAX_STEPS,
        trace: TraceLevel::Off,
        capture_output: true,
        print_limit: MAX_OUTPUT_LINES,
        roblox: false,
        watch: executed.iter().copied().collect(),
        // A live local derived from an object rendering would be replayed as
        // unstable literal text. Refuse the run instead of observing an
        // address, even when the text is only used indirectly.
        stable_strings: true,
        ..Default::default()
    };
    let result = baka_runtime::execute_module(&probe, "", &config);
    if result.status != RunStatus::Completed
        || !result.unsupported.is_empty()
        || !result.simulated.is_empty()
    {
        return stats;
    }
    // Every sanctioned reduction the prefix ran must still carry a runtime
    // certificate: an integer accumulator, or a Luau sum whose every observed
    // value was an exact non-negative integer and never decreased.
    if !executed.iter().all(|accumulator| {
        sanctioned.get(accumulator).is_some_and(|op| {
            crate::reduction::certified_value(
                result.watched.get(accumulator),
                *op,
                *accumulator,
                &result.watched_monotone,
            )
        })
    }) {
        return stats;
    }
    if result.returns.len() != live.len() {
        return stats;
    }
    let output = match crate::program::replayable_output(&result.output) {
        Some(lines) => lines,
        None => return stats,
    };
    let output_bytes: usize = output.iter().map(|line| line.len()).sum();
    if output.len() > MAX_OUTPUT_LINES || output_bytes > MAX_OUTPUT_BYTES {
        return stats;
    }
    // Do not replace a compact loop with one print statement per line. Replay
    // is for programs whose structure is larger than their observable output.
    if output.len() > crate::program::expression_count(module) {
        return stats;
    }

    // Two live variables that share one table would be split into two distinct
    // constructors. Identity is observable (`==`, `rawequal`), so refuse. The
    // same set catches a shared or cyclic subtable inside a serialised value.
    let mut seen_tables: BTreeSet<usize> = BTreeSet::new();
    let mut bytes = output_bytes;
    let mut values = Vec::with_capacity(live.len());
    for (index, v) in live.iter().enumerate() {
        if let Some(path) = libs.aliases.get(v) {
            values.push(path_expr(path));
            continue;
        }
        let Some(value) = result.returns.get(index) else {
            return stats;
        };
        let Some(expr) = value_expr(value, &mut seen_tables, &mut bytes) else {
            return stats;
        };
        values.push(expr);
    }

    // A single declaration cannot introduce two locals with the same name; the
    // printer would shadow one and the suffix could read the wrong cell.
    let mut names = BTreeSet::new();
    for v in &live {
        if !names.insert(module.vars[*v as usize].name.clone()) {
            return stats;
        }
    }

    let mut replacement = Vec::with_capacity(output.len() + 1);
    for line in &output {
        replacement.push(Statement::new(
            StmtKind::Expr(Expr::Call {
                func: Box::new(Expr::Global("print".into())),
                args: vec![Expr::Const(Literal::Str(line.to_vec()))],
            }),
            span,
        ));
    }
    if !live.is_empty() {
        replacement.push(Statement::new(
            StmtKind::Local {
                vars: live.iter().copied().collect(),
                values,
            },
            span,
        ));
    }
    let suffix_len = stmts.len() - len;
    replacement.extend(stmts[len..].iter().cloned());
    // The pass must be a fixed point on its own result: a second run over the
    // replacement has to produce the same statements. Compare the structure
    // (spans differ) before committing.
    let before: Vec<String> = prefix.iter().map(|s| format!("{:?}", s.kind)).collect();
    let after: Vec<String> = replacement[..replacement.len() - suffix_len]
        .iter()
        .map(|s| format!("{:?}", s.kind))
        .collect();
    if before == after {
        return stats;
    }
    module.functions[main].body.stmts = replacement;
    stats.prefixes += 1;
    stats
}

/// Whether a goto in one region targets a label in the other. Labels are
/// function-scoped, so the scan has to walk nested blocks.
fn jumps_cross_boundary(prefix: &[Statement], suffix: &[Statement]) -> bool {
    let mut prefix_labels = BTreeSet::new();
    let mut prefix_gotos = BTreeSet::new();
    let mut suffix_labels = BTreeSet::new();
    let mut suffix_gotos = BTreeSet::new();
    collect_jumps(prefix, &mut prefix_labels, &mut prefix_gotos);
    collect_jumps(suffix, &mut suffix_labels, &mut suffix_gotos);
    prefix_gotos.iter().any(|goto| suffix_labels.contains(goto))
        || suffix_gotos.iter().any(|goto| prefix_labels.contains(goto))
}

fn collect_jumps(
    stmts: &[Statement],
    labels: &mut BTreeSet<String>,
    gotos: &mut BTreeSet<String>,
) {
    for st in stmts {
        match &st.kind {
            StmtKind::Label(name) => {
                labels.insert(name.clone());
            }
            StmtKind::Goto(name) => {
                gotos.insert(name.clone());
            }
            StmtKind::Do(block) => collect_jumps(&block.stmts, labels, gotos),
            StmtKind::If { branches, else_block } => {
                for (_, block) in branches {
                    collect_jumps(&block.stmts, labels, gotos);
                }
                if let Some(block) = else_block {
                    collect_jumps(&block.stmts, labels, gotos);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_jumps(&body.stmts, labels, gotos)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_jumps(&body.stmts, labels, gotos)
            }
            _ => {}
        }
    }
}

/// Variables read after the boundary (or captured by any closure) that the
/// prefix actually declares at its own level.
fn live_after(
    suffix: &[Statement],
    module: &Module,
    declared: &BTreeSet<VarId>,
) -> BTreeSet<VarId> {
    let mut live = BTreeSet::new();
    let block = Block::new(suffix.to_vec());
    baka_analysis::walk::each_block_expr(&block, &mut |e| {
        if let Expr::Var(v) = e {
            live.insert(*v);
        }
    });
    for function in &module.functions {
        live.extend(function.upvalues.iter().copied());
    }
    live.retain(|v| declared.contains(v));
    live
}

/// Whether the prefix contains an actual computation. A run of literal local
/// declarations is left alone: rewriting it to itself would report a change
/// without changing the program, and the fixpoint would keep redoing it.
fn statement_computes(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Local { values, .. } => values.iter().any(expr_computes),
        StmtKind::Assign { targets, values } => {
            targets
                .iter()
                .any(|t| matches!(t, Place::Index { .. }))
                || values.iter().any(expr_computes)
        }
        StmtKind::Expr(e) => expr_computes(e),
        StmtKind::Do(block) => block.stmts.iter().any(statement_computes),
        StmtKind::If { .. }
        | StmtKind::While { .. }
        | StmtKind::Repeat { .. }
        | StmtKind::NumericFor { .. }
        | StmtKind::GenericFor { .. }
        | StmtKind::Return { .. } => true,
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => false,
    }
}

fn expr_computes(e: &Expr) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Vararg => false,
        Expr::Closure(_) => false,
        Expr::Index(_, _)
        | Expr::Call { .. }
        | Expr::MethodCall { .. }
        | Expr::Binary { .. }
        | Expr::FastPow { .. }
        | Expr::Unary { .. }
        | Expr::Truncate(_)
        | Expr::IfExpr { .. }
        | Expr::Interp(_)
        | Expr::TypeAssert(_, _) => true,
        Expr::Table(entries) => entries.iter().any(|entry| match entry {
            TableEntry::Value(value) => expr_computes(value),
            TableEntry::Named { value, .. } => expr_computes(value),
            TableEntry::Indexed { key, value } => expr_computes(key) || expr_computes(value),
        }),
    }
}

fn contains_closure(e: &Expr) -> bool {
    let mut found = false;
    baka_analysis::walk::each_expr(e, &mut |x| {
        if matches!(x, Expr::Closure(_)) {
            found = true;
        }
    });
    found
}

/// Accumulators of `pairs` reductions that are proven order-independent and may
/// therefore execute inside a prefix probe.
///
/// This mirrors the whole-program gate: the loop shape must be recognised, and
/// the subject must have no use other than indexing over the whole module. The
/// runtime certificate (an integer sum, or a monotone exact Luau sum) is still
/// required after the probe, because only then is every addend known to be an
/// exact integer.
fn sanctioned_reductions(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    captured: &BTreeSet<VarId>,
) -> BTreeMap<VarId, BinOp> {
    let shapes = crate::reduction::shapes(module, defs);
    if shapes.is_empty() {
        return BTreeMap::new();
    }
    let subjects: BTreeSet<VarId> = shapes.iter().map(|shape| shape.subject).collect();
    let mut scan = module.clone();
    let main = scan.main as usize;
    crate::reduction::neutralize_all(&mut scan.functions[main].body, captured, defs);
    let escaped = crate::reduction::escaped_subjects(&scan.functions[main].body, &subjects);
    shapes
        .iter()
        .filter(|shape| !escaped.contains(&shape.subject))
        .map(|shape| (shape.accumulator, shape.op))
        .collect()
}

struct Check<'a> {
    module: &'a Module,
    libs: &'a LibraryKnowledge,
    defs: &'a BTreeMap<VarId, Vec<Option<Expr>>>,
    /// Locals captured by any closure in the module, used by the reduction
    /// shape proof.
    captured: &'a BTreeSet<VarId>,
    /// Accumulators whose `pairs` reduction may execute in the probe.
    sanctioned: &'a BTreeMap<VarId, BinOp>,
    /// Sanctioned accumulators that occur in the statements accepted so far.
    /// Each must have an `Int` value after the probe, or the prefix is refused.
    executed: BTreeSet<VarId>,
    /// Functions currently being validated. A recursive closure is checked
    /// once; the call itself is bounded by the sandbox step limit.
    visited: BTreeSet<FuncId>,
    /// Locals whose value is a table that only ever stores validated closures
    /// (or nil) and that is never used as a plain value. Such a table is a
    /// dispatch table: calling one of its entries cannot reach a function the
    /// pure-closure check has not approved.
    dispatch_tables: BTreeSet<VarId>,
}

impl<'a> Check<'a> {
    fn block_ok(&mut self, block: &Block, scope: &BTreeSet<VarId>, fn_depth: u32) -> bool {
        let mut scope = scope.clone();
        for st in &block.stmts {
            if !self.stmt_ok(st, &mut scope, fn_depth) {
                return false;
            }
        }
        true
    }

    fn stmt_ok(&mut self, st: &Statement, scope: &mut BTreeSet<VarId>, fn_depth: u32) -> bool {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                if !values.iter().all(|e| self.expr_ok(e, scope, fn_depth)) {
                    return false;
                }
                for (index, var) in vars.iter().enumerate() {
                    if let Some(Expr::Table(entries)) = values.get(index) {
                        // A dispatch table needs one constructor and nothing
                        // else: a later `t = other` would change every entry.
                        let single_table = matches!(
                            self.defs.get(var).map(|writes| writes.as_slice()),
                            Some([Some(Expr::Table(_))])
                        );
                        if single_table && self.table_stores_only_closures(entries, fn_depth) {
                            self.dispatch_tables.insert(*var);
                        }
                    }
                }
                scope.extend(vars.iter().copied());
                true
            }
            StmtKind::Assign { targets, values } => {
                for (index, target) in targets.iter().enumerate() {
                    match target {
                        Place::Global(_) => return false,
                        Place::Var(v) => {
                            // Reassigning the binding replaces the table.
                            self.dispatch_tables.remove(v);
                        }
                        Place::Index { obj, key } => {
                            // A write through a dispatch table must stay a
                            // validated closure stored directly into the root.
                            // Anything else (a nested base, a computed key or a
                            // non-closure value) turns it into an ordinary
                            // table, which is still safe as long as no entry is
                            // ever called through it.
                            let root = index_root_var(obj);
                            let keeps_dispatch = match root {
                                Some(root) if self.dispatch_tables.contains(&root) => {
                                    matches!(obj, Expr::Var(v) if *v == root)
                                        && matches!(
                                            assigned_value(targets.len(), values, index),
                                            Some(value) if self.closure_value_ok(value, fn_depth)
                                        )
                                }
                                _ => true,
                            };
                            if !keeps_dispatch {
                                if let Some(root) = root {
                                    self.dispatch_tables.remove(&root);
                                }
                            }
                            // A direct store into a still-validated dispatch
                            // table reads the table only to write one entry; it
                            // must not demote the table the way a plain read
                            // does.
                            let direct = matches!(obj, Expr::Var(v) if self.dispatch_tables.contains(v));
                            if !self.index_write_ok(obj, scope)
                                || (!direct && !self.expr_ok(obj, scope, fn_depth))
                                || !self.expr_ok(key, scope, fn_depth)
                            {
                                return false;
                            }
                        }
                    }
                }
                if !values.iter().all(|e| self.expr_ok(e, scope, fn_depth)) {
                    return false;
                }
                true
            }
            StmtKind::Expr(e) => self.expr_ok(e, scope, fn_depth),
            StmtKind::Do(block) => self.block_ok(block, scope, fn_depth),
            StmtKind::If { branches, else_block } => {
                for (cond, block) in branches {
                    if !self.expr_ok(cond, scope, fn_depth)
                        || !self.block_ok(block, scope, fn_depth)
                    {
                        return false;
                    }
                }
                match else_block {
                    Some(block) => self.block_ok(block, scope, fn_depth),
                    None => true,
                }
            }
            StmtKind::While { cond, body } => {
                self.expr_ok(cond, scope, fn_depth) && self.block_ok(body, scope, fn_depth)
            }
            StmtKind::Repeat { body, cond } => {
                self.block_ok(body, scope, fn_depth) && self.expr_ok(cond, scope, fn_depth)
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                if !self.expr_ok(start, scope, fn_depth)
                    || !self.expr_ok(limit, scope, fn_depth)
                    || step.as_ref().map(|s| self.expr_ok(s, scope, fn_depth)) == Some(false)
                {
                    return false;
                }
                let mut inner = scope.clone();
                inner.insert(*var);
                self.block_ok(body, &inner, fn_depth)
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                // Iterating a table with pairs exposes an unspecified order.
                // ipairs and string.gmatch define their order. A pairs loop
                // whose fold is order-independent is the one exception, and
                // only in the main chunk: a helper frame is not certified.
                let reduction = if fn_depth == 0 {
                    crate::reduction::recognize(exprs, body, self.captured, self.defs)
                        .filter(|reduction| self.sanctioned.contains_key(&reduction.accumulator))
                } else {
                    None
                };
                match reduction {
                    Some(reduction) => {
                        self.executed.insert(reduction.accumulator);
                    }
                    None if !self.generic_for_ok(exprs, scope, fn_depth) => return false,
                    None => {}
                }
                let mut inner = scope.clone();
                inner.extend(vars.iter().copied());
                self.block_ok(body, &inner, fn_depth)
            }
            StmtKind::Return { values } => {
                fn_depth > 0 && values.iter().all(|e| self.expr_ok(e, scope, fn_depth))
            }
            StmtKind::Break | StmtKind::Continue => true,
            // A goto/label may stay inside the prefix. Jumps that cross the
            // replacement boundary are rejected before the rewrite.
            StmtKind::Goto(_) | StmtKind::Label(_) => true,
            StmtKind::TypeAlias { .. } => false,
        }
    }

    fn index_write_ok(&self, obj: &Expr, scope: &BTreeSet<VarId>) -> bool {
        if path_with(&self.libs.aliases, obj).is_some() {
            return false;
        }
        match index_root_var(obj) {
            Some(v) => scope.contains(&v),
            None => false,
        }
    }

    fn expr_ok(&mut self, e: &Expr, scope: &BTreeSet<VarId>, fn_depth: u32) -> bool {
        match e {
            Expr::Const(_) => true,
            // Reading a dispatch table as a plain value would let it escape the
            // proof that its entries are validated closures. Demote it instead
            // of rejecting the use: the prefix may still work with the table,
            // it just loses the right to call one of its entries afterwards.
            Expr::Var(v) => {
                self.dispatch_tables.remove(v);
                true
            }
            Expr::Vararg => false,
            Expr::Global(name) => global_read_ok(name),
            Expr::Closure(fid) => self.function_ok(*fid, fn_depth),
            Expr::Index(obj, key) => {
                // Reading an entry selects one of the validated closures; the
                // call site or the callee alias check decides what may happen
                // to it. Indexing any other value works normally.
                if let Expr::Var(root) = obj.as_ref() {
                    if self.dispatch_tables.contains(root) {
                        return self.expr_ok(key, scope, fn_depth);
                    }
                }
                self.expr_ok(obj, scope, fn_depth) && self.expr_ok(key, scope, fn_depth)
            }
            Expr::Call { func, args } => {
                args.iter().all(|a| self.expr_ok(a, scope, fn_depth))
                    && self.callee_ok(func, args, scope, fn_depth)
            }
            Expr::MethodCall { obj, method, args } => {
                let method = String::from_utf8_lossy(method);
                self.expr_ok(obj, scope, fn_depth)
                    && args.iter().all(|a| self.expr_ok(a, scope, fn_depth))
                    && self.method_call_ok(obj, &method)
            }
            Expr::Table(entries) => entries.iter().all(|entry| match entry {
                TableEntry::Value(value) => self.expr_ok(value, scope, fn_depth),
                TableEntry::Named { value, .. } => self.expr_ok(value, scope, fn_depth),
                TableEntry::Indexed { key, value } => {
                    self.expr_ok(key, scope, fn_depth) && self.expr_ok(value, scope, fn_depth)
                }
            }),
            Expr::Binary { lhs, rhs, .. } => {
                self.expr_ok(lhs, scope, fn_depth) && self.expr_ok(rhs, scope, fn_depth)
            }
            Expr::FastPow { base, .. } => self.expr_ok(base, scope, fn_depth),
            Expr::Unary { operand, .. } => self.expr_ok(operand, scope, fn_depth),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
                self.expr_ok(inner, scope, fn_depth)
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                self.expr_ok(cond, scope, fn_depth)
                    && self.expr_ok(then_body, scope, fn_depth)
                    && self.expr_ok(else_body, scope, fn_depth)
            }
            Expr::Interp(parts) => parts.iter().all(|part| match part {
                InterpPartIr::Str(_) => true,
                InterpPartIr::Expr(inner) => self.expr_ok(inner, scope, fn_depth),
            }),
        }
    }

    fn callee_ok(
        &mut self,
        func: &Expr,
        args: &[Expr],
        scope: &BTreeSet<VarId>,
        fn_depth: u32,
    ) -> bool {
        match func {
            Expr::Closure(fid) => self.function_ok(*fid, fn_depth),
            // A dynamic dispatch through a table of validated closures. The
            // prefix executes the real call, so a missing entry or a wrong
            // value aborts the run and the fold is refused; a present entry is
            // one of the closures the constructor/writes passed.
            Expr::Index(obj, key) => {
                if let Expr::Var(root) = obj.as_ref() {
                    if self.dispatch_tables.contains(root) {
                        return self.expr_ok(key, scope, fn_depth);
                    }
                }
                match self.libs.path_of(func) {
                    Some(path) => self.call_ok(&path, args, scope),
                    None => false,
                }
            }
            Expr::Var(v) => {
                let definition = self.defs.get(v).and_then(|writes| {
                    if writes.len() == 1 {
                        writes.first().cloned().flatten()
                    } else {
                        None
                    }
                });
                match definition {
                    Some(Expr::Closure(fid)) => self.function_ok(fid, fn_depth),
                    // `local handler = ops[key]` captures one validated entry.
                    Some(Expr::Index(obj, _))
                        if matches!(
                            obj.as_ref(),
                            Expr::Var(root) if self.dispatch_tables.contains(root)
                        ) =>
                    {
                        true
                    }
                    _ => match self.libs.path_of_var(*v) {
                        // A library function reached through an alias is still
                        // subject to the same whitelist as a direct call.
                        Some(path) => self.call_ok(&path, args, scope),
                        None => false,
                    },
                }
            }
            _ => match self.libs.path_of(func) {
                Some(path) => self.call_ok(&path, args, scope),
                None => false,
            },
        }
    }

    /// A call from the fold whitelist, plus the array mutators a decoder
    /// normally uses on a table it built itself. Mutating a local table is
    /// deterministic and the serialiser captures the resulting contents, so
    /// only the destination root has to be proven local: a library alias (or a
    /// global) would change a shared table.
    fn call_ok(&self, path: &[String], args: &[Expr], scope: &BTreeSet<VarId>) -> bool {
        let receiver = match path.join(".").as_str() {
            "table.insert" | "table.remove" | "table.move" => true,
            // rawset writes one raw cell and never consults a metatable, so a
            // fresh local table stays deterministic. Lua rejects any other
            // arity before it touches the table.
            "rawset" => args.len() == 3,
            // Sorting equal keys is not ordered, but a table of distinct
            // scalars (or equal scalars, which are indistinguishable) always
            // serialises to the same sequence.
            "table.sort" => args.len() == 1,
            _ => return call_path_ok(path, args),
        };
        if !receiver {
            return false;
        }
        let Some(root) = args.first().and_then(index_root_var) else {
            return false;
        };
        if !scope.contains(&root) || self.libs.path_of_var(root).is_some() {
            return false;
        }
        // Only an accumulator this prefix declared as a fresh table. A
        // parameter could hold a library table at the call site, and its
        // mutation would not survive the replacement.
        match self.defs.get(&root).map(|w| w.as_slice()) {
            Some([Some(Expr::Table(_))]) => true,
            _ => false,
        }
    }

    /// Iterators whose order is specified. ipairs walks 1..n; `string.gmatch`
    /// walks the subject left to right. Only a provably string subject may use
    /// the method form, because a table could hold a user `gmatch` field whose
    /// body this pass has not validated.
    fn generic_for_ok(
        &mut self,
        exprs: &[Expr],
        scope: &BTreeSet<VarId>,
        fn_depth: u32,
    ) -> bool {
        if crate::program::portable_generic_for(exprs, self.libs) {
            return exprs.iter().all(|e| self.expr_ok(e, scope, fn_depth));
        }
        let [head] = exprs else {
            return false;
        };
        // An alias of ipairs is common in obfuscated payload builders. The
        // alias has one definition, so the callee is still the builtin.
        if let Expr::Call { func, args } = head {
            if args.len() == 1 && self.ipairs_alias(func) {
                return self.expr_ok(&args[0], scope, fn_depth);
            }
        }
        match head {
            Expr::MethodCall { obj, method, args } => {
                method.as_slice() == b"gmatch"
                    && args.len() == 1
                    && self.provably_string(obj, 0)
                    && self.expr_ok(obj, scope, fn_depth)
                    && args.iter().all(|a| self.expr_ok(a, scope, fn_depth))
            }
            Expr::Call { func, args } => {
                let direct = matches!(
                    self.libs.path_of(func),
                    Some(path) if path == ["string".to_string(), "gmatch".to_string()]
                );
                direct && args.len() == 2 && args.iter().all(|a| self.expr_ok(a, scope, fn_depth))
            }
            _ => false,
        }
    }

    fn ipairs_alias(&self, func: &Expr) -> bool {
        let single = |v: &VarId| {
            let writes = self.defs.get(v)?;
            if writes.len() != 1 {
                return None;
            }
            writes.first().and_then(|w| w.as_ref())
        };
        match func {
            Expr::Global(name) => name == "ipairs",
            Expr::Var(v) => matches!(single(v), Some(Expr::Global(name)) if name == "ipairs"),
            _ => false,
        }
    }

    /// A method call is only executed when its receiver is a pristine library
    /// path or a provably string value. Any other receiver could dispatch to a
    /// table field holding an unvalidated function.
    fn method_call_ok(&self, obj: &Expr, name: &str) -> bool {
        // String formatting and dumping observe the host representation of
        // values, which a folded literal cannot reproduce.
        if matches!(name, "format" | "dump") {
            return false;
        }
        if let Some(path) = self.libs.path_of(obj) {
            let mut member = path;
            member.push(name.to_string());
            return LibraryKnowledge::call_is_foldable(&member);
        }
        self.provably_string(obj, 0)
            && LibraryKnowledge::call_is_foldable(&["string".to_string(), name.to_string()])
    }

    /// Literal strings, single-definition literal string locals, and
    /// concatenations of those. Anything else may be a table at runtime.
    fn provably_string(&self, e: &Expr, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        match e {
            Expr::Const(Literal::Str(_)) => true,
            Expr::Var(v) => {
                let Some(writes) = self.defs.get(v) else {
                    return false;
                };
                if writes.len() != 1 {
                    return false;
                }
                match writes.first().and_then(|w| w.as_ref()) {
                    Some(Expr::Const(Literal::Str(_))) => true,
                    Some(Expr::Var(other)) if other != v => {
                        self.provably_string(&Expr::Var(*other), depth + 1)
                    }
                    Some(Expr::Binary {
                        op: BinOp::Concat,
                        lhs,
                        rhs,
                    }) => {
                        self.provably_string(lhs, depth + 1)
                            && self.provably_string(rhs, depth + 1)
                    }
                    Some(call @ Expr::Call { .. }) => {
                        self.string_returning_call(call, depth + 1)
                    }
                    _ => false,
                }
            }
            Expr::Binary {
                op: BinOp::Concat,
                lhs,
                rhs,
            } => self.provably_string(lhs, depth + 1) && self.provably_string(rhs, depth + 1),
            Expr::Call { .. } => self.string_returning_call(e, depth + 1),
            _ => false,
        }
    }

    /// Library functions whose first result is always a string. The call has
    /// already passed the expression check, so its arguments are pure and the
    /// member is foldable.
    fn string_returning_call(&self, e: &Expr, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        let Expr::Call { func, .. } = e else {
            return false;
        };
        let Some(path) = self.libs.path_of(func) else {
            return false;
        };
        matches!(
            (path.first().map(String::as_str), path.get(1).map(String::as_str)),
            (Some("table"), Some("concat"))
                | (
                    Some("string"),
                    Some(
                        "char" | "sub" | "rep" | "reverse" | "upper" | "lower" | "gsub"
                            | "format" | "pack"
                    )
                )
        ) && LibraryKnowledge::call_is_foldable(&path)
    }

    /// Every stored value is a closure that passes the pure-closure proof (or
    /// nil, which only makes the call fail). A constructor cannot attach a
    /// metatable, so an entry read is exactly the stored value.
    fn table_stores_only_closures(&mut self, entries: &[TableEntry], fn_depth: u32) -> bool {
        entries.iter().all(|entry| match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                self.closure_value_ok(value, fn_depth)
            }
            TableEntry::Indexed { value, .. } => self.closure_value_ok(value, fn_depth),
        })
    }

    /// A closure literal, a single-definition local alias of one, an entry of
    /// another dispatch table, or nil.
    fn closure_value_ok(&mut self, e: &Expr, fn_depth: u32) -> bool {
        match e {
            Expr::Closure(fid) => self.function_ok(*fid, fn_depth),
            Expr::Const(Literal::Nil) => true,
            Expr::Var(v) => {
                let definition = self.defs.get(v).and_then(|writes| {
                    if writes.len() == 1 {
                        writes.first().cloned().flatten()
                    } else {
                        None
                    }
                });
                match definition {
                    Some(Expr::Closure(fid)) => self.function_ok(fid, fn_depth),
                    _ => false,
                }
            }
            Expr::Index(obj, _) => matches!(
                obj.as_ref(),
                Expr::Var(root) if self.dispatch_tables.contains(root)
            ),
            _ => false,
        }
    }

    fn function_ok(&mut self, fid: FuncId, fn_depth: u32) -> bool {
        if fn_depth > MAX_CLOSURE_DEPTH {
            return false;
        }
        if !self.visited.insert(fid) {
            return true;
        }
        let module = self.module;
        let Some(function) = module.functions.get(fid as usize) else {
            return false;
        };
        let mut scope: BTreeSet<VarId> = function.upvalues.iter().copied().collect();
        scope.extend(function.params.iter().copied());
        self.block_ok(&function.body, &scope, fn_depth + 1)
    }
}

fn global_read_ok(name: &str) -> bool {
    ALLOWED_GLOBALS.contains(&name)
        || ABORT_GLOBALS.contains(&name)
        // Output and numeric conversion are deterministic on primitives; a
        // table representation is caught later by the identity check.
        || matches!(name, "print" | "load" | "loadstring" | "tostring" | "tonumber")
}

fn call_path_ok(path: &[String], args: &[Expr]) -> bool {
    let joined = path.join(".");
    match joined.as_str() {
        // Direct output is replayed as a literal print.
        "print" => true,
        // Loading is a deterministic parse when the source is a literal.
        "load" | "loadstring" => crate::program::literal_load_source(&joined, args).is_some(),
        // These change a shared table or expose object identity.
        "setmetatable" | "getmetatable" | "rawset" => false,
        _ => {
            if path.len() == 1 {
                return ALLOWED_GLOBALS.contains(&path[0].as_str())
                    || ABORT_GLOBALS.contains(&path[0].as_str())
                    || matches!(path[0].as_str(), "tostring" | "tonumber");
            }
            LibraryKnowledge::call_is_foldable(path)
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

/// The expression assigned to target `index`. An expression list shorter than
/// the target list only produces nil for the extra targets when its last value
/// is single-valued; a trailing call or vararg would expand to unknown values.
fn assigned_value<'e>(targets: usize, values: &'e [Expr], index: usize) -> Option<&'e Expr> {
    if index >= values.len() {
        return None;
    }
    if index + 1 == values.len()
        && targets > values.len()
        && matches!(values[index], Expr::Call { .. } | Expr::Vararg)
    {
        return None;
    }
    Some(&values[index])
}

pub(crate) fn literal_of(value: &Value) -> Option<Literal> {
    match value {
        Value::Nil => Some(Literal::Nil),
        Value::Bool(b) => Some(Literal::Bool(*b)),
        Value::Int(i) => Some(Literal::Int(*i)),
        // A NaN result has no literal spelling (see const_eval::num).
        Value::Num(n) if n.is_nan() => None,
        Value::Num(n) => Some(Literal::Num(*n)),
        Value::Str(s) => {
            // `tostring`/`format` can capture an allocation address. The
            // verifier would usually catch a mismatch, but an address must
            // never be baked into the output even if the allocator happens to
            // reuse it between the two runs.
            if crate::program::looks_like_identity(&String::from_utf8_lossy(s)) {
                None
            } else {
                Some(Literal::Str(s.to_vec()))
            }
        }
        _ => None,
    }
}

pub(crate) fn key_literal(key: &LuaKey) -> Option<Literal> {
    match key {
        LuaKey::Bool(b) => Some(Literal::Bool(*b)),
        LuaKey::Int(i) => Some(Literal::Int(*i)),
        LuaKey::Num(bits) => Some(Literal::Num(f64::from_bits(*bits))),
        LuaKey::Str(s) => {
            if crate::program::looks_like_identity(&String::from_utf8_lossy(s)) {
                None
            } else {
                Some(Literal::Str(s.to_vec()))
            }
        }
        LuaKey::Vector(..) => None,
        // A `debug.upvalueid` handle identifies a live cell; it cannot be
        // reproduced from source text, so a table keyed by one is refused.
        LuaKey::Upvalue(_) => None,
        LuaKey::Ref(_, _) => None,
    }
}

/// Split a live table into the dense list part and the remaining keyed part.
///
/// A table with a hole has an *unspecified* length: the manual promises a
/// border, not a particular one, and a constructor cannot reproduce the
/// original border. The same applies to an integer key beyond a hole. Both are
/// refused rather than replayed with different geometry.
fn table_slots(table: &Table) -> Option<(Vec<&Value>, Vec<(&LuaKey, &Value)>)> {
    // A metatable changes indexing and a readonly table rejects writes. Both
    // are observable properties a constructor cannot reproduce.
    if table.metatable.is_some() || table.readonly {
        return None;
    }
    let mut list = Vec::with_capacity(table.array.len());
    for value in &table.array {
        if value.is_nil() {
            return None;
        }
        list.push(value);
    }
    let dense = list.len() as i64;
    let mut rest = Vec::new();
    for (key, value) in &table.hash {
        if value.is_nil() {
            continue;
        }
        // A positive integer key past the dense prefix leaves a hole at
        // dense + 1, so the length becomes a border instead of a value.
        if let LuaKey::Int(k) = key {
            if *k >= 1 && *k > dense {
                return None;
            }
        }
        rest.push((key, value));
    }
    Some((list, rest))
}

/// Deepest table nesting a replayed value may have. A pathologically deep chain
/// would otherwise exhaust the transform thread's stack during serialisation.
const MAX_VALUE_DEPTH: u32 = 64;

/// Convert a returned or live runtime value into an expression that rebuilds
/// it. Primitives become literals and tables become constructors; `seen`
/// records every table pointer, so a shared subtable or a cycle is refused
/// instead of being silently duplicated into distinct tables.
pub(crate) fn value_expr(
    value: &Value,
    seen: &mut BTreeSet<usize>,
    bytes: &mut usize,
) -> Option<Expr> {
    value_expr_at(value, seen, bytes, 0)
}

fn value_expr_at(
    value: &Value,
    seen: &mut BTreeSet<usize>,
    bytes: &mut usize,
    depth: u32,
) -> Option<Expr> {
    if let Value::Table(table) = value {
        if depth >= MAX_VALUE_DEPTH {
            return None;
        }
        let pointer = std::rc::Rc::as_ptr(table) as usize;
        if !seen.insert(pointer) {
            return None;
        }
        let borrowed = table.borrow();
        let (list, rest) = table_slots(&borrowed)?;
        let mut entries = Vec::with_capacity(list.len() + rest.len());
        for value in list {
            *bytes += 8;
            if *bytes > MAX_RESULT_BYTES {
                return None;
            }
            entries.push(TableEntry::Value(value_expr_at(value, seen, bytes, depth + 1)?));
        }
        for (key, value) in rest {
            *bytes += 8;
            if *bytes > MAX_RESULT_BYTES {
                return None;
            }
            entries.push(TableEntry::Indexed {
                key: Expr::Const(key_literal(key)?),
                value: value_expr_at(value, seen, bytes, depth + 1)?,
            });
        }
        return Some(Expr::Table(entries));
    }
    let literal = literal_of(value)?;
    *bytes += literal_bytes(&literal);
    if *bytes > MAX_RESULT_BYTES {
        return None;
    }
    Some(Expr::Const(literal))
}

fn path_expr(path: &[String]) -> Expr {
    let mut expr = Expr::Global(path[0].clone());
    for segment in &path[1..] {
        expr = Expr::Index(Box::new(expr), Box::new(Expr::str(segment.clone())));
    }
    expr
}

pub(crate) fn literal_bytes(literal: &Literal) -> usize {
    match literal {
        Literal::Str(bytes) => bytes.len(),
        _ => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_value(table: Table) -> Value {
        Value::Table(std::rc::Rc::new(std::cell::RefCell::new(table)))
    }

    fn dense() -> Table {
        let mut table = Table::new();
        for i in 1..=3 {
            table.set(LuaKey::Int(i), Value::Int(i));
        }
        table
    }

    #[test]
    fn a_dense_table_keeps_its_array_geometry() {
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        let expr = value_expr(&table_value(dense()), &mut seen, &mut bytes)
            .expect("dense table");
        // A list constructor preserves the array part (and therefore #t); an
        // explicit [1] = ... constructor does not.
        match expr {
            Expr::Table(entries) => {
                assert_eq!(entries.len(), 3);
                assert!(entries.iter().all(|e| matches!(e, TableEntry::Value(_))));
            }
            other => panic!("expected a table constructor, got {other:?}"),
        }
    }

    #[test]
    fn a_table_with_a_hole_is_not_replayed() {
        let mut table = dense();
        table.set(LuaKey::Int(2), Value::Nil);
        // #t is only guaranteed to be some border; the replay cannot promise
        // the same one, so the live table must be refused.
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&table_value(table), &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn an_integer_key_past_the_dense_prefix_is_refused() {
        let mut table = dense();
        table.set(LuaKey::Int(5), Value::Int(5));
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&table_value(table), &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn a_nested_table_is_rebuilt_recursively() {
        let mut inner = Table::new();
        inner.set(LuaKey::Str(b"k".to_vec().into()), Value::Int(7));
        let mut outer = Table::new();
        outer.set(LuaKey::Int(1), table_value(inner));
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        let expr = value_expr(&table_value(outer), &mut seen, &mut bytes).expect("nested table");
        match expr {
            Expr::Table(entries) => match entries.as_slice() {
                [TableEntry::Value(Expr::Table(inner))] => {
                    assert!(matches!(
                        inner.as_slice(),
                        [TableEntry::Indexed { .. }]
                    ));
                }
                other => panic!("unexpected outer table: {other:?}"),
            },
            other => panic!("expected a table constructor, got {other:?}"),
        }
    }

    #[test]
    fn a_shared_subtable_is_not_duplicated() {
        let shared = table_value(dense());
        let mut outer = Table::new();
        outer.set(LuaKey::Int(1), shared.clone());
        outer.set(LuaKey::Int(2), shared);
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&table_value(outer), &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn a_cyclic_table_is_refused() {
        let table: std::rc::Rc<std::cell::RefCell<Table>> =
            std::rc::Rc::new(std::cell::RefCell::new(Table::new()));
        table.borrow_mut().set(LuaKey::Int(1), Value::Table(table.clone()));
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&Value::Table(table), &mut seen, &mut bytes).is_none());
    }
}
