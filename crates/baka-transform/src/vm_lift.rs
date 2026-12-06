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
//! The loop is a `while` whose condition compares one local counter with a
//! literal bound (`pc <= #code`). The counter has an integer literal initial
//! value in the same block. The body is exactly one `local op = <read>`
//! followed by one `if` chain; the read evaluates to a literal for every
//! simulated counter value under pristine libraries, every condition is a
//! closed literal test, and every arm ends in exactly one counter advance, a
//! `break` or a `return`. No other statement may write the counter, the
//! opcode local, the stream or any local the condition depends on; no
//! goto/label or escaping break/continue may appear; no arm local may be
//! captured by a closure.
//!
//! Every iteration is then known: the opcode is a literal, the selected arm is
//! fixed, and the next counter value is a literal. The pass emits one copy of
//! each executed arm, sets the counter to the value the original loop would
//! leave, and drops the loop. An opcode with no matching arm ends the loop when
//! the else is a break arm; otherwise the lift refuses. The copy continues to
//! hold the original arm bodies, so later passes fold the register and table
//! operations they expose.
//!
//! A module that can change a function environment or alias the global table
//! (`setfenv`, `getfenv`, `debug`, `_G`, `_ENV`), compile code at runtime
//! (`load`, `loadstring`) or read a primitive metatable (`getmetatable`) is
//! never lifted: such code can rebind a cell or a library without a write this
//! pass can see.
//!
//! Rejection is always safe: the loop stays exactly as written.

use std::collections::{BTreeMap, BTreeSet};

use baka_ir::*;
use baka_parser::{BinOp, Span};

use crate::library::LibraryKnowledge;

/// Upper bound on the number of executed instructions in one lifted loop. A
/// larger interpreter stays a loop; lifting exists to expose a short payload,
/// not to emit a megabyte of source.
const MAX_INSTRUCTIONS: usize = 512;

/// Upper bound on the statements one lifted loop may emit.
const MAX_EMITTED_STATEMENTS: usize = 4096;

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
    // so those names also disqualify the module.
    if crate::vm_handler::env_introspection(module) || mentions_dynamic_environment(module) {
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
    for fid in 0..module.functions.len() as u32 {
        let mut body = std::mem::take(&mut module.functions[fid as usize].body);
        lift_block(module, fid, &mut body, &libs, &captured, &literals, &mut stats);
        module.functions[fid as usize].body = body;
    }
    stats
}

/// Whether the module names a global that can run or reach code this pass
/// cannot see: a dynamic chunk, a primitive metatable, or the debug library
/// (already covered by `env_introspection` for the last one).
fn mentions_dynamic_environment(module: &Module) -> bool {
    let mut found = false;
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Global(name) = e {
                if matches!(name.as_str(), "load" | "loadstring" | "getmetatable" | "debug") {
                    found = true;
                }
            }
        });
    }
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
/// literal assignment.
fn substitute_iteration(
    block: &mut Block,
    counter: VarId,
    value: i64,
    opcode_var: VarId,
    opcode: i64,
) {
    for stmt in &mut block.stmts {
        baka_analysis::walk::each_stmt_expr_mut(stmt, &mut |e| {
            if let Expr::Var(v) = e {
                if *v == counter {
                    *e = Expr::int(value);
                } else if *v == opcode_var {
                    *e = Expr::int(opcode);
                }
            }
        });
    }
}

fn substitute_expr(
    expr: &mut Expr,
    counter: VarId,
    value: i64,
    opcode_var: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
) {
    baka_analysis::walk::each_expr_mut(expr, &mut |e| {
        if let Expr::Var(v) = e {
            if *v == counter {
                *e = Expr::int(value);
            } else if *v == opcode_var {
                *e = Expr::int(opcode);
            } else if let Some(lit) = literals.get(v) {
                *e = Expr::Const(lit.clone());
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
    stats: &mut VmLiftStats,
) {
    // Nested loops are lifted first. An arm copied by an outer lift then holds
    // the already-specialised inner loop.
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Do(inner) => {
                lift_block(module, fid, inner, libs, captured, literals, stats)
            }
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches.iter_mut() {
                    lift_block(module, fid, body, libs, captured, literals, stats);
                }
                if let Some(body) = else_block {
                    lift_block(module, fid, body, libs, captured, literals, stats);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => {
                lift_block(module, fid, body, libs, captured, literals, stats)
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
        let lifted = lift_loop(
            module,
            fid,
            &block.stmts[..index],
            cond,
            body,
            span,
            libs,
            captured,
            literals,
        );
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
) -> Option<(Vec<Statement>, u64)> {
    let (counter, cmp, bound_expr) = counter_condition(cond)?;
    if !matches!(cmp, BinOp::Lt | BinOp::Le) {
        return None;
    }
    if module.var(counter).func != fid || module.var(counter).is_param {
        return None;
    }
    if captured.contains(&counter) {
        return None;
    }
    let bound = match eval_static(bound_expr, literals, libs)? {
        Literal::Int(value) => value,
        _ => return None,
    };
    let initial = initial_counter(before, counter, literals, libs)?;

    // The body is exactly the read and the dispatch chain.
    let [read_stmt, dispatch] = body.stmts.as_slice() else {
        return None;
    };
    let StmtKind::Local { vars: op_vars, values: read_values } = &read_stmt.kind else {
        return None;
    };
    let [op] = op_vars.as_slice() else {
        return None;
    };
    let [read] = read_values.as_slice() else {
        return None;
    };
    if *op == counter || captured.contains(op) {
        return None;
    }
    let StmtKind::If { branches, else_block } = &dispatch.kind else {
        return None;
    };
    if branches.is_empty() {
        return None;
    }

    // The conditions and the read name the only mutable inputs. No arm may
    // write one of them: the simulation would no longer describe the loop.
    let mut relation: BTreeSet<VarId> = BTreeSet::new();
    collect_vars(read, &mut relation);
    collect_vars(bound_expr, &mut relation);
    for (branch_cond, _) in branches {
        collect_vars(branch_cond, &mut relation);
    }
    relation.insert(counter);
    relation.insert(*op);

    let mut arms = Vec::with_capacity(branches.len());
    for (branch_cond, arm) in branches {
        let terminal = checked_arm(arm, counter, &relation, captured)?;
        arms.push((branch_cond.clone(), arm.clone(), terminal));
    }
    // The final else is the last arm: it runs when every condition was false.
    // An else shape that is not a clean arm (for example an `error` call) is
    // left out; the lift then refuses only if the simulation reaches it.
    let fallback = else_block
        .as_ref()
        .and_then(|arm| checked_arm(arm, counter, &relation, captured).map(|end| (arm.clone(), end)));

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
        let opcode = match eval_iteration(read, counter, value, u32::MAX, 0, literals, libs)? {
            Literal::Int(byte) => byte,
            _ => return None,
        };

        // Evaluate the dispatch conditions in source order. The first true
        // branch is the arm the interpreter enters.
        let mut selected = None;
        for (branch_cond, arm, terminal) in &arms {
            let test = eval_iteration(branch_cond, counter, value, *op, opcode, literals, libs)?;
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
                substitute_expr(&mut advance, counter, value, *op, opcode, literals);
                let next = match crate::const_eval::eval_with(&advance, libs)? {
                    Literal::Int(next) => next,
                    _ => return None,
                };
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
        substitute_iteration(&mut arm, counter, value, *op, opcode);

        let mut arm_vars = BTreeSet::new();
        crate::unroll::collect_body_vars(&arm, &mut arm_vars);
        statements += crate::unroll::count_statements(&arm) + 1;
        if statements > MAX_EMITTED_STATEMENTS {
            return None;
        }
        let declares_locals = arm_vars.iter().any(|v| *v != counter && *v != *op);
        if matches!(terminal, ArmEnd::Advance) {
            arm.stmts.push(Statement::new(
                StmtKind::Assign {
                    targets: vec![Place::Var(counter)],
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
    counter: VarId,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
) -> Option<ArmEnd> {
    let terminal = arm_end(arm, counter)?;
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
    if arm_vars.iter().any(|v| captured.contains(v)) {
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
fn arm_end(arm: &Block, counter: VarId) -> Option<ArmEnd> {
    let last = arm.stmts.last()?;
    match &last.kind {
        StmtKind::Assign { targets, values } => {
            let [Place::Var(target)] = targets.as_slice() else {
                return None;
            };
            if *target != counter || values.len() != 1 {
                return None;
            }
            Some(ArmEnd::Advance)
        }
        StmtKind::Break => Some(ArmEnd::Break),
        StmtKind::Return { .. } => Some(ArmEnd::Return),
        _ => None,
    }
}

/// `pc <= bound`, `pc < bound`, or the mirrored form where the counter is on
/// the right of the comparison.
fn counter_condition(cond: &Expr) -> Option<(VarId, BinOp, &Expr)> {
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    match (lhs.as_ref(), rhs.as_ref()) {
        (Expr::Var(counter), bound) => Some((*counter, *op, bound)),
        (bound, Expr::Var(counter)) => Some((*counter, flip(*op)?, bound)),
        _ => None,
    }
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
        return match eval_static(value, literals, libs)? {
            // Only an integer counter keeps the integer/float distinction of
            // every substituted read identical to the running loop.
            Literal::Int(value) => Some(value),
            _ => None,
        };
    }
    None
}

/// Evaluate a read or a condition for one iteration. The counter and opcode
/// are replaced by this iteration's literals first.
fn eval_iteration(
    expr: &Expr,
    counter: VarId,
    value: i64,
    op: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_expr(&mut probe, counter, value, op, opcode, literals);
    crate::const_eval::eval_with(&probe, libs)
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
                    if targets.iter().any(|t| matches!(t, Place::Var(v) if vars.contains(v))) {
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
