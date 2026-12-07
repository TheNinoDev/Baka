//! Bounded numeric-loop unrolling.
//!
//! Obfuscated payloads often build their result in a short `for` or `while`
//! loop whose bounds are literal integers. When the script also prints or
//! writes something, whole-program evaluation cannot replace the chunk, so the
//! loop survives even though every iteration is statically known.
//!
//! This pass proves a numeric loop bounded and small, then emits one copy of
//! the body per iteration with the loop variable substituted by the literal it
//! would have carried. A `while` loop qualifies when its condition compares an
//! induction cell with a literal bound and the cell has a proven literal
//! initial value from the same block, and its body contains a single
//! `cell = cell + step` update. The cell is a local, or a literal field of a
//! local table that is a confined constructor (one constructor definition,
//! literal-key uses only, no escape); the field form unrolls a VM whose `pc`
//! lives in `state.i`. The precondition is deliberately strict:
//!
//! * start, limit and step are integer literals and the trip count is at most
//!   [`MAX_ITERATIONS`];
//! * the cell is never assigned elsewhere inside the body;
//! * every index through a field cell's table names a literal key, and no
//!   statement replaces the table itself;
//! * no `goto` or label occurs in a loop body, and no `break`/`continue` at the
//!   loop's own level can leave the unrolled region; a backward-goto loop
//!   admits only its own label and trailing back edge, and no `return`,
//!   `break`, `continue`, nested loop or other jump may occur in its region;
//! * no closure captures the loop variable or a variable declared by the body,
//!   because sibling copies would otherwise share one frame cell.
//!
//! Bodies that declare locals are wrapped in `do ... end` so each copy has its
//! own lexical scope. Closures that capture only outer variables remain valid:
//! every copy still captures the same outer cell, exactly like the loop would.
//!
//! A loop written as a label plus a trailing conditional back edge is unrolled
//! directly, before the goto is rewritten into a `while`: the body runs once,
//! then the back edge decides whether to repeat. This recovers VMs whose
//! counter test trails the body instead of guarding its entry.

use crate::library::LibraryKnowledge;
use crate::tables::{literal_table, normalize_key, table_entries, Key};
use baka_ir::*;
use baka_parser::BinOp;
use std::collections::{BTreeMap, BTreeSet};

/// Facts proven for the block currently being scanned: integer locals and
/// integer fields of a confined local table. Only single-definition values that
/// no closure can mutate are tracked.
#[derive(Clone, Default)]
struct Env {
    vars: BTreeMap<VarId, i64>,
    fields: BTreeMap<(VarId, Key), i64>,
}

impl Env {
    /// Drop every fact the unrolled region could have invalidated: written
    /// locals and every tracked field of a written table. Facts about
    /// untouched locals stay valid and let a following loop start from the
    /// literal value this one left behind.
    fn forget(&mut self, vars: &BTreeSet<VarId>, roots: &BTreeSet<VarId>) {
        for var in vars {
            self.vars.remove(var);
        }
        self.fields
            .retain(|(root, _), _| !vars.contains(root) && !roots.contains(root));
    }
}

/// Backward-goto references in one function body. A label is a candidate only
/// when it is defined once and targeted by exactly one goto, so removing it
/// cannot change a jump elsewhere in the function.
#[derive(Default)]
struct GotoUses {
    gotos: BTreeMap<String, u32>,
    labels: BTreeMap<String, u32>,
}

fn goto_uses(block: &Block) -> GotoUses {
    let mut uses = GotoUses::default();
    baka_analysis::walk::each_block(block, &mut |block| {
        for statement in &block.stmts {
            match &statement.kind {
                StmtKind::Goto(name) => *uses.gotos.entry(name.clone()).or_default() += 1,
                StmtKind::Label(name) => *uses.labels.entry(name.clone()).or_default() += 1,
                _ => {}
            }
        }
    });
    uses
}

/// The induction cell of an unrolled numeric loop: either a local or a literal
/// field of a confined table (`state.i`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Cell {
    Var(VarId),
    Field { root: VarId, key: Key },
}

/// Hard cap on emitted copies. Unrolling exists to expose constants, not to
/// turn a real loop into a megabyte of source.
const MAX_ITERATIONS: i128 = 512;

/// Cap for loops whose body can have observable effects (calls, global writes).
/// Beyond this size the loop is more readable than its expansion, so only a
/// body that is pure local computation may use the extended budget.
const MAX_PLAIN_ITERATIONS: i128 = 16;

/// Hard cap on the statements produced by one loop. Nested bounded loops are
/// unrolled before their parent, so this also bounds multiplicative blow-up.
const MAX_EMITTED_STATEMENTS: i128 = 4096;

#[derive(Default)]
pub struct UnrollStats {
    pub loops: u64,
    pub iterations: u64,
}

pub fn run(module: &mut Module) -> UnrollStats {
    let captured = captured_vars(module);
    let libraries = LibraryKnowledge::analyze(module);
    let ipairs = ipairs_facts(module);
    // A literal table that never escapes can be mutated only through its own
    // name, so the forward walk below sees every write that changes a field.
    let confined = crate::tableflow::confined_literal_tables(module);
    let confined: BTreeSet<VarId> = confined.keys().copied().collect();
    let mut stats = UnrollStats::default();
    for index in 0..module.functions.len() {
        let mut body = std::mem::take(&mut module.functions[index].body);
        let gotos = goto_uses(&body);
        let env = Env::default();
        unroll_block(
            &mut body, &captured, &libraries, &ipairs, &confined, &gotos, &env, &mut stats,
        );
        module.functions[index].body = body;
    }
    stats
}

/// Every variable captured by any function in the module. A variable declared
/// inside a body that appears here cannot be duplicated safely.
fn captured_vars(module: &Module) -> BTreeSet<VarId> {
    module
        .functions
        .iter()
        .flat_map(|f| f.upvalues.iter().copied())
        .collect()
}

fn unroll_block(
    block: &mut Block,
    captured: &BTreeSet<VarId>,
    libraries: &LibraryKnowledge,
    ipairs: &IpairsFacts,
    confined: &BTreeSet<VarId>,
    gotos: &GotoUses,
    parent: &Env,
    stats: &mut UnrollStats,
) {
    let mut env = parent.clone();
    let mut out: Vec<Statement> = Vec::with_capacity(block.stmts.len());
    let mut queue: std::collections::VecDeque<Statement> = block.stmts.drain(..).collect();
    while let Some(mut stmt) = queue.pop_front() {
        // A label followed by a body and a trailing `if cond then goto label`
        // is a do-while loop written with control flow. A proven literal
        // counter turns it into straight-line copies.
        if let StmtKind::Label(name) = &stmt.kind {
            let name = name.clone();
            let span = stmt.span;
            if let Some((copies, consumed, iterations)) = unroll_goto(
                &name,
                queue.make_contiguous(),
                &mut env,
                captured,
                libraries,
                gotos,
                span,
            ) {
                stats.loops += 1;
                stats.iterations += iterations;
                out.extend(copies);
                queue.drain(..consumed);
                continue;
            }
        }
        let mut written = BTreeSet::new();
        collect_assigned(&stmt, &mut written);
        let mut written_fields = BTreeSet::new();
        let mut written_roots = BTreeSet::new();
        collect_written_fields(&stmt, &mut written_fields, &mut written_roots);
        match &mut stmt.kind {
            StmtKind::Do(body) => {
                unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats)
            }
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches.iter_mut() {
                    unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                }
                if let Some(body) = else_block {
                    unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                }
            }
            StmtKind::While { cond, body } => {
                unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                let span = stmt.span;
                if let Some((copies, iterations)) =
                    unroll_while(cond, body, libraries, &env, captured, span)
                {
                    stats.loops += 1;
                    stats.iterations += iterations;
                    out.extend(copies);
                    env = Env::default();
                    continue;
                }
            }
            StmtKind::Repeat { body, cond } => {
                unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                let span = stmt.span;
                if let Some((copies, iterations)) =
                    unroll_repeat(cond, body, libraries, &env, captured, span)
                {
                    stats.loops += 1;
                    stats.iterations += iterations;
                    out.extend(copies);
                    env = Env::default();
                    continue;
                }
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                let span = stmt.span;
                if let Some((copies, iterations)) =
                    unroll_ipairs(vars, exprs, body, captured, ipairs, libraries, span)
                {
                    stats.loops += 1;
                    stats.iterations += iterations;
                    out.extend(copies);
                    env = Env::default();
                    continue;
                }
                if let Some((copies, iterations)) =
                    unroll_gmatch(vars, exprs, body, captured, libraries, span)
                {
                    stats.loops += 1;
                    stats.iterations += iterations;
                    out.extend(copies);
                    env = Env::default();
                    continue;
                }
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                unroll_block(body, captured, libraries, ipairs, confined, gotos, &env, stats);
                let span = stmt.span;
                if let Some(copies) =
                    unroll_loop(*var, start, limit, step.as_ref(), body, captured, libraries, span)
                {
                    stats.loops += 1;
                    stats.iterations += copies.len() as u64;
                    out.extend(copies);
                    env = Env::default();
                    continue;
                }
            }
            _ => {}
        }
        for var in &written {
            env.vars.remove(var);
            env.fields.retain(|(root, _), _| root != var);
        }
        for field in &written_fields {
            env.fields.remove(field);
        }
        for root in &written_roots {
            env.fields.retain(|(r, _), _| r != root);
        }
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                if let (1, Some(value)) = (vars.len(), single(values)) {
                    if let Some(value) = int_literal(value) {
                        env.vars.insert(vars[0], value);
                    }
                    // A constructor of a confined local table seeds its literal
                    // integer fields, so a loop cursor such as `state.i` has a
                    // proven initial value.
                    if confined.contains(&vars[0]) {
                        if let Some(table) = table_entries(value).and_then(|entries| literal_table(entries)) {
                            for (key, literal) in table {
                                if let Literal::Int(i) = literal {
                                    env.fields.insert((vars[0], key), i);
                                }
                            }
                        }
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                if let (1, Some(value)) = (targets.len(), single(values)) {
                    if let (Place::Var(var), Some(value)) = (&targets[0], int_literal(value)) {
                        env.vars.insert(*var, value);
                    } else if let (Place::Index { obj, key }, Some(value)) =
                        (&targets[0], int_literal(value))
                    {
                        if let Expr::Var(root) = obj {
                            if confined.contains(root) {
                                if let Some(key) = key
                                    .as_literal()
                                    .and_then(|literal| normalize_key(&literal))
                                {
                                    env.fields.insert((*root, key), value);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        out.push(stmt);
    }
    block.stmts = out;
}

fn single<T>(items: &[T]) -> Option<&T> {
    if items.len() == 1 {
        items.first()
    } else {
        None
    }
}

/// A direct standard-library call whose member is pure and has no mutating or
/// environment-dependent behaviour. Only proven when the module never replaced
/// a library table or one of its members.
fn call_is_pure(libraries: &LibraryKnowledge, func: &Expr) -> bool {
    if !libraries.pristine {
        return false;
    }
    let Some(path) = libraries.path_of(func) else {
        return false;
    };
    pure_path(&path)
}

/// A method call is pure when its receiver is provably a library table or a
/// string value and the resolved member is a pure library function. Method
/// calls on unknown receivers could invoke a user closure with side effects.
fn method_is_pure(libraries: &LibraryKnowledge, obj: &Expr, method: &[u8]) -> bool {
    if !libraries.pristine {
        return false;
    }
    let Ok(name) = std::str::from_utf8(method) else {
        return false;
    };
    if let Some(mut path) = libraries.path_of(obj) {
        path.push(name.to_string());
        return pure_path(&path);
    }
    if matches!(obj.as_const(), Some(Literal::Str(_))) {
        return pure_path(&["string".to_string(), name.to_string()]);
    }
    false
}

fn pure_path(path: &[String]) -> bool {
    if LibraryKnowledge::call_is_foldable(path) {
        return true;
    }
    // Deterministic scalar conversions used everywhere in decoders.
    matches!(
        path,
        [name] if matches!(name.as_str(), "tostring" | "tonumber" | "type" | "select" | "rawequal" | "rawlen")
    )
}

/// Whether the extended unroll budget may be used. A body that calls a
/// function or writes through a global can have observable effects, and
/// expanding it would replace a compact loop with many side effects. Pure local
/// computation, the shape of literal bytecode interpreters, may use the larger
/// budget because constant and table folding normally collapse it completely.
fn can_extend_unroll(libraries: &LibraryKnowledge, cond: &Expr, body: &Block) -> bool {
    let mut pure = true;
    let mut note = |e: &Expr| match e {
        Expr::Call { func, .. } => {
            if !call_is_pure(libraries, func) {
                pure = false;
            }
        }
        Expr::MethodCall { obj, method, .. } => {
            if !method_is_pure(libraries, obj, method) {
                pure = false;
            }
        }
        _ => {}
    };
    baka_analysis::walk::each_expr(cond, &mut note);
    baka_analysis::walk::each_block_expr(body, &mut note);
    if !pure {
        return false;
    }
    baka_analysis::walk::each_block(body, &mut |block| {
        for stmt in &block.stmts {
            if let StmtKind::Assign { targets, .. } = &stmt.kind {
                for target in targets {
                    match target {
                        Place::Global(_) => pure = false,
                        Place::Index { obj, .. } => {
                            if !root_is_local(obj) {
                                pure = false;
                            }
                        }
                        Place::Var(_) => {}
                    }
                }
            }
        }
    });
    pure
}

/// A table write is local only when the receiver chain starts at a plain local
/// variable. t[i], t[i].x and t[i][j] qualify; _G.x, math.x and f().x do not.
fn root_is_local(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_) => true,
        Expr::Index(obj, _) => root_is_local(obj),
        _ => false,
    }
}

/// A table array that a loop may iterate because no reachable expression can
/// store into it or hand it to unknown code.
pub(crate) struct IpairsFacts {
    arrays: BTreeMap<VarId, Vec<Literal>>,
    /// False when the module replaces the global ipairs function.
    builtin: bool,
}

/// Frozen dense arrays: a local with exactly one table-literal definition that
/// is only read through index expressions, the length operator or an ipairs
/// loop. The literal table passes in this crate already prove the same shape;
/// this scan adds the two read-only forms that ipairs needs.
fn ipairs_facts(module: &Module) -> IpairsFacts {
    let defs = crate::tables::collect_definitions(module);
    let mut arrays = BTreeMap::new();
    for (var, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        let Some(Some(Expr::Table(entries))) = writes.first() else {
            continue;
        };
        if let Some(values) = array_literals(entries) {
            arrays.insert(*var, values);
        }
    }
    let builtin = !module_writes_global(module, "ipairs");
    if arrays.is_empty() {
        return IpairsFacts { arrays, builtin };
    }
    let mut escaped = BTreeSet::new();
    for function in &module.functions {
        scan_frozen_block(&function.body, &arrays, &mut escaped);
    }
    for var in escaped {
        arrays.remove(&var);
    }
    IpairsFacts { arrays, builtin }
}

/// The dense prefix of a literal table constructor, as ipairs would visit it.
fn array_literals(entries: &[TableEntry]) -> Option<Vec<Literal>> {
    let table = crate::tables::literal_table(entries)?;
    let mut out = Vec::new();
    let mut index = 1i64;
    loop {
        match table.get(&crate::tables::Key::Int(index)) {
            Some(Literal::Nil) | None => break,
            Some(value) => out.push(value.clone()),
        }
        index = index.checked_add(1)?;
    }
    // An empty array yields no iteration and needs no rewrite.
    if out.is_empty() {
        return None;
    }
    Some(out)
}

fn module_writes_global(module: &Module, name: &str) -> bool {
    let mut written = false;
    for function in &module.functions {
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for stmt in &block.stmts {
                if let StmtKind::Assign { targets, .. } = &stmt.kind {
                    for target in targets {
                        if matches!(target, Place::Global(g) if g == name) {
                            written = true;
                        }
                    }
                }
            }
        });
    }
    written
}

fn scan_frozen_block(
    block: &Block,
    arrays: &BTreeMap<VarId, Vec<Literal>>,
    escaped: &mut BTreeSet<VarId>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { values, .. } => {
                for value in values {
                    scan_frozen_expr(value, arrays, escaped);
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    match target {
                        Place::Var(var) => {
                            if arrays.contains_key(var) {
                                escaped.insert(*var);
                            }
                        }
                        Place::Index { obj, key } => {
                            if let Expr::Var(var) = obj {
                                if arrays.contains_key(var) {
                                    // An index store can change any element,
                                    // including the ones ipairs would visit.
                                    escaped.insert(*var);
                                }
                            } else {
                                scan_frozen_expr(obj, arrays, escaped);
                            }
                            scan_frozen_expr(key, arrays, escaped);
                        }
                        Place::Global(_) => {}
                    }
                }
                for value in values {
                    scan_frozen_expr(value, arrays, escaped);
                }
            }
            StmtKind::Expr(expr) => scan_frozen_expr(expr, arrays, escaped),
            StmtKind::Do(inner) => scan_frozen_block(inner, arrays, escaped),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    scan_frozen_expr(cond, arrays, escaped);
                    scan_frozen_block(body, arrays, escaped);
                }
                if let Some(body) = else_block {
                    scan_frozen_block(body, arrays, escaped);
                }
            }
            StmtKind::While { cond, body } => {
                scan_frozen_expr(cond, arrays, escaped);
                scan_frozen_block(body, arrays, escaped);
            }
            StmtKind::Repeat { body, cond } => {
                scan_frozen_block(body, arrays, escaped);
                scan_frozen_expr(cond, arrays, escaped);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                scan_frozen_expr(start, arrays, escaped);
                scan_frozen_expr(limit, arrays, escaped);
                if let Some(step) = step {
                    scan_frozen_expr(step, arrays, escaped);
                }
                scan_frozen_block(body, arrays, escaped);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs {
                    if ipairs_receiver(expr).is_some_and(|var| arrays.contains_key(&var)) {
                        // The iterator reads the array in order and exposes it
                        // only through the loop variables.
                        continue;
                    }
                    scan_frozen_expr(expr, arrays, escaped);
                }
                scan_frozen_block(body, arrays, escaped);
            }
            StmtKind::Return { values } => {
                for value in values {
                    scan_frozen_expr(value, arrays, escaped);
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

fn scan_frozen_expr(
    expr: &Expr,
    arrays: &BTreeMap<VarId, Vec<Literal>>,
    escaped: &mut BTreeSet<VarId>,
) {
    match expr {
        Expr::Var(var) => {
            if arrays.contains_key(var) {
                escaped.insert(*var);
            }
        }
        Expr::Index(obj, key) => {
            if matches!(obj.as_ref(), Expr::Var(var) if arrays.contains_key(var)) {
                // A plain element read cannot change the array.
            } else {
                scan_frozen_expr(obj, arrays, escaped);
            }
            scan_frozen_expr(key, arrays, escaped);
        }
        Expr::Unary { op: baka_parser::UnOp::Len, operand } => {
            if !matches!(operand.as_ref(), Expr::Var(var) if arrays.contains_key(var)) {
                scan_frozen_expr(operand, arrays, escaped);
            }
        }
        Expr::FastPow { base, .. } => scan_frozen_expr(base, arrays, escaped),
        Expr::Call { func, args } => {
            scan_frozen_expr(func, arrays, escaped);
            for arg in args {
                scan_frozen_expr(arg, arrays, escaped);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_frozen_expr(obj, arrays, escaped);
            for arg in args {
                scan_frozen_expr(arg, arrays, escaped);
            }
        }
        Expr::Closure(_) => {}
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) => scan_frozen_expr(value, arrays, escaped),
                    TableEntry::Named { value, .. } => scan_frozen_expr(value, arrays, escaped),
                    TableEntry::Indexed { key, value } => {
                        scan_frozen_expr(key, arrays, escaped);
                        scan_frozen_expr(value, arrays, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_frozen_expr(lhs, arrays, escaped);
            scan_frozen_expr(rhs, arrays, escaped);
        }
        Expr::Unary { operand, .. } => scan_frozen_expr(operand, arrays, escaped),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_frozen_expr(inner, arrays, escaped),
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_frozen_expr(cond, arrays, escaped);
            scan_frozen_expr(then_body, arrays, escaped);
            scan_frozen_expr(else_body, arrays, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_frozen_expr(inner, arrays, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Vararg => {}
    }
}

/// The array variable of a direct ipairs(t) expression.
fn ipairs_receiver(expr: &Expr) -> Option<VarId> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    if !matches!(func.as_ref(), Expr::Global(name) if name == "ipairs") || args.len() != 1 {
        return None;
    }
    match &args[0] {
        Expr::Var(var) => Some(*var),
        _ => None,
    }
}

/// Unroll a for-i-v in ipairs(t) loop over a frozen literal array.
fn unroll_ipairs(
    vars: &[VarId],
    exprs: &[Expr],
    body: &Block,
    captured: &BTreeSet<VarId>,
    ipairs: &IpairsFacts,
    libraries: &LibraryKnowledge,
    span: baka_parser::Span,
) -> Option<(Vec<Statement>, u64)> {
    if vars.is_empty() || vars.len() > 2 || exprs.len() != 1 || !ipairs.builtin {
        return None;
    }
    let Expr::Call { func, args } = &exprs[0] else {
        return None;
    };
    if !matches!(func.as_ref(), Expr::Global(name) if name == "ipairs") || args.len() != 1 {
        return None;
    }
    let values = match &args[0] {
        Expr::Table(entries) => array_literals(entries)?,
        Expr::Var(var) => ipairs.arrays.get(var)?.clone(),
        _ => return None,
    };
    if vars.iter().any(|var| captured.contains(var) || assigns_cell(body, &Cell::Var(*var))) {
        return None;
    }
    if has_goto_or_label(body) || escapes_loop(body, false) {
        return None;
    }
    let cap = if can_extend_unroll(libraries, &Expr::int(1), body) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    if values.len() as i128 > cap {
        return None;
    }
    if (count_statements(body) as i128 + 1).saturating_mul(values.len() as i128)
        > MAX_EMITTED_STATEMENTS
    {
        return None;
    }
    let mut body_vars = BTreeSet::new();
    collect_body_vars(body, &mut body_vars);
    for var in vars {
        body_vars.remove(var);
    }
    if body_vars.iter().any(|var| captured.contains(var)) {
        return None;
    }

    let mut copies = Vec::with_capacity(values.len());
    for (offset, value) in values.iter().enumerate() {
        let mut copy = body.clone();
        substitute_block(&mut copy, &Cell::Var(vars[0]), offset as i64 + 1);
        let mut statements = Vec::with_capacity(copy.stmts.len() + 1);
        if let Some(value_var) = vars.get(1) {
            statements.push(Statement::new(
                StmtKind::Local {
                    vars: vec![*value_var],
                    values: vec![Expr::Const(value.clone())],
                },
                span,
            ));
        }
        statements.extend(copy.stmts);
        copies.push(Statement::new(StmtKind::Do(Block { stmts: statements }), span));
    }
    Some((copies, values.len() as u64))
}

/// Resolve a direct string.gmatch or string.gfind call with literal subject
/// and pattern. Alias resolution comes from LibraryKnowledge, which also
/// proves the library table and its members were never replaced.
fn gmatch_literals<'a>(
    expr: &'a Expr,
    libraries: &LibraryKnowledge,
) -> Option<(&'a [u8], &'a [u8])> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    if !libraries.pristine || args.len() != 2 {
        return None;
    }
    let path = libraries.path_of(func)?;
    // string.gfind is the Lua 5.1 alias; on a proven Luau chunk the member is
    // absent, so calling it would raise instead of producing an iterator.
    let is_gmatch = matches!(path.as_slice(), [root, name]
        if root.as_str() == "string"
            && (name.as_str() == "gmatch"
                || (name.as_str() == "gfind" && !libraries.luau)));
    if !is_gmatch {
        return None;
    }
    let Expr::Const(Literal::Str(source)) = &args[0] else {
        return None;
    };
    let Expr::Const(Literal::Str(pattern)) = &args[1] else {
        return None;
    };
    Some((source, pattern))
}

/// Unroll a for-in string.gmatch(subject, pattern) loop whose subject and
/// pattern are literal strings.
///
/// The iterator reaches the end when the sandbox's pattern engine says the
/// literal pattern has no further match, so the complete iteration sequence is
/// statically known. Each iteration declares the loop variables from the
/// captures (or from the whole match when the pattern has no capture) and then
/// runs a copy of the body. A body that could escape the loop, a captured loop
/// variable and an oversized expansion refuse the rewrite.
fn unroll_gmatch(
    vars: &[VarId],
    exprs: &[Expr],
    body: &Block,
    captured: &BTreeSet<VarId>,
    libraries: &LibraryKnowledge,
    span: baka_parser::Span,
) -> Option<(Vec<Statement>, u64)> {
    if vars.is_empty() || exprs.len() != 1 {
        return None;
    }
    let (source, pattern) = gmatch_literals(&exprs[0], libraries)?;
    if vars.iter().any(|var| captured.contains(var)) {
        return None;
    }
    if has_goto_or_label(body) || escapes_loop(body, false) {
        return None;
    }
    let cap = if can_extend_unroll(libraries, &Expr::Const(Literal::Bool(true)), body) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    let matches =
        baka_runtime::pattern::gmatch_all(source, pattern, cap as usize + 1, libraries.luau).ok()?;
    if matches.len() as i128 > cap {
        return None;
    }
    if (count_statements(body) as i128 + 1).saturating_mul(matches.len() as i128)
        > MAX_EMITTED_STATEMENTS
    {
        return None;
    }
    let mut body_vars = BTreeSet::new();
    collect_body_vars(body, &mut body_vars);
    for var in vars {
        body_vars.remove(var);
    }
    if body_vars.iter().any(|var| captured.contains(var)) {
        return None;
    }

    let mut copies = Vec::with_capacity(matches.len());
    for found in &matches {
        let mut values = Vec::new();
        if found.captures.is_empty() {
            values.push(Literal::Str(found.whole(source).to_vec()));
        } else {
            for capture in &found.captures {
                match capture {
                    Some(baka_runtime::pattern::CaptureValue::Text(bytes)) => {
                        values.push(Literal::Str(bytes.clone()));
                    }
                    Some(baka_runtime::pattern::CaptureValue::Position(position)) => {
                        values.push(Literal::Int(*position as i64 + 1));
                    }
                    // An unclosed capture is an error when the iterator yields
                    // its values, so the loop cannot be unrolled here.
                    None => return None,
                }
            }
        }
        values.truncate(vars.len());
        let mut statements = Vec::with_capacity(body.stmts.len() + 1);
        statements.push(Statement::new(
            StmtKind::Local {
                vars: vars.to_vec(),
                values: values.into_iter().map(Expr::Const).collect(),
            },
            span,
        ));
        statements.extend(body.stmts.iter().cloned());
        copies.push(Statement::new(StmtKind::Do(Block { stmts: statements }), span));
    }
    Some((copies, matches.len() as u64))
}

fn int_literal(expr: &Expr) -> Option<i64> {
    match expr.as_const()? {
        Literal::Int(value) => Some(*value),
        _ => None,
    }
}

fn unroll_loop(
    var: VarId,
    start: &Expr,
    limit: &Expr,
    step: Option<&Expr>,
    body: &Block,
    captured: &BTreeSet<VarId>,
    libraries: &LibraryKnowledge,
    span: baka_parser::Span,
) -> Option<Vec<Statement>> {
    let first = int_literal(start)? as i128;
    let last = int_literal(limit)? as i128;
    let step = match step {
        None => 1,
        Some(expr) => int_literal(expr)? as i128,
    };
    if step == 0 {
        return None;
    }

    let count = if step > 0 {
        if last < first {
            0
        } else {
            (last - first) / step + 1
        }
    } else if last > first {
        0
    } else {
        (first - last) / -step + 1
    };
    let cap = if can_extend_unroll(libraries, limit, body) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    if count > cap {
        return None;
    }
    if (count_statements(body) as i128).saturating_mul(count) > MAX_EMITTED_STATEMENTS {
        return None;
    }

    // Control flow that would leave the unrolled region is refused. A return is
    // safe: later copies are simply not executed, just like later iterations.
    if has_goto_or_label(body) || escapes_loop(body, false) {
        return None;
    }
    if assigns_cell(body, &Cell::Var(var)) {
        return None;
    }

    let mut body_vars = BTreeSet::new();
    collect_body_vars(body, &mut body_vars);
    body_vars.insert(var);
    if body_vars.iter().any(|v| captured.contains(v)) {
        return None;
    }

    let declares_locals = body_vars.iter().any(|v| *v != var);
    let mut values = Vec::with_capacity(count as usize);
    for index in 0..count {
        let value = first + step * index;
        if value < i64::MIN as i128 || value > i64::MAX as i128 {
            return None;
        }
        values.push(value as i64);
    }

    let mut copies = Vec::with_capacity(values.len());
    for value in values {
        let mut copy = body.clone();
        substitute_block(&mut copy, &Cell::Var(var), value);
        if declares_locals {
            copies.push(Statement::new(StmtKind::Do(copy), span));
        } else {
            copies.extend(copy.stmts);
        }
    }
    Some(copies)
}

/// Try to turn a bounded while loop into its iterations. The condition must
/// compare a local with a literal bound, the body must end in the matching
/// increment, and no other statement may assign the induction variable.
fn unroll_while(
    cond: &Expr,
    body: &Block,
    libraries: &LibraryKnowledge,
    env: &Env,
    captured: &BTreeSet<VarId>,
    span: baka_parser::Span,
) -> Option<(Vec<Statement>, u64)> {
    // A while-true loop whose first statement exits on a counter bound is the
    // same loop as far as the counter is concerned: unroll the body with the
    // negated exit condition and drop the guard.
    let mut guarded_body = None;
    let effective = if matches!(cond.as_const(), Some(Literal::Bool(true))) {
        let (exit, rest) = leading_exit_guard(body)?;
        guarded_body = Some(rest);
        negate_comparison(&exit)?
    } else {
        cond.clone()
    };
    let body = guarded_body.as_ref().unwrap_or(body);
    let (cell, op, bound) = compare_with_literal(&effective)?;
    if !cell_is_safe(&cell, captured) {
        return None;
    }
    if let Cell::Field { root, .. } = &cell {
        // A computed index through the same table could alias the cursor, so
        // every access has to name a literal key.
        if !root_indexes_are_literal(body, *root) {
            return None;
        }
    }
    let first = cell_value(&cell, env)? as i128;
    let bound = bound as i128;

    // The increment may sit before, after or in the middle of the body. The
    // statements before it observe the current value; the statements after it
    // observe the incremented value, exactly like the loop body would.
    let (position, step) = body
        .stmts
        .iter()
        .enumerate()
        .find_map(|(index, stmt)| increment_step(stmt, &cell).map(|step| (index, step)))?;
    if step == 0 {
        return None;
    }
    if !matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return None;
    }
    let (before, after) = body.stmts.split_at(position);
    let after = &after[1..];
    let before_block = Block { stmts: before.to_vec() };
    let after_block = Block { stmts: after.to_vec() };
    // No other statement may touch the counter, and control flow that would
    // leave the copied region has no meaning once the loop is gone.
    if assigns_cell(&before_block, &cell) || assigns_cell(&after_block, &cell) {
        return None;
    }
    if has_goto_or_label(body) || escapes_loop(body, false) {
        return None;
    }

    let cap = if can_extend_unroll(libraries, &effective, body) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    let mut values: Vec<i128> = Vec::new();
    let mut value = first;
    while compare(value, op, bound) {
        if values.len() as i128 >= cap {
            return None;
        }
        if value < i64::MIN as i128 || value > i64::MAX as i128 {
            return None;
        }
        values.push(value);
        value += step;
    }
    if (count_statements(body) as i128).saturating_mul(values.len() as i128)
        > MAX_EMITTED_STATEMENTS
    {
        return None;
    }

    let mut body_vars = BTreeSet::new();
    collect_body_vars(body, &mut body_vars);
    if let Cell::Var(var) = cell {
        body_vars.insert(var);
    }
    if body_vars.iter().any(|v| captured.contains(v)) {
        return None;
    }
    let declares_locals = match &cell {
        Cell::Var(var) => body_vars.iter().any(|v| *v != *var),
        Cell::Field { .. } => !body_vars.is_empty(),
    };

    let mut copies = Vec::with_capacity(values.len() + 1);
    for value in &values {
        let increment = *value + step;
        if increment < i64::MIN as i128 || increment > i64::MAX as i128 {
            return None;
        }
        let mut before_copy = before_block.clone();
        substitute_block(&mut before_copy, &cell, *value as i64);
        let mut after_copy = after_block.clone();
        substitute_block(&mut after_copy, &cell, increment as i64);
        let mut iteration = before_copy.stmts;
        iteration.extend(after_copy.stmts);
        if declares_locals {
            copies.push(Statement::new(StmtKind::Do(Block { stmts: iteration }), span));
        } else {
            copies.extend(iteration);
        }
    }
    // The copies no longer contain the increment, so leave the counter at the
    // value the loop would have produced. Dead code elimination removes this
    // when nothing reads the counter afterwards.
    if let Some(last) = values.last() {
        leave_counter(&mut copies, &cell, *last + step, span);
    }
    Some((copies, values.len() as u64))
}

/// Unroll a repeat/until loop whose condition is checked after the body.
///
/// The first iteration always executes. The condition then tests the value the
/// body produced, so a counter that starts outside the bound still runs once.
fn unroll_repeat(
    cond: &Expr,
    body: &Block,
    libraries: &LibraryKnowledge,
    env: &Env,
    captured: &BTreeSet<VarId>,
    span: baka_parser::Span,
) -> Option<(Vec<Statement>, u64)> {
    let (cell, op, bound) = compare_with_literal(cond)?;
    if !cell_is_safe(&cell, captured) {
        return None;
    }
    if let Cell::Field { root, .. } = &cell {
        if !root_indexes_are_literal(body, *root) {
            return None;
        }
    }
    let first = cell_value(&cell, env)? as i128;
    let bound = bound as i128;
    if !matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return None;
    }
    let (position, step) = body
        .stmts
        .iter()
        .enumerate()
        .find_map(|(index, stmt)| increment_step(stmt, &cell).map(|step| (index, step)))?;
    if step == 0 {
        return None;
    }
    let (before, after) = body.stmts.split_at(position);
    let after = &after[1..];
    let before_block = Block { stmts: before.to_vec() };
    let after_block = Block { stmts: after.to_vec() };
    if assigns_cell(&before_block, &cell) || assigns_cell(&after_block, &cell) {
        return None;
    }
    if has_goto_or_label(body) || escapes_loop(body, false) {
        return None;
    }

    let cap = if can_extend_unroll(libraries, cond, body) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    // repeat always runs the body once, then repeats while the condition holds
    // for the value the body left behind.
    let mut values: Vec<i128> = Vec::new();
    let mut value = first;
    loop {
        if values.len() as i128 >= cap {
            return None;
        }
        if value < i64::MIN as i128 || value > i64::MAX as i128 {
            return None;
        }
        values.push(value);
        value += step;
        if compare(value, op, bound) {
            break;
        }
    }
    if (count_statements(body) as i128).saturating_mul(values.len() as i128)
        > MAX_EMITTED_STATEMENTS
    {
        return None;
    }

    let mut body_vars = BTreeSet::new();
    collect_body_vars(body, &mut body_vars);
    if let Cell::Var(var) = cell {
        body_vars.insert(var);
    }
    if body_vars.iter().any(|v| captured.contains(v)) {
        return None;
    }
    let declares_locals = match &cell {
        Cell::Var(var) => body_vars.iter().any(|v| *v != *var),
        Cell::Field { .. } => !body_vars.is_empty(),
    };

    let mut copies = Vec::with_capacity(values.len() + 1);
    for value in &values {
        let increment = *value + step;
        if increment < i64::MIN as i128 || increment > i64::MAX as i128 {
            return None;
        }
        let mut before_copy = before_block.clone();
        substitute_block(&mut before_copy, &cell, *value as i64);
        let mut after_copy = after_block.clone();
        substitute_block(&mut after_copy, &cell, increment as i64);
        let mut iteration = before_copy.stmts;
        iteration.extend(after_copy.stmts);
        if declares_locals {
            copies.push(Statement::new(StmtKind::Do(Block { stmts: iteration }), span));
        } else {
            copies.extend(iteration);
        }
    }
    if let Some(last) = values.last() {
        leave_counter(&mut copies, &cell, *last + step, span);
    }
    Some((copies, values.len() as u64))
}

/// Unroll a backward-goto loop whose continue condition tests a literal-bound
/// counter:
///
/// ~~~lua
/// ::top::
/// x = x + 1
/// sink(x)
/// if x < 4 then goto top end
/// ~~~
///
/// The body always executes once, then the trailing `if` decides whether to
/// jump back. The counter update is dropped from each copy and replaced by a
/// literal read, exactly like a `while` body: statements before it observe the
/// old value and statements after it observe the incremented value. The label
/// must be defined and targeted exactly once in the function, and the body may
/// not contain another goto, label, return, break or loop. Calls are preserved
/// in order, so a side effect inside the body runs the same number of times.
fn unroll_goto(
    label: &str,
    rest: &[Statement],
    env: &mut Env,
    captured: &BTreeSet<VarId>,
    libraries: &LibraryKnowledge,
    gotos: &GotoUses,
    span: baka_parser::Span,
) -> Option<(Vec<Statement>, usize, u64)> {
    if gotos.labels.get(label).copied() != Some(1) || gotos.gotos.get(label).copied() != Some(1) {
        return None;
    }
    let back = rest.iter().position(|statement| back_edge(statement, label))?;
    let region = &rest[..back];
    let region_block = Block { stmts: region.to_vec() };
    if !goto_region_ok(&region_block) {
        return None;
    }
    let StmtKind::If { branches, else_block } = &rest[back].kind else {
        return None;
    };
    if else_block.is_some() || branches.len() != 1 {
        return None;
    }
    let (cond, _) = &branches[0];
    let (cell, op, bound) = compare_with_literal(cond)?;
    if !matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return None;
    }
    if !cell_is_safe(&cell, captured) {
        return None;
    }
    if let Cell::Field { root, .. } = &cell {
        if !root_indexes_are_literal(&region_block, *root) {
            return None;
        }
    }
    let first = cell_value(&cell, env)?;
    let bound = bound as i128;
    let (position, step) = region
        .iter()
        .enumerate()
        .find_map(|(index, statement)| increment_step(statement, &cell).map(|step| (index, step)))?;
    if step == 0 {
        return None;
    }
    let (before, after) = region.split_at(position);
    let after = &after[1..];
    let before_block = Block { stmts: before.to_vec() };
    let after_block = Block { stmts: after.to_vec() };
    if assigns_cell(&before_block, &cell) || assigns_cell(&after_block, &cell) {
        return None;
    }

    let cap = if can_extend_unroll(libraries, cond, &region_block) {
        MAX_ITERATIONS
    } else {
        MAX_PLAIN_ITERATIONS
    };
    // Do-while: the body runs at least once, then the trailing if tests the
    // value the body left behind.
    let mut values: Vec<i128> = Vec::new();
    let mut value = first as i128;
    loop {
        if values.len() as i128 >= cap {
            return None;
        }
        if value < i64::MIN as i128 || value > i64::MAX as i128 {
            return None;
        }
        values.push(value);
        value = value.checked_add(step)?;
        if !compare(value, op, bound) {
            break;
        }
    }
    if (count_statements(&region_block) as i128).saturating_mul(values.len() as i128)
        > MAX_EMITTED_STATEMENTS
    {
        return None;
    }

    let mut body_vars = BTreeSet::new();
    collect_body_vars(&region_block, &mut body_vars);
    if let Cell::Var(var) = cell {
        body_vars.insert(var);
    }
    if body_vars.iter().any(|v| captured.contains(v)) {
        return None;
    }
    let declares_locals = match &cell {
        Cell::Var(var) => body_vars.iter().any(|v| *v != *var),
        Cell::Field { .. } => !body_vars.is_empty(),
    };

    let mut copies = Vec::with_capacity(values.len() + 1);
    for value in &values {
        let increment = *value + step;
        if increment < i64::MIN as i128 || increment > i64::MAX as i128 {
            return None;
        }
        let mut before_copy = before_block.clone();
        substitute_block(&mut before_copy, &cell, *value as i64);
        let mut after_copy = after_block.clone();
        substitute_block(&mut after_copy, &cell, increment as i64);
        let mut iteration = before_copy.stmts;
        iteration.extend(after_copy.stmts);
        if declares_locals {
            copies.push(Statement::new(StmtKind::Do(Block { stmts: iteration }), span));
        } else {
            copies.extend(iteration);
        }
    }
    if let Some(last) = values.last() {
        leave_counter(&mut copies, &cell, *last + step, span);
    }
    // The loop invalidates every fact about a local it wrote and every tracked
    // field of a table it indexed. The counter itself ends at the value the
    // emitted copies leave behind, so a following loop can start from it.
    let mut written_vars = BTreeSet::new();
    collect_assigned_block(&region_block, &mut written_vars);
    let mut written_fields = BTreeSet::new();
    let mut written_roots = BTreeSet::new();
    collect_written_fields_block(&region_block, &mut written_fields, &mut written_roots);
    env.forget(&written_vars, &written_roots);
    let last = *values.last()?;
    let final_value = last + step;
    if final_value < i64::MIN as i128 || final_value > i64::MAX as i128 {
        return None;
    }
    match cell {
        Cell::Var(var) => {
            env.vars.insert(var, final_value as i64);
        }
        Cell::Field { root, key } => {
            env.fields.insert((root, key), final_value as i64);
        }
    }
    Some((copies, back + 1, values.len() as u64))
}

fn back_edge(statement: &Statement, label: &str) -> bool {
    let StmtKind::If { branches, else_block } = &statement.kind else {
        return false;
    };
    else_block.is_none()
        && branches.len() == 1
        && branches[0].1.stmts.len() == 1
        && matches!(&branches[0].1.stmts[0].kind, StmtKind::Goto(name) if name == label)
}

/// The body of a goto loop may not leave the unrolled region or hide nested
/// control flow. Calls, assignments, `if` and `do` are fine: their effects are
/// preserved once per proven iteration.
fn goto_region_ok(block: &Block) -> bool {
    block.stmts.iter().all(|statement| match &statement.kind {
        StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Return { .. }
        | StmtKind::TypeAlias { .. }
        | StmtKind::While { .. }
        | StmtKind::Repeat { .. }
        | StmtKind::NumericFor { .. }
        | StmtKind::GenericFor { .. } => false,
        StmtKind::Do(inner) => goto_region_ok(inner),
        StmtKind::If { branches, else_block } => {
            branches.iter().all(|(_, body)| goto_region_ok(body))
                && else_block.as_ref().map_or(true, goto_region_ok)
        }
        StmtKind::Local { .. } | StmtKind::Assign { .. } | StmtKind::Expr(_) => true,
    })
}
/// A leading exit guard (`if <cond> then break end`) in a while-true body,
/// returning the exit condition and the rest of the body.
pub(crate) fn leading_exit_guard(body: &Block) -> Option<(Expr, Block)> {
    let first = body.stmts.first()?;
    let StmtKind::If { branches, else_block } = &first.kind else {
        return None;
    };
    if else_block.is_some() || branches.len() != 1 {
        return None;
    }
    let (condition, then_body) = &branches[0];
    if then_body.stmts.len() != 1 || !matches!(then_body.stmts[0].kind, StmtKind::Break) {
        return None;
    }
    Some((condition.clone(), Block { stmts: body.stmts[1..].to_vec() }))
}

/// Negate a comparison, so an exit guard (if pc > n then break end) becomes
/// the loop condition (pc <= n). Only comparisons that can be normalised to
/// a literal bound are useful; everything else refuses downstream.
pub(crate) fn negate_comparison(expr: &Expr) -> Option<Expr> {
    let Expr::Binary { op, lhs, rhs } = expr else {
        return None;
    };
    let negated = match op {
        BinOp::Lt => BinOp::Ge,
        BinOp::Le => BinOp::Gt,
        BinOp::Gt => BinOp::Le,
        BinOp::Ge => BinOp::Lt,
        _ => return None,
    };
    Some(Expr::Binary {
        op: negated,
        lhs: lhs.clone(),
        rhs: rhs.clone(),
    })
}

fn compare(value: i128, op: BinOp, bound: i128) -> bool {
    match op {
        BinOp::Lt => value < bound,
        BinOp::Le => value <= bound,
        BinOp::Gt => value > bound,
        BinOp::Ge => value >= bound,
        _ => false,
    }
}

/// Normalise a comparison such as "v < n", "state.i < n" or "n > state.i" to
/// the cell on the left, flipping the operator when the literal is on the left.
fn compare_with_literal(cond: &Expr) -> Option<(Cell, BinOp, i64)> {
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    let flipped = match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        _ => return None,
    };
    if let (Some(cell), Some(bound)) = (induction_cell(lhs), int_literal(rhs)) {
        return Some((cell, *op, bound));
    }
    if let (Some(bound), Some(cell)) = (int_literal(lhs), induction_cell(rhs)) {
        return Some((cell, flipped, bound));
    }
    None
}

/// The cell an expression reads: a local, or a literal field of a local table.
fn induction_cell(expr: &Expr) -> Option<Cell> {
    match expr {
        Expr::Var(var) => Some(Cell::Var(*var)),
        Expr::Index(obj, key) => match obj.as_ref() {
            Expr::Var(root) => key
                .as_literal()
                .and_then(|literal| normalize_key(&literal))
                .map(|key| Cell::Field { root: *root, key }),
            _ => None,
        },
        _ => None,
    }
}

/// The proven value of a cell in the current forward environment.
fn cell_value(cell: &Cell, env: &Env) -> Option<i64> {
    match cell {
        Cell::Var(var) => env.vars.get(var).copied(),
        Cell::Field { root, key } => env.fields.get(&(*root, key.clone())).copied(),
    }
}

/// The cell must not be captured by a closure, and a field's root must be a
/// confined local table whose initial contents the environment knows.
fn cell_is_safe(cell: &Cell, captured: &BTreeSet<VarId>) -> bool {
    match cell {
        Cell::Var(var) => !captured.contains(var),
        Cell::Field { root, .. } => !captured.contains(root),
    }
}

/// Whether the previous value of the cell at this point in the walk is known.
/// For a variable that is an environment lookup; for a field the key must match
/// the cell exactly.
fn expr_is_cell(expr: &Expr, cell: &Cell) -> bool {
    match (induction_cell(expr), cell) {
        (Some(Cell::Var(a)), Cell::Var(b)) => a == *b,
        (
            Some(Cell::Field { root, key }),
            Cell::Field {
                root: want_root,
                key: want_key,
            },
        ) => root == *want_root && key == *want_key,
        _ => false,
    }
}

fn place_is_cell(place: &Place, cell: &Cell) -> bool {
    match (place, cell) {
        (Place::Var(a), Cell::Var(b)) => a == b,
        (
            Place::Index { obj, key },
            Cell::Field {
                root: want_root,
                key: want_key,
            },
        ) => {
            matches!(obj, Expr::Var(root) if root == want_root)
                && key
                    .as_literal()
                    .and_then(|literal| normalize_key(&literal))
                    .is_some_and(|key| key == *want_key)
        }
        _ => false,
    }
}

/// Every table index in the body that goes through `root` must use a literal
/// key, so a field substitution cannot miss a computed alias of the cursor.
fn root_indexes_are_literal(block: &Block, root: VarId) -> bool {
    let mut ok = true;
    baka_analysis::walk::each_block_expr(block, &mut |expr| {
        if let Expr::Index(obj, key) = expr {
            if matches!(obj.as_ref(), Expr::Var(var) if *var == root)
                && key
                    .as_literal()
                    .and_then(|literal| normalize_key(&literal))
                    .is_none()
            {
                ok = false;
            }
        }
    });
    // The walker visits the receiver and key of an assignment target, but not
    // the target index itself, so a computed write has to be checked here.
    ok && !targets_have_computed_index(block, root)
}

fn targets_have_computed_index(block: &Block, root: VarId) -> bool {
    block.stmts.iter().any(|stmt| {
        let direct = matches!(&stmt.kind, StmtKind::Assign { targets, .. }
            if targets.iter().any(|target| {
                matches!(target, Place::Index { obj, key }
                    if matches!(obj, Expr::Var(var) if *var == root)
                        && key
                            .as_literal()
                            .and_then(|literal| normalize_key(&literal))
                            .is_none())
            }));
        direct
            || match &stmt.kind {
                StmtKind::Do(inner) => targets_have_computed_index(inner, root),
                StmtKind::If { branches, else_block } => {
                    branches.iter().any(|(_, b)| targets_have_computed_index(b, root))
                        || else_block.as_ref().is_some_and(|b| targets_have_computed_index(b, root))
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                    targets_have_computed_index(body, root)
                }
                StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                    targets_have_computed_index(body, root)
                }
                _ => false,
            }
    })
}

/// Emit the final counter value of an unrolled loop, when it is representable.
/// Dead code elimination removes it when nothing reads the counter afterwards.
fn leave_counter(copies: &mut Vec<Statement>, cell: &Cell, final_value: i128, span: baka_parser::Span) {
    if final_value < i64::MIN as i128 || final_value > i64::MAX as i128 {
        return;
    }
    let target = match cell {
        Cell::Var(var) => Place::Var(*var),
        Cell::Field { root, key } => Place::Index {
            obj: Expr::Var(*root),
            key: Expr::Const(key_literal(key)),
        },
    };
    copies.push(Statement::new(
        StmtKind::Assign {
            targets: vec![target],
            values: vec![Expr::int(final_value as i64)],
        },
        span,
    ));
}

fn key_literal(key: &Key) -> Literal {
    match key {
        Key::Int(i) => Literal::Int(*i),
        Key::Str(s) => Literal::Str(s.clone()),
        Key::Bool(b) => Literal::Bool(*b),
    }
}

/// The increment statement must be exactly `cell = cell + step`,
/// `cell = step + cell` or `cell = cell - step`. Its target is dropped from the
/// copies, so the copies see the value the loop would have carried.
fn increment_step(stmt: &Statement, cell: &Cell) -> Option<i128> {
    let StmtKind::Assign { targets, values } = &stmt.kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    if !place_is_cell(&targets[0], cell) {
        return None;
    }
    let Expr::Binary { op, lhs, rhs } = &values[0] else {
        return None;
    };
    match op {
        BinOp::Add => {
            if expr_is_cell(lhs, cell) {
                int_literal(rhs).map(|step| step as i128)
            } else if expr_is_cell(rhs, cell) {
                int_literal(lhs).map(|step| step as i128)
            } else {
                None
            }
        }
        BinOp::Sub => {
            if expr_is_cell(lhs, cell) {
                int_literal(rhs).map(|step| -(step as i128))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Every variable a statement may assign, including inside nested blocks and
/// nested loop bodies. Used to invalidate the literal environment.
fn collect_assigned(stmt: &Statement, out: &mut BTreeSet<VarId>) {
    match &stmt.kind {
        StmtKind::Assign { targets, .. } => {
            for target in targets {
                if let Place::Var(var) = target {
                    out.insert(*var);
                }
            }
        }
        StmtKind::Do(body) => collect_assigned_block(body, out),
        StmtKind::If { branches, else_block } => {
            for (_, body) in branches {
                collect_assigned_block(body, out);
            }
            if let Some(body) = else_block {
                collect_assigned_block(body, out);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
            collect_assigned_block(body, out)
        }
        StmtKind::NumericFor { var, body, .. } => {
            out.insert(*var);
            collect_assigned_block(body, out);
        }
        StmtKind::GenericFor { vars, body, .. } => {
            out.extend(vars.iter().copied());
            collect_assigned_block(body, out);
        }
        _ => {}
    }
}

fn collect_assigned_block(block: &Block, out: &mut BTreeSet<VarId>) {
    for stmt in &block.stmts {
        collect_assigned(stmt, out);
    }
}

/// Every table field a statement may write, including inside nested blocks.
/// A whole-table assignment or an unknown-key write is reported through
/// `roots` so every field fact for that table is dropped.
fn collect_written_fields(
    stmt: &Statement,
    fields: &mut BTreeSet<(VarId, Key)>,
    roots: &mut BTreeSet<VarId>,
) {
    match &stmt.kind {
        StmtKind::Assign { targets, .. } => {
            for target in targets {
                match target {
                    Place::Var(var) => {
                        roots.insert(*var);
                    }
                    Place::Global(_) => {}
                    Place::Index { obj, key } => {
                        if let Expr::Var(root) = obj {
                            match key
                                .as_literal()
                                .and_then(|literal| normalize_key(&literal))
                            {
                                Some(key) => {
                                    fields.insert((*root, key));
                                }
                                None => {
                                    roots.insert(*root);
                                }
                            }
                        }
                    }
                }
            }
        }
        StmtKind::Do(body) => collect_written_fields_block(body, fields, roots),
        StmtKind::If { branches, else_block } => {
            for (_, body) in branches {
                collect_written_fields_block(body, fields, roots);
            }
            if let Some(body) = else_block {
                collect_written_fields_block(body, fields, roots);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
            collect_written_fields_block(body, fields, roots)
        }
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
            collect_written_fields_block(body, fields, roots)
        }
        _ => {}
    }
}

fn collect_written_fields_block(
    block: &Block,
    fields: &mut BTreeSet<(VarId, Key)>,
    roots: &mut BTreeSet<VarId>,
) {
    for stmt in &block.stmts {
        collect_written_fields(stmt, fields, roots);
    }
}

pub(crate) fn count_statements(block: &Block) -> usize {
    block
        .stmts
        .iter()
        .map(|stmt| {
            1 + match &stmt.kind {
                StmtKind::Do(inner) => count_statements(inner),
                StmtKind::If { branches, else_block } => {
                    branches.iter().map(|(_, b)| count_statements(b)).sum::<usize>()
                        + else_block.as_ref().map_or(0, count_statements)
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                    count_statements(body)
                }
                StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                    count_statements(body)
                }
                _ => 0,
            }
        })
        .sum()
}

fn has_goto_or_label(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match &stmt.kind {
        StmtKind::Goto(_) | StmtKind::Label(_) => true,
        StmtKind::Do(inner) => has_goto_or_label(inner),
        StmtKind::If { branches, else_block } => {
            branches.iter().any(|(_, b)| has_goto_or_label(b))
                || else_block.as_ref().is_some_and(has_goto_or_label)
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => has_goto_or_label(body),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
            has_goto_or_label(body)
        }
        _ => false,
    })
}

/// `nested` is true inside an inner loop, where `break` and `continue` no
/// longer target the loop being unrolled.
fn escapes_loop(block: &Block, nested: bool) -> bool {
    block.stmts.iter().any(|stmt| match &stmt.kind {
        StmtKind::Break | StmtKind::Continue => !nested,
        StmtKind::Do(inner) => escapes_loop(inner, nested),
        StmtKind::If { branches, else_block } => {
            branches.iter().any(|(_, b)| escapes_loop(b, nested))
                || else_block.as_ref().is_some_and(|b| escapes_loop(b, nested))
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
            escapes_loop(body, true)
        }
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
            escapes_loop(body, true)
        }
        _ => false,
    })
}

fn assigns_cell(block: &Block, cell: &Cell) -> bool {
    block.stmts.iter().any(|stmt| {
        let direct = matches!(&stmt.kind, StmtKind::Assign { targets, .. }
            if targets.iter().any(|t| place_destroys_cell(t, cell)));
        direct
            || match &stmt.kind {
                StmtKind::Do(inner) => assigns_cell(inner, cell),
                StmtKind::If { branches, else_block } => {
                    branches.iter().any(|(_, b)| assigns_cell(b, cell))
                        || else_block.as_ref().is_some_and(|b| assigns_cell(b, cell))
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                    assigns_cell(body, cell)
                }
                StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                    assigns_cell(body, cell)
                }
                _ => false,
            }
    })
}

/// A whole-table write to the root destroys every field of it, so it must
/// count as an assignment of a field cell.
fn place_destroys_cell(place: &Place, cell: &Cell) -> bool {
    place_is_cell(place, cell)
        || matches!((place, cell), (Place::Var(v), Cell::Field { root, .. }) if v == root)
}

/// Locals declared by the body itself, including inner loop variables. Vars
/// declared inside a closure body are not part of this frame and are ignored.
pub(crate) fn collect_body_vars(block: &Block, out: &mut BTreeSet<VarId>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, .. } => out.extend(vars.iter().copied()),
            StmtKind::Do(inner) => collect_body_vars(inner, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_body_vars(body, out);
                }
                if let Some(body) = else_block {
                    collect_body_vars(body, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_body_vars(body, out)
            }
            StmtKind::NumericFor { var, body, .. } => {
                out.insert(*var);
                collect_body_vars(body, out);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                out.extend(vars.iter().copied());
                collect_body_vars(body, out);
            }
            _ => {}
        }
    }
}

fn substitute_block(block: &mut Block, cell: &Cell, value: i64) {
    for stmt in block.stmts.iter_mut() {
        match &mut stmt.kind {
            StmtKind::Local { values, .. } => {
                for expr in values {
                    substitute_expr(expr, cell, value);
                }
            }
            StmtKind::Assign { targets, values } => {
                for place in targets {
                    substitute_place(place, cell, value);
                }
                for expr in values {
                    substitute_expr(expr, cell, value);
                }
            }
            StmtKind::Expr(expr) => substitute_expr(expr, cell, value),
            StmtKind::Do(inner) => substitute_block(inner, cell, value),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    substitute_expr(cond, cell, value);
                    substitute_block(body, cell, value);
                }
                if let Some(body) = else_block {
                    substitute_block(body, cell, value);
                }
            }
            StmtKind::While { cond, body } => {
                substitute_expr(cond, cell, value);
                substitute_block(body, cell, value);
            }
            StmtKind::Repeat { body, cond } => {
                substitute_block(body, cell, value);
                substitute_expr(cond, cell, value);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                substitute_expr(start, cell, value);
                substitute_expr(limit, cell, value);
                if let Some(step) = step {
                    substitute_expr(step, cell, value);
                }
                substitute_block(body, cell, value);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs {
                    substitute_expr(expr, cell, value);
                }
                substitute_block(body, cell, value);
            }
            StmtKind::Return { values } => {
                for expr in values {
                    substitute_expr(expr, cell, value);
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

fn substitute_place(place: &mut Place, cell: &Cell, value: i64) {
    match place {
        Place::Var(_) | Place::Global(_) => {}
        Place::Index { obj, key } => {
            substitute_expr(obj, cell, value);
            substitute_expr(key, cell, value);
        }
    }
}

fn substitute_expr(expr: &mut Expr, cell: &Cell, value: i64) {
    if expr_is_cell(expr, cell) {
        *expr = Expr::int(value);
        return;
    }
    match expr {
        Expr::Index(obj, key) => {
            substitute_expr(obj, cell, value);
            substitute_expr(key, cell, value);
        }
        Expr::FastPow { base, .. } => substitute_expr(base, cell, value),
        Expr::Call { func, args } => {
            substitute_expr(func, cell, value);
            for arg in args {
                substitute_expr(arg, cell, value);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            substitute_expr(obj, cell, value);
            for arg in args {
                substitute_expr(arg, cell, value);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => substitute_expr(v, cell, value),
                    TableEntry::Named { value: field, .. } => substitute_expr(field, cell, value),
                    TableEntry::Indexed { key, value: v } => {
                        substitute_expr(key, cell, value);
                        substitute_expr(v, cell, value);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            substitute_expr(lhs, cell, value);
            substitute_expr(rhs, cell, value);
        }
        Expr::Unary { operand, .. } => substitute_expr(operand, cell, value),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => substitute_expr(inner, cell, value),
        Expr::IfExpr { cond, then_body, else_body } => {
            substitute_expr(cond, cell, value);
            substitute_expr(then_body, cell, value);
            substitute_expr(else_body, cell, value);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    substitute_expr(inner, cell, value);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Var(_) => {}
    }
}

