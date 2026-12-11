//! Certificate that a module never replaces, mutates or leaks the root
//! environment.
//!
//! Obfuscated chunks routinely spell a stock library through the global table:
//! `local G = _G; return G.string.sub(s, i, j)`, or through `getfenv()`. The
//! library proof in [`crate::library`] already follows those aliases, but the
//! structural passes refuse the module as soon as they see the name `_G`,
//! because a dynamic index, a `setfenv`, a metatable or an escape could make
//! the table a later read observes different from the sandbox's root table.
//!
//! This module proves the missing fact once and lets every gate rely on it.
//! The certificate holds only when all of the following are proven on the MIR:
//!
//! 1. no `setfenv` occurrence at all, including an alias declaration;
//! 2. no `_ENV` binding or read and no implicit `_ENV` assignment;
//! 3. no `load`/`loadstring` call with a non-nil environment argument;
//! 4. no free `debug` name and no `_G.debug` path;
//! 5. no `setmetatable`/`getmetatable` call whose argument may be the
//!    environment;
//! 6. `getfenv` only as a zero-argument call or as a single-assignment local
//!    alias that is called with zero arguments;
//! 7. the environment value itself is only read: compared, used as the base of
//!    a literal-key index, returned, or bound to a single-assignment local
//!    alias. It is never passed to a call (including `print`), stored in a
//!    constructor or a global, or handed to an unknown callee;
//! 8. no assignment target rooted at the environment, an alias or a
//!    `getfenv()` result, and no write to a standard-library root (those
//!    tables are fields of the global table);
//! 9. the environment is not returned from a function that can run. A function
//!    that is only bound to a local the module never reads is dead and its
//!    return is unobservable; any other function may hand the table to code
//!    this certificate does not follow, so its environment return refuses.
//!
//! Soundness: if the module cannot replace the environment or a library root,
//! cannot install or read a metatable through it, cannot change `setfenv`, and
//! cannot pass the environment object anywhere that could retain it, then every
//! `_G` read (including through a single-assignment alias or a zero-argument
//! `getfenv()`) observes the same immutable library tables the sandbox starts
//! with. A later library fold therefore evaluates exactly the table the original
//! expression would read. Ordinary global writes are still allowed: they do not
//! replace the environment object or a standard-library binding, and the
//! pristine proof handles a write that would replace a library member.
//!
//! The proof is deliberately conservative. An alias that is assigned twice, a
//! computed `_G` key, an unmodelled escape, a loader call with a custom
//! environment or any doubt refuses the certificate and keeps the previous
//! refusal, which is always safe.

use crate::library::path_with;
use baka_ir::*;
use baka_parser::BinOp;
use std::collections::BTreeMap;


/// Prove the root-environment certificate from the module alone.
///
/// Consumers that already hold the alias map call `root_env_ok_with`
/// instead, so a single analysis can serve every gate.
pub fn root_env_ok(module: &Module) -> bool {
    let defs = crate::library::collect_definitions(module);
    let aliases = crate::library::resolve_aliases(&defs);
    root_env_ok_with(module, &aliases)
}

/// Prove the root-environment certificate with aliases that the caller
/// already resolved. The aliases must be the result of `resolve_aliases` on
/// this exact module.
pub(crate) fn root_env_ok_with(
    module: &Module,
    aliases: &BTreeMap<VarId, Vec<String>>,
) -> bool {
    if module.env.is_some() {
        return false;
    }
    // `_ENV` is either the implicit chunk upvalue or a lexical binding. Both
    // are environment state this certificate does not model, so even an unused
    // declaration refuses it.
    if module.vars.iter().any(|var| var.name == "_ENV") {
        return false;
    }
    // A function that can run must not hand the environment to its caller:
    // the caller could write through the result, and the certificate follows
    // bindings, not values that flow back through call results. A closure
    // bound to a local the module never reads cannot run, so its return is
    // unobservable and stays allowed.
    for fid in callable_functions(module) {
        if fid == module.main {
            // The chunk's return value belongs to the host, and nothing in
            // this module runs after the statement that produced it.
            continue;
        }
        if block_returns_env(&module.functions[fid as usize].body, aliases) {
            return false;
        }
    }
    module.functions.iter().all(|function| block_ok(&function.body, aliases))
}

/// The functions this module can actually run.
///
/// Main is the entry point. A closure created by a local declaration is
/// callable only when the binding is read somewhere; a closure that appears in
/// any other position (a call argument, a table constructor, a return value or
/// a direct call) can be run by code the certificate does not follow and is
/// treated as callable as well. This is conservative in the safe direction: a
/// closure the module cannot prove dead is assumed to run.
fn callable_functions(module: &Module) -> std::collections::BTreeSet<FuncId> {
    use std::collections::{BTreeMap as Map, BTreeSet as Set};

    let mut referenced: Set<VarId> = Set::new();
    let mut occurrences: Map<FuncId, usize> = Map::new();
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            match e {
                Expr::Var(var) => {
                    referenced.insert(*var);
                }
                Expr::Closure(fid) => {
                    *occurrences.entry(*fid).or_default() += 1;
                }
                _ => {}
            }
        });
    }

    // A closure bound directly to a local that is never referenced has no
    // reader, so the module cannot call it. Every other occurrence is
    // callable. Counting occurrences instead of trusting a single binding
    // keeps a duplicate closure expression from being written off as dead.
    let mut dead: Map<FuncId, usize> = Map::new();
    fn count_dead(block: &Block, referenced: &Set<VarId>, dead: &mut Map<FuncId, usize>) {
        for st in &block.stmts {
            if let StmtKind::Local { vars, values } = &st.kind {
                for (index, var) in vars.iter().enumerate() {
                    if referenced.contains(var) {
                        continue;
                    }
                    if let Some(Expr::Closure(fid)) = values.get(index) {
                        *dead.entry(*fid).or_default() += 1;
                    }
                }
            }
            match &st.kind {
                StmtKind::Do(inner) => count_dead(inner, referenced, dead),
                StmtKind::If { branches, else_block } => {
                    for (_, body) in branches {
                        count_dead(body, referenced, dead);
                    }
                    if let Some(body) = else_block {
                        count_dead(body, referenced, dead);
                    }
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                    count_dead(body, referenced, dead)
                }
                StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                    count_dead(body, referenced, dead)
                }
                _ => {}
            }
        }
    }
    for function in &module.functions {
        count_dead(&function.body, &referenced, &mut dead);
    }

    let mut callable = Set::new();
    callable.insert(module.main);
    for (fid, total) in occurrences {
        let dead_here = dead.get(&fid).copied().unwrap_or(0);
        if total > dead_here {
            callable.insert(fid);
        }
    }
    callable
}

/// Whether any return statement in the block may produce the environment.
fn block_returns_env(block: &Block, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    let mut found = false;
    fn walk(block: &Block, aliases: &BTreeMap<VarId, Vec<String>>, found: &mut bool) {
        for st in &block.stmts {
            match &st.kind {
                StmtKind::Return { values } => {
                    if values.iter().any(|value| may_be_env(aliases, value)) {
                        *found = true;
                    }
                }
                StmtKind::Do(inner) => walk(inner, aliases, found),
                StmtKind::If { branches, else_block } => {
                    for (_, body) in branches {
                        walk(body, aliases, found);
                    }
                    if let Some(body) = else_block {
                        walk(body, aliases, found);
                    }
                }
                StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                    walk(body, aliases, found)
                }
                StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                    walk(body, aliases, found)
                }
                _ => {}
            }
        }
    }
    walk(block, aliases, &mut found);
    found
}

/// What an expression position permits.
#[derive(Clone, Copy)]
struct Use {
    /// The environment value itself may appear here.
    env: bool,
    /// The `getfenv` function value may appear here.
    getfenv: bool,
    /// A `load`/`loadstring` function value may appear here.
    loader: bool,
}

impl Use {
    /// A value use that may retain the environment or run a loader later.
    const FORBIDDEN: Self = Self { env: false, getfenv: false, loader: false };
    /// A return or a comparison operand: the environment value may be read.
    const ENV: Self = Self { env: true, getfenv: false, loader: false };
    /// A callee position: a direct `getfenv` or loader is checked by the call
    /// before the callee is traversed.
    const CALLEE: Self = Self { env: false, getfenv: true, loader: true };

    fn value(env: bool, getfenv: bool, loader: bool) -> Self {
        Self { env, getfenv, loader }
    }
}

/// The resolved path names a dangerous binding, or an environment value in a
/// position that does not allow one.
fn path_ok(path: &[String], use_: Use) -> bool {
    let Some(first) = path.first() else {
        return true;
    };
    match first.as_str() {
        // Any occurrence of these names, including a field read rooted at one,
        // is refused. `debug` can rebind a cell; `setfenv` can replace an
        // environment. `_ENV` is never modelled as a value here.
        "setfenv" | "debug" | "_ENV" => false,
        "getfenv" => path.len() == 1 && use_.getfenv,
        "load" | "loadstring" => path.len() == 1 && use_.loader,
        "_G" => path.len() == 1 && use_.env,
        _ => true,
    }
}

/// Whether an expression may evaluate to the environment table itself.
///
/// Direct reads, a single-assignment alias and a zero-argument `getfenv()`
/// are covered by `path_with`. A logical choice or a Luau if-expression that
/// selects between the environment and another value is not a direct alias, but
/// it can still yield the environment, so it must be refused wherever the value
/// would escape. The same propagation keeps the assignment and return rules
/// honest without tracking a second alias layer.
fn may_be_env(aliases: &BTreeMap<VarId, Vec<String>>, e: &Expr) -> bool {
    match e {
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => may_be_env(aliases, inner),
        Expr::Binary { op: BinOp::And | BinOp::Or, lhs, rhs } => {
            may_be_env(aliases, lhs) || may_be_env(aliases, rhs)
        }
        Expr::IfExpr { then_body, else_body, .. } => {
            may_be_env(aliases, then_body) || may_be_env(aliases, else_body)
        }
        _ => path_with(aliases, e).is_some_and(|path| path == ["_G"]),
    }
}

/// A literal `nil`, the only environment argument a loader may receive.
fn is_nil(e: &Expr) -> bool {
    matches!(e, Expr::Const(Literal::Nil))
}

/// Whether a function body can reach a shared metatable.
///
/// `getmetatable` exposes the shared string metatable and `debug` can replace
/// it, so either mention rules out method-form string folding. Without the
/// root-environment certificate the global table itself is treated the same
/// way, because a dynamic field read could select one of those names. The scan
/// resolves aliases and literal indexes first, so `_G.getmetatable` and a
/// certified alias of `_G` reach the same refusal as the direct name, while a
/// `_G.string` read that the certificate proves safe does not.
pub(crate) fn body_reaches_metatable(
    block: &Block,
    aliases: &BTreeMap<VarId, Vec<String>>,
    root_env: bool,
) -> bool {
    let mut reached = false;
    baka_analysis::walk::each_block_expr(block, &mut |e| {
        let Some(path) = path_with(aliases, e) else {
            return;
        };
        let Some(first) = path.first() else {
            return;
        };
        if matches!(first.as_str(), "getmetatable" | "debug")
            || (!root_env && matches!(first.as_str(), "_G" | "getfenv"))
        {
            reached = true;
        }
    });
    reached
}

fn block_ok(block: &Block, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    block.stmts.iter().all(|st| stmt_ok(st, aliases))
}

fn stmt_ok(st: &Statement, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    match &st.kind {
        StmtKind::Local { vars, values } => values.iter().enumerate().all(|(index, value)| {
            let target = vars.get(index).copied();
            binding_ok(value, target, aliases)
        }),
        StmtKind::Assign { targets, values } => {
            for target in targets {
                if !place_ok(target, aliases) {
                    return false;
                }
            }
            values.iter().enumerate().all(|(index, value)| {
                let target = targets.get(index).and_then(|place| match place {
                    Place::Var(var) => Some(*var),
                    _ => None,
                });
                binding_ok(value, target, aliases)
            })
        }
        StmtKind::Expr(e) => expr_ok(e, aliases, Use::FORBIDDEN),
        StmtKind::Do(inner) => block_ok(inner, aliases),
        StmtKind::If { branches, else_block } => {
            branches.iter().all(|(cond, body)| {
                expr_ok(cond, aliases, Use::FORBIDDEN) && block_ok(body, aliases)
            }) && else_block.as_ref().map(|body| block_ok(body, aliases)).unwrap_or(true)
        }
        StmtKind::While { cond, body } => {
            expr_ok(cond, aliases, Use::FORBIDDEN) && block_ok(body, aliases)
        }
        StmtKind::Repeat { body, cond } => {
            block_ok(body, aliases) && expr_ok(cond, aliases, Use::FORBIDDEN)
        }
        StmtKind::NumericFor { start, limit, step, body, .. } => {
            expr_ok(start, aliases, Use::FORBIDDEN)
                && expr_ok(limit, aliases, Use::FORBIDDEN)
                && step.as_ref().map(|e| expr_ok(e, aliases, Use::FORBIDDEN)).unwrap_or(true)
                && block_ok(body, aliases)
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            exprs.iter().all(|e| expr_ok(e, aliases, Use::FORBIDDEN)) && block_ok(body, aliases)
        }
        // The environment value may be returned: a caller of the chunk cannot
        // mutate it before the returns that follow, and a helper that hands the
        // environment back is still refused by the pristine escape proof when a
        // library fold would depend on that caller.
        StmtKind::Return { values } => {
            values.iter().all(|e| expr_ok(e, aliases, Use::ENV))
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => true,
    }
}

/// A value written to a binding. Only a single-assignment local may hold the
/// environment, a `getfenv` alias or a loader alias; every other target is an
/// escape.
fn binding_ok(
    value: &Expr,
    target: Option<VarId>,
    aliases: &BTreeMap<VarId, Vec<String>>,
) -> bool {
    let target_alias = target.and_then(|var| aliases.get(&var));
    let path = path_with(aliases, value);

    if may_be_env(aliases, value) {
        // A logical environment value has no single path, so it is never a
        // tracked alias. It may only be read, not stored.
        return path
            .as_deref()
            .is_some_and(|path| path.len() == 1 && path[0] == "_G")
            && target_alias.is_some_and(|alias| alias.len() == 1 && alias[0] == "_G")
            && expr_ok(value, aliases, Use::ENV);
    }

    match path.as_deref() {
        Some([name]) if name == "getfenv" => {
            target_alias.is_some_and(|alias| alias == &["getfenv".to_string()])
                && expr_ok(value, aliases, Use::value(false, true, false))
        }
        Some([name]) if name == "load" || name == "loadstring" => {
            target_alias.is_some_and(|alias| alias == &[name.to_string()])
                && expr_ok(value, aliases, Use::value(false, false, true))
        }
        _ => expr_ok(value, aliases, Use::FORBIDDEN),
    }
}

fn place_ok(place: &Place, aliases: &BTreeMap<VarId, Vec<String>>) -> bool {
    match place {
        Place::Var(_) => true,
        Place::Global(name) => {
            // Replacing a standard-library binding or one of the environment
            // entry points makes every later read unproven.
            !(matches!(
                name.as_str(),
                "_G" | "setfenv" | "getfenv" | "debug" | "_ENV" | "load" | "loadstring"
            ) || is_library_root(name))
        }
        Place::Index { obj, key } => {
            if may_be_env(aliases, obj) {
                return false;
            }
            if let Some(path) = path_with(aliases, obj) {
                if path == ["_G"] || path.first().is_some_and(|root| is_library_root(root))
                {
                    return false;
                }
            }
            expr_ok(obj, aliases, Use::FORBIDDEN) && expr_ok(key, aliases, Use::FORBIDDEN)
        }
    }
}

/// Local alias for a helper that avoids importing `LibraryKnowledge` just for
/// its associated function. It is the same whitelist the library proof uses.
fn is_library_root(name: &str) -> bool {
    crate::library::LibraryKnowledge::is_library_root(name)
}

fn expr_ok(e: &Expr, aliases: &BTreeMap<VarId, Vec<String>>, use_: Use) -> bool {
    if let Some(path) = path_with(aliases, e) {
        if !path_ok(&path, use_) {
            return false;
        }
    }

    match e {
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Vararg | Expr::Closure(_) => true,
        Expr::Index(obj, key) => {
            if may_be_env(aliases, obj) {
                // Only a literal key is proven not to select `setfenv` or
                // `debug` at run time. A computed key keeps the old refusal.
                if !matches!(key.as_ref(), Expr::Const(_)) {
                    return false;
                }
                return expr_ok(obj, aliases, Use::ENV) && expr_ok(key, aliases, Use::FORBIDDEN);
            }
            expr_ok(obj, aliases, Use::FORBIDDEN) && expr_ok(key, aliases, Use::FORBIDDEN)
        }
        Expr::Call { func, args } => {
            let func_path = path_with(aliases, func);
            if let Some(path) = func_path.as_deref() {
                match path {
                    [name] if name == "getfenv" => {
                        if !args.is_empty() {
                            return false;
                        }
                    }
                    [name] if name == "load" => {
                        if args.len() > 3 && !is_nil(&args[3]) {
                            return false;
                        }
                    }
                    [name] if name == "loadstring" => {
                        if args.len() > 1 && !is_nil(&args[1]) {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            // The environment table itself must not cross a call boundary.
            // This also refuses `print(_G)`, whose text would expose it and
            // whose callee could in principle retain its argument.
            if args.iter().any(|arg| may_be_env(aliases, arg)) || may_be_env(aliases, func) {
                return false;
            }
            expr_ok(func, aliases, Use::CALLEE)
                && args.iter().all(|arg| expr_ok(arg, aliases, Use::FORBIDDEN))
        }
        Expr::MethodCall { obj, args, .. } => {
            // The receiver is passed as the first argument.
            if may_be_env(aliases, obj) || args.iter().any(|arg| may_be_env(aliases, arg)) {
                return false;
            }
            expr_ok(obj, aliases, Use::FORBIDDEN)
                && args.iter().all(|arg| expr_ok(arg, aliases, Use::FORBIDDEN))
        }
        Expr::Table(entries) => entries.iter().all(|entry| match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                !may_be_env(aliases, value) && expr_ok(value, aliases, Use::FORBIDDEN)
            }
            TableEntry::Indexed { key, value } => {
                !may_be_env(aliases, key)
                    && !may_be_env(aliases, value)
                    && expr_ok(key, aliases, Use::FORBIDDEN)
                    && expr_ok(value, aliases, Use::FORBIDDEN)
            }
        }),
        Expr::Binary { op, lhs, rhs } => match op {
            // A comparison only produces a boolean and cannot hand the table
            // to anyone, so the environment may be one of its operands.
            BinOp::Eq
            | BinOp::Ne
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge => {
                expr_ok(lhs, aliases, Use::ENV) && expr_ok(rhs, aliases, Use::ENV)
            }
            // A logical choice may evaluate to the environment, so it is only
            // allowed where the environment value is allowed.
            BinOp::And | BinOp::Or => {
                expr_ok(lhs, aliases, use_) && expr_ok(rhs, aliases, use_)
            }
            // Arithmetic and concatenation on a table would invoke a
            // metamethod; no listed use allows it.
            _ => {
                expr_ok(lhs, aliases, Use::FORBIDDEN)
                    && expr_ok(rhs, aliases, Use::FORBIDDEN)
            }
        },
        Expr::Unary { operand, .. } => expr_ok(operand, aliases, Use::FORBIDDEN),
        Expr::FastPow { base, .. } => expr_ok(base, aliases, Use::FORBIDDEN),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr_ok(inner, aliases, use_),
        Expr::IfExpr { cond, then_body, else_body } => {
            expr_ok(cond, aliases, Use::FORBIDDEN)
                && expr_ok(then_body, aliases, use_)
                && expr_ok(else_body, aliases, use_)
        }
        Expr::Interp(parts) => parts.iter().all(|part| match part {
            InterpPartIr::Str(_) => true,
            InterpPartIr::Expr(inner) => expr_ok(inner, aliases, Use::FORBIDDEN),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baka_ir::lower_chunk;
    use baka_parser::parse;

    fn module(src: &str) -> Module {
        let chunk = parse(src).expect("parse");
        lower_chunk(&chunk).expect("lower")
    }

    fn cert(src: &str) -> bool {
        root_env_ok(&module(src))
    }

    #[test]
    fn accepts_a_library_read_through_both_environment_spellings() {
        assert!(cert(
            r#"local G = _G local f = getfenv return G.string.sub("abcdef", 2, 3)"#
        ));
    }

    #[test]
    fn accepts_a_never_called_gate_that_returns_the_environment() {
        assert!(cert(
            r#"local function gate() local y = _G local Z = getfenv return Z() or y end
               local x = 6 * 7
               return x"#
        ));
    }

    #[test]
    fn accepts_the_reads_the_certificate_promises() {
        let accepted = [
            r#"local G = _G return G.string.sub("abcdef", 2, 3)"#,
            r#"local G = _G return G["string"].sub("abcdef", 2, 3)"#,
            r#"local G = _G return G[1]"#,
            r#"local G = _G return G == nil"#,
            r#"local G = _G return G"#,
            r#"return _G"#,
            r#"local f = getfenv return f()"#,
            r#"local f = getfenv local G = f() return G.string.sub("abcdef", 2, 3)"#,
            r#"local f = load return f("return 1")"#,
            r#"local function f(x) return 42 end return f(nil)"#,
            r#"getmetatable({}) return 42"#,
            r#"print(1) return 42"#,
        ];
        for src in accepted {
            assert!(cert(src), "certificate refused:\n{src}");
        }
    }

    #[test]
    fn refuses_every_environment_escape_and_accepts_the_same_shape_without_it() {
        // The refused source on the left and a control on the right that only
        // removes the offending write or call. The certificate must reject the
        // first and accept the second, so a fix cannot simply refuse all these
        // shapes.
        let pairs = [
            (
                r#"local G = _G G.string = {} return G.string.sub("abcdef", 2, 3)"#,
                r#"local G = _G return G.string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local G = _G local key = "string" G[key] = {} return string.sub("abcdef", 2, 3)"#,
                r#"local G = _G local key = "string" return string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"setfenv(1, {}) return string.sub("abcdef", 2, 3)"#,
                r#"return string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local f = setfenv f(1, {}) return string.sub("abcdef", 2, 3)"#,
                r#"return string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local G = getfenv(2) return G.string.sub("abcdef", 2, 3)"#,
                r#"local G = getfenv() return G.string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local f = load("return 1", "", "t", {}) return f()"#,
                r#"local f = load("return 1") return f()"#,
            ),
            (
                r#"local f = loadstring("return 1", "chunk") return f()"#,
                r#"local f = loadstring("return 1") return f()"#,
            ),
            (r#"_ENV = {} return 42"#, r#"return 42"#),
            (
                r#"local function f(x) return 42 end return f(_G)"#,
                r#"local function f(x) return 42 end return f(nil)"#,
            ),
            (
                r#"setmetatable(_G, {}) return string.sub("abcdef", 2, 3)"#,
                r#"setmetatable({}, {}) return string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local G = _G local key = 1 return G[key]"#,
                r#"local G = _G return G[1]"#,
            ),
            (r#"local G = _G return {G}"#, r#"local G = _G return {1}"#),
            (r#"local G = _G x = G return 42"#, r#"local G = _G x = 1 return 42"#),
            (r#"_G = {} return 42"#, r#"return 42"#),
            (
                r#"debug.traceback() return string.sub("abcdef", 2, 3)"#,
                r#"return string.sub("abcdef", 2, 3)"#,
            ),
            (
                r#"local G = _G getmetatable(G) return 42"#,
                r#"getmetatable({}) return 42"#,
            ),
            (r#"local G = _G print(G) return 42"#, r#"print(1) return 42"#),
            (r#"local G = _G G = nil return 42"#, r#"local G = _G return 42"#),
            (
                r#"local function gate() return _G end gate().string = {} return 42"#,
                r#"local function gate() return _G end return 42"#,
            ),
            (
                r#"local function gate() return _G end local G = gate() G.string = {} return 42"#,
                r#"local function gate() return _G end return 42"#,
            ),
        ];
        for (refused, control) in pairs {
            assert!(!cert(refused), "certificate accepted:\n{refused}");
            assert!(cert(control), "control refused:\n{control}");
        }
    }

    #[test]
    fn refuses_a_runnable_helper_that_returns_the_environment() {
        // Returning the environment from the chunk is allowed, and so is a
        // return from a closure nothing reads. A callable helper could hand
        // the table to a caller the certificate does not follow, so calling
        // one refuses even when the result is discarded.
        assert!(cert("local function gate() return _G end return 42"));
        assert!(!cert(
            "local function gate() return _G end gate() return 42"
        ));
        assert!(!cert(
            "local function gate() local y = _G return y end local x = gate() return 42"
        ));
    }
}
