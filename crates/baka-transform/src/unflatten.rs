//! Reconstruction of simple flattened control flow.
//!
//! A common obfuscation rewrites straight-line code into a dispatcher:
//!
//! ```text
//! local pc = 1
//! while true do
//!   if pc == 1 then ...; pc = 2
//!   elseif pc == 2 then ...; pc = 4
//!   elseif pc == 4 then break end
//! end
//! ```
//!
//! When the dispatcher state is a local integer, or a fresh local table with a
//! literal initial cell read through a per-iteration snapshot, every branch is
//! keyed by a literal and the next state is a literal (or arithmetic on the
//! state). The executed order is then fully determined. This pass traces that
//! order and emits the blocks in sequence, preserving the original statement
//! order.
//!
//! A next state may also come from a call to a closure that performs work and
//! returns a literal per state. The call is kept with the literal state as its
//! argument, so its effects run in the iteration position the original update
//! ran in, while the trace follows the literal the helper returns.
//!
//! A trailing `if` may store the same next state on every path while its
//! branches still do work. The shared store is consumed and the branches stay
//! as one conditional effect, so the trace continues with that state.
//!
//! A trailing `if` whose paths store different next states is followed on
//! both sides until they rejoin or leave the loop, and the branch is emitted
//! once. A path may meet another such fork, which is emitted as a nested
//! branch in the position the outer path reached it.
//!
//! One side of such a trailing `if` may instead return from the enclosing
//! function. The return stays on its side of the branch, after that side's
//! effects, and the trace continues from the state the other side stores.
//! When that storing side runs one or more arms and re-enters the fork, the
//! whole dispatcher is a `while true` whose only exit is that return.
//!
//! A fork whose one side returns to the fork's own state is the dispatcher's
//! cycle: the repeating side becomes a `while` body, the fork condition the
//! loop header, and the leaving side is emitted after the loop. The cycle is
//! not unrolled, so a bound that is only known at run time stays a run-time
//! test, and a counter the body reads keeps its per-lap value. A top-level
//! `local` in the repeated visit is hoisted before the loop and both copies
//! become assignments, so the header and the lap body share the one cell the
//! MIR keeps; a captured local, a `_ENV` binding or a declaration in a nested
//! block keeps the dispatcher.
//!
//! A fork met while following a path may be a cycle too: a side that stores
//! the state the fork was met in re-enters that same arm, so the arm and the
//! test are rebuilt as a loop at the point the path reached it. The arm's
//! statements move into the loop body and run on the first lap exactly once;
//! the other side's effects and target arm continue after the loop. With no
//! effects on either side, the loop is a `repeat ... until`; an effect stays
//! on its own path inside a `while true`. A top-level declaration in the arm is
//! hoisted before the loop and assigned each lap, so a binding the prefix
//! declared stays in scope for a later arm; a captured, nested or `_ENV`
//! declaration keeps the dispatcher. A path that merges into the enclosing
//! trace after the loop keeps it too when a binding was hoisted, because the
//! continuation is emitted outside the branch the binding lives in.
//!
//! A trailing `if` whose paths leave the loop at different states is a split
//! exit: the recovered branch writes each side's own final state when a later
//! read observes it, and writes nothing when nothing reads the state after the
//! loop. A fork met while following a path, or inside a nested state choice,
//! splits the same way.
//!
//! A `while true` body may test its exit before the dispatch (`if pc == 0 then
//! break end` as the first statement). That test runs where a loop header
//! would, so the loop is traced like `while pc ~= 0` and the guard is removed
//! with it.
//!
//! The pass refuses a dispatcher when:
//!   * the state variable or state table is captured by a closure,
//!   * the state is read or written anywhere except the dispatch conditions
//!     and the recognized next-state assignment,
//!   * a branch contains goto, continue, or a break other than the final one,
//!     though a `return` that leaves the same enclosing function is kept,
//!   * the trace would revisit a state, unless a fork's one side is a back
//!     edge to that fork's own state and the other side leaves the loop,
//!     including a fork met while following a path whose side stores the state
//!     the path is already at, or the fork's one side stores a state this
//!     trace already visited and the visits in between form the lap of a
//!     plain loop. A cycle that closes after a branch or another cycle was
//!     emitted, whose stored state the loop already exits at, or whose region
//!     is entered through a state that is tested before the visit keeps the
//!     dispatcher,
//!   * the trace exceeds the recovery budget.

use baka_ir::*;
use baka_parser::{BinOp, Span, UnOp};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct UnflattenStats {
    pub dispatchers: u64,
    pub blocks_recovered: u64,
}

enum Next {
    Jump(State),
    /// The next state comes from an effect helper: the call is kept (it is the
    /// helper's work) but its argument is the literal state, and the trace
    /// continues with the literal the helper returns.
    Effect { call: Expr, next: State },
    Stop,
    Return,
}

/// How a dispatcher's default `else` arm ends.
enum FallbackEnd {
    /// The loop exits when the default executes.
    Stop,
    /// The enclosing function returns when the default executes.
    Return,
    /// The shared update after the `if` computes the next state, so the trace
    /// continues with the default block as one more arm.
    Shared,
    /// The default arm itself stores the next state, so the trace continues
    /// from that value after the arm's effects. The expression is evaluated
    /// against the incoming state, which the trace knows when the arm runs.
    Update(Expr),
}

/// A dispatcher state value. Integer states are the common shape; string and
/// boolean states occur in scripts that obfuscate the state as a name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Nil,
    Int(i64),
    Str(Vec<u8>),
    Bool(bool),
}

impl State {
    fn literal(&self) -> Literal {
        match self {
            State::Nil => Literal::Nil,
            State::Int(n) => Literal::Int(*n),
            State::Str(s) => Literal::Str(s.clone()),
            State::Bool(b) => Literal::Bool(*b),
        }
    }

    fn truthy(&self) -> bool {
        !matches!(self, State::Nil | State::Bool(false))
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            State::Int(n) => Some(*n),
            _ => None,
        }
    }
}

/// The literal value of an expression, folding the unary negation the parser
/// keeps as a node.
///
/// `-1` is a literal state exactly as `1` is. The dispatcher trace must not
/// depend on constant propagation having folded the node first: the isolated
/// pass sees the lowered form, so a negative exit test, a negative initial
/// state or a negative branch key would otherwise refuse the whole dispatcher.
fn literal_value(e: &Expr) -> Option<Literal> {
    match e {
        Expr::Unary {
            op: UnOp::Neg,
            operand,
        } => match literal_value(operand)? {
            Literal::Int(n) => Some(Literal::Int(n.wrapping_neg())),
            Literal::Num(n) => Some(Literal::Num(-n)),
            _ => None,
        },
        other => other.as_literal(),
    }
}

fn state_key(e: &Expr) -> Option<State> {
    match literal_value(e)? {
        Literal::Nil => Some(State::Nil),
        Literal::Int(n) => Some(State::Int(n)),
        Literal::Num(n) => baka_ir::num::float_to_int(n).map(State::Int),
        Literal::Str(s) => Some(State::Str(s)),
        Literal::Bool(b) => Some(State::Bool(b)),
    }
}

/// The dispatcher state that a recovered loop kept its value in.
enum Source {
    Var(VarId),
    Cell(Cell),
}

/// A dispatcher whose handlers live in a fresh literal table of closures:
///
/// ~~~lua
/// local handlers = {
///   [1] = function() acc = acc + 1; state = 2 end,
///   [2] = function() acc = acc * 2; state = 0 end,
/// }
/// while state ~= 0 do handlers[state]() end
/// ~~~
///
/// This is a state machine written as a jump table. The table has to be fresh
/// and single-use, every entry has to be a closure with no parameters, and the
/// closure body has to end in one provable state assignment. The bodies are
/// then inlined in the traced order, which is exactly what the loop did.
struct HandlerTable {
    entries: BTreeMap<State, HandlerBody>,
    /// Every function that implements a handler, so the recovery can prove the
    /// state is captured by nothing else.
    fids: BTreeSet<FuncId>,
}

/// Where a handler table lives: a fresh local constructor, or a literal-key
/// field of a fresh local table produced by `local env = {}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HandlerRef {
    Local(VarId),
    Field(VarId, CellKey),
}

struct HandlerBody {
    /// Statements executed by the handler before its control transfer.
    body: Block,
    /// The handler's single parameter when the call site passes the state.
    param: Option<VarId>,
    /// A trailing `return <expr>` used instead of a state assignment.
    ret: Option<Expr>,
}

fn collect_handler_tables(module: &Module, captured: &BTreeSet<VarId>) -> BTreeMap<HandlerRef, HandlerTable> {
    // Every closure expression may be used exactly once: as a value of the
    // handler table. A second use (aliasing, calling it directly) means the
    // table does not describe every way the body can run.
    let mut closure_uses: BTreeMap<FuncId, u32> = BTreeMap::new();
    for f in &module.functions {
        baka_analysis::walk::each_block_expr(&f.body, &mut |e| {
            if let Expr::Closure(fid) = e {
                *closure_uses.entry(*fid).or_default() += 1;
            }
        });
    }
    let mut table_uses: BTreeMap<VarId, u32> = BTreeMap::new();
    for f in &module.functions {
        let mut local = BTreeMap::new();
        count_reads_block(&f.body, &mut local);
        for (v, n) in local {
            *table_uses.entry(v).or_default() += n;
        }
    }
    let defs = crate::library::collect_definitions(module);
    let mut out = BTreeMap::new();
    for (&var, writes) in &defs {
        if writes.len() != 1 || captured.contains(&var) {
            continue;
        }
        if table_uses.get(&var).copied().unwrap_or(0) != 1 {
            continue;
        }
        let Some(Some(expr)) = writes.first() else {
            continue;
        };
        let Expr::Table(entries) = expr else {
            continue;
        };
        if let Some((table, fids)) = handler_entries(module, entries, &closure_uses, var) {
            out.insert(HandlerRef::Local(var), HandlerTable { entries: table, fids });
        }
    }
    collect_field_handler_tables(module, captured, &defs, &table_uses, &closure_uses, &mut out);
    out
}

/// The closures of one handler table, keyed by the state they handle.
fn handler_entries(
    module: &Module,
    entries: &[TableEntry],
    closure_uses: &BTreeMap<FuncId, u32>,
    root: VarId,
) -> Option<(BTreeMap<State, HandlerBody>, BTreeSet<FuncId>)> {
    let mut table = BTreeMap::new();
    let mut fids = BTreeSet::new();
    let mut index = 0i64;
    let mut ok = true;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Value(v) => {
                index += 1;
                (State::Int(index), v)
            }
            TableEntry::Named { name, value } => (State::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => match state_key(key) {
                Some(k) => (k, value),
                None => {
                    ok = false;
                    break;
                }
            },
        };
        let Expr::Closure(fid) = value else {
            ok = false;
            break;
        };
        if closure_uses.get(fid).copied().unwrap_or(0) != 1 {
            ok = false;
            break;
        }
        let Some(func) = module.functions.get(*fid as usize) else {
            ok = false;
            break;
        };
        let Some(handler) = handler_parts(func, &root) else {
            ok = false;
            break;
        };
        fids.insert(*fid);
        if table.insert(key, handler).is_some() {
            // A duplicate literal key would make the effective handler
            // depend on construction order in a way a trace must not guess.
            ok = false;
            break;
        }
    }
    if ok && !table.is_empty() {
        Some((table, fids))
    } else {
        None
    }
}

/// Handler tables installed into a literal-key field of a fresh local table.
///
/// The install and the dispatch must be the only two mentions of the root,
/// the root must be an empty constructor with a single write, and the install
/// must be a direct statement of the same function body. Those facts make the
/// field private: nothing can alias, observe, mutate or metatable it.
fn collect_field_handler_tables(
    module: &Module,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    table_uses: &BTreeMap<VarId, u32>,
    closure_uses: &BTreeMap<FuncId, u32>,
    out: &mut BTreeMap<HandlerRef, HandlerTable>,
) {
    for f in &module.functions {
        // A jump could skip the install or re-enter the dispatch before it.
        let mut jumps = false;
        baka_analysis::walk::each_block(&f.body, &mut |b| {
            for st in &b.stmts {
                if matches!(&st.kind, StmtKind::Goto(_) | StmtKind::Label(_)) {
                    jumps = true;
                }
            }
        });
        if jumps {
            continue;
        }
        let mut roots: BTreeSet<VarId> = BTreeSet::new();
        for st in &f.body.stmts {
            let StmtKind::Local { vars, values } = &st.kind else {
                continue;
            };
            if vars.len() != 1 {
                continue;
            }
            let [Expr::Table(entries)] = values.as_slice() else {
                continue;
            };
            if entries.is_empty() {
                roots.insert(vars[0]);
            }
        }
        if roots.is_empty() {
            continue;
        }
        for st in &f.body.stmts {
            let StmtKind::Assign { targets, values } = &st.kind else {
                continue;
            };
            if targets.len() != 1 || values.len() != 1 {
                continue;
            }
            let Place::Index { obj, key } = &targets[0] else {
                continue;
            };
            let Expr::Var(root) = obj else {
                continue;
            };
            if !roots.contains(root) || captured.contains(root) {
                continue;
            }
            if table_uses.get(root).copied().unwrap_or(0) != 2 {
                continue;
            }
            match defs.get(root) {
                Some(writes) if writes.len() == 1 => {}
                _ => continue,
            }
            let Some(field) = cell_key(key) else {
                continue;
            };
            let Expr::Table(entries) = &values[0] else {
                continue;
            };
            if let Some((table, fids)) = handler_entries(module, entries, closure_uses, *root) {
                out.insert(HandlerRef::Field(*root, field), HandlerTable { entries: table, fids });
            }
        }
    }
}

/// A pure next-state helper. Two shapes are recognised:
///
/// * a linear literal match, optionally ending in a fallback return;
/// * a dispatcher loop, either a `while true` chain that returns a literal
///   from the matching branch, or a loop that repeatedly writes the parameter
///   until a literal exit test holds and then returns that parameter.
///
/// The helper has no globals, no captures and no other writes, so calling it
/// with a concrete state is a fact rather than a guess. A dispatcher that
/// routes its transition through such a helper traces like one with a literal
/// assignment.
enum TransitionFn {
    /// First matching input wins; `fallback` is returned when no comparison
    /// matches.
    Match {
        rules: Vec<(State, State)>,
        fallback: Option<State>,
    },
    /// A second literal dispatcher: apply `rules` until `exit` holds, then
    /// return the state. A missing rule or a cycle refuses the evaluation.
    Loop {
        exit: ExitWhen,
        rules: Vec<(State, State)>,
        fallback: Option<State>,
    },
    /// A fresh literal table of pure helpers, indexed by the state and
    /// called with it: `local step = { [1] = function(s) return 2 end };
    /// state = step[state](state)`.
    Table {
        entries: BTreeMap<State, TransitionFn>,
    },
}

impl TransitionFn {
    fn apply(&self, state: &State) -> Option<State> {
        match self {
            TransitionFn::Match { rules, fallback } => Self::first(rules, fallback, state),
            TransitionFn::Table { entries } => entries.get(state)?.apply(state),
            TransitionFn::Loop { exit, rules, fallback } => {
                let mut current = state.clone();
                let mut seen = BTreeSet::new();
                for _ in 0..128 {
                    if !exit.supports(&current) {
                        return None;
                    }
                    if exit.exit(&current) {
                        return Some(current);
                    }
                    if !seen.insert(current.clone()) {
                        return None;
                    }
                    current = Self::first(rules, fallback, &current)?;
                }
                None
            }
        }
    }

    fn first(rules: &[(State, State)], fallback: &Option<State>, state: &State) -> Option<State> {
        rules
            .iter()
            .find(|(input, _)| input == state)
            .map(|(_, output)| output.clone())
            .or_else(|| fallback.clone())
    }
}

type TransitionFns = BTreeMap<VarId, TransitionFn>;

/// Collect every single-definition local that holds a pure transition helper.
///
/// The helper may be called anywhere; what matters is that its body is a
/// literal match, so the trace can evaluate it for one state at a time.
fn collect_transition_fns(module: &Module, captured: &BTreeSet<VarId>) -> TransitionFns {
    let defs = crate::library::collect_definitions(module);
    let mut out = BTreeMap::new();
    for (var, writes) in &defs {
        if writes.len() != 1 || captured.contains(var) {
            continue;
        }
        let Some(Some(Expr::Closure(fid))) = writes.first() else {
            continue;
        };
        let Some(function) = module.functions.get(*fid as usize) else {
            continue;
        };
        if !function.upvalues.is_empty() || function.params.len() != 1 || function.vararg {
            continue;
        }
        let param = function.params[0];
        let Some(helper) = transition_body(&function.body, param) else {
            continue;
        };
        out.insert(*var, helper);
    }
    collect_table_transitions(module, &defs, captured, &mut out);
    out
}

/// Collect a fresh literal table of pure single-return helpers used as a
/// transition map:
///
/// ~~~lua
/// local step = { [1] = function(s) return 2 end, [2] = function(s) return 3 end }
/// state = step[state](state)
/// ~~~
///
/// The table must have one construction, one read in the whole module and no
/// index write, so no entry can be replaced after the constructor ran. Every
/// value has to be a closure that reads nothing but its single parameter and
/// returns a literal (a handler that ignores its parameter is a constant), so
/// calling one entry for a known state is a fact. A missing entry leaves the
/// transition unresolved and the trace refuses, exactly as it does for a
/// missing rule in a helper.
fn collect_table_transitions(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    captured: &BTreeSet<VarId>,
    out: &mut TransitionFns,
) {
    let mut uses: BTreeMap<VarId, u32> = BTreeMap::new();
    let mut written: BTreeSet<VarId> = BTreeSet::new();
    for function in &module.functions {
        count_reads_block(&function.body, &mut uses);
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for st in &block.stmts {
                let StmtKind::Assign { targets, .. } = &st.kind else {
                    continue;
                };
                for target in targets {
                    if let Place::Index { obj, .. } = target {
                        if let Expr::Var(v) = obj {
                            written.insert(*v);
                        }
                    }
                }
            }
        });
    }
    for (&var, writes) in defs {
        if writes.len() != 1 || captured.contains(&var) || written.contains(&var) {
            continue;
        }
        if uses.get(&var).copied().unwrap_or(0) != 1 {
            continue;
        }
        let Some(Some(Expr::Table(entries))) = writes.first() else {
            continue;
        };
        let Some(entries) = table_transition_entries(module, entries) else {
            continue;
        };
        out.insert(var, TransitionFn::Table { entries });
    }
}

/// The handler of one table entry, as a pure transition of its parameter.
fn table_handler_transition(function: &Function) -> Option<TransitionFn> {
    if function.vararg || !function.upvalues.is_empty() {
        return None;
    }
    // A handler that ignores its parameter is a constant transition. The
    // chain parser only accepts a non-empty rule set, so it is built here.
    if let [Statement {
        kind: StmtKind::Return { values },
        ..
    }] = function.body.stmts.as_slice()
    {
        return Some(TransitionFn::Match {
            rules: Vec::new(),
            fallback: Some(literal_return_values(values)?),
        });
    }
    if function.params.len() != 1 {
        return None;
    }
    transition_body(&function.body, function.params[0])
}

/// The entries of a literal transition table, keyed by the state each one
/// handles.
fn table_transition_entries(
    module: &Module,
    entries: &[TableEntry],
) -> Option<BTreeMap<State, TransitionFn>> {
    let mut table = BTreeMap::new();
    let mut index = 0i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Value(value) => {
                index += 1;
                (State::Int(index), value)
            }
            TableEntry::Named { name, value } => (State::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => (state_key(key)?, value),
        };
        let Expr::Closure(fid) = value else {
            return None;
        };
        let function = module.functions.get(*fid as usize)?;
        if table
            .insert(key, table_handler_transition(function)?)
            .is_some()
        {
            return None;
        }
    }
    if table.is_empty() {
        return None;
    }
    Some(table)
}

/// A state-updating helper whose body performs work before returning a literal
/// next state. Unlike a [`TransitionFn`], the body may have arbitrary effects
/// (captured writes, calls, nested control flow that does not return), so it is
/// not evaluated statically. The recovered code keeps the call and relies only
/// on the literal mapping for the trace: the call site receives the same state
/// as a literal and every effect still runs in the position the original loop
/// ran it in.
///
struct EffectFn {
    rules: BTreeMap<State, State>,
    fallback: Option<State>,
}

impl EffectFn {
    fn apply(&self, state: &State) -> State {
        self.rules
            .get(state)
            .cloned()
            .or_else(|| self.fallback.clone())
            .unwrap_or(State::Nil)
    }
}

type EffectFns = BTreeMap<VarId, EffectFn>;

/// Collect single-definition local closures that map their first parameter to
/// a literal return while running arbitrary work on the way. Any further
/// parameters are bound exactly as before because the call is kept.
fn collect_effect_fns(module: &Module, captured: &BTreeSet<VarId>) -> EffectFns {
    let defs = crate::library::collect_definitions(module);
    let mut out = BTreeMap::new();
    for (var, writes) in defs {
        if writes.len() != 1 || captured.contains(&var) {
            continue;
        }
        let Some(Some(Expr::Closure(fid))) = writes.first() else {
            continue;
        };
        let Some(function) = module.functions.get(*fid as usize) else {
            continue;
        };
        if function.params.is_empty() || function.vararg {
            continue;
        }
        let param = function.params[0];
        let Some(helper) = effect_body(&function.body, param) else {
            continue;
        };
        out.insert(var, helper);
    }
    out
}

/// Read an effect helper body. The returned state must come from literal
/// comparisons of the first parameter, written either as one if/elseif chain
/// or as consecutive if statements; everything else is an effect that the
/// copied call keeps. A later if is only reached when every earlier one falls
/// through, so a chain written without `elseif` maps identically.
fn effect_body(body: &Block, param: VarId) -> Option<EffectFn> {
    let mut rules = BTreeMap::new();
    let mut fallback = None;
    let mut index = 0;
    while let Some(StmtKind::If { branches, else_block }) =
        body.stmts.get(index).map(|s| &s.kind)
    {
        if branches.is_empty() {
            break;
        }
        let keys: Vec<Option<State>> = branches
            .iter()
            .map(|(cond, _)| state_comparison(cond, param))
            .collect();
        if keys.iter().all(Option::is_none) {
            // No branch tests the state, so this if belongs to the fallback
            // path; the tail check below decides whether it is usable.
            break;
        }
        // A mixed if is refused: a non-state condition could shadow a state
        // arm depending on a value the trace cannot see.
        let mut parsed = Vec::with_capacity(branches.len());
        for ((_, arm), key) in branches.iter().zip(&keys) {
            let key = key.clone()?;
            let next = effect_arm(arm, param)?;
            parsed.push((key, next));
        }
        for (key, next) in parsed {
            if rules.insert(key, next).is_some() {
                // Two arms would make the effective return depend on the
                // order the source happened to use.
                return None;
            }
        }
        index += 1;
        let Some(arm) = else_block.as_ref() else {
            continue;
        };
        let Some(last) = arm.stmts.last() else {
            // An empty else falls through to the following statements.
            continue;
        };
        if let StmtKind::Return { values } = &last.kind {
            let value = effect_return_state(values)?;
            for effect in &arm.stmts[..arm.stmts.len() - 1] {
                if stmt_unsafe_in_effect_helper(effect, param) {
                    return None;
                }
            }
            // Every path returns, so the rest of the body is unreachable and
            // cannot change the mapping.
            fallback = Some(value);
            return if rules.is_empty() {
                None
            } else {
                Some(EffectFn { rules, fallback })
            };
        }
        // A non-returning else falls through to the following statements; its
        // effects are kept and a later arm or the tail decides the fallback.
        for effect in &arm.stmts {
            if stmt_unsafe_in_effect_helper(effect, param) {
                return None;
            }
        }
    }
    // Everything after the dispatch chain can only run when no branch matched.
    // A tail that falls off the end returns nil, which is the `None`
    // fallback. A tail return of anything but a literal would make the mapping
    // depend on a value the trace cannot see, so the helper is refused.
    let tail = &body.stmts[index..];
    for (position, effect) in tail.iter().enumerate() {
        if position + 1 == tail.len() {
            break;
        }
        if stmt_unsafe_in_effect_helper(effect, param) {
            return None;
        }
    }
    match tail.last().map(|last| &last.kind) {
        None => {}
        Some(StmtKind::Return { values }) => {
            fallback = Some(effect_return_state(values)?);
        }
        Some(_) => {
            if stmt_unsafe_in_effect_helper(tail.last()?, param) {
                return None;
            }
        }
    }
    if rules.is_empty() {
        return None;
    }
    Some(EffectFn { rules, fallback })
}

/// The state an effect helper returns. The call is always kept, so only the
/// first return expression has to be a literal: the remaining expressions still
/// run inside the preserved call, and the single assignment target at the call
/// site truncates them exactly as before.
fn effect_return_state(values: &[Expr]) -> Option<State> {
    match values.first() {
        None => Some(State::Nil),
        Some(Expr::Const(lit)) => state_of_literal(lit.clone()),
        Some(_) => None,
    }
}

/// The literal a branch of an effect helper returns. Every nested return is
/// refused, because a conditional return would make the mapping depend on
/// mutable state the trace cannot see.
fn effect_arm(arm: &Block, param: VarId) -> Option<State> {
    let last = arm.stmts.last()?;
    let StmtKind::Return { values } = &last.kind else {
        return None;
    };
    let next = effect_return_state(values)?;
    for effect in &arm.stmts[..arm.stmts.len() - 1] {
        if stmt_unsafe_in_effect_helper(effect, param) {
            return None;
        }
    }
    Some(next)
}

/// Recognise `pc = helper(pc)` for a collected effect helper and return the
/// call rewritten with the literal state plus the literal state it returns.
fn effect_update(
    expr: &Expr,
    pc: VarId,
    state: &State,
    effect_fns: &EffectFns,
) -> Option<(Expr, State)> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    let Expr::Var(helper) = func.as_ref() else {
        return None;
    };
    let info = effect_fns.get(helper)?;
    if args.is_empty() || !matches!(&args[0], Expr::Var(v) if *v == pc) {
        return None;
    }
    // Only the state argument becomes a literal. Every other argument is kept
    // verbatim, so its evaluation order and side effects stay exactly as they
    // were; the helper's literal mapping cannot depend on them because the
    // dispatch chain compares the state parameter alone. An argument that reads
    // the state would observe the value this visit carries, which the recovered
    // code does not necessarily hold at that point, so the call is refused
    // unless it is the state parameter itself. The cell path applies the same
    // rule.
    for arg in &args[1..] {
        let probe = Statement::new(StmtKind::Expr(arg.clone()), Span::default());
        let mut reads = BTreeMap::new();
        count_reads_block(&Block::new(vec![probe]), &mut reads);
        if reads.get(&pc).copied().unwrap_or(0) != 0 {
            return None;
        }
    }
    let next = info.apply(state);
    let mut args = args.clone();
    args[0] = Expr::Const(state.literal());
    Some((Expr::Call { func: func.clone(), args }, next))
}

/// Recognise `cell = helper(cell)` for a collected effect helper and return
/// the call rewritten with the literal state plus the literal state it returns.
/// The helper's first parameter is the one matched against states; every other
/// argument is kept verbatim, so its evaluation order and effects stay exactly
/// as they were. An argument that still reads the state cell or its snapshot is
/// refused, because the preserved call now runs outside the loop.
fn cell_effect_update(
    expr: &Expr,
    cell: &Cell,
    snapshot: Option<VarId>,
    state: &State,
    effect_fns: &EffectFns,
) -> Option<(Expr, State)> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    let Expr::Var(helper) = func.as_ref() else {
        return None;
    };
    let info = effect_fns.get(helper)?;
    let first = args.first()?;
    let reads_state = cell_expr(first) == Some((cell.table, cell.key.clone()))
        || matches!(first, Expr::Var(v) if Some(*v) == snapshot);
    if !reads_state {
        return None;
    }
    for arg in &args[1..] {
        let probe = Statement::new(StmtKind::Expr(arg.clone()), Span::default());
        if stmt_reads_cell(&probe, cell, snapshot) {
            return None;
        }
    }
    let next = info.apply(state);
    let mut args = args.clone();
    args[0] = Expr::Const(state.literal());
    Some((Expr::Call { func: func.clone(), args }, next))
}

/// Resolve one fork target at the state the visit carries. A pure target folds
/// statically; an effect helper is emitted as the store that branch performs,
/// after its effects and before the target arm's statements, exactly where the
/// original evaluated it. The statement is `None` for a pure target.
fn resolve_fork_store(
    expr: &Expr,
    pc: VarId,
    state: &State,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
) -> Option<(State, Option<Statement>)> {
    if let Some(next) = next_state(expr, pc, state, None, transition_fns) {
        return Some((next, None));
    }
    let (call, next) = effect_update(expr, pc, state, effect_fns)?;
    Some((
        next,
        Some(Statement::new(
            StmtKind::Assign {
                targets: vec![Place::Var(pc)],
                values: vec![call],
            },
            Span::default(),
        )),
    ))
}

/// The cell counterpart of [`resolve_fork_store`]: the helper call is emitted
/// as a store into the same state cell, so a cell dispatcher records the value
/// where the original did.
fn resolve_fork_cell_store(
    expr: &Expr,
    cell: &Cell,
    snapshot: Option<VarId>,
    state: &State,
    effect_fns: &EffectFns,
) -> Option<(State, Option<Statement>)> {
    if let Some(next) = next_cell_state(expr, cell, snapshot, state) {
        return Some((next, None));
    }
    let (call, next) = cell_effect_update(expr, cell, snapshot, state, effect_fns)?;
    Some((next, Some(effect_cell_store(cell, call))))
}

/// Append a fork branch's own update after its effects. The helper call then
/// runs at the point the original store ran, before the target arm executes.
fn append_fork_store(effects: Option<Block>, store: Option<Statement>) -> Option<Block> {
    let Some(store) = store else {
        return effects;
    };
    let mut block = effects.unwrap_or_default();
    block.stmts.push(store);
    Some(block)
}
/// Evaluate a next-state expression at trace time. A pure expression is
/// evaluated statically; an effect-helper call is emitted as the original
/// assignment (with a literal argument) so its work still runs, and the trace
/// continues from the literal it returns.
fn resolve_next(
    expr: &Expr,
    pc: VarId,
    state: &State,
    trans: Option<(VarId, &BTreeMap<State, State>)>,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    out: &mut Vec<Statement>,
) -> Option<State> {
    if let Some(next) = next_state(expr, pc, state, trans, transition_fns) {
        return Some(next);
    }
    let (call, next) = effect_update(expr, pc, state, effect_fns)?;
    out.push(Statement::new(
        StmtKind::Assign {
            targets: vec![Place::Var(pc)],
            values: vec![call],
        },
        Span::default(),
    ));
    Some(next)
}

/// Read a transition helper body. A flat chain is tried first; the dispatcher
/// shapes are tried when the body is a loop, so a helper that is itself a
/// second state machine is evaluated one concrete state at a time.
fn transition_body(body: &Block, param: VarId) -> Option<TransitionFn> {
    let mut rules = Vec::new();
    if let Some(fallback) = transition_chain(body, param, &mut rules) {
        if !rules.is_empty() {
            return Some(TransitionFn::Match { rules, fallback });
        }
    }
    if let Some(helper) = transition_returning_loop(body, param) {
        return Some(helper);
    }
    transition_loop(body, param)
}

/// A `while true` helper that returns a literal from the matching branch.
/// With no match it loops forever, so no fallback is assumed unless an explicit
/// returning tail exists.
fn transition_returning_loop(body: &Block, param: VarId) -> Option<TransitionFn> {
    if body.stmts.len() != 1 {
        return None;
    }
    let StmtKind::While { cond, body: inner } = &body.stmts[0].kind else {
        return None;
    };
    if !matches!(cond, Expr::Const(Literal::Bool(true))) {
        return None;
    }
    let mut rules = Vec::new();
    let fallback = transition_chain(inner, param, &mut rules)?;
    if rules.is_empty() {
        return None;
    }
    Some(TransitionFn::Match { rules, fallback })
}

/// A helper whose body is a second literal dispatcher over its parameter:
///
/// ~~~lua
/// local function advance(s)
///   while s ~= 0 do
///     if s == 1 then s = 2
///     elseif s == 2 then s = 3
///     elseif s == 3 then s = 0 end
///   end
///   return s
/// end
/// ~~~
///
/// Applying the helper to a known state simulates its loop to the exit state.
/// A missing branch, a cycle, a non-literal update or a non-literal return
/// refuses the helper, so the outer dispatcher is preserved.
fn transition_loop(body: &Block, param: VarId) -> Option<TransitionFn> {
    // A table-driven helper keeps its literal transition map in a fresh local:
    // `local next_state = { ... }` before the loop.
    let (skip, map) = match body.stmts.first() {
        Some(statement) => match init_cells(statement) {
            Some((table, cells)) => (1, Some((table, cells))),
            None => (0, None),
        },
        None => (0, None),
    };
    if body.stmts.len() != skip + 2 {
        return None;
    }
    let StmtKind::While { cond, body: inner } = &body.stmts[skip].kind else {
        return None;
    };
    let StmtKind::Return { values } = &body.stmts[skip + 1].kind else {
        return None;
    };
    if values.len() != 1 || !matches!(&values[0], Expr::Var(v) if *v == param) {
        return None;
    }
    let (tested, exit) = parse_exit(cond, true)?;
    if tested != param {
        return None;
    }
    if inner.stmts.len() != 1 {
        return None;
    }
    // `while s ~= 0 do s = next_state[s] end` with a literal map.
    if let Some((table, cells)) = map {
        if let StmtKind::Assign { targets, values } = &inner.stmts[0].kind {
            let table_read = targets.len() == 1
                && matches!(&targets[0], Place::Var(v) if *v == param)
                && values.len() == 1
                && matches!(
                    &values[0],
                    Expr::Index(obj, key)
                        if matches!(obj.as_ref(), Expr::Var(t) if *t == table)
                            && matches!(key.as_ref(), Expr::Var(v) if *v == param)
                );
            if table_read {
                let mut rules: BTreeMap<State, State> = BTreeMap::new();
                for (key, value) in cells {
                    let key = match key {
                        CellKey::Int(n) => State::Int(n),
                        CellKey::Str(s) => State::Str(s),
                    };
                    // Repeated constructor keys keep the last value, as Lua does.
                    rules.insert(key, value);
                }
                return Some(TransitionFn::Loop {
                    exit,
                    rules: rules.into_iter().collect(),
                    // A missing table key reads as nil.
                    fallback: Some(State::Nil),
                });
            }
        }
    }
    let StmtKind::If { branches, else_block } = &inner.stmts[0].kind else {
        return None;
    };
    let mut rules = Vec::new();
    let mut seen = BTreeSet::new();
    for (cond, then_block) in branches {
        let input = state_comparison(cond, param)?;
        if !seen.insert(input.clone()) {
            return None;
        }
        rules.push((input, state_assignment(then_block, param)?));
    }
    let fallback = match else_block {
        None => None,
        Some(block) if block.stmts.is_empty() => None,
        Some(block) => Some(state_assignment(block, param)?),
    };
    if rules.is_empty() {
        return None;
    }
    Some(TransitionFn::Loop {
        exit,
        rules,
        fallback,
    })
}

/// The single literal assignment to the helper parameter in a branch body.
fn state_assignment(block: &Block, param: VarId) -> Option<State> {
    if block.stmts.len() != 1 {
        return None;
    }
    let StmtKind::Assign { targets, values } = &block.stmts[0].kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    if !matches!(&targets[0], Place::Var(v) if *v == param) {
        return None;
    }
    state_key(&values[0])
}

fn transition_chain(
    block: &Block,
    param: VarId,
    rules: &mut Vec<(State, State)>,
) -> Option<Option<State>> {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::If { branches, else_block } => {
                for (cond, then_block) in branches {
                    let input = state_comparison(cond, param)?;
                    let output = literal_return(then_block)?;
                    rules.push((input, output));
                }
                if let Some(else_block) = else_block {
                    if let Some(value) = transition_chain(else_block, param, rules)? {
                        return Some(Some(value));
                    }
                }
            }
            StmtKind::Return { values } => return Some(Some(literal_return_values(values)?)),
            _ => return None,
        }
    }
    Some(None)
}

fn literal_return(block: &Block) -> Option<State> {
    if block.stmts.len() != 1 {
        return None;
    }
    let StmtKind::Return { values } = &block.stmts[0].kind else {
        return None;
    };
    literal_return_values(values)
}

fn literal_return_values(values: &[Expr]) -> Option<State> {
    if values.len() != 1 {
        return None;
    }
    let Expr::Const(lit) = &values[0] else {
        return None;
    };
    state_of_literal(lit.clone())
}

fn state_comparison(cond: &Expr, param: VarId) -> Option<State> {
    let Expr::Binary { op: BinOp::Eq, lhs, rhs } = cond else {
        return None;
    };
    match (lhs.as_ref(), rhs.as_ref()) {
        (Expr::Var(v), other) if *v == param => state_key(other),
        (other, Expr::Var(v)) if *v == param => state_key(other),
        _ => None,
    }
}

/// A handler body may be inlined only when it has no local control transfer
/// and no nested closure: either would make the copied statements mean
/// something different at the call site.
/// Split a handler closure into its work statements and its control transfer.
///
/// A handler either assigns the dispatcher state (`state = 2`) or returns the
/// next state (`return 2`, optionally reading its parameter). The trailing
/// return is removed from the work block so the linearised body can be emitted
/// as plain statements. Early returns, jumps and nested closures are refused by
/// `handler_body_usable`; a parameter may only be read by the returned
/// expression.
fn handler_parts(func: &Function, table: &VarId) -> Option<HandlerBody> {
    if func.params.len() > 1 || func.vararg {
        return None;
    }
    let param = func.params.first().copied();
    let mut body = func.body.clone();
    let ret = match body.stmts.last().map(|s| &s.kind) {
        Some(StmtKind::Return { values }) => {
            if values.len() != 1 {
                return None;
            }
            let expr = values[0].clone();
            body.stmts.pop();
            Some(expr)
        }
        _ => None,
    };
    if !handler_body_usable(&body, table) {
        return None;
    }
    if let Some(param) = param {
        let mut reads = BTreeMap::new();
        count_reads_block(&body, &mut reads);
        if reads.get(&param).copied().unwrap_or(0) != 0 {
            return None;
        }
    }
    Some(HandlerBody { body, param, ret })
}

fn handler_body_usable(body: &Block, table: &VarId) -> bool {
    let mut usable = true;
    baka_analysis::walk::each_block(body, &mut |b| {
        for st in &b.stmts {
            match &st.kind {
                StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Goto(_)
                | StmtKind::Label(_)
                | StmtKind::Return { .. } => usable = false,
                _ => {}
            }
        }
    });
    baka_analysis::walk::each_block_expr(body, &mut |e| {
        if let Expr::Closure(_) = e {
            usable = false;
        }
        if matches!(e, Expr::Var(v) if v == table) {
            // The handler could re-enter the dispatch table.
            usable = false;
        }
    });
    usable
}

fn count_var_writes(body: &Block, var: VarId) -> u32 {
    let mut n = 0u32;
    baka_analysis::walk::each_block(body, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Assign { targets, .. } = &st.kind {
                for target in targets {
                    if matches!(target, Place::Var(v) if *v == var) {
                        n += 1;
                    }
                }
            }
        }
    });
    n
}

/// The handler table a dispatch loop calls, if its body is exactly
/// `handlers[state]()`, `handlers[state](state)`, or
/// `state = handlers[state](state)`.
///
/// Returns the handler reference, whether the state is passed as an argument,
/// and whether the call result is stored back into the state.
fn dispatch_call(body: &Block, pc: VarId) -> Option<(HandlerRef, bool, bool)> {
    if body.stmts.len() != 1 {
        return None;
    }
    let (call, assigns_state) = match &body.stmts[0].kind {
        StmtKind::Expr(expr) => (expr, false),
        StmtKind::Assign { targets, values }
            if targets.len() == 1
                && values.len() == 1
                && matches!(&targets[0], Place::Var(v) if *v == pc) =>
        {
            (&values[0], true)
        }
        _ => return None,
    };
    let Expr::Call { func, args } = call else {
        return None;
    };
    let passes_state = match args.as_slice() {
        [] => false,
        [arg] if matches!(arg, Expr::Var(v) if *v == pc) => true,
        _ => return None,
    };
    let Expr::Index(obj, key) = func.as_ref() else {
        return None;
    };
    if !matches!(key.as_ref(), Expr::Var(v) if *v == pc) {
        return None;
    }
    let table = match obj.as_ref() {
        Expr::Var(v) => HandlerRef::Local(*v),
        Expr::Index(root, field) => {
            let Expr::Var(root) = root.as_ref() else {
                return None;
            };
            HandlerRef::Field(*root, cell_key(field)?)
        }
        _ => return None,
    };
    Some((table, passes_state, assigns_state))
}

/// Trace a jump-table dispatcher. Every visited handler must end in one
/// provable state transfer: a single assignment to the state, or a trailing
/// `return <next state>`. The trace refuses a cycle, a missing handler, or any
/// other write to the state.
fn trace_handlers(
    table: &HandlerTable,
    pc: VarId,
    receives_state: bool,
    assigns_state: bool,
    initial: &State,
    shape: &Shape,
    transition_fns: &TransitionFns,
) -> Option<(Vec<Statement>, State)> {
    const MAX_STATES: usize = 512;
    if table
        .entries
        .values()
        .any(|handler| handler.ret.is_some() != assigns_state)
    {
        // A returning handler only makes sense when the call result becomes
        // the next state, and an assigning handler when it does not.
        return None;
    }
    let mut current = initial.clone();
    let mut seen: BTreeSet<State> = BTreeSet::new();
    let mut out: Vec<Statement> = Vec::new();
    loop {
        if shape.exited(&current) {
            return Some((out, current));
        }
        if out.len() > MAX_STATES || !seen.insert(current.clone()) {
            return None;
        }
        let handler = table.entries.get(&current)?;
        if handler.param.is_some() && !receives_state {
            return None;
        }
        let next = if let Some(ret) = &handler.ret {
            // `return <expr>` replaces the state assignment. The work body
            // must not observe the state, because the emitted sequence drops
            // the dispatcher variable's evolution.
            if count_var_writes(&handler.body, pc) != 0 {
                return None;
            }
            let mut reads = BTreeMap::new();
            count_reads_block(&handler.body, &mut reads);
            if reads.get(&pc).copied().unwrap_or(0) != 0 {
                return None;
            }
            let subst = handler.param.unwrap_or(pc);
            next_state(ret, subst, &current, None, transition_fns)?
        } else {
            if count_var_writes(&handler.body, pc) != 1 {
                return None;
            }
            let (_residual, targets, values) = split_state_update(handler.body.stmts.last()?)?;
            if targets.len() != 1 || values.len() != 1 {
                return None;
            }
            if !matches!(&targets[0], Place::Var(v) if *v == pc) {
                return None;
            }
            next_state(&values[0], pc, &current, None, transition_fns)?
        };
        // The state assignment stays in the emitted body; the final value is
        // therefore correct when the variable is observed after the loop.
        let body = handler.body.clone();
        let declares_local = body
            .stmts
            .iter()
            .any(|st| matches!(st.kind, StmtKind::Local { .. }));
        if declares_local {
            let span = body.stmts.last().map(|s| s.span).unwrap_or_default();
            out.push(Statement::new(StmtKind::Do(body), span));
        } else {
            out.extend(body.stmts);
        }
        current = next;
    }
}

pub fn run(module: &mut Module) -> UnflattenStats {
    let mut stats = UnflattenStats::default();
    let mut captured: BTreeSet<VarId> = BTreeSet::new();
    for f in &module.functions {
        captured.extend(f.upvalues.iter().copied());
    }
    let handler_tables = collect_handler_tables(module, &captured);
    let transition_fns = collect_transition_fns(module, &captured);
    let effect_fns = collect_effect_fns(module, &captured);
    let mut captured_by: BTreeMap<VarId, BTreeSet<FuncId>> = BTreeMap::new();
    for f in &module.functions {
        for v in &f.upvalues {
            captured_by.entry(*v).or_default().insert(f.id);
        }
    }
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        // A dispatcher may hide its state behind an invariant base local
        // (`state = 24 + base`). Rebasing it to absolute values turns it into
        // the ordinary literal shape the rest of this pass understands.
        rebase_affine_dispatchers(&mut body, &captured);
        // Reads are counted once per function. Each dispatcher compares the
        // function-wide count with its own body to decide whether the state is
        // observed outside the loop; such a dispatcher keeps its final state
        // observable by writing it after the recovered block.
        let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
        count_reads_block(&body, &mut reads);
        let none: BTreeMap<VarId, State> = BTreeMap::new();
        let no_fresh: BTreeSet<VarId> = BTreeSet::new();
        let no_installs: BTreeSet<HandlerRef> = BTreeSet::new();
        unflatten_block(
            module,
            &mut body,
            &reads,
            &captured,
            &captured_by,
            &none,
            &BTreeMap::new(),
            &no_fresh,
            &handler_tables,
            &no_installs,
            &transition_fns,
            &effect_fns,
            &mut stats,
        );
        module.functions[f].body = body;
    }
    stats
}

/// Rewrite a dispatcher whose state local is stored and tested as an offset
/// from an invariant base local into an absolute state.
///
/// Obfuscators sometimes hide the state behind a value that is computed at run
/// time, so no pass can see the branch keys without doing the arithmetic:
///
/// ~~~lua
/// local base = c[22] - 65371
/// local state = 24 + base
/// while state ~= 26 + base do
///   if state <= 7 + base then ...; state = 20 + base
///   else state = base - 5 end
/// end
/// ~~~
///
/// Every comparison subtracts the same base, so the loop is an ordinary
/// integer dispatcher that has been shifted. The proof requires the state to be
/// declared in the same block before the loop and initialised immediately before
/// it (so no read outside that scope can observe the changed value), the base to
/// be a single local that is not written inside the loop and not captured by any
/// closure, and every use of
/// the state to be either a comparison with base + k (or k + base, or base - k)
/// or a whole-variable store of such an expression. The state must also not be
/// captured and not be read after the loop. The initialisation may be one slot
/// of a declaration or assignment that binds several variables, because a
/// flattened loop usually keeps its counters and temporaries beside the state;
/// only the slot the condition tests is rebased. Anything else keeps the loop
/// exactly as written.
fn rebase_affine_dispatchers(block: &mut Block, captured: &BTreeSet<VarId>) {
    let mut i = 1;
    while i < block.stmts.len() {
        if let Some((pc, base, init, slot)) =
            affine_candidate(&block.stmts[i - 1], &block.stmts[i])
        {
            if !captured.contains(&pc)
                && !captured.contains(&base)
                && block_declares_var(block, i, pc)
                && !block_reads_var_from(block, i + 1, pc)
            {
                let mut rewritten = block.stmts[i].clone();
                if rebase_affine_loop(&mut rewritten, pc, base) {
                    set_value_at(&mut block.stmts[i - 1], slot, Expr::int(init));
                    block.stmts[i] = rewritten;
                }
            }
        }
        i += 1;
    }
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Do(inner) => rebase_affine_dispatchers(inner, captured),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, inner) in branches.iter_mut() {
                    rebase_affine_dispatchers(inner, captured);
                }
                if let Some(inner) = else_block {
                    rebase_affine_dispatchers(inner, captured);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                rebase_affine_dispatchers(body, captured)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                rebase_affine_dispatchers(body, captured)
            }
            _ => {}
        }
    }
}

/// The literal initialisation before a loop and the loop itself, when the loop
/// tests the state against an affine expression over one base local.
///
/// The initialisation may bind several variables in one declaration or
/// assignment, which is how a flattened loop keeps its counters and temporaries.
/// The slot that initialises the tested state is returned with the state, the
/// base and the offset, so only that slot is rebased and every sibling keeps
/// its value.
fn affine_candidate(
    prev: &Statement,
    loop_stmt: &Statement,
) -> Option<(VarId, VarId, i64, usize)> {
    let cond = match &loop_stmt.kind {
        StmtKind::While { cond, .. } | StmtKind::Repeat { cond, .. } => cond,
        _ => return None,
    };
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    if !is_comparison(*op) {
        return None;
    }
    let (pc, other) = match (lhs.as_ref(), rhs.as_ref()) {
        (Expr::Var(v), other) => (*v, other),
        (other, Expr::Var(v)) => (*v, other),
        _ => return None,
    };
    let (cond_base, _) = affine_base(other)?;
    let (slot, value) = match &prev.kind {
        StmtKind::Local { vars, values } => {
            let slot = vars.iter().position(|v| *v == pc)?;
            (slot, values.get(slot)?)
        }
        StmtKind::Assign { targets, values } => {
            let slot = targets
                .iter()
                .position(|t| matches!(t, Place::Var(v) if *v == pc))?;
            (slot, values.get(slot)?)
        }
        _ => return None,
    };
    let (base, init) = affine_base(value)?;
    if base == pc || cond_base != base {
        return None;
    }
    // An assignment can store to the base in the same statement that reads it
    // for the offset. The store happens after the read, so the loop would test
    // a different base value and the rebased offset would be wrong.
    if let StmtKind::Assign { targets, .. } = &prev.kind {
        if targets
            .iter()
            .any(|t| matches!(t, Place::Var(v) if *v == base))
        {
            return None;
        }
    }
    Some((pc, base, init, slot))
}

/// base, base + k, k + base or base - k, as the base local and the integer
/// offset from it.
fn affine_base(e: &Expr) -> Option<(VarId, i64)> {
    if let Expr::Var(v) = e {
        return Some((*v, 0));
    }
    let Expr::Binary { op, lhs, rhs } = e else {
        return None;
    };
    match op {
        BinOp::Add => {
            if let Expr::Var(v) = lhs.as_ref() {
                return Some((*v, affine_constant(rhs)?));
            }
            if let Expr::Var(v) = rhs.as_ref() {
                return Some((*v, affine_constant(lhs)?));
            }
            None
        }
        BinOp::Sub => {
            if let Expr::Var(v) = lhs.as_ref() {
                return Some((*v, affine_constant(rhs)?.checked_neg()?));
            }
            None
        }
        _ => None,
    }
}

/// The offset when e is an affine expression over exactly base.
fn affine_of(e: &Expr, base: VarId) -> Option<i64> {
    let (v, k) = affine_base(e)?;
    (v == base).then_some(k)
}

fn affine_constant(e: &Expr) -> Option<i64> {
    match literal_value(e)? {
        Literal::Int(n) => Some(n),
        Literal::Num(n) => baka_ir::num::float_to_int(n),
        _ => None,
    }
}

fn is_comparison(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}

/// Rewrite one loop into absolute state values. The caller gives a clone, so a
/// refusal anywhere discards the partial rewrite.
fn rebase_affine_loop(st: &mut Statement, pc: VarId, base: VarId) -> bool {
    let (cond, body) = match &mut st.kind {
        StmtKind::While { cond, body } => (cond, body),
        StmtKind::Repeat { body, cond } => (cond, body),
        _ => return false,
    };
    if !rebase_affine_expr(cond, pc, base) || !rebase_affine_block(body, pc, base) {
        return false;
    }
    // A jump can re-enter the loop without running the initialisation again.
    // The state keeps its old value while the base may have changed, so the
    // offset is no longer uniform and the rebase would change the comparison
    // results. The ordinary recovery refuses jumps too; refuse here before any
    // rewrite is kept.
    if contains_label_or_goto(body) {
        return false;
    }
    // Every use of the state was rewritten above. The base itself is read by
    // the rewritten expressions only through its value at entry, so it must
    // keep that value for the rest of the loop. Its own reads inside the loop
    // stay as they were and remain correct.
    !block_writes_var(body, base)
}

fn rebase_affine_block(block: &mut Block, pc: VarId, base: VarId) -> bool {
    block
        .stmts
        .iter_mut()
        .all(|st| rebase_affine_stmt(st, pc, base))
}

fn rebase_affine_stmt(st: &mut Statement, pc: VarId, base: VarId) -> bool {
    match &mut st.kind {
        StmtKind::Local { vars, values } => {
            if vars.contains(&pc) {
                return false;
            }
            values.iter_mut().all(|v| rebase_affine_expr(v, pc, base))
        }
        StmtKind::Assign { targets, values } => {
            if targets.len() == 1 {
                if let Place::Var(v) = &targets[0] {
                    if *v == pc {
                        if values.len() != 1 {
                            return false;
                        }
                        let Some(k) = affine_of(&values[0], base) else {
                            return false;
                        };
                        values[0] = Expr::int(k);
                        return true;
                    }
                }
            }
            for target in targets.iter_mut() {
                match target {
                    Place::Var(v) if *v == pc => return false,
                    Place::Var(_) | Place::Global(_) => {}
                    Place::Index { obj, key } => {
                        if !rebase_affine_expr(obj, pc, base)
                            || !rebase_affine_expr(key, pc, base)
                        {
                            return false;
                        }
                    }
                }
            }
            values.iter_mut().all(|v| rebase_affine_expr(v, pc, base))
        }
        StmtKind::Expr(e) => rebase_affine_expr(e, pc, base),
        StmtKind::Return { values } => values.iter_mut().all(|v| rebase_affine_expr(v, pc, base)),
        StmtKind::Do(inner) => rebase_affine_block(inner, pc, base),
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, inner) in branches.iter_mut() {
                if !rebase_affine_expr(cond, pc, base) || !rebase_affine_block(inner, pc, base) {
                    return false;
                }
            }
            else_block
                .as_mut()
                .is_none_or(|inner| rebase_affine_block(inner, pc, base))
        }
        StmtKind::While { cond, body } => {
            rebase_affine_expr(cond, pc, base) && rebase_affine_block(body, pc, base)
        }
        StmtKind::Repeat { body, cond } => {
            rebase_affine_block(body, pc, base) && rebase_affine_expr(cond, pc, base)
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            rebase_affine_expr(start, pc, base)
                && rebase_affine_expr(limit, pc, base)
                && step
                    .as_mut()
                    .is_none_or(|e| rebase_affine_expr(e, pc, base))
                && rebase_affine_block(body, pc, base)
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            exprs.iter_mut().all(|e| rebase_affine_expr(e, pc, base))
                && rebase_affine_block(body, pc, base)
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => true,
    }
}

fn rebase_affine_expr(e: &mut Expr, pc: VarId, base: VarId) -> bool {
    match e {
        Expr::Const(_) | Expr::Global(_) | Expr::Vararg | Expr::Closure(_) => true,
        Expr::Var(v) => *v != pc,
        Expr::Binary { op, lhs, rhs } if is_comparison(*op) => {
            let state_left = matches!(lhs.as_ref(), Expr::Var(v) if *v == pc);
            let state_right = matches!(rhs.as_ref(), Expr::Var(v) if *v == pc);
            match (state_left, state_right) {
                (true, false) => match affine_of(rhs, base) {
                    Some(k) => {
                        **rhs = Expr::int(k);
                        true
                    }
                    None => false,
                },
                (false, true) => match affine_of(lhs, base) {
                    Some(k) => {
                        **lhs = Expr::int(k);
                        true
                    }
                    None => false,
                },
                (true, true) => false,
                (false, false) => {
                    rebase_affine_expr(lhs, pc, base) && rebase_affine_expr(rhs, pc, base)
                }
            }
        }
        Expr::Index(obj, key) => {
            rebase_affine_expr(obj, pc, base) && rebase_affine_expr(key, pc, base)
        }
        Expr::Call { func, args } => {
            rebase_affine_expr(func, pc, base)
                && args.iter_mut().all(|a| rebase_affine_expr(a, pc, base))
        }
        Expr::MethodCall { obj, args, .. } => {
            rebase_affine_expr(obj, pc, base)
                && args.iter_mut().all(|a| rebase_affine_expr(a, pc, base))
        }
        Expr::Table(entries) => entries.iter_mut().all(|entry| match entry {
            TableEntry::Value(v) => rebase_affine_expr(v, pc, base),
            TableEntry::Named { value, .. } => rebase_affine_expr(value, pc, base),
            TableEntry::Indexed { key, value } => {
                rebase_affine_expr(key, pc, base) && rebase_affine_expr(value, pc, base)
            }
        }),
        Expr::Binary { lhs, rhs, .. } => {
            rebase_affine_expr(lhs, pc, base) && rebase_affine_expr(rhs, pc, base)
        }
        Expr::Unary { operand, .. } => rebase_affine_expr(operand, pc, base),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            rebase_affine_expr(inner, pc, base)
        }
        Expr::FastPow { base: operand, .. } => rebase_affine_expr(operand, pc, base),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            rebase_affine_expr(cond, pc, base)
                && rebase_affine_expr(then_body, pc, base)
                && rebase_affine_expr(else_body, pc, base)
        }
        Expr::Interp(parts) => parts.iter_mut().all(|part| match part {
            InterpPartIr::Str(_) => true,
            InterpPartIr::Expr(e) => rebase_affine_expr(e, pc, base),
        }),
    }
}

fn block_reads_var(block: &Block, var: VarId) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if e.as_var() == Some(var) {
            found = true;
        }
    });
    found
}

/// Whether a statement before `before` in this block declares `var`. A local
/// declared in this block is not in scope after it, so a read of the rebased
/// value can only appear in the statements the caller already scanned.
fn block_declares_var(block: &Block, before: usize, var: VarId) -> bool {
    block.stmts[..before]
        .iter()
        .any(|st| matches!(&st.kind, StmtKind::Local { vars, .. } if vars.contains(&var)))
}

fn block_reads_var_from(block: &Block, start: usize, var: VarId) -> bool {
    if start >= block.stmts.len() {
        return false;
    }
    block_reads_var(&Block::new(block.stmts[start..].to_vec()), var)
}

/// Replace one value slot of a local declaration or assignment, leaving its
/// siblings untouched.
fn set_value_at(st: &mut Statement, index: usize, value: Expr) {
    match &mut st.kind {
        StmtKind::Local { values, .. } | StmtKind::Assign { values, .. } => {
            if let Some(slot) = values.get_mut(index) {
                *slot = value;
            }
        }
        _ => {}
    }
}

/// The handler table a statement installs into a literal-key field of a fresh
/// local table, when the collector kept one.
fn field_install_ref(
    st: &Statement,
    tables: &BTreeMap<HandlerRef, HandlerTable>,
) -> Option<HandlerRef> {
    let StmtKind::Assign { targets, values } = &st.kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    let Place::Index { obj, key } = &targets[0] else {
        return None;
    };
    let Expr::Var(root) = obj else {
        return None;
    };
    let reference = HandlerRef::Field(*root, cell_key(key)?);
    if tables.contains_key(&reference) && matches!(&values[0], Expr::Table(_)) {
        Some(reference)
    } else {
        None
    }
}

fn unflatten_block(
    module: &Module,
    b: &mut Block,
    reads: &BTreeMap<VarId, u32>,
    captured: &BTreeSet<VarId>,
    captured_by: &BTreeMap<VarId, BTreeSet<FuncId>>,
    inherited: &BTreeMap<VarId, State>,
    inherited_cells: &BTreeMap<Cell, State>,
    inherited_fresh: &BTreeSet<VarId>,
    handler_tables: &BTreeMap<HandlerRef, HandlerTable>,
    installed: &BTreeSet<HandlerRef>,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    stats: &mut UnflattenStats,
) {
    let mut out: Vec<Statement> = Vec::with_capacity(b.stmts.len());
    // Literal initialisations seen in this block that have not been
    // overwritten since. The initializer does not have to be adjacent to the
    // dispatcher; unrelated statements in between cannot change a local that
    // no closure can reach.
    // A block nested in a do-end or if body runs at most once, in order, so it
    // inherits initialisations that provably happened before it. Loop bodies do
    // not: their initialisations may be stale on the next iteration.
    let none: BTreeMap<VarId, State> = BTreeMap::new();
    let no_cells: BTreeMap<Cell, State> = BTreeMap::new();
    let no_fresh: BTreeSet<VarId> = BTreeSet::new();
    let mut pending: BTreeMap<VarId, State> = inherited.clone();
    let mut pending_cells: BTreeMap<Cell, State> = inherited_cells.clone();
    // Field-installed handler tables whose install statement has been walked
    // in this block or in an enclosing block that is known to run first.
    let mut installed_now: BTreeSet<HandlerRef> = installed.clone();
    let no_installs: BTreeSet<HandlerRef> = BTreeSet::new();
    // Locals whose initializer is a literal table constructor. These are fresh
    // objects that cannot carry a metatable, so a literal store into one of
    // their cells is an ordinary raw write. The proof is dropped as soon as the
    // local is reassigned, captured, or handed to anything the pass cannot see.
    let mut fresh: BTreeSet<VarId> = inherited_fresh.clone();
    // The label that directly follows a loop, by the loop's position in this
    // block. A `goto` out of that loop to that label leaves it exactly where
    // a `break` would, so the traced body can normalise the jump.
    let trailing_labels: Vec<Option<String>> = (0..b.stmts.len())
        .map(|index| match b.stmts.get(index + 1).map(|st| &st.kind) {
            Some(StmtKind::Label(name)) => Some(name.clone()),
            _ => None,
        })
        .collect();
    for (index, mut st) in b.stmts.drain(..).enumerate() {
        // Recurse into nested blocks first.
        match &mut st.kind {
            StmtKind::Do(inner) => {
                unflatten_block(module, inner, reads, captured, &captured_by, &pending, &pending_cells, &fresh, handler_tables, &installed_now, transition_fns, effect_fns, stats)
            }
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches.iter_mut() {
                    unflatten_block(module, inner, reads, captured, &captured_by, &pending, &pending_cells, &fresh, handler_tables, &installed_now, transition_fns, effect_fns, stats);
                }
                if let Some(inner) = else_block {
                    unflatten_block(module, inner, reads, captured, &captured_by, &pending, &pending_cells, &fresh, handler_tables, &installed_now, transition_fns, effect_fns, stats);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                unflatten_block(module, body, reads, captured, &captured_by, &none, &no_cells, &no_fresh, handler_tables, &no_installs, transition_fns, effect_fns, stats)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                unflatten_block(module, body, reads, captured, &captured_by, &none, &no_cells, &no_fresh, handler_tables, &no_installs, transition_fns, effect_fns, stats)
            }
            _ => {}
        }
        if let Some(reference) = field_install_ref(&st, handler_tables) {
            installed_now.insert(reference);
        }
        let mut replacement: Option<(Source, Block)> = None;
        // The traced body is owned: a leading exit guard is cut from it, so
        // the shape and the body it applies to travel together.
        let mut scalar_shape: Option<(Shape, Block, Option<VarId>)> = None;
        let mut cell_shape: Option<(Shape, Block, Cell)> = None;
        // A two-variable dispatcher tests a control flag in the loop
        // condition instead of the state. The flag ending an arm is the loop
        // exit, so it is recorded here and every arm parser treats a trailing
        // falsy store into it as the arm's stop.
        let mut stop_flag: Option<VarId> = None;
        match &st.kind {
            StmtKind::While { cond, body } => {
                if matches!(cond, Expr::Const(Literal::Bool(true))) {
                    // `while true do if state == 0 then break end ... end` tests
                    // the exit before the dispatch, exactly like a
                    // `while state ~= 0` header, so it is traced as one.
                    if let Some((pc, test, rest)) = leading_guard(body) {
                        scalar_shape = Some((Shape::LeadGuard(test), rest, Some(pc)));
                    } else if let Some((pc, test)) = trailing_guard(body) {
                        // `while true do ... if state == 0 then break end end` is
                        // a dispatcher with a trailing exit guard. The guard
                        // carries the exit test; dispatch still runs before it.
                        scalar_shape = Some((Shape::WhileGuard(test), body.clone(), Some(pc)));
                    } else {
                        scalar_shape = Some((Shape::WhileTrue, body.clone(), None));
                    }
                } else if let Some((pc, test)) = parse_exit(cond, true) {
                    if matches!(test, ExitWhen::Falsy)
                        && pending.get(&pc).is_some_and(|state| state.truthy())
                        && !captured.contains(&pc)
                        && reads.get(&pc).copied().unwrap_or(0) == 1
                        && flag_stores_are_terminal(body, pc)
                    {
                        // `while alive do ... alive = false ... end`: the
                        // condition local is a control flag, not the state.
                        // It is read only by the condition (a function-wide
                        // count of one), so no arm observes it and removing
                        // the loop cannot change an observable value. The
                        // dispatcher state is a separate local that the trace
                        // follows as if the loop were `while true`.
                        stop_flag = Some(pc);
                        scalar_shape = Some((Shape::WhileTrue, body.clone(), None));
                    } else {
                        scalar_shape = Some((Shape::WhileTest(test), body.clone(), Some(pc)));
                    }
                } else if let Some((cell, test)) = parse_cell_exit(cond, true) {
                    cell_shape = Some((Shape::WhileTest(test), body.clone(), cell));
                }
            }
            StmtKind::Repeat { body, cond } => {
                if let Some((pc, test)) = parse_exit(cond, false) {
                    scalar_shape = Some((Shape::RepeatTest(test), body.clone(), Some(pc)));
                } else if let Some((cell, test)) = parse_cell_exit(cond, false) {
                    cell_shape = Some((Shape::RepeatTest(test), body.clone(), cell));
                }
            }
            _ => {}
        }
        if let Some((shape, mut body, cond_var)) = scalar_shape {
            if let Some(label) = trailing_labels.get(index).and_then(|label| label.as_ref()) {
                rewrite_loop_exit_gotos(&mut body, label);
            }
            let candidates: Vec<(VarId, State)> = pending
                .iter()
                .filter(|(pc, _)| cond_var.map(|cv| cv == **pc).unwrap_or(true))
                .filter(|(pc, _)| Some(**pc) != stop_flag)
                .map(|(pc, v)| (*pc, v.clone()))
                .collect();
            for (pc, initial) in candidates {
                // A scalar dispatcher may derive its next state from a fresh
                // literal transition table (`state = next[state]`). Enumerate
                // the tables that still hold known literal cells and try them
                // when the direct trace fails.
                if !captured.contains(&pc) {
                    let mut traced = trace(
                        &body,
                        pc,
                        &initial,
                        &shape,
                        None,
                        captured,
                        transition_fns,
                        effect_fns,
                        stop_flag,
                    );
                    if traced.is_none() {
                        // A compiled switch keys its arms through a tree of
                        // ordered comparisons instead of one equality test per
                        // state. The leaf is selected per visit, so a
                        // transition map cannot be applied to a static key.
                        traced = trace_tree(
                            &body,
                            pc,
                            &initial,
                            &shape,
                            reads,
                            module,
                            captured,
                            st.span,
                            transition_fns,
                            effect_fns,
                            stop_flag,
                        );
                    }
                    if traced.is_none() {
                        for (table, cells) in transition_maps(&pending_cells, captured) {
                            if let Some(found) = trace(
                                &body,
                                pc,
                                &initial,
                                &shape,
                                Some((table, &cells)),
                                captured,
                                transition_fns,
                                effect_fns,
                                stop_flag,
                            ) {
                                traced = Some(found);
                                break;
                            }
                        }
                    }
                    if let Some((seq, recovered, final_state)) = traced {
                        stats.dispatchers += 1;
                        stats.blocks_recovered += recovered;
                        let mut block = Block::new(seq);
                        // A split exit carries no single final state: the
                        // branch already wrote each side's value, or the
                        // state is dead after the loop.
                        if let Some(final_state) = final_state {
                            if !block_ends_in_return(&block)
                                && state_is_observed_outside(&body, pc, reads, &shape)
                            {
                                block.push(final_var_store(pc, &final_state, st.span));
                            }
                        }
                        replacement = Some((Source::Var(pc), block));
                        break;
                    }
                }
                // A body that calls into a fresh literal table of handler
                // closures is a jump-table dispatcher. The trace inlines the
                // handler bodies in executed order.
                if let Some((handler_ref, passes_state, assigns_state)) = dispatch_call(&body, pc) {
                    // A field-installed table is only usable after its install
                    // statement has been walked in a block that runs first.
                    let ready = matches!(&handler_ref, HandlerRef::Local(_))
                        || installed_now.contains(&handler_ref);
                    if !ready {
                        continue;
                    }
                    if let Some(table) = handler_tables.get(&handler_ref) {
                        let only_handlers = captured_by
                            .get(&pc)
                            .map_or(true, |fns| fns.iter().all(|f| table.fids.contains(f)));
                        if !only_handlers {
                            continue;
                        }
                        if let Some((seq, final_state)) = trace_handlers(
                            table,
                            pc,
                            passes_state,
                            assigns_state,
                            &initial,
                            &shape,
                            transition_fns,
                        ) {
                            stats.dispatchers += 1;
                            stats.blocks_recovered += seq.len() as u64;
                            let mut block = Block::new(seq);
                            if !block_ends_in_return(&block)
                                && state_is_observed_outside(&body, pc, reads, &shape)
                            {
                                block.push(final_var_store(pc, &final_state, st.span));
                            }
                            replacement = Some((Source::Var(pc), block));
                            break;
                        }
                    }
                }
            }
            // A table-backed dispatcher keeps its state in a fresh local table.
            // It is recovered separately so the scalar path stays unchanged.
            if replacement.is_none() && matches!(shape, Shape::WhileTrue) {
                if let Some((cell, snapshot, initial)) = cell_candidate(&body, &pending_cells, captured) {
                    if let Some((seq, recovered, final_state)) =
                        trace_cell(
                            &body,
                            &cell,
                            snapshot,
                            &initial,
                            &pending_cells,
                            &shape,
                            reads,
                            module,
                            captured,
                            st.span,
                            effect_fns,
                        )
                    {
                        stats.dispatchers += 1;
                        stats.blocks_recovered += recovered;
                        let mut block = Block::new(seq);
                        if let Some(final_state) = final_state {
                            if !block_ends_in_return(&block)
                                && cell_is_observed_outside(&body, &cell, reads)
                            {
                                block.push(final_cell_store(&cell, &final_state, st.span));
                            }
                        }
                        replacement = Some((Source::Cell(cell), block));
                    }
                }
            }
        }
        // A table cell can also be the loop's exit test:
        // `while t[1] ~= 0 do ... end`. The cell is then the dispatcher state
        // and the test is evaluated before every iteration.
        if replacement.is_none() {
            if let Some((shape, mut body, exit_cell)) = cell_shape {
                if let Some(label) = trailing_labels.get(index).and_then(|label| label.as_ref()) {
                    rewrite_loop_exit_gotos(&mut body, label);
                }
                if let Some((cell, snapshot, initial)) = cell_candidate(&body, &pending_cells, captured) {
                    if cell == exit_cell {
                        if let Some((seq, recovered, final_state)) =
                            trace_cell(
                                &body,
                                &cell,
                                snapshot,
                                &initial,
                                &pending_cells,
                                &shape,
                                reads,
                                module,
                                captured,
                                st.span,
                                effect_fns,
                            )
                        {
                            stats.dispatchers += 1;
                            stats.blocks_recovered += recovered;
                            let mut block = Block::new(seq);
                            if let Some(final_state) = final_state {
                                if !block_ends_in_return(&block)
                                    && cell_is_observed_outside(&body, &cell, reads)
                                {
                                    block.push(final_cell_store(&cell, &final_state, st.span));
                                }
                            }
                            replacement = Some((Source::Cell(cell), block));
                        }
                    }
                }
            }
        }
        if let Some((source, block)) = replacement {
            st.kind = StmtKind::Do(block);
            match source {
                Source::Var(pc) => {
                    pending.remove(&pc);
                }
                Source::Cell(cell) => {
                    pending_cells.remove(&cell);
                }
            }
        }
        // Any write to a candidate invalidates it (including the writes in a
        // dispatcher block that was just recovered). This includes writes inside
        // nested branches, which is conservative and cheap.
        let mut assigned: BTreeSet<VarId> = BTreeSet::new();
        crate::constprop::assigned_vars_in_stmt(&st, &mut assigned);
        let mut written_tables: BTreeSet<VarId> = BTreeSet::new();
        assigned_table_roots(&st, &mut written_tables);
        fresh.retain(|v| !assigned.contains(v));
        for v in assigned {
            pending.remove(&v);
        }
        pending_cells.retain(|cell, _| {
            !written_tables.contains(&cell.table) && !captured.contains(&cell.table)
        });
        // A state table that is handed to something the pass cannot see through
        // (`f(pc)`, `local q = pc`, a returned or stored table) may be written
        // before the loop runs. Its literal cells are then no longer provable.
        let mut escaped: BTreeSet<VarId> = BTreeSet::new();
        stmt_value_vars(&st, &mut escaped);
        pending_cells.retain(|cell, _| !escaped.contains(&cell.table));
        fresh.retain(|table| !escaped.contains(table));
        init_states(&st, &mut pending);
        if let Some((table, cells)) = init_cells(&st) {
            if !captured.contains(&table) {
                for (key, value) in cells {
                    pending_cells.insert(Cell { table, key }, value);
                }
            }
        }
        // Track a table created by a local constructor as a fresh object. A
        // constructor cannot attach a metatable, so a later literal store into
        // one of its cells is a raw write. The local stops being fresh when it
        // is reassigned or the table escapes, which the retains above cover.
        if let StmtKind::Local { vars, values } = &st.kind {
            if vars.len() == 1 && values.len() == 1 && matches!(values[0], Expr::Table(_)) {
                fresh.insert(vars[0]);
            }
        }
        // A literal store into a proven state cell re-establishes a known
        // value, so two dispatchers can share one state table when the second
        // one is reset with `pc[1] = 1`. The table must be a fresh literal
        // constructor: a store through `__newindex` would not reach the raw
        // cell, so the syntactic value would not be the state.
        if let Some((cell, value)) = init_cell_store(&st) {
            if fresh.contains(&cell.table) && !captured.contains(&cell.table) {
                pending_cells.insert(cell, value);
            }
        }
        // A jump or label means the textual order no longer predicts which
        // initialisation reaches the loop.
        if matches!(
            st.kind,
            StmtKind::Goto(_) | StmtKind::Label(_) | StmtKind::Break | StmtKind::Continue
        ) {
            pending.clear();
            pending_cells.clear();
        }
        out.push(st);
    }
    b.stmts = out;
}

/// Record every target of a declaration or assignment whose value is a proven
/// literal, so a state that is declared next to unrelated locals is still a
/// candidate.
///
/// Lua assigns each value to one target in order. A target fed by a call, a
/// table or another variable is not a proven value and is skipped: the trace
/// simply has fewer candidates, it never assumes an unknown state.
fn init_states(st: &Statement, out: &mut BTreeMap<VarId, State>) {
    let (vars, values): (Vec<VarId>, &[Expr]) = match &st.kind {
        StmtKind::Local { vars, values } => (vars.clone(), values.as_slice()),
        StmtKind::Assign { targets, values } => {
            let mut vars = Vec::with_capacity(targets.len());
            for place in targets {
                match place {
                    Place::Var(v) => vars.push(*v),
                    _ => return,
                }
            }
            (vars, values.as_slice())
        }
        _ => return,
    };
    for (index, var) in vars.iter().enumerate() {
        // A call in the last position expands over the remaining targets, and a
        // target with no value is nil rather than the literal next to it.
        let Some(value) = values.get(index) else { continue };
        if let Some(state) = state_key(value) {
            out.insert(*var, state);
        }
    }
}

/// How a dispatcher loop terminates. The condition around the dispatcher is a
/// test on the same state variable and is folded into the trace.
#[derive(Clone)]
enum ExitWhen {
    Eq(State),
    Ne(State),
    /// Numeric comparisons only apply to integer states. Any other state
    /// refuses the trace instead of inventing a comparison result.
    Lt(i64),
    Le(i64),
    Gt(i64),
    Ge(i64),
    Falsy,
    Truthy,
}

impl ExitWhen {
    fn exit(&self, state: &State) -> bool {
        match self {
            ExitWhen::Eq(k) => state == k,
            ExitWhen::Ne(k) => state != k,
            ExitWhen::Lt(k) => state.as_int().map_or(false, |s| s < *k),
            ExitWhen::Le(k) => state.as_int().map_or(false, |s| s <= *k),
            ExitWhen::Gt(k) => state.as_int().map_or(false, |s| s > *k),
            ExitWhen::Ge(k) => state.as_int().map_or(false, |s| s >= *k),
            ExitWhen::Falsy => !state.truthy(),
            ExitWhen::Truthy => state.truthy(),
        }
    }

    fn supports(&self, state: &State) -> bool {
        match self {
            ExitWhen::Eq(_) | ExitWhen::Ne(_) | ExitWhen::Falsy | ExitWhen::Truthy => true,
            _ => state.as_int().is_some(),
        }
    }
}

#[derive(Clone)]
enum Shape {
    WhileTrue,
    /// `while true do ... end` with a trailing `if <exit test> then break end`
    /// guard. A goto-based dispatcher is lowered to exactly this shape.
    WhileGuard(ExitWhen),
    /// `while true do if <exit test> then break end ... end` with the guard as
    /// the first statement. The test runs before the dispatch, like a loop
    /// header, but the guard was cut from the traced body.
    LeadGuard(ExitWhen),
    WhileTest(ExitWhen),
    RepeatTest(ExitWhen),
}

impl Shape {
    fn is_repeat(&self) -> bool {
        matches!(self, Shape::RepeatTest(_))
    }

    fn exited(&self, state: &State) -> bool {
        match self {
            Shape::WhileTrue => false,
            Shape::WhileGuard(test)
            | Shape::LeadGuard(test)
            | Shape::WhileTest(test)
            | Shape::RepeatTest(test) => test.exit(state),
        }
    }

    fn supports(&self, state: &State) -> bool {
        match self {
            Shape::WhileTrue => true,
            Shape::WhileGuard(test)
            | Shape::LeadGuard(test)
            | Shape::WhileTest(test)
            | Shape::RepeatTest(test) => test.supports(state),
        }
    }

    fn extra_reads(&self) -> u32 {
        // Reads performed by the loop condition, which is outside the traced
        // body. A trailing guard is part of the body and is counted there, so
        // it contributes nothing here. A leading guard was cut from the traced
        // body as well, so its read is outside that body and is counted
        // nowhere: the observation check then sees it as an outside read and
        // emits the faithful final state, which is sound.
        match self {
            Shape::WhileTrue | Shape::WhileGuard(_) | Shape::LeadGuard(_) => 0,
            Shape::WhileTest(_) | Shape::RepeatTest(_) => 1,
        }
    }
}

/// Parse a loop condition that tests the dispatcher state. For a while loop the
/// condition expresses continuation, so the exit test is its negation; for a
/// repeat loop it already expresses termination.
fn parse_exit(cond: &Expr, while_style: bool) -> Option<(VarId, ExitWhen)> {
    // `while state do` / `repeat ... until state`: a falsy state ends the
    // dispatcher.
    if let Expr::Var(v) = cond {
        return Some((
            *v,
            if while_style {
                ExitWhen::Falsy
            } else {
                ExitWhen::Truthy
            },
        ));
    }
    let (op, lhs, rhs) = match cond {
        Expr::Binary { op, lhs, rhs } => (*op, lhs.as_ref(), rhs.as_ref()),
        _ => return None,
    };
    let (pc, value, reversed) = match (lhs, rhs) {
        (Expr::Var(v), other) => (*v, state_key(other)?, false),
        (Expr::Const(_), Expr::Var(v)) => (*v, state_key(lhs)?, true),
        _ => return None,
    };
    let op = if reversed { reverse_cmp(op)? } else { op };
    let test = match (op, while_style) {
        (BinOp::Eq, true) => ExitWhen::Ne(value),
        (BinOp::Ne, true) => ExitWhen::Eq(value),
        (BinOp::Lt, true) => ExitWhen::Ge(value.as_int()?),
        (BinOp::Le, true) => ExitWhen::Gt(value.as_int()?),
        (BinOp::Gt, true) => ExitWhen::Le(value.as_int()?),
        (BinOp::Ge, true) => ExitWhen::Lt(value.as_int()?),
        (BinOp::Eq, false) => ExitWhen::Eq(value),
        (BinOp::Ne, false) => ExitWhen::Ne(value),
        (BinOp::Lt, false) => ExitWhen::Lt(value.as_int()?),
        (BinOp::Le, false) => ExitWhen::Le(value.as_int()?),
        (BinOp::Gt, false) => ExitWhen::Gt(value.as_int()?),
        (BinOp::Ge, false) => ExitWhen::Ge(value.as_int()?),
        _ => return None,
    };
    Some((pc, test))
}

/// Parse a loop condition that tests a literal cell of a local state table.
fn parse_cell_exit(cond: &Expr, while_style: bool) -> Option<(Cell, ExitWhen)> {
    if let Expr::Index(..) = cond {
        let (table, key) = cell_expr(cond)?;
        return Some((
            Cell { table, key },
            if while_style {
                ExitWhen::Falsy
            } else {
                ExitWhen::Truthy
            },
        ));
    }
    let (op, lhs, rhs) = match cond {
        Expr::Binary { op, lhs, rhs } => (*op, lhs.as_ref(), rhs.as_ref()),
        _ => return None,
    };
    let (cell, value, reversed) = match (lhs, rhs) {
        (Expr::Index(..), other) => {
            let (table, key) = cell_expr(lhs)?;
            (Cell { table, key }, state_key(other)?, false)
        }
        (other, Expr::Index(..)) => {
            let (table, key) = cell_expr(rhs)?;
            (Cell { table, key }, state_key(other)?, true)
        }
        _ => return None,
    };
    let op = if reversed { reverse_cmp(op)? } else { op };
    let test = match (op, while_style) {
        (BinOp::Eq, true) => ExitWhen::Ne(value),
        (BinOp::Ne, true) => ExitWhen::Eq(value),
        (BinOp::Lt, true) => ExitWhen::Ge(value.as_int()?),
        (BinOp::Le, true) => ExitWhen::Gt(value.as_int()?),
        (BinOp::Gt, true) => ExitWhen::Le(value.as_int()?),
        (BinOp::Ge, true) => ExitWhen::Lt(value.as_int()?),
        (BinOp::Eq, false) => ExitWhen::Eq(value),
        (BinOp::Ne, false) => ExitWhen::Ne(value),
        (BinOp::Lt, false) => ExitWhen::Lt(value.as_int()?),
        (BinOp::Le, false) => ExitWhen::Le(value.as_int()?),
        (BinOp::Gt, false) => ExitWhen::Gt(value.as_int()?),
        (BinOp::Ge, false) => ExitWhen::Ge(value.as_int()?),
        _ => return None,
    };
    Some((cell, test))
}

fn reverse_cmp(op: BinOp) -> Option<BinOp> {
    Some(match op {
        BinOp::Eq => BinOp::Eq,
        BinOp::Ne => BinOp::Ne,
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        _ => return None,
    })
}

fn trace(
    body: &Block,
    pc: VarId,
    initial: &State,
    shape: &Shape,
    trans: Option<(VarId, &BTreeMap<State, State>)>,
    captured: &BTreeSet<VarId>,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    stop_flag: Option<VarId>,
) -> Option<(Vec<Statement>, u64, Option<State>)> {
    let (branches, else_block): (&[(Expr, Block)], Option<&Block>) =
        match &body.stmts.first()?.kind {
            StmtKind::If { branches, else_block } => (branches.as_slice(), else_block.as_ref()),
            // A branchless dispatcher has only its shared update in the body:
            // every visited state takes that same update and nothing runs per
            // state, so the recovered code is just the sequence of updates.
            _ => (&[], None),
        };
    // A trailing guard is part of the loop control, not of a branch.
    let guard = matches!(shape, Shape::WhileGuard(_));
    let payload = if guard {
        if !is_guard_statement(body.stmts.last()?) {
            return None;
        }
        body.stmts.len().checked_sub(1)?
    } else {
        body.stmts.len()
    };
    // Some dispatchers keep the update after the if instead of repeating it in
    // every branch: `if ... end; state = next[state]`. The update must be a
    // single assignment to the state variable; branch-local updates are then
    // refused because the shared one would overwrite them.
    let shared_update: Option<(&Statement, &Expr)> = if branches.is_empty() {
        if payload != 1 {
            return None;
        }
        let (targets, values) = state_update(&body.stmts[0])?;
        if targets.len() == 1
            && matches!(&targets[0], Place::Var(v) if *v == pc)
            && values.len() == 1
        {
            Some((&body.stmts[0], &values[0]))
        } else {
            return None;
        }
    } else {
        match payload {
            1 => None,
            2 => {
                let (targets, values) = state_update(&body.stmts[1])?;
                if targets.len() == 1
                    && matches!(&targets[0], Place::Var(v) if *v == pc)
                    && values.len() == 1
                {
                    Some((&body.stmts[1], &values[0]))
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    };
    // Reads are accounted for after the branches are parsed: a condition reads
    // the state once, and an arithmetic update such as pc = pc + 1 reads it
    // again. Any other read would mean the value is observed outside the
    // dispatcher and the variable cannot be removed.
    let mut extra_reads = 0u32;
    // A transition-table read is counted separately: the table itself must not
    // be observed anywhere else in the loop.
    let mut table_uses = 0u32;
    if let Some((stmt, _)) = shared_update {
        let probe = Block::new(vec![stmt.clone()]);
        let mut update_reads: BTreeMap<VarId, u32> = BTreeMap::new();
        count_reads_block(&probe, &mut update_reads);
        extra_reads += update_reads.get(&pc).copied().unwrap_or(0);
        if let Some((table, _)) = trans {
            table_uses += count_var_uses(&probe, table);
        }
    }
    // An else block that ends in break is the dispatcher default: a jump to a
    // state with no matching branch executes it and stops. Obfuscators often
    // terminate through this default instead of a dedicated break branch.
    // When a shared update follows the `if`, the same default arm can instead
    // continue with that update, which is the last handler of a switch chain.
    // The default branch is only needed when the trace reaches a state with
    // no matching branch. An else block that cannot be represented (for
    // example a call to error) is therefore not an immediate refusal: if the
    // trace stays inside the dispatch set, the default is unreachable and may
    // be dropped. A trace that does reach an unmatched state still refuses.
    let mut fallback: Option<(Block, FallbackEnd)> = else_block.as_ref().and_then(|block| {
        if contains_goto(block) || contains_label(block) {
            return None;
        }
        let mut seq = block.stmts.clone();
        // A default arm can be a handler itself: `else state = 3 end`. The
        // incoming state is known when the trace reaches the arm, so a value
        // such as `state + 1` or `names[state]` is evaluated then. If the
        // state does not follow the traced path the visit refuses, which is
        // safe; a dispatcher whose trace never reaches the default is still
        // recovered.
        let mut jumped = None;
        if let Some(last) = seq.last() {
            if let Some((residual, targets, values)) = split_state_update(last) {
                if targets.len() == 1
                    && matches!(&targets[0], Place::Var(v) if *v == pc)
                    && values.len() == 1
                    && !split_escapes_wrapper(&residual, &values[0], &None)
                {
                    let value = values[0].clone();
                    seq.pop();
                    if let Some(residual) = residual {
                        seq.push(residual);
                    }
                    jumped = Some(FallbackEnd::Update(value));
                }
            }
        }
        let end = match jumped {
            Some(end) => end,
            None if shared_update.is_none()
                && stop_flag.is_some_and(|flag| {
                    seq.last().is_some_and(|st| flag_false_statement(st, flag))
                }) =>
            {
                seq.pop();
                FallbackEnd::Stop
            }
            None => match seq.last().map(|s| &s.kind) {
                Some(StmtKind::Break) => {
                    seq.pop();
                    FallbackEnd::Stop
                }
                Some(StmtKind::Return { .. }) => FallbackEnd::Return,
                _ => {
                    // A default arm that falls through is only a dispatcher arm
                    // when the shared update after the `if` is present and
                    // consumes no state the arm could have changed.
                    shared_update?;
                    FallbackEnd::Shared
                }
            },
        };
        if seq.iter().any(|s| stmt_unsafe_for_unflatten(s, pc)) {
            return None;
        }
        if stop_flag.is_some_and(|flag| seq.iter().any(|st| statement_writes_var(st, flag))) {
            return None;
        }
        // Reads of the state inside the arm are substituted with the literal
        // state known at the visit, so they are observations of a known value
        // rather than a live dispatcher and do not refuse the arm.
        Some((Block::new(seq), end))
    });
    // With no handler branch every state is unmatched, so the shared update is
    // the one transition the loop has. Apply it on each visit through an empty
    // fallback block.
    if fallback.is_none() && branches.is_empty() && shared_update.is_some() {
        fallback = Some((Block::new(Vec::new()), FallbackEnd::Shared));
    }
    let mut map: BTreeMap<State, (Block, Next)> = BTreeMap::new();
    let mut consumed_reads = 0u32;
    for (cond, block) in branches {
        let key = match cond {
            Expr::Binary { op: BinOp::Eq, lhs, rhs } => match (lhs.as_ref(), rhs.as_ref()) {
                (Expr::Var(v), other) if *v == pc => state_key(other)?,
                (other, Expr::Var(v)) if *v == pc => state_key(other)?,
                _ => return None,
            },
            _ => return None,
        };
        if map.contains_key(&key) {
            return None;
        }
        if contains_goto(block) || contains_label(block) {
            return None;
        }
        // Resolve nested conditions that re-test the already-known branch
        // state, e.g. `if state == 1 then do if state == 1 then ... end end`.
        // The reads they consumed are accounted for below.
        let (resolved, removed_reads) = resolve_state_guards(block, pc, &key);
        consumed_reads += removed_reads;
        let mut seq = resolved.stmts;
        let mut next = None;
        if let Some(last) = seq.last() {
            match &last.kind {
                StmtKind::Break => {
                    seq.pop();
                    next = Some(Next::Stop);
                }
                StmtKind::Return { .. } => next = Some(Next::Return),
                _ => {}
            }
        }
        // An arm that stores a falsy value into the loop's control flag ends
        // the dispatcher exactly as a break: nothing follows the store, and
        // the condition fails before the next iteration.
        // Only without a shared update: otherwise the update still runs after
        // the branch clears the flag, and skipping it would drop its effects.
        if next.is_none()
            && shared_update.is_none()
            && stop_flag
                .is_some_and(|flag| seq.last().is_some_and(|st| flag_false_statement(st, flag)))
        {
            seq.pop();
            next = Some(Next::Stop);
        }
        if next.is_none() && shared_update.is_none() {
            let consumed = seq.last().and_then(|last| {
                let (residual, targets, values) = split_state_update(last)?;
                if targets.len() != 1
                    || !matches!(&targets[0], Place::Var(v) if *v == pc)
                    || values.len() != 1
                {
                    return None;
                }
                if split_escapes_wrapper(&residual, &values[0], &None) {
                    return None;
                }
                let step = match next_state(
                    &values[0],
                    pc,
                    &key,
                    trans.as_ref().map(|(table, cells)| (*table, *cells)),
                    transition_fns,
                ) {
                    Some(k) => Next::Jump(k),
                    None => {
                        let (call, next) = effect_update(&values[0], pc, &key, effect_fns)?;
                        Next::Effect { call, next }
                    }
                };
                let mut update_reads: BTreeMap<VarId, u32> = BTreeMap::new();
                count_reads_block(&Block::new(vec![last.clone()]), &mut update_reads);
                let reads = update_reads.get(&pc).copied().unwrap_or(0);
                let uses = match trans {
                    Some((table, _)) => {
                        count_var_uses(&Block::new(vec![last.clone()]), table)
                    }
                    None => 0,
                };
                Some((residual, step, reads, uses))
            });
            if let Some((residual, step, reads, uses)) = consumed {
                extra_reads += reads;
                table_uses += uses;
                let index = seq.len() - 1;
                seq.remove(index);
                if let Some(residual) = residual {
                    seq.insert(index, residual);
                }
                next = Some(step);
            }
        }
        if next.is_none() {
            if let Some((_, expr)) = shared_update {
                next = match next_state(
                    expr,
                    pc,
                    &key,
                    trans.as_ref().map(|(table, cells)| (*table, *cells)),
                    transition_fns,
                ) {
                    Some(k) => Some(Next::Jump(k)),
                    None => effect_update(expr, pc, &key, effect_fns).map(|(call, next)| {
                        Next::Effect { call, next }
                    }),
                };
            }
        }
        let next = next?;
        // The remaining statements must not write the state, escape the
        // dispatcher, or depend on loop break semantics. Reads are allowed:
        // the trace replaces each one with the literal branch state when the
        // block is emitted, so they are counted as explained reads. A trailing
        // return is the arm's own exit: it is emitted and the trace stops, so
        // it is not an escape from the recovered region.
        let checked = if matches!(&next, Next::Return) {
            &seq[..seq.len().saturating_sub(1)]
        } else {
            &seq[..]
        };
        if checked.iter().any(|s| stmt_unsafe_for_unflatten(s, pc)) {
            return None;
        }
        let seq = Block::new(seq);
        if stop_flag.is_some_and(|flag| seq.stmts.iter().any(|st| statement_writes_var(st, flag))) {
            return None;
        }
        let mut handler_reads: BTreeMap<VarId, u32> = BTreeMap::new();
        count_reads_block(&seq, &mut handler_reads);
        consumed_reads += handler_reads.get(&pc).copied().unwrap_or(0);
        map.insert(key, (seq, next));
    }
    // The loop body must read the state exactly where the parsed conditions
    // and the consumed next-state updates do. A read anywhere else inside the
    // loop would observe an intermediate value that the recovered code does
    // not reproduce.
    let mut body_reads: BTreeMap<VarId, u32> = BTreeMap::new();
    count_reads_block(body, &mut body_reads);
    // The trailing guard is evaluated inside the body, so its one read is
    // part of body_reads; a loop condition is not in the body and is accounted
    // for by Shape::extra_reads when observation is decided.
    let guard_read = if guard { 1 } else { 0 };
    // A default arm may read the state too: its reads are substituted when
    // the trace reaches it, so they are explained rather than observed.
    let fallback_reads = else_block
        .as_ref()
        .map(|block| {
            let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
            count_reads_block(block, &mut reads);
            reads.get(&pc).copied().unwrap_or(0)
        })
        .unwrap_or(0);
    if body_reads.get(&pc).copied().unwrap_or(0)
        != branches.len() as u32 + guard_read + extra_reads + consumed_reads + fallback_reads
    {
        return None;
    }
    if let Some((table, cells)) = trans {
        if captured.contains(&table) || cells.is_empty() {
            return None;
        }
        // The table is only allowed to appear inside the consumed next-state
        // updates. Any other read could alias it, and any write could change
        // a cell before the next lookup.
        if count_var_uses(body, table) != table_uses || block_writes_table(body, table) {
            return None;
        }
    }
    let mut state = initial.clone();
    // A while loop tests before its first body execution; a repeat loop does
    // not. Either way, an entry state that already fails the loop test means
    // there is nothing to recover here. A guard whose comparison type does not
    // match the state is refused: the original would raise instead of
    // following a recovered path.
    if !shape.supports(&state) {
        return None;
    }
    if !shape.is_repeat() && !guard && shape.exited(&state) {
        return None;
    }
    if guard && !map.contains_key(&state) && fallback.is_none() && shared_update.is_none() {
        // The dispatch has no arm for the entry state and no default, so the
        // iteration has no effect and only the trailing guard decides whether
        // the loop ends. A default arm is not covered here: it runs during the
        // dispatch, before the guard, even when the guard would exit.
        return if shape.exited(&state) {
            Some((Vec::new(), 0, Some(state)))
        } else {
            None
        };
    }
    let mut seen = BTreeSet::new();
    let mut out: Vec<Statement> = Vec::new();
    let mut count = 0u64;
    let mut first = true;
    loop {
        if !seen.insert(state.clone()) {
            return None;
        }
        // A while condition is tested before every iteration; a repeat
        // condition is tested after the body, so it must not stop the first
        // iteration. A guard runs after the dispatch, so the state is already
        // the value produced by the previous update.
        if !(shape.is_repeat() && first) && !guard && shape.exited(&state) {
            break;
        }
        first = false;
        let (block, next) = match map.get(&state) {
            Some(pair) => pair,
            None => {
                // A repeat condition is tested after the body. When it already
                // holds on the first iteration, only a loop without a default
                // arm can end here: a default arm still executes. Later
                // iterations were stopped by the loop-head check above.
                if fallback.is_none() && shared_update.is_none() && shape.exited(&state) {
                    break;
                }
                let (block, end) = fallback.as_ref()?;
                let mut block = block.clone();
                substitute_state_reads(&mut block, pc, &state);
                out.extend(block.stmts);
                count += 1;
                match end {
                    FallbackEnd::Shared => {
                        // The default arm is one more handler: apply the shared
                        // update and keep tracing from its literal result.
                        let (_, expr) = shared_update?;
                        state = resolve_next(
                            expr,
                            pc,
                            &state,
                            trans.as_ref().map(|(table, cells)| (*table, *cells)),
                            transition_fns,
                            effect_fns,
                            &mut out,
                        )?;
                        if guard && shape.exited(&state) {
                            break;
                        }
                        if count > 1024 {
                            return None;
                        }
                        continue;
                    }
                    FallbackEnd::Update(expr) => {
                        state = resolve_next(
                            expr,
                            pc,
                            &state,
                            trans.as_ref().map(|(table, cells)| (*table, *cells)),
                            transition_fns,
                            effect_fns,
                            &mut out,
                        )?;
                        // A shared update after the branch chain also runs after
                        // a default arm that stores its own next state: the last
                        // store wins, so the trace continues from its result.
                        if let Some((_, shared)) = shared_update {
                            state = resolve_next(
                                shared,
                                pc,
                                &state,
                                trans.as_ref().map(|(table, cells)| (*table, *cells)),
                                transition_fns,
                                effect_fns,
                                &mut out,
                            )?;
                        }
                        if guard && shape.exited(&state) {
                            break;
                        }
                        if count > 1024 {
                            return None;
                        }
                        continue;
                    }
                    FallbackEnd::Stop | FallbackEnd::Return => break,
                }
            }
        };
        // The branch state is known, so a handler that reads it as a key or a
        // value observes a constant; replace those reads before emission.
        let mut block = block.clone();
        substitute_state_reads(&mut block, pc, &state);
        out.extend(block.stmts);
        count += 1;
        if count > 1024 {
            return None;
        }
        match next {
            Next::Jump(k) => {
                state = k.clone();
                // The trailing guard observes the freshly written state.
                if guard && shape.exited(&state) {
                    break;
                }
            }
            Next::Effect { call, next: k } => {
                // The helper's work must still run, in the position the
                // original update ran it; only the state variable's
                // intermediate values are dropped.
                out.push(Statement::new(
                    StmtKind::Assign {
                        targets: vec![Place::Var(pc)],
                        values: vec![call.clone()],
                    },
                    Span::default(),
                ));
                state = k.clone();
                if guard && shape.exited(&state) {
                    break;
                }
            }
            Next::Stop | Next::Return => break,
        }
    }
    Some((out, count, Some(state)))
}


/// Group the still-known literal cells of fresh local tables by table. Each
/// group is a candidate transition map for a scalar dispatcher.
fn transition_maps(
    pending: &BTreeMap<Cell, State>,
    captured: &BTreeSet<VarId>,
) -> Vec<(VarId, BTreeMap<State, State>)> {
    let mut grouped: BTreeMap<VarId, BTreeMap<State, State>> = BTreeMap::new();
    for (cell, value) in pending {
        if captured.contains(&cell.table) {
            continue;
        }
        let key = match &cell.key {
            CellKey::Int(n) => State::Int(*n),
            CellKey::Str(s) => State::Str(s.clone()),
        };
        grouped
            .entry(cell.table)
            .or_default()
            .insert(key, value.clone());
    }
    grouped
        .into_iter()
        .filter(|(_, cells)| !cells.is_empty())
        .collect()
}

/// Rewrite branch-local `if state == <known> then ... end` guards whose value
/// is already established by the enclosing dispatch condition. The dispatcher
/// branch is entered only when the state equals the branch key, so a nested
/// test against that same literal is provably true (or false) as long as no
/// statement wrote the state in between. This recovers dispatchers whose real
/// update hides one level below a redundant guard.
///
/// Returns the rewritten block and the number of state reads that the removed
/// guards performed; the trace uses that count to prove the loop body does not
/// observe the state anywhere else.
fn resolve_state_guards(block: &Block, pc: VarId, key: &State) -> (Block, u32) {
    let mut out: Vec<Statement> = Vec::new();
    let mut reads = 0u32;
    let mut known: Option<State> = Some(key.clone());
    for (index, st) in block.stmts.iter().enumerate() {
        let is_last = index + 1 == block.stmts.len();
        match &st.kind {
            StmtKind::If { branches, else_block } if known.is_some() => {
                let Some(current) = known.as_ref() else { unreachable!() };
                let mut chosen: Option<(&Block, u32)> = None;
                let mut all_false = true;
                let mut evaluated = 0u32;
                for (cond, body) in branches {
                    match state_condition(cond, pc, current) {
                        Some(true) => {
                            evaluated += 1;
                            chosen = Some((body, evaluated));
                            all_false = false;
                            break;
                        }
                        Some(false) => {
                            evaluated += 1;
                            continue;
                        }
                        None => {
                            all_false = false;
                            break;
                        }
                    }
                }
                if let Some((body, used)) = chosen {
                    reads += used;
                    let (inner, inner_reads) = resolve_state_guards(body, pc, current);
                    reads += inner_reads;
                    push_resolved(&mut out, inner, st.span, is_last);
                    if block_writes_var(body, pc) {
                        known = None;
                    }
                } else if all_false {
                    // Every guard compared the state against a different
                    // literal. The else branch, if any, is the only path.
                    reads += evaluated;
                    if let Some(body) = else_block {
                        let (inner, inner_reads) = resolve_state_guards(body, pc, current);
                        reads += inner_reads;
                        push_resolved(&mut out, inner, st.span, is_last);
                        if block_writes_var(body, pc) {
                            known = None;
                        }
                    }
                } else {
                    out.push(st.clone());
                    if block_writes_var(block, pc) {
                        known = None;
                    }
                }
            }
            StmtKind::Do(inner) => {
                let (resolved, inner_reads) = resolve_state_guards(inner, pc, known.as_ref().unwrap_or(key));
                reads += inner_reads;
                if contains_label_or_goto(&resolved) {
                    out.push(Statement::new(StmtKind::Do(resolved), st.span));
                } else {
                    push_resolved(&mut out, resolved, st.span, is_last);
                }
                if block_writes_var(inner, pc) {
                    known = None;
                }
            }
            _ => {
                out.push(st.clone());
                if stmt_writes_var(st, pc) {
                    known = None;
                }
            }
        }
    }
    (Block::new(out), reads)
}

/// Append a resolved guard body without moving a top-level `return` out of its
/// block. A resolved guard can end in `return`, which the parser only accepts
/// as the last statement of a block; splicing it in front of the arm's
/// remaining statements would produce an unprintable block until dead-code
/// elimination ran. A `do` wrapper keeps the return last in its own block and
/// leaves the statements after it unreachable on that path, exactly as they
/// were before the guard was resolved.
fn push_resolved(out: &mut Vec<Statement>, inner: Block, span: Span, is_last: bool) {
    let has_locals = inner
        .stmts
        .iter()
        .any(|s| matches!(s.kind, StmtKind::Local { .. }));
    let ends_in_return = matches!(
        inner.stmts.last().map(|s| &s.kind),
        Some(StmtKind::Return { .. })
    );
    if has_locals || (ends_in_return && !is_last) {
        out.push(Statement::new(StmtKind::Do(inner), span));
    } else {
        out.extend(inner.stmts);
    }
}

fn state_condition(cond: &Expr, pc: VarId, known: &State) -> Option<bool> {
    match cond {
        Expr::Const(Literal::Bool(b)) => Some(*b),
        Expr::Binary { op, lhs, rhs } => {
            let (state_side, lit, reversed) = match (lhs.as_ref(), rhs.as_ref()) {
                (Expr::Var(v), other) if *v == pc => (known, other, false),
                (other, Expr::Var(v)) if *v == pc => (known, other, true),
                _ => return None,
            };
            let op = if reversed { reverse_cmp(*op)? } else { *op };
            let value = state_key(lit)?;
            match op {
                BinOp::Eq => Some(*state_side == value),
                BinOp::Ne => Some(*state_side != value),
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let a = state_side.as_int()?;
                    let b = value.as_int()?;
                    Some(match op {
                        BinOp::Lt => a < b,
                        BinOp::Le => a <= b,
                        BinOp::Gt => a > b,
                        BinOp::Ge => a >= b,
                        _ => unreachable!(),
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn stmt_writes_var(st: &Statement, pc: VarId) -> bool {
    let mut assigned: BTreeSet<VarId> = BTreeSet::new();
    crate::constprop::assigned_vars_in_stmt(st, &mut assigned);
    assigned.contains(&pc)
}

fn block_writes_var(block: &Block, pc: VarId) -> bool {
    block.stmts.iter().any(|st| stmt_writes_var(st, pc))
}

/// Rewrite a `goto` that leaves a loop for a label directly after it into a
/// `break`.
///
/// Both forms abandon the loop and continue at the label, so the exit is the
/// loop's own stop and the dispatcher trace can consume it like a `break`
/// arm. The rewrite only touches the body clone the trace sees: a refused
/// trace leaves the module unchanged.
///
/// A jump inside a nested loop is left alone, because its `break` would
/// target the inner loop. A nested block that defines the same label shadows
/// the outer one for every jump inside it, so such a block is skipped too.
fn rewrite_loop_exit_gotos(block: &mut Block, label: &str) {
    if defines_label(block, label) {
        return;
    }
    for st in &mut block.stmts {
        if let StmtKind::Goto(name) = &st.kind {
            if name.as_str() == label {
                st.kind = StmtKind::Break;
                continue;
            }
        }
        match &mut st.kind {
            StmtKind::Do(inner) => rewrite_loop_exit_gotos(inner, label),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, branch) in branches {
                    rewrite_loop_exit_gotos(branch, label);
                }
                if let Some(otherwise) = else_block {
                    rewrite_loop_exit_gotos(otherwise, label);
                }
            }
            _ => {}
        }
    }
}

/// Whether this block or any block it contains defines the given label.
fn defines_label(block: &Block, label: &str) -> bool {
    block.stmts.iter().any(|st| match &st.kind {
        StmtKind::Label(name) => name.as_str() == label,
        StmtKind::Do(inner) => defines_label(inner, label),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches
                .iter()
                .any(|(_, branch)| defines_label(branch, label))
                || else_block
                    .as_ref()
                    .is_some_and(|otherwise| defines_label(otherwise, label))
        }
        StmtKind::While { body, .. }
        | StmtKind::Repeat { body, .. }
        | StmtKind::NumericFor { body, .. }
        | StmtKind::GenericFor { body, .. } => defines_label(body, label),
        _ => false,
    })
}

fn contains_label_or_goto(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if matches!(st.kind, StmtKind::Goto(_) | StmtKind::Label(_)) {
                found = true;
            }
        }
    });
    found
}

/// The trailing loop guard of a `while true` dispatcher:
/// `if <state test> then break end`.
fn trailing_guard(body: &Block) -> Option<(VarId, ExitWhen)> {
    let last = body.stmts.last()?;
    let StmtKind::If { branches, else_block } = &last.kind else {
        return None;
    };
    if else_block.is_some() || branches.len() != 1 {
        return None;
    }
    let (cond, block) = &branches[0];
    if block.stmts.len() != 1 || !matches!(block.stmts[0].kind, StmtKind::Break) {
        return None;
    }
    // A break guard exits when the condition is true, which is the same
    // reading as a repeat-until condition.
    parse_exit(cond, false)
}

/// A dispatcher loop whose exit test is the first statement of its body:
/// `while true do if state == 0 then break end <dispatch> end`.
///
/// The test runs before the dispatch on every iteration, which is the same
/// order as a `while state ~= 0` header, so the guard carries the loop exit and
/// the rest of the body is the dispatch region. A guard anywhere but first, or
/// one with an else branch, still needs the dispatch to run first and is left
/// with the trailing-guard reader.
fn leading_guard(body: &Block) -> Option<(VarId, ExitWhen, Block)> {
    let first = body.stmts.first()?;
    if !is_guard_statement(first) {
        return None;
    }
    let StmtKind::If { branches, .. } = &first.kind else {
        return None;
    };
    let (pc, test) = parse_exit(&branches[0].0, false)?;
    let rest = Block::new(body.stmts[1..].to_vec());
    Some((pc, test, rest))
}

fn is_guard_statement(st: &Statement) -> bool {
    let StmtKind::If { branches, else_block } = &st.kind else {
        return false;
    };
    else_block.is_none()
        && branches.len() == 1
        && branches[0].1.stmts.len() == 1
        && matches!(branches[0].1.stmts[0].kind, StmtKind::Break)
}

fn count_var_uses(b: &Block, var: VarId) -> u32 {
    let mut count = 0u32;
    baka_analysis::walk::each_block_expr(b, &mut |e| {
        if matches!(e, Expr::Var(v) if *v == var) {
            count += 1;
        }
    });
    count
}

fn block_writes_table(b: &Block, table: VarId) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(b, &mut |block| {
        for s in &block.stmts {
            if stmt_writes_table(s, table) {
                found = true;
            }
        }
    });
    found
}

/// A literal cell of a fresh local state table.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Cell {
    table: VarId,
    key: CellKey,
}

/// The key of a literal cell. Boolean and nil keys never appear in the
/// dispatchers this pass recovers, so they are refused instead of guessed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CellKey {
    Int(i64),
    Str(Vec<u8>),
}

/// Convert a literal to a dispatcher state. Numeric keys go through the exact
/// integer conversion, so 2^63 does not collapse onto a different state.
fn state_of_literal(lit: Literal) -> Option<State> {
    Some(match lit {
        Literal::Nil => State::Nil,
        Literal::Int(n) => State::Int(n),
        Literal::Num(n) => State::Int(baka_ir::num::float_to_int(n)?),
        Literal::Str(s) => State::Str(s),
        Literal::Bool(b) => State::Bool(b),
    })
}

fn cell_key(e: &Expr) -> Option<CellKey> {
    match state_of_literal(literal_value(e)?)? {
        State::Int(n) => Some(CellKey::Int(n)),
        State::Str(s) => Some(CellKey::Str(s)),
        _ => None,
    }
}

/// A literal table cell read, table[key], with both parts proved literal.
fn cell_expr(e: &Expr) -> Option<(VarId, CellKey)> {
    let Expr::Index(obj, key) = e else {
        return None;
    };
    let Expr::Var(table) = obj.as_ref() else {
        return None;
    };
    Some((*table, cell_key(key)?))
}

/// Count reads of every variable in a block, including nested blocks. Writes
/// to plain variables are not reads, but the receiver and key of an indexed
/// assignment are (they are evaluated), which is exactly what the state cells
/// need to account for.
fn count_reads_block(block: &Block, out: &mut BTreeMap<VarId, u32>) {
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if let Expr::Var(v) = e {
            *out.entry(*v).or_default() += 1;
        }
    });
}

fn state_update(st: &Statement) -> Option<(&[Place], &[Expr])> {
    match &st.kind {
        StmtKind::Assign { targets, values } => Some((targets, values)),
        _ => None,
    }
}

/// Split a statement that ends in a state assignment from the statements that
/// must survive around it.
///
/// Dead-branch elimination can wrap a single assignment in a do ... end
/// block; the wrapper is semantically transparent. The residual keeps those
/// statements so removing the assignment never removes a side effect.
fn split_state_update(st: &Statement) -> Option<(Option<Statement>, Vec<Place>, Vec<Expr>)> {
    match &st.kind {
        StmtKind::Assign { targets, values } => Some((None, targets.clone(), values.clone())),
        StmtKind::Do(block) => {
            let last = block.stmts.last()?;
            let (inner_residual, targets, values) = split_state_update(last)?;
            let mut rest: Vec<Statement> = block.stmts[..block.stmts.len() - 1].to_vec();
            if let Some(residual) = inner_residual {
                rest.push(residual);
            }
            // Lifting the assignment out of the wrapper also lifts the value
            // the trace consumes, but a local declared before it stays visible
            // inside this block only. The callers refuse a consumed update that
            // reads such a local (`split_escapes_wrapper`); a surviving target
            // is appended back into this block instead.
            let residual = if rest.is_empty() {
                None
            } else {
                Some(Statement::new(StmtKind::Do(Block::new(rest)), st.span))
            };
            Some((residual, targets, values))
        }
        // A condition that constant propagation already proved literal leaves
        // one branch. Only the taken branch can execute, so it is safe to look
        // through the if.
        StmtKind::If { branches, else_block } if branches.len() == 1 => {
            let literal = literal_value(&branches[0].0)?;
            let chosen = if literal.truthy() {
                &branches[0].1
            } else {
                else_block.as_ref()?
            };
            if chosen.stmts.len() != 1 {
                return None;
            }
            split_state_update(&chosen.stmts[0])
        }
        _ => None,
    }
}

/// A next-state expression that only reads the state itself. When another
/// target survives the split, the remaining assignment runs before the trace
/// resolves the update, so the update may not observe anything that
/// assignment could change: a table cell the target writes, a local it
/// reassigns, a call it makes. Literals, the traced state and the state
/// snapshot are safe, and a closed operator over them cannot fail.
fn state_value_is_closed(e: &Expr, source: StateSource) -> bool {
    match e {
        Expr::Const(_) => true,
        Expr::Var(v) => match source {
            StateSource::Var(pc) => *v == pc,
            StateSource::Cell(_, snapshot) => Some(*v) == snapshot,
        },
        Expr::Unary { operand, .. } => state_value_is_closed(operand, source),
        Expr::Binary { lhs, rhs, .. } => {
            state_value_is_closed(lhs, source) && state_value_is_closed(rhs, source)
        }
        _ => false,
    }
}

/// Whether the split would move a value or a surviving target out of the
/// scope that declares it.
///
/// `split_state_update` may look through a `do ... end` wrapper, but the trace
/// prints the consumed update after that wrapper and appends the surviving
/// assignment to the wrapper's own block. A local declared anywhere in the
/// wrapper is out of scope for the consumed update. A local declared in a
/// nested block of the wrapper is also out of scope for the appended
/// assignment, where reading it would fall back to a global and writing it
/// would create one; a local declared in the wrapper's top-level block is
/// still visible.
fn split_escapes_wrapper(
    residual: &Option<Statement>,
    next: &Expr,
    rest: &Option<(Vec<Place>, Vec<Expr>)>,
) -> bool {
    let Some(Statement {
        kind: StmtKind::Do(block),
        ..
    }) = residual
    else {
        return false;
    };
    let mut declared: BTreeSet<VarId> = BTreeSet::new();
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Local { vars, .. } = &st.kind {
                declared.extend(vars.iter().copied());
            }
        }
    });
    if declared.is_empty() {
        return false;
    }
    // A local declared directly in the wrapper's block is visible where the
    // surviving assignment is appended; one declared in a nested block is not.
    let mut top: BTreeSet<VarId> = BTreeSet::new();
    for st in &block.stmts {
        if let StmtKind::Local { vars, .. } = &st.kind {
            top.extend(vars.iter().copied());
        }
    }
    let nested: BTreeSet<VarId> = declared.difference(&top).copied().collect();
    let mut reads: BTreeSet<VarId> = BTreeSet::new();
    value_vars(next, &mut reads);
    if reads.iter().any(|v| declared.contains(v)) {
        return true;
    }
    let Some((targets, values)) = rest else {
        return false;
    };
    let probe = Statement::new(
        StmtKind::Assign {
            targets: targets.clone(),
            values: values.clone(),
        },
        Span::default(),
    );
    let mut rest_reads: BTreeSet<VarId> = BTreeSet::new();
    stmt_value_vars(&probe, &mut rest_reads);
    if rest_reads.iter().any(|v| nested.contains(v)) {
        return true;
    }
    targets
        .iter()
        .any(|target| matches!(target, Place::Var(v) if nested.contains(v)))
}

/// Split a multiple assignment that writes the dispatcher state into the
/// next-state expression the trace consumes and the assignment the remaining
/// targets still need.
///
/// `s, x = next, value` evaluates every value first and assigns each target
/// once, so removing the state target leaves `x = value` unchanged. A read of
/// the state in that remainder is replaced with the visit's literal before the
/// arm is emitted. A target with no value is nil; an extra value is refused
/// because dropping it could skip a call the original evaluated, two targets
/// that both write the state are ambiguous, and an update that reads anything
/// but the state is refused when another target survives because it would be
/// resolved after that assignment.
///
/// A value list ending in a call, method call or vararg expands into every
/// target past the explicit values, so a state that is one of those extra
/// results is unknown and cannot be consumed. When the state has an explicit
/// value before the expanding tail, removing it keeps the tail in the last
/// position and every remaining target still receives the same result; adding
/// the nil padding would instead truncate the call to one value.
fn split_state_assign(
    targets: Vec<Place>,
    values: Vec<Expr>,
    source: StateSource,
) -> Option<(Expr, Option<(Vec<Place>, Vec<Expr>)>)> {
    if values.len() > targets.len() {
        return None;
    }
    let mut state_index: Option<usize> = None;
    for (index, target) in targets.iter().enumerate() {
        if place_writes_state(target, source) {
            if state_index.is_some() {
                return None;
            }
            state_index = Some(index);
        }
    }
    let index = state_index?;
    let expands = matches!(
        values.last(),
        Some(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)
    );
    // The state is an extra result of the tail, or it is the tail itself while
    // later targets consume more of its results: either way the remaining
    // targets would lose the values the call produced for them.
    if expands && (index >= values.len() || (index + 1 == values.len() && index + 1 < targets.len()))
    {
        return None;
    }
    let next = values.get(index).cloned().unwrap_or_else(Expr::nil);
    let mut rest_targets = targets;
    let mut rest_values = values;
    rest_targets.remove(index);
    if index < rest_values.len() {
        rest_values.remove(index);
    }
    // An expanding tail still fills the remaining targets; padding it would
    // turn the last expression into one that is no longer in tail position.
    if !expands {
        while rest_values.len() < rest_targets.len() {
            rest_values.push(Expr::nil());
        }
    }
    let rest = if rest_targets.is_empty() {
        None
    } else {
        Some((rest_targets, rest_values))
    };
    if let Some((targets, _)) = &rest {
        if !state_value_is_closed(&next, source) {
            return None;
        }
        // A cell dispatcher declares its snapshot local in the loop body and
        // drops the declaration with the loop. A surviving target that writes
        // that local would be emitted without its declaration, so the loop is
        // kept instead.
        if let StateSource::Cell(_, Some(snapshot)) = source {
            if targets
                .iter()
                .any(|target| matches!(target, Place::Var(v) if *v == snapshot))
            {
                return None;
            }
        }
    }
    Some((next, rest))
}

/// Replace reads of the dispatcher state in an expression with the state value
/// this iteration is known to hold. Every pure, closed operator is substituted
/// and the exact constant evaluator decides the result, so bitwise, logical
/// and comparison updates are folded with the same proof as arithmetic ones.
/// Calls, indexing, table construction and any other free variable are refused.
fn substitute_state(e: &Expr, pc: VarId, current: &State) -> Option<Expr> {
    match e {
        Expr::Var(v) if *v == pc => Some(Expr::Const(current.literal())),
        Expr::Const(lit) => Some(Expr::Const(lit.clone())),
        Expr::Binary { op, lhs, rhs } => Some(Expr::Binary {
            op: *op,
            lhs: Box::new(substitute_state(lhs, pc, current)?),
            rhs: Box::new(substitute_state(rhs, pc, current)?),
        }),
        Expr::Unary { op, operand } => Some(Expr::Unary {
            op: *op,
            operand: Box::new(substitute_state(operand, pc, current)?),
        }),
        Expr::Truncate(inner) => Some(Expr::Truncate(Box::new(substitute_state(inner, pc, current)?))),
        Expr::TypeAssert(inner, ty) => Some(Expr::TypeAssert(
            Box::new(substitute_state(inner, pc, current)?),
            ty.clone(),
        )),
        _ => None,
    }
}

/// Replace every read of the dispatcher state inside a recovered block with
/// the value known at this visit. A recovered block never writes the state
/// (that is refused when the block is collected), so the replacement is exact
/// and lets a handler use the state as a table key or a value without keeping
/// the dispatcher loop alive.
fn substitute_state_reads(block: &mut Block, pc: VarId, state: &State) {
    let known = Expr::Const(state.literal());
    for st in &mut block.stmts {
        baka_analysis::walk::each_stmt_expr_mut(st, &mut |e| {
            if matches!(e, Expr::Var(v) if *v == pc) {
                *e = known.clone();
            }
        });
    }
}

/// Replace every read of the dispatcher cell and of its snapshot with the
/// value known at this visit. A recovered block never writes either (that is
/// refused when the block is collected), so the replacement is exact.
fn substitute_cell_reads(
    block: &mut Block,
    cell: &Cell,
    snapshot: Option<VarId>,
    state: &State,
) {
    let known = Expr::Const(state.literal());
    for st in &mut block.stmts {
        baka_analysis::walk::each_stmt_expr_mut(st, &mut |e| {
            if cell_expr(e) == Some((cell.table, cell.key.clone())) {
                *e = known.clone();
            } else if let Expr::Var(v) = e {
                if Some(*v) == snapshot {
                    *e = known.clone();
                }
            }
        });
    }
}

/// The next state of a scalar dispatcher: a literal, an arithmetic update on
/// the current state, or a lookup in a literal transition table.
fn next_state(
    e: &Expr,
    pc: VarId,
    current: &State,
    trans: Option<(VarId, &BTreeMap<State, State>)>,
    transition_fns: &TransitionFns,
) -> Option<State> {
    if let Some((table, cells)) = trans {
        if let Expr::Index(obj, key) = e {
            if matches!(obj.as_ref(), Expr::Var(t) if *t == table) {
                let key = match key.as_ref() {
                    Expr::Var(v) if *v == pc => current.clone(),
                    other => state_key(other)?,
                };
                return Some(cells.get(&key).cloned().unwrap_or(State::Nil));
            }
        }
    }
    // A transition routed through a pure literal-match helper: the current state
    // is known, so the helper's answer is a fact for this trace step.
    if let Expr::Call { func, args } = e {
        if let Expr::Var(callee) = func.as_ref() {
            if let Some(helper) = transition_fns.get(callee) {
                if !matches!(helper, TransitionFn::Table { .. })
                    && args.len() == 1
                    && matches!(&args[0], Expr::Var(v) if *v == pc)
                {
                    return helper.apply(current);
                }
            }
        }
        // A pure helper stored in a literal table and called with the state:
        // `state = step[state](state)`. The table is fresh, single-use and
        // never written, so the entry and its answer are facts as well.
        if let Expr::Index(obj, key) = func.as_ref() {
            if let Expr::Var(table) = obj.as_ref() {
                if let Some(TransitionFn::Table { entries }) = transition_fns.get(table) {
                    if args.len() == 1 && matches!(&args[0], Expr::Var(v) if *v == pc) {
                        let index = match key.as_ref() {
                            Expr::Var(v) if *v == pc => current.clone(),
                            other => state_key(other)?,
                        };
                        return entries.get(&index)?.apply(current);
                    }
                }
            }
        }
    }
    let folded = crate::const_eval::eval(&substitute_state(e, pc, current)?)?;
    state_of_literal(folded)
}

/// Replace reads of a table cell or of its per-iteration snapshot with the
/// known state, so a closed cell update can be folded exactly. Operators are
/// substituted uniformly and the constant evaluator rejects anything it cannot
/// prove.
fn substitute_cell_state(
    e: &Expr,
    cell: &Cell,
    snapshot: Option<VarId>,
    current: &State,
) -> Option<Expr> {
    if cell_expr(e) == Some((cell.table, cell.key.clone())) {
        return Some(Expr::Const(current.literal()));
    }
    match e {
        Expr::Var(v) if Some(*v) == snapshot => Some(Expr::Const(current.literal())),
        Expr::Const(lit) => Some(Expr::Const(lit.clone())),
        Expr::Binary { op, lhs, rhs } => Some(Expr::Binary {
            op: *op,
            lhs: Box::new(substitute_cell_state(lhs, cell, snapshot, current)?),
            rhs: Box::new(substitute_cell_state(rhs, cell, snapshot, current)?),
        }),
        Expr::Unary { op, operand } => Some(Expr::Unary {
            op: *op,
            operand: Box::new(substitute_cell_state(operand, cell, snapshot, current)?),
        }),
        Expr::Truncate(inner) => {
            Some(Expr::Truncate(Box::new(substitute_cell_state(inner, cell, snapshot, current)?)))
        }
        Expr::TypeAssert(inner, ty) => Some(Expr::TypeAssert(
            Box::new(substitute_cell_state(inner, cell, snapshot, current)?),
            ty.clone(),
        )),
        _ => None,
    }
}

fn next_cell_state(
    e: &Expr,
    cell: &Cell,
    snapshot: Option<VarId>,
    current: &State,
) -> Option<State> {
    let folded = crate::const_eval::eval(&substitute_cell_state(e, cell, snapshot, current)?)?;
    state_of_literal(folded)
}

/// The cell whose value drives a dispatch loop, plus the variable that the
/// branch conditions read (the snapshot local, or the table variable itself
/// when the cell is tested directly).
fn cell_candidate(
    body: &Block,
    pending: &BTreeMap<Cell, State>,
    captured: &BTreeSet<VarId>,
) -> Option<(Cell, VarId, State)> {
    if let Some(Statement {
        kind: StmtKind::Local { vars, values },
        ..
    }) = body.stmts.first()
    {
        if vars.len() == 1 && values.len() == 1 {
            if let Some((table, key)) = cell_expr(&values[0]) {
                let cell = Cell { table, key };
                // The snapshot local is dropped with the loop body, so a
                // closure that captures it would lose its cell.
                if !captured.contains(&table) && !captured.contains(&vars[0]) {
                    if let Some(initial) = pending.get(&cell) {
                        return Some((cell, vars[0], initial.clone()));
                    }
                }
            }
        }
    }
    let StmtKind::If { branches, .. } = &body.stmts.first()?.kind else {
        return None;
    };
    // Any comparison of a cell with a literal is a state test: the equality
    // chain and the binary-search range tree both start like this. The literal
    // side is required so a condition on unrelated data cannot name the cell.
    for (cond, _) in branches {
        let Expr::Binary { op, lhs, rhs } = cond else {
            continue;
        };
        if !matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        ) {
            continue;
        }
        for (candidate, other) in [(lhs.as_ref(), rhs.as_ref()), (rhs.as_ref(), lhs.as_ref())] {
            if state_key(other).is_none() {
                continue;
            }
            if let Some((table, key)) = cell_expr(candidate) {
                let cell = Cell { table, key };
                if !captured.contains(&table) {
                    if let Some(initial) = pending.get(&cell) {
                        return Some((cell, table, initial.clone()));
                    }
                }
            }
        }
    }
    None
}

/// Whether a cell is read after the loop. The cell stores no observable value
/// outside the loop when every mention of the table is inside the body; in
/// that case the recovered block can drop the final store.
fn cell_is_observed_outside(body: &Block, cell: &Cell, reads: &BTreeMap<VarId, u32>) -> bool {
    let mut body_reads: BTreeMap<VarId, u32> = BTreeMap::new();
    count_reads_block(body, &mut body_reads);
    reads.get(&cell.table).copied().unwrap_or(0)
        > body_reads.get(&cell.table).copied().unwrap_or(0)
}

/// Whether a scalar state is read after the loop, counting the loop condition
/// as part of the recovered dispatcher.
fn state_is_observed_outside(
    body: &Block,
    pc: VarId,
    reads: &BTreeMap<VarId, u32>,
    shape: &Shape,
) -> bool {
    let mut body_reads: BTreeMap<VarId, u32> = BTreeMap::new();
    count_reads_block(body, &mut body_reads);
    reads.get(&pc).copied().unwrap_or(0)
        > body_reads.get(&pc).copied().unwrap_or(0) + shape.extra_reads()
}

/// Whether a recovered block already ends in a return. A store after it would
/// be unreachable, and Lua requires a return to be the last statement of its
/// block.
fn block_ends_in_return(block: &Block) -> bool {
    matches!(
        block.stmts.last().map(|st| &st.kind),
        Some(StmtKind::Return { .. })
    )
}

fn final_var_store(pc: VarId, state: &State, span: Span) -> Statement {
    Statement::new(
        StmtKind::Assign {
            targets: vec![Place::Var(pc)],
            values: vec![Expr::Const(state.literal())],
        },
        span,
    )
}

fn effect_cell_store(cell: &Cell, call: Expr) -> Statement {
    Statement::new(
        StmtKind::Assign {
            targets: vec![cell_place(cell)],
            values: vec![call],
        },
        Span::default(),
    )
}

fn cell_place(cell: &Cell) -> Place {
    let key = match &cell.key {
        CellKey::Int(n) => Literal::Int(*n),
        CellKey::Str(s) => Literal::Str(s.clone()),
    };
    Place::Index {
        obj: Expr::Var(cell.table),
        key: Expr::Const(key),
    }
}

fn final_cell_store(cell: &Cell, state: &State, span: Span) -> Statement {
    Statement::new(
        StmtKind::Assign {
            targets: vec![cell_place(cell)],
            values: vec![Expr::Const(state.literal())],
        },
        span,
    )
}

/// A fresh local literal table, with every cell value proved literal.
fn init_cells(st: &Statement) -> Option<(VarId, Vec<(CellKey, State)>)> {
    let StmtKind::Local { vars, values } = &st.kind else {
        return None;
    };
    if vars.len() != 1 || values.len() != 1 {
        return None;
    }
    let Expr::Table(entries) = &values[0] else {
        return None;
    };
    let mut cells = Vec::new();
    let mut index = 0i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Value(value) => {
                index += 1;
                (CellKey::Int(index), value)
            }
            TableEntry::Named { name, value } => (CellKey::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => (cell_key(key)?, value),
        };
        cells.push((key, state_key(value)?));
    }
    if cells.is_empty() {
        None
    } else {
        Some((vars[0], cells))
    }
}

/// A literal store into a known state cell, which can reset a shared table
/// between two dispatchers.
fn init_cell_store(st: &Statement) -> Option<(Cell, State)> {
    let StmtKind::Assign { targets, values } = &st.kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    let Place::Index { obj, key } = &targets[0] else {
        return None;
    };
    let Expr::Var(table) = obj else {
        return None;
    };
    Some((
        Cell {
            table: *table,
            key: cell_key(key)?,
        },
        state_key(&values[0])?,
    ))
}

/// Every variable the statement reads as a value, including inside nested
/// blocks. The receiver of a cell access (`t[k] = v`, `t[k]`) is not a value:
/// it names the table whose cell is read or written, which the pass tracks
/// separately. Every other mention can hand the table to a callee, an alias or
/// a store that the pass cannot see through.
fn stmt_value_vars(st: &Statement, out: &mut BTreeSet<VarId>) {
    match &st.kind {
        StmtKind::Local { values, .. } => {
            for e in values {
                value_vars(e, out);
            }
        }
        StmtKind::Assign { targets, values } => {
            for target in targets {
                if let Place::Index { obj, key } = target {
                    // `t[k] = v` writes a cell of `t`; only a receiver that is
                    // not the bare table name can pass the table elsewhere.
                    if !matches!(obj, Expr::Var(_)) {
                        value_vars(obj, out);
                    }
                    value_vars(key, out);
                }
            }
            for e in values {
                value_vars(e, out);
            }
        }
        StmtKind::Expr(e) => value_vars(e, out),
        StmtKind::Do(inner) => block_value_vars(inner, out),
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, inner) in branches {
                value_vars(cond, out);
                block_value_vars(inner, out);
            }
            if let Some(inner) = else_block {
                block_value_vars(inner, out);
            }
        }
        StmtKind::While { cond, body } => {
            value_vars(cond, out);
            block_value_vars(body, out);
        }
        StmtKind::Repeat { body, cond } => {
            block_value_vars(body, out);
            value_vars(cond, out);
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            value_vars(start, out);
            value_vars(limit, out);
            if let Some(step) = step {
                value_vars(step, out);
            }
            block_value_vars(body, out);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                value_vars(e, out);
            }
            block_value_vars(body, out);
        }
        StmtKind::Return { values } => {
            for e in values {
                value_vars(e, out);
            }
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn block_value_vars(block: &Block, out: &mut BTreeSet<VarId>) {
    for st in &block.stmts {
        stmt_value_vars(st, out);
    }
}

/// Collect the variables an expression reads as a value.
fn value_vars(e: &Expr, out: &mut BTreeSet<VarId>) {
    match e {
        Expr::Var(v) => {
            out.insert(*v);
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        Expr::Index(obj, key) => {
            if !matches!(obj.as_ref(), Expr::Var(_)) {
                value_vars(obj, out);
            }
            value_vars(key, out);
        }
        Expr::FastPow { base, .. } => value_vars(base, out),
        Expr::Call { func, args } => {
            value_vars(func, out);
            for a in args {
                value_vars(a, out);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            value_vars(obj, out);
            for a in args {
                value_vars(a, out);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => value_vars(v, out),
                    TableEntry::Named { value, .. } => value_vars(value, out),
                    TableEntry::Indexed { key, value } => {
                        value_vars(key, out);
                        value_vars(value, out);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            value_vars(lhs, out);
            value_vars(rhs, out);
        }
        Expr::Unary { operand, .. } => value_vars(operand, out),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => value_vars(inner, out),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            value_vars(cond, out);
            value_vars(then_body, out);
            value_vars(else_body, out);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    value_vars(inner, out);
                }
            }
        }
    }
}

fn contains_kind(block: &Block, pred: impl Fn(&StmtKind) -> bool + Copy) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if pred(&st.kind) {
                found = true;
            }
        }
    });
    found
}

fn contains_goto(block: &Block) -> bool {
    contains_kind(block, |kind| matches!(kind, StmtKind::Goto(_)))
}

fn contains_label(block: &Block) -> bool {
    contains_kind(block, |kind| matches!(kind, StmtKind::Label(_)))
}

/// A `break` or `continue` that would leave the dispatcher loop instead of a
/// loop nested inside the arm.
///
/// A nested loop keeps its own control statements when the arm is copied into
/// the straightened sequence: the `break` binds to that loop before and after
/// the rewrite, so it cannot skip work of the arm. Only a control statement
/// outside every nested loop escapes the removed dispatcher and refuses the
/// arm. A `goto` or a label is refused at any depth because a label can sit
/// outside the nested loop, so the jump can leave the recovered region.
fn contains_escaping_loop_control(block: &Block, nested: bool) -> bool {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Break | StmtKind::Continue => {
                if !nested {
                    return true;
                }
            }
            StmtKind::Goto(_) | StmtKind::Label(_) => return true,
            StmtKind::Do(inner) => {
                if contains_escaping_loop_control(inner, nested) {
                    return true;
                }
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, inner) in branches {
                    if contains_escaping_loop_control(inner, nested) {
                        return true;
                    }
                }
                if let Some(inner) = else_block {
                    if contains_escaping_loop_control(inner, nested) {
                        return true;
                    }
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => {
                if contains_escaping_loop_control(body, true) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// A statement that must not appear next to a consumed state update: local
/// control flow, a jump, or another write to the state.
///
/// A `return` is not in that set. The guarded early exit leaves the same
/// enclosing function it left before the loop was removed, and it runs at the
/// same position in the trace, so the statements after it stay unreachable on
/// that path exactly as they were. Its state reads are substituted with the
/// literal state the visit carried, and a state write is still refused.
fn stmt_unsafe_for_unflatten(st: &Statement, pc: VarId) -> bool {
    let unsafe_control = contains_escaping_loop_control(&Block::new(vec![st.clone()]), false);
    unsafe_control || stmt_writes_var(st, pc)
}

/// A statement that must not appear in an effect helper the tracer models.
///
/// A helper is not emitted: the trace keeps its call and reads the literal it
/// returns to decide the next state. A nested return in one of the helper's
/// other statements can therefore make the real return differ from the literal
/// the trace assumed, so it must stay refused even though a dispatcher arm is
/// allowed to return. A write to the helper's parameter is refused for the same
/// reason.
fn stmt_unsafe_in_effect_helper(st: &Statement, param: VarId) -> bool {
    let nested_return = contains_kind(&Block::new(vec![st.clone()]), |kind| {
        matches!(kind, StmtKind::Return { .. })
    });
    nested_return || stmt_unsafe_for_unflatten(st, param)
}

fn root_var(e: &Expr) -> Option<VarId> {
    match e {
        Expr::Var(v) => Some(*v),
        Expr::Index(obj, _) => root_var(obj),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => root_var(inner),
        _ => None,
    }
}

fn each_assigned_place<'a>(block: &'a Block, f: &mut impl FnMut(&'a Place)) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    f(target);
                }
            }
            StmtKind::Do(inner) => each_assigned_place(inner, f),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    each_assigned_place(inner, f);
                }
                if let Some(inner) = else_block {
                    each_assigned_place(inner, f);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                each_assigned_place(body, f)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                each_assigned_place(body, f)
            }
            _ => {}
        }
    }
}

/// Every table root written by a statement. A write to any cell invalidates
/// every pending literal cell of that table.
fn assigned_table_roots(st: &Statement, out: &mut BTreeSet<VarId>) {
    each_assigned_place(&Block::new(vec![st.clone()]), &mut |place| match place {
        Place::Var(v) => {
            out.insert(*v);
        }
        Place::Index { obj, .. } => {
            if let Some(root) = root_var(obj) {
                out.insert(root);
            }
        }
        Place::Global(_) => {}
    });
}

fn place_writes_table(place: &Place, table: VarId) -> bool {
    match place {
        Place::Var(v) => *v == table,
        Place::Index { obj, .. } => root_var(obj) == Some(table),
        Place::Global(_) => false,
    }
}

fn stmt_writes_table(st: &Statement, table: VarId) -> bool {
    let mut found = false;
    each_assigned_place(&Block::new(vec![st.clone()]), &mut |place| {
        if place_writes_table(place, table) {
            found = true;
        }
    });
    found
}

fn place_writes_cell(place: &Place, cell: &Cell) -> bool {
    match place {
        Place::Var(v) => *v == cell.table,
        Place::Index { obj, key } => {
            root_var(obj) == Some(cell.table) && cell_key(key) == Some(cell.key.clone())
        }
        Place::Global(_) => false,
    }
}

fn stmt_writes_cell(st: &Statement, cell: &Cell) -> bool {
    let mut found = false;
    each_assigned_place(&Block::new(vec![st.clone()]), &mut |place| {
        if place_writes_cell(place, cell) {
            found = true;
        }
    });
    found
}

/// Whether a statement still mentions the state cell, its table or the
/// snapshot local. Every exact state read has been replaced by a literal before
/// this runs, so any remaining mention would observe the stale cell value that
/// the recovered block no longer advances.
fn stmt_reads_cell(st: &Statement, cell: &Cell, snapshot: Option<VarId>) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block_expr(&Block::new(vec![st.clone()]), &mut |e| {
        if let Expr::Var(v) = e {
            if Some(*v) == snapshot || *v == cell.table {
                found = true;
            }
        }
    });
    found
}

/// Mask the receiver of a direct store into the traced state cell so a
/// stale-read scan does not count it.
///
/// The generic walk visits the receiver of an assignment target, so the store a
/// fork emits for an effect helper (state[1] = helper(1)) would look like a
/// mention of the table. Evaluating that receiver only produces the table
/// reference the store writes through; it does not read the cell's value. Only
/// that exact cell store is masked: a write through a dynamic key may alias the
/// cell and stays visible, as do the key and the stored values.
fn mask_state_table_receivers(block: &mut Block, cell: &Cell) {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    if let Place::Index { obj, key } = target {
                        if matches!(obj, Expr::Var(v) if *v == cell.table)
                            && cell_key(key) == Some(cell.key.clone())
                        {
                            *obj = Expr::nil();
                        }
                    }
                }
            }
            StmtKind::Do(inner) => mask_state_table_receivers(inner, cell),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, branch) in branches {
                    mask_state_table_receivers(branch, cell);
                }
                if let Some(otherwise) = else_block {
                    mask_state_table_receivers(otherwise, cell);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                mask_state_table_receivers(body, cell)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                mask_state_table_receivers(body, cell)
            }
            _ => {}
        }
    }
}

/// Whether a traced fork branch still reads the stale state cell after the
/// visit's value was substituted. A direct store through the state table writes
/// the cell the fork target set, so its receiver is exempt; every other mention
/// refuses the branch.
fn branch_reads_stale_cell(branch: &Block, cell: &Cell, snapshot: Option<VarId>) -> bool {
    let mut masked = branch.clone();
    mask_state_table_receivers(&mut masked, cell);
    masked
        .stmts
        .last()
        .is_some_and(|st| stmt_reads_cell(st, cell, snapshot))
}

fn cell_stmt_unsafe(st: &Statement, cell: &Cell, snapshot: Option<VarId>) -> bool {
    // A guarded early `return` is allowed for the same reason as the scalar
    // case: it exits the same enclosing function at the same trace position.
    // Exact reads of the cell or snapshot were replaced with the literal state
    // before this runs; a read that survives substitution is refused by
    // stmt_reads_cell at the call site.
    let unsafe_control = contains_kind(&Block::new(vec![st.clone()]), |kind| {
        matches!(
            kind,
            StmtKind::Break | StmtKind::Continue | StmtKind::Goto(_) | StmtKind::Label(_)
        )
    });
    // A snapshot local is a per-iteration copy of the state cell, so a write to
    // it would invalidate the substituted value. The cell itself is covered by
    // stmt_writes_cell. Reads are allowed and replaced when emitted.
    let snapshot_write = snapshot.is_some_and(|s| stmt_writes_var(st, s));
    unsafe_control || snapshot_write || stmt_writes_cell(st, cell)
}

/// One condition of a dispatch tree: a pure comparison between the dispatcher
/// state and a literal. The state side may be either operand; the operator is
/// normalised so the state is always the left operand.
struct StateTest {
    op: BinOp,
    value: State,
}

impl StateTest {
    /// Evaluate the test against a literal state. Ordering is only defined for
    /// integer states, matching the Lua comparison the condition came from; a
    /// state that does not support the operator refuses the whole trace.
    fn holds(&self, state: &State) -> Option<bool> {
        Some(match self.op {
            BinOp::Eq => *state == self.value,
            BinOp::Ne => *state != self.value,
            BinOp::Lt => state.as_int()? < self.value.as_int()?,
            BinOp::Le => state.as_int()? <= self.value.as_int()?,
            BinOp::Gt => state.as_int()? > self.value.as_int()?,
            BinOp::Ge => state.as_int()? >= self.value.as_int()?,
            _ => return None,
        })
    }
}

/// Where a dispatch test reads its state from: one literal cell of a fresh
/// local table, selected through a snapshot local, or a scalar local.
#[derive(Clone, Copy)]
enum StateSource<'a> {
    Cell(&'a Cell, Option<VarId>),
    Var(VarId),
}

impl StateSource<'_> {
    fn is_state(&self, e: &Expr) -> bool {
        match self {
            StateSource::Cell(cell, snapshot) => match snapshot {
                Some(v) => matches!(e, Expr::Var(candidate) if *candidate == *v),
                None => cell_expr(e) == Some((cell.table, cell.key.clone())),
            },
            StateSource::Var(pc) => matches!(e, Expr::Var(candidate) if *candidate == *pc),
        }
    }
}

/// Parse one condition of a dispatch tree. The state side is the scalar local,
/// the snapshot local or the cell expression; the other side must be a literal,
/// so the test is pure and its value is known whenever the state is.
fn state_test(cond: &Expr, source: StateSource) -> Option<StateTest> {
    let Expr::Binary { op, lhs, rhs } = cond else {
        return None;
    };
    if !matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    ) {
        return None;
    }
    match (source.is_state(lhs), source.is_state(rhs)) {
        (true, false) => Some(StateTest {
            op: *op,
            value: state_key(rhs)?,
        }),
        (false, true) => Some(StateTest {
            op: reverse_cmp(*op)?,
            value: state_key(lhs)?,
        }),
        _ => None,
    }
}

/// Whether a place is the dispatcher state itself.
fn place_writes_state(place: &Place, source: StateSource) -> bool {
    match source {
        StateSource::Cell(cell, _) => place_writes_cell(place, cell),
        StateSource::Var(pc) => matches!(place, Place::Var(v) if *v == pc),
    }
}

/// Whether a statement escapes the recovered region or writes the state behind
/// the trace's back.
fn stmt_unsafe_state(st: &Statement, source: StateSource) -> bool {
    match source {
        StateSource::Cell(cell, snapshot) => cell_stmt_unsafe(st, cell, snapshot),
        StateSource::Var(pc) => stmt_unsafe_for_unflatten(st, pc),
    }
}

/// One side of a nested next-state choice: the effects that run on that side
/// before the nested test, then the state it stores or another choice below
/// it.
struct NextChoice {
    cond: Expr,
    then_effects: Option<Block>,
    else_effects: Option<Block>,
    then_target: Box<NextTarget>,
    else_target: Box<NextTarget>,
}

/// A next state, or a runtime condition that selects between two of them.
enum NextTarget {
    State(Expr),
    Choice(Box<NextChoice>),
}

/// How an emitted leaf leaves the dispatcher.
enum ArmEnd {
    /// The arm stores the next state. A range leaf can be entered with any
    /// state in its interval, so the value is resolved at the visit instead of
    /// once when the tree is parsed.
    Update(Expr),
    /// The arm stores one of two next states selected by a condition. Either
    /// target may be a literal, a pure transition or an effect helper call that
    /// runs inside the selected branch, so the expression is resolved at the
    /// visit instead of once when the arm is parsed. Both paths are traced and
    /// emitted as one branch: they must either rejoin at a common state, which
    /// the trace then continues from once, or both leave the dispatcher at the
    /// same exit state.
    Fork {
        cond: Expr,
        then_effects: Option<Block>,
        else_effects: Option<Block>,
        then_next: Expr,
        else_next: Expr,
    },
    /// A nested `if` chain whose every path stores a next state. Deeper than
    /// a [`ArmEnd::Fork`], so each path is traced and emitted in its own
    /// branch; every path must end the dispatcher instead of re-entering it: a
    /// return, a break, a final state, or a fork that left at its own state.
    Choice(Box<NextChoice>),
    /// One side of a trailing `if` stores the next state while the other
    /// returns from the enclosing function. The return stays on its side of
    /// the branch, at the position the original evaluated it, and the trace
    /// continues on the storing side.
    ReturnFork {
        cond: Expr,
        store_effects: Option<Block>,
        store_next: Expr,
        return_block: Block,
        /// Whether the storing side is the `then` branch.
        store_in_then: bool,
    },
    /// The arm breaks the dispatcher loop.
    Stop,
    /// The arm returns from the enclosing function; the return is emitted.
    Return,
}

/// One arm's transition while following a fork path.
enum PathAction {
    Jump(State),
    /// The arm updates the state through an effect helper. The call keeps its
    /// position inside the branch and the path continues with the literal the
    /// helper returns.
    Emit(Statement, State),
    /// The arm stores one of two next states selected by a condition. A
    /// second fork met while following a path is emitted as a nested branch
    /// instead of refusing the whole dispatcher.
    Fork(ForkAction),
    /// The arm returns from the enclosing function on one side and stores the
    /// next state on the other. The return stays on its side and the path
    /// continues from the stored state, or closes into a lap when that state
    /// is one the path already visited.
    ReturnFork(ReturnForkAction),
    Stop,
    Return,
}

/// A resolved two-way state fork met while following a path.
struct ForkAction {
    cond: Expr,
    then_effects: Option<Block>,
    else_effects: Option<Block>,
    then_state: State,
    else_state: State,
}

/// A resolved return fork met while following a path.
///
/// One side returns from the enclosing function and the other stores a state
/// the trace continues from. The store itself disappears with the flattened
/// tree, like every other state write, and the return stays on its side at the
/// position the original evaluated it.
struct ReturnForkAction {
    cond: Expr,
    store_effects: Option<Block>,
    /// The state the storing side reaches, resolved at the visit.
    next_state: State,
    /// The return side's statements, ending in the return.
    return_block: Block,
    /// Whether the storing side is the `then` branch.
    store_in_then: bool,
}

/// How a traced fork path ends.
#[derive(Clone)]
enum PathEnd {
    /// The path reached a state the other path also reaches. That state's arm
    /// is emitted once after the fork instead of inside either branch.
    Merge(State),
    /// The loop leaves at this state.
    Stop(State),
    /// The enclosing function returns.
    Return,
    /// The path met a nested fork whose sides left the loop at different
    /// states. Each side already wrote its own final state, or the state is
    /// dead after the loop, so the path carries no continuation.
    Split,
}

struct PathTrace {
    stmts: Vec<Statement>,
    /// The states whose arms were emitted, with the statement count before
    /// each arm. A merge truncates the other path at this checkpoint.
    states: Vec<(State, usize)>,
    end: PathEnd,
}

/// Follow one deterministic path from a fork target.
///
/// The path must be acyclic, may only take ordinary state updates or effect
/// helper calls, and stops at the loop exit or at a state in `stop`. A state
/// already emitted by the main trace is a back edge and refuses the fork. A
/// return fork may be met on the way: the return stays on its side and the path
/// continues from the state the other side stores, and a storing side that
/// re-enters a visit the path already made closes the region into a lap whose
/// only exit is that return.
/// A second fork met on the path is traced by [`fork_branch`] and emitted as a
/// nested branch, so a chain of two-way choices is recovered instead of being
/// left behind as a dispatcher. When the enclosing fork may split, a nested
/// fork may split too: its sides then leave the loop at their own states and
/// write the value the enclosing traversal would have carried.
#[allow(clippy::too_many_arguments)]
fn trace_path(
    start: &State,
    stop: &BTreeSet<State>,
    seen: &BTreeSet<State>,
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    split: SplitExit<'_>,
    depth: u32,
    span: Span,
) -> Option<PathTrace> {
    // A trailing guard runs after the update, so a state a path reaches is
    // tested by the guard immediately: an exiting side ends as `Stop`, and a
    // side that continues is dispatched like any other. Only the nesting bound
    // refuses here.
    if depth > 8 {
        return None;
    }
    let mut stmts: Vec<Statement> = Vec::new();
    let mut states: Vec<(State, usize)> = Vec::new();
    // A nested self-cycle may hoist a declaration into this path's statements.
    // The path is emitted inside a branch, so a continuation that merges into
    // the enclosing trace would place the binding out of scope.
    let mut hoisted = false;
    let mut current = start.clone();
    if !shape.supports(&current) {
        return None;
    }
    if shape.exited(&current) {
        return Some(PathTrace {
            stmts,
            states,
            end: PathEnd::Stop(current),
        });
    }
    if seen.contains(&current) {
        return None;
    }
    if stop.contains(&current) {
        return Some(PathTrace {
            stmts,
            states,
            end: PathEnd::Merge(current),
        });
    }
    for _ in 0..64 {
        if states.iter().any(|(state, _)| *state == current) {
            return None;
        }
        let arm_at = stmts.len();
        states.push((current.clone(), arm_at));
        let (block, action) = arm_of(&current)?;
        stmts.extend(block.stmts);
        let next = match action {
            PathAction::Jump(next) => next,
            PathAction::Emit(statement, next) => {
                stmts.push(statement);
                next
            }
            PathAction::Fork(fork) => {
                // A side that stores the state the fork was met in re-enters
                // this same arm, so the arm and the test are the dispatcher's
                // own loop. The normal nested trace would refuse it as a back
                // edge; rebuild it instead.
                if fork.then_state == current || fork.else_state == current {
                    let (next, did_hoist) = nested_self_cycle(
                        &fork, &current, arm_at, &mut stmts, module, captured, prepare, span,
                    )?;
                    hoisted |= did_hoist;
                    next
                } else if let Some(end) = nested_cyclic_fork(
                    &fork,
                    &current,
                    arm_at,
                    &mut stmts,
                    shape,
                    module,
                    captured,
                    &mut *arm_of,
                    prepare,
                    span,
                ) {
                    // The loop and the leaving side are emitted here, so the
                    // path ends where the leaving side ends.
                    return Some(PathTrace {
                        stmts,
                        states,
                        end,
                    });
                } else {
                    let (branch, end) = trace_nested_fork(
                        fork,
                        &current,
                        seen,
                        &states,
                        shape,
                        module,
                        captured,
                        &mut *arm_of,
                        prepare,
                        split,
                        depth,
                        span,
                    )?;
                    stmts.push(branch);
                    match end {
                        ForkEnd::Merge(merge) => {
                            if stop.contains(&merge) {
                                // The merge arm belongs to the other path and
                                // is emitted by the main trace, not this one.
                                // Record only the states this path actually
                                // ran: a marker for an arm that was never
                                // emitted would make the main trace treat the
                                // merge as a back edge. A hoisted binding
                                // would be out of scope there, so refuse.
                                if hoisted {
                                    return None;
                                }
                                return Some(PathTrace {
                                    stmts,
                                    states,
                                    end: PathEnd::Merge(merge),
                                });
                            }
                            merge
                        }
                        ForkEnd::Terminal(final_state) => {
                            return Some(PathTrace {
                                stmts,
                                states,
                                end: PathEnd::Stop(final_state),
                            });
                        }
                        // The nested fork's sides leave the loop at their own
                        // states, so this path ends where the branch ends.
                        ForkEnd::Split => {
                            return Some(PathTrace {
                                stmts,
                                states,
                                end: PathEnd::Split,
                            });
                        }
                    }
                }
            }
            PathAction::ReturnFork(fork) => {
                // The return stays on its side of the branch and the storing
                // side continues the path. The store itself is dropped with the
                // flattened tree, so the branch only keeps the work both sides
                // did before their transition.
                let mut then_body: Vec<Statement> = Vec::new();
                let mut else_body: Vec<Statement> = Vec::new();
                let store_body: Vec<Statement> = fork
                    .store_effects
                    .map(|block| block.stmts)
                    .unwrap_or_default();
                if fork.store_in_then {
                    then_body.extend(store_body);
                    else_body.extend(fork.return_block.stmts);
                } else {
                    then_body.extend(fork.return_block.stmts);
                    else_body.extend(store_body);
                }
                let mut branch = Block::new(vec![build_if(
                    fork.cond,
                    then_body,
                    else_body,
                    span,
                )]);
                if !prepare(&mut branch, &current) {
                    return None;
                }
                stmts.push(branch.stmts.pop()?);
                match states.iter().position(|(state, _)| *state == fork.next_state) {
                    // The storing side re-enters a visit this path already made,
                    // so the region from that visit is one lap and the fork's
                    // return is the only way out. The lap runs the first visit's
                    // statements once, then repeats them: the region moves into
                    // a `while true`, so a declaration it makes is still made once
                    // per lap and nothing has to be hoisted.
                    Some(at) => {
                        // A binding hoisted by an earlier self-cycle would move
                        // into the lap; refuse rather than share it across the
                        // loop.
                        if hoisted {
                            return None;
                        }
                        let region = stmts.split_off(at);
                        stmts.push(Statement::new(
                            StmtKind::While {
                                cond: Expr::Const(Literal::Bool(true)),
                                body: Block::new(region),
                            },
                            span,
                        ));
                        return Some(PathTrace {
                            stmts,
                            states,
                            end: PathEnd::Return,
                        });
                    }
                    None => fork.next_state,
                }
            }

            PathAction::Stop => {
                return Some(PathTrace {
                    stmts,
                    states,
                    end: PathEnd::Stop(current),
                });
            }
            PathAction::Return => {
                return Some(PathTrace {
                    stmts,
                    states,
                    end: PathEnd::Return,
                });
            }
        };
        if !shape.supports(&next) {
            return None;
        }
        if shape.exited(&next) {
            return Some(PathTrace {
                stmts,
                states,
                end: PathEnd::Stop(next),
            });
        }
        if seen.contains(&next) {
            return None;
        }
        if stop.contains(&next) {
            // The continuation is emitted by the enclosing trace, outside the
            // branch this path becomes; a binding hoisted before the loop
            // would not be in scope there.
            if hoisted {
                return None;
            }
            return Some(PathTrace {
                stmts,
                states,
                end: PathEnd::Merge(next),
            });
        }
        current = next;
    }
    None
}

/// Recover a fork met while following a path whose one side stores the state
/// the path is already at.
///
/// The original re-enters this same arm when the test selects the repeating
/// side, so the arm and the test are one loop: the arm's statements run, the
/// condition is tested, and the repeating side's effects run before the next
/// lap. The caller emitted the arm before the fork, so it is moved into the
/// loop body; the first lap then runs it exactly once. With no effects on
/// either side the loop is a `repeat ... until`; an effect stays on its own
/// path inside a `while true`.
///
/// The other side leaves at its target state and the trace continues with that
/// arm after the loop. A top-level declaration in the arm is hoisted before the
/// loop and assigned on every lap, so a binding the visit's prefix declared
/// stays in scope for a later arm. A captured, nested or `_ENV` declaration
/// cannot be shared across the hoist and refuses the rewrite, and a path that
/// merges into the enclosing trace refuses a hoisted arm because the binding
/// would not be in scope there.
#[allow(clippy::too_many_arguments)]
fn nested_self_cycle(
    fork: &ForkAction,
    current: &State,
    arm_at: usize,
    stmts: &mut Vec<Statement>,
    module: &Module,
    captured: &BTreeSet<VarId>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    span: Span,
) -> Option<(State, bool)> {
    let repeats_on_then = match (fork.then_state == *current, fork.else_state == *current) {
        (true, false) => true,
        (false, true) => false,
        // Both sides re-enter, which cannot happen for a resolved fork; keep
        // the refusal in case a caller ever builds one.
        _ => return None,
    };
    // The repeating side is the one that stored `current`; its effects run
    // after the failed test. The other side's effects run after the successful
    // test and before the target arm.
    let (exit_state, exit_effects, repeat_effects) = if repeats_on_then {
        (
            fork.else_state.clone(),
            fork.else_effects.as_ref(),
            fork.then_effects.as_ref(),
        )
    } else {
        (
            fork.then_state.clone(),
            fork.then_effects.as_ref(),
            fork.else_effects.as_ref(),
        )
    };
    let exit_cond = if repeats_on_then {
        Expr::Unary {
            op: UnOp::Not,
            operand: Box::new(fork.cond.clone()),
        }
    } else {
        fork.cond.clone()
    };
    // The arm moves into the loop body, but a dispatcher statement before the
    // tree is shared by every visit: a later arm may still read a binding the
    // prefix declared. Hoist the arm's top-level declarations into the
    // enclosing block and assign them on every lap, so the binding keeps its
    // scope. A captured, nested or `_ENV` declaration cannot be shared that
    // way and refuses.
    let (prologue, _, arm) = hoist_visit(&[], &stmts[arm_at..], module, captured)?;
    let hoisted = !prologue.is_empty();
    let arm = Block::new(arm);
    let loop_stmt = if repeat_effects.is_none() && exit_effects.is_none() {
        Statement::new(
            StmtKind::Repeat {
                body: arm,
                cond: exit_cond,
            },
            span,
        )
    } else {
        let mut body = arm.stmts;
        let mut exit_body = exit_effects
            .map(|block| block.stmts.clone())
            .unwrap_or_default();
        exit_body.push(Statement::new(StmtKind::Break, span));
        body.push(build_if(exit_cond, exit_body, Vec::new(), span));
        body.extend(
            repeat_effects
                .map(|block| block.stmts.clone())
                .unwrap_or_default(),
        );
        Statement::new(
            StmtKind::While {
                cond: Expr::Const(Literal::Bool(true)),
                body: Block::new(body),
            },
            span,
        )
    };
    // Substitute the state read by the loop test and by both effect blocks
    // with the state this visit carries. Every read was evaluated at this same
    // state, so one substitution covers the first lap and every later one.
    let mut loop_block = Block::new(vec![loop_stmt]);
    if !prepare(&mut loop_block, current) {
        return None;
    }
    stmts.truncate(arm_at);
    stmts.extend(prologue);
    stmts.push(loop_block.stmts.pop()?);
    Some((exit_state, hoisted))
}

/// Trace both sides of a fork met while following a path and build the nested
/// branch. The branch's conditions and effects are substituted with the state
/// the visit carries, exactly like a top-level fork. A split exit is passed
/// through: each nested side writes the value the enclosing branch would have
/// carried, so the outer path ends where the branch ends.
#[allow(clippy::too_many_arguments)]
fn trace_nested_fork(
    fork: ForkAction,
    current: &State,
    seen: &BTreeSet<State>,
    states: &[(State, usize)],
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    split: SplitExit<'_>,
    depth: u32,
    span: Span,
) -> Option<(Statement, ForkEnd)> {
    // A nested path may not re-enter an arm the outer path already emitted:
    // that is a back edge, and repeating the arm would run its effects twice.
    let mut nested_seen = seen.clone();
    nested_seen.extend(states.iter().map(|(state, _)| state.clone()));
    let (branch, end, _emitted) = fork_branch(
        fork.cond,
        fork.then_effects,
        fork.else_effects,
        &fork.then_state,
        &fork.else_state,
        shape,
        module,
        captured,
        &nested_seen,
        span,
        &mut *arm_of,
        prepare,
        split,
        depth + 1,
    )?;
    let mut branch_block = Block::new(vec![branch]);
    if !prepare(&mut branch_block, current) {
        return None;
    }
    Some((branch_block.stmts.pop()?, end))
}

/// Where the trace continues after a fork branch.
enum ForkEnd {
    /// Both paths reach this state.
    Merge(State),
    /// Both paths leave the dispatcher and reach this one final state.
    Terminal(State),
    /// Both paths leave the dispatcher at different states. The branch either
    /// wrote each side's final state into the dispatcher variable or the state
    /// is dead after the loop, so there is no single value to carry on with.
    Split,
}

/// How a two-sided fork writes the state when its sides leave the dispatcher
/// at two different states.
#[derive(Clone, Copy)]
enum SplitExit<'a> {
    /// Each side leaves at its own state and the state is observed after the
    /// loop, so the side writes that state itself.
    Store(&'a dyn Fn(&State) -> Statement),
    /// Each side leaves at its own state and the state is never read after the
    /// loop, so neither side needs a write.
    Dead,
}

/// Trace both paths of a fork and build the branch that selects between them.
#[allow(clippy::too_many_arguments)]
fn fork_branch(
    cond: Expr,
    then_effects: Option<Block>,
    else_effects: Option<Block>,
    then_start: &State,
    else_start: &State,
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    seen: &BTreeSet<State>,
    span: Span,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    split: SplitExit<'_>,
    depth: u32,
) -> Option<(Statement, ForkEnd, Vec<State>)> {
    let then_path = trace_path(
        then_start,
        &BTreeSet::new(),
        seen,
        shape,
        module,
        captured,
        &mut *arm_of,
        prepare,
        split,
        depth + 1,
        span,
    )?;
    let then_states: BTreeSet<State> = then_path
        .states
        .iter()
        .map(|(state, _)| state.clone())
        .collect();
    let else_path = trace_path(
        else_start,
        &then_states,
        seen,
        shape,
        module,
        captured,
        &mut *arm_of,
        prepare,
        split,
        depth + 1,
        span,
    )?;
    let mut emitted: Vec<State> = Vec::new();
    // A split exit writes each side's own final state. The statements are
    // appended after the side's traced statements, before the branch is built.
    // A side that ended in a nested split already wrote its value there, so it
    // contributes nothing here.
    let mut split_store: Option<(Option<Statement>, Option<Statement>)> = None;
    // The else path's end is moved into the match below, so both ends are
    // kept aside for the split check that reads the then path's end too.
    let then_end = then_path.end.clone();
    let else_end = else_path.end.clone();
    let (then_stmts, else_stmts, end) = match else_path.end {
        PathEnd::Merge(merge) => {
            // The first path is traced to its own end, so its continuation
            // past the merge is dropped here and re-emitted by the main trace.
            let (_, checkpoint) = then_path.states.iter().find(|(state, _)| *state == merge)?;
            let mut then_stmts = then_path.stmts;
            then_stmts.truncate(*checkpoint);
            for (state, at) in &then_path.states {
                if at < checkpoint {
                    emitted.push(state.clone());
                }
            }
            for (state, _) in &else_path.states {
                emitted.push(state.clone());
            }
            (then_stmts, else_path.stmts, ForkEnd::Merge(merge))
        }
        PathEnd::Stop(_) | PathEnd::Return | PathEnd::Split => {
            // Both paths leave the dispatcher. Two stop states must agree so
            // the final write-back is the same value on both paths; a path
            // that returns has no final state. When they differ, each side
            // carries its own value instead, provided the caller allows a
            // split exit. A nested split already wrote its own value, so the
            // enclosing fork splits without a statement for that side.
            let end = match (&then_end, &else_end) {
                (PathEnd::Stop(a), PathEnd::Stop(b)) if a == b => ForkEnd::Terminal(a.clone()),
                (PathEnd::Stop(a), PathEnd::Return) => ForkEnd::Terminal(a.clone()),
                (PathEnd::Return, PathEnd::Stop(b)) => ForkEnd::Terminal(b.clone()),
                (PathEnd::Return, PathEnd::Return) => ForkEnd::Terminal(then_start.clone()),
                _ => {
                    // A nested split wrote its own value; only a side that
                    // stops at a literal state still needs a write here.
                    let (then_state, else_state) = match (&then_end, &else_end) {
                        (PathEnd::Stop(a), PathEnd::Stop(b)) => (Some(a), Some(b)),
                        (PathEnd::Stop(a), _) => (Some(a), None),
                        (_, PathEnd::Stop(b)) => (None, Some(b)),
                        _ => (None, None),
                    };
                    split_store = Some(match split {
                        SplitExit::Store(write) => (
                            then_state.map(|state| write(state)),
                            else_state.map(|state| write(state)),
                        ),
                        SplitExit::Dead => (None, None),
                    });
                    ForkEnd::Split
                }
            };
            for (state, _) in &then_path.states {
                emitted.push(state.clone());
            }
            for (state, _) in &else_path.states {
                emitted.push(state.clone());
            }
            (then_path.stmts, else_path.stmts, end)
        }
    };
    let mut then_body: Vec<Statement> = then_effects.map(|block| block.stmts).unwrap_or_default();
    then_body.extend(then_stmts);
    let mut else_body: Vec<Statement> = else_effects.map(|block| block.stmts).unwrap_or_default();
    else_body.extend(else_stmts);
    if let Some((then_store, else_store)) = split_store {
        if let Some(store) = then_store {
            then_body.push(store);
        }
        if let Some(store) = else_store {
            else_body.push(store);
        }
    }
    Some((build_if(cond, then_body, else_body, span), end, emitted))
}

/// Emit one nested state choice as a runtime condition with one branch per
/// leaf. A leaf must leave the enclosing function, leave the loop at its own
/// state, or already have written that state inside a nested split: the
/// recovered branch replaces the loop, so nothing may re-enter it. A leaf that
/// stops is written back through `split` exactly like a fork side.
#[allow(clippy::too_many_arguments)]
fn emit_choice(
    choice: &NextChoice,
    pc: VarId,
    state: &State,
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    seen: &BTreeSet<State>,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    split: SplitExit<'_>,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    span: Span,
    emitted: &mut Vec<State>,
    depth: u32,
) -> Option<Statement> {
    if depth > 8 {
        return None;
    }
    let then_body = emit_choice_side(
        &choice.then_target,
        choice.then_effects.as_ref(),
        pc,
        state,
        shape,
        module,
        captured,
        seen,
        &mut *arm_of,
        prepare,
        split,
        transition_fns,
        effect_fns,
        span,
        &mut *emitted,
        depth,
    )?;
    let else_body = emit_choice_side(
        &choice.else_target,
        choice.else_effects.as_ref(),
        pc,
        state,
        shape,
        module,
        captured,
        seen,
        &mut *arm_of,
        prepare,
        split,
        transition_fns,
        effect_fns,
        span,
        &mut *emitted,
        depth,
    )?;
    Some(build_if(choice.cond.clone(), then_body, else_body, span))
}

/// Emit one side of a [`NextChoice`]: its own effects, then either the path
/// its stored state starts or the nested choice below it.
#[allow(clippy::too_many_arguments)]
fn emit_choice_side(
    target: &NextTarget,
    effects: Option<&Block>,
    pc: VarId,
    state: &State,
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    seen: &BTreeSet<State>,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    split: SplitExit<'_>,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    span: Span,
    emitted: &mut Vec<State>,
    depth: u32,
) -> Option<Vec<Statement>> {
    let mut body = effects
        .map(|block| block.stmts.clone())
        .unwrap_or_default();
    match target {
        NextTarget::State(expr) => {
            let (next, store) = resolve_fork_store(expr, pc, state, transition_fns, effect_fns)?;
            if let Some(store) = store {
                body.push(store);
            }
            let path = trace_path(
                &next,
                &BTreeSet::new(),
                seen,
                shape,
                module,
                captured,
                &mut *arm_of,
                prepare,
                split,
                depth + 1,
                span,
            )?;
            // The recovered branch replaces the loop, so it must not fall
            // back into it. A return, a split that already wrote its value on
            // each nested side and a stop all end the dispatcher; a stop at a
            // state a later read observes is written after the leaf's work, on
            // the leaf that ends there.
            let final_store = match &path.end {
                PathEnd::Return | PathEnd::Split => None,
                PathEnd::Stop(final_state) => match split {
                    SplitExit::Store(write) => Some(write(final_state)),
                    SplitExit::Dead => None,
                },
                PathEnd::Merge(_) => return None,
            };
            for (state, _) in &path.states {
                emitted.push(state.clone());
            }
            body.extend(path.stmts);
            if let Some(store) = final_store {
                body.push(store);
            }
        }
        NextTarget::Choice(nested) => {
            body.push(emit_choice(
                nested,
                pc,
                state,
                shape,
                module,
                captured,
                seen,
                arm_of,
                prepare,
                split,
                transition_fns,
                effect_fns,
                span,
                emitted,
                depth + 1,
            )?);
        }
    }
    Some(body)
}
/// One side of a fork whose cycle comes back to the state the fork was met at.
enum CycleSide {
    /// The side reaches its own fork state again after these statements.
    Back(Vec<Statement>),
    /// The side leaves the dispatcher after these statements. The state the
    /// last visited arm held is what the dispatcher would leave behind.
    Exit {
        stmts: Vec<Statement>,
        final_state: State,
        /// Whether the last visited arm returned from the enclosing function
        /// instead of stopping the dispatcher loop.
        returned: bool,
    },
}

/// Whether a block, or any block nested in it, declares a local.
///
/// The cycle hoist needs this in two places. A repeated top-level declaration
/// is hoisted into the enclosing block, but a declaration in a nested block
/// cannot leave that block, so `hoist_visit` refuses the region rather than
/// widen its scope. After the hoist, a surviving declaration in the visit
/// means the region was refused, so the emitter keeps the loop.
fn declares_a_local(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        found |= b
            .stmts
            .iter()
            .any(|st| matches!(&st.kind, StmtKind::Local { .. }));
    });
    found
}

/// The [`declares_a_local`] check for a bare statement slice.
fn declares_a_local_in(statements: &[Statement]) -> bool {
    declares_a_local(&Block::new(statements.to_vec()))
}

/// Whether a block, or any block nested in it, declares a local that a
/// flattened loop body must not re-declare.
///
/// Two bindings are pinned. A captured local: printed Lua binds a fresh cell
/// every time a `local` runs, while the MIR keeps one cell, so a closure that
/// outlives the lap must not observe the difference. And a `_ENV` local:
/// joining blocks into one loop body widens its scope, so free names of a
/// later arm would resolve through an environment that never covered them.
fn declares_a_pinned_local(
    block: &Block,
    module: &Module,
    captured: &BTreeSet<VarId>,
) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        found |= b.stmts.iter().any(|st| match &st.kind {
            StmtKind::Local { vars, .. } => vars
                .iter()
                .any(|v| captured.contains(v) || module.var(*v).name == "_ENV"),
            _ => false,
        });
    });
    found
}

/// Whether a statement directly contains a block that declares a local.
///
/// The declaration of a local in a nested block cannot leave that block, so a
/// statement that repeats can only keep such a local when its scope is
/// untouched. `hoist_visit` refuses these regions instead of widening a
/// binding's scope.
fn nested_statement_declares_a_local(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Do(b) => declares_a_local(b),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches.iter().any(|(_, b)| declares_a_local(b))
                || else_block.as_ref().is_some_and(declares_a_local)
        }
        StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => declares_a_local(body),
        StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
            declares_a_local(body)
        }
        _ => false,
    }
}

/// Rewrite a repeated region's top-level `local` declarations into stores to
/// the bindings hoisted before the first copy, and collect those bindings.
fn collect_hoisted_region(
    statements: &[Statement],
    vars: &mut Vec<VarId>,
    module: &Module,
    captured: &BTreeSet<VarId>,
) -> Option<Vec<Statement>> {
    let mut out = Vec::with_capacity(statements.len());
    for st in statements {
        match &st.kind {
            StmtKind::Local { vars: declared, .. } => {
                for v in declared {
                    if captured.contains(v) || module.var(*v).name == "_ENV" {
                        return None;
                    }
                }
                vars.extend(declared.iter().copied());
                out.push(st.clone());
            }
            _ => {
                if nested_statement_declares_a_local(st) {
                    return None;
                }
                out.push(st.clone());
            }
        }
    }
    Some(out)
}

/// Turn every top-level declaration of a region into an assignment.
fn rewrite_region_declarations(statements: &[Statement]) -> Vec<Statement> {
    statements
        .iter()
        .map(|st| match &st.kind {
            StmtKind::Local { vars, values } => Statement::new(
                StmtKind::Assign {
                    targets: vars.iter().map(|v| Place::Var(*v)).collect(),
                    values: if values.is_empty() {
                        // A bare declaration binds nil; an assignment needs an
                        // explicit value to adjust to the same target list.
                        vec![Expr::Const(Literal::Nil)]
                    } else {
                        values.clone()
                    },
                },
                st.span,
            ),
            _ => st.clone(),
        })
        .collect()
}

/// Split the statements a cycle emitter repeats so its locals can be shared
/// across both copies.
///
/// The emitter prints the visit's prefix and body twice: once before the loop
/// and once at the end of every lap. A `local` there would be bound twice, and
/// a read between the copies (the loop test, the fork's effects or the exit)
/// would statically resolve to the first binding, which only the first lap
/// writes. Hoisting the declaration to the enclosing block and turning both
/// copies into assignments keeps one cell, exactly like the MIR.
///
/// Refused when the binding cannot be shared:
/// * a captured local: a closure created on an earlier lap would keep the
///   earlier binding in printed Lua while the MIR keeps one cell;
/// * a local declared in a nested block: its declaration cannot leave that
///   block, and the pass will not widen its scope;
/// * `_ENV`: a local environment redirects every free name in its scope.
fn hoist_visit(
    prefix: &[Statement],
    body: &[Statement],
    module: &Module,
    captured: &BTreeSet<VarId>,
) -> Option<(Vec<Statement>, Vec<Statement>, Vec<Statement>)> {
    let mut vars: Vec<VarId> = Vec::new();
    let prefix = collect_hoisted_region(prefix, &mut vars, module, captured)?;
    let body = collect_hoisted_region(body, &mut vars, module, captured)?;
    let prologue = if vars.is_empty() {
        Vec::new()
    } else {
        let span = prefix
            .first()
            .or_else(|| body.first())
            .map(|st| st.span)
            .unwrap_or_default();
        vec![Statement::new(
            StmtKind::Local {
                vars,
                values: Vec::new(),
            },
            span,
        )]
    };
    Some((
        prologue,
        rewrite_region_declarations(&prefix),
        rewrite_region_declarations(&body),
    ))
}

/// Walk one side of a dispatcher fork without building a branch, stopping at
/// the fork's own state or at a terminal arm.
///
/// This recognises the back edge of a dispatcher that loops until a condition
/// ends it. The cycle is not expanded: the condition stays in the emitted loop,
/// so the number of laps is decided at run time exactly as the original decided
/// it. A side that meets another state fork refuses, because the loop body
/// would then depend on a traced branch rather than a fixed sequence of arms.
fn trace_cycle_side(
    start: &State,
    source: &State,
    shape: &Shape,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    module: &Module,
    captured: &BTreeSet<VarId>,
) -> Option<CycleSide> {
    if start == source {
        return Some(CycleSide::Back(Vec::new()));
    }
    let mut stmts: Vec<Statement> = Vec::new();
    let mut seen: BTreeSet<State> = BTreeSet::new();
    let mut current = start.clone();
    for _ in 0..64 {
        if !shape.supports(&current) {
            return None;
        }
        if shape.exited(&current) {
            return Some(CycleSide::Exit {
                stmts,
                final_state: current,
                returned: false,
            });
        }
        if !seen.insert(current.clone()) {
            // A different state repeats: the side is a cycle of its own, not a
            // path back to this fork.
            return None;
        }
        let (block, action) = arm_of(&current)?;
        // A back-path arm is emitted once per lap, not copied before the loop,
        // so a non-captured declaration keeps its own binding inside the block
        // it was declared in. Only a closure could tell the cell apart.
        if declares_a_pinned_local(&block, module, captured) {
            return None;
        }
        stmts.extend(block.stmts);
        match action {
            PathAction::Jump(next) => {
                if next == *source {
                    return Some(CycleSide::Back(stmts));
                }
                current = next;
            }
            PathAction::Emit(statement, next) => {
                stmts.push(statement);
                if next == *source {
                    return Some(CycleSide::Back(stmts));
                }
                current = next;
            }
            PathAction::Stop => {
                return Some(CycleSide::Exit {
                    stmts,
                    final_state: current,
                    returned: false,
                });
            }
            PathAction::Return => {
                return Some(CycleSide::Exit {
                    stmts,
                    final_state: current,
                    returned: true,
                });
            }
            PathAction::Fork(_) | PathAction::ReturnFork(_) => return None,
        }
    }
    None
}

/// Recover a fork met while following a path when one side runs a fixed chain
/// of arms and re-enters the state the fork was met at.
///
/// Unlike a self-cycle, the repeating side does not store the fork's own state
/// directly: it jumps to another arm whose chain closes back at the fork. The
/// fork condition becomes the loop test, the chain's arms are the body, and the
/// visit's own statements close the lap. The leaving side runs its effects and
/// its terminal arm after the loop, so this path ends there: the trace does not
/// continue from the fork. A chain that meets another fork, or a leaving side
/// that never terminates, refuses and leaves the dispatcher to the caller.
///
/// The visit is printed before the loop and again at the end of every lap, so
/// its top-level declarations are hoisted into one binding; a declaration that
/// cannot be shared that way refuses the rewrite.
#[allow(clippy::too_many_arguments)]
fn nested_cyclic_fork(
    fork: &ForkAction,
    current: &State,
    arm_at: usize,
    stmts: &mut Vec<Statement>,
    shape: &Shape,
    module: &Module,
    captured: &BTreeSet<VarId>,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    span: Span,
) -> Option<PathEnd> {
    // A repeat loop tests after the body, so moving the fork's test into the
    // emitted loop header would test one lap too early.
    if shape.is_repeat() {
        return None;
    }
    // An effect block runs once per lap or once after the loop, so a bare local
    // keeps the scope it was declared in; a captured binding would cross the
    // lap and is refused, exactly as in the top-level cycle.
    if fork
        .then_effects
        .as_ref()
        .is_some_and(|b| declares_a_pinned_local(b, module, captured))
        || fork
            .else_effects
            .as_ref()
            .is_some_and(|b| declares_a_pinned_local(b, module, captured))
    {
        return None;
    }
    let (prologue, visit_prefix, visit_body) =
        hoist_visit(&[], &stmts[arm_at..], module, captured)?;
    if declares_a_local_in(&visit_prefix) || declares_a_local_in(&visit_body) {
        return None;
    }
    let then_side =
        trace_cycle_side(&fork.then_state, current, shape, &mut *arm_of, module, captured)?;
    let else_side =
        trace_cycle_side(&fork.else_state, current, shape, &mut *arm_of, module, captured)?;
    let (loop_cond, loop_effects, loop_stmts, exit_effects, exit_stmts, final_state, returned) =
        match (then_side, else_side) {
            (
                CycleSide::Back(then_stmts),
                CycleSide::Exit {
                    stmts,
                    final_state,
                    returned,
                },
            ) => (
                fork.cond.clone(),
                fork.then_effects.clone(),
                then_stmts,
                fork.else_effects.clone(),
                stmts,
                final_state,
                returned,
            ),
            (
                CycleSide::Exit {
                    stmts,
                    final_state,
                    returned,
                },
                CycleSide::Back(else_stmts),
            ) => (
                Expr::Unary {
                    op: UnOp::Not,
                    operand: Box::new(fork.cond.clone()),
                },
                fork.else_effects.clone(),
                else_stmts,
                fork.then_effects.clone(),
                stmts,
                final_state,
                returned,
            ),
            _ => return None,
        };
    // The pre-loop visit ran before the fork. Every later visit runs it again
    // before the condition, so it closes the loop body.
    let mut body = loop_effects
        .map(|block| block.stmts)
        .unwrap_or_default();
    body.extend(loop_stmts);
    body.extend(visit_prefix.iter().cloned());
    body.extend(visit_body.iter().cloned());
    let mut recovered = vec![Statement::new(
        StmtKind::While {
            cond: loop_cond,
            body: Block::new(body),
        },
        span,
    )];
    let mut exit = exit_effects
        .map(|block| block.stmts)
        .unwrap_or_default();
    exit.extend(exit_stmts);
    recovered.extend(exit);
    let mut probe = Block::new(recovered);
    if !prepare(&mut probe, current) {
        return None;
    }
    // The visit is emitted before the loop as well, so both copies share the
    // hoisted binding.
    stmts.truncate(arm_at);
    stmts.extend(prologue);
    stmts.extend(visit_prefix);
    stmts.extend(visit_body);
    stmts.extend(probe.stmts);
    Some(if returned {
        PathEnd::Return
    } else {
        PathEnd::Stop(final_state)
    })
}

/// Recover a fork whose one side is a back edge to the fork's own state.
///
/// The original dispatcher re-enters the same leaf after every lap, testing
/// the fork condition before the lap runs. That is a plain `while`: the
/// condition stays in the loop header, the repeating side becomes the body,
/// and the leaving side is emitted after the loop. The dispatcher state is not
/// read inside the recovered loop: every read of it was replaced with the
/// literal its visit carried, and a surviving store only writes the visit's
/// own state, so no emitted statement observes the removed variable.
#[allow(clippy::too_many_arguments)]
fn cyclic_fork(
    cond: &Expr,
    then_effects: &Option<Block>,
    else_effects: &Option<Block>,
    then_state: &State,
    else_state: &State,
    source: &State,
    visit_prefix: &[Statement],
    visit_body: &[Statement],
    shape: &Shape,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    module: &Module,
    captured: &BTreeSet<VarId>,
    span: Span,
) -> Option<(Vec<Statement>, State)> {
    // A repeat loop tests after the body, so moving its condition to a while
    // header would test one lap too early. Refuse rather than change order.
    if shape.is_repeat() {
        return None;
    }
    // Callers hoist the visit's top-level declarations before the first copy
    // and rewrite both copies into assignments. A declaration that survives
    // here was refused by `hoist_visit` (a captured, nested or `_ENV`
    // local), so keep the loop rather than print a second binding.
    if declares_a_local_in(visit_prefix) || declares_a_local_in(visit_body) {
        return None;
    }
    // A fork effect block runs once per lap (the repeating side) or once after
    // the loop (the leaving side), so a bare local keeps the scope it was
    // declared in; only a pinned binding has to be refused.
    if then_effects
        .as_ref()
        .is_some_and(|b| declares_a_pinned_local(b, module, captured))
        || else_effects
            .as_ref()
            .is_some_and(|b| declares_a_pinned_local(b, module, captured))
    {
        return None;
    }
    let then_side =
        trace_cycle_side(then_state, source, shape, &mut *arm_of, module, captured)?;
    let else_side =
        trace_cycle_side(else_state, source, shape, &mut *arm_of, module, captured)?;
    let (loop_cond, loop_effects, loop_stmts, exit_effects, exit_stmts, final_state) =
        match (then_side, else_side) {
            (CycleSide::Back(then_stmts), CycleSide::Exit { stmts, final_state, .. }) => (
                cond.clone(),
                then_effects.clone(),
                then_stmts,
                else_effects.clone(),
                stmts,
                final_state,
            ),
            (CycleSide::Exit { stmts, final_state, .. }, CycleSide::Back(else_stmts)) => (
                Expr::Unary {
                    op: UnOp::Not,
                    operand: Box::new(cond.clone()),
                },
                else_effects.clone(),
                else_stmts,
                then_effects.clone(),
                stmts,
                final_state,
            ),
            _ => return None,
        };
    // The first visit's prefix and pre-fork work were emitted before the fork.
    // Every later visit runs them again before the condition, so they close
    // the loop body, right after the back edge.
    let mut body: Vec<Statement> = loop_effects
        .map(|block| block.stmts)
        .unwrap_or_default();
    body.extend(loop_stmts);
    body.extend(visit_prefix.iter().cloned());
    body.extend(visit_body.iter().cloned());
    let mut recovered = vec![Statement::new(
        StmtKind::While {
            cond: loop_cond,
            body: Block::new(body),
        },
        span,
    )];
    let mut exit: Vec<Statement> = exit_effects
        .map(|block| block.stmts)
        .unwrap_or_default();
    exit.extend(exit_stmts);
    recovered.extend(exit);
    Some((recovered, final_state))
}

/// Recover a fork that returns to a state this trace already visited as a loop
/// over the visits in between.
///
/// Unlike a self-cycle, the region is not reprinted: it is moved into the loop
/// body, so a declaration it makes is still made once per lap and no binding
/// has to be hoisted. The leaving side's effects run before the loop exits and
/// the repeating side's effects close the lap; the trace continues from the
/// leaving side's state after the loop.
#[allow(clippy::too_many_arguments)]
fn ancestor_cycle(
    at: usize,
    cond: &Expr,
    then_effects: &Option<Block>,
    else_effects: &Option<Block>,
    then_state: &State,
    else_state: &State,
    target: &State,
    shape: &Shape,
    stmts: &mut Vec<Statement>,
    prepare: &dyn Fn(&mut Block, &State) -> bool,
    source: &State,
    span: Span,
) -> Option<State> {
    // Storing the target state re-enters the dispatcher, which tests it before
    // the next visit. A target the loop already exits at would end the loop
    // instead of repeating it, so the fork is not a cycle.
    if shape.exited(target) {
        return None;
    }
    let repeats_on_then = then_state == target;
    let (exit_state, exit_effects, repeat_effects) = if repeats_on_then {
        (else_state.clone(), else_effects, then_effects)
    } else {
        (then_state.clone(), then_effects, else_effects)
    };
    let exit_cond = if repeats_on_then {
        Expr::Unary {
            op: UnOp::Not,
            operand: Box::new(cond.clone()),
        }
    } else {
        cond.clone()
    };
    let region = stmts.split_off(at);
    let lap = Block::new(region);
    let has_effects = then_effects
        .as_ref()
        .is_some_and(|b| !b.stmts.is_empty())
        || else_effects
            .as_ref()
            .is_some_and(|b| !b.stmts.is_empty());
    let mut body = lap.stmts;
    let loop_stmt = if !has_effects {
        Statement::new(
            StmtKind::Repeat {
                body: Block::new(body),
                cond: exit_cond,
            },
            span,
        )
    } else {
        let mut exit_body: Vec<Statement> = exit_effects
            .as_ref()
            .map(|block| block.stmts.clone())
            .unwrap_or_default();
        exit_body.push(Statement::new(StmtKind::Break, span));
        body.push(Statement::new(
            StmtKind::If {
                branches: vec![(exit_cond, Block::new(exit_body))],
                else_block: repeat_effects.as_ref().map(|block| block.clone()),
            },
            span,
        ));
        Statement::new(
            StmtKind::While {
                cond: Expr::Const(Literal::Bool(true)),
                body: Block::new(body),
            },
            span,
        )
    };
    let mut probe = Block::new(vec![loop_stmt]);
    if !prepare(&mut probe, source) {
        return None;
    }
    stmts.push(probe.stmts.pop()?);
    Some(exit_state)
}

/// Recover a cycle that closes through the storing side of a return fork.
///
/// The original re-enters the same state after that side's path, so one lap is
/// a `while true`: the return stays on its side of the branch, the storing
/// side's path follows the branch, and the visit's own statements close the
/// lap. The loop never falls through, so no state write follows it.
#[allow(clippy::too_many_arguments)]
fn cyclic_return_fork(
    cond: &Expr,
    store_effects: &Option<Block>,
    store: Option<Statement>,
    return_block: &Block,
    store_in_then: bool,
    next_state: &State,
    source: &State,
    visit_prefix: &[Statement],
    visit_body: &[Statement],
    shape: &Shape,
    arm_of: &mut dyn FnMut(&State) -> Option<(Block, PathAction)>,
    module: &Module,
    captured: &BTreeSet<VarId>,
    span: Span,
) -> Option<Vec<Statement>> {
    if shape.is_repeat() {
        return None;
    }
    // Callers hoist the visit's top-level declarations, like `cyclic_fork`.
    if declares_a_local_in(visit_prefix) || declares_a_local_in(visit_body) {
        return None;
    }
    // The branch and the back path run once per lap, so a bare declaration in
    // them keeps its own scope; only a captured binding crosses a lap.
    if store_effects
        .as_ref()
        .is_some_and(|b| declares_a_pinned_local(b, module, captured))
        || declares_a_pinned_local(return_block, module, captured)
    {
        return None;
    }
    let CycleSide::Back(back) =
        trace_cycle_side(next_state, source, shape, arm_of, module, captured)?
    else {
        return None;
    };
    let mut store_body: Vec<Statement> = store_effects
        .clone()
        .map(|block| block.stmts)
        .unwrap_or_default();
    if let Some(store) = store {
        store_body.push(store);
    }
    let (then_body, else_body) = if store_in_then {
        (store_body, return_block.stmts.clone())
    } else {
        (return_block.stmts.clone(), store_body)
    };
    let mut body = vec![build_if(cond.clone(), then_body, else_body, span)];
    body.extend(back);
    body.extend(visit_prefix.iter().cloned());
    body.extend(visit_body.iter().cloned());
    Some(vec![Statement::new(
        StmtKind::While {
            cond: Expr::Const(Literal::Bool(true)),
            body: Block::new(body),
        },
        span,
    )])
}

/// Build the branch that runs one of two effect sequences. An empty branch is
/// dropped and an empty `then` is emitted behind the negated condition, so the
/// condition is still evaluated exactly once and in the original position.
fn build_if(
    cond: Expr,
    then_stmts: Vec<Statement>,
    else_stmts: Vec<Statement>,
    span: Span,
) -> Statement {
    if else_stmts.is_empty() {
        return Statement::new(
            StmtKind::If {
                branches: vec![(cond, Block::new(then_stmts))],
                else_block: None,
            },
            span,
        );
    }
    if then_stmts.is_empty() {
        return Statement::new(
            StmtKind::If {
                branches: vec![(
                    Expr::Unary {
                        op: UnOp::Not,
                        operand: Box::new(cond),
                    },
                    Block::new(else_stmts),
                )],
                else_block: None,
            },
            span,
        );
    }
    Statement::new(
        StmtKind::If {
            branches: vec![(cond, Block::new(then_stmts))],
            else_block: Some(Block::new(else_stmts)),
        },
        span,
    )
}

/// One leaf of a validated dispatch tree.
struct DispatchArm {
    block: Block,
    end: ArmEnd,
}

/// A validated dispatch tree. Every condition is a pure state test, so the
/// conditions are dropped and only the leaf they select is emitted. An
/// `if`/`elseif` equality chain and a binary search over ranges have the same
/// shape here.
enum DispatchNode {
    Arm(usize),
    Test {
        test: StateTest,
        then: Box<DispatchNode>,
        otherwise: Option<Box<DispatchNode>>,
    },
}

/// The leaf a dispatch tree selects for one literal state.
enum Pick {
    Arm(usize),
    /// No test matched and the tree has no default arm.
    Missed,
}

impl DispatchNode {
    /// Walk the tree for a literal state. An unevaluable test refuses the whole
    /// trace: the original would have raised, not followed a recovered path.
    fn pick(&self, state: &State) -> Option<Pick> {
        match self {
            DispatchNode::Arm(index) => Some(Pick::Arm(*index)),
            DispatchNode::Test {
                test,
                then,
                otherwise,
            } => {
                if test.holds(state)? {
                    then.pick(state)
                } else if let Some(other) = otherwise.as_deref() {
                    other.pick(state)
                } else {
                    Some(Pick::Missed)
                }
            }
        }
    }
}

/// Parse an `if` statement as one level of a dispatch tree.
fn dispatch_if(
    stmt: &Statement,
    source: StateSource,
    arms: &mut Vec<DispatchArm>,
    stop_flag: Option<VarId>,
) -> Option<DispatchNode> {
    let StmtKind::If {
        branches,
        else_block,
    } = &stmt.kind
    else {
        return None;
    };
    if branches.is_empty() {
        return None;
    }
    dispatch_chain(branches, else_block.as_ref(), 0, source, arms, stop_flag)
}

fn dispatch_chain(
    branches: &[(Expr, Block)],
    else_block: Option<&Block>,
    index: usize,
    source: StateSource,
    arms: &mut Vec<DispatchArm>,
    stop_flag: Option<VarId>,
) -> Option<DispatchNode> {
    let Some((cond, block)) = branches.get(index) else {
        return dispatch_block(else_block?, source, arms, stop_flag);
    };
    let test = state_test(cond, source)?;
    let then = dispatch_block(block, source, arms, stop_flag)?;
    // `elseif` is a test nested in the previous test's default branch.
    let otherwise = if index + 1 < branches.len() || else_block.is_some() {
        Some(Box::new(dispatch_chain(
            branches,
            else_block,
            index + 1,
            source,
            arms,
            stop_flag,
        )?))
    } else {
        None
    };
    Some(DispatchNode::Test {
        test,
        then: Box::new(then),
        otherwise,
    })
}

/// Parse a branch body: a lone state-testing `if` is the next level of the
/// search, anything else is a leaf.
fn dispatch_block(
    block: &Block,
    source: StateSource,
    arms: &mut Vec<DispatchArm>,
    stop_flag: Option<VarId>,
) -> Option<DispatchNode> {
    if let [stmt] = block.stmts.as_slice() {
        if let StmtKind::If { branches, .. } = &stmt.kind {
            let names_state = branches
                .first()
                .and_then(|entry| state_test(&entry.0, source))
                .is_some();
            if names_state {
                return dispatch_if(stmt, source, arms, stop_flag);
            }
        }
    }
    let arm = dispatch_arm(block, source, stop_flag)?;
    arms.push(arm);
    Some(DispatchNode::Arm(arms.len() - 1))
}

/// The raw next-state expression of one branch of a trailing conditional
/// update, together with the effects that run before it.
struct BranchStore {
    effects: Option<Block>,
    value: Expr,
}

/// Split one branch of a same-state conditional into the statements that run
/// under that branch and the state expression it stores at the end.
///
/// The value is not resolved here. A fork target may be a pure literal, a
/// transition helper or an effect helper call; only the trace knows the state
/// the visit carries, so it resolves the expression when the branch runs.
///
/// The branch may not leave the dispatcher: a break, continue, goto, label or
/// return would end one path while the other continues, which the linear trace
/// cannot place. Nothing else may write the state either, because the store is
/// removed and the trace continues with its value.
fn branch_store(block: &Block, source: StateSource) -> Option<BranchStore> {
    let escapes = contains_kind(block, |kind| {
        matches!(
            kind,
            StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Goto(_)
                | StmtKind::Label(_)
                | StmtKind::Return { .. }
        )
    });
    if escapes {
        return None;
    }
    let mut seq = block.stmts.clone();
    let last = seq.pop()?;
    let span = last.span;
    let (residual, targets, values) = split_state_update(&last)?;
    let (next, rest) = split_state_assign(targets, values, source)?;
    if split_escapes_wrapper(&residual, &next, &rest) {
        return None;
    }
    let mut residual = residual;
    if let Some((targets, values)) = rest {
        let assign = Statement::new(StmtKind::Assign { targets, values }, span);
        match &mut residual {
            Some(Statement {
                kind: StmtKind::Do(block),
                ..
            }) => block.stmts.push(assign),
            Some(_) => return None,
            None => seq.push(assign),
        }
    }
    if let Some(residual) = residual {
        seq.push(residual);
    }
    if seq.iter().any(|st| stmt_unsafe_state(st, source)) {
        return None;
    }
    let effects = if seq.is_empty() {
        None
    } else {
        Some(Block::new(seq))
    };
    Some(BranchStore {
        effects,
        value: next,
    })
}

/// One side of a fork that performs work but stores no state.
///
/// The side leaves the dispatcher at the state the fork was entered with, so
/// the same arm runs again on the next iteration: the fork is a self-cycle
/// whose other target is `current`. The side's effects still run where they
/// ran before, once per lap or once after the loop.
///
/// The block must be call-free. A call could write the state through an
/// upvalue or a debug hook the trace cannot see, and unlike a storing side
/// nothing overwrites that write before the next test. Everything else is
/// checked like [`branch_store`]: no jump out of the dispatcher and no other
/// write to the state.
fn branch_hold(block: &Block, source: StateSource) -> Option<Option<Block>> {
    let escapes = contains_kind(block, |kind| {
        matches!(
            kind,
            StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Goto(_)
                | StmtKind::Label(_)
                | StmtKind::Return { .. }
        )
    });
    if escapes {
        return None;
    }
    let mut calls = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if matches!(e, Expr::Call { .. } | Expr::MethodCall { .. }) {
            calls = true;
        }
    });
    if calls {
        return None;
    }
    if block.stmts.iter().any(|st| stmt_unsafe_state(st, source)) {
        return None;
    }
    Some(if block.stmts.is_empty() {
        None
    } else {
        Some(block.clone())
    })
}

/// The expression that stores the state a branch already holds. A scalar
/// dispatcher re-enters the same local; a cell dispatcher reads the cell again,
/// through the per-iteration snapshot when the arm has one.
fn held_state(source: StateSource) -> Expr {
    match source {
        StateSource::Var(pc) => Expr::Var(pc),
        StateSource::Cell(cell, snapshot) => match snapshot {
            Some(snapshot) => Expr::Var(snapshot),
            None => Expr::Index(
                Box::new(Expr::Var(cell.table)),
                Box::new(Expr::Const(match &cell.key {
                    CellKey::Int(n) => Literal::Int(*n),
                    CellKey::Str(s) => Literal::Str(s.clone()),
                })),
            ),
        },
    }
}

/// The literal next state of one branch, used when every path of the
/// conditional stores the same state.
fn branch_update(block: &Block, source: StateSource) -> Option<(Option<Block>, State)> {
    let store = branch_store(block, source)?;
    let state = state_of_literal(literal_value(&store.value)?)?;
    Some((store.effects, state))
}

/// A trailing two-way `if` whose every path stores the same literal next state.
///
/// The store is the dispatch update, so it is consumed and the trace continues
/// with that state; what remains is a conditional effect evaluated at the same
/// point the original evaluated it. A branch that held nothing but its store is
/// dropped, and when only the `else` branch survives its condition is negated.
/// When both branches held nothing but the store the `if` is refused rather
/// than dropped: its condition may call a function or raise.
fn conditional_update(
    stmt: &Statement,
    source: StateSource,
) -> Option<(Option<Statement>, State)> {
    let StmtKind::If {
        branches,
        else_block,
    } = &stmt.kind
    else {
        return None;
    };
    // A one-test choice. An `elseif` chain would need the same proof at every
    // level; refusing it is always safe and the trace still rejects a fork.
    if branches.len() != 1 {
        return None;
    }
    let else_block = else_block.as_ref()?;
    let (cond, then_block) = &branches[0];
    let (then_effects, then_next) = branch_update(then_block, source)?;
    let (else_effects, else_next) = branch_update(else_block, source)?;
    if then_next != else_next {
        return None;
    }
    let kind = match (then_effects, else_effects) {
        (None, None) => return None,
        (Some(then_effects), None) => StmtKind::If {
            branches: vec![(cond.clone(), then_effects)],
            else_block: None,
        },
        (None, Some(else_effects)) => StmtKind::If {
            branches: vec![(
                Expr::Unary {
                    op: UnOp::Not,
                    operand: Box::new(cond.clone()),
                },
                else_effects,
            )],
            else_block: None,
        },
        (Some(then_effects), Some(else_effects)) => StmtKind::If {
            branches: vec![(cond.clone(), then_effects)],
            else_block: Some(else_effects),
        },
    };
    Some((Some(Statement::new(kind, stmt.span)), then_next))
}

/// A trailing two-way `if` whose paths store different next states.
///
/// The branch effects are kept and the two stores become the fork targets. A
/// branch that held only its store is fine: it is an empty effect block. The
/// targets stay as expressions so the trace can resolve an effect helper call
/// against the state the visit carries; the call then runs inside the branch
/// it belongs to.
///
/// A branch that stores no state at all keeps the state the fork was entered
/// with, so it becomes a self-cycle target instead of refusing the arm. Its
/// effects are the lap of that cycle.
fn conditional_fork(
    stmt: &Statement,
    source: StateSource,
) -> Option<(Expr, Option<Block>, Option<Block>, Expr, Expr)> {
    let StmtKind::If {
        branches,
        else_block,
    } = &stmt.kind
    else {
        return None;
    };
    if branches.len() != 1 {
        return None;
    }
    let else_block = else_block.as_ref()?;
    let (cond, then_block) = &branches[0];
    let then_store = branch_store(then_block, source);
    let else_store = branch_store(else_block, source);
    let (then_effects, then_value, else_effects, else_value) = match (then_store, else_store) {
        (Some(then_store), Some(else_store)) => (
            then_store.effects,
            then_store.value,
            else_store.effects,
            else_store.value,
        ),
        // A side that stores nothing keeps the state the fork was entered
        // with, so the fork re-enters the same arm: a self-cycle whose lap is
        // that side's effects.
        (Some(then_store), None) => (
            then_store.effects,
            then_store.value,
            branch_hold(else_block, source)?,
            held_state(source),
        ),
        (None, Some(else_store)) => (
            branch_hold(then_block, source)?,
            held_state(source),
            else_store.effects,
            else_store.value,
        ),
        (None, None) => return None,
    };
    // Two identical literal targets are a same-state update, which
    // `conditional_update` handles or refuses; a fork must differ. A target
    // that only folds at trace time is compared there instead.
    if let (Some(a), Some(b)) = (literal_value(&then_value), literal_value(&else_value)) {
        if a == b {
            return None;
        }
    }
    Some((
        cond.clone(),
        then_effects,
        else_effects,
        then_value,
        else_value,
    ))
}

/// The next state one branch stores, or a nested runtime choice that selects
/// it.
///
/// A nested `if` must be the branch's last statement, so the statements before
/// it run on that side before the test, exactly where the original ran them.
fn branch_target(block: &Block, source: StateSource) -> Option<(Option<Block>, NextTarget)> {
    if let Some(store) = branch_store(block, source) {
        return Some((store.effects, NextTarget::State(store.value)));
    }
    let (last, effects) = block.stmts.split_last()?;
    let choice = conditional_choice(last, source)?;
    let effects = if effects.is_empty() {
        None
    } else {
        let effects = Block::new(effects.to_vec());
        // The side's own statements run before the nested test, so they may
        // not leave the dispatcher or write the state behind the trace's back.
        if effects.stmts.iter().any(|st| stmt_unsafe_state(st, source)) {
            return None;
        }
        Some(effects)
    };
    Some((effects, NextTarget::Choice(choice)))
}

/// A trailing `if` whose every path stores a next state and whose paths are
/// themselves choices, such as
///
/// ~~~lua
/// if r > 10 then
///   if a > 2 then state = 2 else state = 3 end
/// else
///   state = 4
/// end
/// ~~~
///
/// A two-way choice is handled by [`conditional_fork`], which can rejoin its
/// paths. This deeper form emits one branch per path, so the trace only
/// accepts it when every path ends the dispatcher: a return, a break, a final
/// state, or a fork that left at its own state.
fn conditional_choice(stmt: &Statement, source: StateSource) -> Option<Box<NextChoice>> {
    let StmtKind::If {
        branches,
        else_block,
    } = &stmt.kind
    else {
        return None;
    };
    if branches.is_empty() {
        return None;
    }
    let else_block = else_block.as_ref()?;
    let (else_effects, else_target) = branch_target(else_block, source)?;
    choice_from_branches(branches, else_effects, else_target, source)
}

/// Build one [`NextChoice`] per test of an `if`/`elseif` chain, folding the
/// chain from the first test down to the final `else`.
fn choice_from_branches(
    branches: &[(Expr, Block)],
    else_effects: Option<Block>,
    else_target: NextTarget,
    source: StateSource,
) -> Option<Box<NextChoice>> {
    let ((cond, then_block), rest) = branches.split_first()?;
    let (then_effects, then_target) = branch_target(then_block, source)?;
    // An `elseif` has no statements between the failing test and the next one,
    // so the final `else` side keeps its effects at the innermost level only.
    let (else_effects, else_target) = if rest.is_empty() {
        (else_effects, else_target)
    } else {
        let nested = choice_from_branches(rest, else_effects, else_target, source)?;
        (None, NextTarget::Choice(nested))
    };
    Some(Box::new(NextChoice {
        cond: cond.clone(),
        then_effects,
        else_effects,
        then_target: Box::new(then_target),
        else_target: Box::new(else_target),
    }))
}

/// A trailing assignment of the form `state = <cond> and <a> or <b>`.
///
/// Lua returns `a` only when `cond` is truthy and `a` itself is truthy, so
/// the branch is a faithful replacement only when `a` is a truthy literal.
/// The condition is kept and evaluated in the branch header, exactly where the
/// original evaluated it, so a call in it still runs once.
fn ternary_fork(stmt: &Statement, source: StateSource) -> Option<(Expr, Expr, Expr)> {
    let (residual, targets, values) = split_state_update(stmt)?;
    // A wrapper around the assignment would have to be emitted per branch;
    // until that is modelled, only a plain assignment is accepted.
    if residual.is_some() {
        return None;
    }
    let (next, rest) = split_state_assign(targets, values, source)?;
    // A surviving target evaluates after the condition in the original, so it
    // would have to be duplicated into both branches. Refused for now.
    if rest.is_some() {
        return None;
    }
    // Lua binds `and` tighter than `or`, so the idiom is parsed as
    // `(cond and a) or b`, not `cond and (a or b)`.
    let Expr::Binary {
        op: BinOp::Or,
        lhs,
        rhs: else_value,
    } = &next
    else {
        return None;
    };
    let Expr::Binary {
        op: BinOp::And,
        lhs: cond,
        rhs: then_value,
    } = lhs.as_ref()
    else {
        return None;
    };
    // A truthy `a` makes the expression `cond and a or b` equal to
    // `if cond then a else b`: the `cond` truthy, `a` falsy case of the
    // logical operator cannot happen, so the branch is equivalent.
    if !state_key(then_value)?.truthy() {
        return None;
    }
    Some((
        cond.as_ref().clone(),
        then_value.as_ref().clone(),
        else_value.as_ref().clone(),
    ))
}

/// The block a fork side runs when it leaves the enclosing function.
///
/// The `return` must be the last statement. The effects before it may read the
/// state (the caller replaces those reads with the visit's literal) but may not
/// write it, jump out of the recovered region, or contain another return, which
/// would make the branch's exit depend on a path the trace cannot see.
fn return_branch(block: &Block, source: StateSource) -> Option<Block> {
    let last = block.stmts.last()?;
    if !matches!(last.kind, StmtKind::Return { .. }) {
        return None;
    }
    let effects = &block.stmts[..block.stmts.len() - 1];
    if effects.iter().any(|st| {
        contains_kind(&Block::new(vec![st.clone()]), |kind| {
            matches!(kind, StmtKind::Return { .. })
        })
    }) {
        return None;
    }
    if effects.iter().any(|st| stmt_unsafe_state(st, source)) {
        return None;
    }
    Some(block.clone())
}

/// A trailing `if` whose one side stores the next state and whose other side
/// returns from the enclosing function.
///
/// The return leaves the same function at the same position, so it is emitted
/// on its side of the branch; the trace continues on the storing side.
fn return_fork(
    stmt: &Statement,
    source: StateSource,
) -> Option<(Expr, Option<Block>, Expr, Block, bool)> {
    let StmtKind::If {
        branches,
        else_block,
    } = &stmt.kind
    else {
        return None;
    };
    if branches.len() != 1 {
        return None;
    }
    let else_block = else_block.as_ref()?;
    let (cond, then_block) = &branches[0];
    let then_store = branch_store(then_block, source);
    let else_store = branch_store(else_block, source);
    match (then_store, else_store) {
        (Some(then_store), None) => {
            let returned = return_branch(else_block, source)?;
            Some((
                cond.clone(),
                then_store.effects,
                then_store.value,
                returned,
                true,
            ))
        }
        (None, Some(else_store)) => {
            let returned = return_branch(then_block, source)?;
            Some((
                cond.clone(),
                else_store.effects,
                else_store.value,
                returned,
                false,
            ))
        }
        _ => None,
    }
}

/// Whether a statement stores a falsy constant into the loop's control flag.
///
/// The store is the loop's exit in a two-variable dispatcher: it is the last
/// statement of the arm, so the condition fails before the next iteration and
/// removing the loop leaves nothing else to run.
fn flag_false_statement(st: &Statement, flag: VarId) -> bool {
    let StmtKind::Assign { targets, values } = &st.kind else {
        return false;
    };
    matches!(targets.as_slice(), [Place::Var(v)] if *v == flag)
        && matches!(
            values.as_slice(),
            [Expr::Const(Literal::Bool(false) | Literal::Nil)]
        )
}

/// Whether a statement assigns the variable, directly or in a nested block.
fn statement_writes_var(st: &Statement, var: VarId) -> bool {
    let mut written: BTreeSet<VarId> = BTreeSet::new();
    crate::constprop::assigned_vars_in_stmt(st, &mut written);
    written.contains(&var)
}

/// Whether every write to a loop's control flag is a trailing falsy store of
/// its own block, and no nested loop writes it.
///
/// This is the cheap half of the proof: it rejects a store that runs before
/// other work in its block, and any store inside a nested loop, where the next
/// test of the flag belongs to that loop. The arm parsers finish the proof by
/// refusing any store that survives into an emitted arm, so a store hidden
/// behind a nested statement cannot be traced past either.
fn flag_stores_are_terminal(block: &Block, flag: VarId) -> bool {
    let last = block.stmts.len();
    for (index, st) in block.stmts.iter().enumerate() {
        let direct = match &st.kind {
            StmtKind::Assign { targets, .. } => targets
                .iter()
                .any(|t| matches!(t, Place::Var(v) if *v == flag)),
            StmtKind::Local { vars, .. } => vars.contains(&flag),
            _ => false,
        };
        if direct {
            if index + 1 != last || !flag_false_statement(st, flag) {
                return false;
            }
            continue;
        }
        match &st.kind {
            StmtKind::Do(inner) => {
                if !flag_stores_are_terminal(inner, flag) {
                    return false;
                }
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, inner) in branches {
                    if !flag_stores_are_terminal(inner, flag) {
                        return false;
                    }
                }
                if let Some(inner) = else_block {
                    if !flag_stores_are_terminal(inner, flag) {
                        return false;
                    }
                }
            }
            StmtKind::While { .. }
            | StmtKind::Repeat { .. }
            | StmtKind::NumericFor { .. }
            | StmtKind::GenericFor { .. } => {
                if statement_writes_var(st, flag) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// Whether a block leaves the enclosing function on every path.
///
/// A trailing `return` with safe effects, or a trailing `if` whose every
/// branch (including a required `else`) leaves the same way, ends the arm
/// exactly like a bare trailing return. A path that could fall through,
/// break the dispatcher loop or continue to the next statement is refused:
/// the recovered trace has already removed the loop, so nothing may continue
/// after a split exit.
fn leaves_on_every_path(block: &Block, source: StateSource) -> bool {
    let Some(last) = block.stmts.last() else {
        return false;
    };
    let effects = &block.stmts[..block.stmts.len() - 1];
    if effects.iter().any(|st| stmt_unsafe_state(st, source)) {
        return false;
    }
    match &last.kind {
        StmtKind::Return { .. } => return_branch(block, source).is_some(),
        StmtKind::If {
            branches,
            else_block,
        } => {
            let Some(else_block) = else_block else {
                return false;
            };
            if branches.is_empty() {
                return false;
            }
            if !branches.iter().all(|(_, branch)| leaves_on_every_path(branch, source)) {
                return false;
            }
            leaves_on_every_path(else_block, source)
        }
        _ => false,
    }
}

/// Reduce one leaf to its payload and the way it leaves the dispatcher.
fn dispatch_arm(
    block: &Block,
    source: StateSource,
    stop_flag: Option<VarId>,
) -> Option<DispatchArm> {
    if contains_goto(block) || contains_label(block) {
        return None;
    }
    let mut seq = block.stmts.clone();
    // A trailing falsy store into the loop's control flag is the loop exit:
    // nothing follows it, so the arm's effects stay and the write is dropped
    // with the loop. It is handled before the generic match, but the arm still
    // goes through the safety checks below.
    let flag_stop =
        stop_flag.is_some_and(|flag| seq.last().is_some_and(|st| flag_false_statement(st, flag)));
    if flag_stop {
        seq.pop();
    }
    let end = if flag_stop {
        ArmEnd::Stop
    } else {
        match seq.last().map(|st| &st.kind) {
            Some(StmtKind::Break) => {
                seq.pop();
                ArmEnd::Stop
            }
            // A trailing return ends the enclosing function exactly as it did
            // inside the loop, so it is kept and the trace stops after it.
            Some(StmtKind::Return { .. }) => ArmEnd::Return,
            _ => {
                let last = seq.last()?;
                // A conditional update keeps its branches as one effect and
                // continues with the state every path stores.
                if let Some((effects, next)) = conditional_update(last, source) {
                    let index = seq.len() - 1;
                    seq.remove(index);
                    if let Some(effects) = effects {
                        seq.insert(index, effects);
                    }
                    ArmEnd::Update(Expr::Const(next.literal()))
                } else if let Some((cond, then_effects, else_effects, then_next, else_next)) =
                    conditional_fork(last, source)
                {
                    let index = seq.len() - 1;
                    seq.remove(index);
                    ArmEnd::Fork {
                        cond,
                        then_effects,
                        else_effects,
                        then_next,
                        else_next,
                    }
                } else if let Some(choice) = conditional_choice(last, source) {
                    let index = seq.len() - 1;
                    seq.remove(index);
                    ArmEnd::Choice(choice)
                } else if let Some((cond, store_effects, store_next, return_block, store_in_then)) =
                    return_fork(last, source)
                {
                    let index = seq.len() - 1;
                    seq.remove(index);
                    ArmEnd::ReturnFork {
                        cond,
                        store_effects,
                        store_next,
                        return_block,
                        store_in_then,
                    }
                } else if let Some((cond, then_next, else_next)) = ternary_fork(last, source) {
                    let index = seq.len() - 1;
                    seq.remove(index);
                    ArmEnd::Fork {
                        cond,
                        then_effects: None,
                        else_effects: None,
                        then_next,
                        else_next,
                    }
                } else if leaves_on_every_path(&Block::new(vec![last.clone()]), source) {
                    // Every path of the trailing branch leaves the enclosing
                    // function, so the arm ends the dispatcher exactly like a
                    // bare trailing return. The branch stays: its effects and
                    // returns run where they ran before.
                    ArmEnd::Return
                } else {
                    let span = last.span;
                    let (residual, targets, values) = split_state_update(last)?;
                    let (next, rest) = split_state_assign(targets, values, source)?;
                    if split_escapes_wrapper(&residual, &next, &rest) {
                        return None;
                    }
                    let index = seq.len() - 1;
                    seq.remove(index);
                    let mut residual = residual;
                    if let Some((targets, values)) = rest {
                        let assign = Statement::new(StmtKind::Assign { targets, values }, span);
                        // A surviving target keeps the scope of the wrapper its
                        // assignment was written in, so it is appended to the
                        // residual block instead of being lifted to the outer
                        // level.
                        match &mut residual {
                            Some(Statement {
                                kind: StmtKind::Do(block),
                                ..
                            }) => block.stmts.push(assign),
                            Some(_) => return None,
                            None => seq.push(assign),
                        }
                    }
                    if let Some(residual) = residual {
                        seq.insert(index, residual);
                    }
                    ArmEnd::Update(next)
                }
            }
        }
    };
    // The arm's own termination is settled above; nothing else may jump out
    // of the recovered region or write the state behind the trace's back. A
    // bare trailing return is exempt because it is the arm's own exit. A
    // split return keeps its branch, which is checked like any other
    // statement so a `break` inside a branch refuses the arm.
    let trailing_return = matches!(end, ArmEnd::Return)
        && matches!(seq.last().map(|st| &st.kind), Some(StmtKind::Return { .. }));
    let checked = if trailing_return {
        &seq[..seq.len().saturating_sub(1)]
    } else {
        &seq[..]
    };
    if checked.iter().any(|st| stmt_unsafe_state(st, source)) {
        return None;
    }
    // Only the trailing store consumed above may touch the flag. A surviving
    // one would clear it while the trace keeps following the state.
    if stop_flag.is_some_and(|flag| seq.iter().any(|st| statement_writes_var(st, flag))) {
        return None;
    }
    Some(DispatchArm {
        block: Block::new(seq),
        end,
    })
}

/// Build one cell-backed visit's path: the arm block with the cell read
/// substituted, the state action it ends with, and the block appended to the
/// trace. Shared by the ordinary path and the hoisted cycle attempt.
fn cell_arm(
    s: &State,
    tree: &DispatchNode,
    arms: &[DispatchArm],
    cell: &Cell,
    snapshot: Option<VarId>,
    effect_fns: &EffectFns,
) -> Option<(Block, PathAction)> {
    let arm = match tree.pick(s)? {
        Pick::Arm(index) => arms.get(index)?,
        Pick::Missed => return None,
    };
    let mut block = arm.block.clone();
    substitute_cell_reads(&mut block, cell, snapshot, s);
    if block
        .stmts
        .iter()
        .any(|st| stmt_reads_cell(st, cell, snapshot))
    {
        return None;
    }
    let action = match &arm.end {
        ArmEnd::Update(expr) => match resolve_fork_cell_store(expr, cell, snapshot, s, effect_fns)? {
            (next, Some(store)) => PathAction::Emit(store, next),
            (next, None) => PathAction::Jump(next),
        },
        ArmEnd::Fork {
            cond,
            then_effects,
            else_effects,
            then_next,
            else_next,
        } => {
            let (then_state, then_store) =
                resolve_fork_cell_store(then_next, cell, snapshot, s, effect_fns)?;
            let (else_state, else_store) =
                resolve_fork_cell_store(else_next, cell, snapshot, s, effect_fns)?;
            if then_state == else_state {
                return None;
            }
            PathAction::Fork(ForkAction {
                cond: cond.clone(),
                then_effects: append_fork_store(then_effects.clone(), then_store),
                else_effects: append_fork_store(else_effects.clone(), else_store),
                then_state,
                else_state,
            })
        }
        ArmEnd::Stop => PathAction::Stop,
        ArmEnd::Return => PathAction::Return,
        ArmEnd::ReturnFork {
            cond,
            store_effects,
            store_next,
            return_block,
            store_in_then,
        } => {
            let (next_state, store) =
                resolve_fork_cell_store(store_next, cell, snapshot, s, effect_fns)?;
            PathAction::ReturnFork(ReturnForkAction {
                cond: cond.clone(),
                store_effects: append_fork_store(store_effects.clone(), store),
                next_state,
                return_block: return_block.clone(),
                store_in_then: *store_in_then,
            })
        }
        ArmEnd::Choice(_) => return None,
    };
    Some((block, action))
}

/// Build one scalar visit's path with the given loop-body prefix. The cycle
/// attempt passes the prefix whose local declarations were rewritten into
/// assignments, so every back-path arm stores into the hoisted bindings.
fn scalar_arm(
    s: &State,
    tree: &DispatchNode,
    arms: &[DispatchArm],
    pc: VarId,
    prefix: &[Statement],
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
) -> Option<(Block, PathAction)> {
    let arm = match tree.pick(s)? {
        Pick::Arm(index) => arms.get(index)?,
        Pick::Missed => return None,
    };
    let mut block = arm.block.clone();
    substitute_state_reads(&mut block, pc, s);
    let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
    count_reads_block(&block, &mut reads);
    if reads.get(&pc).copied().unwrap_or(0) != 0 {
        return None;
    }
    let mut path_block = Block::new(prefix.to_vec());
    path_block.stmts.extend(block.stmts);
    let action = match &arm.end {
        ArmEnd::Update(expr) => match resolve_fork_store(expr, pc, s, transition_fns, effect_fns)? {
            (next, Some(store)) => PathAction::Emit(store, next),
            (next, None) => PathAction::Jump(next),
        },
        ArmEnd::Fork {
            cond,
            then_effects,
            else_effects,
            then_next,
            else_next,
        } => {
            let (then_state, then_store) =
                resolve_fork_store(then_next, pc, s, transition_fns, effect_fns)?;
            let (else_state, else_store) =
                resolve_fork_store(else_next, pc, s, transition_fns, effect_fns)?;
            if then_state == else_state {
                return None;
            }
            PathAction::Fork(ForkAction {
                cond: cond.clone(),
                then_effects: append_fork_store(then_effects.clone(), then_store),
                else_effects: append_fork_store(else_effects.clone(), else_store),
                then_state,
                else_state,
            })
        }
        ArmEnd::Stop => PathAction::Stop,
        ArmEnd::Return => PathAction::Return,
        ArmEnd::ReturnFork {
            cond,
            store_effects,
            store_next,
            return_block,
            store_in_then,
        } => {
            let (next_state, store) =
                resolve_fork_store(store_next, pc, s, transition_fns, effect_fns)?;
            PathAction::ReturnFork(ReturnForkAction {
                cond: cond.clone(),
                store_effects: append_fork_store(store_effects.clone(), store),
                next_state,
                return_block: return_block.clone(),
                store_in_then: *store_in_then,
            })
        }
        ArmEnd::Choice(_) => return None,
    };
    Some((path_block, action))
}

/// Trace a dispatcher whose state lives in a literal table cell. The branch
/// bodies are copied in execution order with the consumed cell stores removed.
/// The dispatch may be an equality chain or a binary-search tree over ranges;
/// both are reduced to the leaf the traced state selects.
#[allow(clippy::too_many_arguments)]
fn trace_cell(
    body: &Block,
    cell: &Cell,
    snapshot: VarId,
    initial: &State,
    _pending: &BTreeMap<Cell, State>,
    shape: &Shape,
    reads: &BTreeMap<VarId, u32>,
    module: &Module,
    captured: &BTreeSet<VarId>,
    span: Span,
    effect_fns: &EffectFns,
) -> Option<(Vec<Statement>, u64, Option<State>)> {
    // A snapshot local is the first statement; direct dispatchers test the
    // cell expression itself, and the candidate names the table in that case.
    let snapshot = if snapshot == cell.table {
        None
    } else {
        Some(snapshot)
    };
    let skip = if snapshot.is_some() { 1 } else { 0 };
    if body.stmts.len() != skip + 1 {
        return None;
    }
    if let Some(snapshot) = snapshot {
        let first = body.stmts.first()?;
        let StmtKind::Local { vars, values } = &first.kind else {
            return None;
        };
        if vars.len() != 1 || vars[0] != snapshot || values.len() != 1 {
            return None;
        }
        if cell_expr(&values[0]) != Some((cell.table, cell.key.clone())) {
            return None;
        }
    }
    let mut arms: Vec<DispatchArm> = Vec::new();
    let source = StateSource::Cell(cell, snapshot);
    // A branch must not keep reading a stale snapshot of the cell after the
    // visit's literal has been substituted for every state read.
    let prepare = |block: &mut Block, state: &State| -> bool {
        substitute_cell_reads(block, cell, snapshot, state);
        !branch_reads_stale_cell(block, cell, snapshot)
    };
    let tree = dispatch_if(&body.stmts[skip], source, &mut arms, None)?;
    if !shape.supports(initial) {
        return None;
    }
    if !shape.is_repeat() && shape.exited(initial) {
        return None;
    }
    // A fork whose sides both leave the loop may end at two different cell
    // values. Each side then writes its own value, or nothing when nothing
    // reads the table after the loop.
    let store_final = |final_state: &State| final_cell_store(cell, final_state, span);
    let split_exit = if cell_is_observed_outside(body, cell, reads) {
        SplitExit::Store(&store_final)
    } else {
        SplitExit::Dead
    };
    let mut state = initial.clone();
    let mut seen: BTreeSet<State> = BTreeSet::new();
    // Set when both sides of a fork left the loop at their own state.
    let mut split = false;
    let mut out: Vec<Statement> = Vec::new();
    let mut count = 0u64;
    let mut first = true;
    loop {
        if !(shape.is_repeat() && first) && shape.exited(&state) {
            break;
        }
        if !seen.insert(state.clone()) {
            return None;
        }
        first = false;
        let arm = match tree.pick(&state)? {
            Pick::Arm(index) => &arms[index],
            // The body of a repeat loop runs before its condition is tested, so
            // a satisfied condition ends the first iteration even when the tree
            // has no default arm; later iterations were stopped at the loop head.
            Pick::Missed => {
                if shape.is_repeat() && shape.exited(&state) {
                    break;
                }
                return None;
            }
        };
        let mut block = arm.block.clone();
        substitute_cell_reads(&mut block, cell, snapshot, &state);
        if block
            .stmts
            .iter()
            .any(|st| stmt_reads_cell(st, cell, snapshot))
        {
            return None;
        }
        let emitted_at = out.len();
        out.extend(block.stmts.iter().cloned());
        count += 1;
        if count > 1024 {
            return None;
        }
        match &arm.end {
            ArmEnd::Update(expr) => {
                state = match next_cell_state(expr, cell, snapshot, &state) {
                    Some(next) => next,
                    None => {
                        // A helper that does real work on the way: its call is
                        // kept in the position the original update ran it, and
                        // only the cell's intermediate value is dropped.
                        let (call, next) =
                            cell_effect_update(expr, cell, snapshot, &state, effect_fns)?;
                        out.push(effect_cell_store(cell, call));
                        next
                    }
                };
            }
            ArmEnd::Fork {
                cond,
                then_effects,
                else_effects,
                then_next,
                else_next,
            } => {
                let (then_state, then_store) =
                    resolve_fork_cell_store(then_next, cell, snapshot, &state, effect_fns)?;
                let (else_state, else_store) =
                    resolve_fork_cell_store(else_next, cell, snapshot, &state, effect_fns)?;
                if then_state == else_state {
                    return None;
                }
                let then_effects = append_fork_store(then_effects.clone(), then_store);
                let else_effects = append_fork_store(else_effects.clone(), else_store);
                let mut arm_of =
                    |s: &State| cell_arm(s, &tree, &arms, cell, snapshot, effect_fns);
                // A fork whose one side returns to this same cell value is
                // the dispatcher's own cycle. Rebuild it as a plain loop
                // instead of keeping the flattened dispatcher. The visit body
                // is printed before the loop and again on every lap, so its
                // top-level declarations are hoisted into one binding.
                if let Some((prologue, _prefix, visit_body)) =
                    hoist_visit(&[], &block.stmts, module, captured)
                {
                    if let Some((recovered, final_state)) = cyclic_fork(
                        cond,
                        &then_effects,
                        &else_effects,
                        &then_state,
                        &else_state,
                        &state,
                        &[],
                        &visit_body,
                        shape,
                        &mut arm_of,
                        module,
                        captured,
                        Span::default(),
                    ) {
                        if !prologue.is_empty() {
                            out.truncate(emitted_at);
                            out.extend(prologue);
                            out.extend(visit_body.iter().cloned());
                        }
                        let mut recovered = Block::new(recovered);
                        if !prepare(&mut recovered, &state) {
                            return None;
                        }
                        out.extend(recovered.stmts);
                        count += 1;
                        if count > 1024 {
                            return None;
                        }
                        state = final_state;
                        break;
                    }
                }
                let (branch, end, emitted) = fork_branch(
                    cond.clone(),
                    then_effects,
                    else_effects,
                    &then_state,
                    &else_state,
                    shape,
                    module,
                    captured,
                    &seen,
                    Span::default(),
                    &mut arm_of,
                    &prepare,
                    split_exit,
                    0,
                )?;
                let mut branch = Block::new(vec![branch]);
                if !prepare(&mut branch, &state) {
                    return None;
                }
                out.push(branch.stmts.pop()?);
                count += emitted.len() as u64;
                if count > 1024 {
                    return None;
                }
                for path_state in emitted {
                    seen.insert(path_state);
                }
                match end {
                    ForkEnd::Merge(merge) => state = merge,
                    ForkEnd::Terminal(final_state) => {
                        state = final_state;
                        break;
                    }
                    // Both sides left the loop at their own state; the branch
                    // either wrote it or the state is dead after the loop, so
                    // there is no value left to carry on with.
                    ForkEnd::Split => {
                        split = true;
                        break;
                    }
                }
            }
            ArmEnd::ReturnFork {
                cond,
                store_effects,
                store_next,
                return_block,
                store_in_then,
            } => {
                let (next_state, store) =
                    resolve_fork_cell_store(store_next, cell, snapshot, &state, effect_fns)?;
                let mut store_body: Vec<Statement> =
                    store_effects.clone().map(|block| block.stmts).unwrap_or_default();
                if let Some(store) = store {
                    store_body.push(store);
                }
                let (then_body, else_body) = if *store_in_then {
                    (store_body, return_block.stmts.clone())
                } else {
                    (return_block.stmts.clone(), store_body)
                };
                let mut branch = Block::new(vec![build_if(
                    cond.clone(),
                    then_body,
                    else_body,
                    Span::default(),
                )]);
                substitute_cell_reads(&mut branch, cell, snapshot, &state);
                if branch_reads_stale_cell(&branch, cell, snapshot) {
                    return None;
                }
                out.push(branch.stmts.pop()?);
                state = next_state;
            }
            // A nested choice needs the scalar trace's path builder; a cell
            // dispatcher keeps its loop instead of guessing at one.
            ArmEnd::Choice(_) => return None,
            // The arm's own break or return ends the dispatcher.
            ArmEnd::Stop | ArmEnd::Return => break,
        }
    }
    Some((out, count, if split { None } else { Some(state) }))
}

/// Trace a scalar dispatcher whose branches form a tree of ordered comparisons
/// instead of one equality test per state. A compiled switch is often lowered
/// this way (`if state <= 4 then ... else ... end`), and a range leaf can be
/// entered with any state in its interval, so its next state is resolved
/// against the state the visit carries instead of a static key.
///
/// The body may begin with statements that do not mention the state (a register
/// reset such as `p = nil`). They run once per iteration in the original, so
/// they are emitted once per visit, before the selected leaf. A trailing exit
/// guard is the loop control: it is cut from the dispatch region and its exit
/// test is applied to the state each leaf and each fork side stores.
#[allow(clippy::too_many_arguments)]
fn trace_tree(
    body: &Block,
    pc: VarId,
    initial: &State,
    shape: &Shape,
    reads: &BTreeMap<VarId, u32>,
    module: &Module,
    captured: &BTreeSet<VarId>,
    span: Span,
    transition_fns: &TransitionFns,
    effect_fns: &EffectFns,
    stop_flag: Option<VarId>,
) -> Option<(Vec<Statement>, u64, Option<State>)> {
    // A trailing guard is the loop control, not part of the dispatch region:
    // it is cut exactly like `trace` cuts it, and its exit test is applied to
    // the state a leaf stores. The dispatch is the statement before it.
    let guard = matches!(shape, Shape::WhileGuard(_));
    let tail = if guard { 2 } else { 1 };
    if guard && !body.stmts.last().is_some_and(is_guard_statement) {
        return None;
    }
    let (prefix, dispatch) = body.stmts.split_at(body.stmts.len().checked_sub(tail)?);
    let dispatch = dispatch.first()?;
    if !matches!(&dispatch.kind, StmtKind::If { .. }) {
        return None;
    }
    let var_source = StateSource::Var(pc);
    // A fork whose sides both leave the loop may end at two different states.
    // Each side then writes its own final state, or nothing when nothing reads
    // the variable after the loop.
    let store_final = |final_state: &State| final_var_store(pc, final_state, span);
    let split_exit = if state_is_observed_outside(body, pc, reads, shape) {
        SplitExit::Store(&store_final)
    } else {
        SplitExit::Dead
    };
    // Substituting a branch with the state the visit carries must leave no
    // state read behind: the recovered code no longer writes that variable.
    let prepare = |block: &mut Block, state: &State| -> bool {
        substitute_state_reads(block, pc, state);
        let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
        count_reads_block(block, &mut reads);
        reads.get(&pc).copied().unwrap_or(0) == 0
    };
    let mut prefix_reads: BTreeMap<VarId, u32> = BTreeMap::new();
    for st in prefix {
        count_reads_block(&Block::new(vec![st.clone()]), &mut prefix_reads);
        if stmt_unsafe_state(st, var_source) {
            return None;
        }
    }
    // A prefix that reads the state would observe a value the trace cannot
    // place: the increment happens between the store and the next test.
    if prefix_reads.get(&pc).copied().unwrap_or(0) != 0 {
        return None;
    }
    let mut arms: Vec<DispatchArm> = Vec::new();
    let tree = dispatch_if(dispatch, var_source, &mut arms, stop_flag)?;
    if !shape.supports(initial) {
        return None;
    }
    // A repeat condition and a trailing guard are both tested after the
    // visit, so an entry state that already satisfies the exit test still runs
    // its arm once.
    if !(shape.is_repeat() || guard) && shape.exited(initial) {
        return None;
    }
    let prefix = Block::new(prefix.to_vec());
    let mut state = initial.clone();
    let mut seen: BTreeSet<State> = BTreeSet::new();
    // Set when both sides of a fork left the loop at their own state.
    let mut split = false;
    let mut out: Vec<Statement> = Vec::new();
    // The statement count before each visit. A fork that stores a state in
    // this list closes a loop over the visits in between.
    let mut visited: Vec<(State, usize)> = Vec::new();
    // An emitted branch makes the region's control flow conditional, which the
    // straight-line cycle rewrite does not model.
    let mut branched = false;
    let mut count = 0u64;
    let mut first = true;
    loop {
        if !((shape.is_repeat() || guard) && first) && shape.exited(&state) {
            break;
        }
        if !seen.insert(state.clone()) {
            return None;
        }
        first = false;
        let arm = match tree.pick(&state)? {
            Pick::Arm(index) => &arms[index],
            // With no matching test and no default arm the original ran an
            // empty iteration and looped forever, so the loop stays. A guard
            // or repeat condition tested after the visit ends it instead.
            Pick::Missed => {
                if (shape.is_repeat() || guard) && shape.exited(&state) {
                    break;
                }
                return None;
            }
        };
        // Every read of the state inside the leaf observes the value this visit
        // carries, so it is replaced before the leaf is emitted; a read that
        // survives would observe a value the recovered code no longer writes.
        let mut block = arm.block.clone();
        substitute_state_reads(&mut block, pc, &state);
        let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
        count_reads_block(&block, &mut reads);
        if reads.get(&pc).copied().unwrap_or(0) != 0 {
            return None;
        }
        let emitted_at = out.len();
        visited.push((state.clone(), emitted_at));
        out.extend(prefix.stmts.iter().cloned());
        out.extend(block.stmts.iter().cloned());
        count += 1;
        if count > 1024 {
            return None;
        }
        let mut arm_of =
            |s: &State| scalar_arm(s, &tree, &arms, pc, &prefix.stmts, transition_fns, effect_fns);

        match &arm.end {
            ArmEnd::Update(expr) => {
                state = resolve_next(expr, pc, &state, None, transition_fns, effect_fns, &mut out)?;
            }
            ArmEnd::Fork {
                cond,
                then_effects,
                else_effects,
                then_next,
                else_next,
            } => {
                let (then_state, then_store) =
                    resolve_fork_store(then_next, pc, &state, transition_fns, effect_fns)?;
                let (else_state, else_store) =
                    resolve_fork_store(else_next, pc, &state, transition_fns, effect_fns)?;
                if then_state == else_state {
                    return None;
                }
                // Only a literal target leaves no store to replay: a helper
                // call is emitted as an assignment into the state variable,
                // which the cycle rewrite cannot place.
                let pure_targets = then_store.is_none() && else_store.is_none();
                let then_effects = append_fork_store(then_effects.clone(), then_store);
                let else_effects = append_fork_store(else_effects.clone(), else_store);
                // A fork whose one side returns to this same state is the
                // dispatcher's own cycle. Rebuild it as a plain loop instead
                // of keeping the flattened dispatcher. The visit is printed
                // twice (before the loop and at the end of every lap), so its
                // top-level declarations are hoisted first and both copies
                // store into the one binding.
                if let Some((prologue, visit_prefix, visit_body)) =
                    hoist_visit(&prefix.stmts, &block.stmts, module, captured)
                {
                    let mut visit_arm_of = |s: &State| {
                        scalar_arm(
                            s,
                            &tree,
                            &arms,
                            pc,
                            &visit_prefix,
                            transition_fns,
                            effect_fns,
                        )
                    };
                    if let Some((recovered, final_state)) = cyclic_fork(
                        cond,
                        &then_effects,
                        &else_effects,
                        &then_state,
                        &else_state,
                        &state,
                        &visit_prefix,
                        &visit_body,
                        shape,
                        &mut visit_arm_of,
                        module,
                        captured,
                        Span::default(),
                    ) {
                        if !prologue.is_empty() {
                            out.truncate(emitted_at);
                            out.extend(prologue);
                            out.extend(visit_prefix.iter().cloned());
                            out.extend(visit_body.iter().cloned());
                        }
                        let mut recovered = Block::new(recovered);
                        if !prepare(&mut recovered, &state) {
                            return None;
                        }
                        out.extend(recovered.stmts);
                        count += 1;
                        if count > 1024 {
                            return None;
                        }
                        state = final_state;
                        break;
                    }
                }
                // A fork that stores a state this trace already visited
                // closes a loop over the visits in between. The region is
                // moved into the loop body instead of being reprinted, so
                // every declaration is still made once per lap and no
                // binding has to be hoisted.
                if !branched && pure_targets {
                    let then_at = visited
                        .iter()
                        .find(|(s, at)| s == &then_state && *at < emitted_at)
                        .map(|(_, at)| *at);
                    let else_at = visited
                        .iter()
                        .find(|(s, at)| s == &else_state && *at < emitted_at)
                        .map(|(_, at)| *at);
                    let cycle = match (then_at, else_at) {
                        (Some(at), None) => Some((then_state.clone(), at)),
                        (None, Some(at)) => Some((else_state.clone(), at)),
                        _ => None,
                    };
                    if let Some((target, at)) = cycle {
                        let effects_write_state = then_effects
                            .as_ref()
                            .is_some_and(|b| block_writes_var(b, pc))
                            || else_effects
                                .as_ref()
                                .is_some_and(|b| block_writes_var(b, pc));
                        if !effects_write_state {
                            if let Some(exit_state) = ancestor_cycle(
                                at,
                                cond,
                                &then_effects,
                                &else_effects,
                                &then_state,
                                &else_state,
                                &target,
                                shape,
                                &mut out,
                                &prepare,
                                &state,
                                Span::default(),
                            ) {
                                // The visits from the loop entry were moved
                                // into the loop body; their top-level offsets
                                // no longer point at a statement, so a later
                                // fork must not treat one as a cycle target.
                                visited.retain(|(_, offset)| *offset < at);
                                state = exit_state;
                                branched = true;
                                count += 1;
                                if count > 1024 {
                                    return None;
                                }
                                continue;
                            }
                        }
                    }
                }
                let (branch, end, emitted) = fork_branch(
                    cond.clone(),
                    then_effects,
                    else_effects,
                    &then_state,
                    &else_state,
                    shape,
                    module,
                    captured,
                    &seen,
                    Span::default(),
                    &mut arm_of,
                    &prepare,
                    split_exit,
                    0,
                )?;
                let mut branch = Block::new(vec![branch]);
                if !prepare(&mut branch, &state) {
                    return None;
                }
                out.push(branch.stmts.pop()?);
                // The region now holds conditional control flow, which the
                // straight-line cycle rewrite does not model.
                branched = true;
                count += emitted.len() as u64;
                if count > 1024 {
                    return None;
                }
                for path_state in emitted {
                    seen.insert(path_state);
                }
                match end {
                    ForkEnd::Merge(merge) => state = merge,
                    ForkEnd::Terminal(final_state) => {
                        state = final_state;
                        break;
                    }
                    // Both sides left the loop at their own state; the branch
                    // either wrote it or the state is dead after the loop, so
                    // there is no value left to carry on with.
                    ForkEnd::Split => {
                        split = true;
                        break;
                    }
                }
            }
            ArmEnd::ReturnFork {
                cond,
                store_effects,
                store_next,
                return_block,
                store_in_then,
            } => {
                let (next_state, store) =
                    resolve_fork_store(store_next, pc, &state, transition_fns, effect_fns)?;
                // A cycle that closes through the storing side is a loop whose
                // only exit is the return: the store disappears with the
                // flattened tree and the lap repeats the visit's own work.
                if let Some((prologue, visit_prefix, visit_body)) =
                    hoist_visit(&prefix.stmts, &block.stmts, module, captured)
                {
                    let mut visit_arm_of = |s: &State| {
                        scalar_arm(
                            s,
                            &tree,
                            &arms,
                            pc,
                            &visit_prefix,
                            transition_fns,
                            effect_fns,
                        )
                    };
                    if let Some(recovered) = cyclic_return_fork(
                        cond,
                        store_effects,
                        store.clone(),
                        return_block,
                        *store_in_then,
                        &next_state,
                        &state,
                        &visit_prefix,
                        &visit_body,
                        shape,
                        &mut visit_arm_of,
                        module,
                        captured,
                        Span::default(),
                    ) {
                        if !prologue.is_empty() {
                            out.truncate(emitted_at);
                            out.extend(prologue);
                            out.extend(visit_prefix.iter().cloned());
                            out.extend(visit_body.iter().cloned());
                        }
                        let mut recovered = Block::new(recovered);
                        if !prepare(&mut recovered, &state) {
                            return None;
                        }
                        out.extend(recovered.stmts);
                        count += 1;
                        if count > 1024 {
                            return None;
                        }
                        // The recovered loop never falls through: its only exit
                        // is the return on one side of the fork.
                        return Some((out, count, None));
                    }
                }
                let mut store_body: Vec<Statement> =
                    store_effects.clone().map(|block| block.stmts).unwrap_or_default();
                if let Some(store) = store {
                    store_body.push(store);
                }
                let (then_body, else_body) = if *store_in_then {
                    (store_body, return_block.stmts.clone())
                } else {
                    (return_block.stmts.clone(), store_body)
                };
                let mut branch = Block::new(vec![build_if(
                    cond.clone(),
                    then_body,
                    else_body,
                    Span::default(),
                )]);
                substitute_state_reads(&mut branch, pc, &state);
                let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
                count_reads_block(&branch, &mut reads);
                if reads.get(&pc).copied().unwrap_or(0) != 0 {
                    return None;
                }
                out.push(branch.stmts.pop()?);
                branched = true;
                state = next_state;
            }
            // A nested choice emits one branch per stored state. Every path
            // ends the dispatcher, and a path that stops at a state a later
            // read observes writes it on its own branch, so no single state
            // value follows the reconstructed code.
            ArmEnd::Choice(choice) => {
                let mut emitted: Vec<State> = Vec::new();
                let mut branch = Block::new(vec![emit_choice(
                    choice,
                    pc,
                    &state,
                    shape,
                    module,
                    captured,
                    &seen,
                    &mut arm_of,
                    &prepare,
                    split_exit,
                    transition_fns,
                    effect_fns,
                    Span::default(),
                    &mut emitted,
                    0,
                )?]);
                substitute_state_reads(&mut branch, pc, &state);
                let mut reads: BTreeMap<VarId, u32> = BTreeMap::new();
                count_reads_block(&branch, &mut reads);
                if reads.get(&pc).copied().unwrap_or(0) != 0 {
                    return None;
                }
                out.push(branch.stmts.pop()?);
                count += emitted.len() as u64;
                if count > 1024 {
                    return None;
                }
                return Some((out, count, None));
            }
            // The arm's own break or return ends the dispatcher.
            ArmEnd::Stop | ArmEnd::Return => break,
        }
    }
    Some((out, count, if split { None } else { Some(state) }))
}
