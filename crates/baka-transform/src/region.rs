//! Closed-region evaluation.
//!
//! An obfuscated script usually has a deterministic computation - decode a
//! string, build a table, run a small bytecode interpreter - and only touches
//! the host before or after it: it reads `io.read()`, loads the payload, reads
//! `game` or prints. Whole-program evaluation cannot replace such a chunk
//! because the host-dependent part is opaque, and a call-folding pass cannot see
//! a loop written directly in the main chunk.
//!
//! This pass executes the longest *closed region* of the main chunk that is
//! provably deterministic in the sandbox. Statements before the region must be
//! environment-neutral (checked statements, or a host read whose result a local
//! holds and the region never reads); this lets a `local host = io.read()`
//! header stay in place while the payload after it is reconstructed. The region
//! is replaced with the literal values its live locals held at the boundary.
//! The rewrite keeps what the removed statements could observe:
//!
//! * printed lines are replayed as literal `print` calls, in order, before the
//!   reconstructed locals;
//! * a live table is rebuilt from its final contents, but only when it is fully
//!   literal and no two live variables share one table (identity is preserved by
//!   emitting one constructor per distinct table);
//! * a live variable that aliases a pristine library path (`local S = string`)
//!   is rebuilt from that path rather than from its runtime value.
//!
//! Anything a statement before a region could do outside its own locals (a
//! global or library write, an unknown global, a `setmetatable`, a non-`ipairs`
//! iteration, a nondeterministic member) ends the search before that
//! statement.
//! The statement is never executed speculatively, and a run that errors, times
//! out, reports an unsupported feature or depends on simulation refuses the
//! rewrite. This is a witness for one region, not a proof of the whole program:
//! the normal differential verification still checks the result.

use crate::evalcalls::{ABORT_GLOBALS, ALLOWED_GLOBALS};
use crate::library::{collect_definitions, LibraryKnowledge};
use baka_ir::*;
use baka_parser::BinOp;
use baka_runtime::{LuaKey, RunStatus, RuntimeConfig, Table, TraceLevel, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_LINES: usize = 512;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_CLOSURE_DEPTH: u32 = 12;
/// Region starts tried per host boundary. A later start is useful when an early
/// statement holds a value that cannot be rebuilt from a literal, but each try
/// walks the remaining suffix.
const MAX_REGION_ATTEMPTS: usize = 32;
/// Sandbox executions per pass run. Each probe is bounded by the caller's
/// step budget, so this caps the number of isolated runs a single fixpoint
/// round can spend on speculation.
const MAX_REGION_PROBES: u32 = 8;

#[derive(Default)]
pub struct RegionStats {
    pub regions: u64,
}

pub fn run(module: &mut Module, allow: bool, max_steps: u64) -> RegionStats {
    let mut stats = RegionStats::default();
    if !allow {
        return stats;
    }
    // A chunk with an explicit `_ENV` reassignment can route free names
    // through a table a region does not see when it runs in isolation.
    // Whole-program evaluation refuses the same shape; folding a region
    // inside it would need an environment dataflow proof this pass does not
    // have.
    if module.env.is_some() {
        return stats;
    }
    let main = module.main as usize;
    let stmts = module.functions[main].body.stmts.clone();
    if stmts.is_empty() {
        return stats;
    }
    let libs = LibraryKnowledge::analyze(module);
    let defs = collect_definitions(module);
    let facts = baka_analysis::collect(module);
    // A `pairs` loop may run inside a region only when its fold is proven
    // order-independent. The proof is the same one whole-program evaluation
    // uses: a recognised accumulator shape over a subject that never escapes.
    // The runtime Int certificate is checked after the probe executes.
    let captured = crate::reduction::captured(module);
    let sanctioned = sanctioned_reductions(module, &defs, &captured);

    // Everything before a region must be unable to change the global
    // environment, a shared library table or another module's state. A
    // `Check`-accepted statement is neutral by construction; the one extra
    // shape is a host probe whose result is discarded or stored in a local the
    // region never reads (`local host = io.read()`). A statement that is
    // neither ends the search: no later region can be proven independent of it.
    let mut declared = BTreeSet::new();
    let mut neutral = Check {
        module,
        libs: &libs,
        defs: &defs,
        facts: &facts,
        captured: &captured,
        sanctioned: &sanctioned,
        executed: BTreeSet::new(),
        visited: BTreeSet::new(),
        dispatch_tables: BTreeSet::new(),
        gmatch_vars: BTreeSet::new(),
    };
    // Trying every suffix of a long neutral prefix would execute the same
    // region from many starts. A candidate is useful when the statement before
    // it is a value that cannot be replayed (a closure, a shared table), so a
    // bounded number of starts is kept per host boundary; the sandbox itself is
    // budgeted separately because a probe can be expensive.
    let mut start = 0usize;
    let mut attempts = 0usize;
    let mut probes = MAX_REGION_PROBES;
    while start < stmts.len() {
        if attempts < MAX_REGION_ATTEMPTS && probes > 0 {
            attempts += 1;
            if let Some((end, replacement)) = fold_region(
                module,
                &stmts,
                start,
                &declared,
                &libs,
                &defs,
                &facts,
                &captured,
                &sanctioned,
                max_steps,
                &mut probes,
            ) {
                let mut body = Vec::with_capacity(start + replacement.len() + stmts.len() - end);
                body.extend(stmts[..start].iter().cloned());
                body.extend(replacement);
                body.extend(stmts[end..].iter().cloned());
                module.functions[main].body.stmts = body;
                stats.regions += 1;
                return stats;
            }
        }
        if neutral.stmt_ok(&stmts[start], &mut declared, 0) {
            start += 1;
            continue;
        }
        if host_probe_ok(&libs, &stmts[start], &mut declared) {
            // The host statement is an opaque boundary: the next statement
            // starts a new region that is worth trying from its own first
            // statement again.
            start += 1;
            attempts = 0;
            continue;
        }
        break;
    }
    stats
}

/// A statement that reads the host without touching any shared state: an
/// `io.read` call whose result is discarded or stored in locals, with literal
/// (or already-bound) format arguments only. No global, index or metatable is
/// written, so the environment a following region observes is unchanged.
fn host_probe_ok(
    libs: &LibraryKnowledge,
    st: &Statement,
    scope: &mut BTreeSet<VarId>,
) -> bool {
    match &st.kind {
        StmtKind::Local { vars, values } => {
            if !values.iter().all(|e| host_read_expr(libs, e, scope)) {
                return false;
            }
            scope.extend(vars.iter().copied());
            true
        }
        StmtKind::Assign { targets, values } => {
            if !targets.iter().all(|t| matches!(t, Place::Var(v) if scope.contains(v))) {
                return false;
            }
            values.iter().all(|e| host_read_expr(libs, e, scope))
        }
        StmtKind::Expr(e) => host_read_expr(libs, e, scope),
        StmtKind::Do(block) => {
            let mut inner = scope.clone();
            block.stmts.iter().all(|s| host_probe_ok(libs, s, &mut inner))
        }
        _ => false,
    }
}

fn host_read_expr(libs: &LibraryKnowledge, e: &Expr, scope: &BTreeSet<VarId>) -> bool {
    match e {
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => host_read_expr(libs, inner, scope),
        Expr::Call { func, args } => {
            let Some(path) = libs.path_of(func) else {
                return false;
            };
            path.len() == 2
                && path[0] == "io"
                && path[1] == "read"
                && args.iter().all(|a| match a {
                    Expr::Const(_) => true,
                    Expr::Var(v) => scope.contains(v),
                    Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
                        matches!(inner.as_ref(), Expr::Const(_))
                    }
                    _ => false,
                })
        }
        _ => false,
    }
}

/// Evaluate one closed region starting at `start`, returning the exclusive end
/// and the statements that replace it. The caller has already proven that
/// everything before `start` is environment-neutral.
fn fold_region(
    module: &Module,
    stmts: &[Statement],
    start: usize,
    declared_before: &BTreeSet<VarId>,
    libs: &LibraryKnowledge,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    facts: &baka_analysis::ModuleFacts,
    captured: &BTreeSet<VarId>,
    sanctioned: &SanctionedReductions,
    max_steps: u64,
    probes: &mut u32,
) -> Option<(usize, Vec<Statement>)> {
    let mut check = Check {
        module,
        libs,
        defs,
        facts,
        captured,
        sanctioned,
        executed: BTreeSet::new(),
        visited: BTreeSet::new(),
        dispatch_tables: BTreeSet::new(),
        gmatch_vars: BTreeSet::new(),
    };
    let mut scope = BTreeSet::new();
    let mut end = start;
    while end < stmts.len() && check.stmt_ok(&stmts[end], &mut scope, 0) {
        end += 1;
    }
    if end == start {
        return None;
    }
    let executed = std::mem::take(&mut check.executed);
    drop(check);
    let region = &stmts[start..end];
    // A region that is already the canonical replay of itself cannot change
    // again. Skipping it before the sandbox run keeps the fixpoint from probing
    // every prefix of a replayed region on every round.
    if region.iter().all(is_canonical_replay) {
        return None;
    }
    if !region.iter().any(statement_computes) {
        return None;
    }
    // The region must neither read nor write a local declared before it: the
    // probe runs it in a fresh chunk, where such a local is absent, and the
    // rewrite removes its writes.
    if region_reads_outer(module, region, declared_before)
        || region_writes_outer(region, declared_before)
    {
        return None;
    }
    if jumps_cross_region(&stmts[..start], region, &stmts[end..]) {
        return None;
    }

    let live = live_after(&stmts[end..], module, &scope);
    // A live value that is directly a closure can never be rebuilt from
    // literals. Refusing before the sandbox run keeps a repeated fixpoint round
    // from re-executing the same region.
    for v in &live {
        if let Some(writes) = defs.get(v) {
            if writes.len() == 1 {
                if let Some(Some(value)) = writes.first() {
                    if contains_closure(value) {
                        return None;
                    }
                }
            }
        }
    }

    let span = module.functions[module.main as usize].span;
    let mut body: Vec<Statement> = region.to_vec();
    if !live.is_empty() {
        body.push(Statement::new(
            StmtKind::Return {
                values: live.iter().map(|v| Expr::Var(*v)).collect(),
            },
            span,
        ));
    }
    let mut probe = module.clone();
    probe.functions[probe.main as usize].body = Block::new(body);
    let config = RuntimeConfig {
        max_steps: max_steps.max(1),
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
    if *probes == 0 {
        return None;
    }
    *probes -= 1;
    let result = baka_runtime::execute_module(&probe, "", &config);
    if result.status != RunStatus::Completed
        || !result.unsupported.is_empty()
        || !result.simulated.is_empty()
    {
        return None;
    }
    // Every sanctioned reduction the region ran must still carry a runtime
    // certificate: an integer accumulator, or a Luau sum whose every observed
    // value was an exact non-negative integer and never decreased.
    if !executed.iter().all(|accumulator| {
        sanctioned.folds.get(accumulator).is_some_and(|op| {
            crate::reduction::certified_value(
                result.watched.get(accumulator),
                *op,
                *accumulator,
                &result.watched_monotone,
            )
        })
    }) {
        return None;
    }
    if result.returns.len() != live.len() {
        return None;
    }
    let output = match crate::program::replayable_output(&result.output) {
        Some(lines) => lines,
        None => return None,
    };
    let output_bytes: usize = output.iter().map(|line| line.len()).sum();
    if output.len() > MAX_OUTPUT_LINES || output_bytes > MAX_OUTPUT_BYTES {
        return None;
    }
    // Do not replace a compact loop with one print statement per line. Replay
    // is for programs whose structure is larger than their observable output.
    if output.len() > crate::program::expression_count(module) {
        return None;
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
        // A live binding whose only definition is a global read is replayed as
        // that read. Neither the region nor its prefix can assign a global:
        // the statement check refuses `Place::Global`, a library table write
        // and a metatable on a shared table. The read therefore yields the
        // same value the probe saw at the boundary, including a standard
        // function such as `type`, `pairs` or `getmetatable` that cannot be
        // serialised as a literal.
        let sole_global_read = defs.get(v).and_then(|writes| match writes.as_slice() {
            [Some(Expr::Global(name))] => Some(name),
            _ => None,
        });
        if let Some(name) = sole_global_read {
            values.push(Expr::Global(name.clone()));
            continue;
        }
        let Some(value) = result.returns.get(index) else {
            return None;
        };
        let Some(expr) = value_expr(value, &mut seen_tables, &mut bytes) else {
            return None;
        };
        values.push(expr);
    }

    // A single declaration cannot introduce two locals with the same name; the
    // printer would shadow one and the suffix could read the wrong cell.
    let mut names = BTreeSet::new();
    for v in &live {
        if !names.insert(module.vars[*v as usize].name.clone()) {
            return None;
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
    // The pass must be a fixed point on its own result: a second run over the
    // replacement has to produce the same statements. Compare the structure
    // (spans differ) before committing.
    let before: Vec<String> = region.iter().map(|s| format!("{:?}", s.kind)).collect();
    let after: Vec<String> = replacement.iter().map(|s| format!("{:?}", s.kind)).collect();
    if before == after {
        return None;
    }
    Some((end, replacement))
}

/// A statement the pass itself emits: a literal print or a local rebuilt from
/// literal/path values. Such a region is already at its fixed point.
fn is_canonical_replay(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Expr(Expr::Call { func, args }) => {
            matches!(func.as_ref(), Expr::Global(name) if name == "print")
                && matches!(args.as_slice(), [Expr::Const(Literal::Str(_))])
        }
        StmtKind::Local { values, .. } => values.iter().all(is_replay_value),
        _ => false,
    }
}

fn is_replay_value(e: &Expr) -> bool {
    match e {
        Expr::Const(_) => true,
        Expr::Global(_) => true,
        Expr::Index(obj, key) => is_replay_value(obj) && is_replay_value(key),
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => is_replay_value(value),
            TableEntry::Indexed { key, value } => {
                matches!(key, Expr::Const(_)) && is_replay_value(value)
            }
        }),
        // The shape the serialiser emits for a table with a literal
        // metatable.
        Expr::Call { func, args } => {
            matches!(func.as_ref(), Expr::Global(name) if name == "setmetatable")
                && matches!(args.as_slice(), [target, meta]
                    if is_replay_value(target) && is_replay_value(meta))
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => is_replay_value(inner),
        _ => false,
    }
}

/// Whether the region reads a local that exists only in the neutral prefix,
/// either directly or through a closure it creates. Closures are followed
/// through their upvalue lists; unrelated module functions are not scanned.
fn region_reads_outer(
    module: &Module,
    region: &[Statement],
    outer: &BTreeSet<VarId>,
) -> bool {
    if outer.is_empty() {
        return false;
    }
    let block = Block::new(region.to_vec());
    let mut direct = false;
    baka_analysis::walk::each_block_expr(&block, &mut |e| {
        if let Expr::Var(v) = e {
            if outer.contains(v) {
                direct = true;
            }
        }
    });
    if direct {
        return true;
    }
    let mut closures = BTreeSet::new();
    baka_analysis::walk::each_block_expr(&block, &mut |e| {
        if let Expr::Closure(fid) = e {
            closures.insert(*fid);
        }
    });
    let mut visited = BTreeSet::new();
    closures
        .into_iter()
        .any(|fid| function_reads_outer(module, fid, outer, &mut visited))
}

fn function_reads_outer(
    module: &Module,
    fid: FuncId,
    outer: &BTreeSet<VarId>,
    visited: &mut BTreeSet<FuncId>,
) -> bool {
    if !visited.insert(fid) {
        return false;
    }
    let Some(function) = module.functions.get(fid as usize) else {
        return false;
    };
    if function.upvalues.iter().any(|v| outer.contains(v)) {
        return true;
    }
    let mut nested = BTreeSet::new();
    baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
        if let Expr::Closure(inner) = e {
            nested.insert(*inner);
        }
    });
    nested
        .into_iter()
        .any(|inner| function_reads_outer(module, inner, outer, visited))
}

/// Whether the region assigns a local declared before it. Such a write would
/// disappear with the region and the suffix would observe the old value.
fn region_writes_outer(region: &[Statement], outer: &BTreeSet<VarId>) -> bool {
    if outer.is_empty() {
        return false;
    }
    let block = Block::new(region.to_vec());
    let mut writes = false;
    baka_analysis::walk::each_block(&block, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Assign { targets, .. } = &st.kind {
                for target in targets {
                    if let Place::Var(v) = target {
                        if outer.contains(v) {
                            writes = true;
                        }
                    }
                }
            }
        }
    });
    writes
}

/// A goto in one region that targets a label in another. The two regions are
/// replaced or kept independently, so a jump across their boundary would
/// dangle or skip statements the rewrite relies on.
fn jumps_cross_region(prefix: &[Statement], region: &[Statement], suffix: &[Statement]) -> bool {
    let mut region_labels = BTreeSet::new();
    let mut region_gotos = BTreeSet::new();
    collect_jumps(region, &mut region_labels, &mut region_gotos);
    let mut outside_labels = BTreeSet::new();
    let mut outside_gotos = BTreeSet::new();
    collect_jumps(prefix, &mut outside_labels, &mut outside_gotos);
    collect_jumps(suffix, &mut outside_labels, &mut outside_gotos);
    region_gotos.iter().any(|goto| outside_labels.contains(goto))
        || outside_gotos.iter().any(|goto| region_labels.contains(goto))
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

/// Variables read or written after the boundary (or captured by any closure)
/// that the folded region actually declares at its own level. A write matters
/// even when no read follows: dropping the declaration would turn the surviving
/// assignment into a global write.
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
    baka_analysis::walk::each_block(&block, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Assign { targets, .. } = &st.kind {
                for target in targets {
                    if let Place::Var(v) = target {
                        live.insert(*v);
                    }
                }
            }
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

/// Order-independent loops that may execute inside a prefix probe.
///
/// This mirrors the whole-program gate: the loop shape must be recognised, and
/// the subject must have no use other than indexing over the whole module. A
/// fold still needs its runtime certificate (an integer result, or a monotone
/// exact Luau sum) after the probe, because only then is every addend known to
/// be an exact integer. A construction loop is certified by its shape alone.
#[derive(Default)]
struct SanctionedReductions {
    folds: BTreeMap<VarId, BinOp>,
    builds: BTreeSet<(Option<VarId>, VarId)>,
}

fn sanctioned_reductions(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    captured: &BTreeSet<VarId>,
) -> SanctionedReductions {
    let shapes = crate::reduction::program_shapes(module, defs);
    if shapes.is_empty() {
        return SanctionedReductions::default();
    }
    let subjects: BTreeSet<VarId> = shapes
        .iter()
        .filter_map(|shape| shape.reduction.subject())
        .collect();
    let mut scan = module.clone();
    let main = scan.main as usize;
    crate::reduction::neutralize_program_all(&mut scan.functions[main].body, captured, defs);
    let escaped = crate::reduction::escaped_subjects(&scan.functions[main].body, &subjects);
    let mut out = SanctionedReductions::default();
    for shape in shapes {
        if shape
            .reduction
            .subject()
            .is_some_and(|subject| escaped.contains(&subject))
        {
            continue;
        }
        match shape.reduction {
            crate::reduction::LoopReduction::Fold(fold) => {
                out.folds.insert(fold.accumulator, fold.op);
            }
            crate::reduction::LoopReduction::Build(build) => {
                out.builds.insert((build.subject, build.output));
            }
        }
    }
    out
}

struct Check<'a> {
    module: &'a Module,
    libs: &'a LibraryKnowledge,
    defs: &'a BTreeMap<VarId, Vec<Option<Expr>>>,
    /// Whole-module binding counts. A metatable local is only treated as
    /// fresh when this says nothing else can reach it.
    facts: &'a baka_analysis::ModuleFacts,
    /// Locals captured by any closure in the module, used by the reduction
    /// shape proof.
    captured: &'a BTreeSet<VarId>,
    /// Order-independent loops whose `pairs` iteration may execute in the
    /// probe: accumulator folds, certified at runtime, and construction
    /// loops, certified by the shape proof.
    sanctioned: &'a SanctionedReductions,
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
    /// Loop variables of a validated `string.gmatch` iterator. Such a value is
    /// a capture: a string or a position integer, never a table, so a method
    /// call on it can only reach the string library or raise. The probe decides
    /// which, and a raise refuses the fold.
    gmatch_vars: BTreeSet<VarId>,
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
                // is the one exception when its result is order-independent:
                // an accumulator fold is certified by its runtime value and a
                // construction loop by its shape. Both are only admitted in
                // the main chunk, because a helper frame is not certified.
                let reduction = if fn_depth == 0 {
                    crate::reduction::recognize(exprs, body, self.captured, self.defs)
                        .filter(|reduction| self.sanctioned.folds.contains_key(&reduction.accumulator))
                } else {
                    None
                };
                let build = if fn_depth == 0 && reduction.is_none() {
                    let root = &self.module.functions[self.module.main as usize].body;
                    crate::reduction::recognize_build(
                        exprs,
                        body,
                        vars,
                        self.captured,
                        self.defs,
                        root,
                    )
                    .filter(|build| {
                        self.sanctioned
                            .builds
                            .contains(&(build.subject, build.output))
                    })
                } else {
                    None
                };
                match (reduction, build) {
                    (Some(reduction), _) => {
                        self.executed.insert(reduction.accumulator);
                    }
                    (None, Some(_)) => {}
                    (None, None) if !self.generic_for_ok(exprs, scope, fn_depth) => return false,
                    (None, None) => {}
                }
                let mut inner = scope.clone();
                inner.extend(vars.iter().copied());
                let bound = self.bind_gmatch_vars(exprs, vars);
                let ok = self.block_ok(body, &inner, fn_depth);
                for var in bound {
                    self.gmatch_vars.remove(&var);
                }
                ok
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

    /// A write through an index is deterministic only when it writes a table
    /// this scope owns. A nested base (`t.x[1] = v`) could name a library table
    /// stored in `t`, so only a direct local whose definition is a table
    /// constructor (possibly through an alias) is accepted. A parameter could
    /// receive a library table at the call site and is refused.
    fn index_write_ok(&self, obj: &Expr, scope: &BTreeSet<VarId>) -> bool {
        let Expr::Var(root) = obj else {
            return false;
        };
        if !scope.contains(root) || self.libs.path_of_var(*root).is_some() {
            return false;
        }
        self.fresh_table_var(*root, scope, 0)
    }

    /// Whether `v` is a table this module constructs and never replaces. A
    /// one-definition alias of such a local is the same table, and so is the
    /// result of a proven `setmetatable(fresh, literal)` call, because that
    /// call returns its target.
    fn fresh_table_var(&self, v: VarId, scope: &BTreeSet<VarId>, depth: u32) -> bool {
        if depth > 8 {
            return false;
        }
        match self.defs.get(&v).map(|writes| writes.as_slice()) {
            Some([Some(Expr::Table(_))]) => true,
            Some([Some(Expr::Var(other))]) if *other != v => {
                self.fresh_table_var(*other, scope, depth + 1)
            }
            Some([Some(Expr::Call { func, args })])
                if matches!(func.as_ref(), Expr::Global(name) if name == "setmetatable")
                    && args.len() >= 2 =>
            {
                self.metatable_args_ok(&args[0], &args[1], scope, depth + 1)
            }
            _ => false,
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
            Expr::Global(name) => global_read_ok(name, self.libs.root_env),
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
                // A certified `_G` read is neutral only when the literal key
                // names a stock global or library (`_G.string`). `_G.flag` is
                // ordinary host state, exactly like the bare global `flag`, so
                // executing it in a region probe would assume a value the host
                // may set. Keep the old boundary for anything else.
                if self
                    .libs
                    .path_of(obj)
                    .is_some_and(|path| path.len() == 1 && path[0] == "_G")
                {
                    let name = match key.as_ref() {
                        Expr::Const(Literal::Str(bytes)) => {
                            String::from_utf8_lossy(bytes).into_owned()
                        }
                        _ => return false,
                    };
                    if !global_read_ok(&name, self.libs.root_env) {
                        return false;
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
                    && self.method_call_ok(obj, &method, args, scope, fn_depth)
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
                    Some(path) => self.path_call_ok(&path, args, scope, fn_depth),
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
                        Some(path) => self.path_call_ok(&path, args, scope, fn_depth),
                        None => false,
                    },
                }
            }
            _ => match self.libs.path_of(func) {
                Some(path) => self.path_call_ok(&path, args, scope, fn_depth),
                None => false,
            },
        }
    }

    /// A whitelisted call plus the callback proof for the members that invoke a
    /// function value supplied as data. `pcall` and `string.gsub` execute such
    /// a value inside the probe; a `load` result is a chunk whose body never
    /// passed the closure proof, so it must not be treated as inert.
    fn path_call_ok(
        &mut self,
        path: &[String],
        args: &[Expr],
        scope: &BTreeSet<VarId>,
        fn_depth: u32,
    ) -> bool {
        if !self.call_ok(path, args, scope) {
            return false;
        }
        if path.len() == 1 && path[0] == "pcall" {
            return match args.first() {
                Some(callback) => self.callback_ok(callback, scope, fn_depth),
                None => true,
            };
        }
        if path.len() == 2 && path[0] == "string" && path[1] == "gsub" {
            return match args.get(2) {
                Some(callback) => self.callback_ok(callback, scope, fn_depth),
                None => true,
            };
        }
        true
    }

    /// A value that a whitelisted higher-order member may call. Only a closure
    /// literal (or a single-assignment local of one) has its body proven; plain
    /// data is safe because the member either replaces text with it or fails.
    /// A call expression is refused: `load("...")` produces an unproven chunk.
    fn callback_ok(
        &mut self,
        e: &Expr,
        scope: &BTreeSet<VarId>,
        fn_depth: u32,
    ) -> bool {
        let _ = scope;
        match e {
            Expr::Closure(fid) => self.function_ok(*fid, fn_depth),
            Expr::Const(_) | Expr::Table(_) => true,
            Expr::Global(name) => callback_global_ok(name),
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
                    Some(Expr::Const(_)) | Some(Expr::Table(_)) => true,
                    Some(Expr::Global(name)) => callback_global_ok(&name),
                    _ => false,
                }
            }
            // A library path or a table field could be a function, but its body
            // is not proven by the expression check.
            _ => false,
        }
    }

    /// A call from the fold whitelist, plus the array mutators a decoder
    /// normally uses on a table it built itself. Mutating a local table is
    /// deterministic and the serialiser captures the resulting contents, so
    /// only the destination root has to be proven local: a library alias (or a
    /// global) would change a shared table.
    fn call_ok(&self, path: &[String], args: &[Expr], scope: &BTreeSet<VarId>) -> bool {
        // Attaching a metatable is deterministic when both tables are fresh
        // and the metatable is built only from literals and other fresh
        // literal tables. Nothing outside the region can then reach the
        // metatable to observe its identity, and no function can run through
        // an implicit metamethod lookup.
        if path.len() == 1 && path[0] == "setmetatable" {
            return self.metatable_call_ok(args, scope);
        }
        // Reading the metatable of a table this scope constructed cannot
        // expose a shared table: the metatable is either nil or the literal a
        // proven setmetatable installed. A write through the returned table is
        // still refused by index_write_ok, and a live result that shares an
        // identity is refused by the replayer.
        if path.len() == 1 && path[0] == "getmetatable" {
            return args.len() == 1
                && match &args[0] {
                    Expr::Var(v) => {
                        scope.contains(v)
                            && self.libs.path_of_var(*v).is_none()
                            && self.fresh_table_var(*v, scope, 0)
                    }
                    _ => false,
                };
        }
        // Every member that writes a table names the argument it writes here.
        // `table.move` writes its optional destination (the fifth argument),
        // which defaults to the source. `rawset` writes one raw cell and never
        // consults a metatable, so a fresh local table stays deterministic;
        // Lua rejects any other arity before it touches the table.
        // `table.sort` has no comparator here: equal keys are unordered, but
        // distinct scalars (or equal scalars, which are indistinguishable)
        // serialise to the same sequence.
        let mutated: Vec<usize> = match path.join(".").as_str() {
            "table.insert" | "table.remove" | "table.clear" => vec![0],
            "table.move" => vec![if args.len() >= 5 { 4 } else { 0 }],
            "table.sort" => {
                if args.len() != 1 {
                    return false;
                }
                vec![0]
            }
            "rawset" => {
                if args.len() != 3 {
                    return false;
                }
                vec![0]
            }
            _ => return call_path_ok(path, args, self.libs.root_env),
        };
        mutated
            .iter()
            .all(|index| {
                args.get(*index)
                    .is_some_and(|arg| self.fresh_table_arg(arg, scope, 0))
            })
    }

    /// `setmetatable(target, metatable)` where the target is a fresh table and
    /// the metatable is a fresh value built only from literals.
    ///
    /// The target may be an inline constructor or a local that is never
    /// replaced; the metatable may be an inline constructor or a local whose
    /// only read in the whole module is this argument. Either way no other
    /// binding names the metatable, so rebuilding it cannot change an identity
    /// the suffix could observe. A metatable entry is again restricted to a
    /// literal or such a fresh table: a library table, a global or a closure
    /// would either be duplicated under a new identity or run code the region
    /// proof never saw.
    fn metatable_call_ok(&self, args: &[Expr], scope: &BTreeSet<VarId>) -> bool {
        // Extra arguments are evaluated and discarded by the reference
        // implementation, so their side effects are just part of the region.
        let (Some(target), Some(metatable)) = (args.first(), args.get(1)) else {
            return false;
        };
        self.metatable_args_ok(target, metatable, scope, 0)
    }

    /// The shared proof behind a `setmetatable` call and a local initialised
    /// from one: the target is fresh and the metatable is built only from
    /// literals. `depth` bounds the alias chain the target may follow.
    fn metatable_args_ok(
        &self,
        target: &Expr,
        metatable: &Expr,
        scope: &BTreeSet<VarId>,
        depth: u32,
    ) -> bool {
        let target_ok = match target {
            Expr::Table(_) => true,
            Expr::Var(_) => self.fresh_table_arg(target, scope, depth),
            _ => false,
        };
        target_ok && self.literal_metatable_expr(metatable, scope, 0)
    }

    /// A table expression that rebuilds to an identical, otherwise
    /// unreachable value: literals, constructors of such values, and locals
    /// that are defined once, read only here and never captured.
    fn literal_metatable_expr(
        &self,
        e: &Expr,
        scope: &BTreeSet<VarId>,
        depth: u32,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        match e {
            Expr::Const(_) => true,
            Expr::Table(entries) => entries
                .iter()
                .all(|entry| match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        self.literal_metatable_expr(value, scope, depth + 1)
                    }
                    TableEntry::Indexed { key, value } => {
                        matches!(key, Expr::Const(_))
                            && self.literal_metatable_expr(value, scope, depth + 1)
                    }
                }),
            Expr::Var(v) => {
                if !scope.contains(v) || self.libs.path_of_var(*v).is_some() {
                    return false;
                }
                let Some(facts) = self.facts.vars.get(*v as usize) else {
                    return false;
                };
                // Exactly one initialiser and exactly one read, which is
                // this argument. A second consumer (including a field write
                // through an alias), a capture or a reassignment would raise
                // one of these counts.
                if facts.defs != 1 || facts.reads != 1 || facts.captured || facts.captured_write
                {
                    return false;
                }
                match self.defs.get(v).map(|writes| writes.as_slice()) {
                    Some([Some(Expr::Table(entries))]) => entries.iter().all(|entry| match entry {
                        TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                            self.literal_metatable_expr(value, scope, depth + 1)
                        }
                        TableEntry::Indexed { key, value } => {
                            matches!(key, Expr::Const(_))
                                && self.literal_metatable_expr(value, scope, depth + 1)
                        }
                    }),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// A direct local this scope declared as a fresh table constructor and that
    /// can never be a library alias. A nested base or a parameter could hold a
    /// shared table at the call site; mutating it would not survive the
    /// replacement.
    fn fresh_table_arg(&self, arg: &Expr, scope: &BTreeSet<VarId>, depth: u32) -> bool {
        let Expr::Var(root) = arg else {
            return false;
        };
        if !scope.contains(root) || self.libs.path_of_var(*root).is_some() {
            return false;
        }
        self.fresh_table_var(*root, scope, depth)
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

    /// Register the loop variables of a validated `string.gmatch` iterator for
    /// the duration of its body. Returns the vars that were newly bound.
    fn bind_gmatch_vars(&mut self, exprs: &[Expr], vars: &[VarId]) -> Vec<VarId> {
        let [head] = exprs else {
            return Vec::new();
        };
        let gmatch = match head {
            Expr::MethodCall { method, .. } => method.as_slice() == b"gmatch",
            Expr::Call { func, .. } => {
                self.libs.path_of(func).is_some_and(|path| {
                    path.len() == 2 && path[0] == "string" && path[1] == "gmatch"
                })
            }
            _ => false,
        };
        if !gmatch {
            return Vec::new();
        }
        let mut bound = Vec::new();
        for var in vars {
            if self.gmatch_vars.insert(*var) {
                bound.push(*var);
            }
        }
        bound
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
    fn method_call_ok(
        &mut self,
        obj: &Expr,
        name: &str,
        args: &[Expr],
        scope: &BTreeSet<VarId>,
        fn_depth: u32,
    ) -> bool {
        // String formatting and dumping observe the host representation of
        // values, which a folded literal cannot reproduce.
        if matches!(name, "format" | "dump") {
            return false;
        }
        let receiver_ok = if let Some(path) = self.libs.path_of(obj) {
            let mut member = path;
            member.push(name.to_string());
            LibraryKnowledge::call_is_foldable(&member)
        } else {
            self.provably_string(obj, 0)
                && LibraryKnowledge::call_is_foldable(&["string".to_string(), name.to_string()])
        };
        if !receiver_ok {
            return false;
        }
        // `s:gsub(pattern, replacement)`: the replacement is positional index 1
        // in the method form (the subject is the receiver).
        if name == "gsub" {
            if let Some(callback) = args.get(1) {
                return self.callback_ok(callback, scope, fn_depth);
            }
        }
        true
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
                if self.gmatch_vars.contains(v) {
                    return true;
                }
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

/// A global that may be called by `pcall` or `string.gsub` without touching
/// shared state. Mutators (`setmetatable`, `rawset`, table.*) and `load` are
/// excluded; the latter compiles a chunk the closure proof never saw. The
/// iterators `next`, `pairs` and `ipairs` are excluded too: a returned key or
/// function value would encode an unspecified table order.
fn callback_global_ok(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "error"
            | "type"
            | "tostring"
            | "tonumber"
            | "rawget"
            | "rawlen"
            | "rawequal"
            | "select"
            | "unpack"
            | "assert"
    )
}

fn global_read_ok(name: &str, root_env: bool) -> bool {
    ALLOWED_GLOBALS.contains(&name)
        || ABORT_GLOBALS.contains(&name)
        // Taking the value of a standard function executes nothing; only a call
        // runs it, and every call is still gated by `call_path_ok`. A loader
        // aliases `next` and `pairs` next to the other standard functions, so
        // the aliases must stay in the neutral prefix even though calling them
        // is refused (their iteration order is unspecified).
        || matches!(name, "next" | "pairs")
        // Output and numeric conversion are deterministic on primitives; a
        // table representation is caught later by the identity check.
        || matches!(name, "print" | "load" | "loadstring" | "tostring" | "tonumber")
        // The certificate proves the module only reads the stock global table
        // through these names, so holding the value is as neutral as holding
        // any other library table.
        || (root_env && matches!(name, "_G" | "getfenv"))
}

fn call_path_ok(path: &[String], args: &[Expr], root_env: bool) -> bool {
    let joined = path.join(".");
    match joined.as_str() {
        // Direct output is replayed as a literal print.
        "print" => true,
        // Loading is a deterministic parse when the source is a literal.
        "load" | "loadstring" => crate::program::literal_load_source(&joined, args).is_some(),
        // A certified zero-argument `getfenv()` is a read of the stock global
        // table, like `_G`. A level argument names an environment this chunk
        // does not own, and replacing an environment changes shared state.
        "getfenv" => root_env && args.is_empty(),
        "setfenv" => false,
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

/// Split a live table into its array part and the remaining keyed part.
///
/// The array part is replayed slot by slot, including nil holes, because a
/// list field sizes the array even when its value is nil: `{1, nil, 3}` has
/// border 3, and dropping the hole would replay a table with a different
/// length. A positive integer key in the hash part is replayed as an explicit
/// `[k] = v` field, which rebuilds the same array/hash split as the live
/// table. A key that falls inside the array part cannot be expressed without
/// duplicating a list field, so such a table (which the runtime never builds)
/// is refused. A metatable is handled by the caller, which rebuilds it with an
/// explicit setmetatable call.
fn table_slots(table: &Table) -> Option<(Vec<&Value>, Vec<(&LuaKey, &Value)>)> {
    // A readonly table rejects writes, which a constructor cannot reproduce.
    if table.readonly {
        return None;
    }
    let list: Vec<&Value> = table.array.iter().collect();
    let size = list.len() as i64;
    let mut rest = Vec::new();
    for (key, value) in &table.hash {
        if value.is_nil() {
            continue;
        }
        if let LuaKey::Int(k) = key {
            if *k >= 1 && *k <= size {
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
/// it. Primitives become literals, tables become constructors and a literal
/// metatable is reattached with `setmetatable(...)`; `seen` records every table
/// pointer, so a shared subtable, a shared metatable or a cycle is refused
/// instead of being silently duplicated into distinct identities.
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
        let mut expr = Expr::Table(entries);
        if let Some(metatable) = borrowed.metatable.clone() {
            // A weak table's contents depend on collection, which the runtime
            // does not model and no replay can reproduce.
            if !metatable.borrow().get_str("__mode").is_nil() {
                return None;
            }
            *bytes += 8;
            if *bytes > MAX_RESULT_BYTES {
                return None;
            }
            // The metatable is rebuilt as a distinct constructor and inserted
            // into `seen`, so a metatable that is also reachable elsewhere
            // (a second live table, a field of this one, or a cycle) refuses
            // instead of silently duplicating an observable identity.
            let rebuilt = value_expr_at(&Value::Table(metatable), seen, bytes, depth + 1)?;
            expr = Expr::Call {
                func: Box::new(Expr::Global("setmetatable".into())),
                args: vec![expr, rebuilt],
            };
        }
        return Some(expr);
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
    fn a_table_with_a_hole_replays_its_exact_geometry() {
        let mut table = dense();
        table.set(LuaKey::Int(2), Value::Nil);
        // The nil list field still sizes the array part, so `#t` stays 3.
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        let expr = value_expr(&table_value(table), &mut seen, &mut bytes)
            .expect("a holed table is replayable");
        match expr {
            Expr::Table(entries) => {
                assert_eq!(entries.len(), 3);
                assert!(matches!(entries[0], TableEntry::Value(Expr::Const(Literal::Int(1)))));
                assert!(matches!(entries[1], TableEntry::Value(Expr::Const(Literal::Nil))));
                assert!(matches!(entries[2], TableEntry::Value(Expr::Const(Literal::Int(3)))));
            }
            other => panic!("expected a table constructor, got {other:?}"),
        }
    }

    #[test]
    fn an_integer_key_past_the_array_part_replays_as_a_key() {
        let mut table = dense();
        table.set(LuaKey::Int(5), Value::Int(5));
        // The array stays [1, 2, 3] and the key stays in the hash part, so
        // `#t` is still 2 while `t[5]` is 5.
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        let expr = value_expr(&table_value(table), &mut seen, &mut bytes).expect("sparse key");
        match expr {
            Expr::Table(entries) => match entries.as_slice() {
                [
                    TableEntry::Value(Expr::Const(Literal::Int(1))),
                    TableEntry::Value(Expr::Const(Literal::Int(2))),
                    TableEntry::Value(Expr::Const(Literal::Int(3))),
                    TableEntry::Indexed { key, value },
                ] => {
                    assert!(matches!(key, Expr::Const(Literal::Int(5))));
                    assert!(matches!(value, Expr::Const(Literal::Int(5))));
                }
                other => panic!("unexpected entries: {other:?}"),
            },
            other => panic!("expected a table constructor, got {other:?}"),
        }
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

    fn with_metatable(table: Table, metatable: Table) -> Value {
        let mut table = table;
        table.metatable = Some(std::rc::Rc::new(std::cell::RefCell::new(metatable)));
        table_value(table)
    }

    #[test]
    fn a_literal_metatable_is_rebuilt_with_setmetatable() {
        let mut meta = Table::new();
        meta.set_str("__index", table_value(dense()));
        meta.set_str("__name", Value::str("Point"));
        let value = with_metatable(dense(), meta);
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        let expr = value_expr(&value, &mut seen, &mut bytes).expect("a literal metatable");
        match expr {
            Expr::Call { func, args } => {
                assert!(matches!(*func, Expr::Global(ref name) if name.as_str() == "setmetatable"));
                assert_eq!(args.len(), 2);
                assert!(matches!(&args[0], Expr::Table(_)));
                match &args[1] {
                    Expr::Table(entries) => assert_eq!(entries.len(), 2),
                    other => panic!("expected a metatable constructor, got {other:?}"),
                }
            }
            other => panic!("expected a setmetatable call, got {other:?}"),
        }
    }

    #[test]
    fn a_shared_metatable_is_not_duplicated() {
        let metatable = std::rc::Rc::new(std::cell::RefCell::new(Table::new()));
        let mut first = Table::new();
        first.metatable = Some(metatable.clone());
        let mut second = Table::new();
        second.metatable = Some(metatable);
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&table_value(first), &mut seen, &mut bytes).is_some());
        // Rebuilding the second table would create a distinct metatable, and
        // two live values that share one would no longer compare equal.
        assert!(value_expr(&table_value(second), &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn a_weak_metatable_is_refused() {
        let mut meta = Table::new();
        meta.set_str("__mode", Value::str("k"));
        let value = with_metatable(Table::new(), meta);
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        // The runtime does not collect, so a replay would promise weakness the
        // probe never observed.
        assert!(value_expr(&value, &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn a_metatable_with_a_non_literal_field_is_refused() {
        let mut meta = Table::new();
        meta.set_str(
            "__index",
            Value::Buffer(std::rc::Rc::new(std::cell::RefCell::new(Vec::new()))),
        );
        let value = with_metatable(Table::new(), meta);
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&value, &mut seen, &mut bytes).is_none());
    }

    #[test]
    fn a_table_that_is_its_own_metatable_is_refused() {
        let table: std::rc::Rc<std::cell::RefCell<Table>> =
            std::rc::Rc::new(std::cell::RefCell::new(Table::new()));
        table.borrow_mut().metatable = Some(table.clone());
        let mut seen = BTreeSet::new();
        let mut bytes = 0;
        assert!(value_expr(&Value::Table(table), &mut seen, &mut bytes).is_none());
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
