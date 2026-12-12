//! Evaluation of pure helper closures on literal arguments.
//!
//! Obfuscated scripts very often wrap their payload in a decoder such as
//!
//! ~~~text
//! local function d(s, k) ... end
//! local payload = d("\23...", 66)
//! ~~~
//!
//! The decoder is ordinary Lua. BAKA does not pattern-match the decoder; it
//! proves the closure is independent of program state (no upvalues, no global
//! writes, only a whitelist of deterministic library functions), runs it in the
//! sandbox with the concrete literal arguments, and folds the resulting value:
//! a primitive becomes a literal and a fresh literal table becomes a
//! constructor. When any part of that proof fails the call is left alone.
//!
//! Table iteration order is deliberately not whitelisted: pairs order is
//! unspecified across Lua implementations, so a value derived from it cannot be
//! trusted as a compile-time constant.

use baka_analysis::{collect, ModuleFacts};
use baka_ir::*;
use baka_parser::BinOp;
use crate::library::{value_is_discardable, LibraryKnowledge};
use baka_runtime::{LuaKey, Table, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

pub(crate) const ALLOWED_GLOBALS: &[&str] = &[
    "string", "table", "math", "bit32", "utf8", "buffer", "vector", "bit", "select", "type",
    "tonumber", "tostring", "ipairs", "rawget", "rawset", "rawequal", "rawlen", "getmetatable",
    "setmetatable", "assert", "pcall", "unpack",
];

/// Globals that abort the running program instead of reading host state.
///
/// A program that actually reaches one of these produces a sandbox error, and a
/// failing run is never folded, so their mere presence is not a purity problem.
/// Excluding them rejected every bytecode interpreter that guards its dispatch
/// with `else error("bad opcode")`, which is the shape real VMs are written in.
/// They are deliberately not part of ALLOWED_GLOBALS: `error` is not an
/// indexable library, so `local e = error` must not become a library alias.
pub(crate) const ABORT_GLOBALS: &[&str] = &["error"];

/// Calls whose results depend on time, randomness, iteration order or the
/// host environment and therefore must not be folded.
///
/// `tostring` and `string.format` are deliberately absent: every compile-time
/// evaluation runs with `RuntimeConfig::stable_strings`, a default object
/// rendering aborts instead of producing an address, and a run that recorded a
/// simulated value (pointer text from `%p`, a host-spelled NaN) is refused by
/// the result materialiser. Only the resulting certificate decides, not the
/// name of the call.
const BANNED_CALLS: &[&str] = &[
    "math.random", "math.randomseed", "os.time", "os.clock", "os.date", "print", "warn",
    "string.dump", "pairs", "next", "collectgarbage", "_VERSION",
];

const MAX_EVALUATIONS: usize = 512;
const STEPS_PER_EVALUATION: u64 = 2_000_000;
const MAX_ARGUMENT_BYTES: usize = 8 * 1024 * 1024;
/// Largest table graph a stored-closure identity probe walks. Beyond this the
/// replay is refused instead of spending quadratic time comparing results.
const MAX_PROBE_TABLES: usize = 65_536;
/// Deepest result graph the identity probe walks. The materialiser refuses
/// anything deeper, so a deeper graph cannot be replayed anyway.
const MAX_PROBE_DEPTH: u32 = 64;

/// What a call expression refers to: a local variable whose single definition
/// is a closure, or a closure expression called in place.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CallKey {
    Var(VarId),
    Closure(FuncId),
}

/// A compile-time argument. Primitive literals are passed directly; a table
/// constructor whose keys and values are all literals is materialised as a
/// fresh table per evaluation, exactly as the call site would create it.
#[derive(Clone)]
enum ArgValue {
    Lit(Literal),
    Table(Vec<(Literal, ConstValue)>),
}

/// A value inside a fully literal table constructor. A nested constructor is
/// materialised as its own fresh table per evaluation, exactly as the call
/// site creates it, so nesting cannot share identity with user state.
#[derive(Clone)]
enum ConstValue {
    Lit(Literal),
    Table(Vec<(Literal, ConstValue)>),
}

/// A field of a modelled local table. A table node keeps the recursive shape
/// so a store into a nested constructor is modelled as well; a closure node is
/// remembered only to prove that no capture reads it; an unknown value is
/// present but cannot be copied into a sandbox capture.
#[derive(Clone)]
enum Field {
    Lit(Literal),
    Table(FieldTable),
    Closure(FuncId),
    Other,
}

type FieldTable = Vec<(Literal, Field)>;

#[derive(Clone)]
enum CandidateKind {
    Closure { fid: FuncId, captures: Vec<Capture> },
    /// A function created by load/loadstring with a literal source, proven pure.
    Chunk {
        source: Vec<u8>,
        /// A literal environment table passed as load's fourth argument. When
        /// present the chunk sees exactly these keys and nil for every other
        /// name, so its global reads are deterministic.
        env: Option<Vec<(Literal, Literal)>>,
    },
}

/// A proven upvalue of an evaluable closure.
#[derive(Clone)]
enum Capture {
    /// A local whose single definition is a literal.
    Literal(VarId, Literal),
    /// A local whose single definition is a table constructor plus a prefix
    /// of constant field stores. The table is frozen after that prefix, and
    /// only the fields this candidate reads are copied into the sandbox, so a
    /// decoder that shares a module table with helpers still evaluates.
    Table(VarId, Vec<(Literal, ConstValue)>),
    /// A local aliasing a pristine standard library path, such as
    /// `local S = string` captured by a decoder closure.
    Library(VarId, Vec<String>),
    /// A local whose single definition is a pure closure the candidate calls.
    /// The helper is materialised in the same sandbox and must itself pass the
    /// purity proof, so a decoder split over several helpers still folds.
    Helper(VarId, FuncId),
}

#[derive(Clone)]
struct Candidate {
    kind: CandidateKind,
    /// Parameter indices that the callee uses as a string method receiver.
    /// A call is folded only when those arguments are literal strings, so
    /// `s:gsub(...)` is known to be `string.gsub` and not a table method
    /// that could retain the callback.
    string_params: BTreeSet<usize>,
    /// The closure returns a certified reduction accumulator: the accumulator
    /// local and the operation. The evaluated result must be an `Int`, or a
    /// Luau `Num` whose runtime history was a monotone exact non-negative sum.
    int_certificate: Option<(VarId, BinOp)>,
}

/// A successful compile-time call and the runtime witness that came with it.
/// Values are already materialised: primitives are literals and a table result
/// is a constructor that rebuilds the same contents.
struct Evaluated {
    values: Vec<Expr>,
    monotone: BTreeSet<VarId>,
}

/// A folded call result: literal constants and table constructors.
type Folded = Vec<Expr>;

/// Memoised fold results keyed by callee and constant arguments.
type FoldCache = BTreeMap<String, Option<Folded>>;

fn certified_returns(candidate: &Candidate, evaluated: &Evaluated) -> bool {
    let Some((accumulator, op)) = candidate.int_certificate else {
        return true;
    };
    match evaluated.values.as_slice() {
        [Expr::Const(value)] => crate::reduction::certified_value(
            Some(&literal_value(value)),
            op,
            accumulator,
            &evaluated.monotone,
        ),
        _ => false,
    }
}

#[derive(Default)]
pub struct EvalStats {
    pub evaluated: u64,
    pub candidates: u64,
    pub failures: u64,
}

/// Everything the evaluator needs beyond the expression itself: which calls are
/// evaluable closures, which library members are pristine, and which locals
/// hold a provably constant literal table.
struct Fold<'a> {
    candidates: &'a BTreeMap<CallKey, Candidate>,
    facts: &'a ModuleFacts,
    libs: &'a LibraryKnowledge,
    /// The immutable local tables of the module, with the closure fields a
    /// direct field call resolves through.
    frozen: &'a FrozenModel,
    /// Fully literal frozen tables, usable as compile-time call arguments.
    tables: &'a BTreeMap<VarId, Vec<(Literal, Literal)>>,
    /// Locals whose single definition is a call of a certified factory with
    /// literal arguments. A call through such a local folds through the
    /// returned closure exactly like an immediate `factory(args)(payload)`.
    produced: &'a BTreeMap<VarId, Produced>,
    /// Locals whose only definition is a literal. A string method receiver is
    /// read through this map so `s:sub(...)` folds exactly like
    /// `string.sub(s, ...)` without changing the receiver's printed origin.
    literals: &'a BTreeMap<VarId, Literal>,
    /// Some expression can reach the shared string metatable. In that case a
    /// method call on a string is not necessarily a string-library call.
    metatables_reachable: bool,
}

pub fn run(module: &mut Module) -> EvalStats {
    let facts = collect(module);
    let mut stats = EvalStats::default();
    let bindings = constant_bindings(module);
    // A program that may replace a standard library table, a folded global or
    // the global environment changes the meaning of every library call, because
    // the sandbox starts from pristine libraries. Library-based folding is then
    // disabled, but a closure that names no global at all is still a pure
    // function of its literal arguments: its body reads only its own locals and
    // immutable captures, so it evaluates exactly as it would in place.
    let mut libs = LibraryKnowledge::analyze(module);
    let strict = library_mutated(module, &libs);
    // A mutating call that the pristine proof does not classify (a library
    // table reached through an alias form the alias map leaves out) still
    // disables library folding, so both proofs agree for the rest of the pass.
    if strict {
        libs.pristine = false;
    }
    // A method call resolves to `string.gsub` only when the receiver is a
    // string and nothing could have replaced the shared string metatable.
    // `getmetatable` and `debug` can both reach it; without the root
    // environment certificate, the global table is treated the same way as a
    // conservative path to those names. The scan resolves aliases and literal
    // indexes, so `_G.getmetatable` is caught while a certified `_G.string`
    // read is not.
    let metatables_reachable = module.functions.iter().any(|function| {
        !libs.dead.contains(&function.id)
            && crate::root_env::body_reaches_metatable(
                &function.body,
                &libs.aliases,
                libs.root_env,
            )
    });
    // A frozen table is immutable after its construction prefix, so a decoder
    // that reads it may evaluate against a private copy of the fields it
    // observes. The same proof feeds direct calls through a table field.
    let frozen = frozen_model(module, &libs);
    // Only fully literal tables may be handed to a library call.
    let tables = constant_tables(&frozen);
    let libraries = &libs.aliases;
    let defs = crate::library::collect_definitions(module);
    let captured = crate::reduction::captured(module);
    let build = |fid: FuncId| -> Option<Candidate> {
        // A reduction helper sanctions an iterator loop, and an iterator is a
        // global that an unproven environment could replace. Without the
        // pristine library proof the body is proven exactly as written.
        let helper = if strict {
            None
        } else {
            crate::reduction::helper_reduction(module, fid, &defs, &captured)
        };
        let captures = candidate_captures(
            module,
            fid,
            &bindings,
            &frozen,
            &libraries,
            &facts.closure_of_var,
            &libs,
            metatables_reachable,
            strict,
            helper.as_ref().map(|helper| &helper.sanitized),
        )?;
        let string_params = callback_safety(
            module,
            &module.functions[fid as usize],
            &bindings,
            &libs,
            metatables_reachable,
            strict,
            0,
            helper.as_ref().map(|helper| &helper.sanitized),
            true,
        )?;
        Some(Candidate {
            kind: CandidateKind::Closure { fid, captures },
            string_params,
            int_certificate: helper.as_ref().map(|helper| (helper.accumulator, helper.op)),
        })
    };
    let mut candidates: BTreeMap<CallKey, Candidate> = BTreeMap::new();
    for (v, fid) in &facts.closure_of_var {
        if let Some(candidate) = build(*fid) {
            candidates.insert(CallKey::Var(*v), candidate);
        }
    }
    // `load` and `assert` are globals like any other. Without the pristine
    // proof the chunk the sandbox compiles is not the chunk the program runs.
    if libs.pristine {
        for (v, (source, env)) in load_candidates(module) {
            candidates.insert(
                CallKey::Var(v),
                Candidate {
                    kind: CandidateKind::Chunk { source, env },
                    string_params: BTreeSet::new(),
                    int_certificate: None,
                },
            );
        }
    }
    // Immediately invoked function expressions are calls through a closure
    // expression rather than a variable. The same purity proof applies, and an
    // IIFE with literal captures is just as safe to evaluate as a named
    // decoder, so collect every closure that appears directly as a callee.
    let mut iife = BTreeSet::new();
    for f in &module.functions {
        baka_analysis::walk::each_block_expr(&f.body, &mut |e| {
            match e {
                Expr::Call { func, args } | Expr::MethodCall { obj: func, args, .. } => {
                    // A function called in place, and a closure supplied as an
                    // argument to a pure library call such as string.gsub.
                    if let Expr::Closure(fid) = func.as_ref() {
                        iife.insert(*fid);
                    }
                    for arg in args {
                        if let Expr::Closure(fid) = arg {
                            iife.insert(*fid);
                        }
                    }
                }
                _ => {}
            }
        });
    }
    for fid in iife {
        if let Some(candidate) = build(fid) {
            candidates.entry(CallKey::Closure(fid)).or_insert(candidate);
        }
    }
    // A closure stored in a stable table field is called by a direct
    // `t.field(args)` expression rather than through a local alias, so it
    // needs a candidate under its own function id.
    let mut field_fns: BTreeSet<FuncId> = facts
        .table_fields
        .values()
        .flat_map(|fields| fields.iter().map(|(_, fid)| *fid))
        .collect();
    for fields in frozen.tables.values() {
        collect_field_closures(fields, &mut field_fns);
    }
    for fid in field_fns {
        if let Some(candidate) = build(fid) {
            candidates.entry(CallKey::Closure(fid)).or_insert(candidate);
        }
    }
    stats.candidates = candidates.len() as u64;
    let produced = produced_closures(module, &candidates, &defs, &tables, &libraries);
    let cfg = baka_codegen::CodegenConfig::default();
    let mut cache: FoldCache = BTreeMap::new();
    let fold = Fold {
        candidates: &candidates,
        facts: &facts,
        libs: &libs,
        frozen: &frozen,
        tables: &tables,
        produced: &produced,
        literals: &bindings,
        metatables_reachable,
    };
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        eval_block(module, &mut body, &fold, &cfg, &mut cache, &mut stats);
        module.functions[f].body = body;
    }
    stats
}

fn eval_block(
    module: &Module,
    block: &mut Block,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Local { vars, values } => {
                eval_values(module, values, fold, cfg, cache, stats, Some(vars.len()));
            }
            StmtKind::Assign { targets, values } => {
                // Target prefixes are evaluated before the value list, as in
                // Lua; a pure folded value makes the order unobservable.
                for t in targets.iter_mut() {
                    if let Place::Index { obj, key } = t {
                        eval_expr(module, obj, fold, cfg, cache, stats);
                        eval_expr(module, key, fold, cfg, cache, stats);
                    }
                }
                eval_values(module, values, fold, cfg, cache, stats, Some(targets.len()));
            }
            StmtKind::Expr(e) => match e {
                // An expression statement must stay a call. Folding the outer
                // call to a primitive would print an invalid statement, so
                // only its operands are evaluated.
                Expr::Call { func, args } => {
                    eval_expr(module, func, fold, cfg, cache, stats);
                    eval_values(module, args, fold, cfg, cache, stats, None);
                }
                Expr::MethodCall { obj, args, .. } => {
                    eval_expr(module, obj, fold, cfg, cache, stats);
                    eval_values(module, args, fold, cfg, cache, stats, None);
                }
                _ => eval_expr(module, e, fold, cfg, cache, stats),
            },
            StmtKind::Do(b) => eval_block(module, b, fold, cfg, cache, stats),
            StmtKind::If { branches, else_block } => {
                for (c, b) in branches.iter_mut() {
                    eval_expr(module, c, fold, cfg, cache, stats);
                    eval_block(module, b, fold, cfg, cache, stats);
                }
                if let Some(b) = else_block {
                    eval_block(module, b, fold, cfg, cache, stats);
                }
            }
            StmtKind::While { cond, body } => {
                eval_expr(module, cond, fold, cfg, cache, stats);
                eval_block(module, body, fold, cfg, cache, stats);
            }
            StmtKind::Repeat { body, cond } => {
                eval_block(module, body, fold, cfg, cache, stats);
                eval_expr(module, cond, fold, cfg, cache, stats);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                eval_expr(module, start, fold, cfg, cache, stats);
                eval_expr(module, limit, fold, cfg, cache, stats);
                if let Some(s) = step {
                    eval_expr(module, s, fold, cfg, cache, stats);
                }
                eval_block(module, body, fold, cfg, cache, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                // Lua adjusts the expression list of a for-in to three values;
                // a trailing call keeps all of its returns.
                eval_values(module, exprs, fold, cfg, cache, stats, None);
                eval_block(module, body, fold, cfg, cache, stats);
            }
            StmtKind::Return { values } => {
                eval_values(module, values, fold, cfg, cache, stats, None);
            }
            _ => {}
        }
    }
}

fn eval_expr(
    module: &Module,
    e: &mut Expr,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) {
    match e {
        Expr::Call { func, args } => {
            if let Some(folded) = fold_call(module, func, args, fold, cfg, cache, stats) {
                *e = folded;
            } else if let Some(folded) = fold_library_value(module, func, args, fold, cache) {
                stats.evaluated += 1;
                *e = folded;
            }
        }
        Expr::MethodCall { obj, method, args } => {
            eval_expr(module, obj, fold, cfg, cache, stats);
            eval_values(module, args, fold, cfg, cache, stats, None);
            if let Some(folded) = fold_library_method_value(module, obj, method, args, fold, cache) {
                stats.evaluated += 1;
                *e = folded;
            }
        }
        Expr::Index(a, b) => {
            eval_expr(module, a, fold, cfg, cache, stats);
            eval_expr(module, b, fold, cfg, cache, stats);
        }
        Expr::Binary { lhs, rhs, .. } => {
            eval_expr(module, lhs, fold, cfg, cache, stats);
            eval_expr(module, rhs, fold, cfg, cache, stats);
        }
        Expr::Unary { operand, .. } => eval_expr(module, operand, fold, cfg, cache, stats),
        Expr::Truncate(inner) => {
            if let Expr::Call { func, args } = inner.as_mut() {
                if let Some(folded) = fold_call(module, func, args, fold, cfg, cache, stats) {
                    *e = folded;
                } else if let Some(folded) = fold_library_first(module, func, args, fold, cache) {
                    stats.evaluated += 1;
                    *e = folded;
                }
            } else if let Expr::MethodCall { obj, method, args } = inner.as_mut() {
                eval_expr(module, obj, fold, cfg, cache, stats);
                eval_values(module, args, fold, cfg, cache, stats, None);
                if let Some(folded) = fold_library_method_first(module, obj, method, args, fold, cache) {
                    stats.evaluated += 1;
                    *e = folded;
                }
            } else {
                eval_expr(module, inner, fold, cfg, cache, stats);
            }
        }
        Expr::TypeAssert(inner, _) => eval_expr(module, inner, fold, cfg, cache, stats),
        Expr::Table(entries) => {
            let Some((last, head)) = entries.split_last_mut() else {
                return;
            };
            for entry in head {
                eval_table_entry(module, entry, fold, cfg, cache, stats);
            }
            let mut expansion = None;
            match last {
                TableEntry::Value(v) => {
                    if let Expr::Call { func, args } = v {
                        // The final positional field keeps every value, so a
                        // library multi-return such as table.unpack or
                        // string.byte expands exactly like a trailing call in
                        // an expression list. Only direct calls qualify: a
                        // method call has a separate all-values path.
                        expansion = fold_call_values(module, func, args, fold, cfg, cache, stats)
                            .or_else(|| fold_library_values(module, func, args, fold, cache));
                    } else if let Expr::MethodCall { obj, method, args } = v {
                        // A method call in the final field also keeps every
                        // return; folding it to its first literal would change
                        // the constructor's contents.
                        eval_expr(module, obj, fold, cfg, cache, stats);
                        eval_values(module, args, fold, cfg, cache, stats, None);
                        expansion = fold_library_method(module, obj, method, args, fold, cache);
                    } else {
                        eval_expr(module, v, fold, cfg, cache, stats);
                    }
                }
                TableEntry::Named { value, .. } => {
                    eval_expr(module, value, fold, cfg, cache, stats)
                }
                TableEntry::Indexed { key, value } => {
                    eval_expr(module, key, fold, cfg, cache, stats);
                    eval_expr(module, value, fold, cfg, cache, stats);
                }
            }
            if let Some(lits) = expansion {
                // Only the final array field of a table constructor keeps all
                // returns, so the replacement stays at the end.
                stats.evaluated += 1;
                entries.pop();
                entries.extend(lits.into_iter().map(TableEntry::Value));
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            eval_expr(module, cond, fold, cfg, cache, stats);
            eval_expr(module, then_body, fold, cfg, cache, stats);
            eval_expr(module, else_body, fold, cfg, cache, stats);
        }
        Expr::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPartIr::Expr(x) = p {
                    eval_expr(module, x, fold, cfg, cache, stats);
                }
            }
        }
        _ => {}
    }
}

/// The certified candidate an expression calls. Besides a local alias and a
/// closure literal, a read of a frozen table field names the closure stored
/// there, including a nested literal path such as `modules[57][2]`.
fn callee_candidate<'a>(func: &Expr, fold: &'a Fold<'_>) -> Option<&'a Candidate> {
    match func {
        Expr::Var(v) => fold.candidates.get(&CallKey::Var(*v)),
        Expr::Closure(fid) => fold.candidates.get(&CallKey::Closure(*fid)),
        Expr::Index(obj, key) => {
            // A one-level read of a table proven stable by the analysis facts
            // still resolves; the frozen model below covers the rest.
            if let (Expr::Var(table), Expr::Const(key)) = (obj.as_ref(), key.as_ref()) {
                if let Some(fid) = fold.facts.field_closure(*table, key) {
                    return fold.candidates.get(&CallKey::Closure(fid));
                }
            }
            let (root, path) = expr_path(func)?;
            if path.is_empty() {
                return None;
            }
            let fid = field_closure_at(fold.frozen.tables.get(&root)?, &path)?;
            fold.candidates.get(&CallKey::Closure(fid))
        }
        _ => None,
    }
}

fn fold_call_values(
    module: &Module,
    func: &mut Expr,
    args: &mut Vec<Expr>,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Folded> {
    // `factory(args)(payload)`: the callee is itself a call. Both argument
    // lists are folded to constants, then the factory runs and the returned
    // closure runs in the same sandbox. A failed proof falls through to the
    // ordinary path so the inner call can still be simplified.
    if let Some((inner_func, inner_args)) = returned_callee(func) {
        eval_values(module, inner_args, fold, cfg, cache, stats, None);
        eval_values(module, args, fold, cfg, cache, stats, None);
        if let Some(values) =
            fold_returned_call(module, inner_func, inner_args, args, fold, cache, stats)
        {
            return Some(values);
        }
    }
    eval_expr(module, func, fold, cfg, cache, stats);
    eval_values(module, args, fold, cfg, cache, stats, None);
    // `pcall(decoder, payload)`: the protected call of a certified pure
    // closure succeeds deterministically, so its result is `true` followed by
    // the closure's own returns. A raising call keeps its `false, message`
    // pair in place; the fold never guesses error text.
    if let Some(values) = fold_pcall(module, func, args, fold, cfg, cache, stats) {
        return Some(values);
    }
    // `local g = factory(42); g(payload)`: the factory is not the callee of
    // this call, but its single definition is known. A reusable closure was
    // certified when the map was built, so the call folds through the same
    // two-stage evaluation as the immediate form.
    if let Expr::Var(v) = func {
        if let Some(produced) = fold.produced.get(v) {
            if let Some(values) = fold_produced_call(module, produced, args, fold, cache, stats) {
                return Some(values);
            }
        }
    }
    let candidate = callee_candidate(func, fold)?;
    let mut literals = Vec::with_capacity(args.len());
    let mut bytes = 0usize;
    for a in args.iter() {
        let value = constant_argument(a)?;
        bytes += arg_size(&value);
        literals.push(value);
    }
    if bytes > MAX_ARGUMENT_BYTES {
        return None;
    }
    // A method receiver on a parameter was only proven to be a string library
    // call when that argument is a string. Folding a call with a table in that
    // position could invoke a user method that outlives the rewrite.
    if !candidate
        .string_params
        .iter()
        .all(|index| matches!(literals.get(*index), Some(ArgValue::Lit(Literal::Str(_)))))
    {
        return None;
    }
    let key = cache_key(&candidate.kind, &literals);
    let result = if let Some(hit) = cache.get(&key) {
        hit.clone()
    } else {
        let v = if cache.len() >= MAX_EVALUATIONS {
            None
        } else {
            let evaluated = match &candidate.kind {
                CandidateKind::Closure { fid, captures } => evaluate(
                    module,
                    *fid,
                    &literals,
                    captures,
                    cfg,
                    candidate.int_certificate.map(|(accumulator, _)| accumulator),
                ),
                CandidateKind::Chunk { source, env } => {
                    evaluate_chunk(source, env.as_deref(), &literals)
                }
            };
            evaluated.and_then(|evaluated| {
                if !certified_returns(candidate, &evaluated) {
                    return None;
                }
                Some(evaluated.values)
            })
        };
        if cache.len() < MAX_EVALUATIONS && v.as_ref().is_none_or(|values| cacheable(values)) {
            cache.insert(key, v.clone());
        }
        v
    };
    if result.is_none() {
        stats.failures += 1;
    }
    result
}

/// Fold `pcall(f, args...)` when `f` is a certified closure and the protected
/// call completes. The first argument list is re-used as the inner call, so
/// the candidate proof, the literal argument check and the cache all apply
/// unchanged. A call that raises is refused instead of reproducing the error
/// message, and a rebound `pcall` disables the fold through the pristine proof.
fn fold_pcall(
    module: &Module,
    func: &Expr,
    args: &[Expr],
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Folded> {
    // A rebound `pcall` would run a different function, and the whole module
    // is only proven when its libraries and folded globals are pristine.
    if !fold.libs.pristine {
        return None;
    }
    let path = fold.libs.path_of(func)?;
    let has_handler = match path.as_slice() {
        [only] if only.as_str() == "pcall" => false,
        [only] if only.as_str() == "xpcall" => true,
        _ => return None,
    };
    let (callee, rest) = args.split_first()?;
    // `xpcall` evaluates its message handler before the protected call, and a
    // successful call never runs it. Only an inert value may be elided;
    // indexing, a call or an operator could have an observable effect.
    let inner = if has_handler {
        let handler = rest.first()?;
        if !matches!(handler, Expr::Closure(_) | Expr::Var(_) | Expr::Const(_)) {
            return None;
        }
        &rest[1..]
    } else {
        rest
    };
    let mut inner_func = callee.clone();
    let mut inner_args = inner.to_vec();
    let values = fold_call_values(module, &mut inner_func, &mut inner_args, fold, cfg, cache, stats)?;
    let mut out = Vec::with_capacity(values.len() + 1);
    out.push(Expr::Const(Literal::Bool(true)));
    out.extend(values);
    Some(out)
}

/// Fold a call in a context that observes one value. A multi-return helper is
/// foldable only when the context truncates it.
fn fold_call(
    module: &Module,
    func: &mut Expr,
    args: &mut Vec<Expr>,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Expr> {
    let values = fold_call_values(module, func, args, fold, cfg, cache, stats)?;
    // The call is an operand, condition or index key here, so only its first
    // value is observed. Multi-value contexts go through eval_values, which
    // expands the returns instead.
    let first = values.into_iter().next()?;
    stats.evaluated += 1;
    Some(first)
}

/// Evaluate an expression list, allowing a trailing multi-return call to
/// expand in place. Only the final expression of a list keeps all returns in
/// Lua, so every earlier call goes through the truncating path.
fn eval_values(
    module: &Module,
    values: &mut Vec<Expr>,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
    targets: Option<usize>,
) {
    let Some((last, head)) = values.split_last_mut() else {
        return;
    };
    for e in head {
        eval_expr(module, e, fold, cfg, cache, stats);
    }
    let mut expansion = None;
    let mut is_call = false;
    match last {
        Expr::Call { func, args } => {
            is_call = true;
            // A decoder call is expanded in a trailing position; a library call
            // on constant arguments follows the same rule so a multi-return
            // member such as string.gsub keeps every value it produces.
            expansion = fold_call_values(module, func, args, fold, cfg, cache, stats)
                .or_else(|| fold_library_values(module, func, args, fold, cache));
        }
        Expr::MethodCall { obj, method, args } => {
            is_call = true;
            eval_expr(module, obj, fold, cfg, cache, stats);
            eval_values(module, args, fold, cfg, cache, stats, None);
            expansion = fold_library_method(module, obj, method, args, fold, cache);
        }
        _ => {}
    }
    if let Some(folded) = expansion {
        stats.evaluated += 1;
        values.pop();
        values.extend(folded);
    } else if !is_call {
        if let Some(last) = values.last_mut() {
            eval_expr(module, last, fold, cfg, cache, stats);
        }
    }
    // Lua evaluates every expression of the list and discards the values
    // beyond the target count, so a surplus entry may only be dropped when it
    // can neither take effect nor raise. A call or a raising operand stays in
    // the printed list; this keeps `pc = 1, note()` from losing its call.
    if let Some(n) = targets {
        while values.len() > n && values.last().is_some_and(value_is_discardable) {
            values.pop();
        }
    }
}

fn eval_table_entry(
    module: &Module,
    entry: &mut TableEntry,
    fold: &Fold<'_>,
    cfg: &baka_codegen::CodegenConfig,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) {
    match entry {
        TableEntry::Value(value) | TableEntry::Named { value, .. } => {
            eval_expr(module, value, fold, cfg, cache, stats);
        }
        TableEntry::Indexed { key, value } => {
            eval_expr(module, key, fold, cfg, cache, stats);
            eval_expr(module, value, fold, cfg, cache, stats);
        }
    }
}

/// A constant argument that may be a literal or a proven literal table.
fn constant_table_argument(
    e: &Expr,
    tables: &BTreeMap<VarId, Vec<(Literal, Literal)>>,
) -> Option<ArgValue> {
    if let Some(lit) = e.as_literal() {
        return Some(ArgValue::Lit(lit));
    }
    if let Some(pairs) = literal_table(e) {
        return Some(ArgValue::Table(pairs));
    }
    if let Expr::Var(v) = e {
        if let Some(pairs) = tables.get(v) {
            return Some(ArgValue::Table(
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), ConstValue::Lit(v.clone())))
                    .collect(),
            ));
        }
    }
    None
}

/// Fold a pristine read-only library call whose arguments are literals and
/// proven constant tables. Calls with only primitive arguments are handled by
/// constant propagation; this path exists for table arguments such as
/// `("abc"):gsub(".", map)`, and it executes the call in the same sandbox the
/// verifier uses instead of reimplementing library semantics here.
fn fold_library_values(
    module: &Module,
    func: &Expr,
    args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
) -> Option<Folded> {
    if !fold.libs.pristine {
        return None;
    }
    let path = fold.libs.path_of(func)?;
    fold_library_path(module, &path, args, fold, cache)
}

fn fold_library_method(
    module: &Module,
    obj: &Expr,
    method: &[u8],
    args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
) -> Option<Folded> {
    if !fold.libs.pristine || fold.metatables_reachable {
        return None;
    }
    // A method call on a literal string is the string library; any other
    // receiver has user-defined semantics. A local with a single literal
    // definition is the same proven value: constprop deliberately preserves a
    // receiver variable for error-origin text, so the method folder resolves
    // that one read itself instead of waiting for a substitution that never
    // happens.
    let receiver = match obj {
        Expr::Const(Literal::Str(text)) => text.clone(),
        Expr::Var(v) => match fold.literals.get(v) {
            Some(Literal::Str(text)) => text.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let name = std::str::from_utf8(method).ok()?;
    let path = vec!["string".to_string(), name.to_string()];
    let mut all: Vec<Expr> = Vec::with_capacity(args.len() + 1);
    all.push(Expr::Const(Literal::Str(receiver)));
    all.extend(args.iter().cloned());
    fold_library_path(module, &path, &all, fold, cache)
}

fn fold_library_path(
    module: &Module,
    path: &[String],
    args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
) -> Option<Folded> {
    if !LibraryKnowledge::call_is_foldable(path) {
        return None;
    }
    // A fresh-table member may retain an argument inside its result. That is
    // only replayable when the argument is a constructor written here: the
    // fold removes the call and with it the only reference to that table, so
    // the rebuilt nested constructor recreates a table no caller can alias. A
    // named constant table stays refused, because the result would share the
    // caller's live object.
    let fresh_args = args
        .iter()
        .all(|a| a.as_literal().is_some() || literal_table(a).is_some());
    let mut parsed = Vec::with_capacity(args.len());
    let mut values = Vec::with_capacity(args.len());
    let mut callbacks = Vec::new();
    let mut bytes = 0usize;
    for (index, a) in args.iter().enumerate() {
        if let Some((fid, captures)) = callback_argument(a, fold) {
            bytes += captures.iter().map(capture_size).sum::<usize>();
            if bytes > MAX_ARGUMENT_BYTES {
                return None;
            }
            let mut specs = Vec::with_capacity(captures.len());
            for capture in captures {
                specs.push(match capture {
                    Capture::Literal(v, lit) => {
                        baka_runtime::CallbackCapture::Literal(*v, lit.clone())
                    }
                    Capture::Table(v, pairs) => {
                        baka_runtime::CallbackCapture::Table(*v, flat_pairs(pairs)?)
                    }
                    Capture::Library(v, path) => {
                        baka_runtime::CallbackCapture::Library(*v, path.clone())
                    }
                    Capture::Helper(v, fid) => {
                        baka_runtime::CallbackCapture::Helper(*v, *fid)
                    }
                });
            }
            callbacks.push(baka_runtime::CallbackArg {
                index,
                fid,
                captures: specs,
            });
            values.push(Value::Nil);
            continue;
        }
        let arg = constant_table_argument(a, fold.tables)?;
        bytes += arg_size(&arg);
        if bytes > MAX_ARGUMENT_BYTES {
            return None;
        }
        values.push(arg_value(&arg)?);
        parsed.push(arg);
    }
    if callbacks.is_empty() {
        let key = library_cache_key(path, &parsed, fresh_args);
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        let result = (|| {
            let returns = baka_runtime::call_library_function(path, values, fold.libs.luau)?;
            fold_library_returns(path, fresh_args, &returns)
        })();
        if cache.len() < MAX_EVALUATIONS {
            cache.insert(key, result.clone());
        }
        result
    } else {
        let returns = baka_runtime::call_library_function_with_callbacks(
            module, path, values, &callbacks,
        )?;
        fold_library_returns(path, fresh_args, &returns)
    }
}

/// Convert the returns of a pristine library call. A primitive is always a
/// portable literal. A member that allocates a fresh table may also be
/// replayed as a constructor when every argument is a literal or a fresh
/// literal constructor: then the result graph holds no caller-visible
/// identity, and the constructor recreates exactly what the next evaluation of
/// the original call would. A shared node in the result (for example the same
/// table stored twice) is still refused by the expression builder.
fn fold_library_returns(path: &[String], fresh_args: bool, returns: &[Value]) -> Option<Folded> {
    if let Some(folded) = literal_folded(returns) {
        return Some(folded);
    }
    if !LibraryKnowledge::returns_fresh_table(path) || !fresh_args {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut bytes = 0usize;
    let mut out = Vec::with_capacity(returns.len());
    for value in returns {
        out.push(crate::region::value_expr(value, &mut seen, &mut bytes)?);
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

fn literal_returns(returns: &[Value]) -> Option<Vec<Literal>> {
    if returns.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(returns.len());
    for v in returns {
        out.push(primitive_literal(v)?);
    }
    Some(out)
}

/// Library members only ever return primitives. Keeping the conversion in one
/// place makes that proof explicit and lets the common cache hold expressions.
fn literal_folded(returns: &[Value]) -> Option<Folded> {
    literal_returns(returns).map(|lits| lits.into_iter().map(Expr::Const).collect())
}

/// A closure accepted as a callback by a pure library function. It must have
/// passed the same purity proof as a decoder: literal or pristine-library
/// captures, no global writes and only deterministic library calls.
fn callback_argument<'a>(e: &'a Expr, fold: &'a Fold<'_>) -> Option<(FuncId, &'a [Capture])> {
    match &callee_candidate(e, fold)?.kind {
        CandidateKind::Closure { fid, captures } => Some((*fid, captures.as_slice())),
        CandidateKind::Chunk { .. } => None,
    }
}

fn capture_size(capture: &Capture) -> usize {
    match capture {
        Capture::Literal(_, lit) => literal_size(lit),
        Capture::Table(_, pairs) => table_size(pairs),
        Capture::Library(_, path) => path.iter().map(|p| p.len() + 1).sum(),
        Capture::Helper(_, _) => 8,
    }
}

/// Cache key for a library fold. Every component is length-prefixed through
/// `key_bits`, so distinct argument lists cannot collide.
///
/// The freshness of the argument list is part of the key. A fresh literal
/// constructor and a named constant table with identical contents materialise
/// to the same values, but only the constructor is detached from caller state,
/// so a cached fold of one must never satisfy the other.
fn library_cache_key(path: &[String], args: &[ArgValue], fresh_args: bool) -> String {
    let mut key = String::from("lib");
    key.push(if fresh_args { '+' } else { '-' });
    for part in path {
        key.push('/');
        key.push_str(part);
    }
    for arg in args {
        key.push('|');
        match arg {
            ArgValue::Lit(l) => key.push_str(&l.key_bits()),
            ArgValue::Table(pairs) => {
                key.push('t');
                push_table_key(&mut key, pairs);
            }
        }
    }
    key
}

/// A call observed in a single-value context: parenthesised, an operator
/// operand, a condition or a non-final argument. Exactly one value must come
/// out, otherwise the call is left untouched.
fn fold_library_value(module: &Module, func: &Expr, args: &[Expr], fold: &Fold<'_>, cache: &mut FoldCache) -> Option<Expr> {
    let mut lits = fold_library_values(module, func, args, fold, cache)?;
    if lits.is_empty() {
        return None;
    }
    Some(lits.remove(0))
}

fn fold_library_method_value(
    module: &Module,
    obj: &Expr,
    method: &[u8],
    args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
) -> Option<Expr> {
    let mut lits = fold_library_method(module, obj, method, args, fold, cache)?;
    if lits.is_empty() {
        return None;
    }
    Some(lits.remove(0))
}

/// A truncated call keeps only its first return, exactly like Lua's
/// parenthesised call, so a multi-return member is foldable here.
fn fold_library_first(module: &Module, func: &Expr, args: &[Expr], fold: &Fold<'_>, cache: &mut FoldCache) -> Option<Expr> {
    let mut lits = fold_library_values(module, func, args, fold, cache)?;
    if lits.is_empty() {
        return None;
    }
    Some(lits.remove(0))
}

fn fold_library_method_first(
    module: &Module,
    obj: &Expr,
    method: &[u8],
    args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
) -> Option<Expr> {
    let mut lits = fold_library_method(module, obj, method, args, fold, cache)?;
    if lits.is_empty() {
        return None;
    }
    Some(lits.remove(0))
}

/// A callee that is itself a call, optionally wrapped in the truncation that
/// parenthesised or type-asserted syntax adds. This is exactly the shape
/// `factory(args)(payload)`; the inner call's function value is the callee.
fn returned_callee(e: &mut Expr) -> Option<(&mut Expr, &mut Vec<Expr>)> {
    let inner = match e {
        Expr::Truncate(inner) => inner.as_mut(),
        other => other,
    };
    match inner {
        Expr::Call { func, args } => Some((func.as_mut(), args)),
        _ => None,
    }
}

fn cache_key(kind: &CandidateKind, args: &[ArgValue]) -> String {
    let mut key = match kind {
        CandidateKind::Closure { fid, .. } => format!("f{fid}"),
        CandidateKind::Chunk { source, env } => {
            // Length-prefix the source so it cannot collide with argument text.
            let text = String::from_utf8_lossy(source);
            let mut key = format!("l{}:{}", text.len(), text);
            if let Some(env) = env {
                key.push_str(&format!("e{}", env.len()));
                for (k, v) in env {
                    key.push('<');
                    key.push_str(&k.key_bits());
                    key.push('=');
                    key.push_str(&v.key_bits());
                }
            }
            key
        }
    };
    for a in args {
        push_arg_key(&mut key, a);
    }
    key
}

fn push_arg_key(key: &mut String, a: &ArgValue) {
    key.push('|');
    match a {
        ArgValue::Lit(l) => key.push_str(&l.key_bits()),
        ArgValue::Table(pairs) => {
            key.push_str("t{");
            for (k, v) in pairs {
                key.push_str(&k.key_bits());
                key.push(':');
                push_const_key(key, v);
                key.push(',');
            }
            key.push('}');
        }
    }
}

fn push_table_key(key: &mut String, pairs: &[(Literal, ConstValue)]) {
    key.push('{');
    for (k, v) in pairs {
        key.push('<');
        key.push_str(&k.key_bits());
        key.push('=');
        push_const_key(key, v);
        key.push('>');
    }
    key.push('}');
}

fn push_const_key(key: &mut String, v: &ConstValue) {
    match v {
        ConstValue::Lit(l) => key.push_str(&l.key_bits()),
        ConstValue::Table(pairs) => {
            key.push('t');
            push_table_key(key, pairs);
        }
    }
}

fn returned_cache_key(
    fid: FuncId,
    mode: ReturnMode,
    outer: &[ArgValue],
    inner: &[ArgValue],
) -> String {
    let tag = match mode {
        ReturnMode::Fresh => 'f',
        ReturnMode::Probe => 'r',
    };
    let mut key = format!("r{tag}{fid}");
    for a in outer {
        push_arg_key(&mut key, a);
    }
    key.push('>');
    for a in inner {
        push_arg_key(&mut key, a);
    }
    key
}

fn arg_size(a: &ArgValue) -> usize {
    match a {
        ArgValue::Lit(l) => literal_size(l),
        ArgValue::Table(pairs) => table_size(pairs),
    }
}

fn table_size(pairs: &[(Literal, ConstValue)]) -> usize {
    32 + pairs
        .iter()
        .map(|(k, v)| literal_size(k) + const_size(v) + 16)
        .sum::<usize>()
}

fn const_size(v: &ConstValue) -> usize {
    match v {
        ConstValue::Lit(l) => literal_size(l),
        ConstValue::Table(pairs) => table_size(pairs),
    }
}

fn literal_size(l: &Literal) -> usize {
    match l {
        Literal::Str(s) => s.len(),
        _ => 8,
    }
}

/// Turn an expression into a compile-time argument. Only primitives and fully
/// literal table constructors qualify, and a constructor value may itself be
/// another constructor; anything with an observable evaluation or identity is
/// refused.
fn constant_argument(e: &Expr) -> Option<ArgValue> {
    if let Some(l) = e.as_literal() {
        return Some(ArgValue::Lit(l));
    }
    Some(ArgValue::Table(literal_table(e)?))
}

/// Flatten a fully literal table constructor into key/value pairs, applying
/// Lua's implicit array-part numbering. A value may be a nested constructor,
/// which is materialised as its own fresh table per evaluation; anything with
/// an observable evaluation or identity is refused.
///
/// Two shapes are refused on top of that. A `nil` list value (`{1, nil, 3}`)
/// sizes the constructor's array part, so `#` observes the hole even though no
/// key is stored there; the key/value pairs cannot express that border, so the
/// constructor is not modelled. A duplicate key (`{ "a", [1] = "b" }` or
/// `{ [1] = "a", [1.0] = "b" }`) leaves the final value to the constructor's
/// assignment order, which the manual leaves unspecified; the pair list would
/// have to invent an order, so it is refused instead.
fn literal_table(e: &Expr) -> Option<Vec<(Literal, ConstValue)>> {
    let entries = match e {
        Expr::Table(entries) => entries,
        _ => return None,
    };
    let mut pairs: Vec<(Literal, ConstValue)> = Vec::with_capacity(entries.len());
    let mut seen: BTreeSet<LuaKey> = BTreeSet::new();
    let mut index = 0i64;
    let mut record = |key: Literal, value: ConstValue, pairs: &mut Vec<(Literal, ConstValue)>| {
        let lookup = LuaKey::from_value(&literal_value(&key))?;
        if !seen.insert(lookup) {
            return None;
        }
        pairs.push((key, value));
        Some(())
    };
    for entry in entries {
        match entry {
            TableEntry::Value(v) => {
                let value = const_value(v)?;
                if matches!(value, ConstValue::Lit(Literal::Nil)) {
                    return None;
                }
                index += 1;
                record(Literal::Int(index), value, &mut pairs)?;
            }
            TableEntry::Named { name, value } => {
                record(Literal::Str(name.clone()), const_value(value)?, &mut pairs)?;
            }
            TableEntry::Indexed { key, value } => {
                let key = key.as_literal()?;
                if matches!(key, Literal::Nil) {
                    return None;
                }
                record(key, const_value(value)?, &mut pairs)?;
            }
        }
    }
    Some(pairs)
}

/// A table value is a literal or a nested literal constructor, recursively.
/// Every other expression has an observable evaluation or identity.
fn const_value(e: &Expr) -> Option<ConstValue> {
    if let Some(l) = e.as_literal() {
        return Some(ConstValue::Lit(l));
    }
    Some(ConstValue::Table(literal_table(e)?))
}

fn flat_pairs(pairs: &[(Literal, ConstValue)]) -> Option<Vec<(Literal, Literal)>> {
    pairs
        .iter()
        .map(|(key, value)| match value {
            ConstValue::Lit(lit) => Some((key.clone(), lit.clone())),
            ConstValue::Table(_) => None,
        })
        .collect()
}

/// Build the runtime value for a fully literal table, recursively creating a
/// fresh table for every nested constructor.
fn table_value(pairs: &[(Literal, ConstValue)]) -> Option<Value> {
    let mut table = Table::new();
    for (k, v) in pairs {
        let key = LuaKey::from_value(&literal_value(k))?;
        table.set(key, const_value_to_runtime(v)?);
    }
    Some(Value::Table(Rc::new(RefCell::new(table))))
}

fn const_value_to_runtime(v: &ConstValue) -> Option<Value> {
    match v {
        ConstValue::Lit(l) => Some(literal_value(l)),
        ConstValue::Table(pairs) => table_value(pairs),
    }
}

/// Record every table inside a captured value so a result that aliases one is
/// refused: the original program can still observe those tables through the
/// captured name, so rebuilding one as a fresh constructor would change its
/// identity.
fn note_capture_identity(value: &Value, seen: &mut BTreeSet<usize>, depth: u32) {
    if depth > MAX_PROBE_DEPTH {
        return;
    }
    let Value::Table(table) = value else {
        return;
    };
    if !seen.insert(Rc::as_ptr(table) as usize) {
        return;
    }
    let entries = table.borrow().entries();
    for (_, inner) in entries {
        note_capture_identity(&inner, seen, depth + 1);
    }
}

/// Build the runtime value for a compile-time argument.
fn arg_value(a: &ArgValue) -> Option<Value> {
    match a {
        ArgValue::Lit(l) => Some(literal_value(l)),
        ArgValue::Table(pairs) => table_value(pairs),
    }
}

/// Materialise a completed call's return values. Every returned value shares
/// one identity set and one byte budget, so a table shared between two returns
/// or a cycle inside one table is refused in addition to a table that aliases
/// a captured table.
fn materialise_returns(
    result: &baka_runtime::ExecResult,
    seen: &mut BTreeSet<usize>,
) -> Option<Folded> {
    if result.status != baka_runtime::RunStatus::Completed
        || result.returns.is_empty()
        || !result.simulated.is_empty()
    {
        return None;
    }
    let mut bytes = 0usize;
    let mut out = Vec::with_capacity(result.returns.len());
    for value in &result.returns {
        out.push(crate::region::value_expr(value, seen, &mut bytes)?);
    }
    Some(out)
}

/// Primitive-only result for a call whose table identity cannot be proven.
fn literal_values(result: &baka_runtime::ExecResult) -> Option<Folded> {
    all_literals(result).map(|values| values.into_iter().map(Expr::Const).collect())
}

/// Only primitive results are memoised. A table constructor can be large, and
/// the cache has room for many entries; a repeated table decode is re-evaluated
/// instead of being kept alive for the rest of the round.
fn cacheable(values: &[Expr]) -> bool {
    values.iter().all(|value| matches!(value, Expr::Const(_)))
}

fn evaluate(
    module: &Module,
    fid: FuncId,
    args: &[ArgValue],
    captures: &[Capture],
    _cfg: &baka_codegen::CodegenConfig,
    watch: Option<VarId>,
) -> Option<Evaluated> {
    // A captured table is caller-visible: the original program can still read
    // it through the captured name, so a result that is or contains it must
    // not be rebuilt as a distinct table. A literal-table argument is not:
    // only a fresh inline constructor reaches this point, the callee cannot
    // retain it (global writes, captured-table writes and escaping closures
    // are refused), and the call site has no other name for it, so its final
    // contents are the whole observable value.
    let mut seen = BTreeSet::new();
    let values: Vec<Value> = args.iter().map(arg_value).collect::<Option<Vec<_>>>()?;
    let mut captured: Vec<(VarId, Value)> = Vec::new();
    let mut libraries: Vec<(VarId, Vec<String>)> = Vec::new();
    let mut helpers: Vec<(VarId, FuncId)> = Vec::new();
    for capture in captures {
        match capture {
            Capture::Literal(v, lit) => captured.push((*v, literal_value(lit))),
            Capture::Table(v, pairs) => {
                let value = table_value(pairs)?;
                note_capture_identity(&value, &mut seen, 0);
                captured.push((*v, value));
            }
            Capture::Library(v, path) => libraries.push((*v, path.clone())),
            Capture::Helper(v, fid) => helpers.push((*v, *fid)),
        }
    }
    let config = baka_runtime::RuntimeConfig {
        max_steps: STEPS_PER_EVALUATION,
        trace: baka_runtime::TraceLevel::Off,
        capture_output: false,
        roblox: false,
        // Every compile-time evaluation runs under the strict text rule: a
        // default rendering of a table, function, buffer or other object
        // aborts the run instead of yielding an address. The literal filter
        // also rejects address-shaped text, but the runtime proof does not
        // depend on the output spelling and also covers a value derived from
        // the rendering, such as its length or a prefix.
        stable_strings: true,
        watch: watch.into_iter().collect(),
        ..Default::default()
    };
    let result = baka_runtime::call_module_function_with_captures(
        module,
        fid,
        values,
        &captured,
        &libraries,
        &helpers,
        &config,
    );
    let values = materialise_returns(&result, &mut seen)?;
    Some(Evaluated {
        values,
        monotone: result.watched_monotone,
    })
}

/// Collect every `return <closure>` in a function body. A return with any
/// other shape contributes nothing, so a factory that also returns a table or
/// a library member never reaches the two-stage fold.
fn returned_closures(block: &Block, out: &mut BTreeSet<FuncId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Return { values } => {
                if let [Expr::Closure(fid)] = values.as_slice() {
                    out.insert(*fid);
                }
            }
            StmtKind::Do(inner) => returned_closures(inner, out),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    returned_closures(inner, out);
                }
                if let Some(inner) = else_block {
                    returned_closures(inner, out);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => returned_closures(body, out),
            _ => {}
        }
    }
}

/// The closure a factory returns on every path, when the factory has exactly
/// one return statement and that statement returns exactly one closure.
///
/// The runtime refuses anything else, but the transform needs the shape before
/// it executes: a function that returns a library member must never be called
/// as if it were a factory, because the member could read time or randomness.
fn sole_returned_closure(func: &Function) -> Option<FuncId> {
    let mut returns = Vec::new();
    collect_return_shapes(&func.body, &mut returns);
    match returns.as_slice() {
        [Some(fid)] => Some(*fid),
        _ => None,
    }
}

fn collect_return_shapes(block: &Block, out: &mut Vec<Option<FuncId>>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Return { values } => out.push(match values.as_slice() {
                [Expr::Closure(fid)] => Some(*fid),
                _ => None,
            }),
            StmtKind::Do(inner) => collect_return_shapes(inner, out),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    collect_return_shapes(inner, out);
                }
                if let Some(inner) = else_block {
                    collect_return_shapes(inner, out);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => collect_return_shapes(body, out),
            _ => {}
        }
    }
}

/// How a call's table result may be rebuilt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReturnMode {
    /// The factory and the closure run once at this call site, so every table
    /// they create is created exactly once and a constructor preserves it.
    Fresh,
    /// The closure is stored and runs at several call sites. A table result is
    /// rebuilt only when a second call proves it is fresh.
    Probe,
}

/// Run a proven factory and call the single closure it returns with literal
/// arguments. Both stages share the sandbox that verifies the rewrite.
fn evaluate_returned(
    module: &Module,
    fid: FuncId,
    captures: &[Capture],
    outer: &[ArgValue],
    inner: &[ArgValue],
    mode: ReturnMode,
) -> Option<Folded> {
    let mut seen = BTreeSet::new();
    let outer_values: Vec<Value> = outer.iter().map(arg_value).collect::<Option<Vec<_>>>()?;
    let inner_values: Vec<Value> = inner.iter().map(arg_value).collect::<Option<Vec<_>>>()?;
    let mut captured: Vec<(VarId, Value)> = Vec::new();
    let mut libraries: Vec<(VarId, Vec<String>)> = Vec::new();
    let mut helpers: Vec<(VarId, FuncId)> = Vec::new();
    for capture in captures {
        match capture {
            Capture::Literal(v, lit) => captured.push((*v, literal_value(lit))),
            Capture::Table(v, pairs) => {
                let value = table_value(pairs)?;
                note_capture_identity(&value, &mut seen, 0);
                captured.push((*v, value));
            }
            Capture::Library(v, path) => libraries.push((*v, path.clone())),
            Capture::Helper(v, fid) => helpers.push((*v, *fid)),
        }
    }
    let config = baka_runtime::RuntimeConfig {
        max_steps: STEPS_PER_EVALUATION,
        trace: baka_runtime::TraceLevel::Off,
        capture_output: false,
        roblox: false,
        stable_strings: true,
        ..Default::default()
    };
    if mode == ReturnMode::Fresh {
        let result = baka_runtime::call_module_function_returning_closure_with_captures(
            module,
            fid,
            outer_values,
            &captured,
            &libraries,
            &helpers,
            inner_values,
            &config,
        );
        return materialise_returns(&result, &mut seen);
    }
    // The probe call observes a fresh copy of every inline table argument,
    // exactly as a second evaluation of the call site would.
    let second_inner_values: Vec<Value> =
        inner.iter().map(arg_value).collect::<Option<Vec<_>>>()?;
    let probe = baka_runtime::call_module_function_returning_closure_twice_with_captures(
        module,
        fid,
        outer_values,
        &captured,
        &libraries,
        &helpers,
        inner_values,
        second_inner_values,
        &config,
    );
    let Some(second) = probe.second.as_ref() else {
        // The probe exhausted the budget. Primitive values are still covered
        // by the static reuse proof; a table is not rebuilt without the
        // identity check.
        return literal_values(&probe.first);
    };
    // A reusable closure is a function of its arguments, so both calls must
    // observe the same primitive values. A difference means the certification
    // missed nondeterminism somewhere and nothing may be folded.
    if !same_observable_values(&probe.first.returns, second) {
        return None;
    }
    if let Some(values) = literal_values(&probe.first) {
        return Some(values);
    }
    // No table may be reachable from both calls: a shared table survives
    // between calls, so a constructor would give it a new identity.
    let first_tables = table_pointers(&probe.first.returns)?;
    let second_tables = table_pointers(second)?;
    if !first_tables.is_disjoint(&second_tables) {
        return None;
    }
    materialise_returns(&probe.first, &mut seen)
}

/// Compare two calls' return lists for the stored-closure reuse proof.
///
/// Tables are left to the identity probe that follows, so only non-table pairs
/// must be equal here. A position that changes kind between calls is a
/// nondeterministic result and fails.
fn same_observable_values(first: &[Value], second: &[Value]) -> bool {
    first.len() == second.len()
        && first.iter().zip(second).all(|(a, b)| match (a, b) {
            (Value::Table(_), Value::Table(_)) => true,
            _ => a.raw_eq(b),
        })
}

/// Every table reachable from a result list, by address.
///
/// A table that occurs in both of two calls is persistent state, because a
/// certified reusable closure keeps no other state between calls. Cycles and
/// repeated references terminate through the set. A graph larger than the
/// probe bound refuses by returning `None`.
fn table_pointers(values: &[Value]) -> Option<BTreeSet<usize>> {
    fn walk(value: &Value, out: &mut BTreeSet<usize>, depth: u32) -> bool {
        if depth >= MAX_PROBE_DEPTH {
            return false;
        }
        let Value::Table(table) = value else {
            return true;
        };
        let pointer = Rc::as_ptr(table) as usize;
        if !out.insert(pointer) {
            return true;
        }
        if out.len() > MAX_PROBE_TABLES {
            return false;
        }
        let borrowed = table.borrow();
        if borrowed.array.iter().any(|v| !walk(v, out, depth + 1)) {
            return false;
        }
        if borrowed.hash.values().any(|v| !walk(v, out, depth + 1)) {
            return false;
        }
        if let Some(metatable) = &borrowed.metatable {
            if !walk(&Value::Table(metatable.clone()), out, depth + 1) {
                return false;
            }
        }
        true
    }
    let mut out = BTreeSet::new();
    for value in values {
        if !walk(value, &mut out, 0) {
            return None;
        }
    }
    Some(out)
}

/// Fold `factory(args)(payload)` when the factory is a certified candidate
/// and its only return value is a closure. The outer argument list and the
/// inner argument list must both be compile-time constants.
fn fold_returned_call(
    module: &Module,
    inner_func: &Expr,
    inner_args: &[Expr],
    outer_args: &[Expr],
    fold: &Fold<'_>,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Folded> {
    let (fid, captures) = match &callee_candidate(inner_func, fold)?.kind {
        CandidateKind::Closure { fid, captures } => (*fid, captures),
        CandidateKind::Chunk { .. } => return None,
    };
    // Every return must be exactly this closure shape. A factory that also
    // returns a literal or a library member is not called here.
    sole_returned_closure(module.function(fid))?;
    let (outer, inner) = constant_factory_arguments(inner_args, outer_args)?;
    // The factory runs once in the original expression and the closure runs
    // once, so a table the closure returns was created exactly once too and a
    // constructor preserves its identity.
    fold_returned_values(module, fid, captures, &outer, &inner, ReturnMode::Fresh, cache, stats)
}

/// Fold a call through a local bound to a certified factory call.
///
/// The local was already proven reusable when the map was built: the returned
/// closure writes no captured state and every captured value is immutable.
fn fold_produced_call(
    module: &Module,
    produced: &Produced,
    args: &[Expr],
    _fold: &Fold<'_>,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Folded> {
    let (outer, inner) = constant_factory_arguments(&produced.factory_args, args)?;
    // The closure lives past the factory call, so a table it returns may be
    // the same table on every call. Rebuilding it per call site would change
    // identity, so a stored factory result stays primitive-only.
    fold_returned_values(
        module,
        produced.factory,
        &produced.captures,
        &outer,
        &inner,
        ReturnMode::Probe,
        cache,
        stats,
    )
}

/// Collect both argument lists as compile-time values. The factory parameters
/// come first, the closure payload second; every value must be a primitive
/// literal or a fully literal table constructor.
fn constant_factory_arguments(
    factory_args: &[Expr],
    call_args: &[Expr],
) -> Option<(Vec<ArgValue>, Vec<ArgValue>)> {
    let mut bytes = 0usize;
    let mut outer = Vec::with_capacity(factory_args.len());
    for arg in factory_args {
        let value = constant_argument(arg)?;
        bytes += arg_size(&value);
        outer.push(value);
    }
    let mut inner = Vec::with_capacity(call_args.len());
    for arg in call_args {
        let value = constant_argument(arg)?;
        bytes += arg_size(&value);
        inner.push(value);
    }
    if bytes > MAX_ARGUMENT_BYTES {
        return None;
    }
    Some((outer, inner))
}

fn fold_returned_values(
    module: &Module,
    fid: FuncId,
    captures: &[Capture],
    outer: &[ArgValue],
    inner: &[ArgValue],
    mode: ReturnMode,
    cache: &mut FoldCache,
    stats: &mut EvalStats,
) -> Option<Folded> {
    let key = returned_cache_key(fid, mode, outer, inner);
    let result = if let Some(hit) = cache.get(&key) {
        hit.clone()
    } else {
        let value = if cache.len() >= MAX_EVALUATIONS {
            None
        } else {
            evaluate_returned(module, fid, captures, outer, inner, mode)
        };
        if cache.len() < MAX_EVALUATIONS
            && value.as_ref().is_none_or(|values| cacheable(values))
        {
            cache.insert(key, value.clone());
        }
        value
    };
    if result.is_none() {
        stats.failures += 1;
    }
    result
}

/// A local bound to a certified factory call with literal arguments.
///
/// `local decoder = make(key)` followed by `decoder(payload)` is a common
/// obfuscated shape. Unlike the immediate `make(key)(payload)` form the closure
/// is created by a statement, so it may be called more than once. Such a call
/// folds only when the returned closure is reusable: it writes no captured
/// state and every value it captures is immutable.
struct Produced {
    factory: FuncId,
    captures: Vec<Capture>,
    /// The factory arguments from the definition site.
    factory_args: Vec<Expr>,
}

/// Resolve every local whose single definition is a call of a certified
/// factory returning exactly one closure. The definition arguments and the
/// returned closure are proven reusable here so a later call site only has to
/// supply literal payload arguments.
fn produced_closures(
    module: &Module,
    candidates: &BTreeMap<CallKey, Candidate>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    tables: &BTreeMap<VarId, Vec<(Literal, Literal)>>,
    aliases: &BTreeMap<VarId, Vec<String>>,
) -> BTreeMap<VarId, Produced> {
    let mut out = BTreeMap::new();
    for (var, writes) in defs {
        let [Some(Expr::Call { func, args })] = writes.as_slice() else {
            continue;
        };
        let candidate = match func.as_ref() {
            Expr::Var(v) => candidates.get(&CallKey::Var(*v)),
            Expr::Closure(fid) => candidates.get(&CallKey::Closure(*fid)),
            _ => None,
        };
        let Some(Candidate {
            kind: CandidateKind::Closure { fid: factory, captures },
            ..
        }) = candidate
        else {
            continue;
        };
        let Some(returned) = sole_returned_closure(module.function(*factory)) else {
            continue;
        };
        if !args.iter().all(|a| constant_argument(a).is_some()) {
            continue;
        }
        if !reusable_closure(
            module, returned, *factory, args, captures, defs, tables, candidates, aliases,
        ) {
            continue;
        }
        out.insert(
            *var,
            Produced {
                factory: *factory,
                captures: captures.clone(),
                factory_args: args.clone(),
            },
        );
    }
    out
}

/// Whether every function lexically inside `root` is reachable from it.
fn collect_subtree_functions(module: &Module, root: FuncId, out: &mut BTreeSet<FuncId>) {
    out.insert(root);
    let mut changed = true;
    while changed {
        changed = false;
        for f in &module.functions {
            if let Some(parent) = f.parent {
                if out.contains(&parent) && out.insert(f.id) {
                    changed = true;
                }
            }
        }
    }
}

fn capture_var(c: &Capture) -> VarId {
    match c {
        Capture::Literal(v, _)
        | Capture::Table(v, _)
        | Capture::Library(v, _)
        | Capture::Helper(v, _) => *v,
    }
}

/// Whether a block contains a call or a function reference the reuse proof
/// cannot trust.
///
/// A reusable closure must keep no state between calls and must be
/// deterministic. The assignment scan cannot see a call such as
/// `table.insert(t, v)` or `rawset(t, k, v)`, and a method form such as
/// `s:format("%p", t)` or `math:random()` reaches a banned function without a
/// resolvable call expression. A function passed as a value (`pcall(rawset,
/// t, k, v)`) has the same effect as calling it, and a dynamic library member
/// (`string[op](...)`) could name any member, so every such reference refuses
/// the proof.
fn reusable_call_is_unsafe(block: &Block, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    let mut unsafe_call = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if unsafe_call {
            return;
        }
        // A bare reference to a mutator or a nondeterministic function is an
        // escape even when this function is not the callee: it can be passed
        // to `pcall`, stored in a table or returned. A direct call such as
        // `table.insert(t, v)` is covered as well.
        if crate::library::path_with(aliases, e).is_some_and(|path| {
            crate::library::call_mutates(&path) || nondeterministic_path(&path)
        }) {
            unsafe_call = true;
            return;
        }
        match e {
            Expr::Call { func, .. } => {
                // An index into a standard library that does not resolve to a
                // constant path is a dynamic member: `string[op](...)` could
                // name any function. A constant key was already resolved and
                // checked above, so only an unresolved key refuses here.
                if crate::library::path_with(aliases, func).is_none() {
                    if let Expr::Index(obj, _) = func.as_ref() {
                        if crate::library::path_with(aliases, obj)
                            .is_some_and(|base| is_library_root(&base))
                        {
                            unsafe_call = true;
                        }
                    }
                }
            }
            Expr::MethodCall { obj, method, .. } => {
                let name = String::from_utf8_lossy(method).to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "format" | "dump" | "random" | "randomseed" | "time" | "clock" | "date"
                ) {
                    unsafe_call = true;
                    return;
                }
                if let Some(mut path) = crate::library::path_with(aliases, obj) {
                    path.push(name);
                    if crate::library::call_mutates(&path) || nondeterministic_path(&path) {
                        unsafe_call = true;
                    }
                }
            }
            _ => {}
        }
    });
    unsafe_call
}

/// Whether a resolved library path names a function whose result is not a
/// function of its arguments alone (time, randomness, iteration order or an
/// address-dependent rendering).
fn nondeterministic_path(path: &[String]) -> bool {
    let name = path.join(".").to_ascii_lowercase();
    BANNED_CALLS.iter().any(|b| *b == name) || name.starts_with("math.random") || name.starts_with("os.")
}

/// A path the standard library can resolve. `_G` is included because
/// `_G.string` is the same table as `string`; deeper dynamic access is
/// resolved by [`crate::library::path_with`] whenever the key is literal.
fn is_library_root(path: &[String]) -> bool {
    path.len() == 1
        && (crate::library::ROOTS.contains(&path[0].as_str()) || path[0] == "_G")
}

/// Prove that a factory's returned closure can be called any number of times
/// and always produce the same value for the same arguments.
fn reusable_closure(
    module: &Module,
    returned: FuncId,
    factory: FuncId,
    factory_args: &[Expr],
    captures: &[Capture],
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    tables: &BTreeMap<VarId, Vec<(Literal, Literal)>>,
    candidates: &BTreeMap<CallKey, Candidate>,
    aliases: &BTreeMap<VarId, Vec<String>>,
) -> bool {
    let mut subtree = BTreeSet::new();
    collect_subtree_functions(module, returned, &mut subtree);
    // State that survives a call is either an assignment to an outer variable
    // or a table store. Both are refused here: a decoder that keeps a counter
    // in an upvalue or fills a captured table must not be constant folded.
    let mut written: BTreeSet<VarId> = BTreeSet::new();
    for f in &subtree {
        let mut table_store = false;
        baka_analysis::walk::each_block(&module.function(*f).body, &mut |b| {
            for st in &b.stmts {
                let StmtKind::Assign { targets, .. } = &st.kind else {
                    continue;
                };
                for t in targets {
                    match t {
                        Place::Var(v) => {
                            written.insert(*v);
                        }
                        Place::Index { .. } => table_store = true,
                        Place::Global(_) => {}
                    }
                }
            }
        });
        if table_store {
            return false;
        }
    }
    for v in &written {
        if !subtree.contains(&module.var(*v).func) {
            return false;
        }
    }
    // The factory scan cannot see a returned closure's body, because every
    // closure is a separate function. Re-prove determinism and purity on each
    // function of the subtree: a banned call, an unknown global, a mutating
    // library call or a global/library write would make reuse unsound.
    let alias_vars: BTreeSet<VarId> = aliases.keys().copied().collect();
    for f in &subtree {
        let body = &module.function(*f).body;
        if has_banned_call(body, aliases) || has_unsafe_write(body, &alias_vars) {
            return false;
        }
        let mut bad_global = false;
        baka_analysis::walk::each_block_expr(body, &mut |e| {
            if let Expr::Global(name) = e {
                if !ALLOWED_GLOBALS.contains(&name.as_str())
                    && !ABORT_GLOBALS.contains(&name.as_str())
                {
                    bad_global = true;
                }
            }
        });
        if bad_global || reusable_call_is_unsafe(body, aliases) {
            return false;
        }
    }
    // Every value the subtree reads from outside must be immutable for the
    // whole program: a primitive literal, an established constant table, a
    // pristine library, or a certified helper closure.
    for f in &subtree {
        for up in &module.function(*f).upvalues {
            let owner = module.var(*up).func;
            if subtree.contains(&owner) {
                continue;
            }
            if !reusable_capture(
                module, *up, owner, factory, factory_args, captures, defs, tables, candidates, 0,
            ) {
                return false;
            }
        }
    }
    true
}

fn reusable_capture(
    module: &Module,
    var: VarId,
    owner: FuncId,
    factory: FuncId,
    factory_args: &[Expr],
    captures: &[Capture],
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    tables: &BTreeMap<VarId, Vec<(Literal, Literal)>>,
    candidates: &BTreeMap<CallKey, Candidate>,
    depth: u32,
) -> bool {
    if depth > 8 {
        return false;
    }
    if owner != factory {
        // A capture of the factory itself was already proven when the factory
        // candidate was collected. A literal, a constant table, a pristine
        // library path and a certified helper are all immutable here.
        return matches!(
            captures.iter().find(|c| capture_var(c) == var),
            Some(Capture::Literal(..))
                | Some(Capture::Table(..))
                | Some(Capture::Library(..))
                | Some(Capture::Helper(..))
        );
    }
    let f = module.function(factory);
    if let Some(index) = f.params.iter().position(|p| *p == var) {
        // A table argument is shared with the caller and can be mutated by it
        // between calls; only a primitive literal is reusable state.
        return match factory_args.get(index) {
            None => true,
            Some(arg) => matches!(constant_argument(arg), Some(ArgValue::Lit(_))),
        };
    }
    let Some(writes) = defs.get(&var) else {
        return false;
    };
    let [Some(expr)] = writes.as_slice() else {
        return false;
    };
    match expr {
        Expr::Const(_) => true,
        Expr::Global(g) => ALLOWED_GLOBALS.contains(&g.as_str()),
        Expr::Var(u) => reusable_capture(
            module,
            *u,
            module.var(*u).func,
            factory,
            factory_args,
            captures,
            defs,
            tables,
            candidates,
            depth + 1,
        ),
        Expr::Closure(fid) => {
            candidates.contains_key(&CallKey::Closure(*fid))
                || candidates.contains_key(&CallKey::Var(var))
        }
        Expr::Table(_) => tables.contains_key(&var),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => match inner.as_ref() {
            Expr::Const(_) => true,
            Expr::Global(g) => ALLOWED_GLOBALS.contains(&g.as_str()),
            Expr::Var(u) => reusable_capture(
                module,
                *u,
                module.var(*u).func,
                factory,
                factory_args,
                captures,
                defs,
                tables,
                candidates,
                depth + 1,
            ),
            Expr::Closure(fid) => {
                candidates.contains_key(&CallKey::Closure(*fid))
                    || candidates.contains_key(&CallKey::Var(var))
            }
            Expr::Table(_) => tables.contains_key(&var),
            _ => false,
        },
        _ => false,
    }
}

/// Prove that a local closure can run in the sandbox for a concrete literal
/// argument list and yield a value that is a function of its arguments and its
/// proven-literal captures alone.
///
/// This is the decoder form of [`reusable_closure`] without the candidate model:
/// the caller has already proven that every captured cell holds one literal at
/// every call, so the body only has to be pure and stateless. A body with a
/// loop, a store or a branch qualifies; a nested closure, a banned or mutating
/// library call, an unknown global, a write to an outer binding or a global, and
/// an index store through a table the body did not build do not.
pub(crate) fn reusable_body_ok(
    module: &Module,
    function: &Function,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    libs: &crate::library::LibraryKnowledge,
) -> bool {
    // The sandbox installs pristine stock globals, so the module must not have
    // changed a library table or the environment by any path this analysis
    // models.
    if !libs.pristine || !libs.environment_plain {
        return false;
    }
    let aliases = &libs.aliases;
    let alias_vars: BTreeSet<VarId> = aliases.keys().copied().collect();
    let mut ok = true;
    baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
        match e {
            // A closure can retain a local table or run later, outside the
            // sandbox; the decoder proof never needs one.
            Expr::Closure(_) => ok = false,
            Expr::Global(name) => {
                if !ALLOWED_GLOBALS.contains(&name.as_str())
                    && !ABORT_GLOBALS.contains(&name.as_str())
                {
                    ok = false;
                }
                // A metatable read exposes the library table behind a
                // primitive's `__index`, which a later store could replace.
                if name == "getmetatable" {
                    ok = false;
                }
            }
            _ => {}
        }
    });
    if !ok
        || has_banned_call(&function.body, aliases)
        || reusable_call_is_unsafe(&function.body, aliases)
        || has_unsafe_write(&function.body, &alias_vars)
    {
        return false;
    }
    // A write that would survive the call in the real program is discarded by
    // the sandbox. Only a local of this function and a table this function
    // builds from constructors may be mutated; anything else is state the
    // proof cannot reproduce.
    let mut writes_state = false;
    baka_analysis::walk::each_block(&function.body, &mut |block| {
        for stmt in &block.stmts {
            let StmtKind::Assign { targets, values } = &stmt.kind else {
                continue;
            };
            for target in targets {
                match target {
                    Place::Var(var) if module.var(*var).func != function.id => {
                        writes_state = true;
                    }
                    Place::Index { obj, .. } => match obj.as_ref() {
                        Expr::Var(root) if local_table_binding(module, defs, *root, 0) => {}
                        _ => writes_state = true,
                    },
                    _ => {}
                }
            }
            // A fresh table must never receive a library table: a later read
            // through that field would alias the shared library.
            if values
                .iter()
                .any(|value| crate::library::value_names_library(aliases, value))
            {
                writes_state = true;
            }
        }
    });
    !writes_state
}

/// Whether every write of a binding is a table constructor or another such
/// binding. An index store through it therefore reaches only a table the
/// function itself built, never a captured or library table.
fn local_table_binding(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    var: VarId,
    depth: u32,
) -> bool {
    if depth > 8 {
        return false;
    }
    let Some(writes) = defs.get(&var) else {
        return false;
    };
    !writes.is_empty()
        && writes.iter().all(|write| match write {
            Some(Expr::Table(_)) => true,
            Some(Expr::Var(source)) => {
                *source != var
                    && module.var(*source).func == module.var(var).func
                    && local_table_binding(module, defs, *source, depth + 1)
            }
            _ => false,
        })
}

/// Evaluate a proven-pure loaded chunk with literal call arguments.
///
/// The chunk runs as a main chunk with the arguments as varargs, which is what
/// calling the function returned by load does. Only a single primitive return
/// is folded: a multi-value chunk could be observed through the call position.
fn evaluate_chunk(
    source: &[u8],
    env: Option<&[(Literal, Literal)]>,
    args: &[ArgValue],
) -> Option<Evaluated> {
    let text = std::str::from_utf8(source).ok()?;
    let values: Vec<Value> = args.iter().map(arg_value).collect::<Option<Vec<_>>>()?;
    let result = match env {
        None => baka_runtime::call_chunk_with_args(text, values, &runtime_config())?,
        Some(pairs) => {
            let globals: Vec<(Value, Value)> = pairs
                .iter()
                .map(|(key, value)| Some((literal_value(key), literal_value(value))))
                .collect::<Option<Vec<_>>>()?;
            baka_runtime::call_chunk_with_globals(text, values, &globals, &runtime_config())?
        }
    };
    literal_values(&result).map(|values| Evaluated {
        values,
        monotone: BTreeSet::new(),
    })
}

fn runtime_config() -> baka_runtime::RuntimeConfig {
    baka_runtime::RuntimeConfig {
        max_steps: STEPS_PER_EVALUATION,
        trace: baka_runtime::TraceLevel::Off,
        capture_output: false,
        roblox: false,
        stable_strings: true,
        ..Default::default()
    }
}

/// All primitive return values of a completed call. Any non-primitive return
/// makes the whole result unfoldable: a later value could be observed by a
/// multi-value context.
fn all_literals(result: &baka_runtime::ExecResult) -> Option<Vec<Literal>> {
    if result.status != baka_runtime::RunStatus::Completed
        || result.returns.is_empty()
        || !result.simulated.is_empty()
    {
        return None;
    }
    let mut out = Vec::with_capacity(result.returns.len());
    for value in &result.returns {
        out.push(primitive_literal(value)?);
    }
    Some(out)
}

pub(crate) fn primitive_literal(value: &baka_runtime::Value) -> Option<Literal> {
    match value {
        Value::Nil => Some(Literal::Nil),
        Value::Bool(b) => Some(Literal::Bool(*b)),
        Value::Int(i) => Some(Literal::Int(*i)),
        // A NaN result has no literal spelling (see const_eval::num).
        Value::Num(n) if n.is_nan() => None,
        Value::Num(n) => Some(Literal::Num(*n)),
        Value::Str(s) => {
            // A stringified table or function carries an identity-dependent
            // address; it is not a stable constant.
            let text = String::from_utf8_lossy(s);
            if text.contains(": 0x") {
                return None;
            }
            Some(Literal::Str(s.to_vec()))
        }
        _ => None,
    }
}

pub(crate) fn literal_value(l: &Literal) -> Value {
    match l {
        Literal::Nil => Value::Nil,
        Literal::Bool(b) => Value::Bool(*b),
        Literal::Int(i) => Value::Int(*i),
        Literal::Num(n) => Value::Num(*n),
        Literal::Str(bytes) => Value::Str(std::rc::Rc::from(bytes.as_slice())),
    }
}

/// Prove that a closure with captures may be evaluated out of context.
///
/// Captures are only accepted when they name a local with exactly one write and
/// that write is a literal, a frozen table whose observed fields can be copied,
/// a pristine library alias, or another closure that passes this same proof. Because the binding
/// is never written again, the captured value is the same at every point after
/// the declaration. Anything else (parameters, mutable tables, loop variables)
/// is refused, and a cycle of helpers is refused by the visiting set.
///
/// Closures created inside the candidate body are checked separately by
/// [`callback_safety`]: they are only allowed when a library function calls
/// them during the same call and never retains them.
///
/// Deepest chain of nested pure helpers that may be materialised for one call.
const MAX_HELPER_DEPTH: usize = 8;

fn candidate_captures(
    module: &Module,
    fid: FuncId,
    bindings: &BTreeMap<VarId, Literal>,
    frozen: &FrozenModel,
    libraries: &BTreeMap<VarId, Vec<String>>,
    helpers: &BTreeMap<VarId, FuncId>,
    libs: &LibraryKnowledge,
    metatables_reachable: bool,
    strict: bool,
    sanitized: Option<&Block>,
) -> Option<Vec<Capture>> {
    // A captured frozen table is copied field by field. The projection covers
    // every read the candidate and its whole helper worklist can observe, so a
    // shared module table is not refused because of a field nobody reads.
    let worklist = capture_worklist(module, fid, helpers);
    let reads = merged_reads(&frozen.reads, &worklist);
    let projections = project_all(frozen, &reads);
    let mut visiting = BTreeSet::new();
    visiting.insert(fid);
    candidate_captures_inner(
        module,
        fid,
        bindings,
        frozen,
        &projections,
        libraries,
        helpers,
        libs,
        metatables_reachable,
        strict,
        sanitized,
        &mut visiting,
    )
}

fn candidate_captures_inner(
    module: &Module,
    fid: FuncId,
    bindings: &BTreeMap<VarId, Literal>,
    frozen: &FrozenModel,
    projections: &Projections,
    libraries: &BTreeMap<VarId, Vec<String>>,
    helpers: &BTreeMap<VarId, FuncId>,
    libs: &LibraryKnowledge,
    metatables_reachable: bool,
    strict: bool,
    sanitized: Option<&Block>,
    visiting: &mut BTreeSet<FuncId>,
) -> Option<Vec<Capture>> {
    let func = match module.functions.get(fid as usize) {
        Some(f) => f,
        None => return None,
    };
    // A vararg helper can be evaluated like any other pure helper: the
    // sandbox receives exactly the literal arguments the call site supplies,
    // so `...` is bound to the same values it would see at runtime. Only the
    // main chunk's varargs are runtime state; whole-program evaluation has
    // its own rule for those.
    // For a certified helper the iterator expression is cleared on this copy,
    // so `pairs` itself stays banned everywhere else in the body. The executed
    // module keeps the real loop and the returned Int is the certificate.
    let body = sanitized.unwrap_or(&func.body);
    // An upvalue that no longer occurs in the body has no effect on the call.
    // This happens after the table pass folds every read through a captured
    // literal table: the capture entry survives in the MIR, the use does not.
    let used = referenced_vars(func);
    // A closure created inside this body captures every visible cell from the
    // frame the candidate runs in, not only this function's own upvalues. Its
    // external reads must therefore be bound too, or the sandbox would silently
    // read nil where the real program read a constant. Including a dead nested
    // closure only makes the proof stricter, never wrong.
    let mut nested = BTreeSet::new();
    collect_nested_functions(module, fid, &mut nested);
    let mut subtree = nested.clone();
    subtree.insert(fid);
    let mut needed: BTreeSet<VarId> = func
        .upvalues
        .iter()
        .filter(|v| used.contains(*v))
        .copied()
        .collect();
    for child in &nested {
        for v in &module.function(*child).upvalues {
            if !subtree.contains(&module.var(*v).func) {
                needed.insert(*v);
            }
        }
    }
    // Two names of one table would materialise as two distinct tables in the
    // sandbox, and code that compares them would see a different program. A
    // single capture entry per table keeps identity exact.
    let mut table_roots: BTreeSet<VarId> = BTreeSet::new();
    let mut captures = Vec::with_capacity(needed.len());
    for v in &needed {
        if let Some(lit) = bindings.get(v) {
            captures.push(Capture::Literal(*v, lit.clone()));
        } else if frozen.contains(*v) {
            // The projection is the exact set of fields this candidate can
            // observe. A field that could not be copied refuses the capture.
            if let Some(pairs) = projections.ok.get(v) {
                if !table_roots.insert(frozen.canonical(*v)) {
                    return None;
                }
                captures.push(Capture::Table(*v, pairs.clone()));
            } else if projections.unread.contains(v) {
                // The name is captured by a closure that never reads it. An
                // empty table keeps the cell bound without inventing a value
                // any evaluated code could observe.
                captures.push(Capture::Table(*v, Vec::new()));
            } else {
                return None;
            }
        } else if let Some(path) = libraries.get(v) {
            // Without the pristine proof every library path may name a replaced
            // function or table, so no captured member may be evaluated.
            if strict {
                return None;
            }
            // The environment table is not a library: a closure that reads a
            // field of it may observe any global, and the sandbox environment
            // is not the host's. Refuse exactly as for a literal `_G` read.
            if path.len() == 1 && path[0] == "_G" {
                return None;
            }
            captures.push(Capture::Library(*v, path.clone()));
        } else if let Some(helper) = helpers.get(v) {
            // A captured closure is only usable when the helper itself is
            // provably pure. The sandbox materialises it from the same module,
            // so the helper may call further helpers, the standard library and
            // its own literal captures. The visiting set refuses recursion:
            // a self-referential helper could run forever and is not a decoder.
            if visiting.len() >= MAX_HELPER_DEPTH || !visiting.insert(*helper) {
                return None;
            }
            let nested = candidate_captures_inner(
                module,
                *helper,
                bindings,
                frozen,
                projections,
                libraries,
                helpers,
                libs,
                metatables_reachable,
                strict,
                None,
                visiting,
            );
            visiting.remove(helper);
            let nested = nested?;
            // The helper creates closures of its own; the same synchronous
            // callback proof as for the outer candidate applies to its body.
            callback_safety(
                module,
                module.functions.get(*helper as usize)?,
                bindings,
                libs,
                metatables_reachable,
                strict,
                0,
                None,
                false,
            )?;
            captures.push(Capture::Helper(*v, *helper));
            captures.extend(nested);
        } else {
            return None;
        }
    }
    let mut ok = true;
    let mut scan = |e: &Expr| {
        if let Expr::Global(g) = e {
            // Without the pristine proof every global is a mutable name: the
            // program could have replaced `type`, `assert` or a library table
            // through an environment it obtained at run time. Only `error`
            // stays, because reaching it aborts the evaluation instead of
            // producing a value the fold could use.
            let abort = ABORT_GLOBALS.contains(&g.as_str());
            if !abort && (strict || !ALLOWED_GLOBALS.contains(&g.as_str())) {
                ok = false;
            }
        }
    };
    baka_analysis::walk::each_block_expr(body, &mut scan);
    if !ok {
        return None;
    }
    let mut aliases = library_aliases(&[func]);
    aliases.extend(captures.iter().filter_map(|c| match c {
        Capture::Library(v, _) => Some(*v),
        Capture::Literal(_, _) | Capture::Table(_, _) | Capture::Helper(_, _) => None,
    }));
    if has_unsafe_write(body, &aliases) {
        return None;
    }
    if has_banned_call(body, libraries) || has_global_argument(body) {
        return None;
    }
    Some(captures)
}

/// Standard-library functions that invoke a function argument during the call
/// and never retain it.
const SYNCHRONOUS_CALLBACKS: &[&str] = &["string.gsub", "pcall", "xpcall", "table.sort"];

/// Prove that every closure in a candidate body is used only as a synchronous
/// callback, and that each callback body is deterministic and free of writes
/// that outlive the call.
///
/// A closure created by a folded call must not escape: it could capture a value
/// or a table and be invoked later, after the rewrite removed its creation.
/// Immediate invocation and an argument to one of SYNCHRONOUS_CALLBACKS are the
/// only positions where the callee observes the closure and drops it before
/// returning. The returned set names parameters of this function that are used
/// as a string method receiver, so the fold site can require them to be literal
/// strings.
fn callback_safety(
    module: &Module,
    func: &Function,
    bindings: &BTreeMap<VarId, Literal>,
    libs: &LibraryKnowledge,
    metatables_reachable: bool,
    strict: bool,
    depth: u32,
    sanitized: Option<&Block>,
    allow_returned: bool,
) -> Option<BTreeSet<usize>> {
    if depth > 8 {
        return None;
    }
    // A certified reduction helper clears its sanctioned iterator expression
    // on this copy, so `pairs` is not counted as a banned call for that loop.
    let body = sanitized.unwrap_or(&func.body);
    let mut seen = BTreeSet::new();
    let mut allowed = BTreeSet::new();
    let mut string_params = BTreeSet::new();
    let mut ok = true;
    baka_analysis::walk::each_block_expr(body, &mut |e| match e {
        Expr::Closure(fid) => {
            seen.insert(*fid);
        }
        Expr::Call { func: callee, args } => {
            let synchronous = callback_callee(libs, callee);
            if let Expr::Closure(fid) = callee.as_ref() {
                allowed.insert(*fid);
            }
            for arg in args {
                if let Expr::Closure(fid) = arg {
                    if synchronous {
                        allowed.insert(*fid);
                    } else {
                        ok = false;
                    }
                }
            }
        }
        // A method is resolved through a shared metatable. Without the pristine
        // library proof the string table that backs every string method, or the
        // metatable itself, may have been replaced by the program, so the
        // sandbox would call a different function.
        Expr::MethodCall { .. } if strict => ok = false,
        Expr::MethodCall { obj, method, args } => {
            let method = String::from_utf8_lossy(method);
            for arg in args {
                let Expr::Closure(fid) = arg else {
                    continue;
                };
                // A method is only known to be the string library member when
                // the receiver is provably a string and the shared string
                // metatable cannot have been reached by the module.
                if metatables_reachable || method != "gsub" {
                    ok = false;
                    continue;
                }
                match receiver_proof(obj, func, bindings) {
                    Some(None) => {
                        allowed.insert(*fid);
                    }
                    Some(Some(index)) => {
                        string_params.insert(index);
                        allowed.insert(*fid);
                    }
                    None => ok = false,
                }
            }
        }
        _ => {}
    });
    // A factory returns its closure to the caller. That is safe only when the
    // caller is the immediate invocation this evaluator folds, so the flag is
    // set for the outer candidate and never for a nested callback.
    if allow_returned {
        let mut returned = BTreeSet::new();
        returned_closures(body, &mut returned);
        allowed.extend(returned);
    }
    if !ok || !seen.is_subset(&allowed) {
        return None;
    }
    let mut globals_ok = true;
    baka_analysis::walk::each_block_expr(body, &mut |e| {
        if let Expr::Global(g) = e {
            let abort = ABORT_GLOBALS.contains(&g.as_str());
            if !abort && (strict || !ALLOWED_GLOBALS.contains(&g.as_str())) {
                globals_ok = false;
            }
        }
    });
    if !globals_ok
        || has_banned_call(body, &libs.aliases)
        || has_unsafe_write(body, &BTreeSet::new())
    {
        return None;
    }
    for fid in allowed {
        let nested = module.functions.get(fid as usize)?;
        callback_safety(
            module,
            nested,
            bindings,
            libs,
            metatables_reachable,
            strict,
            depth + 1,
            None,
            false,
        )?;
    }
    Some(string_params)
}

fn callback_callee(libs: &LibraryKnowledge, callee: &Expr) -> bool {
    let path = crate::library::path_with(&libs.aliases, callee)
        .or_else(|| call_name(callee).map(|name| vec![name]));
    path.map(|path| SYNCHRONOUS_CALLBACKS.contains(&path.join(".").as_str()))
        .unwrap_or(false)
}

/// Whether a method receiver is provably a string.
///
/// Some(None) proves the value is a string from a literal or a string library
/// result. Some(Some(index)) proves it only if the caller supplies a string at
/// that parameter position, which Candidate::string_params enforces at the fold
/// site. None means the receiver type is unknown.
fn receiver_proof(
    receiver: &Expr,
    func: &Function,
    bindings: &BTreeMap<VarId, Literal>,
) -> Option<Option<usize>> {
    if is_provably_string(receiver, bindings) {
        return Some(None);
    }
    if let Expr::Var(v) = receiver {
        if let Some(index) = func.params.iter().position(|p| p == v) {
            return Some(Some(index));
        }
    }
    None
}

fn is_provably_string(e: &Expr, bindings: &BTreeMap<VarId, Literal>) -> bool {
    match e {
        Expr::Const(Literal::Str(_)) | Expr::Interp(_) => true,
        Expr::Var(v) => matches!(bindings.get(v), Some(Literal::Str(_))),
        Expr::Binary { op: baka_parser::BinOp::Concat, lhs, rhs } => {
            is_provably_string(lhs, bindings) && is_provably_string(rhs, bindings)
        }
        Expr::Call { func, .. } => string_library_member(func),
        Expr::MethodCall { obj, method, .. } => {
            let method = String::from_utf8_lossy(method);
            is_provably_string(obj, bindings)
                && matches!(&*method, "sub" | "rep" | "gsub" | "lower" | "upper" | "reverse")
        }
        Expr::TypeAssert(inner, _) | Expr::Truncate(inner) => is_provably_string(inner, bindings),
        _ => false,
    }
}

fn string_library_member(func: &Expr) -> bool {
    match func {
        Expr::Index(obj, key) => {
            matches!(obj.as_ref(), Expr::Global(name) if name == "string")
                && matches!(
                    key.as_ref(),
                    Expr::Const(Literal::Str(name))
                        if matches!(name.as_slice(), b"sub" | b"rep" | b"gsub" | b"char" | b"lower" | b"upper" | b"reverse")
                )
        }
        _ => false,
    }
}

/// Every variable that occurs as a read or a write inside a function body.
/// Upvalues absent from this set are dead and need no binding.
fn referenced_vars(func: &Function) -> BTreeSet<VarId> {
    let mut used = BTreeSet::new();
    baka_analysis::walk::each_block_expr(&func.body, &mut |e| {
        if let Expr::Var(v) = e {
            used.insert(*v);
        }
    });
    baka_analysis::walk::each_block(&func.body, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Assign { targets, .. } = &st.kind {
                for t in targets {
                    if let Place::Var(v) = t {
                        used.insert(*v);
                    }
                }
            }
        }
    });
    used
}

/// Every function created lexically inside `parent`, recursively. The walk
/// does not enter closure bodies, so each discovered closure is scanned in
/// turn.
fn collect_nested_functions(module: &Module, parent: FuncId, out: &mut BTreeSet<FuncId>) {
    let mut children = BTreeSet::new();
    baka_analysis::walk::each_block_expr(&module.function(parent).body, &mut |e| {
        if let Expr::Closure(fid) = e {
            children.insert(*fid);
        }
    });
    for child in children {
        if out.insert(child) {
            collect_nested_functions(module, child, out);
        }
    }
}

/// Locals with exactly one literal definition. Shared with the table pass in
/// spirit: a binding that is written once to a literal is constant everywhere
/// it is in scope.
fn constant_bindings(module: &Module) -> BTreeMap<VarId, Literal> {
    let defs = crate::library::collect_definitions(module);
    let mut out = BTreeMap::new();
    for (v, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        if let Some(Some(Expr::Const(lit))) = writes.first() {
            out.insert(*v, lit.clone());
        }
    }
    // A name assigned once from a constant binding is the same constant. This
    // is what a decoder sees when it captures `local key = K` instead of `K`
    // itself; the alias pass keeps the value available under both names.
    loop {
        let mut changed = false;
        for (v, writes) in &defs {
            if out.contains_key(v) || writes.len() != 1 {
                continue;
            }
            let Some(Some(Expr::Var(src))) = writes.first() else {
                continue;
            };
            if let Some(lit) = out.get(src).cloned() {
                out.insert(*v, lit);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    out
}

/// A field key with Lua equality: an integral float and an integer name the
/// same key, and a NaN is not a key at all.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FieldKey {
    Bool(bool),
    Int(i64),
    Num(u64),
    Str(Vec<u8>),
}

fn field_key(literal: &Literal) -> Option<FieldKey> {
    match literal {
        Literal::Nil => None,
        Literal::Bool(b) => Some(FieldKey::Bool(*b)),
        Literal::Int(i) => Some(FieldKey::Int(*i)),
        Literal::Num(n) => {
            if n.is_nan() {
                None
            } else if let Some(i) = baka_ir::num::float_to_int(*n) {
                Some(FieldKey::Int(i))
            } else {
                Some(FieldKey::Num(n.to_bits()))
            }
        }
        Literal::Str(s) => Some(FieldKey::Str(s.clone())),
    }
}

fn field_slot(fields: &FieldTable, key: &Literal) -> Option<usize> {
    let wanted = field_key(key)?;
    fields
        .iter()
        .position(|(stored, _)| field_key(stored).as_ref() == Some(&wanted))
}

fn field_at<'a>(fields: &'a FieldTable, path: &[FieldKey]) -> Option<&'a Field> {
    let (first, rest) = path.split_first()?;
    let (_, value) = fields
        .iter()
        .find(|(stored, _)| field_key(stored).as_ref() == Some(first))?;
    if rest.is_empty() {
        return Some(value);
    }
    match value {
        Field::Table(inner) => field_at(inner, rest),
        Field::Lit(_) | Field::Closure(_) | Field::Other => None,
    }
}

fn integer_literal(literal: &Literal) -> Option<i64> {
    match literal {
        Literal::Int(i) => Some(*i),
        Literal::Num(n) => baka_ir::num::float_to_int(*n),
        _ => None,
    }
}

/// The fields of a table constructor whose keys are all literal. A trailing
/// call or vararg expands to an unknown number of fields, a computed key
/// depends on runtime state and a duplicate key leaves the final value to an
/// unspecified assignment order. Nil-valued positional fields are holes whose
/// length a copied table could not reproduce. Every such shape is refused
/// instead of guessed.
fn constructor_model(entries: &[TableEntry]) -> Option<FieldTable> {
    if matches!(
        entries.last(),
        Some(TableEntry::Value(
            Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg
        ))
    ) {
        return None;
    }
    // " { 10, [1] = 20 } " stores 20 in Luau and 10 in PUC Lua, because Lua
    // flushes the buffered list after the keyed field. Refuse the collision.
    let list = entries
        .iter()
        .filter(|entry| matches!(entry, TableEntry::Value(_)))
        .count() as i64;
    for entry in entries {
        if let TableEntry::Indexed { key, .. } = entry {
            if let Some(index) = key.as_literal().as_ref().and_then(integer_literal) {
                if (1..=list).contains(&index) {
                    return None;
                }
            }
        }
    }
    let mut fields: FieldTable = Vec::new();
    let mut seen: BTreeSet<LuaKey> = BTreeSet::new();
    let mut next = 1i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Named { name, value } => (Literal::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => (key.as_literal()?, value),
            TableEntry::Value(value) => {
                if matches!(value, Expr::Const(Literal::Nil)) {
                    return None;
                }
                let index = next;
                next = next.checked_add(1)?;
                (Literal::Int(index), value)
            }
        };
        if field_key(&key).is_none() {
            return None;
        }
        let lookup = LuaKey::from_value(&literal_value(&key))?;
        if !seen.insert(lookup) {
            return None;
        }
        if let Some(value) = field_value(value) {
            fields.push((key, value));
        }
    }
    Some(fields)
}

/// Classify a field value. A literal is materialisable; a constructor keeps its
/// fields so a nested read can be projected; a closure is remembered for a
/// direct field call; anything else is present but cannot be materialised. A
/// nil value means the key is absent.
fn field_value(e: &Expr) -> Option<Field> {
    match e {
        Expr::Const(Literal::Nil) => None,
        Expr::Const(lit) => Some(Field::Lit(lit.clone())),
        Expr::Table(entries) => Some(match constructor_model(entries) {
            Some(fields) => Field::Table(fields),
            None => Field::Other,
        }),
        Expr::Closure(fid) => Some(Field::Closure(*fid)),
        _ => Some(Field::Other),
    }
}

/// Install a field at a literal path. Every intermediate step must already be
/// a modelled table, so a store into a value that is not a constructor cannot
/// create a shape the model did not see. Returns None when the store is not a
/// construction step.
fn set_field_path(fields: &mut FieldTable, path: &[Literal], value: Option<Field>) -> Option<()> {
    let (key, rest) = path.split_first()?;
    if field_key(key).is_none() {
        return None;
    }
    let index = match field_slot(fields, key) {
        Some(index) => index,
        None => {
            if rest.is_empty() {
                if let Some(value) = value {
                    fields.push((key.clone(), value));
                }
                return Some(());
            }
            return None;
        }
    };
    if rest.is_empty() {
        match value {
            Some(value) => fields[index].1 = value,
            None => {
                fields.remove(index);
            }
        }
        return Some(());
    }
    match &mut fields[index].1 {
        Field::Table(inner) => set_field_path(inner, rest, value),
        Field::Lit(_) | Field::Closure(_) | Field::Other => None,
    }
}

fn set_field_path_keys(fields: &mut FieldTable, path: &[FieldKey], value: Field) -> Option<()> {
    let (first, rest) = path.split_first()?;
    let index = fields
        .iter()
        .position(|(stored, _)| field_key(stored).as_ref() == Some(first))?;
    if rest.is_empty() {
        fields[index].1 = value;
        return Some(());
    }
    match &mut fields[index].1 {
        Field::Table(inner) => set_field_path_keys(inner, rest, value),
        Field::Lit(_) | Field::Closure(_) | Field::Other => None,
    }
}

fn place_path(place: &Place) -> Option<(VarId, Vec<Literal>)> {
    match place {
        Place::Index { obj, key } => {
            let key = key.as_literal()?;
            let (var, mut path) = expr_path(obj)?;
            path.push(key);
            Some((var, path))
        }
        Place::Var(_) | Place::Global(_) => None,
    }
}

/// The root local and the literal keys of an index chain ("t.a[1].b").
fn expr_path(e: &Expr) -> Option<(VarId, Vec<Literal>)> {
    match e {
        Expr::Var(v) => Some((*v, Vec::new())),
        Expr::Index(obj, key) => {
            let key = key.as_literal()?;
            let (var, mut path) = expr_path(obj)?;
            path.push(key);
            Some((var, path))
        }
        _ => None,
    }
}

fn mentions_local(e: &Expr, var: VarId) -> bool {
    let mut found = false;
    baka_analysis::walk::each_expr(e, &mut |e| {
        if matches!(e, Expr::Var(v) if *v == var) {
            found = true;
        }
    });
    found
}

fn block_has_goto(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |inner| {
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

/// A table whose fields are fixed by its constructor and the constant stores
/// directly after it, and which the whole program only ever reads through
/// literal keys or the length operator. The table cannot be mutated after the
/// prefix, so a decoder closure may evaluate against a private copy of the
/// fields it reads.
#[derive(Default)]
struct FrozenModel {
    tables: BTreeMap<VarId, FieldTable>,
    aliases: BTreeMap<VarId, VarId>,
    /// Statement offsets of the construction stores, which are part of the
    /// declaration rather than a later mutation.
    allowed: BTreeMap<VarId, BTreeSet<u32>>,
    /// Every observation of every frozen table per function. A candidate is
    /// evaluated against the union of the reads of its whole helper worklist.
    reads: FrozenReads,
}

impl FrozenModel {
    fn canonical(&self, v: VarId) -> VarId {
        self.aliases.get(&v).copied().unwrap_or(v)
    }

    fn contains(&self, v: VarId) -> bool {
        self.tables.contains_key(&v)
    }

    fn is_allowed(&self, v: VarId, span: u32) -> bool {
        self.allowed
            .get(&self.canonical(v))
            .is_some_and(|spans| spans.contains(&span))
    }
}

/// Resolve "local u = t" chains to the constructor binding. A binding qualifies
/// only when its single definition is a bare read of a modelled table or of
/// another proven alias, so no branch, call or store can change what it names.
fn collect_table_aliases(
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    roots: &BTreeMap<VarId, FieldTable>,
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

/// Build the frozen-table model for the module.
///
/// A table qualifies when its single definition is a constructor whose keys
/// are literal and every following statement of the same block is a store into
/// a literal path of that table. The prefix runs before any other statement,
/// so no observer can see a partial table. After the prefix every use in the
/// whole module must be a literal-key read, a length read or a read-only
/// library argument; aliases are followed, and a bare value use, a call with
/// the table as an argument, or a store through it discards the model.
fn frozen_model(module: &Module, libs: &LibraryKnowledge) -> FrozenModel {
    let defs = crate::library::collect_definitions(module);
    let mut tables: BTreeMap<VarId, FieldTable> = BTreeMap::new();
    let mut allowed: BTreeMap<VarId, BTreeSet<u32>> = BTreeMap::new();
    let mut goto_functions = BTreeSet::new();
    for function in &module.functions {
        if block_has_goto(&function.body) {
            goto_functions.insert(function.id);
        }
    }
    for function in &module.functions {
        if goto_functions.contains(&function.id) {
            continue;
        }
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for (index, st) in block.stmts.iter().enumerate() {
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    if tables.contains_key(var) || module.env == Some(*var) {
                        continue;
                    }
                    let Some(writes) = defs.get(var) else {
                        continue;
                    };
                    if writes.len() != 1 {
                        continue;
                    }
                    let Some(Expr::Table(entries)) = values.get(slot) else {
                        continue;
                    };
                    let Some(mut fields) = constructor_model(entries) else {
                        continue;
                    };
                    let mut spans = BTreeSet::new();
                    for later in &block.stmts[index + 1..] {
                        let StmtKind::Assign { targets, values } = &later.kind else {
                            break;
                        };
                        let ([place], [value]) = (targets.as_slice(), values.as_slice()) else {
                            break;
                        };
                        let Some((target, path)) = place_path(place) else {
                            break;
                        };
                        if target != *var || mentions_local(value, *var) {
                            break;
                        }
                        if set_field_path(&mut fields, &path, field_value(value)).is_none() {
                            break;
                        }
                        spans.insert(later.span.start);
                    }
                    tables.insert(*var, fields);
                    allowed.insert(*var, spans);
                }
            }
        });
    }
    if tables.is_empty() {
        return FrozenModel::default();
    }
    let aliases = collect_table_aliases(&defs, &tables);
    let mut models = tables.clone();
    for (alias, root) in &aliases {
        if let Some(fields) = tables.get(root) {
            models.insert(*alias, fields.clone());
        }
    }
    let mut model = FrozenModel {
        tables: models,
        aliases,
        allowed,
        reads: FrozenReads::default(),
    };
    let mut escaped = BTreeSet::new();
    for function in &module.functions {
        scan_table_escapes_block(&function.body, &model, libs, &mut escaped);
    }
    if !escaped.is_empty() {
        let roots: BTreeSet<VarId> = escaped.iter().map(|v| model.canonical(*v)).collect();
        let stale: Vec<VarId> = model
            .tables
            .keys()
            .copied()
            .filter(|v| roots.contains(&model.canonical(*v)))
            .collect();
        for v in stale {
            model.tables.remove(&v);
        }
    }
    // A nested table stored in a field may be observed as a value elsewhere,
    // for example a local alias followed by a write through that alias. The
    // outer table is still only read through the root, so the model stays and
    // the nested field becomes unmaterialisable.
    let nested = scan_value_uses(module, &model);
    for (root, path) in &nested {
        let canonical = model.canonical(*root);
        let names: Vec<VarId> = model
            .tables
            .keys()
            .copied()
            .filter(|v| model.canonical(*v) == canonical)
            .collect();
        for v in names {
            if let Some(fields) = model.tables.get_mut(&v) {
                let _ = set_field_path_keys(fields, path, Field::Other);
            }
        }
    }
    let reads = frozen_reads(module, &model);
    model.reads = reads;
    model
}

/// Derive the fully literal tables used as compile-time call arguments from
/// the frozen model. A table with any non-literal field is not a constant
/// value: the caller could observe the field, and a flat copy cannot reproduce
/// a closure, a nested table or an unknown value.
fn constant_tables(model: &FrozenModel) -> BTreeMap<VarId, Vec<(Literal, Literal)>> {
    let mut out = BTreeMap::new();
    for (var, fields) in &model.tables {
        let pairs: Option<Vec<(Literal, Literal)>> = fields
            .iter()
            .map(|(key, value)| match value {
                Field::Lit(lit) => Some((key.clone(), lit.clone())),
                Field::Table(_) | Field::Closure(_) | Field::Other => None,
            })
            .collect();
        if let Some(pairs) = pairs {
            out.insert(*var, pairs);
        }
    }
    out
}

/// Reads observed on one frozen table by one function.
#[derive(Clone, Default)]
struct TableReads {
    /// Paths whose whole value is observed. A literal endpoint copies that
    /// field; a nested table endpoint copies the entire subtree, because the
    /// value may be handed to code that reads every field. A dynamic step
    /// records its prefix, so an unknown key forces the whole table.
    all: BTreeSet<Vec<FieldKey>>,
    /// Paths whose length is observed.
    lengths: BTreeSet<Vec<FieldKey>>,
    /// The table itself is used as a value.
    bare: bool,
}

impl TableReads {
    fn merge(&mut self, other: &TableReads) {
        self.all.extend(other.all.iter().cloned());
        self.lengths.extend(other.lengths.iter().cloned());
        self.bare |= other.bare;
    }
}

type FrozenReads = BTreeMap<FuncId, BTreeMap<VarId, TableReads>>;

fn frozen_reads(module: &Module, model: &FrozenModel) -> FrozenReads {
    let mut out = BTreeMap::new();
    for function in &module.functions {
        let mut reads: BTreeMap<VarId, TableReads> = BTreeMap::new();
        read_block(&function.body, model, &mut reads);
        if !reads.is_empty() {
            out.insert(function.id, reads);
        }
    }
    out
}

fn merged_reads(
    reads: &FrozenReads,
    functions: &BTreeSet<FuncId>,
) -> BTreeMap<VarId, TableReads> {
    let mut out: BTreeMap<VarId, TableReads> = BTreeMap::new();
    for f in functions {
        let Some(per_function) = reads.get(f) else {
            continue;
        };
        for (var, read) in per_function {
            out.entry(*var).or_default().merge(read);
        }
    }
    out
}

/// The root local and its key expressions, from the first key to the last.
fn chain_parts(e: &Expr) -> Option<(VarId, Vec<&Expr>)> {
    match e {
        Expr::Var(v) => Some((*v, Vec::new())),
        Expr::Index(obj, key) => {
            let (var, mut keys) = chain_parts(obj)?;
            keys.push(key);
            Some((var, keys))
        }
        _ => None,
    }
}

fn path_below(path: &[FieldKey], node: &[FieldKey]) -> bool {
    path.len() > node.len() && path.starts_with(node)
}

fn read_block(block: &Block, model: &FrozenModel, reads: &mut BTreeMap<VarId, TableReads>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, e) in values.iter().enumerate() {
                    // `local u = t` names the same table; it is not a value
                    // observation. Reads through `u` are recorded under the
                    // alias and merged into the canonical projection.
                    let alias_init = vars.get(index).is_some_and(|v| {
                        model.aliases.contains_key(v)
                            && matches!(
                                e,
                                Expr::Var(src) if model.canonical(*src) == model.canonical(*v)
                            )
                    });
                    if !alias_init {
                        read_expr(e, model, reads);
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    if let Place::Index { obj, key } = target {
                        read_receiver(obj, model, reads);
                        read_expr(key, model, reads);
                    }
                }
                for e in values {
                    read_expr(e, model, reads);
                }
            }
            StmtKind::Expr(e) => read_expr(e, model, reads),
            StmtKind::Do(inner) => read_block(inner, model, reads),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    read_expr(cond, model, reads);
                    read_block(body, model, reads);
                }
                if let Some(body) = else_block {
                    read_block(body, model, reads);
                }
            }
            StmtKind::While { cond, body } => {
                read_expr(cond, model, reads);
                read_block(body, model, reads);
            }
            StmtKind::Repeat { body, cond } => {
                read_block(body, model, reads);
                read_expr(cond, model, reads);
            }
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                read_expr(start, model, reads);
                read_expr(limit, model, reads);
                if let Some(step) = step {
                    read_expr(step, model, reads);
                }
                read_block(body, model, reads);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    read_expr(e, model, reads);
                }
                read_block(body, model, reads);
            }
            StmtKind::Return { values } => {
                for e in values {
                    read_expr(e, model, reads);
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

fn read_receiver(e: &Expr, model: &FrozenModel, reads: &mut BTreeMap<VarId, TableReads>) {
    match e {
        Expr::Var(_) => {}
        Expr::Index(obj, key) => {
            read_receiver(obj, model, reads);
            read_expr(key, model, reads);
        }
        other => read_expr(other, model, reads),
    }
}

fn read_expr(e: &Expr, model: &FrozenModel, reads: &mut BTreeMap<VarId, TableReads>) {
    match e {
        Expr::Index(obj, key) => {
            if let Some((root, keys)) = chain_parts(e) {
                if model.contains(root) {
                    let mut prefix: Vec<FieldKey> = Vec::new();
                    let mut dynamic = false;
                    for key in &keys {
                        read_expr(key, model, reads);
                        if dynamic {
                            continue;
                        }
                        match key.as_literal().as_ref().and_then(field_key) {
                            Some(next) => prefix.push(next),
                            None => {
                                dynamic = true;
                                reads.entry(root).or_default().all.insert(prefix.clone());
                            }
                        }
                    }
                    if !dynamic {
                        // The endpoint is the whole value of this expression:
                        // a literal field, a nested table passed on, or the
                        // receiver of an operator. Copying the complete value
                        // is the only sound reading without a consumer proof.
                        reads.entry(root).or_default().all.insert(prefix);
                    }
                    return;
                }
            }
            read_expr(obj, model, reads);
            read_expr(key, model, reads);
        }
        Expr::Unary {
            op: baka_parser::UnOp::Len,
            operand,
        } => {
            if let Some((root, keys)) = chain_parts(operand) {
                if model.contains(root) {
                    let mut prefix: Vec<FieldKey> = Vec::new();
                    let mut dynamic = false;
                    for key in &keys {
                        read_expr(key, model, reads);
                        if dynamic {
                            continue;
                        }
                        match key.as_literal().as_ref().and_then(field_key) {
                            Some(next) => prefix.push(next),
                            None => dynamic = true,
                        }
                    }
                    let entry = reads.entry(root).or_default();
                    if dynamic {
                        entry.all.insert(prefix);
                    } else {
                        entry.lengths.insert(prefix);
                    }
                    return;
                }
            }
            read_expr(operand, model, reads);
        }
        Expr::Unary { operand, .. } => read_expr(operand, model, reads),
        Expr::FastPow { base, .. } => read_expr(base, model, reads),
        Expr::Call { func, args } => {
            read_expr(func, model, reads);
            for arg in args {
                read_expr(arg, model, reads);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            read_expr(obj, model, reads);
            for arg in args {
                read_expr(arg, model, reads);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        read_expr(value, model, reads);
                    }
                    TableEntry::Indexed { key, value } => {
                        read_expr(key, model, reads);
                        read_expr(value, model, reads);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            read_expr(lhs, model, reads);
            read_expr(rhs, model, reads);
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => read_expr(inner, model, reads),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            read_expr(cond, model, reads);
            read_expr(then_body, model, reads);
            read_expr(else_body, model, reads);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    read_expr(inner, model, reads);
                }
            }
        }
        Expr::Var(v) => {
            if model.contains(*v) {
                reads.entry(*v).or_default().bare = true;
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

/// Field paths that are observed as a value while the model only proves
/// literal-key reads. A nested table in such a position may be aliased and
/// mutated by the alias, so it cannot be copied.
fn scan_value_uses(module: &Module, model: &FrozenModel) -> BTreeSet<(VarId, Vec<FieldKey>)> {
    let mut out = BTreeSet::new();
    for function in &module.functions {
        value_block(&function.body, model, &mut out);
    }
    out
}

type ValueUses = BTreeSet<(VarId, Vec<FieldKey>)>;

fn value_block(block: &Block, model: &FrozenModel, out: &mut ValueUses) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, e) in values.iter().enumerate() {
                    let alias_init = vars.get(index).is_some_and(|v| {
                        model.aliases.contains_key(v)
                            && matches!(
                                e,
                                Expr::Var(src) if model.canonical(*src) == model.canonical(*v)
                            )
                    });
                    if !alias_init {
                        value_expr(e, model, out);
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    if let Place::Index { obj, key } = target {
                        value_receiver(obj, model, out);
                        value_expr(key, model, out);
                    }
                }
                for e in values {
                    value_expr(e, model, out);
                }
            }
            StmtKind::Expr(e) => value_expr(e, model, out),
            StmtKind::Do(inner) => value_block(inner, model, out),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    value_expr(cond, model, out);
                    value_block(body, model, out);
                }
                if let Some(body) = else_block {
                    value_block(body, model, out);
                }
            }
            StmtKind::While { cond, body } => {
                value_expr(cond, model, out);
                value_block(body, model, out);
            }
            StmtKind::Repeat { body, cond } => {
                value_block(body, model, out);
                value_expr(cond, model, out);
            }
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                value_expr(start, model, out);
                value_expr(limit, model, out);
                if let Some(step) = step {
                    value_expr(step, model, out);
                }
                value_block(body, model, out);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    value_expr(e, model, out);
                }
                value_block(body, model, out);
            }
            StmtKind::Return { values } => {
                for e in values {
                    value_expr(e, model, out);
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

fn value_receiver(e: &Expr, model: &FrozenModel, out: &mut ValueUses) {
    match e {
        Expr::Var(_) => {}
        Expr::Index(obj, key) => {
            value_receiver(obj, model, out);
            value_expr(key, model, out);
        }
        other => value_expr(other, model, out),
    }
}

fn value_expr(e: &Expr, model: &FrozenModel, out: &mut ValueUses) {
    match e {
        Expr::Index(obj, key) => {
            if let Some((root, keys)) = chain_parts(e) {
                if model.contains(root) {
                    let path: Option<Vec<FieldKey>> = keys
                        .iter()
                        .map(|k| k.as_literal().as_ref().and_then(field_key))
                        .collect();
                    if let Some(path) = path {
                        if matches!(
                            field_at(&model.tables[&root], &path),
                            Some(Field::Table(_))
                        ) {
                            out.insert((root, path));
                        }
                    }
                    for key in &keys {
                        value_expr(key, model, out);
                    }
                    return;
                }
            }
            value_expr(obj, model, out);
            value_expr(key, model, out);
        }
        Expr::Unary {
            op: baka_parser::UnOp::Len,
            operand,
        } => {
            if let Some((root, keys)) = chain_parts(operand) {
                if model.contains(root) {
                    for key in &keys {
                        value_expr(key, model, out);
                    }
                    return;
                }
            }
            value_expr(operand, model, out);
        }
        Expr::Unary { operand, .. } => value_expr(operand, model, out),
        Expr::FastPow { base, .. } => value_expr(base, model, out),
        Expr::Call { func, args } => {
            value_expr(func, model, out);
            for arg in args {
                value_expr(arg, model, out);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            value_expr(obj, model, out);
            for arg in args {
                value_expr(arg, model, out);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        value_expr(value, model, out);
                    }
                    TableEntry::Indexed { key, value } => {
                        value_expr(key, model, out);
                        value_expr(value, model, out);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            value_expr(lhs, model, out);
            value_expr(rhs, model, out);
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => value_expr(inner, model, out),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            value_expr(cond, model, out);
            value_expr(then_body, model, out);
            value_expr(else_body, model, out);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    value_expr(inner, model, out);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Var(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

/// A materialised projection of one frozen table. "ok" holds exactly the
/// fields a candidate can observe; a table whose reads cannot be copied is
/// simply absent, so a capture of it is refused. "unread" names a table the
/// evaluated code never observes at all: an empty copy is indistinguishable.
#[derive(Default)]
struct Projections {
    ok: BTreeMap<VarId, Vec<(Literal, ConstValue)>>,
    unread: BTreeSet<VarId>,
}

fn project_all(model: &FrozenModel, reads: &BTreeMap<VarId, TableReads>) -> Projections {
    // A read through an alias observes the shared table. Merge every name of
    // one table into its canonical binding first, so a candidate that reads
    // through a local alias still gets a complete projection.
    let mut grouped: BTreeMap<VarId, TableReads> = BTreeMap::new();
    for (var, read) in reads {
        if !model.contains(*var) {
            continue;
        }
        grouped.entry(model.canonical(*var)).or_default().merge(read);
    }
    let mut out = Projections::default();
    for var in reads.keys() {
        let Some(fields) = model.tables.get(var) else {
            continue;
        };
        let canonical = model.canonical(*var);
        let empty = TableReads::default();
        let read = grouped.get(&canonical).unwrap_or(&empty);
        if read.bare {
            continue;
        }
        if let Some(pairs) = project_fields(fields, &[], read) {
            out.ok.insert(*var, pairs);
        }
    }
    for var in model.tables.keys() {
        if !reads.contains_key(var) {
            out.unread.insert(*var);
        }
    }
    out
}

/// Copy the fields the candidate reads. A field that is required but holds a
/// closure or an unknown value refuses the projection: the sandbox would see
/// nil where the program sees a real value.
fn project_fields(
    fields: &FieldTable,
    prefix: &[FieldKey],
    reads: &TableReads,
) -> Option<Vec<(Literal, ConstValue)>> {
    let force_all = reads.all.contains(prefix) || reads.lengths.contains(prefix);
    let mut out = Vec::new();
    for (key, value) in fields {
        let Some(field) = field_key(key) else {
            continue;
        };
        let mut child = prefix.to_vec();
        child.push(field);
        let observed = force_all
            || reads.all.contains(&child)
            || reads.lengths.contains(&child)
            || reads.all.iter().any(|path| path_below(path, &child))
            || reads.lengths.iter().any(|path| path_below(path, &child));
        if !observed {
            continue;
        }
        let projected = match value {
            Field::Lit(lit) => ConstValue::Lit(lit.clone()),
            Field::Table(inner) => ConstValue::Table(project_fields(inner, &child, reads)?),
            Field::Closure(_) | Field::Other => return None,
        };
        out.push((key.clone(), projected));
    }
    Some(out)
}

/// Walk the functions a candidate evaluation can reach: the candidate itself,
/// every closure created inside it, and every captured helper transitively.
fn capture_worklist(
    module: &Module,
    fid: FuncId,
    helpers: &BTreeMap<VarId, FuncId>,
) -> BTreeSet<FuncId> {
    let mut functions = BTreeSet::new();
    collect_nested_functions(module, fid, &mut functions);
    functions.insert(fid);
    loop {
        let mut added = false;
        let snapshot: Vec<FuncId> = functions.iter().copied().collect();
        for f in snapshot {
            for var in &module.function(f).upvalues {
                let Some(helper) = helpers.get(var) else {
                    continue;
                };
                if functions.insert(*helper) {
                    collect_nested_functions(module, *helper, &mut functions);
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }
    functions
}

/// The closure stored at a literal field path, if every step is a modelled
/// table and the final field holds a closure.
fn field_closure_at(fields: &FieldTable, path: &[Literal]) -> Option<FuncId> {
    let (key, rest) = path.split_first()?;
    let wanted = field_key(key)?;
    let (_, value) = fields
        .iter()
        .find(|(stored, _)| field_key(stored).as_ref() == Some(&wanted))?;
    if rest.is_empty() {
        return match value {
            Field::Closure(fid) => Some(*fid),
            Field::Lit(_) | Field::Table(_) | Field::Other => None,
        };
    }
    match value {
        Field::Table(inner) => field_closure_at(inner, rest),
        Field::Lit(_) | Field::Closure(_) | Field::Other => None,
    }
}

fn collect_field_closures(fields: &FieldTable, out: &mut BTreeSet<FuncId>) {
    for (_, value) in fields {
        match value {
            Field::Closure(fid) => {
                out.insert(*fid);
            }
            Field::Table(inner) => collect_field_closures(inner, out),
            Field::Lit(_) | Field::Other => {}
        }
    }
}

fn scan_table_escapes_block(
    block: &Block,
    tables: &FrozenModel,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    for st in &block.stmts {
        scan_table_stmt(st, tables, libs, escaped);
    }
}

fn scan_table_stmt(
    st: &Statement,
    tables: &FrozenModel,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    match &st.kind {
        StmtKind::Local { vars, values } => {
            for (index, value) in values.iter().enumerate() {
                // `local u = t` names the same immutable table; the
                // initializer is the alias declaration, not an escape. If `u`
                // is ever used as a value, that use marks the root escaped.
                let alias_init = vars.get(index).is_some_and(|v| {
                    tables.aliases.contains_key(v)
                        && matches!(
                            value,
                            Expr::Var(src) if tables.canonical(*src) == tables.canonical(*v)
                        )
                });
                if !alias_init {
                    scan_table_use(value, tables, libs, escaped);
                }
            }
        }
        StmtKind::Assign { targets, values } => {
            for target in targets {
                match target {
                    Place::Index { obj, key } => {
                        if let Some(v) = index_root_var(obj) {
                            if tables.contains(v) && !tables.is_allowed(v, st.span.start) {
                                escaped.insert(tables.canonical(v));
                            }
                        }
                        scan_table_read_root(obj, tables, libs, escaped);
                        scan_table_use(key, tables, libs, escaped);
                    }
                    Place::Var(_) | Place::Global(_) => {}
                }
            }
            for value in values {
                scan_table_use(value, tables, libs, escaped);
            }
        }
        StmtKind::Expr(e) => scan_table_use(e, tables, libs, escaped),
        StmtKind::Do(b) => scan_table_escapes_block(b, tables, libs, escaped),
        StmtKind::If { branches, else_block } => {
            for (cond, body) in branches {
                scan_table_use(cond, tables, libs, escaped);
                scan_table_escapes_block(body, tables, libs, escaped);
            }
            if let Some(body) = else_block {
                scan_table_escapes_block(body, tables, libs, escaped);
            }
        }
        StmtKind::While { cond, body } => {
            scan_table_use(cond, tables, libs, escaped);
            scan_table_escapes_block(body, tables, libs, escaped);
        }
        StmtKind::Repeat { body, cond } => {
            scan_table_escapes_block(body, tables, libs, escaped);
            scan_table_use(cond, tables, libs, escaped);
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            scan_table_use(start, tables, libs, escaped);
            scan_table_use(limit, tables, libs, escaped);
            if let Some(step) = step {
                scan_table_use(step, tables, libs, escaped);
            }
            scan_table_escapes_block(body, tables, libs, escaped);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                scan_table_use(e, tables, libs, escaped);
            }
            scan_table_escapes_block(body, tables, libs, escaped);
        }
        StmtKind::Return { values } => {
            for value in values {
                scan_table_use(value, tables, libs, escaped);
            }
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

/// The variable at the root of an index chain (`t.a.b` roots at `t`).
fn index_root_var(e: &Expr) -> Option<VarId> {
    match e {
        Expr::Var(v) => Some(*v),
        Expr::Index(obj, _) => index_root_var(obj),
        _ => None,
    }
}

fn scan_table_use(
    e: &Expr,
    tables: &FrozenModel,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    match e {
        Expr::Var(v) => {
            if tables.contains(*v) {
                // A bare occurrence is a value use unless a parent context
                // consumed it as an index root or length operand. An alias
                // escape invalidates the shared root, and with it every name.
                escaped.insert(tables.canonical(*v));
            }
        }
        Expr::Index(obj, key) => {
            scan_table_read_root(obj, tables, libs, escaped);
            scan_table_use(key, tables, libs, escaped);
        }
        Expr::Unary { op: baka_parser::UnOp::Len, operand } => {
            scan_table_read_root(operand, tables, libs, escaped);
        }
        Expr::Unary { operand, .. } => scan_table_use(operand, tables, libs, escaped),
        Expr::FastPow { base, .. } => scan_table_use(base, tables, libs, escaped),
        Expr::Call { func, args } => {
            scan_table_use(func, tables, libs, escaped);
            let reads_only = libs.pristine
                && libs
                    .path_of(func)
                    .map(|p| LibraryKnowledge::call_reads_only(&p))
                    .unwrap_or(false);
            for a in args {
                if reads_only {
                    scan_table_argument(a, tables, libs, escaped);
                } else {
                    scan_table_use(a, tables, libs, escaped);
                }
            }
        }
        Expr::MethodCall { obj, method, args } => {
            scan_table_use(obj, tables, libs, escaped);
            // `("abc"):gsub(".", map)` is a string library call whose table
            // argument is only read. A method on any other receiver may mutate
            // its argument, so it remains an escape.
            let reads_only = libs.pristine
                && matches!(obj.as_ref(), Expr::Const(Literal::Str(_)))
                && std::str::from_utf8(method)
                    .map(|name| {
                        matches!(
                            name,
                            "gsub"
                                | "find"
                                | "match"
                                | "len"
                                | "sub"
                                | "byte"
                                | "rep"
                                | "upper"
                                | "lower"
                                | "reverse"
                                | "format"
                                | "char"
                        )
                    })
                    .unwrap_or(false);
            for a in args {
                if reads_only {
                    scan_table_argument(a, tables, libs, escaped);
                } else {
                    scan_table_use(a, tables, libs, escaped);
                }
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => scan_table_use(v, tables, libs, escaped),
                    TableEntry::Named { value, .. } => scan_table_use(value, tables, libs, escaped),
                    TableEntry::Indexed { key, value } => {
                        scan_table_use(key, tables, libs, escaped);
                        scan_table_use(value, tables, libs, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_table_use(lhs, tables, libs, escaped);
            scan_table_use(rhs, tables, libs, escaped);
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            scan_table_use(inner, tables, libs, escaped)
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_table_use(cond, tables, libs, escaped);
            scan_table_use(then_body, tables, libs, escaped);
            scan_table_use(else_body, tables, libs, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_table_use(inner, tables, libs, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

/// A bare table variable in a read-only call argument position is a read; any
/// other expression keeps the ordinary escape rules.
fn scan_table_argument(
    e: &Expr,
    tables: &FrozenModel,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    match e {
        Expr::Var(v) if tables.contains(*v) => {}
        _ => scan_table_use(e, tables, libs, escaped),
    }
}

/// A table read root: `t` or a nested index chain rooted at `t`. Any other
/// expression is an ordinary value use.
fn scan_table_read_root(
    e: &Expr,
    tables: &FrozenModel,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    match e {
        Expr::Var(v) if tables.contains(*v) => {}
        Expr::Index(obj, key) => {
            scan_table_read_root(obj, tables, libs, escaped);
            scan_table_use(key, tables, libs, escaped);
        }
        other => scan_table_use(other, tables, libs, escaped),
    }
}

/// Locals that hold a whitelisted library table, either directly or through a
/// copy. Two propagation rounds catch aliasing chains.
fn library_aliases(functions: &[&Function]) -> BTreeSet<VarId> {
    let mut aliases: BTreeSet<VarId> = BTreeSet::new();
    for _ in 0..2 {
        for func in functions {
            collect_aliases_block(&func.body, &mut aliases);
        }
    }
    aliases
}

fn collect_aliases_block(block: &Block, aliases: &mut BTreeSet<VarId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (i, v) in vars.iter().enumerate() {
                    if let Some(val) = values.get(i) {
                        if is_library_value(val, aliases) {
                            aliases.insert(*v);
                        }
                    }
                }
            }
            StmtKind::Assign { targets, values } => {
                for (i, t) in targets.iter().enumerate() {
                    if let Place::Var(v) = t {
                        if let Some(val) = values.get(i) {
                            if is_library_value(val, aliases) {
                                aliases.insert(*v);
                            }
                        }
                    }
                }
            }
            StmtKind::Do(b) => collect_aliases_block(b, aliases),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    collect_aliases_block(b, aliases);
                }
                if let Some(b) = else_block {
                    collect_aliases_block(b, aliases);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_aliases_block(body, aliases)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_aliases_block(body, aliases)
            }
            _ => {}
        }
    }
}

fn is_library_value(e: &Expr, aliases: &BTreeSet<VarId>) -> bool {
    match e {
        Expr::Global(g) => ALLOWED_GLOBALS.contains(&g.as_str()),
        Expr::Var(v) => aliases.contains(v),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => is_library_value(inner, aliases),
        _ => false,
    }
}

fn has_unsafe_write(block: &Block, aliases: &BTreeSet<VarId>) -> bool {
    let mut unsafe_write = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if let StmtKind::Assign { targets, .. } = &st.kind {
                for t in targets {
                    match t {
                        Place::Global(_) => unsafe_write = true,
                        Place::Index { obj, .. } => {
                            if library_root(obj, aliases).is_some() {
                                unsafe_write = true;
                            }
                        }
                        Place::Var(_) => {}
                    }
                }
            }
        }
    });
    unsafe_write
}

/// The root library of an indexable expression, taking aliases and _G field
/// access into account.
fn library_root(e: &Expr, aliases: &BTreeSet<VarId>) -> Option<String> {
    match e {
        Expr::Global(g) if ALLOWED_GLOBALS.contains(&g.as_str()) => Some(g.clone()),
        Expr::Global(g) if g == "_G" => Some("_G".into()),
        Expr::Var(v) if aliases.contains(v) => Some("alias".into()),
        Expr::Index(obj, key) => {
            if let Some(root) = library_root(obj, aliases) {
                if root == "_G" {
                    if let Expr::Const(Literal::Str(s)) = key.as_ref() {
                        let name = String::from_utf8_lossy(s).into_owned();
                        if ALLOWED_GLOBALS.contains(&name.as_str()) {
                            return Some(name);
                        }
                    }
                }
                return Some(root);
            }
            None
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => library_root(inner, aliases),
        _ => None,
    }
}

pub(crate) fn module_mutates_library(module: &Module) -> bool {
    let libs = crate::library::LibraryKnowledge::analyze(module);
    library_mutated(module, &libs)
}

/// The mutation half of [`module_mutates_library`] over an already computed
/// library proof.
///
/// Only a write that can reach a standard library table or the global
/// environment invalidates compile-time library evaluation. An ordinary user
/// global (`result = 1`) is unrelated and must not disable it.
fn library_mutated(module: &Module, libs: &crate::library::LibraryKnowledge) -> bool {
    if !libs.pristine {
        return true;
    }
    let functions: Vec<&Function> = module.functions.iter().collect();
    let aliases = library_aliases(&functions);
    for func in &module.functions {
        if libs.dead.contains(&func.id) {
            continue;
        }
        let mut mutating_call = false;
        baka_analysis::walk::each_block_expr(&func.body, &mut |e| {
            if let Expr::Call { func: callee, args } = e {
                if let Some(name) = call_name(callee) {
                    let lower = name.to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "setmetatable" | "rawset" | "table.insert" | "table.remove" | "table.sort"
                    ) {
                        if let Some(first) = args.first() {
                            if library_root(first, &aliases).is_some() {
                                mutating_call = true;
                            }
                        }
                    }
                }
            }
        });
        if mutating_call {
            return true;
        }
    }
    false
}

pub(crate) fn has_banned_call(
    block: &Block,
    aliases: &BTreeMap<VarId, Vec<String>>,
) -> bool {
    has_banned_call_with(block, aliases, false)
}

/// The allow_print flag is used by whole-program replay, where a direct print
/// call is a captured observation rather than a reason to refuse the program.
pub(crate) fn has_banned_call_with(
    block: &Block,
    aliases: &BTreeMap<VarId, Vec<String>>,
    allow_print: bool,
) -> bool {
    let mut banned = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if let Expr::Call { func, .. } = e {
            let path = crate::library::path_with(aliases, func);
            // A dynamic member of math, os or string could select a
            // nondeterministic or environment-dependent function, so it cannot
            // be proven pure even when the literal name is not visible.
            if let (Expr::Index(obj, _), Some(base)) = (func.as_ref(), path.as_ref()) {
                let _ = obj;
                if base.len() == 1 && matches!(base[0].as_str(), "math" | "os" | "string") {
                    banned = true;
                }
            }
            let name = match path {
                Some(path) => path.join("."),
                None => match call_name(func) {
                    Some(name) => name,
                    None => return,
                },
            };
            let lower = name.to_ascii_lowercase();
            if !(allow_print && lower == "print")
                && BANNED_CALLS.iter().any(|b| *b == lower)
            {
                banned = true;
            }
            if lower.starts_with("math.random") || lower.starts_with("os.") {
                banned = true;
            }
        }
    });
    banned
}

fn call_name(func: &Expr) -> Option<String> {
    match func {
        Expr::Global(g) => Some(g.clone()),
        Expr::Index(obj, key) => {
            let base = match obj.as_ref() {
                Expr::Global(g) => g.clone(),
                _ => return None,
            };
            let k = match key.as_ref() {
                Expr::Const(Literal::Str(s)) => String::from_utf8_lossy(s).into_owned(),
                _ => return None,
            };
            Some(format!("{base}.{k}"))
        }
        _ => None,
    }
}

fn has_global_argument(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        if let Expr::Call { args, .. } = e {
            if args.iter().any(|a| matches!(a, Expr::Global(_))) {
                found = true;
            }
        }
    });
    found
}

/// Locals bound once to load/loadstring of a literal source that is itself
/// proven pure. The source is parsed and lowered now, so a malformed chunk or
/// one that reads unknown globals never becomes a candidate.
fn load_candidates(
    module: &Module,
) -> BTreeMap<VarId, (Vec<u8>, Option<Vec<(Literal, Literal)>>)> {
    let defs = crate::library::collect_definitions(module);
    let mut out = BTreeMap::new();
    for (v, writes) in defs {
        if writes.len() != 1 {
            continue;
        }
        let call = match writes.first() {
            Some(Some(e)) => e,
            _ => continue,
        };
        let (mut func, mut args) = match call {
            Expr::Call { func, args } => (func.as_ref(), args.as_slice()),
            _ => continue,
        };
        // `assert(load(literal))` is the common form. The load of a literal,
        // parseable source is never nil, so assert returns the chunk itself;
        // unwrapping is only valid for the pristine one-argument global with
        // a literal source that the checks below prove pure.
        if matches!(func, Expr::Global(name) if name == "assert") {
            if args.len() != 1 {
                continue;
            }
            let Expr::Call { func: inner, args: inner_args } = &args[0] else {
                continue;
            };
            func = inner.as_ref();
            args = inner_args.as_slice();
        }
        let is_load = match func {
            Expr::Global(g) => g == "load" || g == "loadstring",
            _ => false,
        };
        if !is_load || args.is_empty() || args.len() > 4 {
            continue;
        }
        // loadstring has no mode or environment slot: extra arguments are
        // ignored. Honouring the fourth argument there would fold a chunk with
        // an environment the real call never installs.
        if matches!(func, Expr::Global(g) if g == "loadstring") && args.len() > 2 {
            continue;
        }
        let source = match args[0].as_literal() {
            Some(Literal::Str(s)) => s,
            _ => continue,
        };
        // A second argument is only a chunk name.
        if args.len() >= 2 && !matches!(args[1].as_literal(), Some(Literal::Str(_))) {
            continue;
        }
        // A third argument is the mode. The source here is always text, so a
        // mode without 't' makes load return nil; only a text-capable mode can
        // produce the function this candidate models.
        if args.len() >= 3 {
            match args[2].as_literal() {
                Some(Literal::Str(mode)) if mode.iter().any(|byte| *byte == b't') => {}
                _ => continue,
            }
        }
        let text = match std::str::from_utf8(&source) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let chunk = match baka_parser::parse(text) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let loaded = match baka_ir::lower_chunk(&chunk) {
            Ok(m) => m,
            Err(_) => continue,
        };
        // A fourth argument is an explicit environment. A fully literal
        // constructor makes the chunk see exactly those keys and nil for every
        // other name. An explicit nil installs no environment at all, so a
        // chunk that reads a global raises; when it reads none, the default
        // environment produces the same result and the chunk is foldable.
        let env = if args.len() == 4 {
            match &args[3] {
                Expr::Const(Literal::Nil) => {
                    if module_reads_global(&loaded) {
                        continue;
                    }
                    None
                }
                other => match constant_argument(other) {
                    Some(ArgValue::Table(pairs))
                        if pairs.iter().all(|(key, _)| !matches!(key, Literal::Nil)) =>
                    {
                        match flat_pairs(&pairs) {
                            Some(flat) => Some(flat),
                            None => continue,
                        }
                    }
                    _ => continue,
                },
            }
        } else {
            None
        };
        if !pure_loaded_module(&loaded, env.as_deref()) {
            continue;
        }
        out.insert(v, (source, env));
    }
    out
}


/// Whether the loaded chunk reads any free global. A chunk loaded with an
/// explicit nil environment raises at the first such read, so it can only be
/// folded when no read exists.
fn module_reads_global(module: &Module) -> bool {
    let env = module.env;
    let mut found = false;
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| match e {
            Expr::Global(_) => found = true,
            // A chunk that assigns the implicit _ENV lowers later free names
            // to an index of the synthetic cell, which is also a global read.
            Expr::Index(obj, _) => {
                if matches!(obj.as_ref(), Expr::Var(v) if Some(*v) == env) {
                    found = true;
                }
            }
            _ => {}
        });
    }
    found
}

/// A loaded chunk may only use the same deterministic library surface as a
/// decode closure, may not write any global or library, and may not observe
/// the program environment. With an explicit literal environment every name
/// resolves to a proven literal or nil, so the library restriction does not
/// apply. Otherwise its result at compile time would not be the result at run
/// time.
fn pure_loaded_module(module: &Module, env: Option<&[(Literal, Literal)]>) -> bool {
    // `_ENV = t` rebinds the implicit upvalue of the chunk's main closure. That
    // cell is seeded once when `load` creates the closure, so its state
    // persists across calls: `load("_ENV = { n = n + 1 }; return n")` returns
    // 1 and then 2, not 1 twice. Evaluating the chunk afresh for every call
    // site would reset the cell and fold a wrong constant, so a source that
    // assigns the implicit environment is never a per-call candidate.
    if module.env.is_some() {
        return false;
    }
    let libs = crate::library::LibraryKnowledge::analyze(module);
    let aliases: BTreeSet<VarId> = libs.aliases.keys().copied().collect();
    for f in &module.functions {
        let mut bad_global = false;
        // Without an explicit environment, an unknown global could have been
        // written by the host program before this call, so only the proven
        // deterministic library surface is allowed. With an explicit literal
        // environment every name is either one of its keys or nil, and a global
        // write is already refused below.
        if env.is_none() {
            baka_analysis::walk::each_block_expr(&f.body, &mut |e| {
                if let Expr::Global(g) = e {
                    if !ALLOWED_GLOBALS.contains(&g.as_str())
                        && !ABORT_GLOBALS.contains(&g.as_str())
                    {
                        bad_global = true;
                    }
                }
            });
        }
        if bad_global || has_unsafe_write(&f.body, &aliases) || has_banned_call(&f.body, &libs.aliases) {
            return false;
        }
    }
    !module_mutates_library(module)
}
