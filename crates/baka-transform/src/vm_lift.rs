//! Static lifting of a bounded bytecode dispatch loop.
//!
//! Obfuscated Lua often ships a small interpreter: a literal byte stream, a
//! program counter and a loop that decodes one opcode per iteration and
//! advances the counter in the arm it selected. The instruction set is not
//! named anywhere, so this pass does not try to recognise opcodes. It proves
//! the loop's own control flow is a closed function of literals and copies the
//! arm the stream actually selects.
//!
//! # Precondition
//!
//! The loop is a `while` whose condition compares one counter with a literal
//! bound (`pc <= #code`), or the equivalent `while true` form that tests the
//! same condition in a leading `if <exit> then break end` guard. The counter is
//! a local with an integer literal initial value in the same block, or one
//! literal-key cell of a
//! single-definition literal table in that block (`local st = {1}`,
//! `while st[1] <= #code`). A cell shape first copies the cell to a loop-local
//! (`local pc = st[1]`); the read, the conditions and the advance use the
//! copy, while the cell carries the state. The body is then exactly one
//! `local op = <read>` followed by one `if` chain; the read evaluates to a
//! literal for every simulated counter value under pristine libraries, every
//! condition is a closed literal test, and every arm ends in exactly one
//! counter advance, a `break` or a `return`. No other statement may write the
//! counter, the opcode local, the stream or any local the condition depends
//! on; no goto/label or escaping break/continue may appear; no arm local may
//! be captured by a closure. A cell table must never escape, every index
//! through it must name a literal key, and every write to the cell must be one
//! of the terminal advances the lift reproduces.
//!
//! Every iteration is then known: the opcode is a literal, the selected arm is
//! fixed, and the next counter value is a literal. The pass emits one copy of
//! each executed arm, leaves the counter at the value the original loop would
//! produce, and drops the loop. An opcode with no matching arm ends the loop when
//! the else is a break arm; otherwise the lift refuses. The copy continues to
//! hold the original arm bodies, so later passes fold the register and table
//! operations they expose.
//!
//! A module that can change a function environment or alias the global table
//! (`setfenv`, `getfenv`, `debug`, `_G`, `_ENV`, including an index of
//! `_G` or `_ENV`), compile or load code at runtime (`load`, `loadstring`,
//! `loadfile`, `dofile`), load a package (`require`, `package`) or read a
//! primitive metatable (`getmetatable`) is never lifted: such code can rebind
//! a cell or a library without a write this pass can see. A function that
//! contains a goto or a label is never lifted, because the textual order of its
//! statements is not the order in which they run.
//!
//! Rejection is always safe: the loop stays exactly as written.

use std::collections::{BTreeMap, BTreeSet};

use baka_ir::*;
use baka_parser::{BinOp, Span};

use crate::library::LibraryKnowledge;
use crate::tables::{normalize_key, Key};

/// Upper bound on the number of executed instructions in one lifted loop. A
/// larger interpreter stays a loop; lifting exists to expose a short payload,
/// not to emit a megabyte of source.
const MAX_INSTRUCTIONS: usize = 512;

/// Upper bound on the statements one lifted loop may emit.
const MAX_EMITTED_STATEMENTS: usize = 4096;

/// The loop state the pass follows: one local variable, or one cell of a
/// literal table (st[1]). Many interpreters keep the program counter in a
/// table cell; the proof is the same, plus a rule that the cell lives in a
/// single-definition literal table that never escapes and whose only writes
/// are the terminal advances this pass reproduces.
#[derive(Clone, Debug)]
enum Counter {
    Var(VarId),
    Cell(Cell),
}

#[derive(Clone, Debug)]
struct Cell {
    table: VarId,
    key: Literal,
}

impl Cell {
    fn normalized(&self) -> Option<Key> {
        normalize_key(&self.key)
    }

    fn matches(&self, expr: &Expr) -> bool {
        let Expr::Index(obj, key) = expr else {
            return false;
        };
        matches!(obj.as_ref(), Expr::Var(var) if *var == self.table)
            && key.as_literal().and_then(|literal| normalize_key(&literal)) == self.normalized()
    }

    fn place(&self) -> Place {
        Place::Index {
            obj: Expr::Var(self.table),
            key: Expr::Const(self.key.clone()),
        }
    }
}

/// Module-wide facts about literal-cell tables, collected before any function
/// body is taken out of the module. A table that is only ever the base of an
/// index with a literal key cannot be reached through another binding, and its
/// writes are exactly the literal-key stores counted here.
#[derive(Default)]
struct CellFacts {
    escapes: BTreeSet<VarId>,
    writes: BTreeMap<(VarId, Key), usize>,
}

impl CellFacts {
    fn collect(module: &Module) -> Self {
        let mut facts = CellFacts::default();
        for function in &module.functions {
            let mut uses: BTreeMap<VarId, usize> = BTreeMap::new();
            let mut literal_indexes: BTreeMap<VarId, usize> = BTreeMap::new();
            baka_analysis::walk::each_block(&function.body, &mut |block| {
                for stmt in &block.stmts {
                    let StmtKind::Assign { targets, .. } = &stmt.kind else {
                        continue;
                    };
                    for target in targets {
                        match target {
                            Place::Var(var) => {
                                facts.escapes.insert(*var);
                            }
                            Place::Index { obj, key } => {
                                let Expr::Var(table) = obj else {
                                    continue;
                                };
                                if let Some(key) =
                                    key.as_literal().and_then(|literal| normalize_key(&literal))
                                {
                                    *literal_indexes.entry(*table).or_default() += 1;
                                    *facts.writes.entry((*table, key)).or_default() += 1;
                                } else {
                                    facts.escapes.insert(*table);
                                }
                            }
                            Place::Global(_) => {}
                        }
                    }
                }
            });
            baka_analysis::walk::each_block_expr(&function.body, &mut |expr| match expr {
                Expr::Var(var) => {
                    *uses.entry(*var).or_default() += 1;
                }
                Expr::Index(obj, key) => {
                    let Expr::Var(table) = obj.as_ref() else {
                        return;
                    };
                    if key
                        .as_literal()
                        .is_some_and(|literal| normalize_key(&literal).is_some())
                    {
                        *literal_indexes.entry(*table).or_default() += 1;
                    } else {
                        facts.escapes.insert(*table);
                    }
                }
                _ => {}
            });
            for (table, count) in uses {
                if count != literal_indexes.get(&table).copied().unwrap_or(0) {
                    facts.escapes.insert(table);
                }
            }
        }
        facts
    }

    fn escaped(&self, table: VarId) -> bool {
        self.escapes.contains(&table)
    }

    fn writes(&self, cell: &Cell) -> usize {
        cell.normalized()
            .and_then(|key| self.writes.get(&(cell.table, key)).copied())
            .unwrap_or(0)
    }
}

impl Counter {
    fn matches(&self, expr: &Expr) -> bool {
        match self {
            Counter::Var(var) => matches!(expr, Expr::Var(value) if value == var),
            Counter::Cell(cell) => cell.matches(expr),
        }
    }
}

/// The counter expression in the loop condition: a local, or one literal-key
/// cell of a local table.
fn counter_expr(expr: &Expr) -> Option<Counter> {
    match expr {
        Expr::Var(var) => Some(Counter::Var(*var)),
        Expr::Index(obj, key) => {
            let Expr::Var(table) = obj.as_ref() else {
                return None;
            };
            let key = key.as_literal()?;
            normalize_key(&key)?;
            Some(Counter::Cell(Cell { table: *table, key }))
        }
        _ => None,
    }
}

#[derive(Default)]
pub struct VmLiftStats {
    pub loops: u64,
    pub instructions: u64,
}

pub fn run(module: &mut Module) -> VmLiftStats {
    let mut stats = VmLiftStats::default();
    // Most modules contain no dispatch loop at all; skip the library analysis
    // and definition map in that case.
    if !module.functions.iter().any(|f| has_while(&f.body)) {
        return stats;
    }
    // Environment introspection can rebind a cell or a library without a
    // syntactic write, so no literal is trustworthy in such a module. Loading
    // a chunk can run the same writes behind a string, and reading the
    // metatable of a string or number exposes a table a later arm can rewrite,
    // so those names also disqualify the module. An indexed global table can
    // reach the same introspection through `_G.debug` or `_G.load`.
    if crate::vm_handler::env_introspection(module)
        || crate::vm_handler::global_table_indexed(module)
        || mentions_dynamic_environment(module)
    {
        return stats;
    }
    let libs = LibraryKnowledge::analyze(module);
    let captured: BTreeSet<VarId> = module
        .functions
        .iter()
        .flat_map(|f| f.upvalues.iter().copied())
        .collect();
    let defs = crate::library::collect_definitions(module);
    let literals = literal_locals(module, &defs, &libs, &captured);
    let cells = CellFacts::collect(module);
    for fid in 0..module.functions.len() as u32 {
        // A goto or label makes the textual order of the statements different
        // from the order they run in, so the initial counter and the loop
        // entry are not proven by scanning backwards.
        if has_unstructured_jump(&module.functions[fid as usize].body) {
            continue;
        }
        let mut body = std::mem::take(&mut module.functions[fid as usize].body);
        lift_block(
            module,
            fid,
            &mut body,
            &libs,
            &captured,
            &literals,
            &cells,
            &mut stats,
        );
        module.functions[fid as usize].body = body;
    }
    stats
}

/// Whether the module names a global that can run or reach code this pass
/// cannot see: a dynamic chunk, a module loader, a primitive metatable, or the
/// debug library (already covered by `env_introspection` for the last one).
fn mentions_dynamic_environment(module: &Module) -> bool {
    let mut found = false;
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Global(name) = e {
                if matches!(
                    name.as_str(),
                    "load"
                        | "loadstring"
                        | "loadfile"
                        | "dofile"
                        | "require"
                        | "package"
                        | "getmetatable"
                        | "debug"
                ) {
                    found = true;
                }
            }
        });
    }
    found
}

/// Whether a block contains a goto or a label, including in nested blocks.
/// Closures are separate functions and are checked when their own body is
/// lifted.
fn has_unstructured_jump(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        if b.stmts
            .iter()
            .any(|st| matches!(&st.kind, StmtKind::Goto(_) | StmtKind::Label(_)))
        {
            found = true;
        }
    });
    found
}

fn has_while(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        if b.stmts.iter().any(|st| matches!(&st.kind, StmtKind::While { .. })) {
            found = true;
        }
    });
    found
}

/// Locals whose value is a closed literal everywhere they are visible.
///
/// Only a `local` declaration with a literal initializer is accepted, and only
/// when it is the binding's sole write in the module. An assignment can be
/// conditional or repeat a value this pass cannot see, while a declaration is
/// executed whenever its block is entered and every later read therefore sees
/// the same literal. A captured binding is excluded: a closure could replace
/// its cell without a write this pass can see.
fn literal_locals(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
) -> BTreeMap<VarId, Literal> {
    let mut candidates: Vec<(VarId, Expr)> = Vec::new();
    for function in &module.functions {
        collect_local_candidates(&function.body, defs, captured, &mut candidates);
    }
    let mut literals: BTreeMap<VarId, Literal> = BTreeMap::new();
    // Alias chains and `local len = #code` are short; a bounded fixpoint is
    // enough and terminates when nothing new is proven.
    for _ in 0..8 {
        let mut changed = false;
        for (var, value) in &candidates {
            if literals.contains_key(var) {
                continue;
            }
            if let Some(lit) = eval_static(value, &literals, libs) {
                literals.insert(*var, lit);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    literals
}

fn collect_local_candidates(
    block: &Block,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    captured: &BTreeSet<VarId>,
    out: &mut Vec<(VarId, Expr)>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                for (index, var) in vars.iter().enumerate() {
                    if captured.contains(var) {
                        continue;
                    }
                    if !defs
                        .get(var)
                        .is_some_and(|writes| matches!(writes.as_slice(), [Some(_)]))
                    {
                        continue;
                    }
                    if let Some(value) = values.get(index) {
                        out.push((*var, value.clone()));
                    }
                }
            }
            StmtKind::Do(inner) => collect_local_candidates(inner, defs, captured, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_local_candidates(body, defs, captured, out);
                }
                if let Some(body) = else_block {
                    collect_local_candidates(body, defs, captured, out);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => {
                collect_local_candidates(body, defs, captured, out)
            }
            _ => {}
        }
    }
}

/// Evaluate an expression after replacing every proven literal local by its
/// value. `const_eval` supplies the arithmetic and the deterministic library
/// whitelist; anything else returns `None`.
fn eval_static(
    expr: &Expr,
    literals: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_literals(&mut probe, literals);
    crate::const_eval::eval_with(&probe, libs)
}

fn substitute_literals(expr: &mut Expr, literals: &BTreeMap<VarId, Literal>) {
    baka_analysis::walk::each_expr_mut(expr, &mut |e| {
        if let Expr::Var(v) = e {
            if let Some(lit) = literals.get(v) {
                *e = Expr::Const(lit.clone());
            }
        }
    });
}

/// Replace the loop counter and the decoded opcode with the values this
/// iteration has. The pass only substitutes reads: the only counter write in a
/// normal arm is its terminal advance, which is removed and re-emitted as a
/// literal assignment. A cell counter is replaced at every literal-key read of
/// the same cell.
fn substitute_iteration(
    block: &mut Block,
    counter: &Counter,
    read_var: VarId,
    value: i64,
    opcode_var: VarId,
    opcode: i64,
) {
    for stmt in &mut block.stmts {
        baka_analysis::walk::each_stmt_expr_mut(stmt, &mut |expr| {
            if counter.matches(expr) {
                *expr = Expr::int(value);
            } else if let Expr::Var(var) = expr {
                if *var == read_var {
                    *expr = Expr::int(value);
                } else if *var == opcode_var {
                    *expr = Expr::int(opcode);
                }
            }
        });
    }
}

fn substitute_expr(
    expr: &mut Expr,
    counter: &Counter,
    read_var: VarId,
    value: i64,
    opcode_var: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
) {
    baka_analysis::walk::each_expr_mut(expr, &mut |node| {
        if counter.matches(node) {
            *node = Expr::int(value);
        } else if let Expr::Var(var) = node {
            if *var == read_var {
                *node = Expr::int(value);
            } else if *var == opcode_var {
                *node = Expr::int(opcode);
            } else if let Some(literal) = literals.get(var) {
                *node = Expr::Const(literal.clone());
            }
        }
    });
}

fn lift_block(
    module: &Module,
    fid: FuncId,
    block: &mut Block,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    cells: &CellFacts,
    stats: &mut VmLiftStats,
) {
    // Nested loops are lifted first. An arm copied by an outer lift then holds
    // the already-specialised inner loop.
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Do(inner) => {
                lift_block(module, fid, inner, libs, captured, literals, cells, stats)
            }
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches.iter_mut() {
                    lift_block(module, fid, body, libs, captured, literals, cells, stats);
                }
                if let Some(body) = else_block {
                    lift_block(module, fid, body, libs, captured, literals, cells, stats);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => {
                lift_block(module, fid, body, libs, captured, literals, cells, stats)
            }
            _ => {}
        }
    }

    let mut index = 0;
    while index < block.stmts.len() {
        let StmtKind::While { cond, body } = &block.stmts[index].kind else {
            index += 1;
            continue;
        };
        let span = block.stmts[index].span;
        let before = &block.stmts[..index];
        let lifted = lift_loop(
            module,
            fid,
            before,
            cond,
            body,
            span,
            libs,
            captured,
            literals,
            cells,
        )
        .or_else(|| {
            // A `while true` loop that tests the exit condition at the top of
            // its body is the same condition-first loop with the guard
            // removed; the test runs before the body on every iteration.
            let (condition, rest) = guarded_condition(cond, body)?;
            lift_loop(
                module,
                fid,
                before,
                &condition,
                &rest,
                span,
                libs,
                captured,
                literals,
                cells,
            )
        });
        let Some((replacement, instructions)) = lifted else {
            index += 1;
            continue;
        };
        let emitted = replacement.len();
        block.stmts.splice(index..=index, replacement);
        stats.loops += 1;
        stats.instructions += instructions;
        // Continue after the emitted copies so an arm's inner loop is not
        // lifted a second time (and so the next original statement after an
        // empty replacement is not skipped).
        index += emitted;
    }
}

/// The condition-first form of a guarded loop. A `while true` loop whose first
/// statement is `if <exit> then break end` runs its body only while the exit
/// test is false, which is exactly `while not <exit> do ... end`. The guard must
/// be first, must leave the loop only by `break`, and its negation must be a
/// comparison the counter proof understands; anything else is refused.
fn guarded_condition(cond: &Expr, body: &Block) -> Option<(Expr, Block)> {
    if !matches!(cond.as_const(), Some(Literal::Bool(true))) {
        return None;
    }
    let (exit, rest) = crate::unroll::leading_exit_guard(body)?;
    Some((crate::unroll::negate_comparison(&exit)?, rest))
}

/// Recognise one dispatch loop. Everything is proven before a single statement
/// is emitted, so a refusal leaves the input untouched.
fn lift_loop(
    module: &Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    cells: &CellFacts,
) -> Option<(Vec<Statement>, u64)> {
    let (counter, cmp, bound_expr) = counter_condition(cond)?;
    if !matches!(cmp, BinOp::Lt | BinOp::Le) {
        return None;
    }
    let bound = counter_int(&eval_static(bound_expr, literals, libs)?, libs.luau)?;

    // A local counter is the variable itself. A cell counter first binds the
    // cell to a loop-local (local pc = st[1]); the read, the conditions and
    // the advance use that copy, while the state to reproduce is the cell.
    let mut cell_initial = None;
    let read_var = match &counter {
        Counter::Var(var) => {
            if module.var(*var).func != fid
                || module.var(*var).is_param
                || captured.contains(var)
            {
                return None;
            }
            *var
        }
        Counter::Cell(cell) => {
            let table = module.var(cell.table);
            if table.func != fid || table.is_param || captured.contains(&cell.table) {
                return None;
            }
            let [copy, ..] = body.stmts.as_slice() else {
                return None;
            };
            let StmtKind::Local { vars, values } = &copy.kind else {
                return None;
            };
            let [copy_var] = vars.as_slice() else {
                return None;
            };
            let [init] = values.as_slice() else {
                return None;
            };
            if !cell.matches(init) || *copy_var == cell.table || captured.contains(copy_var) {
                return None;
            }
            cell_initial = Some(initial_cell(before, cell, literals, libs)?);
            *copy_var
        }
    };
    if captured.contains(&read_var) {
        return None;
    }

    let prefix = match &counter {
        Counter::Var(_) => 0,
        Counter::Cell(_) => 1,
    };
    let rest = body.stmts.get(prefix..)?;
    // The body is exactly the read and the dispatch chain.
    let [read_stmt, dispatch] = rest else {
        return None;
    };
    let StmtKind::Local {
        vars: op_vars,
        values: read_values,
    } = &read_stmt.kind
    else {
        return None;
    };
    let [op] = op_vars.as_slice() else {
        return None;
    };
    let [read] = read_values.as_slice() else {
        return None;
    };
    if *op == read_var || captured.contains(op) {
        return None;
    }
    let StmtKind::If {
        branches,
        else_block,
    } = &dispatch.kind
    else {
        return None;
    };
    if branches.is_empty() {
        return None;
    }

    // The conditions and the read name the only mutable inputs. No arm may
    // write one of them: the simulation would no longer describe the loop. A
    // cell table is part of the relation so any other store into it is caught
    // before the advance.
    let mut relation: BTreeSet<VarId> = BTreeSet::new();
    collect_vars(read, &mut relation);
    collect_vars(bound_expr, &mut relation);
    for (branch_cond, _) in branches {
        collect_vars(branch_cond, &mut relation);
    }
    relation.insert(read_var);
    relation.insert(*op);
    if let Counter::Cell(cell) = &counter {
        relation.insert(cell.table);
    }

    let advance_place = match &counter {
        Counter::Var(var) => Place::Var(*var),
        Counter::Cell(cell) => cell.place(),
    };

    let mut arms = Vec::with_capacity(branches.len());
    for (branch_cond, arm) in branches {
        let terminal = checked_arm(arm, &advance_place, &relation, captured)?;
        arms.push((branch_cond.clone(), arm.clone(), terminal));
    }
    // The final else is the last arm: it runs when every condition was false.
    // An else shape that is not a clean arm (for example an `error` call) is
    // left out; the lift then refuses only if the simulation reaches it.
    let fallback = else_block.as_ref().and_then(|arm| {
        checked_arm(arm, &advance_place, &relation, captured).map(|end| (arm.clone(), end))
    });

    if let Counter::Cell(cell) = &counter {
        // The table must never escape and every write to the cell in the
        // module must be one of the terminal advances this lift reproduces;
        // any other store could move the counter behind the simulation's back.
        if cells.escaped(cell.table) {
            return None;
        }
        let advances = arms
            .iter()
            .filter(|arm| matches!(arm.2, ArmEnd::Advance))
            .count()
            + fallback
                .as_ref()
                .filter(|arm| matches!(arm.1, ArmEnd::Advance))
                .is_some() as usize;
        let inside = count_cell_writes(body, cell);
        let total = cells.writes(cell);
        if inside != advances || total != inside {
            return None;
        }
    }

    let initial = match cell_initial {
        Some(value) => value,
        None => initial_counter(before, read_var, literals, libs)?,
    };

    let mut emitted: Vec<Statement> = Vec::new();
    let mut statements = 0usize;
    let mut value = initial;
    let mut instructions = 0u64;
    loop {
        let in_range = match cmp {
            BinOp::Lt => value < bound,
            BinOp::Le => value <= bound,
            _ => false,
        };
        if !in_range {
            break;
        }
        if instructions as usize >= MAX_INSTRUCTIONS {
            return None;
        }
        let opcode = counter_int(
            &eval_iteration(read, &counter, read_var, value, u32::MAX, 0, literals, libs)?,
            libs.luau,
        )?;

        // Evaluate the dispatch conditions in source order. The first true
        // branch is the arm the interpreter enters.
        let mut selected = None;
        for (branch_cond, arm, terminal) in &arms {
            let test = eval_iteration(
                branch_cond,
                &counter,
                read_var,
                value,
                *op,
                opcode,
                literals,
                libs,
            )?;
            if test.truthy() {
                selected = Some((arm.clone(), *terminal));
                break;
            }
        }
        let Some((mut arm, terminal)) = selected.or_else(|| fallback.clone()) else {
            // No condition matched and the else is not a representable arm.
            return None;
        };

        let next = match terminal {
            ArmEnd::Advance => {
                let StmtKind::Assign { values, .. } = &arm.stmts.last()?.kind else {
                    return None;
                };
                let mut advance = values.first()?.clone();
                substitute_expr(
                    &mut advance,
                    &counter,
                    read_var,
                    value,
                    *op,
                    opcode,
                    literals,
                );
                let next = counter_int(&crate::const_eval::eval_with(&advance, libs)?, libs.luau)?;
                arm.stmts.pop();
                next
            }
            // A break or return ends the loop's execution here. The counter
            // keeps the value it entered the iteration with.
            ArmEnd::Break => {
                arm.stmts.pop();
                value
            }
            ArmEnd::Return => value,
        };
        substitute_iteration(&mut arm, &counter, read_var, value, *op, opcode);

        let mut arm_vars = BTreeSet::new();
        crate::unroll::collect_body_vars(&arm, &mut arm_vars);
        statements += crate::unroll::count_statements(&arm) + 1;
        if statements > MAX_EMITTED_STATEMENTS {
            return None;
        }
        let declares_locals = arm_vars.iter().any(|var| *var != read_var && *var != *op);
        if matches!(terminal, ArmEnd::Advance) {
            arm.stmts.push(Statement::new(
                StmtKind::Assign {
                    targets: vec![advance_place.clone()],
                    values: vec![Expr::int(next)],
                },
                span,
            ));
        }
        if declares_locals {
            emitted.push(Statement::new(StmtKind::Do(arm), span));
        } else {
            emitted.extend(arm.stmts);
        }
        instructions += 1;
        if matches!(terminal, ArmEnd::Break | ArmEnd::Return) {
            break;
        }
        value = next;
    }

    Some((emitted, instructions))
}

/// Validate one arm before it can be selected: it must end in exactly one
/// advance, break or return, and may not write an input the simulation holds
/// constant or escape through a goto, label or nested break.
fn checked_arm(
    arm: &Block,
    advance: &Place,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
) -> Option<ArmEnd> {
    let terminal = arm_end(arm, advance)?;
    let checked: &[Statement] = match terminal {
        ArmEnd::Advance | ArmEnd::Break => &arm.stmts[..arm.stmts.len() - 1],
        ArmEnd::Return => &arm.stmts[..],
    };
    let checked_block = Block { stmts: checked.to_vec() };
    if assigns_any(&checked_block, relation) || has_loop_transfer(&checked_block) {
        return None;
    }
    let mut arm_vars = BTreeSet::new();
    crate::unroll::collect_body_vars(arm, &mut arm_vars);
    if arm_vars.iter().any(|var| captured.contains(var)) {
        return None;
    }
    Some(terminal)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArmEnd {
    Advance,
    Break,
    Return,
}

/// The terminal statement of an arm.
fn arm_end(arm: &Block, advance: &Place) -> Option<ArmEnd> {
    let last = arm.stmts.last()?;
    match &last.kind {
        StmtKind::Assign { targets, values } => {
            let [target] = targets.as_slice() else {
                return None;
            };
            if !same_place(target, advance) || values.len() != 1 {
                return None;
            }
            Some(ArmEnd::Advance)
        }
        StmtKind::Break => Some(ArmEnd::Break),
        StmtKind::Return { .. } => Some(ArmEnd::Return),
        _ => None,
    }
}

/// Whether two assignment places denote the same storage. A cell advance is
/// the same literal-key index of the same table; keys are compared after the
/// table model's normalization, so 1 and 1.0 name the same Lua key.
fn same_place(left: &Place, right: &Place) -> bool {
    match (left, right) {
        (Place::Var(a), Place::Var(b)) => a == b,
        (
            Place::Index {
                obj: left_obj,
                key: left_key,
            },
            Place::Index {
                obj: right_obj,
                key: right_key,
            },
        ) => {
            let (Expr::Var(left_table), Expr::Var(right_table)) = (left_obj, right_obj) else {
                return false;
            };
            if left_table != right_table {
                return false;
            }
            let (Some(left_key), Some(right_key)) = (left_key.as_literal(), right_key.as_literal())
            else {
                return false;
            };
            let Some(left_key) = normalize_key(&left_key) else {
                return false;
            };
            Some(left_key) == normalize_key(&right_key)
        }
        _ => false,
    }
}

/// `pc <= bound`, `st[1] <= bound`, or the mirrored form where the counter
/// is on the right of the comparison.
fn counter_condition(cond: &Expr) -> Option<(Counter, BinOp, &Expr)> {
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    if let Some(counter) = counter_expr(lhs) {
        return Some((counter, *op, rhs));
    }
    if let Some(counter) = counter_expr(rhs) {
        return Some((counter, flip(*op)?, lhs));
    }
    None
}

fn flip(op: BinOp) -> Option<BinOp> {
    Some(match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        _ => return None,
    })
}

/// The integer value of a counter, a bound or an advance. Lua keeps the
/// integer/float distinction, so only `Int` is accepted there. Luau has one
/// number type; an integral double is the same counter, provided it is exactly
/// representable and is not negative zero.
fn counter_int(literal: &Literal, luau: bool) -> Option<i64> {
    match literal {
        Literal::Int(value) => Some(*value),
        Literal::Num(value)
            if luau
                && value.is_finite()
                && value.fract() == 0.0
                && value.abs() <= 9_007_199_254_740_992.0
                && !(*value == 0.0 && value.is_sign_negative()) =>
        {
            Some(*value as i64)
        }
        _ => None,
    }
}

/// The counter's value at loop entry: the nearest preceding write in the same
/// block must be a literal declaration or assignment, and nothing between it
/// and the loop may write the counter.
fn initial_counter(
    before: &[Statement],
    counter: VarId,
    literals: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
) -> Option<i64> {
    for stmt in before.iter().rev() {
        if !writes_var(stmt, counter) {
            continue;
        }
        let value = match &stmt.kind {
            StmtKind::Local { vars, values } => {
                let position = vars.iter().position(|v| *v == counter)?;
                values.get(position)?
            }
            StmtKind::Assign { targets, values } => {
                let [Place::Var(target)] = targets.as_slice() else {
                    return None;
                };
                if *target != counter || values.len() != 1 {
                    return None;
                }
                values.first()?
            }
            _ => return None,
        };
        // Only an integer counter keeps the integer/float distinction of
        // every substituted read identical to the running loop. Luau has one
        // number type, so an integral double is the same counter.
        return counter_int(&eval_static(value, literals, libs)?, libs.luau);
    }
    None
}

/// The cell's value at loop entry. The table must be declared in this block
/// with a literal constructor that initializes the cell; the module-wide write
/// count proves no other store to the cell exists. Only an integer cell keeps
/// the integer/float distinction of every substituted read identical to the
/// running loop.
fn initial_cell(
    before: &[Statement],
    cell: &Cell,
    literals: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
) -> Option<i64> {
    let mut declaration = None;
    for (index, stmt) in before.iter().enumerate().rev() {
        if binds_var(stmt, cell.table) {
            declaration = Some(index);
            break;
        }
    }
    let declaration = &before[declaration?];
    let StmtKind::Local { vars, values } = &declaration.kind else {
        return None;
    };
    let position = vars.iter().position(|var| *var == cell.table)?;
    let Expr::Table(entries) = values.get(position)? else {
        return None;
    };
    let value = table_cell_value(entries, &cell.key)?;
    counter_int(&eval_static(value, literals, libs)?, libs.luau)
}

/// The value the constructor stores at one key. Positional entries count as
/// the integer keys 1, 2, ..., and a later entry overrides an earlier one,
/// exactly like the constructor executes.
fn table_cell_value<'a>(entries: &'a [TableEntry], key: &Literal) -> Option<&'a Expr> {
    let target = normalize_key(key)?;
    let mut array = 0i64;
    let mut found = None;
    for entry in entries {
        match entry {
            TableEntry::Value(value) => {
                array += 1;
                if target == Key::Int(array) {
                    found = Some(value);
                }
            }
            TableEntry::Named { name, value } => {
                if target == Key::Str(name.clone()) {
                    found = Some(value);
                }
            }
            TableEntry::Indexed {
                key: entry_key,
                value,
            } => {
                let Some(entry_key) =
                    entry_key.as_literal().and_then(|literal| normalize_key(&literal))
                else {
                    continue;
                };
                if entry_key == target {
                    found = Some(value);
                }
            }
        }
    }
    found
}

/// Every write to the cell in a block. Nested blocks are included; a closure
/// is a separate function and is counted when its own body is scanned.
fn count_cell_writes(block: &Block, cell: &Cell) -> usize {
    let place = cell.place();
    let mut count = 0;
    baka_analysis::walk::each_block(block, &mut |nested| {
        for stmt in &nested.stmts {
            if let StmtKind::Assign { targets, .. } = &stmt.kind {
                count += targets
                    .iter()
                    .filter(|target| same_place(target, &place))
                    .count();
            }
        }
    });
    count
}

/// Evaluate a read or a condition for one iteration. The counter, the cell it
/// lives in and the opcode are replaced by this iteration's literals first.
fn eval_iteration(
    expr: &Expr,
    counter: &Counter,
    read_var: VarId,
    value: i64,
    op: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_expr(&mut probe, counter, read_var, value, op, opcode, literals);
    crate::const_eval::eval_with(&probe, libs)
}

/// Whether a statement declares or rebinds a variable. A write to an index
/// of the variable's table is not a binding, so a field store before the loop
/// does not hide the constructor that seeds the cell.
fn binds_var(stmt: &Statement, var: VarId) -> bool {
    match &stmt.kind {
        StmtKind::Local { vars, .. } => vars.contains(&var),
        StmtKind::Assign { targets, .. } => targets
            .iter()
            .any(|target| matches!(target, Place::Var(value) if *value == var)),
        _ => false,
    }
}

fn writes_var(stmt: &Statement, var: VarId) -> bool {
    let mut block = Block { stmts: vec![stmt.clone()] };
    assigns_any(&block, &BTreeSet::from([var]))
}

fn assigns_any(block: &Block, vars: &BTreeSet<VarId>) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            match &st.kind {
                StmtKind::Local { vars: declared, .. } => {
                    if declared.iter().any(|v| vars.contains(v)) {
                        found = true;
                    }
                }
                StmtKind::Assign { targets, .. } => {
                    if targets.iter().any(|target| match target {
                        Place::Var(var) => vars.contains(var),
                        Place::Index { obj, .. } => {
                            matches!(obj, Expr::Var(var) if vars.contains(var))
                        }
                        Place::Global(_) => false,
                    }) {
                        found = true;
                    }
                }
                StmtKind::NumericFor { var, .. } if vars.contains(var) => found = true,
                StmtKind::GenericFor { vars: bindings, .. } => {
                    if bindings.iter().any(|v| vars.contains(v)) {
                        found = true;
                    }
                }
                _ => {}
            }
        }
    });
    found
}

fn has_loop_transfer(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if matches!(
                &st.kind,
                StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_)
            ) {
                found = true;
            }
        }
    });
    found
}

fn collect_vars(expr: &Expr, out: &mut BTreeSet<VarId>) {
    baka_analysis::walk::each_expr(expr, &mut |e| {
        if let Expr::Var(v) = e {
            out.insert(*v);
        }
    });
}
