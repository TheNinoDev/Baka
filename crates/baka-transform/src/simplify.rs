//! Structural simplification: constant branches, empty blocks, redundant
//! truncation and provably safe algebraic identities.
//!
//! Every rewrite preserves evaluation order. Identities such as x + 0 are
//! only applied when x is already a numeric literal, because in Lua they also
//! perform a type conversion that removing them would drop.
//!
//! Three structural rewrites need an explicit proof:
//!
//! * a `repeat` whose `until` test is always true is only turned into a plain
//!   block when its body cannot break, continue, jump or return, so a
//!   `break` never ends up outside a loop;
//! * an empty `if cond then end` without an else is only removed when `cond`
//!   cannot run code: a literal or a plain variable read (through transparent
//!   truncation/type-assert nodes). Indexing may invoke `__index`, and calls,
//!   method calls, arithmetic on variables and table construction are kept;
//! * a counted `while` becomes a numeric `for` only when the counter has a
//!   single binding, a literal start, limit and nonzero step, and one trailing
//!   advance, when no closure, neighbouring statement or initializer can
//!   observe the binding, and when the range is exact in both forms (see
//!   `canonicalize_counted_loops`).
//!
//! These checks are intentionally syntactic and conservative. A condition
//! they reject stays in the output even when a deeper analysis could have
//! proven it pure.

use crate::const_eval;
use crate::library::LibraryKnowledge;
use baka_ir::*;
use baka_parser::{BinOp, Language, Span, UnOp};

#[derive(Default)]
pub struct SimplifyStats {
    pub branches: u64,
    pub statements: u64,
    pub expressions: u64,
    /// Number of block visits. Each block is visited exactly once per pass
    /// after the duplicate-recursion fix; a value far above the statement and
    /// block count means the traversal is repeating work.
    pub visits: u64,
    /// Library facts for this module. The default is deliberately
    /// conservative: no library call is folded without an explicit analysis.
    pub libs: LibraryKnowledge,
}

pub fn run(module: &mut Module) -> SimplifyStats {
    let mut stats = SimplifyStats::default();
    stats.libs = LibraryKnowledge::analyze(module);
    let captured = captured_vars(module);
    // Luau has a single number type, so an integral Num literal is the same
    // value as the matching integer literal. A Lua chunk keeps integer and
    // float counters distinct (visible through tostring), so only an actual
    // integer literal may become a for control value there.
    let luau = module.language == Language::Luau;
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        simplify_block(&mut body, &mut stats);
        recover_goto_loops(&mut body, &mut stats);
        strip_gotos(&mut body, &mut stats);
        canonicalize_counted_loops(&mut body, &captured, luau, &mut stats);
        module.functions[f].body = body;
    }
    stats
}

/// Locals that a closure can read or write.
///
/// Converting a `while` counter into a `for` control variable replaces one
/// shared cell with a fresh cell per iteration. That is unobservable only when
/// no closure can name the cell. The lowering records every captured binding
/// per function, so this is the same cheap list the unroll and reduction
/// passes use; a capture left in an unreachable closure only refuses a safe
/// rewrite, never accepts an unsafe one.
fn captured_vars(module: &Module) -> std::collections::BTreeSet<VarId> {
    module
        .functions
        .iter()
        .flat_map(|function| function.upvalues.iter().copied())
        .collect()
}

/// Rewrite a counted `while` loop into an equivalent numeric `for`.
///
/// The shapes are
///
/// ~~~lua
/// local i = 1
/// while i <= 5 do
///   ...
///   i = i + 1
/// end
/// ~~~
///
/// and its descending form `while i >= 1 ... i = i - 1`, with a literal step
/// other than one: `while i <= 9 ... i = i + 2` becomes
/// `for i = 1, 9, 2`. The advance must move the counter toward its bound, so
/// `<=` pairs with a positive step and `>=` with a negative one; a zero step
/// or a step with no exact integer value is refused. The same shape
/// applies when `i` is declared earlier in the block and assigned a
/// literal start before the loop. The start store need not be adjacent to the
/// loop: statements in between are allowed when they neither read nor write the
/// counter and are not themselves a top-level `goto` or label, because a jump
/// from before the store could otherwise reach the loop with the start value
/// unsaved. The `for` evaluates its literal start and limit once and advances
/// after every iteration that reaches the end of the body, exactly like the
/// trailing update. Anything a `for` would change refuses the rewrite:
///
/// * a closure captures the counter, because a `for` control variable is a
///   fresh cell per iteration while the `while` counter is shared;
/// * the body writes the counter anywhere besides its single trailing
///   `i = i + <step>` or `i = i - <step>`;
/// * the body contains `continue`, `goto` or a label, because `continue` skips
///   the trailing update in a `while` but advances a `for`, and a jump may
///   enter or leave the loop around the update;
/// * a statement between the start store and the loop reads or writes the
///   counter or is itself a `goto` or label, or a statement before the store
///   or after the loop reads or writes it, because the loop header becomes the
///   only binding and the outer local no longer exists. A label inside a
///   nested block can only be targeted from that block, so the gap's own level
///   is the only one checked;
/// * the range would step past the integer bounds: a Lua `while` wraps where
///   a numeric `for` stops on its iteration count, so the limit plus one
///   advance must stay representable (a limit of `i64::MAX` with step one is
///   the `i64::MAX` special case), and a Luau start, limit or step outside
///   `[-2^53, 2^53 - 1]` leaves the window where every value the rewrite emits
///   is an exact double, so the `while` is kept even when the loop cannot run;
/// * the enclosing `repeat ... until` condition reads the counter, because the
///   condition runs after the body and would no longer see the binding;
/// * the start store assigns the counter in more than one target slot, because
///   only the last store is the effective start and the rewrite can represent
///   just one of them;
/// * the declaring slot holds a non-literal value, because removing the binding
///   must not drop or reorder an evaluation;
/// * the initializer cannot be removed without dropping an evaluated value.
///
/// Removing both the declaration and the initializer is what keeps later
/// analyses correct: a `VarId` with two lexical bindings would let constant
/// propagation treat the control variable as a fixed value.
fn canonicalize_counted_loops(
    block: &mut Block,
    captured: &std::collections::BTreeSet<VarId>,
    luau: bool,
    stats: &mut SimplifyStats,
) {
    canonicalize_counted_loops_guarded(block, captured, luau, stats, None);
}

/// `tail` is the condition of the enclosing `repeat` when `block` is that
/// repeat's body. The condition is evaluated after the body and, like a later
/// statement, can still name a local declared at the top of the body; a
/// rewrite that turned that local into a `for` variable would make the read
/// resolve to a global instead.
fn canonicalize_counted_loops_guarded(
    block: &mut Block,
    captured: &std::collections::BTreeSet<VarId>,
    luau: bool,
    stats: &mut SimplifyStats,
    tail: Option<&Expr>,
) {
    for st in &mut block.stmts {
        if let StmtKind::Repeat { body, cond } = &mut st.kind {
            canonicalize_counted_loops_guarded(body, captured, luau, stats, Some(cond));
        } else {
            recurse_into_blocks(st, &mut |b| {
                canonicalize_counted_loops(b, captured, luau, stats)
            });
        }
    }
    let mut index = 1;
    while index < block.stmts.len() {
        if rewrite_counted_while(&mut block.stmts, index, captured, luau, tail) {
            stats.statements += 1;
        }
        index += 1;
    }
}

fn rewrite_counted_while(
    stmts: &mut Vec<Statement>,
    index: usize,
    captured: &std::collections::BTreeSet<VarId>,
    luau: bool,
    tail: Option<&Expr>,
) -> bool {
    let Some((cell, limit, step)) = counted_condition(&stmts[index], captured, luau) else {
        return false;
    };
    if tail.is_some_and(|cond| expr_reads_var(cond, cell)) {
        return false;
    }
    let Some(decl_index) = stmts[..index]
        .iter()
        .position(|st| matches!(&st.kind, StmtKind::Local { vars, .. } if vars.contains(&cell)))
    else {
        return false;
    };
    // The start value is established by the nearest preceding statement that
    // stores the counter: the declaration itself, or a later assignment. The
    // assignment need not be adjacent to the loop: the statements in between
    // are checked below for a read, a write or a jump, and the discarded start
    // value is a pure literal, so moving its evaluation to the for header is
    // unobservable.
    let mut init_index = decl_index;
    for (offset, st) in stmts[decl_index + 1..index].iter().enumerate().rev() {
        if matches!(
            &st.kind,
            StmtKind::Assign { targets, .. }
                if targets.iter().any(|t| matches!(t, Place::Var(v) if *v == cell))
        ) {
            init_index = decl_index + 1 + offset;
            break;
        }
    }
    let init_is_decl = init_index == decl_index;
    let start = if init_is_decl {
        let StmtKind::Local { vars, values } = &stmts[init_index].kind else {
            return false;
        };
        let Some(start) = literal_slot(vars, values, cell, luau) else {
            return false;
        };
        start
    } else {
        let StmtKind::Assign { targets, values } = &stmts[init_index].kind else {
            return false;
        };
        if targets.len() != values.len() {
            return false;
        }
        // Every target is evaluated left to right and the last store wins.
        // With the counter assigned twice only the last value is the start,
        // and stripping the first slot would leave a second store writing a
        // global that no longer exists.
        if targets
            .iter()
            .filter(|target| matches!(target, Place::Var(v) if *v == cell))
            .count()
            != 1
        {
            return false;
        }
        let Some(start) = literal_target(targets, values, cell, luau) else {
            return false;
        };
        start
    };
    if !counter_range_supported(start, limit, step, luau) {
        return false;
    }
    // The declaration slot must be removable without dropping evaluation.
    // Removing a slot from a multi-target initializer is only faithful when
    // every target has exactly one value; an expanding tail would move which
    // target receives which value.
    let StmtKind::Local { vars, values } = &stmts[decl_index].kind else {
        return false;
    };
    if !values.is_empty() {
        if values.len() != vars.len() {
            return false;
        }
        let Some(slot) = vars.iter().position(|v| *v == cell) else {
            return false;
        };
        let Some(value) = values.get(slot) else {
            return false;
        };
        // The discarded binding must be a pure numeric literal. A unary minus
        // over one evaluates without side effects, so it may go as well.
        if integral_value(value, luau).is_none() {
            return false;
        }
    }
    // The outer binding must not be observed before or after the loop, and
    // nothing between the start store and the loop may observe or overwrite
    // it. A jump in that gap could enter the loop without executing the start
    // store, which the for header would silently turn into an initialization.
    if stmts_read_var(&stmts[..init_index], cell) || stmts_write_var(&stmts[..init_index], cell) {
        return false;
    }
    if stmts_read_var(&stmts[init_index..init_index + 1], cell) {
        return false;
    }
    if stmts_read_var(&stmts[init_index + 1..index], cell)
        || stmts_write_var(&stmts[init_index + 1..index], cell)
        || stmts_have_top_level_jump(&stmts[init_index + 1..index])
    {
        return false;
    }
    if stmts_read_var(&stmts[index + 1..], cell) || stmts_write_var(&stmts[index + 1..], cell) {
        return false;
    }
    // ---- mutate ----
    let mut body = match &mut stmts[index].kind {
        StmtKind::While { body, .. } => std::mem::take(body),
        _ => unreachable!(),
    };
    body.stmts.pop();
    let mut removed_before = 0usize;
    if init_is_decl {
        strip_local_var(&mut stmts[decl_index], cell);
        if local_is_empty(&stmts[decl_index]) {
            stmts.remove(decl_index);
            removed_before += 1;
        }
    } else {
        strip_assign_target(&mut stmts[init_index], cell);
        if assign_is_empty(&stmts[init_index]) {
            stmts.remove(init_index);
            removed_before += 1;
        }
        strip_local_var(&mut stmts[decl_index], cell);
        if local_is_empty(&stmts[decl_index]) {
            stmts.remove(decl_index);
            removed_before += 1;
        }
    }
    stmts[index - removed_before].kind = StmtKind::NumericFor {
        var: cell,
        start: Expr::int(start),
        limit: Expr::int(limit),
        step: if step == 1 {
            None
        } else {
            Some(Expr::int(step))
        },
        body,
    };
    true
}

fn counted_condition(
    st: &Statement,
    captured: &std::collections::BTreeSet<VarId>,
    luau: bool,
) -> Option<(VarId, i64, i64)> {
    let StmtKind::While { cond, body } = &st.kind else {
        return None;
    };
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    let Expr::Var(cell) = &**lhs else {
        return None;
    };
    let Some(limit) = integral_value(rhs, luau) else {
        return None;
    };
    if captured.contains(cell) {
        return None;
    }
    let (last, rest) = body.stmts.split_last()?;
    let step = counter_step(last, *cell, luau)?;
    // The advance must move toward the bound the condition compares against:
    // a step of the opposite sign never reaches it.
    let ascending = match op {
        BinOp::Le => true,
        BinOp::Ge => false,
        _ => return None,
    };
    if ascending != (step > 0) {
        return None;
    }
    if stmts_write_var(rest, *cell) || stmts_have_jump(rest) {
        return None;
    }
    Some((*cell, limit, step))
}

/// The exact integer value of a counter literal.
///
/// In a Lua chunk only an integer literal (possibly under a unary minus) is
/// accepted: a float would make the counter a float, which `tostring` can
/// observe. Luau has one number type, so an integral float literal is the same
/// value there.
fn integral_value(e: &Expr, luau: bool) -> Option<i64> {
    let (negative, inner) = match e {
        Expr::Unary {
            op: UnOp::Neg,
            operand,
        } => (true, &**operand),
        _ => (false, e),
    };
    let value = match inner.as_const()? {
        Literal::Int(value) => *value,
        Literal::Num(value) if luau => {
            let value = if negative { -*value } else { *value };
            // A negative zero is a distinct value (1 / -0.0 is -inf), and an
            // integer 0 would lose that sign.
            if !value.is_finite() || value.fract() != 0.0 || (value == 0.0 && value.is_sign_negative())
            {
                return None;
            }
            return Literal::Num(value).as_i64();
        }
        _ => return None,
    };
    if negative {
        value.checked_neg()
    } else {
        Some(value)
    }
}

/// Whether a `while` and a numeric `for` advance identically over the range.
///
/// A Lua integer `while` wraps at the integer bounds, where a numeric `for`
/// stops on its precomputed iteration count. The first advance past the bound
/// must therefore stay representable: every visited value lies on the bounded
/// side of `limit`, so `limit + step` being representable covers the whole
/// range. With step one that is exactly `limit != i64::MAX`.
///
/// Luau numbers are doubles and its numeric `for` adds the step and compares
/// on every iteration, so the sequence of control values is identical to the
/// `while`'s. The rewrite still drives the loop with integer literals: every
/// value in the header must lie in `[-2^53, 2^53 - 1]`, where an integer
/// literal and the double it denotes are the same value, so each emits as an
/// exact double. The window is required even when the loop cannot run.
fn counter_range_supported(start: i64, limit: i64, step: i64, luau: bool) -> bool {
    if step == 0 {
        return false;
    }
    if !luau {
        return limit.checked_add(step).is_some();
    }
    const EXACT: i64 = 1 << 53;
    [start, limit, step]
        .iter()
        .all(|value| (-EXACT..=EXACT - 1).contains(value))
}

fn literal_slot(vars: &[VarId], values: &[Expr], cell: VarId, luau: bool) -> Option<i64> {
    let slot = vars.iter().position(|v| *v == cell)?;
    integral_value(values.get(slot)?, luau)
}

fn literal_target(
    targets: &[Place],
    values: &[Expr],
    cell: VarId,
    luau: bool,
) -> Option<i64> {
    let slot = targets
        .iter()
        .position(|target| matches!(target, Place::Var(v) if *v == cell))?;
    integral_value(values.get(slot)?, luau)
}

/// The literal advance of `i = i + <step>` or `i = i - <step>`.
///
/// A zero step is not an advance and is refused. A Lua chunk accepts only
/// integer literals, for the same reason as the start and limit; Luau accepts
/// an integral number literal. The counter may sit on either side of an
/// addition, but a subtraction only advances when the counter is the left
/// operand.
fn counter_step(st: &Statement, cell: VarId, luau: bool) -> Option<i64> {
    let StmtKind::Assign { targets, values } = &st.kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    if !matches!(&targets[0], Place::Var(v) if *v == cell) {
        return None;
    }
    let Expr::Binary { op, lhs, rhs } = &values[0] else {
        return None;
    };
    let is_cell = |e: &Expr| matches!(e, Expr::Var(v) if *v == cell);
    let step = if is_cell(lhs) {
        match op {
            BinOp::Add => integral_value(rhs, luau)?,
            BinOp::Sub => integral_value(rhs, luau)?.checked_neg()?,
            _ => return None,
        }
    } else if is_cell(rhs) && *op == BinOp::Add {
        integral_value(lhs, luau)?
    } else {
        return None;
    };
    (step != 0).then_some(step)
}

fn strip_local_var(st: &mut Statement, cell: VarId) {
    if let StmtKind::Local { vars, values } = &mut st.kind {
        if let Some(slot) = vars.iter().position(|v| *v == cell) {
            vars.remove(slot);
            if slot < values.len() {
                values.remove(slot);
            }
        }
    }
}

fn strip_assign_target(st: &mut Statement, cell: VarId) {
    if let StmtKind::Assign { targets, values } = &mut st.kind {
        if let Some(slot) = targets
            .iter()
            .position(|target| matches!(target, Place::Var(v) if *v == cell))
        {
            targets.remove(slot);
            if slot < values.len() {
                values.remove(slot);
            }
        }
    }
}

fn local_is_empty(st: &Statement) -> bool {
    matches!(&st.kind, StmtKind::Local { vars, .. } if vars.is_empty())
}

fn assign_is_empty(st: &Statement) -> bool {
    matches!(&st.kind, StmtKind::Assign { targets, .. } if targets.is_empty())
}

fn stmts_write_var(stmts: &[Statement], cell: VarId) -> bool {
    stmts.iter().any(|st| match &st.kind {
        StmtKind::Assign { targets, .. } => targets
            .iter()
            .any(|target| matches!(target, Place::Var(v) if *v == cell)),
        StmtKind::Do(block) => stmts_write_var(&block.stmts, cell),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches
                .iter()
                .any(|(_, block)| stmts_write_var(&block.stmts, cell))
                || else_block
                    .as_ref()
                    .is_some_and(|block| stmts_write_var(&block.stmts, cell))
        }
        StmtKind::While { body, .. }
        | StmtKind::Repeat { body, .. }
        | StmtKind::NumericFor { body, .. }
        | StmtKind::GenericFor { body, .. } => stmts_write_var(&body.stmts, cell),
        _ => false,
    })
}

/// Whether the statements at this level are themselves a goto or a label.
///
/// A label declared inside a nested block is only visible to jumps in that
/// block; a jump from before the counter's start store cannot enter it. A
/// top-level label can be reached from before the store, so only the
/// statements at the gap's own level are checked.
fn stmts_have_top_level_jump(stmts: &[Statement]) -> bool {
    stmts
        .iter()
        .any(|st| matches!(&st.kind, StmtKind::Goto(_) | StmtKind::Label(_)))
}

fn stmts_have_jump(stmts: &[Statement]) -> bool {
    stmts.iter().any(|st| match &st.kind {
        StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_) => true,
        StmtKind::Do(block) => stmts_have_jump(&block.stmts),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches
                .iter()
                .any(|(_, block)| stmts_have_jump(&block.stmts))
                || else_block
                    .as_ref()
                    .is_some_and(|block| stmts_have_jump(&block.stmts))
        }
        StmtKind::While { body, .. }
        | StmtKind::Repeat { body, .. }
        | StmtKind::NumericFor { body, .. }
        | StmtKind::GenericFor { body, .. } => stmts_have_jump(&body.stmts),
        _ => false,
    })
}

fn stmts_read_var(stmts: &[Statement], cell: VarId) -> bool {
    stmts.iter().any(|st| match &st.kind {
        StmtKind::Local { values, .. } => values.iter().any(|e| expr_reads_var(e, cell)),
        StmtKind::Assign { targets, values } => {
            values.iter().any(|e| expr_reads_var(e, cell))
                || targets.iter().any(|target| match target {
                    Place::Index { obj, key } => {
                        expr_reads_var(obj, cell) || expr_reads_var(key, cell)
                    }
                    _ => false,
                })
        }
        StmtKind::Expr(e) => expr_reads_var(e, cell),
        StmtKind::Do(block) => stmts_read_var(&block.stmts, cell),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches.iter().any(|(cond, block)| {
                expr_reads_var(cond, cell) || stmts_read_var(&block.stmts, cell)
            }) || else_block
                .as_ref()
                .is_some_and(|block| stmts_read_var(&block.stmts, cell))
        }
        StmtKind::While { cond, body } => {
            expr_reads_var(cond, cell) || stmts_read_var(&body.stmts, cell)
        }
        StmtKind::Repeat { body, cond } => {
            stmts_read_var(&body.stmts, cell) || expr_reads_var(cond, cell)
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            expr_reads_var(start, cell)
                || expr_reads_var(limit, cell)
                || step.as_ref().is_some_and(|step| expr_reads_var(step, cell))
                || stmts_read_var(&body.stmts, cell)
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            exprs.iter().any(|e| expr_reads_var(e, cell)) || stmts_read_var(&body.stmts, cell)
        }
        StmtKind::Return { values } => values.iter().any(|e| expr_reads_var(e, cell)),
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => false,
    })
}

fn expr_reads_var(e: &Expr, cell: VarId) -> bool {
    let mut found = false;
    baka_analysis::walk::each_expr(e, &mut |node| {
        if matches!(node, Expr::Var(v) if *v == cell) {
            found = true;
        }
    });
    found
}

/// Recover a loop written as a label plus backward gotos:
///
/// ~~~lua
/// ::again::
/// if state == 1 then ... state = 2 goto again
/// elseif state == 2 then ... state = 0 end
/// if state ~= 0 then goto again end
/// ~~~
///
/// The block after the label becomes a `while true` loop, a tail
/// `if cond then goto again end` becomes `if not cond then break end`,
/// and a trailing `goto again` at the end of a dispatch branch falls into the
/// next iteration (the loop end), which is the same control transfer. The
/// rewrite only fires when every reference to the label is one of those three
/// shapes and no break would change which loop it targets.
fn recover_goto_loops(block: &mut Block, stats: &mut SimplifyStats) {
    for st in &mut block.stmts {
        recurse_into_blocks(st, &mut |b| recover_goto_loops(b, stats));
    }
    let mut i = 0;
    while i < block.stmts.len() {
        let is_label = matches!(block.stmts[i].kind, StmtKind::Label(_));
        if is_label {
            if let Some((stmt, consumed)) = try_goto_loop(&block.stmts, i) {
                block.stmts.splice(i..i + consumed, std::iter::once(stmt));
                stats.branches += 1;
                continue;
            }
        }
        i += 1;
    }
}

fn try_goto_loop(stmts: &[Statement], label_index: usize) -> Option<(Statement, usize)> {
    let StmtKind::Label(name) = &stmts[label_index].kind else {
        return None;
    };
    let span = stmts[label_index].span;
    // A jump from before the label would target the loop entry. Wrapping the
    // region would leave that jump dangling, so such a shape is left alone.
    if stmts[..label_index]
        .iter()
        .any(|s| stmt_contains_goto(s, name))
    {
        return None;
    }
    // A loop written with gotos has one tail control statement at block level:
    // either `goto name` or `if cond then goto name end`. Later candidates are
    // post-loop code and cannot target the label; the last candidate is the
    // real back edge, so an earlier conditional restart remains inside the
    // body and is checked below.
    let mut tail: Option<(usize, Option<Expr>)> = None;
    for (index, st) in stmts.iter().enumerate().skip(label_index + 1) {
        match &st.kind {
            StmtKind::Goto(target) if target == name => {
                tail = Some((index, None));
            }
            StmtKind::If { branches, else_block } if else_block.is_none() && branches.len() == 1 => {
                let (cond, branch) = &branches[0];
                if branch.stmts.len() == 1 {
                    if matches!(&branch.stmts[0].kind, StmtKind::Goto(target) if target == name) {
                        tail = Some((index, Some(cond.clone())));
                    }
                }
            }
            _ => {}
        }
    }
    let (tail_index, tail_cond) = tail?;
    if tail_index == label_index + 1 {
        return None;
    }
    // Nothing after the loop may jump back to the label: the label is removed
    // by this rewrite.
    if stmts[tail_index + 1..]
        .iter()
        .any(|s| stmt_contains_goto(s, name))
    {
        return None;
    }
    let mut body: Vec<Statement> = stmts[label_index + 1..tail_index].to_vec();
    // A trailing goto inside the final dispatch if restarts the loop; ending
    // the loop body does exactly that only when the tail test has already been
    // folded into a guard, which the rewrite below guarantees.
    if let Some(StmtKind::If { branches, else_block }) = body.last_mut().map(|s| &mut s.kind) {
        for (_, branch) in branches.iter_mut() {
            if matches!(branch.stmts.last().map(|s| &s.kind), Some(StmtKind::Goto(target)) if target == name)
            {
                branch.stmts.pop();
            }
        }
        if let Some(block) = else_block {
            if matches!(block.stmts.last().map(|s| &s.kind), Some(StmtKind::Goto(target)) if target == name)
            {
                block.stmts.pop();
            }
        }
    }
    // Any other reference would need the label to survive.
    let body_block = Block::new(body.clone());
    if stmt_contains_goto(&Statement::new(StmtKind::Do(body_block.clone()), span), name) {
        return None;
    }
    // A break or continue in the region would bind to the new loop instead of
    // the surrounding one.
    if body_block_has_loop_control(&body_block) {
        return None;
    }
    if let Some(cond) = tail_cond {
        body.push(Statement::new(
            StmtKind::If {
                branches: vec![
                    (
                        negate_condition(cond),
                        Block::new(vec![Statement::new(StmtKind::Break, span)]),
                    ),
                ],
                else_block: None,
            },
            span,
        ));
    }
    let stmt = Statement::new(
        StmtKind::While {
            cond: Expr::Const(Literal::Bool(true)),
            body: Block::new(body),
        },
        span,
    );
    Some((stmt, tail_index - label_index + 1))
}
fn negate_condition(cond: Expr) -> Expr {
    if let Expr::Binary { op, lhs, rhs } = cond {
        let inverted = match op {
            BinOp::Eq => Some(BinOp::Ne),
            BinOp::Ne => Some(BinOp::Eq),
            BinOp::Lt => Some(BinOp::Ge),
            BinOp::Le => Some(BinOp::Gt),
            BinOp::Gt => Some(BinOp::Le),
            BinOp::Ge => Some(BinOp::Lt),
            _ => None,
        };
        if let Some(op) = inverted {
            return Expr::Binary { op, lhs, rhs };
        }
        return Expr::Unary {
            op: UnOp::Not,
            operand: Box::new(Expr::Binary { op, lhs, rhs }),
        };
    }
    Expr::Unary {
        op: UnOp::Not,
        operand: Box::new(cond),
    }
}

fn body_block_has_loop_control(block: &Block) -> bool {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Break | StmtKind::Continue => return true,
            StmtKind::Do(b) => {
                if body_block_has_loop_control(b) {
                    return true;
                }
            }
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    if body_block_has_loop_control(b) {
                        return true;
                    }
                }
                if let Some(b) = else_block {
                    if body_block_has_loop_control(b) {
                        return true;
                    }
                }
            }
            // A break inside a nested loop belongs to that loop.
            StmtKind::While { .. }
            | StmtKind::Repeat { .. }
            | StmtKind::NumericFor { .. }
            | StmtKind::GenericFor { .. } => {}
            _ => {}
        }
    }
    false
}

fn stmt_contains_goto(st: &Statement, name: &str) -> bool {
    if let StmtKind::Goto(target) = &st.kind {
        if target == name {
            return true;
        }
    }
    let mut found = false;
    recurse_into_blocks_ref(st, &mut |b| {
        if b.stmts.iter().any(|s| stmt_contains_goto(s, name)) {
            found = true;
        }
    });
    found
}

/// Remove jumps whose destination is the next statement and labels that no
/// remaining goto can reach.
///
/// A `goto L` immediately followed (up to other labels) by `::L::` transfers
/// control to exactly where execution would continue anyway. Dropping it is a
/// pure no-op. Labels are no-ops too, so a label whose name no goto mentions is
/// unreachable by construction and can go as well.
///
/// The pass only reasons about names within one function body: a goto in a
/// nested closure cannot target a label outside it, and closures are separate
/// functions in the MIR.
fn strip_gotos(body: &mut Block, stats: &mut SimplifyStats) {
    loop {
        let mut changed = false;
        strip_jump_pass(body, &mut changed);
        if !changed {
            break;
        }
    }
    let mut used: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    collect_goto_names(body, &mut used);
    strip_label_pass(body, &used, stats);
}

/// One recursive sweep that drops every goto which lands on the following
/// statement.
fn strip_jump_pass(block: &mut Block, changed: &mut bool) {
    let mut stmts: Vec<Statement> = block.stmts.drain(..).collect();
    let mut i = 0;
    while i < stmts.len() {
        let target = match &stmts[i].kind {
            StmtKind::Goto(name) => Some(name.clone()),
            _ => None,
        };
        let mut redundant = false;
        if let Some(name) = target {
            for next in &stmts[i + 1..] {
                match &next.kind {
                    StmtKind::Label(label) => {
                        if *label == name {
                            redundant = true;
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        if redundant {
            stmts.remove(i);
            *changed = true;
            continue;
        }
        i += 1;
    }
    for st in &mut stmts {
        recurse_into_blocks(st, &mut |b| strip_jump_pass(b, changed));
    }
    block.stmts = stmts;
}

fn collect_goto_names(block: &Block, used: &mut std::collections::BTreeSet<String>) {
    for st in &block.stmts {
        if let StmtKind::Goto(name) = &st.kind {
            used.insert(name.clone());
        }
        recurse_into_blocks_ref(st, &mut |b| collect_goto_names(b, used));
    }
}

fn strip_label_pass(
    block: &mut Block,
    used: &std::collections::BTreeSet<String>,
    stats: &mut SimplifyStats,
) {
    let mut out: Vec<Statement> = Vec::with_capacity(block.stmts.len());
    for mut st in block.stmts.drain(..) {
        if let StmtKind::Label(name) = &st.kind {
            if !used.contains(name) {
                stats.statements += 1;
                continue;
            }
        }
        recurse_into_blocks(&mut st, &mut |b| strip_label_pass(b, used, stats));
        out.push(st);
    }
    block.stmts = out;
}

fn recurse_into_blocks(st: &mut Statement, f: &mut dyn FnMut(&mut Block)) -> bool {
    match &mut st.kind {
        StmtKind::Do(b) => f(b),
        StmtKind::If { branches, else_block } => {
            for (_, b) in branches.iter_mut() {
                f(b);
            }
            if let Some(b) = else_block {
                f(b);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => f(body),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => f(body),
        _ => return false,
    }
    true
}

fn recurse_into_blocks_ref(st: &Statement, f: &mut dyn FnMut(&Block)) {
    match &st.kind {
        StmtKind::Do(b) => f(b),
        StmtKind::If { branches, else_block } => {
            for (_, b) in branches {
                f(b);
            }
            if let Some(b) = else_block {
                f(b);
            }
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => f(body),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => f(body),
        _ => {}
    }
}

/// True when no execution can reach the end of the block: its last statement
/// always transfers control (return, break, continue, goto, or a construct all
/// of whose paths transfer it). Used to drop a `do` wrapper that came from a
/// folded branch, because no local declared in it can be observed afterwards.
fn block_exits(block: &Block) -> bool {
    block.stmts.last().map(stmt_exits).unwrap_or(false)
}

/// True when a label or goto appears anywhere in the block.
///
/// Lua labels are visible in their own block and nested blocks, and an inner
/// label may shadow an outer one with the same name. Moving statements out of a
/// `do` block would make its labels visible to a goto that previously resolved
/// to a different label, so a block carrying either is never spliced.
fn block_has_jump_name(block: &Block) -> bool {
    block.stmts.iter().any(stmt_has_jump_name)
}

fn stmt_has_jump_name(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Goto(_) | StmtKind::Label(_) => true,
        StmtKind::Do(inner) => block_has_jump_name(inner),
        StmtKind::If { branches, else_block } => {
            branches.iter().any(|(_, b)| block_has_jump_name(b))
                || else_block.as_ref().map(block_has_jump_name).unwrap_or(false)
        }
        StmtKind::While { body, .. }
        | StmtKind::Repeat { body, .. }
        | StmtKind::NumericFor { body, .. }
        | StmtKind::GenericFor { body, .. } => block_has_jump_name(body),
        _ => false,
    }
}

fn stmt_exits(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Return { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_) => true,
        StmtKind::Do(inner) => block_exits(inner),
        StmtKind::If { branches, else_block } => {
            !branches.is_empty()
                && branches.iter().all(|(_, b)| block_exits(b))
                && else_block.as_ref().map(block_exits).unwrap_or(false)
        }
        _ => false,
    }
}

pub fn simplify_block(b: &mut Block, stats: &mut SimplifyStats) {
    stats.visits += 1;
    let total = b.stmts.len();
    let mut out: Vec<Statement> = Vec::with_capacity(total);
    for (index, mut st) in b.stmts.drain(..).enumerate() {
        simplify_stmt(&mut st, stats);
        // A fully folded if is lowered to the block that always runs.
        let mut folded_if: Option<Block> = None;
        if let StmtKind::If { branches, else_block } = &mut st.kind {
            if branches.is_empty() {
                folded_if = Some(else_block.take().unwrap_or_default());
            }
        }
        if let Some(inner) = folded_if {
            st.kind = StmtKind::Do(inner);
        }
        // simplify_stmt has already simplified the body of a Do statement and
        // of an if that folded into one. Simplifying it again here would double
        // the work at every nesting level, which is exponential in the depth of
        // a chain of `do` or `if true then` statements.
        if let StmtKind::Do(inner) = st.kind {
            if inner.stmts.is_empty() {
                stats.statements += 1;
                continue;
            }
            // A block that never falls through cannot leak a local binding to
            // the enclosing scope, so its wrapper is removable. This is what
            // turns a folded `if true then ... end` into its body instead of
            // an ever deeper tower of `do` blocks. The wrapper may only be
            // removed when the block is the last statement of the enclosing
            // block: a copied `return` followed by another statement is
            // invalid Lua, and a copied `break` would bind to a different
            // loop. Unreachable statements after it belong to dead-code
            // removal, which may be disabled.
            if block_exits(&inner) && !block_has_jump_name(&inner) && index + 1 == total {
                stats.statements += 1;
                out.extend(inner.stmts);
                continue;
            }
            st.kind = StmtKind::Do(inner);
            out.push(st);
        } else {
            out.push(st);
        }
    }
    b.stmts = out;
}

fn simplify_stmt(st: &mut Statement, stats: &mut SimplifyStats) {
    match &mut st.kind {
        StmtKind::Local { values, .. } => {
            for e in values.iter_mut() {
                simplify_expr(e, stats);
            }
        }
        StmtKind::Assign { targets, values } => {
            for e in values.iter_mut() {
                simplify_expr(e, stats);
            }
            for t in targets.iter_mut() {
                if let Place::Index { obj, key } = t {
                    simplify_expr(obj, stats);
                    simplify_expr(key, stats);
                }
            }
        }
        StmtKind::Expr(e) => simplify_expr(e, stats),
        StmtKind::Do(inner) => simplify_block(inner, stats),
        StmtKind::If { branches, else_block } => simplify_if(branches, else_block, st.span, stats),
        StmtKind::While { cond, body } => {
            simplify_expr(cond, stats);
            simplify_block(body, stats);
            if let Some(lit) = cond.as_literal() {
                if !lit.truthy() {
                    stats.branches += 1;
                    st.kind = StmtKind::Do(Block::default());
                    return;
                }
            }
        }
        StmtKind::Repeat { body, cond } => {
            simplify_block(body, stats);
            simplify_expr(cond, stats);
            if let Some(lit) = cond.as_literal() {
                if lit.truthy() {
                    // The body runs exactly once, but only when it cannot
                    // transfer control out of the loop: a `break` would become
                    // a `break` outside any loop, which is invalid Lua.
                    if block_has_escaping_control(body) {
                        return;
                    }
                    stats.branches += 1;
                    st.kind = StmtKind::Do(std::mem::take(body));
                    return;
                }
            }
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            simplify_expr(start, stats);
            simplify_expr(limit, stats);
            if let Some(s) = step {
                simplify_expr(s, stats);
            }
            simplify_block(body, stats);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs.iter_mut() {
                simplify_expr(e, stats);
            }
            simplify_block(body, stats);
        }
        StmtKind::Return { values } => {
            for e in values.iter_mut() {
                simplify_expr(e, stats);
            }
        }
        StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

/// Whether evaluating this condition can run user code or raise an error.
///
/// Only literals and plain variable reads qualify. Globals are excluded
/// because `_ENV` may carry an `__index` metamethod, indexing may invoke
/// `__index`, and every call or method call is observable. Truncation and
/// type assertions are transparent.
fn condition_is_side_effect_free(e: &Expr) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            condition_is_side_effect_free(inner)
        }
        _ => false,
    }
}

/// Whether the body of a repeat loop contains a transfer that would stop
/// binding to that loop once the body becomes a plain block.
///
/// A `break` or `continue` inside a nested loop binds to that nested loop and
/// is therefore harmless; a `goto` or `return` anywhere in the body still
/// leaves the enclosing function, so it is treated as escaping. The check is
/// deliberately conservative about gotos: a jump that stays inside the body
/// would also be safe, but proving its target is not needed here.
fn block_has_escaping_control(block: &Block) -> bool {
    block_has_escaping_control_inner(block, false)
}

fn block_has_escaping_control_inner(block: &Block, inside_loop: bool) -> bool {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Return { .. } | StmtKind::Goto(_) => return true,
            StmtKind::Break | StmtKind::Continue => {
                if !inside_loop {
                    return true;
                }
            }
            StmtKind::Do(inner) => {
                if block_has_escaping_control_inner(inner, inside_loop) {
                    return true;
                }
            }
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    if block_has_escaping_control_inner(inner, inside_loop) {
                        return true;
                    }
                }
                if let Some(inner) = else_block {
                    if block_has_escaping_control_inner(inner, inside_loop) {
                        return true;
                    }
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => {
                if block_has_escaping_control_inner(body, true) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn simplify_if(
    branches: &mut Vec<(Expr, Block)>,
    else_block: &mut Option<Block>,
    span: Span,
    stats: &mut SimplifyStats,
) {
    // Fold conditions, keeping the first provably true branch.
    let mut kept: Vec<(Expr, Block)> = Vec::new();
    let mut taken: Option<Block> = None;
    for (mut cond, mut block) in branches.drain(..) {
        simplify_expr(&mut cond, stats);
        simplify_block(&mut block, stats);
        match cond.as_literal() {
            Some(lit) if !lit.truthy() => {
                stats.branches += 1;
            }
            Some(_) => {
                stats.branches += 1;
                taken = Some(block);
                break;
            }
            None => kept.push((cond, block)),
        }
    }
    if taken.is_none() {
        if let Some(mut b) = else_block.take() {
            simplify_block(&mut b, stats);
            *else_block = Some(b);
        }
    }
    if let Some(block) = taken {
        *branches = Vec::new();
        *else_block = Some(block);
        return;
    }
    *branches = kept;
    if branches.is_empty() {
        return;
    }
    // An empty then-branch becomes a negated condition around the else block.
    if branches.len() == 1 && branches[0].1.stmts.is_empty() {
        if let Some(b) = else_block.take() {
            let (cond, _) = branches.pop().unwrap();
            *branches = vec![(
                Expr::Unary { op: UnOp::Not, operand: Box::new(cond) },
                b,
            )];
            stats.branches += 1;
        } else if condition_is_side_effect_free(&branches[0].0) {
            *branches = Vec::new();
            stats.branches += 1;
        }
    }
    let _ = span;
}

pub fn simplify_expr(e: &mut Expr, stats: &mut SimplifyStats) {
    match e {
        Expr::Index(obj, key) => {
            simplify_expr(obj, stats);
            simplify_expr(key, stats);
        }
        Expr::Call { func, args } => {
            simplify_expr(func, stats);
            for a in args.iter_mut() {
                simplify_expr(a, stats);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            simplify_expr(obj, stats);
            for a in args.iter_mut() {
                simplify_expr(a, stats);
            }
        }
        Expr::Table(entries) => {
            for entry in entries.iter_mut() {
                match entry {
                    TableEntry::Value(v) => simplify_expr(v, stats),
                    TableEntry::Named { value, .. } => simplify_expr(value, stats),
                    TableEntry::Indexed { key, value } => {
                        simplify_expr(key, stats);
                        simplify_expr(value, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            simplify_expr(lhs, stats);
            simplify_expr(rhs, stats);
        }
        Expr::FastPow { base, .. } => simplify_expr(base, stats),
        Expr::Unary { operand, .. } => simplify_expr(operand, stats),
        Expr::Truncate(inner) => {
            simplify_expr(inner, stats);
            match inner.as_ref() {
                Expr::Truncate(inner2) => {
                    *e = Expr::Truncate(inner2.clone());
                    stats.expressions += 1;
                }
                Expr::Const(lit) => {
                    *e = Expr::Const(lit.clone());
                    stats.expressions += 1;
                }
                _ => {}
            }
        }
        Expr::TypeAssert(inner, _) => {
            simplify_expr(inner, stats);
            let inner = inner.clone();
            *e = *inner;
            stats.expressions += 1;
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            simplify_expr(cond, stats);
            simplify_expr(then_body, stats);
            simplify_expr(else_body, stats);
        }
        Expr::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPartIr::Expr(x) = p {
                    simplify_expr(x, stats);
                }
            }
        }
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => return,
    }
    if let Some(lit) = const_eval::eval_with(e, &stats.libs) {
        let same = e.as_literal().map(|l| l.key_bits() == lit.key_bits()).unwrap_or(false);
        if !same {
            *e = Expr::Const(lit);
            stats.expressions += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nested_ifs(depth: usize) -> Block {
        let span = Span::new(0, 0);
        let mut block = Block::new(vec![Statement {
            kind: StmtKind::Return { values: Vec::new() },
            span,
        }]);
        for _ in 0..depth {
            block = Block::new(vec![Statement {
                kind: StmtKind::If {
                    branches: vec![(Expr::Const(Literal::Bool(true)), block)],
                    else_block: None,
                },
                span,
            }]);
        }
        block
    }

    #[test]
    fn an_exiting_block_is_not_spliced_before_another_statement() {
        // A folded `if true then return end` becomes `do return end`. Moving
        // that return out of its block while a statement still follows would
        // both make the following statement unreachable and produce source
        // that does not parse, because a return must end its block.
        let span = Span::new(0, 0);
        let mut block = Block::new(vec![
            Statement::new(
                StmtKind::Do(Block::new(vec![Statement::new(
                    StmtKind::Return { values: Vec::new() },
                    span,
                )])),
                span,
            ),
            Statement::new(StmtKind::Expr(Expr::Const(Literal::Nil)), span),
        ]);
        let mut stats = SimplifyStats::default();
        stats.libs = LibraryKnowledge::pristine_only();
        simplify_block(&mut block, &mut stats);
        assert!(
            matches!(block.stmts[0].kind, StmtKind::Do(_)),
            "an exiting block before another statement lost its wrapper: {block:?}"
        );
        assert_eq!(block.stmts.len(), 2, "a statement was dropped: {block:?}");
    }

    #[test]
    fn an_exiting_block_at_the_end_is_spliced() {
        let span = Span::new(0, 0);
        let mut block = Block::new(vec![
            Statement::new(
                StmtKind::Do(Block::new(vec![Statement::new(
                    StmtKind::Return { values: Vec::new() },
                    span,
                )])),
                span,
            ),
        ]);
        let mut stats = SimplifyStats::default();
        stats.libs = LibraryKnowledge::pristine_only();
        simplify_block(&mut block, &mut stats);
        assert!(
            matches!(block.stmts[0].kind, StmtKind::Return { .. }),
            "a trailing exiting block kept its wrapper: {block:?}"
        );
    }

    #[test]
    fn folded_nested_if_blocks_are_visited_once() {
        // The pass used to simplify the body of a folded if again after
        // simplify_stmt had already done it. That doubles the work at every
        // level, so 24 nested \`if true then\` statements took seconds and a
        // slightly longer chain effectively hung.
        let depth = 64u64;
        let mut block = nested_ifs(depth as usize);
        let mut stats = SimplifyStats::default();
        stats.libs = LibraryKnowledge::pristine_only();
        simplify_block(&mut block, &mut stats);
        assert_eq!(stats.branches, depth, "every branch should fold exactly once");
        assert!(
            stats.visits <= depth + 2,
            "{} block visits for {depth} nested ifs",
            stats.visits
        );
    }
}
