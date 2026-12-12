//! Proofs about the standard library tables a program can observe.
//!
//! Obfuscators routinely alias the standard library:
//!
//! ~~~lua
//! local s, b = string, bit32
//! return s.char(b.bxor(65, 1))
//! ~~~
//!
//! Folding such a call is only valid if the program never replaced the library
//! table or one of its members. This module collects two conservative answers
//! once per pass:
//!
//! * aliases maps a single-assignment local to the immutable library path it
//!   names (s -> ["string"]) or to the global environment it holds
//!   (D -> ["_G"]);
//! * pristine is false when the program writes a library root or the global
//!   environment, writes a module-global that is folded by name, calls a
//!   library mutator on one, or lets such a value escape through a call, a
//!   table, a global or a return.
//!
//! Verification remains the final authority, but refusing these folds up front
//! avoids presenting a rejected rewrite when the input simply redefines the
//! function being folded.

use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

/// Library tables whose pure members may be evaluated on literals.
pub const ROOTS: &[&str] = &["string", "table", "math", "bit32", "utf8", "buffer", "vector"];

/// Globals that constant evaluation resolves by name and therefore must not be
/// replaced for folding to stay valid.
const FOLDED_GLOBALS: &[&str] = &[
    "tostring",
    "tonumber",
    "rawget",
    "rawlen",
    "rawset",
    "select",
    "setmetatable",
    "load",
    "loadstring",
    // Both are resolved by `path_with`: a zero-argument `getfenv()` names the
    // global environment, and any `setfenv` invalidates the proof. Aliasing
    // either one must be seen, or `local sf = setfenv; sf(1, {})` would hide
    // the replacement from every check.
    "getfenv",
    "setfenv",
    // The callback fold executes a closure exactly as `pcall` would, and the
    // prefix evaluator treats a callback argument as synchronous. A program
    // that replaces the global runs different code, so folding must stop.
    "pcall",
    "xpcall",
];

/// Pure one-part globals: they read their arguments and have no side effects.
/// They may be folded and do not make a literal table escape.
const PURE_GLOBALS: &[&str] = &["rawget", "rawlen", "select"];

/// Calls that can mutate the first argument or the global environment.
const MUTATORS: &[&[&str]] = &[
    &["setmetatable"],
    &["rawset"],
    &["table", "insert"],
    &["table", "remove"],
    &["table", "sort"],
    &["table", "move"],
    &["table", "clear"],
    &["table", "freeze"],
    &["table", "foreach"],
    &["table", "foreachi"],
    &["debug", "setmetatable"],
];

#[derive(Clone, Debug, Default)]
pub struct LibraryKnowledge {
    /// No library table, library member or folded global was replaced.
    pub pristine: bool,
    /// The global environment has no metatable that could turn a global read
    /// into a call, and the program never replaces its environment.
    pub environment_plain: bool,
    /// The shared root-environment certificate holds: the program never
    /// replaces, mutates or leaks the global environment, so `_G` and a
    /// zero-argument `getfenv()` always name the sandbox's stock table.
    pub root_env: bool,
    /// Single-assignment local -> immutable path into a standard library or
    /// the global environment (`["_G"]`).
    pub aliases: BTreeMap<VarId, Vec<String>>,
    /// The module uses Luau number formatting (no artificial `.0` suffix).
    pub luau: bool,
    /// Function bodies nothing in the module can create or call. A proof that
    /// scans every function for a global write or a value escape skips them,
    /// because an unreachable body cannot change the value being proven.
    pub dead: BTreeSet<FuncId>,
}

impl LibraryKnowledge {
    pub fn analyze(module: &Module) -> Self {
        let defs = collect_definitions(module);
        let aliases = resolve_aliases(&defs);
        // A body that cannot run must not refuse a proof about the bodies that
        // can. The reachability proof is independent of the alias map and is
        // computed once per analysis.
        let dead = crate::reach::dead_functions(module);
        let pristine = check_pristine(module, &aliases, &dead);
        let environment_plain = check_environment(module, &aliases, &dead);
        let root_env = crate::root_env::root_env_ok_with_dead(module, &aliases, &dead);
        Self {
            pristine,
            environment_plain,
            root_env,
            aliases,
            luau: module.language.as_str() == "luau",
            dead,
        }
    }

    /// A knowledge value that permits folding library calls but knows no
    /// aliases. Useful for evaluating expressions in isolation.
    pub fn pristine_only() -> Self {
        Self {
            pristine: true,
            environment_plain: true,
            // An expression evaluated in isolation has no module that could
            // have replaced or mutated the environment.
            root_env: true,
            aliases: BTreeMap::new(),
            luau: false,
            dead: BTreeSet::new(),
        }
    }

    pub fn path_of(&self, e: &Expr) -> Option<Vec<String>> {
        path_with(&self.aliases, e)
    }

    pub fn path_of_var(&self, v: VarId) -> Option<Vec<String>> {
        self.aliases.get(&v).cloned()
    }

    pub fn is_library_root(name: &str) -> bool {
        ROOTS.contains(&name)
    }

    /// Whether a standard-library member is a pure function of its arguments.
    ///
    /// Folding uses the sandbox as the reference implementation, so only
    /// members with no dependence on time, randomness, table iteration order,
    /// object identity or the host environment are allowed. Output-producing
    /// and mutation-capable members are excluded as well.
    pub fn call_is_foldable(path: &[String]) -> bool {
        if path.len() == 1 {
            return PURE_GLOBALS.contains(&path[0].as_str());
        }
        if path.len() != 2 || !ROOTS.contains(&path[0].as_str()) {
            return false;
        }
        !matches!(
            (path[0].as_str(), path[1].as_str()),
            ("string", "dump" | "gmatch")
                // These either mutate a table or call a function argument. The
                // prefix proves the fresh table and the callback itself, but
                // the general fold path does not, and `table.foreach` also
                // walks a hash part in unspecified order.
                | ("table", "insert" | "remove" | "sort" | "move" | "freeze" | "foreach" | "foreachi")
                | ("math", "random" | "randomseed")
                | ("buffer", _)
        )
    }

    /// Whether a standard-library member allocates a new table on every call.
    ///
    /// Rebuilding such a result as a constructor preserves its identity only
    /// when every argument is a primitive literal or a constructor written at
    /// the call site: the fold removes the call, so such an argument table has
    /// no other reference and its contents can be inlined. A named table would
    /// appear in the result by identity, and inlining its contents would
    /// replace a caller-visible alias with a copy.
    pub fn returns_fresh_table(path: &[String]) -> bool {
        if path.len() != 2 {
            return false;
        }
        matches!(
            (path[0].as_str(), path[1].as_str()),
            ("table", "pack" | "create") | ("string", "split")
        )
    }

    /// Whether a standard-library call only reads its arguments.
    ///
    /// Passing a proven literal table to such a call cannot change the table,
    /// so the table stays a constant and may also be used as a compile-time
    /// argument. Mutation-capable members keep the escape rule because they
    /// write through the table they are given.
    pub fn call_reads_only(path: &[String]) -> bool {
        if path.len() == 1 {
            // `select` returns its arguments, so a table passed there gains a
            // second owner that the fold cannot see. `rawget` and `rawlen`
            // only read.
            return matches!(path[0].as_str(), "rawget" | "rawlen");
        }
        if path.len() != 2 || !ROOTS.contains(&path[0].as_str()) {
            return false;
        }
        !matches!(
            (path[0].as_str(), path[1].as_str()),
            // Mutation-capable members.
            ("table", "insert" | "remove" | "sort" | "move" | "freeze" | "clear" | "foreach"
                | "foreachi")
                | ("string", "dump")
                // Members that retain an argument in the value they return.
                // The argument gains a second owner, so a later write through
                // the result would leave the tracked table stale.
                | ("table", "pack" | "create")
        )
    }
}

/// Every binding written by the module, in declaration order. A binding with
/// more than one write can still be inspected, but alias resolution only
/// accepts exactly one.
pub(crate) fn collect_definitions(module: &Module) -> BTreeMap<VarId, Vec<Option<Expr>>> {
    let mut defs: BTreeMap<VarId, Vec<Option<Expr>>> = BTreeMap::new();
    fn note(defs: &mut BTreeMap<VarId, Vec<Option<Expr>>>, v: VarId, e: Option<Expr>) {
        defs.entry(v).or_default().push(e);
    }
    for f in &module.functions {
        for p in &f.params {
            note(&mut defs, *p, None);
        }
        collect_block_defs(&f.body, &mut defs);
    }
    defs
}

fn collect_block_defs(block: &Block, defs: &mut BTreeMap<VarId, Vec<Option<Expr>>>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (i, v) in vars.iter().enumerate() {
                    // Missing values may come from a multiple-return call or be
                    // implicit nil. Both are unknown here, so record None.
                    defs.entry(*v).or_default().push(values.get(i).cloned());
                }
            }
            StmtKind::Assign { targets, values } => {
                for (i, t) in targets.iter().enumerate() {
                    if let Place::Var(v) = t {
                        defs.entry(*v).or_default().push(values.get(i).cloned());
                    }
                }
            }
            StmtKind::Do(inner) => collect_block_defs(inner, defs),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    collect_block_defs(b, defs);
                }
                if let Some(b) = else_block {
                    collect_block_defs(b, defs);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_block_defs(body, defs)
            }
            StmtKind::NumericFor { var, body, .. } => {
                // A loop variable is written once per iteration.
                defs.entry(*var).or_default().push(None);
                collect_block_defs(body, defs);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                for v in vars {
                    defs.entry(*v).or_default().push(None);
                }
                collect_block_defs(body, defs);
            }
            _ => {}
        }
    }
}

pub(crate) fn resolve_aliases(
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> BTreeMap<VarId, Vec<String>> {
    let mut aliases: BTreeMap<VarId, Vec<String>> = BTreeMap::new();
    // Alias chains are short; a fixed point terminates in at most a few passes.
    for _ in 0..4 {
        let mut changed = false;
        for (v, writes) in defs {
            if aliases.contains_key(v) || writes.len() != 1 {
                continue;
            }
            let value = match writes.first() {
                Some(Some(e)) => e,
                _ => continue,
            };
            if let Some(path) = path_with(&aliases, value) {
                let is_library = path
                    .first()
                    .map(|r| LibraryKnowledge::is_library_root(r))
                    .unwrap_or(false);
                // A one-part alias of a folded global (`local r = rawset`) is
                // the same binding. Aliasing never writes the global, so the
                // pristine proof still covers it.
                let is_folded_global =
                    path.len() == 1 && FOLDED_GLOBALS.contains(&path[0].as_str());
                // `local D = _G` (or a zero-argument `getfenv()`, which
                // `path_with` resolves the same way) binds the environment
                // table itself, so `D.string` names the same table as
                // `_G.string`. Resolving the alias makes every lookup it feeds
                // identical to the literal `_G` form; a write through it is
                // still caught by the pristine and environment proofs.
                let is_environment = path.len() == 1 && path[0] == "_G";
                if (is_library && path.len() <= 3) || is_folded_global || is_environment {
                    aliases.insert(*v, path);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    aliases
}

pub(crate) fn path_with(aliases: &BTreeMap<VarId, Vec<String>>, e: &Expr) -> Option<Vec<String>> {
    match e {
        Expr::Global(g) => Some(vec![g.clone()]),
        Expr::Var(v) => aliases.get(v).cloned(),
        Expr::Index(obj, key) => {
            let mut path = path_with(aliases, obj)?;
            let name = match key.as_ref() {
                Expr::Const(Literal::Str(s)) => String::from_utf8_lossy(s).into_owned(),
                _ => return None,
            };
            path.push(name);
            normalize(path)
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => path_with(aliases, inner),
        // A zero-argument `getfenv()` returns the environment of the calling
        // function. `check_pristine` refuses every `setfenv`, so no function
        // can have an environment other than the global table, and the call is
        // a read of `_G`. The callee goes through `path_with` so an alias
        // (`local f = getfenv; f()`) resolves the same way. A level argument
        // is left unresolved because it can name a function the chunk does not
        // own.
        Expr::Call { func, args } => {
            if !args.is_empty() {
                return None;
            }
            let path = path_with(aliases, func)?;
            (path.len() == 1 && path[0] == "getfenv").then(|| vec!["_G".to_string()])
        }
        _ => None,
    }
}

/// _G.string.char names the same function as string.char. Only one leading
/// _G is stripped; deeper segments stay significant.
fn normalize(mut path: Vec<String>) -> Option<Vec<String>> {
    if path.first().map(|s| s == "_G").unwrap_or(false) && path.len() > 1 {
        path.remove(0);
    }
    if path.len() > 4 {
        return None;
    }
    Some(path)
}

fn is_library_path(path: &[String]) -> bool {
    path.first()
        .map(|r| LibraryKnowledge::is_library_root(r))
        .unwrap_or(false)
}

fn is_mutator(path: &[String]) -> bool {
    MUTATORS
        .iter()
        .any(|m| m.iter().map(|s| s.to_string()).eq(path.iter().cloned()))
}

/// Whether a standard-library call at `path` can mutate one of its arguments.
pub(crate) fn call_mutates(path: &[String]) -> bool {
    is_mutator(path)
}

fn check_pristine(
    module: &Module,
    aliases: &BTreeMap<VarId, Vec<String>>,
    dead: &BTreeSet<FuncId>,
) -> bool {
    let mut pristine = true;
    for f in &module.functions {
        if dead.contains(&f.id) {
            continue;
        }
        check_block_pristine(&f.body, aliases, &mut pristine);
        if !pristine {
            return false;
        }
    }
    pristine && check_value_escapes(module, aliases, dead)
}

/// A value that names a standard-library table or the global environment must
/// stay a direct member read.
///
/// Passing such a value to a call lets an unknown function retain or mutate it,
/// a table field or a global assignment hides it from the alias proof, and
/// returning it hands it to the caller. Any of those would make a later
/// `S.member(...)` fold assume that a library the program could have replaced
/// is still stock. The declaration of a tracked alias (`local S = string`) is
/// the one place where holding the value is the whole point, and it is already
/// resolved by `resolve_aliases`. A library member is a function or a
/// primitive in every supported table, so only the table itself is confined.
fn check_value_escapes(
    module: &Module,
    aliases: &BTreeMap<VarId, Vec<String>>,
    dead: &BTreeSet<FuncId>,
) -> bool {
    module
        .functions
        .iter()
        .all(|f| dead.contains(&f.id) || block_confined(&f.body, aliases))
}

/// The path a value may name, including a library table or the environment
/// selected through a logical choice.
///
/// [`path_with`] resolves only an unconditional alias. `a or b` and `a and b`
/// evaluate one or both operands, and a Luau if-expression selects one branch,
/// so `local e = _G or {}` may hold the environment just as plainly as
/// `local e = _G` does. The result is deliberately a single may-path: it is a
/// refusal fact, never a fold fact, so a later call is still resolved only
/// through an exact alias. Truncation and a Luau type assertion preserve the
/// value, and an index of a selection (`(_G or {}).string`) names the same
/// table as `_G.string`.
fn selected_path(aliases: &BTreeMap<VarId, Vec<String>>, e: &Expr) -> Option<Vec<String>> {
    if let Some(path) = path_with(aliases, e) {
        return Some(path);
    }
    match e {
        Expr::Binary { op: baka_parser::BinOp::And | baka_parser::BinOp::Or, lhs, rhs } => {
            selected_path(aliases, lhs).or_else(|| selected_path(aliases, rhs))
        }
        Expr::IfExpr { then_body, else_body, .. } => {
            selected_path(aliases, then_body).or_else(|| selected_path(aliases, else_body))
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => selected_path(aliases, inner),
        Expr::Index(obj, key) => {
            let mut path = selected_path(aliases, obj)?;
            let Expr::Const(Literal::Str(name)) = key.as_ref() else {
                return None;
            };
            path.push(String::from_utf8_lossy(name).into_owned());
            normalize(path)
        }
        _ => None,
    }
}

/// Whether a value expression can produce a standard-library table or the
/// global environment itself.
///
/// A write through such a value would replace a member of a table the pristine
/// proof assumes stock, so every binding, escape and index-store position
/// refuses it.
pub(crate) fn value_names_library(aliases: &BTreeMap<VarId, Vec<String>>, e: &Expr) -> bool {
    let Some(path) = selected_path(aliases, e) else {
        return false;
    };
    path.len() == 1
        && path
            .first()
            .map(|root| root == "_G" || LibraryKnowledge::is_library_root(root))
            .unwrap_or(false)
}

fn block_confined(block: &Block, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    block.stmts.iter().all(|st| stmt_confined(st, aliases))
}

fn stmt_confined(st: &Statement, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    match &st.kind {
        StmtKind::Local { vars, values } => values.iter().enumerate().all(|(i, value)| {
            if value_names_library(aliases, value) {
                let tracked = vars
                    .get(i)
                    .and_then(|v| aliases.get(v))
                    .zip(path_with(aliases, value))
                    .is_some_and(|(alias, path)| alias.as_slice() == path.as_slice());
                if !tracked {
                    return false;
                }
            }
            expr_confined(value, aliases)
        }),
        StmtKind::Assign { targets, values } => {
            values.iter().all(|value| {
                !value_names_library(aliases, value) && expr_confined(value, aliases)
            }) && targets.iter().all(|target| place_confined(target, aliases))
        }
        StmtKind::Expr(e) => expr_confined(e, aliases),
        StmtKind::Do(inner) => block_confined(inner, aliases),
        StmtKind::If { branches, else_block } => {
            branches
                .iter()
                .all(|(cond, body)| expr_confined(cond, aliases) && block_confined(body, aliases))
                && else_block
                    .as_ref()
                    .map(|body| block_confined(body, aliases))
                    .unwrap_or(true)
        }
        StmtKind::While { cond, body } | StmtKind::Repeat { body, cond } => {
            expr_confined(cond, aliases) && block_confined(body, aliases)
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            expr_confined(start, aliases)
                && expr_confined(limit, aliases)
                && step
                    .as_ref()
                    .map(|e| expr_confined(e, aliases))
                    .unwrap_or(true)
                && block_confined(body, aliases)
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            exprs.iter().all(|e| expr_confined(e, aliases)) && block_confined(body, aliases)
        }
        StmtKind::Return { values } => values
            .iter()
            .all(|value| !value_names_library(aliases, value) && expr_confined(value, aliases)),
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => true,
    }
}

fn place_confined(place: &Place, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    match place {
        Place::Var(_) | Place::Global(_) => true,
        Place::Index { obj, key } => {
            !value_names_library(aliases, obj)
                && expr_confined(obj, aliases)
                && expr_confined(key, aliases)
        }
    }
}

fn expr_confined(e: &Expr, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => true,
        Expr::Index(obj, key) => expr_confined(obj, aliases) && expr_confined(key, aliases),
        Expr::Call { func, args } => {
            // The callee may be the library member that is being called; the
            // arguments must not name the library table or the environment.
            expr_confined(func, aliases)
                && args.iter().all(|arg| {
                    !value_names_library(aliases, arg) && expr_confined(arg, aliases)
                })
        }
        Expr::MethodCall { obj, args, .. } => {
            // A method call on a library table passes it as the receiver, which
            // an unknown method could mutate.
            !value_names_library(aliases, obj)
                && expr_confined(obj, aliases)
                && args.iter().all(|arg| {
                    !value_names_library(aliases, arg) && expr_confined(arg, aliases)
                })
        }
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                !value_names_library(aliases, value) && expr_confined(value, aliases)
            }
            TableEntry::Indexed { key, value } => {
                expr_confined(key, aliases)
                    && !value_names_library(aliases, value)
                    && expr_confined(value, aliases)
            }
        }),
        Expr::Binary { lhs, rhs, .. } => expr_confined(lhs, aliases) && expr_confined(rhs, aliases),
        Expr::Unary { operand, .. } => expr_confined(operand, aliases),
        Expr::FastPow { base, .. } => expr_confined(base, aliases),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr_confined(inner, aliases),
        Expr::IfExpr { cond, then_body, else_body } => {
            expr_confined(cond, aliases)
                && !value_names_library(aliases, then_body)
                && expr_confined(then_body, aliases)
                && !value_names_library(aliases, else_body)
                && expr_confined(else_body, aliases)
        }
        Expr::Interp(parts) => parts.iter().all(|part| match part {
            InterpPartIr::Str(_) => true,
            InterpPartIr::Expr(inner) => {
                !value_names_library(aliases, inner) && expr_confined(inner, aliases)
            }
        }),
    }
}

fn check_block_pristine(
    block: &Block,
    aliases: &BTreeMap<VarId, Vec<String>>,
    pristine: &mut bool,
) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Assign { targets, .. } => {
                for t in targets {
                    match t {
                        Place::Global(g) => {
                            if LibraryKnowledge::is_library_root(g)
                                || FOLDED_GLOBALS.contains(&g.as_str())
                                || g == "_G"
                                || g == "setfenv"
                                || g == "getfenv"
                            {
                                *pristine = false;
                            }
                        }
                        Place::Index { obj, .. } => {
                            if value_names_library(aliases, obj) {
                                *pristine = false;
                            } else if let Some(path) = path_with(aliases, obj) {
                                if is_library_path(&path) || path == ["_G"] {
                                    *pristine = false;
                                }
                            }
                        }
                        Place::Var(_) => {}
                    }
                }
            }
            StmtKind::Do(inner) => check_block_pristine(inner, aliases, pristine),
            StmtKind::If { branches, else_block } => {
                for (_, b) in branches {
                    check_block_pristine(b, aliases, pristine);
                }
                if let Some(b) = else_block {
                    check_block_pristine(b, aliases, pristine);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                check_block_pristine(body, aliases, pristine)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                check_block_pristine(body, aliases, pristine)
            }
            _ => {}
        }
    }
    // Calls can mutate through a library value even without an assignment
    // target in the statement itself.
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        // A method call passes its receiver as the first argument. Calling a
        // library *method* on the library table itself (`table:insert(x)`)
        // mutates that shared table exactly as `table.insert(table, x)` does.
        if let Expr::MethodCall { obj, method, .. } = e {
            if let Some(mut path) = path_with(aliases, obj) {
                path.push(String::from_utf8_lossy(method).into_owned());
                if is_mutator(&path) {
                    *pristine = false;
                }
            }
        }
        if let Expr::Call { func, args } = e {
            if let Some(path) = path_with(aliases, func) {
                if path.len() == 1 && path[0] == "setfenv" {
                    *pristine = false;
                }
                // A zero-argument `getfenv()` only reads the global table.
                // With a level argument the returned environment is not
                // proven to be this chunk's, so keep the conservative refusal.
                if path.len() == 1 && path[0] == "getfenv" && !args.is_empty() {
                    *pristine = false;
                }
                if is_mutator(&path) {
                    // `table.move` writes its destination (the fifth argument,
                    // defaulting to the source), not the source it names first.
                    let destination = if path.join(".") == "table.move" && args.len() >= 5 {
                        args.get(4)
                    } else {
                        args.first()
                    };
                    if destination.is_some_and(|arg| {
                        value_names_library(aliases, arg)
                            || path_with(aliases, arg)
                                .is_some_and(|p| is_library_path(&p) || p == ["_G"])
                    }) {
                        *pristine = false;
                    }
                }
            }
        }
    });
}

/// A metatable on the global environment or a replaced environment can make any
/// global read call arbitrary code. Reads are only pure when neither happened.
fn check_environment(
    module: &Module,
    aliases: &BTreeMap<VarId, Vec<String>>,
    dead: &BTreeSet<FuncId>,
) -> bool {
    let mut plain = true;
    for f in &module.functions {
        if dead.contains(&f.id) {
            continue;
        }
        baka_analysis::walk::each_block_expr(&f.body, &mut |e| {
            if let Expr::Call { func, args } = e {
                let Some(path) = path_with(aliases, func) else {
                    return;
                };
                match path.as_slice() {
                    [name] if name == "setfenv" => plain = false,
                    // A zero-argument `getfenv()` is a read of `_G`, which the
                    // metatable checks below still guard. A level argument can
                    // name an environment this chunk does not own.
                    [name] if name == "getfenv" && !args.is_empty() => plain = false,
                    [name] if name == "getmetatable" || name == "setmetatable" => {
                        // Any metatable access can reach _G through a variable
                        // we do not model; be conservative.
                        if args.is_empty()
                            || args.iter().any(|a| {
                                value_names_library(aliases, a)
                                    || path_with(aliases, a)
                                        .map(|p| p == ["_G"])
                                        .unwrap_or(false)
                            })
                        {
                            plain = false;
                        }
                    }
                    [lib, name] if (lib == "debug" && name == "setmetatable")
                        || (lib == "debug" && name == "getmetatable") =>
                    {
                        plain = false;
                    }
                    _ => {}
                }
            }
        });
    }
    plain
}

/// Whether a table key expression is a literal that can be used as a key
/// without raising. Lua rejects nil and NaN keys; every other literal is valid.
/// A key that is not a literal might evaluate to one of those, so it is refused.
pub(crate) fn safe_table_key(e: &Expr) -> bool {
    match e.as_literal() {
        Some(Literal::Str(_)) | Some(Literal::Int(_)) | Some(Literal::Bool(_)) => true,
        Some(Literal::Num(v)) => !v.is_nan(),
        _ => false,
    }
}

/// The literal numeric value of a number expression, including an unfolded
/// negation of a literal.
fn literal_number(e: &Expr) -> Option<f64> {
    match e {
        Expr::Const(Literal::Int(v)) => Some(*v as f64),
        Expr::Const(Literal::Num(v)) => Some(*v),
        Expr::Unary { op: baka_parser::UnOp::Neg, operand } => Some(-literal_number(operand)?),
        _ => None,
    }
}

/// Whether an expression may be removed from a value list whose surplus is
/// already discarded. Lua still evaluates every expression of the list, so
/// only an expression that can neither take effect nor raise may be dropped;
/// a call or a raising operand must stay so the printed statement keeps its
/// evaluation. This is a deliberately small subset of [`read_is_pure`]: the
/// list is printed without the environment proof the other passes carry, and
/// keeping a harmless extra value is always safe.
pub fn value_is_discardable(e: &Expr) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(v) | TableEntry::Named { value: v, .. } => value_is_discardable(v),
            TableEntry::Indexed { key, value } => {
                safe_table_key(key) && value_is_discardable(value)
            }
        }),
        // A Luau type cast is compile-time only and never checks at run time.
        Expr::TypeAssert(inner, _) => value_is_discardable(inner),
        _ => false,
    }
}

/// Purity of read-only expressions under a verified environment. This extends
/// Expr::is_pure to global reads and to indexing a pristine library table,
/// both of which have no observable side effects once the environment is plain
/// and the library tables are untouched.
///
/// Purity also means the evaluation cannot raise: a table constructor with a
/// nil or NaN key, an integer division or modulo by zero and an index that
/// would walk into a non-table library member are excluded, because dropping
/// such an expression would remove its error.
pub fn read_is_pure(e: &Expr, libs: &LibraryKnowledge) -> bool {
    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
        Expr::Global(_) => libs.environment_plain,
        Expr::Index(obj, key) => {
            if !safe_table_key(key) {
                return false;
            }
            match obj.as_ref() {
                Expr::Table(_) => read_is_pure(obj, libs),
                Expr::Const(Literal::Str(_)) => true,
                other => {
                    if !libs.pristine {
                        return false;
                    }
                    // Only a library root is a table. Indexing a member such as
                    // string.sub or math.pi would index a function or a number
                    // and raise.
                    match libs.path_of(other) {
                        Some(path) if path.len() == 1 => {
                            LibraryKnowledge::is_library_root(&path[0])
                        }
                        _ => false,
                    }
                }
            }
        }
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(v) | TableEntry::Named { value: v, .. } => read_is_pure(v, libs),
            TableEntry::Indexed { key, value } => {
                safe_table_key(key) && read_is_pure(value, libs)
            }
        }),
        Expr::Binary { op, lhs, rhs } => {
            if op.is_logical() {
                return read_is_pure(lhs, libs) && read_is_pure(rhs, libs);
            }
            if *op == baka_parser::BinOp::Concat {
                return matches!(lhs.as_const(), Some(Literal::Str(_)))
                    && matches!(rhs.as_const(), Some(Literal::Str(_)));
            }
            if !(lhs.is_number_expr() && rhs.is_number_expr()) {
                return false;
            }
            match op {
                // Integer floor division and modulo raise when the divisor is
                // zero. A float zero is refused as well, which is conservative
                // and keeps the rule independent of the numeric subtype.
                baka_parser::BinOp::IDiv | baka_parser::BinOp::Mod => {
                    literal_number(rhs).is_some_and(|v| v != 0.0)
                }
                _ => true,
            }
        }
        // The constant-power shortcut only avoids `pow` for a numeric base.
        // Any other value dispatches `__pow`, which can run user code.
        Expr::FastPow { base, .. } => base.is_number_expr(),
        Expr::Unary { op: baka_parser::UnOp::Not, operand } => read_is_pure(operand, libs),
        Expr::Unary { op: baka_parser::UnOp::Len, operand } => match operand.as_ref() {
            Expr::Const(Literal::Str(_)) => true,
            Expr::Table(_) => read_is_pure(operand, libs),
            _ => false,
        },
        Expr::Unary { op: baka_parser::UnOp::Neg, operand } => operand.is_number_expr(),
        // Bitwise negation requires an integer representation. Only an integer
        // literal is guaranteed to have one; a float such as 1.5 raises.
        Expr::Unary { op: baka_parser::UnOp::BNot, operand } => {
            matches!(operand.as_ref(), Expr::Const(Literal::Int(_)))
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => read_is_pure(inner, libs),
        Expr::IfExpr { cond, then_body, else_body } => {
            read_is_pure(cond, libs)
                && read_is_pure(then_body, libs)
                && read_is_pure(else_body, libs)
        }
        // An interpolated string coerces each part, which dispatches a
        // __tostring metamethod for a table or userdata. Only primitive
        // literals are guaranteed to have no effect.
        Expr::Interp(parts) => parts.iter().all(|p| match p {
            InterpPartIr::Str(_) => true,
            InterpPartIr::Expr(e) => matches!(
                e.as_const(),
                Some(
                    Literal::Str(_)
                        | Literal::Int(_)
                        | Literal::Num(_)
                        | Literal::Bool(_)
                        | Literal::Nil
                )
            ),
        }),
        Expr::Call { func, args } => {
            // Compiling a chunk never runs it. A pristine `load` or
            // `loadstring` with a literal source and literal name, mode and
            // environment arguments therefore has no observable effect: it
            // either returns a function or nil plus a message. This is what
            // lets dead-code elimination drop a loader after its calls were
            // folded, e.g. `local f = load("return n * 2", "c", "t", {n=21})`.
            match (func.as_ref(), args.as_slice()) {
                (Expr::Global(g), [source, rest @ ..])
                    if (g == "load" || g == "loadstring")
                        && libs.pristine
                        && libs.environment_plain
                        && args.len() <= 4
                        && matches!(source.as_literal(), Some(Literal::Str(_))) =>
                {
                    // The chunk name and mode are optional strings or numbers
                    // (nil means the default); a boolean or table raises. The
                    // environment may be any pure expression: a non-table only
                    // makes the returned function fail when it is called,
                    // which has not happened.
                    fn optional_string(a: Option<&Expr>) -> bool {
                        match a {
                            None => true,
                            Some(a) => matches!(
                                a.as_literal(),
                                Some(
                                    Literal::Str(_)
                                        | Literal::Int(_)
                                        | Literal::Num(_)
                                        | Literal::Nil
                                )
                            ),
                        }
                    }
                    optional_string(rest.first())
                        && optional_string(rest.get(1))
                        && rest.get(2).map_or(true, |a| read_is_pure(a, libs))
                }
                _ => false,
            }
        }
        Expr::MethodCall { .. } | Expr::Vararg => false,
    }
}
