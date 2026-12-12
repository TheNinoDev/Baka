//! Summary expansion of VM handler closures.
//!
//! A VM protected by a dispatch table stores its handlers as closures in a
//! literal table and calls them through a literal key. The key may be a name
//! (`vm:step(...)`), an integer or another literal key (`ops[op](vm)`), and
//! positional constructor entries take the consecutive integer keys Lua
//! assigns them. This pass copies the exact body of a handler to a dispatch
//! site, so the interpreter loop reads as ordinary code instead of a table
//! lookup. It never executes the handler or decodes an instruction set; it
//! proves the call identity and preserves evaluation order, multiple returns,
//! errors and locals.
//!
//! Preconditions, all proven on the MIR:
//!
//!   * the dispatch table is one literal constructor, an optional
//!     `setmetatable({...}, {})` wrapper around one, or an anonymous
//!     `setmetatable({...}, {}):method()` receiver; a reassigned `setmetatable`
//!     or a changed environment refuses the `setmetatable` forms. A table
//!     declared empty may instead take its handlers from the consecutive
//!     `t.key = function(...) ... end` stores right after the declaration
//!     (what `function t:name() end` lowers to), so no use can observe a
//!     partially built table; a goto or label in the same function can jump
//!     over those stores, so such a function is refused;
//!   * every handler field, whether a name, an integer key or a positional
//!     array entry, is a closure literal that is never replaced; a read of a
//!     handler key as a value, a write to a handler key, a dynamic key on the
//!     table or any other way for the table to escape refuses it;
//!   * a local table receiver is a variable with a single definition and it is
//!     never assigned, returned, passed to a call or stored in another table;
//!     a captured table is tracked only when the module uses no environment
//!     or debug introspection. Without the root-environment certificate it
//!     must also never index `_G` or `_ENV`, because `_G.debug`, `_ENV.debug`,
//!     `_G.getfenv`, `_G.setfenv`, `debug.setupvalue` and
//!     `debug.upvaluejoin` could otherwise rebind the upvalue cell without a
//!     visible write. The certificate refuses a dynamic key, `_G.debug` and
//!     `_G.setfenv`, so a certified literal-key library read is safe;
//!   * a handler may read or write an upvalue only when the same variable is
//!     visible at the call site, including a parameter or root-block local of
//!     an enclosing function that the call-site function does not itself use;
//!     a copied body keeps the original VarId, and the printed name must
//!     resolve to that binding and not to a same-named local. A closure
//!     created by the body is copied with its own frame: its locals are
//!     cloned, a reference to a handler local follows the copy, and an
//!     enclosing binding must be visible at the call site. A closure that
//!     captures the receiver is copied only when every use of the receiver in
//!     its body is safe under the same self rules: the clone rebinds that
//!     upvalue to the same table instance, so a known handler receiver and
//!     ordinary table data pass, while a bare read, a write, a handler field
//!     read or an escape still refuses the handler. A goto/label refuses the
//!     handler, except that a `continue`
//!     is always allowed (it binds to a loop inside the body) and a goto/label
//!     is allowed when the body has exactly one return as its last root
//!     statement: then every target lies inside the body and cannot bypass the
//!     return. Copied labels are renamed with a module-fresh name so they can
//!     neither collide with a caller label nor be entered from the caller.
//!     It never assigns its self parameter and never lets self escape:
//!     a bare read, an unknown method call, a handler field read, a dynamic
//!     self index and any write to a handler field are refused. Calls to
//!     another handler of the same table are allowed only when that handler is
//!     itself proven not to leak self (greatest fixed point);
//!   * when the module can change an environment (`_ENV`, `setfenv`, `debug`,
//!     `getfenv`, an environment alias), a handler may only be copied when its
//!     body reads no global, because the copied body would otherwise resolve
//!     the global in the caller's environment. A plain literal table is still
//!     eligible in that case, since its method lookup does not depend on
//!     `setmetatable`; independently, a body with a free name is not copied
//!     into a scope with a lexical `_ENV`, because the printed name would
//!     resolve through that binding instead of the implicit environment;
//!   * a handler that calls `error` with a non-literal level other than 0 or 1
//!     is not copied, because the copied call would report a different stack
//!     position;
//!   * a dispatch call may itself be the callee of an outer call
//!     (`vm:step()(...)`, or `(vm:step())()` when the source parenthesised
//!     it): a callee is evaluated before the argument list, so the handler
//!     body is expanded into a local declared before the statement and the
//!     outer call invokes that local. Only a statement that evaluates exactly
//!     one value of the form `f(...)` is rewritten this way; a dispatch call
//!     in an argument, operand or table-field position keeps its dispatch,
//!     because moving the handler's effects before values the original
//!     evaluated first would change the order.
//!   * a dispatch call may be a method call, a plain call that reads a literal
//!     handler key and passes the same stable table as its explicit first
//!     argument, or a plain `table[key](...)` call that passes only its own
//!     arguments. The first two bind the receiver to the handler's first
//!     parameter; the third does not and binds every parameter from the first
//!     explicit argument. A plain call whose first argument is the same table
//!     is the explicit-self spelling and binds the receiver; the table itself
//!     is never read as a value;
//!   * every explicit argument is evaluated once, left to right, into fresh
//!     temporaries before the body; the last argument keeps its expansion,
//!     every missing parameter is nil, and parameter locals keep their source
//!     names so an error message that names a parameter is unchanged;
//!   * a vararg handler is copied when every argument it observes has a fixed
//!     position: each value after the fixed parameters is bound to its own
//!     temporary and replaces `...`, with the Lua adjustment rules (a trailing
//!     `...` expands, anywhere else it is the first value or nil). A trailing
//!     call or vararg at the call site expands to a count the copy cannot name,
//!     so that site keeps the dispatch call; at a direct `return` site the
//!     substitution still keeps the expansion. A handler without a named
//!     first parameter receives the receiver through `...`, where the
//!     self-safety scan cannot follow it, so it is never copied;
//!   * `self` is bound to the receiver through a named local, so `self` reads
//!     keep their source name as well;
//!   * when every path returns the same number of values, every `return`
//!     becomes an assignment to result locals, a write to a return flag and a
//!     `break` out of a once-only `repeat`. A copied loop is followed by
//!     `if returned then break end`, so a return from inside a nested loop
//!     leaves the body exactly as the original function left. When the arity is
//!     unknown, a direct `return vm:step(...)` site copies the body verbatim
//!     instead: every copied `return` returns from the caller, which is what
//!     the caller did after the handler returned, and a fall-through returns
//!     no values;
//!   * a copied body is rewritten again with the self binding it now has, so a
//!     handler that calls another handler of the same table is expanded too; a
//!     depth bound and the global site budget stop a mutual pair, and the call
//!     that reaches the bound stays as written;
//!   * a non-return site takes one value or a fixed number from the sink, so
//!     the adjusted returns are distributed by the assignment. A direct
//!     `return vm:step(...)` site passes every return through: the arity is
//!     inferred across handler-to-handler calls when it is uniform, and the
//!     body is copied verbatim otherwise. A parenthesized return site still
//!     truncates to one value and needs that value to be proven;
//!
//! Refusal is always safe. A handler that is merely non-inlinable (an upvalue
//! that is not visible at this site) does not invalidate the table unless it
//! can let the table escape or change a handler field; the transform then
//! keeps the original call. A nested closure that only passes the receiver to
//! a handler of the same table stays inlinable, because the clone rebinds that
//! closure's receiver upvalue to the same table instance.

use crate::tables::{normalize_key, Key};
use baka_analysis::walk;
use baka_ir::*;
use baka_parser::{Language, Span};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct HandlerStats {
    pub sites: u64,
}

/// A copied handler body is deliberately small; the point is to expose the
/// dispatch logic, not to reproduce an arbitrarily large function.
const MAX_HANDLER_STATEMENTS: usize = 512;
const MAX_HANDLER_PARAMS: usize = 32;
const MAX_TABLES: usize = 64;
const MAX_SITES: u64 = 256;
const MAX_INLINED_STATEMENTS: usize = 16_384;
/// Bound the nested expansion of handler-to-handler calls. A real dispatch
/// chain is short; the bound also keeps a mutual pair from growing without end.
const MAX_INLINE_DEPTH: u32 = 16;
/// Bound the nested closures a copied handler may clone. A handler whose body
/// nests closures deeper than this keeps its dispatch call.
const MAX_CLONED_CLOSURE_DEPTH: u32 = 8;
/// Upper bound for the return-arity inference. A handler that can return more
/// values than this keeps its dispatch call.
const MAX_RETURN_ARITY: usize = 16;
/// Sentinel for a return path whose arity cannot be proven: a trailing call
/// that is not a handler of this table, a vararg, or a return list longer than
/// the inference bound. It never equals a real count, so the handler keeps its
/// dispatch call.
const UNPROVEN_RETURN_ARITY: usize = usize::MAX;

/// One table identity. A local table is its variable. An anonymous constructor
/// is identified by its first handler closure: a closure literal is created at
/// exactly one construction site, so the identity survives the moves the
/// rewrite performs, unlike an expression address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TableKey {
    Local(VarId),
    Anon(FuncId),
}

struct HandlerTable {
    handlers: BTreeMap<Key, FuncId>,
    /// Every handler key. A read or write of one of these is a use of the
    /// dispatch table itself, not of an ordinary field.
    keys: BTreeSet<Key>,
    /// The exact stores that installed a handler into a table declared empty.
    /// Their statement start, field key and closure identify the write that
    /// initialises the table rather than a later read-as-value escape.
    initializers: BTreeSet<(u32, Key, FuncId)>,
}

struct Handler {
    params: Vec<VarId>,
    body: Block,
    /// Variables the body resolves as upvalues. A copy may reference one only
    /// when the same variable is lexically visible at the call site; the
    /// printer then emits the same binding.
    upvalues: Vec<VarId>,
    inlinable: bool,
    /// The body reads `...`. The copy can only be expanded when the call site
    /// supplies a fixed number of extra arguments, so every one of them can be
    /// bound to a temporary and spliced in place of the vararg.
    uses_vararg: bool,
    /// Names the body resolved as globals. A caller local with one of these
    /// names would capture the global read after inlining.
    globals: BTreeSet<String>,
    /// The body contains a goto or a label. Only a body with one tail return
    /// reaches this set, and its labels are renamed when it is copied.
    has_jump: bool,
}

struct Ctx {
    tables: BTreeMap<TableKey, HandlerTable>,
    /// Locals whose only write is a closure literal; a table field that names
    /// one certainly holds that closure.
    aliases: BTreeMap<VarId, FuncId>,
    summaries: BTreeMap<(TableKey, FuncId), Handler>,
    unique_self: BTreeMap<FuncId, TableKey>,
    /// A handler's uniform return arity. A `return vm:step(...)` site passes
    /// every handler return to the caller, so it can only be replaced when
    /// every path returns the same number of values.
    return_arity: BTreeMap<FuncId, Option<usize>>,
    /// True for the Lua dialect, where a free name resolves through the
    /// innermost lexical `_ENV`. A copied body keeps `Expr::Global` for a free
    /// name, so it may only land where the implicit environment is active.
    lua_env: bool,
}

/// The variables whose binding is visible at a point of the program being
/// rewritten. A copied handler may reference an upvalue only when the same
/// VarId is visible at the call site, so the printer emits the same binding
/// instead of a same-named local. The name set answers a different question:
/// whether a visible local would capture a global the handler reads.
#[derive(Clone, Default)]
struct Scope {
    vars: BTreeSet<VarId>,
    names: BTreeSet<String>,
    /// The innermost visible `_ENV` binding. The printer preserves the source
    /// spelling of `_ENV` even when a second binding is visible, so the copy
    /// may reference one only when this is the same variable.
    env: Option<VarId>,
}

impl Scope {
    fn declare(&mut self, module: &Module, var: VarId) {
        self.vars.insert(var);
        if let Some(source) = module.vars.get(var as usize) {
            self.names.insert(source.name.clone());
            if source.name == "_ENV" {
                self.env = Some(var);
            }
        }
    }

    fn shadows(&self, name: &str) -> bool {
        self.names.contains(name)
    }
}

#[derive(Default)]
struct Budget {
    sites: u64,
    statements: usize,
}

#[derive(Default)]
struct NamePool {
    used: BTreeSet<String>,
    next: u32,
}

impl NamePool {
    fn fresh(&mut self, kind: &str) -> String {
        loop {
            self.next = self.next.saturating_add(1);
            let name = format!("__baka_{kind}{}", self.next);
            if !self.used.contains(&name) {
                self.used.insert(name.clone());
                return name;
            }
        }
    }
}

pub fn run(module: &mut Module) -> HandlerStats {
    let defs = crate::library::collect_definitions(module);
    // A local whose only write is a closure literal always holds that same
    // closure. It is the readable spelling of a handler table filled from
    // named functions, and resolving it cannot go stale because a function
    // value is immutable and a second write excludes the variable.
    let aliases: BTreeMap<VarId, FuncId> = defs
        .iter()
        .filter_map(|(var, writes)| match writes.as_slice() {
            [Some(Expr::Closure(fid))] => Some((*var, *fid)),
            _ => None,
        })
        .collect();
    if !has_closure_table(module, &aliases) {
        return HandlerStats::default();
    }
    let library_aliases = crate::library::resolve_aliases(&defs);
    let dead = crate::reach::dead_functions(module);
    let root_env = crate::root_env::root_env_ok_with_dead(module, &library_aliases, &dead);
    let env_tampered = env_introspection(module, root_env, &dead);
    let setmetatable_written = global_written(module, "setmetatable", &dead);
    let reachable = crate::reachable_functions(module);
    let captured: BTreeSet<VarId> = module
        .functions
        .iter()
        .enumerate()
        .filter(|(fid, _)| reachable.get(*fid).copied().unwrap_or(false))
        .flat_map(|(_, f)| f.upvalues.iter().copied())
        .collect();

    let mut tables: BTreeMap<TableKey, HandlerTable> = BTreeMap::new();
    let allow_setmetatable = !env_tampered && !setmetatable_written;
    // A captured table is safe to track unless the module can rebind the
    // upvalue cell without a visible write. Only debug.upvaluejoin and
    // debug.setupvalue can do that, and any debug reference already makes
    // the module environment-tampered, so a captured table stays refused
    // there.
    // A field read through the global table can reach the same introspection
    // as a direct name: `_G.debug`, `_G.getfenv` and `_G.setfenv` are real
    // aliases, and `_G[key]` may select one at run time.
    let allow_captured = !env_tampered && !global_table_indexed(module, root_env, &dead);
    collect_local_tables(
        module,
        &defs,
        &aliases,
        &captured,
        allow_captured,
        allow_setmetatable,
        &mut tables,
    );
    collect_assigned_tables(
        module,
        &defs,
        &aliases,
        &captured,
        allow_captured,
        &mut tables,
    );
    if allow_setmetatable {
        collect_anonymous_tables(module, &reachable, &aliases, &mut tables);
    }
    if tables.is_empty() {
        return HandlerStats::default();
    }
    drop_escaped_tables(module, &reachable, &aliases, &mut tables);
    if tables.is_empty() {
        return HandlerStats::default();
    }

    // A handler that can change a handler field or let the table escape makes
    // every identity claim about that table unsound, so one unsafe handler
    // drops the whole table. Handler-to-handler calls feed a greatest fixed
    // point: a call is safe when its callee is safe.
    let mut summaries: BTreeMap<(TableKey, FuncId), Handler> = BTreeMap::new();
    let mut dropped: BTreeSet<TableKey> = BTreeSet::new();
    for (key, table) in &tables {
        let mut scans: BTreeMap<FuncId, Scan> = BTreeMap::new();
        for fid in table.handlers.values() {
            scans.insert(*fid, scan_handler(module, *fid, table));
        }
        let safe = self_safe_fixed_point(table, &scans);
        if !safe.values().all(|safe| *safe) {
            dropped.insert(*key);
            continue;
        }
        for fid in table.handlers.values() {
            let scan = &scans[fid];
            let function = &module.functions[*fid as usize];
            let inlinable = !scan.forbidden
                // A goto or label may only be copied when the body has one
                // return as its last root statement. Then every jump target
                // lies inside the body and cannot bypass that return, so the
                // return-arity proof stays exact; the labels are renamed when
                // the body is copied.
                && (!scan.has_jump || flat_tail_return(&function.body).is_some())
                && function.params.len() <= MAX_HANDLER_PARAMS
                // Without a named first parameter the receiver itself arrives
                // through `...`, where the self-safety scan cannot follow it.
                && !(scan.uses_vararg && function.params.is_empty())
                && scan.statements <= MAX_HANDLER_STATEMENTS
                && !scan.error_position
                && (!env_tampered || scan.globals.is_empty());
            summaries.insert(
                (*key, *fid),
                Handler {
                    params: function.params.clone(),
                    body: function.body.clone(),
                    upvalues: function.upvalues.clone(),
                    inlinable,
                    uses_vararg: scan.uses_vararg,
                    globals: scan.globals.clone(),
                    has_jump: scan.has_jump,
                },
            );
        }
    }
    for key in &dropped {
        tables.remove(key);
    }
    summaries.retain(|(key, _), _| tables.contains_key(key));
    if tables.is_empty() {
        return HandlerStats::default();
    }

    let unique_self = prove_self_tables(module, &reachable, &aliases, &tables);
    let return_arity = handler_return_arities(module, &tables);

    let ctx = Ctx {
        tables,
        aliases,
        summaries,
        unique_self,
        return_arity,
        lua_env: !matches!(module.language, Language::Luau),
    };
    let mut names = NamePool::default();
    for var in &module.vars {
        names.used.insert(var.name.clone());
    }
    // Labels are a separate namespace, but a copied label still must not
    // collide with any label the module already contains.
    for function in &module.functions {
        collect_jump_names(&function.body, &mut names.used);
    }
    for name in module.globals.keys() {
        names.used.insert(name.clone());
    }
    collect_global_names(module, &mut names.used);
    let mut budget = Budget::default();
    let mut stats = HandlerStats::default();
    for fid in 0..module.functions.len() {
        if !reachable.get(fid).copied().unwrap_or(false) {
            continue;
        }
        let mut scope = Scope::default();
        for upvalue in &module.functions[fid].upvalues {
            scope.declare(module, *upvalue);
        }
        for param in &module.functions[fid].params {
            scope.declare(module, *param);
        }
        declare_enclosing_bindings(module, fid as FuncId, &mut scope);
        let self_binding = module.functions[fid]
            .params
            .first()
            .copied()
            .and_then(|p0| {
                let key = *ctx.unique_self.get(&(fid as FuncId))?;
                Some((p0, key))
            });
        let body = std::mem::take(&mut module.functions[fid].body);
        let (body, sites) = rewrite_block(
            module,
            &ctx,
            &mut names,
            fid as FuncId,
            body,
            &scope,
            self_binding,
            0,
            &mut budget,
        );
        module.functions[fid].body = body;
        // Refresh even when this function had no site: a previous round's
        // dead-code pass may have removed the last use of an upvalue (the
        // temporary self binding of an expanded handler), and a stale entry
        // would keep the dispatch table marked as captured forever.
        recompute_upvalues(module, fid as FuncId);
        stats.sites += sites;
    }
    stats
}

/// Recompute the upvalue list of a function from the variables its rewritten
/// body still names. A copied handler can remove the last use of an upvalue or
/// add a reference to an enclosing local; a stale list would keep the table
/// marked as captured, so a later dead-code pass could not remove it.
///
/// The list is rebuilt in first-reference order, which is the order a lowering
/// of the printed output produces. Keeping that order matters for
/// `debug.getupvalue` and `debug.setupvalue`, whose positions are observable.
fn recompute_upvalues(module: &mut Module, fid: FuncId) {
    let mut used = Vec::new();
    collect_block_vars(&module.functions[fid as usize].body, &mut used);
    let mut seen = BTreeSet::new();
    let mut fresh = Vec::with_capacity(used.len());
    for var in used {
        let owner = module.var(var).func;
        // Only an ancestor binding can be an upvalue. Another pass may leave a
        // reference to a variable owned by a nested function after inlining it
        // into this one; treating that as a capture would mark a live local as
        // captured and block legitimate folding.
        if owner != fid && is_ancestor(module, owner, fid) && seen.insert(var) {
            fresh.push(var);
        }
    }
    module.functions[fid as usize].upvalues = fresh;
}

fn is_ancestor(module: &Module, owner: FuncId, fid: FuncId) -> bool {
    let mut current = module.functions[fid as usize].parent;
    while let Some(parent) = current {
        if parent == owner {
            return true;
        }
        current = module.functions[parent as usize].parent;
    }
    false
}

fn collect_block_vars(block: &Block, out: &mut Vec<VarId>) {
    for st in &block.stmts {
        collect_stmt_vars(st, out);
    }
}

fn collect_stmt_vars(st: &Statement, out: &mut Vec<VarId>) {
    match &st.kind {
        StmtKind::Local { values, .. } => {
            for e in values {
                collect_expr_vars(e, out);
            }
        }
        StmtKind::Assign { targets, values } => {
            // Assignment target prefixes are evaluated before the values, and
            // a plain target is a use of its binding.
            for target in targets {
                match target {
                    Place::Var(var) => out.push(*var),
                    Place::Index { obj, key } => {
                        collect_expr_vars(obj, out);
                        collect_expr_vars(key, out);
                    }
                    Place::Global(_) => {}
                }
            }
            for e in values {
                collect_expr_vars(e, out);
            }
        }
        StmtKind::Expr(e) => collect_expr_vars(e, out),
        StmtKind::Do(b) => collect_block_vars(b, out),
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, body) in branches {
                collect_expr_vars(cond, out);
                collect_block_vars(body, out);
            }
            if let Some(body) = else_block {
                collect_block_vars(body, out);
            }
        }
        StmtKind::While { cond, body } => {
            collect_expr_vars(cond, out);
            collect_block_vars(body, out);
        }
        StmtKind::Repeat { body, cond } => {
            collect_block_vars(body, out);
            collect_expr_vars(cond, out);
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            collect_expr_vars(start, out);
            collect_expr_vars(limit, out);
            if let Some(step) = step {
                collect_expr_vars(step, out);
            }
            collect_block_vars(body, out);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                collect_expr_vars(e, out);
            }
            collect_block_vars(body, out);
        }
        StmtKind::Return { values } => {
            for e in values {
                collect_expr_vars(e, out);
            }
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn collect_expr_vars(e: &Expr, out: &mut Vec<VarId>) {
    walk::each_expr(e, &mut |node| {
        if let Expr::Var(var) = node {
            out.push(*var);
        }
    });
}

/// Declare the bindings of enclosing functions that any nested function can
/// name. A copied handler may reference an ancestor local that the call-site
/// function does not itself use, so that local is not in the function's
/// upvalue list; the printer still emits the one name, and Lua captures it.
/// Only parameters and root-block locals of an ancestor are visible from a
/// nested function. A local declared inside a `do`, `if` or loop is not
/// added, so a copy that needs one keeps the conservative refusal.
fn declare_enclosing_bindings(module: &Module, fid: FuncId, scope: &mut Scope) {
    let mut defined_at = module.functions[fid as usize].span.start;
    let mut parent = module.functions[fid as usize].parent;
    while let Some(p) = parent {
        let function = &module.functions[p as usize];
        for param in &function.params {
            scope.declare(module, *param);
        }
        for st in &function.body.stmts {
            if let StmtKind::Local { vars, .. } = &st.kind {
                for var in vars {
                    if module.var(*var).decl_span.end <= defined_at {
                        scope.declare(module, *var);
                    }
                }
            }
        }
        defined_at = function.span.start;
        parent = function.parent;
    }
}

fn push_var(
    module: &mut Module,
    fid: FuncId,
    name: String,
    is_param: bool,
    synthetic: bool,
    ty: Option<String>,
    span: Span,
) -> Option<VarId> {
    let id = u32::try_from(module.vars.len()).ok()?;
    module.vars.push(Var {
        id,
        name,
        func: fid,
        is_param,
        synthetic,
        ty,
        hint: None,
        decl_span: span,
    });
    Some(id)
}

fn fresh_var(
    module: &mut Module,
    names: &mut NamePool,
    fid: FuncId,
    kind: &str,
    span: Span,
) -> Option<VarId> {
    let name = names.fresh(kind);
    push_var(module, fid, name, false, true, None, span)
}

fn clone_local(module: &mut Module, fid: FuncId, var: VarId) -> Option<VarId> {
    let (name, synthetic, ty, span) = {
        let source = module.vars.get(var as usize)?;
        (
            source.name.clone(),
            source.synthetic,
            source.ty.clone(),
            source.decl_span,
        )
    };
    push_var(module, fid, name, false, synthetic, ty, span)
}

// -- table collection -------------------------------------------------------

fn is_empty_table(e: &Expr) -> bool {
    matches!(e, Expr::Table(entries) if entries.is_empty())
}

fn setmetatable_constructor(e: &Expr) -> Option<&[TableEntry]> {
    let Expr::Call { func, args } = e else {
        return None;
    };
    if !matches!(func.as_ref(), Expr::Global(name) if name == "setmetatable") {
        return None;
    }
    if args.len() != 2 || !is_empty_table(&args[1]) {
        return None;
    }
    match &args[0] {
        Expr::Table(entries) => Some(entries),
        _ => None,
    }
}

/// Resolve a table field value to the closure it certainly holds. A closure
/// literal is itself; a local variable whose only write is a closure literal
/// always holds that same closure, because a function value is immutable. A
/// parameter, a variable with another write or a non-closure value is unknown.
fn handler_value(aliases: &BTreeMap<VarId, FuncId>, value: &Expr) -> Option<FuncId> {
    match value {
        Expr::Closure(fid) => Some(*fid),
        Expr::Var(var) => aliases.get(var).copied(),
        _ => None,
    }
}

/// Extract the closure fields from a literal constructor. The final value for
/// a key wins, exactly as the constructor executes. Positional entries take
/// the consecutive integer keys Lua assigns them, so both `{f, g}` and
/// `{[1] = f, [2] = g}` yield the same dispatch table. A computed key refuses
/// the table because it could shadow or replace a handler field.
fn handler_entries(
    entries: &[TableEntry],
    aliases: &BTreeMap<VarId, FuncId>,
) -> Option<HandlerTable> {
    // A trailing positional call or vararg expands to an unknown number of
    // fields, so it can overwrite explicit handler keys after the modelled
    // list position. The table is not a fixed dispatch map then.
    if let Some(TableEntry::Value(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)) =
        entries.last()
    {
        return None;
    }
    // A keyed integer field that also names a positional field stores a
    // dialect-dependent value: Lua flushes the list after the keyed field and
    // Luau keeps source order. The dispatch map is not fixed then.
    if crate::tables::list_key_collision(entries) {
        return None;
    }
    let mut fields: BTreeMap<Key, Option<FuncId>> = BTreeMap::new();
    let mut next = 1i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Named { name, value } => (Key::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => {
                match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                    Some(key) => (key, value),
                    None => {
                        if matches!(key, Expr::Const(_)) {
                            // A nil or non-finite key raises while the constructor
                            // runs, and an unmodelled literal cannot select a
                            // handler, so the entry contributes nothing.
                            continue;
                        }
                        return None;
                    }
                }
            }
            TableEntry::Value(value) => {
                let key = Key::Int(next);
                next = next.checked_add(1)?;
                (key, value)
            }
        };
        fields.insert(key, handler_value(aliases, value));
    }
    let mut handlers = BTreeMap::new();
    let mut keys = BTreeSet::new();
    for (key, handler) in fields {
        if let Some(fid) = handler {
            keys.insert(key.clone());
            handlers.insert(key, fid);
        }
    }
    Some(HandlerTable {
        handlers,
        keys,
        initializers: BTreeSet::new(),
    })
}

fn anon_table_key(e: &Expr, aliases: &BTreeMap<VarId, FuncId>) -> Option<TableKey> {
    let entries = setmetatable_constructor(e)?;
    let table = handler_entries(entries, aliases)?;
    let first = table.handlers.values().next().copied()?;
    Some(TableKey::Anon(first))
}

fn has_closure_table(module: &Module, aliases: &BTreeMap<VarId, FuncId>) -> bool {
    for function in &module.functions {
        let mut found = false;
        walk::each_block_expr(&function.body, &mut |e| {
            if found {
                return;
            }
            if let Expr::Table(entries) = e {
                if entries.iter().any(|entry| entry_is_closure(entry, aliases)) {
                    found = true;
                }
            }
        });
        if found {
            return true;
        }
        // A table built by contiguous field stores has no closure entry in a
        // constructor, so the constructor scan above cannot see it.
        walk::each_block(&function.body, &mut |block| {
            if found {
                return;
            }
            for st in &block.stmts {
                if let StmtKind::Assign { targets, values } = &st.kind {
                    if targets.iter().zip(values).any(|(target, value)| {
                        matches!(target, Place::Index { .. })
                            && handler_value(aliases, value).is_some()
                    }) {
                        found = true;
                    }
                }
            }
        });
        if found {
            return true;
        }
    }
    false
}

fn entry_is_closure(entry: &TableEntry, aliases: &BTreeMap<VarId, FuncId>) -> bool {
    match entry {
        TableEntry::Value(value) | TableEntry::Named { value, .. } => {
            handler_value(aliases, value).is_some()
        }
        TableEntry::Indexed { value, .. } => handler_value(aliases, value).is_some(),
    }
}

/// True when any expression indexes the global table. `_G.debug`,
/// `_ENV.debug`, `_G.getfenv` and `_G.setfenv` reach the same introspection
/// the direct names do, and a computed key may select one at run time.
///
/// A module that holds the root-environment certificate only reaches `_G`
/// through a literal-key read of a safe path (the certificate refuses a
/// computed key, `_G.debug`, `_G.setfenv` and any escape), so indexing the
/// global table there is an ordinary library read and does not hide a cell
/// rebind.
pub(crate) fn global_table_indexed(
    module: &Module,
    root_env: bool,
    dead: &BTreeSet<FuncId>,
) -> bool {
    if root_env {
        return false;
    }
    module.functions.iter().any(|function| {
        if dead.contains(&function.id) {
            return false;
        }
        let mut found = false;
        walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Index(obj, _) = e {
                if matches!(obj.as_ref(), Expr::Global(name) if name == "_G" || name == "_ENV") {
                    found = true;
                }
            }
        });
        found
    })
}

fn global_written(module: &Module, name: &str, dead: &BTreeSet<FuncId>) -> bool {
    fn block(b: &Block, name: &str) -> bool {
        b.stmts.iter().any(|st| match &st.kind {
            StmtKind::Assign { targets, .. } => targets.iter().any(|target| match target {
                Place::Global(global) => global == name,
                Place::Index { obj, key } => {
                    matches!(obj, Expr::Global(g) if g == "_G" || g == "_ENV")
                        && matches!(key, Expr::Const(Literal::Str(k)) if k == name.as_bytes())
                }
                Place::Var(_) => false,
            }),
            StmtKind::Do(b) => block(b, name),
            StmtKind::If {
                branches,
                else_block,
            } => {
                branches.iter().any(|(_, b)| block(b, name))
                    || else_block.as_ref().is_some_and(|b| block(b, name))
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => block(body, name),
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                block(body, name)
            }
            _ => false,
        })
    }
    module
        .functions
        .iter()
        .any(|f| !dead.contains(&f.id) && block(&f.body, name))
}

/// True when the module can change a function environment or alias the global
/// table: `setfenv`, `debug`, `getfenv`, `_G` as a value and a dynamic `_G`
/// write are all refused. `_G.field` reads and writes stay allowed because the
/// only write that would matter, `setmetatable`, is checked separately.
///
/// A certified module may name `_G` or `getfenv` for a zero-argument read,
/// because the certificate proves the environment cannot be replaced or
/// mutated; every other mention keeps the conservative refusal.
pub(crate) fn env_introspection(
    module: &Module,
    root_env: bool,
    dead: &BTreeSet<FuncId>,
) -> bool {
    if module.env.is_some() {
        return true;
    }
    fn stmt(st: &Statement, root_env: bool) -> bool {
        match &st.kind {
            StmtKind::Local { values, .. } => values.iter().any(|e| expr(e, root_env)),
            StmtKind::Assign { targets, values } => {
                targets.iter().any(|target| match target {
                    Place::Global(name) => name == "_G",
                    Place::Index { obj, key } => {
                        if matches!(obj, Expr::Global(name) if name == "_G" || name == "_ENV") {
                            !matches!(key, Expr::Const(Literal::Str(_)))
                        } else {
                            expr(obj, root_env) || expr(key, root_env)
                        }
                    }
                    Place::Var(_) => false,
                }) || values.iter().any(|e| expr(e, root_env))
            }
            StmtKind::Expr(e) => expr(e, root_env),
            StmtKind::Do(b) => block(b, root_env),
            StmtKind::If {
                branches,
                else_block,
            } => {
                branches
                    .iter()
                    .any(|(cond, b)| expr(cond, root_env) || block(b, root_env))
                    || else_block.as_ref().is_some_and(|b| block(b, root_env))
            }
            StmtKind::While { cond, body } => expr(cond, root_env) || block(body, root_env),
            StmtKind::Repeat { body, cond } => block(body, root_env) || expr(cond, root_env),
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                expr(start, root_env)
                    || expr(limit, root_env)
                    || step.as_ref().is_some_and(|e| expr(e, root_env))
                    || block(body, root_env)
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                exprs.iter().any(|e| expr(e, root_env)) || block(body, root_env)
            }
            StmtKind::Return { values } => values.iter().any(|e| expr(e, root_env)),
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Goto(_)
            | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => false,
        }
    }
    fn block(b: &Block, root_env: bool) -> bool {
        b.stmts.iter().any(|st| stmt(st, root_env))
    }
    fn expr(e: &Expr, root_env: bool) -> bool {
        match e {
            Expr::Global(name) => match name.as_str() {
                "setfenv" | "debug" | "_ENV" => true,
                "getfenv" | "_G" => !root_env,
                _ => false,
            },
            Expr::Index(obj, key) => {
                if matches!(obj.as_ref(), Expr::Global(name) if name == "_G" || name == "_ENV") {
                    expr(key, root_env)
                } else {
                    expr(obj, root_env) || expr(key, root_env)
                }
            }
            Expr::Call { func, args } => {
                expr(func, root_env) || args.iter().any(|e| expr(e, root_env))
            }
            Expr::MethodCall { obj, args, .. } => {
                expr(obj, root_env) || args.iter().any(|e| expr(e, root_env))
            }
            Expr::Table(entries) => entries.iter().any(|entry| match entry {
                TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                    expr(value, root_env)
                }
                TableEntry::Indexed { key, value } => {
                    expr(key, root_env) || expr(value, root_env)
                }
            }),
            Expr::Binary { lhs, rhs, .. } => expr(lhs, root_env) || expr(rhs, root_env),
            Expr::Unary { operand, .. } | Expr::FastPow { base: operand, .. } => {
                expr(operand, root_env)
            }
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr(inner, root_env),
            Expr::IfExpr {
                cond,
                then_body,
                else_body,
            } => {
                expr(cond, root_env)
                    || expr(then_body, root_env)
                    || expr(else_body, root_env)
            }
            Expr::Interp(parts) => parts.iter().any(|part| match part {
                InterpPartIr::Expr(inner) => expr(inner, root_env),
                InterpPartIr::Str(_) => false,
            }),
            Expr::Closure(_) | Expr::Const(_) | Expr::Var(_) | Expr::Vararg => false,
        }
    }
    module
        .functions
        .iter()
        .any(|function| !dead.contains(&function.id) && block(&function.body, root_env))
}

fn collect_global_names(module: &Module, out: &mut BTreeSet<String>) {
    for function in &module.functions {
        walk::each_block_expr(&function.body, &mut |e| {
            if let Expr::Global(name) = e {
                out.insert(name.clone());
            }
        });
    }
}

fn collect_local_tables(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    aliases: &BTreeMap<VarId, FuncId>,
    captured: &BTreeSet<VarId>,
    allow_captured: bool,
    allow_setmetatable: bool,
    tables: &mut BTreeMap<TableKey, HandlerTable>,
) {
    for (var, writes) in defs {
        if tables.len() >= MAX_TABLES {
            break;
        }
        let Some(source) = module.vars.get(*var as usize) else {
            continue;
        };
        if source.is_param || (!allow_captured && captured.contains(var)) {
            continue;
        }
        let [Some(value)] = writes.as_slice() else {
            continue;
        };
        let entries = match value {
            Expr::Table(entries) => entries.as_slice(),
            Expr::Call { .. } if allow_setmetatable => match setmetatable_constructor(value) {
                Some(entries) => entries,
                None => continue,
            },
            _ => continue,
        };
        let Some(table) = handler_entries(entries, aliases) else {
            continue;
        };
        if table.handlers.is_empty() {
            continue;
        }
        tables.insert(TableKey::Local(*var), table);
    }
}

/// A handler table built as `local t = {}` followed by consecutive
/// `t.key = function(...) ... end` stores (the lowering of
/// `function t:name() end`), where the key is any literal. The stores must be
/// the first statements after the declaration, so no use can run against a
/// partially built table. Any other write to a handler key, a computed-key
/// write or a reassignment of the table drops the whole table in the escape
/// scan; a goto or label in the same function can jump over the stores and is
/// refused here.
fn collect_assigned_tables(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    aliases: &BTreeMap<VarId, FuncId>,
    captured: &BTreeSet<VarId>,
    allow_captured: bool,
    tables: &mut BTreeMap<TableKey, HandlerTable>,
) {
    for function in &module.functions {
        if has_goto(&function.body) {
            continue;
        }
        walk::each_block(&function.body, &mut |block| {
            for (index, st) in block.stmts.iter().enumerate() {
                if tables.len() >= MAX_TABLES {
                    return;
                }
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    if tables.len() >= MAX_TABLES {
                        return;
                    }
                    if (!allow_captured && captured.contains(var))
                        || defs.get(var).is_none_or(|w| w.len() != 1)
                    {
                        continue;
                    }
                    let Some(Expr::Table(entries)) = values.get(slot) else {
                        continue;
                    };
                    let Some(mut table) = handler_entries(entries, aliases) else {
                        continue;
                    };
                    let mut seen: BTreeSet<Key> = table.handlers.keys().cloned().collect();
                    let mut added = 0usize;
                    for later in &block.stmts[index + 1..] {
                        let StmtKind::Assign { targets, values } = &later.kind else {
                            break;
                        };
                        let ([Place::Index { obj, key }], [value]) =
                            (targets.as_slice(), values.as_slice())
                        else {
                            break;
                        };
                        let Expr::Var(target) = obj else {
                            break;
                        };
                        if target != var {
                            break;
                        };
                        let Some(key) = key.as_literal().and_then(|lit| normalize_key(&lit)) else {
                            break;
                        };
                        let Some(fid) = handler_value(aliases, value) else {
                            break;
                        };
                        if !seen.insert(key.clone()) {
                            break;
                        }
                        table.handlers.insert(key.clone(), fid);
                        table.keys.insert(key.clone());
                        table.initializers.insert((later.span.start, key, fid));
                        added = added.saturating_add(1);
                    }
                    if added == 0 || table.handlers.is_empty() {
                        continue;
                    }
                    tables.insert(TableKey::Local(*var), table);
                }
            }
        });
    }
}

fn has_goto(block: &Block) -> bool {
    let mut found = false;
    walk::each_block(block, &mut |b| {
        for st in &b.stmts {
            if matches!(st.kind, StmtKind::Goto(_) | StmtKind::Label(_)) {
                found = true;
            }
        }
    });
    found
}

fn collect_anonymous_tables(
    module: &Module,
    reachable: &[bool],
    aliases: &BTreeMap<VarId, FuncId>,
    tables: &mut BTreeMap<TableKey, HandlerTable>,
) {
    for (fid, function) in module.functions.iter().enumerate() {
        if !reachable.get(fid).copied().unwrap_or(false) {
            continue;
        }
        walk::each_block_expr(&function.body, &mut |e| {
            let Expr::MethodCall { obj, .. } = e else {
                return;
            };
            let Some(key) = anon_table_key(obj, aliases) else {
                return;
            };
            if tables.contains_key(&key) || tables.len() >= MAX_TABLES {
                return;
            }
            let Some(entries) = setmetatable_constructor(obj) else {
                return;
            };
            let Some(table) = handler_entries(entries, aliases) else {
                return;
            };
            if table.handlers.is_empty() {
                return;
            }
            tables.insert(key, table);
        });
    }
}

// -- table escapes ----------------------------------------------------------

fn drop_escaped_tables(
    module: &Module,
    reachable: &[bool],
    aliases: &BTreeMap<VarId, FuncId>,
    tables: &mut BTreeMap<TableKey, HandlerTable>,
) {
    let by_var: BTreeMap<VarId, &HandlerTable> = tables
        .iter()
        .filter_map(|(key, table)| match key {
            TableKey::Local(var) => Some((*var, table)),
            TableKey::Anon(_) => None,
        })
        .collect();
    if by_var.is_empty() {
        return;
    }
    let mut escaped: BTreeSet<VarId> = BTreeSet::new();
    for (fid, function) in module.functions.iter().enumerate() {
        if reachable.get(fid).copied().unwrap_or(false) {
            scan_block_uses(&function.body, &by_var, aliases, &mut escaped);
        }
    }
    for var in escaped {
        tables.remove(&TableKey::Local(var));
    }
}

fn scan_block_uses(
    block: &Block,
    tables: &BTreeMap<VarId, &HandlerTable>,
    aliases: &BTreeMap<VarId, FuncId>,
    escaped: &mut BTreeSet<VarId>,
) {
    for st in &block.stmts {
        scan_stmt_uses(st, tables, aliases, escaped);
    }
}

fn scan_stmt_uses(
    st: &Statement,
    tables: &BTreeMap<VarId, &HandlerTable>,
    aliases: &BTreeMap<VarId, FuncId>,
    escaped: &mut BTreeSet<VarId>,
) {
    match &st.kind {
        StmtKind::Local { values, .. } => {
            for value in values {
                scan_expr_uses(value, tables, escaped);
            }
        }
        StmtKind::Assign { targets, values } => {
            for (slot, target) in targets.iter().enumerate() {
                match target {
                    Place::Var(var) => {
                        if tables.contains_key(var) {
                            escaped.insert(*var);
                        }
                    }
                    Place::Index { obj, key } => {
                        if let Some((var, table)) = table_index(obj, tables) {
                            match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                                Some(hkey) if table.keys.contains(&hkey) => {
                                    // The store that installs the handler itself
                                    // writes the same closure the table was
                                    // collected with, so it is not a read and
                                    // does not let the table escape. Any other
                                    // write to a handler key does.
                                    let construction = values
                                        .get(slot)
                                        .and_then(|value| handler_value(aliases, value))
                                        .is_some_and(|fid| {
                                            table.handlers.get(&hkey).copied() == Some(fid)
                                                && table.initializers.contains(&(
                                                    st.span.start,
                                                    hkey.clone(),
                                                    fid,
                                                ))
                                        });
                                    if !construction {
                                        escaped.insert(var);
                                    }
                                }
                                Some(_) => {}
                                None if matches!(key, Expr::Const(_)) => {}
                                None => {
                                    escaped.insert(var);
                                }
                            }
                            scan_expr_uses(key, tables, escaped);
                        } else {
                            scan_expr_uses(obj, tables, escaped);
                            scan_expr_uses(key, tables, escaped);
                        }
                    }
                    Place::Global(_) => {}
                }
            }
            for value in values {
                scan_expr_uses(value, tables, escaped);
            }
        }
        StmtKind::Expr(e) => scan_expr_uses(e, tables, escaped),
        StmtKind::Do(b) => scan_block_uses(b, tables, aliases, escaped),
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, body) in branches {
                scan_expr_uses(cond, tables, escaped);
                scan_block_uses(body, tables, aliases, escaped);
            }
            if let Some(body) = else_block {
                scan_block_uses(body, tables, aliases, escaped);
            }
        }
        StmtKind::While { cond, body } => {
            scan_expr_uses(cond, tables, escaped);
            scan_block_uses(body, tables, aliases, escaped);
        }
        StmtKind::Repeat { body, cond } => {
            scan_block_uses(body, tables, aliases, escaped);
            scan_expr_uses(cond, tables, escaped);
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            scan_expr_uses(start, tables, escaped);
            scan_expr_uses(limit, tables, escaped);
            if let Some(step) = step {
                scan_expr_uses(step, tables, escaped);
            }
            scan_block_uses(body, tables, aliases, escaped);
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            for e in exprs {
                scan_expr_uses(e, tables, escaped);
            }
            scan_block_uses(body, tables, aliases, escaped);
        }
        StmtKind::Return { values } => {
            for value in values {
                scan_expr_uses(value, tables, escaped);
            }
        }
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn table_index<'a>(
    obj: &Expr,
    tables: &'a BTreeMap<VarId, &'a HandlerTable>,
) -> Option<(VarId, &'a HandlerTable)> {
    let var = obj.as_var()?;
    tables.get(&var).map(|table| (var, *table))
}

fn scan_expr_uses(
    e: &Expr,
    tables: &BTreeMap<VarId, &HandlerTable>,
    escaped: &mut BTreeSet<VarId>,
) {
    match e {
        Expr::Var(var) => {
            if tables.contains_key(var) {
                escaped.insert(*var);
            }
        }
        Expr::Index(obj, key) => {
            if let Some((var, table)) = table_index(obj, tables) {
                match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                    Some(hkey) if table.keys.contains(&hkey) => {
                        escaped.insert(var);
                    }
                    Some(_) => {}
                    None if matches!(key.as_ref(), Expr::Const(_)) => {}
                    None => {
                        escaped.insert(var);
                    }
                }
                scan_expr_uses(key, tables, escaped);
            } else {
                scan_expr_uses(obj, tables, escaped);
                scan_expr_uses(key, tables, escaped);
            }
        }
        Expr::MethodCall { obj, method, args } => {
            if let Some((var, table)) = table_index(obj, tables) {
                // A known handler is ours and a safe handler cannot leak the
                // table. An unknown method receives the table as self and may
                // store it, which would allow a later handler field write.
                if !table.keys.contains(&Key::Str(method.clone())) {
                    escaped.insert(var);
                }
            } else {
                scan_expr_uses(obj, tables, escaped);
            }
            for arg in args {
                scan_expr_uses(arg, tables, escaped);
            }
        }
        Expr::Call { func, args } => {
            // A call that reads a proven handler field is a dispatch, whether
            // it is a method call, the explicit `t.name(t, ...)` spelling or
            // a plain `t[key](...)` call. The field read cannot fail and the
            // callee is proven; the table itself is not used as a value here,
            // so it does not escape.
            if let Some(dispatch) = dispatch_call(e) {
                if let Some((_, table)) = table_index(dispatch.receiver, tables) {
                    if table.keys.contains(&dispatch.key) {
                        for arg in dispatch.args {
                            scan_expr_uses(arg, tables, escaped);
                        }
                        return;
                    }
                }
            }
            scan_expr_uses(func, tables, escaped);
            for arg in args {
                scan_expr_uses(arg, tables, escaped);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_expr_uses(value, tables, escaped)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr_uses(key, tables, escaped);
                        scan_expr_uses(value, tables, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr_uses(lhs, tables, escaped);
            scan_expr_uses(rhs, tables, escaped);
        }
        Expr::Unary { operand, .. } | Expr::FastPow { base: operand, .. } => {
            scan_expr_uses(operand, tables, escaped)
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            scan_expr_uses(inner, tables, escaped)
        }
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            scan_expr_uses(cond, tables, escaped);
            scan_expr_uses(then_body, tables, escaped);
            scan_expr_uses(else_body, tables, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_expr_uses(inner, tables, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

// -- handler summaries ------------------------------------------------------

#[derive(Default)]
struct Scan {
    statements: usize,
    forbidden: bool,
    /// The handler body contains a goto or a label. Such a body is copied
    /// only when it has one tail return and cannot jump past it; every label
    /// is then renamed so the copy cannot collide with a caller label.
    has_jump: bool,
    uses_vararg: bool,
    direct_self_unsafe: bool,
    error_position: bool,
    /// Depth of the nested closure currently scanned. A closure inside that
    /// closure resumes from here, so the clone bound stays exact.
    closure_depth: u32,
    calls: BTreeSet<FuncId>,
    globals: BTreeSet<String>,
}

fn scan_handler(module: &Module, fid: FuncId, table: &HandlerTable) -> Scan {
    let function = &module.functions[fid as usize];
    let p0 = function.params.first().copied();
    let mut scan = Scan::default();
    scan_handler_block(module, &function.body, p0, table, &mut scan);
    scan
}

fn is_self(obj: &Expr, p0: Option<VarId>) -> bool {
    p0.is_some() && obj.as_var() == p0
}

fn scan_handler_block(
    module: &Module,
    block: &Block,
    p0: Option<VarId>,
    table: &HandlerTable,
    scan: &mut Scan,
) {
    for st in &block.stmts {
        scan.statements = scan.statements.saturating_add(1);
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for value in values {
                    scan_handler_expr(module, value, p0, table, scan);
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    match target {
                        Place::Var(var) if Some(*var) == p0 => scan.direct_self_unsafe = true,
                        Place::Var(_) => {}
                        Place::Global(name) => {
                            scan.globals.insert(name.clone());
                            if forbidden_handler_global(name) {
                                scan.forbidden = true;
                            }
                        }
                        Place::Index { obj, key } => {
                            if is_self(obj, p0) {
                                match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                                    Some(hkey) if table.keys.contains(&hkey) => {
                                        scan.direct_self_unsafe = true;
                                    }
                                    Some(_) => {}
                                    None if matches!(key, Expr::Const(_)) => {}
                                    None => scan.direct_self_unsafe = true,
                                }
                                scan_handler_expr(module, key, p0, table, scan);
                            } else {
                                scan_handler_expr(module, obj, p0, table, scan);
                                scan_handler_expr(module, key, p0, table, scan);
                            }
                        }
                    }
                }
                for value in values {
                    scan_handler_expr(module, value, p0, table, scan);
                }
            }
            StmtKind::Expr(e) => scan_handler_expr(module, e, p0, table, scan),
            StmtKind::Do(b) => scan_handler_block(module, b, p0, table, scan),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (cond, body) in branches {
                    scan_handler_expr(module, cond, p0, table, scan);
                    scan_handler_block(module, body, p0, table, scan);
                }
                if let Some(body) = else_block {
                    scan_handler_block(module, body, p0, table, scan);
                }
            }
            StmtKind::While { cond, body } => {
                scan_handler_expr(module, cond, p0, table, scan);
                scan_handler_block(module, body, p0, table, scan);
            }
            StmtKind::Repeat { body, cond } => {
                scan_handler_block(module, body, p0, table, scan);
                scan_handler_expr(module, cond, p0, table, scan);
            }
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                scan_handler_expr(module, start, p0, table, scan);
                scan_handler_expr(module, limit, p0, table, scan);
                if let Some(step) = step {
                    scan_handler_expr(module, step, p0, table, scan);
                }
                scan_handler_block(module, body, p0, table, scan);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    scan_handler_expr(module, e, p0, table, scan);
                }
                scan_handler_block(module, body, p0, table, scan);
            }
            StmtKind::Return { values } => {
                for value in values {
                    scan_handler_expr(module, value, p0, table, scan);
                }
            }
            StmtKind::Break => {}
            // A `continue` is bound to a loop inside the handler body. It
            // cannot skip the single tail return, and block_always_returns
            // never credits a return inside a loop, so the arity proof stays
            // exact. Goto and labels stay refused: a jump can bypass the
            // credited return or collide with a caller label after copying.
            StmtKind::Continue => {}
            StmtKind::Goto(_) | StmtKind::Label(_) => scan.has_jump = true,
            StmtKind::TypeAlias { .. } => scan.forbidden = true,
        }
    }
}

fn scan_handler_expr(
    module: &Module,
    e: &Expr,
    p0: Option<VarId>,
    table: &HandlerTable,
    scan: &mut Scan,
) {
    match e {
        Expr::Var(var) => {
            if Some(*var) == p0 {
                scan.direct_self_unsafe = true;
            }
        }
        Expr::Const(_) => {}
        Expr::Global(name) => {
            scan.globals.insert(name.clone());
            if forbidden_handler_global(name) {
                scan.forbidden = true;
            }
        }
        Expr::Vararg => scan.uses_vararg = true,
        Expr::Closure(fid) => {
            // A nested closure is copied by cloning its own frame into the
            // call site. The copy rebinds its receiver upvalue to the same
            // table instance, so its receiver uses are scanned with the
            // handler's self rules. Its globals and introspection calls join
            // this summary because the copy moves the closure into the
            // caller's environment.
            let depth = scan.closure_depth;
            scan_nested_closure(module, *fid, p0, table, scan, depth);
        }
        Expr::Index(obj, key) => {
            if is_self(obj, p0) {
                match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                    Some(hkey) if table.keys.contains(&hkey) => {
                        // Reading a handler closure as a value lets it be
                        // called with another self; its body then no longer
                        // provably runs against this table.
                        scan.direct_self_unsafe = true;
                    }
                    Some(_) => {}
                    None if matches!(key.as_ref(), Expr::Const(_)) => {}
                    None => scan.direct_self_unsafe = true,
                }
                scan_handler_expr(module, key, p0, table, scan);
            } else {
                scan_handler_expr(module, obj, p0, table, scan);
                scan_handler_expr(module, key, p0, table, scan);
            }
        }
        Expr::Call { func, args } => {
            let mut dispatch = false;
            if let Expr::Index(obj, key) = func.as_ref() {
                if is_self(obj, p0) {
                    let hkey = key.as_literal().and_then(|lit| normalize_key(&lit));
                    let passes_self = args.first().is_some_and(|arg| is_self(arg, p0));
                    match hkey.and_then(|key| table.handlers.get(&key).copied()) {
                        Some(callee) if passes_self => {
                            // `self.step(self, ...)` is the explicit spelling
                            // of `self:step(...)`: the same handler, provably
                            // running against this table.
                            scan.calls.insert(callee);
                            dispatch = true;
                        }
                        Some(_) => {
                            // A known handler called with an arbitrary first
                            // argument instead of this table.
                            scan.direct_self_unsafe = true;
                        }
                        None if passes_self => {
                            // An unknown callee receives the table as its
                            // first argument and may store it.
                            scan.direct_self_unsafe = true;
                        }
                        None => {}
                    }
                }
            }
            if matches!(func.as_ref(), Expr::Global(name) if name == "error")
                && unsafe_error_level(args)
            {
                scan.error_position = true;
            }
            if !dispatch {
                scan_handler_expr(module, func, p0, table, scan);
            }
            for (index, arg) in args.iter().enumerate() {
                if dispatch && index == 0 {
                    continue;
                }
                scan_handler_expr(module, arg, p0, table, scan);
            }
        }
        Expr::MethodCall { obj, method, args } => {
            if is_self(obj, p0) {
                match table.handlers.get(&Key::Str(method.clone())) {
                    Some(callee) => {
                        scan.calls.insert(*callee);
                    }
                    None => scan.direct_self_unsafe = true,
                }
            } else {
                scan_handler_expr(module, obj, p0, table, scan);
            }
            for arg in args {
                scan_handler_expr(module, arg, p0, table, scan);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_handler_expr(module, value, p0, table, scan)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_handler_expr(module, key, p0, table, scan);
                        scan_handler_expr(module, value, p0, table, scan);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_handler_expr(module, lhs, p0, table, scan);
            scan_handler_expr(module, rhs, p0, table, scan);
        }
        Expr::Unary { operand, .. } | Expr::FastPow { base: operand, .. } => {
            scan_handler_expr(module, operand, p0, table, scan)
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            scan_handler_expr(module, inner, p0, table, scan)
        }
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            scan_handler_expr(module, cond, p0, table, scan);
            scan_handler_expr(module, then_body, p0, table, scan);
            scan_handler_expr(module, else_body, p0, table, scan);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_handler_expr(module, inner, p0, table, scan);
                }
            }
        }
    }
}

/// Globals that a copied handler must not call: they inspect or change the
/// stack, the environment or code the proof never saw. A nested closure moves
/// with the copy, so the same names are refused there too.
fn forbidden_handler_global(name: &str) -> bool {
    matches!(
        name,
        "debug"
            | "getfenv"
            | "setfenv"
            | "coroutine"
            | "load"
            | "loadstring"
            | "loadfile"
            | "dofile"
    )
}

/// An `error` call whose level is not a literal 0 or 1 reports a stack position
/// that changes when the body is copied, so such a body is never inlined. A
/// dynamic level could name any frame, including one the copy removes.
fn unsafe_error_level(args: &[Expr]) -> bool {
    match args.get(1) {
        None => false,
        Some(Expr::Const(Literal::Int(level))) => !(0..=1).contains(level),
        Some(Expr::Const(Literal::Num(level))) => *level != 0.0 && *level != 1.0,
        _ => true,
    }
}

/// Fold the cost and effects of a closure created inside a handler into the
/// handler summary. The closure body is a separate function, so `walk` does not
/// enter it; its globals and forbidden calls are still observable after the
/// copy, so they are collected here. A global assignment is a target, not an
/// expression, so the block scan collects it explicitly: the same caller local
/// would otherwise capture the write after the copy without the shadow check
/// seeing the name.
fn scan_nested_closure(
    module: &Module,
    fid: FuncId,
    p0: Option<VarId>,
    table: &HandlerTable,
    scan: &mut Scan,
    depth: u32,
) {
    if depth > MAX_CLONED_CLOSURE_DEPTH {
        scan.forbidden = true;
        return;
    }
    let Some(function) = module.functions.get(fid as usize) else {
        scan.forbidden = true;
        return;
    };
    // The closure is cloned into the call site with the receiver upvalue
    // rebound to the same table instance. A use of the receiver is therefore
    // safe exactly when the handler frame itself would be: a receiver of a
    // known handler, or table data. The full handler rule set is applied,
    // which also scans deeper closures through this function.
    //
    // Varargs, labels and the depth belong to the nested function, not to the
    // handler frame, so they are masked around the body scan.
    let outer_vararg = scan.uses_vararg;
    let outer_jump = scan.has_jump;
    let outer_depth = scan.closure_depth;
    scan.closure_depth = depth.saturating_add(1);
    scan_handler_block(module, &function.body, p0, table, scan);
    scan.uses_vararg = outer_vararg;
    scan.has_jump = outer_jump;
    scan.closure_depth = outer_depth;
    if scan.statements > MAX_HANDLER_STATEMENTS {
        scan.forbidden = true;
    }
}

fn self_safe_fixed_point(
    table: &HandlerTable,
    scans: &BTreeMap<FuncId, Scan>,
) -> BTreeMap<FuncId, bool> {
    let mut safe: BTreeMap<FuncId, bool> =
        table.handlers.values().map(|fid| (*fid, true)).collect();
    loop {
        let mut changed = false;
        for (fid, scan) in scans {
            if !safe.get(fid).copied().unwrap_or(false) {
                continue;
            }
            let unsafe_ = scan.direct_self_unsafe
                || scan
                    .calls
                    .iter()
                    .any(|callee| !safe.get(callee).copied().unwrap_or(false));
            if unsafe_ {
                safe.insert(*fid, false);
                changed = true;
            }
        }
        if !changed {
            return safe;
        }
    }
}

// -- return arity -----------------------------------------------------------

/// Whether every path through the block leaves the function through a
/// `return`. A handler that can fall off its end returns no value, which makes
/// its arity ambiguous with any path that does return one.
fn block_always_returns(block: &Block) -> bool {
    block.stmts.iter().any(|st| match &st.kind {
        StmtKind::Return { .. } => true,
        StmtKind::Do(b) => block_always_returns(b),
        StmtKind::If {
            branches,
            else_block,
        } => {
            else_block.as_ref().is_some_and(|b| block_always_returns(b))
                && branches.iter().all(|(_, b)| block_always_returns(b))
        }
        _ => false,
    })
}

fn collect_return_sets(
    block: &Block,
    p0: Option<VarId>,
    table: &HandlerTable,
    possible: &BTreeMap<FuncId, BTreeSet<usize>>,
    out: &mut Vec<BTreeSet<usize>>,
) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Return { values } => {
                let set: BTreeSet<usize> = if values.is_empty() {
                    [0].into_iter().collect()
                } else {
                    let prefix = values.len() - 1;
                    match return_expr_arities(
                        values.last().expect("non-empty"),
                        p0,
                        table,
                        possible,
                    ) {
                        Some(arities) => arities.into_iter().map(|n| prefix + n).collect(),
                        None => [UNPROVEN_RETURN_ARITY].into_iter().collect(),
                    }
                };
                out.push(cap_return_set(set));
            }
            StmtKind::Do(b) => collect_return_sets(b, p0, table, possible, out),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, body) in branches {
                    collect_return_sets(body, p0, table, possible, out);
                }
                if let Some(body) = else_block {
                    collect_return_sets(body, p0, table, possible, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_return_sets(body, p0, table, possible, out);
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_return_sets(body, p0, table, possible, out);
            }
            _ => {}
        }
    }
}

/// Fold every count above the inference bound onto a sentinel. Keeping the
/// small counts next to an oversized one would let the set report a uniform
/// arity that does not exist.
fn cap_return_set(mut set: BTreeSet<usize>) -> BTreeSet<usize> {
    if set.iter().any(|n| *n > MAX_RETURN_ARITY) {
        set.clear();
        set.insert(UNPROVEN_RETURN_ARITY);
    }
    set
}

/// The possible arities of a return expression. `None` means the expression
/// can return a number of values this pass cannot prove: any call that is not a
/// handler of the same table, or a vararg. A self handler call yields the
/// callee's current set, which is empty while the fixed point has not reached
/// it yet.
fn return_expr_arities(
    e: &Expr,
    p0: Option<VarId>,
    table: &HandlerTable,
    possible: &BTreeMap<FuncId, BTreeSet<usize>>,
) -> Option<BTreeSet<usize>> {
    match e {
        // A trailing handler call expands every return of that handler. A
        // callee whose own arity is unproven makes this path unproven too.
        Expr::MethodCall { obj, method, .. } if is_self(obj, p0) => {
            let arities = table
                .handlers
                .get(&Key::Str(method.clone()))
                .and_then(|callee| possible.get(callee))?;
            if arities.iter().any(|n| *n > MAX_RETURN_ARITY) {
                None
            } else {
                Some(arities.clone())
            }
        }
        // The explicit spelling of a self handler call: `self.step(self, ...)`.
        Expr::Call { func, args } => {
            let Expr::Index(obj, key) = func.as_ref() else {
                return None;
            };
            if !is_self(obj, p0) {
                return None;
            }
            let hkey = key.as_literal().and_then(|lit| normalize_key(&lit))?;
            if !args.first().is_some_and(|arg| is_self(arg, p0)) {
                return None;
            }
            let arities = table
                .handlers
                .get(&hkey)
                .and_then(|callee| possible.get(callee))?;
            if arities.iter().any(|n| *n > MAX_RETURN_ARITY) {
                None
            } else {
                Some(arities.clone())
            }
        }
        // A method on another receiver and any other plain call expand an
        // unknown number of values. A vararg depends on the caller of this
        // handler.
        Expr::MethodCall { .. } | Expr::Vararg => None,
        // A type assertion does not truncate its expression.
        Expr::TypeAssert(inner, _) => return_expr_arities(inner, p0, table, possible),
        // Every other expression produces exactly one value.
        _ => Some([1].into_iter().collect()),
    }
}

/// Infer a uniform return arity for every handler of every table.
///
/// The search is the least fixed point of the return equations: a handler
/// returns the union of its literal return lists, and a trailing call to
/// another handler contributes that handler's set. Starting from the empty set
/// and iterating upwards is the induction the pass needs: a mutual pair that
/// both return one literal value settles on `{1}`, while a handler that calls
/// something whose arity is unknown never gains an arity and keeps its call.
/// A site is replaced only when exactly one arity survives.
fn handler_return_arities(
    module: &Module,
    tables: &BTreeMap<TableKey, HandlerTable>,
) -> BTreeMap<FuncId, Option<usize>> {
    let mut result: BTreeMap<FuncId, Option<usize>> = BTreeMap::new();
    for table in tables.values() {
        let mut possible: BTreeMap<FuncId, BTreeSet<usize>> = table
            .handlers
            .values()
            .map(|fid| (*fid, BTreeSet::new()))
            .collect();
        // One self-call hop propagates per round, so a chain of N handlers
        // needs N rounds to reach its least fixed point. A partial snapshot is
        // never trusted: it can report a singleton arity that only exists
        // because the rest of the chain has not been reached yet.
        let bound = table.handlers.len().saturating_add(2);
        let mut converged = false;
        for _ in 0..bound {
            let mut next = possible.clone();
            for fid in possible.keys().copied().collect::<Vec<_>>() {
                let function = &module.functions[fid as usize];
                let p0 = function.params.first().copied();
                let mut returns = Vec::new();
                collect_return_sets(&function.body, p0, table, &possible, &mut returns);
                let mut computed = BTreeSet::new();
                for set in returns {
                    computed.extend(set);
                }
                if !block_always_returns(&function.body) {
                    // Falling off the end returns no value.
                    computed.insert(0);
                }
                next.insert(fid, computed);
            }
            if next == possible {
                converged = true;
                break;
            }
            possible = next;
        }
        if !converged {
            // Refusing every arity in this table is safe. Trusting the
            // incomplete snapshot would expand a site with the wrong number
            // of return values.
            for fid in possible.keys().copied().collect::<Vec<_>>() {
                result.insert(fid, None);
            }
            continue;
        }
        for (fid, set) in possible {
            let arity = if set.len() == 1 {
                set.iter()
                    .next()
                    .copied()
                    .filter(|n| *n <= MAX_RETURN_ARITY)
            } else {
                None
            };
            match result.get(&fid) {
                Some(existing) if *existing != arity => {
                    // The same closure in two tables with different arities:
                    // neither proof applies.
                    result.insert(fid, None);
                }
                _ => {
                    result.insert(fid, arity);
                }
            }
        }
    }
    result
}

// -- self proofs ------------------------------------------------------------

fn receiver_key(
    obj: &Expr,
    p0: Option<VarId>,
    self_key: Option<TableKey>,
    aliases: &BTreeMap<VarId, FuncId>,
    tables: &BTreeMap<TableKey, HandlerTable>,
) -> Option<TableKey> {
    match obj {
        Expr::Var(var) => {
            let key = TableKey::Local(*var);
            if tables.contains_key(&key) {
                Some(key)
            } else if Some(*var) == p0 {
                self_key
            } else {
                None
            }
        }
        Expr::Call { .. } => anon_table_key(obj, aliases),
        _ => None,
    }
    .filter(|key| tables.contains_key(key))
}

fn prove_self_tables(
    module: &Module,
    reachable: &[bool],
    aliases: &BTreeMap<VarId, FuncId>,
    tables: &BTreeMap<TableKey, HandlerTable>,
) -> BTreeMap<FuncId, TableKey> {
    let mut sets: BTreeMap<FuncId, BTreeSet<TableKey>> = BTreeMap::new();
    // A plain `t[k](x, ...)` call passes whatever `x` evaluates to as the
    // handler's first parameter, so that handler can run against any table.
    // The call proves nothing and must cancel a proof another site gives, or
    // the body would be rewritten for one table and then run against another.
    let mut unknown: BTreeSet<FuncId> = BTreeSet::new();
    let mut unique: BTreeMap<FuncId, TableKey> = BTreeMap::new();
    for _ in 0..64 {
        let mut changed = false;
        for (fid, function) in module.functions.iter().enumerate() {
            if !reachable.get(fid).copied().unwrap_or(false) {
                continue;
            }
            let p0 = function.params.first().copied();
            let self_key = unique.get(&(fid as FuncId)).copied();
            walk::each_block_expr(&function.body, &mut |e| {
                // A method call and the explicit `table.step(table, ...)`
                // spelling carry the same receiver identity. A plain
                // `table[key](...)` call does not pass the table, so it
                // proves nothing about the handler's self and cancels one.
                let Some(dispatch) = dispatch_call(e) else {
                    return;
                };
                let Some(key) = receiver_key(dispatch.receiver, p0, self_key, aliases, tables)
                else {
                    return;
                };
                let Some(handler) = tables.get(&key).and_then(|t| t.handlers.get(&dispatch.key))
                else {
                    return;
                };
                if !dispatch.self_arg {
                    unknown.insert(*handler);
                    return;
                }
                if sets.entry(*handler).or_default().insert(key) {
                    changed = true;
                }
            });
        }
        let mut next: BTreeMap<FuncId, TableKey> = BTreeMap::new();
        for (fid, set) in &sets {
            if set.len() == 1 && !unknown.contains(fid) {
                if let Some(key) = set.iter().next() {
                    next.insert(*fid, *key);
                }
            }
        }
        if next != unique {
            changed = true;
            unique = next;
        }
        if !changed {
            return unique;
        }
    }
    // Without a settled fixed point a set could still grow later, so no self
    // proof may be used at all.
    BTreeMap::new()
}

// -- site matching and inlining ---------------------------------------------

#[derive(Clone)]
enum Sink {
    Local(Vec<VarId>),
    Assign(Vec<VarId>),
    Discard,
    /// `return vm:step(...)` passes every return of the handler to the caller.
    Return,
}

struct Site {
    receiver: Expr,
    key: TableKey,
    handler: FuncId,
    args: Vec<Expr>,
    sink: Sink,
    span: Span,
    truncated: bool,
    /// Whether the receiver is passed to the handler as its first argument
    /// (method sugar or the explicit `t.name(t, ...)` spelling). A plain
    /// `t[key](...)` call passes only its own arguments.
    self_arg: bool,
}

/// One syntactic dispatch: the table expression, the literal handler key, the
/// explicit arguments and whether the receiver is also the first argument.
struct Dispatch<'a> {
    receiver: &'a Expr,
    key: Key,
    args: &'a [Expr],
    truncated: bool,
    self_arg: bool,
}

/// Recognise a dispatch call: a method call `vm:step(...)`, a plain call that
/// reads a literal handler field and passes the same stable table as its
/// explicit first argument (`vm.step(vm, ...)`), or a plain `vm[op](...)`
/// that passes only its own arguments. Every form binds the receiver once; a
/// plain call does not bind it to the handler's first parameter.
fn dispatch_call(e: &Expr) -> Option<Dispatch<'_>> {
    match e {
        Expr::MethodCall { obj, method, args } => Some(Dispatch {
            receiver: obj,
            key: Key::Str(method.clone()),
            args,
            truncated: false,
            self_arg: true,
        }),
        Expr::Call { func, args } => {
            let Expr::Index(obj, key) = func.as_ref() else {
                return None;
            };
            let Expr::Var(receiver) = obj.as_ref() else {
                return None;
            };
            let key = key.as_literal().and_then(|lit| normalize_key(&lit))?;
            let explicit = args
                .first()
                .is_some_and(|arg| arg.as_var() == Some(*receiver));
            if explicit {
                Some(Dispatch {
                    receiver: obj,
                    key,
                    args: &args[1..],
                    truncated: false,
                    self_arg: true,
                })
            } else {
                Some(Dispatch {
                    receiver: obj,
                    key,
                    args,
                    truncated: false,
                    self_arg: false,
                })
            }
        }
        Expr::Truncate(inner) => {
            let mut dispatch = dispatch_call(inner)?;
            dispatch.truncated = true;
            Some(dispatch)
        }
        _ => None,
    }
}

fn match_site(
    ctx: &Ctx,
    st: &Statement,
    self_binding: Option<(VarId, TableKey)>,
    depth: u32,
    scope: &Scope,
) -> Option<Site> {
    let (dispatch, sink) = match &st.kind {
        StmtKind::Local { vars, values } if values.len() == 1 => {
            (dispatch_call(&values[0])?, Sink::Local(vars.clone()))
        }
        StmtKind::Assign { targets, values } if values.len() == 1 => {
            let mut vars = Vec::with_capacity(targets.len());
            for target in targets {
                let Place::Var(var) = target else {
                    return None;
                };
                vars.push(*var);
            }
            (dispatch_call(&values[0])?, Sink::Assign(vars))
        }
        StmtKind::Expr(e) => (dispatch_call(e)?, Sink::Discard),
        StmtKind::Return { values } if values.len() == 1 => {
            (dispatch_call(&values[0])?, Sink::Return)
        }
        _ => return None,
    };
    site_from_dispatch(ctx, dispatch, st.span, sink, self_binding, depth, scope)
}

/// Resolve a recognised dispatch call against the proven handler tables and
/// build the site that replaces it.
fn site_from_dispatch(
    ctx: &Ctx,
    dispatch: Dispatch<'_>,
    span: Span,
    sink: Sink,
    self_binding: Option<(VarId, TableKey)>,
    depth: u32,
    scope: &Scope,
) -> Option<Site> {
    let Dispatch {
        receiver,
        key: handler_key,
        args,
        truncated,
        self_arg,
    } = dispatch;
    // The copy is bounded by the depth limit. Once it is reached, a self call
    // stays as written; a local table call is still safe because its receiver
    // is a stable variable.
    let receiver = receiver.clone();
    let key = if let Some(var) = receiver.as_var() {
        let local = TableKey::Local(var);
        if ctx.tables.contains_key(&local) {
            local
        } else if let Some((self_var, key)) = self_binding {
            if self_var == var && depth < MAX_INLINE_DEPTH {
                key
            } else {
                return None;
            }
        } else {
            return None;
        }
    } else if depth < MAX_INLINE_DEPTH {
        anon_table_key(&receiver, &ctx.aliases)?
    } else {
        return None;
    };
    let handler = *ctx.tables.get(&key)?.handlers.get(&handler_key)?;
    let summary = ctx.summaries.get(&(key, handler))?;
    if !summary.inlinable {
        return None;
    }
    if summary.globals.iter().any(|name| scope.shadows(name)) {
        return None;
    }
    // A free name in the handler lowers to `Expr::Global`, which resolves
    // through the implicit environment. A lexical `_ENV` at the call site
    // would redirect every such name, so the copy is only sound while the
    // implicit environment is active. In Luau `_ENV` is an ordinary name
    // and globals never resolve through it.
    if ctx.lua_env && scope.env.is_some() && !summary.globals.is_empty() {
        return None;
    }
    Some(Site {
        receiver,
        key,
        handler,
        args: args.to_vec(),
        sink,
        span,
        truncated,
        self_arg,
    })
}

/// The dispatch call that produces the callee of the statement's single
/// value, for `(vm:step(...))(...)` written without an intermediate local.
///
/// A callee is evaluated before the argument list, so replacing it with a
/// local bound before the statement preserves the original order. A plain
/// variable target has no prefix expression, so the hoisted handler cannot
/// move ahead of any target evaluation. The callee is a one-value position,
/// so the copy truncates the handler's returns exactly as the original call
/// did.
fn callee_dispatch(st: &Statement) -> Option<Dispatch<'_>> {
    let values: &[Expr] = match &st.kind {
        StmtKind::Local { values, .. } | StmtKind::Return { values } if values.len() == 1 => {
            values
        }
        StmtKind::Assign { targets, values }
            if values.len() == 1 && targets.iter().all(|t| matches!(t, Place::Var(_))) =>
        {
            values
        }
        StmtKind::Expr(e) => std::slice::from_ref(e),
        _ => return None,
    };
    let Expr::Call { func, .. } = values.first()? else {
        return None;
    };
    dispatch_call(&**func)
}

/// Replace the dispatch callee of the statement's one value with the local
/// that holds its expanded result.
fn replace_callee(st: &mut Statement, temp: VarId) {
    let call = match &mut st.kind {
        StmtKind::Local { values, .. } | StmtKind::Assign { values, .. }
        | StmtKind::Return { values } => values.first_mut(),
        StmtKind::Expr(e) => Some(e),
        _ => None,
    };
    if let Some(Expr::Call { func, .. }) = call {
        *func = Box::new(Expr::Var(temp));
    }
}

fn rewrite_block(
    module: &mut Module,
    ctx: &Ctx,
    names: &mut NamePool,
    fid: FuncId,
    block: Block,
    scope: &Scope,
    self_binding: Option<(VarId, TableKey)>,
    depth: u32,
    budget: &mut Budget,
) -> (Block, u64) {
    let mut scope = scope.clone();
    let mut sites = 0u64;
    let mut out = Vec::with_capacity(block.stmts.len());
    for st in block.stmts {
        let declared: Vec<VarId> = match &st.kind {
            StmtKind::Local { vars, .. } => vars.clone(),
            _ => Vec::new(),
        };
        if let Some(site) = match_site(ctx, &st, self_binding, depth, &scope) {
            if let Some((replacement, expanded)) =
                inline_site(module, ctx, names, fid, &site, &scope, depth, budget)
            {
                sites += expanded;
                out.extend(replacement);
                for var in declared {
                    scope.declare(module, var);
                }
                continue;
            }
        }
        if let Some(dispatch) = callee_dispatch(&st) {
            // Probe the handler tables before reserving a temporary, so a
            // statement that does not dispatch leaves the module untouched.
            if let Some(mut site) = site_from_dispatch(
                ctx,
                dispatch,
                st.span,
                Sink::Discard,
                self_binding,
                depth,
                &scope,
            ) {
                if let Some(temp) = fresh_var(module, names, fid, "callee", st.span) {
                    // The callee takes exactly one value, so the copy binds
                    // one result and the outer call keeps its argument list.
                    site.sink = Sink::Local(vec![temp]);
                    if let Some((replacement, expanded)) =
                        inline_site(module, ctx, names, fid, &site, &scope, depth, budget)
                    {
                        sites += expanded;
                        out.extend(replacement);
                        let mut st = st;
                        replace_callee(&mut st, temp);
                        for var in declared {
                            scope.declare(module, var);
                        }
                        out.push(st);
                        continue;
                    }
                }
            }
        }
        let mut st = st;
        match &mut st.kind {
            StmtKind::Do(b) => {
                let taken = std::mem::take(b);
                let (rewritten, more) = rewrite_block(
                    module,
                    ctx,
                    names,
                    fid,
                    taken,
                    &scope,
                    self_binding,
                    depth,
                    budget,
                );
                *b = rewritten;
                sites += more;
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, body) in branches {
                    let taken = std::mem::take(body);
                    let (rewritten, more) = rewrite_block(
                        module,
                        ctx,
                        names,
                        fid,
                        taken,
                        &scope,
                        self_binding,
                        depth,
                        budget,
                    );
                    *body = rewritten;
                    sites += more;
                }
                if let Some(body) = else_block {
                    let taken = std::mem::take(body);
                    let (rewritten, more) = rewrite_block(
                        module,
                        ctx,
                        names,
                        fid,
                        taken,
                        &scope,
                        self_binding,
                        depth,
                        budget,
                    );
                    *body = rewritten;
                    sites += more;
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                let taken = std::mem::take(body);
                let (rewritten, more) = rewrite_block(
                    module,
                    ctx,
                    names,
                    fid,
                    taken,
                    &scope,
                    self_binding,
                    depth,
                    budget,
                );
                *body = rewritten;
                sites += more;
            }
            StmtKind::NumericFor { var, body, .. } => {
                let mut inner = scope.clone();
                inner.declare(module, *var);
                let taken = std::mem::take(body);
                let (rewritten, more) = rewrite_block(
                    module,
                    ctx,
                    names,
                    fid,
                    taken,
                    &inner,
                    self_binding,
                    depth,
                    budget,
                );
                *body = rewritten;
                sites += more;
            }
            StmtKind::GenericFor { vars, body, .. } => {
                let mut inner = scope.clone();
                for var in vars {
                    inner.declare(module, *var);
                }
                let taken = std::mem::take(body);
                let (rewritten, more) = rewrite_block(
                    module,
                    ctx,
                    names,
                    fid,
                    taken,
                    &inner,
                    self_binding,
                    depth,
                    budget,
                );
                *body = rewritten;
                sites += more;
            }
            _ => {}
        }
        for var in declared {
            scope.declare(module, var);
        }
        out.push(st);
    }
    (Block::new(out), sites)
}

/// Replace every `...` in a copied handler body with the extra argument
/// temporaries bound for this call site.
///
/// Lua expands `...` only in a trailing list position; everywhere else it is
/// one value, the first extra argument or nil. The walker keeps both rules, so
/// the copied body observes exactly the arguments the original handler did.
fn substitute_varargs(block: Block, extras: &[VarId]) -> Block {
    let mut block = block;
    for st in &mut block.stmts {
        substitute_stmt_varargs(st, extras);
    }
    block
}

fn first_extra(extras: &[VarId]) -> Expr {
    match extras.first() {
        Some(var) => Expr::Var(*var),
        None => Expr::nil(),
    }
}

fn substitute_stmt_varargs(st: &mut Statement, extras: &[VarId]) {
    match &mut st.kind {
        StmtKind::Local { values, .. } => substitute_list(values, extras),
        StmtKind::Assign { targets, values } => {
            for target in targets {
                if let Place::Index { obj, key } = target {
                    substitute_expr_varargs(obj, extras);
                    substitute_expr_varargs(key, extras);
                }
            }
            substitute_list(values, extras);
            if values.is_empty() {
                values.push(Expr::nil());
            }
        }
        StmtKind::Expr(e) => substitute_expr_varargs(e, extras),
        StmtKind::Do(b) => {
            for st in &mut b.stmts {
                substitute_stmt_varargs(st, extras);
            }
        }
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, body) in branches {
                substitute_expr_varargs(cond, extras);
                for st in &mut body.stmts {
                    substitute_stmt_varargs(st, extras);
                }
            }
            if let Some(body) = else_block {
                for st in &mut body.stmts {
                    substitute_stmt_varargs(st, extras);
                }
            }
        }
        StmtKind::While { cond, body } => {
            substitute_expr_varargs(cond, extras);
            for st in &mut body.stmts {
                substitute_stmt_varargs(st, extras);
            }
        }
        StmtKind::Repeat { body, cond } => {
            for st in &mut body.stmts {
                substitute_stmt_varargs(st, extras);
            }
            substitute_expr_varargs(cond, extras);
        }
        StmtKind::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            substitute_expr_varargs(start, extras);
            substitute_expr_varargs(limit, extras);
            if let Some(step) = step {
                substitute_expr_varargs(step, extras);
            }
            for st in &mut body.stmts {
                substitute_stmt_varargs(st, extras);
            }
        }
        StmtKind::GenericFor { exprs, body, .. } => {
            substitute_list(exprs, extras);
            if exprs.is_empty() {
                exprs.push(Expr::nil());
            }
            for st in &mut body.stmts {
                substitute_stmt_varargs(st, extras);
            }
        }
        StmtKind::Return { values } => substitute_list(values, extras),
        StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Goto(_)
        | StmtKind::Label(_)
        | StmtKind::TypeAlias { .. } => {}
    }
}

fn substitute_list(values: &mut Vec<Expr>, extras: &[VarId]) {
    if values.is_empty() {
        return;
    }
    let last = values.len() - 1;
    let mut out = Vec::with_capacity(values.len() + extras.len());
    for (index, mut value) in std::mem::take(values).into_iter().enumerate() {
        if index == last && matches!(value, Expr::Vararg) {
            out.extend(extras.iter().map(|var| Expr::Var(*var)));
            continue;
        }
        substitute_expr_varargs(&mut value, extras);
        out.push(value);
    }
    *values = out;
}

fn substitute_expr_varargs(e: &mut Expr, extras: &[VarId]) {
    match e {
        Expr::Vararg => *e = first_extra(extras),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            if matches!(inner.as_ref(), Expr::Vararg) {
                *e = first_extra(extras);
            } else {
                substitute_expr_varargs(inner, extras);
            }
        }
        Expr::Index(obj, key) => {
            substitute_expr_varargs(obj, extras);
            substitute_expr_varargs(key, extras);
        }
        Expr::Call { func, args } => {
            substitute_expr_varargs(func, extras);
            substitute_list(args, extras);
        }
        Expr::MethodCall { obj, args, .. } => {
            substitute_expr_varargs(obj, extras);
            substitute_list(args, extras);
        }
        Expr::Table(entries) => {
            let last = entries.len().checked_sub(1);
            let mut out = Vec::with_capacity(entries.len() + extras.len());
            for (index, mut entry) in std::mem::take(entries).into_iter().enumerate() {
                if Some(index) == last {
                    if matches!(&entry, TableEntry::Value(Expr::Vararg)) {
                        out.extend(extras.iter().map(|var| TableEntry::Value(Expr::Var(*var))));
                        continue;
                    }
                }
                match &mut entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        substitute_expr_varargs(value, extras);
                    }
                    TableEntry::Indexed { key, value } => {
                        substitute_expr_varargs(key, extras);
                        substitute_expr_varargs(value, extras);
                    }
                }
                out.push(entry);
            }
            *entries = out;
        }
        Expr::Binary { lhs, rhs, .. } => {
            substitute_expr_varargs(lhs, extras);
            substitute_expr_varargs(rhs, extras);
        }
        Expr::Unary { operand, .. } | Expr::FastPow { base: operand, .. } => {
            substitute_expr_varargs(operand, extras);
        }
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            substitute_expr_varargs(cond, extras);
            substitute_expr_varargs(then_body, extras);
            substitute_expr_varargs(else_body, extras);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    substitute_expr_varargs(inner, extras);
                }
            }
        }
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) => {}
    }
}

/// Collect every goto and label name in a body, so a generated label can be
/// checked against the whole module rather than only the copied block.
fn collect_jump_names(block: &Block, out: &mut BTreeSet<String>) {
    walk::each_block(block, &mut |block| {
        for st in &block.stmts {
            if let StmtKind::Goto(name) | StmtKind::Label(name) = &st.kind {
                out.insert(name.clone());
            }
        }
    });
}

/// Rename every goto and label in a copied handler body with a module-fresh
/// name. Labels are function-scoped: an unrenamed copy could collide with a
/// caller label, and a caller `goto` could then jump into the copied block.
fn rename_jumps(body: &mut Block, names: &mut NamePool) {
    let mut mapping: BTreeMap<String, String> = BTreeMap::new();
    walk::each_block_mut(body, &mut |block| {
        for st in &mut block.stmts {
            let name = match &mut st.kind {
                StmtKind::Goto(name) | StmtKind::Label(name) => name,
                _ => continue,
            };
            let fresh = match mapping.get(name) {
                Some(fresh) => fresh.clone(),
                None => {
                    let fresh = names.fresh("label");
                    mapping.insert(name.clone(), fresh.clone());
                    fresh
                }
            };
            *name = fresh;
        }
    });
}

fn inline_site(
    module: &mut Module,
    ctx: &Ctx,
    names: &mut NamePool,
    fid: FuncId,
    site: &Site,
    scope: &Scope,
    depth: u32,
    budget: &mut Budget,
) -> Option<(Vec<Statement>, u64)> {
    if budget.sites >= MAX_SITES {
        return None;
    }
    let handler = ctx.summaries.get(&(site.key, site.handler))?;
    if !handler.inlinable {
        return None;
    }
    // A copied body keeps the original VarId of every upvalue it reads or
    // writes. That is only sound when the same variable is lexically visible
    // at the call site, so the printed name resolves to the same binding and
    // not to a same-named local.
    for upvalue in &handler.upvalues {
        if !scope.vars.contains(upvalue) {
            return None;
        }
        // The printer preserves the source spelling of `_ENV` even when a
        // second binding is visible, so the exact innermost binding must be
        // this one or the copied read would resolve somewhere else.
        if module.var(*upvalue).name == "_ENV" && scope.env != Some(*upvalue) {
            return None;
        }
    }
    let upvalues: BTreeSet<VarId> = handler.upvalues.iter().copied().collect();
    // A direct return site can always copy the handler body verbatim, even
    // when no uniform arity is proven: every `return` in the copy then returns
    // from the caller, which is exactly what the caller did after the handler
    // returned. The proven-arity path stays because it rewrites the returns
    // into one result list, which makes the copied body easier to fold.
    let mut splice_return = false;
    let arity = match &site.sink {
        Sink::Local(vars) | Sink::Assign(vars) => {
            if site.truncated {
                1
            } else {
                vars.len().max(1)
            }
        }
        Sink::Discard => 1,
        Sink::Return => {
            // A parenthesized call truncates to one value, exactly like a
            // single-target assignment; the handler's own arity is irrelevant.
            if site.truncated {
                1
            } else if !site.self_arg {
                // The arity proof follows calls through the handler's first
                // parameter, which is the table only when the site passes it
                // as self. A plain call gives that parameter an arbitrary
                // value, so the proof does not describe this call. A verbatim
                // copy is exact without any arity claim.
                splice_return = true;
                0
            } else {
                // The replacement passes every handler return to the caller,
                // so the handler must return the same number of values on
                // every path.
                match ctx.return_arity.get(&site.handler).copied().flatten() {
                    Some(n) if (1..=MAX_RETURN_ARITY).contains(&n) => n,
                    _ => {
                        splice_return = true;
                        0
                    }
                }
            }
        }
    };
    // A self call binds the receiver to the first parameter; a plain call
    // binds every parameter from the first explicit argument.
    let self_offset = if site.self_arg { 1 } else { 0 };
    let nparams = handler.params.len().saturating_sub(self_offset);
    // A vararg handler observes every value the call passes after its fixed
    // parameters. Every argument is bound to its own temporary, which is only
    // possible when the argument list has a fixed size: a trailing call or
    // vararg expands to a number of values the copy cannot name, and its extra
    // values reach `...` even when the call fills the last fixed parameter. A
    // handler that never reads `...` ignores those values, so the existing
    // single-value bindings stay exact there.
    if handler.uses_vararg
        && matches!(
            site.args.last(),
            Some(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)
        )
    {
        return None;
    }
    let estimate = handler
        .body
        .stmts
        .len()
        .saturating_add(site.args.len())
        .saturating_add(nparams)
        .saturating_add(if splice_return { 0 } else { arity })
        .saturating_add(6);
    if budget.statements.saturating_add(estimate) > MAX_INLINED_STATEMENTS {
        return None;
    }

    let span = site.span;
    let mut prelude: Vec<Statement> = Vec::new();
    // A method call evaluates its receiver before the arguments. A stable
    // local cannot change or raise, so reading it later is equivalent. Any
    // other receiver, including the anonymous `setmetatable(...):method()`
    // seed, is hoisted first so the order stays the same.
    let receiver = if site.receiver.as_var().is_some() {
        site.receiver.clone()
    } else {
        let temp = fresh_var(module, names, fid, "recv", span)?;
        prelude.push(Statement::new(
            StmtKind::Local {
                vars: vec![temp],
                values: vec![site.receiver.clone()],
            },
            span,
        ));
        Expr::Var(temp)
    };
    let mut temp_for: Vec<Option<VarId>> = vec![None; nparams];
    let mut extra_temps: Vec<VarId> = Vec::new();
    let last = site.args.len().checked_sub(1);
    for (index, arg) in site.args.iter().enumerate() {
        if index < nparams && Some(index) == last {
            let mut need = nparams - index;
            if matches!(arg, Expr::Truncate(_)) {
                need = 1;
            }
            let mut vars = Vec::with_capacity(need);
            for _ in 0..need {
                vars.push(fresh_var(module, names, fid, "arg", span)?);
            }
            prelude.push(Statement::new(
                StmtKind::Local {
                    vars: vars.clone(),
                    values: vec![arg.clone()],
                },
                span,
            ));
            for (offset, var) in vars.into_iter().enumerate() {
                if index + offset < nparams {
                    temp_for[index + offset] = Some(var);
                }
            }
        } else {
            let var = fresh_var(module, names, fid, "arg", span)?;
            prelude.push(Statement::new(
                StmtKind::Local {
                    vars: vec![var],
                    values: vec![arg.clone()],
                },
                span,
            ));
            if index < nparams {
                temp_for[index] = Some(var);
            } else {
                extra_temps.push(var);
            }
        }
    }

    let mut map: BTreeMap<VarId, VarId> = BTreeMap::new();
    let mut bound_vars: Vec<VarId> = Vec::new();
    let mut nested_self: Option<(VarId, TableKey)> = None;
    if site.self_arg {
        if let Some(self_param) = handler.params.first() {
            let (name, ty) = {
                let source = module.vars.get(*self_param as usize)?;
                (source.name.clone(), source.ty.clone())
            };
            let binding = push_var(module, fid, name.clone(), false, false, ty, span)?;
            prelude.push(Statement::new(
                StmtKind::Local {
                    vars: vec![binding],
                    values: vec![receiver],
                },
                span,
            ));
            map.insert(*self_param, binding);
            nested_self = Some((binding, site.key));
            bound_vars.push(binding);
        }
    }
    for index in 0..nparams {
        let param = handler.params[index + self_offset];
        let (name, ty) = {
            let source = module.vars.get(param as usize)?;
            (source.name.clone(), source.ty.clone())
        };
        // The binding keeps the parameter's source name so error messages that
        // name a parameter are identical after the copy.
        let binding = push_var(module, fid, name.clone(), false, false, ty, span)?;
        let values = match temp_for[index] {
            Some(temp) => vec![Expr::Var(temp)],
            None => Vec::new(),
        };
        prelude.push(Statement::new(
            StmtKind::Local {
                vars: vec![binding],
                values,
            },
            span,
        ));
        map.insert(param, binding);
        bound_vars.push(binding);
    }

    let mut locals: BTreeSet<VarId> = BTreeSet::new();
    collect_locals(&handler.body, &mut locals);
    for var in locals {
        if map.contains_key(&var) {
            continue;
        }
        let cloned = clone_local(module, fid, var)?;
        map.insert(var, cloned);
    }

    let mut body = handler.body.clone();
    // A handler with jumps was summarized only with a single tail return, so
    // every goto target lies inside the body and cannot leave it; a spliced
    // body keeps its returns and jumps inside the copy just the same. Labels
    // are function-scoped, so every one is renamed to keep the copy from
    // colliding with, or being entered from, a caller label.
    if handler.has_jump {
        rename_jumps(&mut body, names);
    }
    if !fix_decls(&mut body, &map, &upvalues) {
        return None;
    }
    let mut missing = false;
    for st in &mut body.stmts {
        walk::each_stmt_expr_mut(st, &mut |e| {
            if let Expr::Var(var) = e {
                if let Some(next) = map.get(var) {
                    *e = Expr::Var(*next);
                } else if !upvalues.contains(var) {
                    missing = true;
                }
            }
        });
    }
    if missing {
        return None;
    }
    // A closure created by the copied body must move with it: its own locals
    // are cloned and its captures are remapped, or the printed closure would
    // name a handler frame that no longer exists. `keep` is every binding the
    // call site can resolve: the handler's upvalues plus all visible locals.
    let mut keep = upvalues.clone();
    keep.extend(scope.vars.iter().copied());
    let mut closure_failed = false;
    for st in &mut body.stmts {
        walk::each_stmt_expr_mut(st, &mut |e| {
            let Expr::Closure(old) = e else {
                return;
            };
            let old_closure = *old;
            match clone_closure(module, fid, old_closure, &map, &keep, scope, 0) {
                Some(next) => *e = Expr::Closure(next),
                None => closure_failed = true,
            }
        });
    }
    if closure_failed {
        return None;
    }
    // The handler body still refers to its parameters through the mapped
    // VarIds, but `...` was not part of the map. Substitute the arguments this
    // site passes after the fixed parameters; doing it after the map pass
    // keeps the new temporaries from being mistaken for unknown locals.
    if handler.uses_vararg {
        body = substitute_varargs(body, &extra_temps);
    }

    let mut results = Vec::with_capacity(arity);
    for _ in 0..arity {
        results.push(fresh_var(module, names, fid, "ret", span)?);
    }
    // Returns are lowered first: `return self:step(...)` becomes an assignment
    // with the handler's result arity, which is exactly the shape the site
    // matcher inspects. The assignment keeps the multi-value distribution of
    // the original return. A body whose only return is its last statement
    // needs neither the once-only wrapper nor a return flag: the result
    // assignment is reached once and falls through, which keeps a
    // straight-line handler readable. Otherwise only a body with a loop needs
    // a return flag: without one the rewritten `break` already leaves the
    // once-only wrapper.
    let flat = if splice_return {
        None
    } else {
        flat_tail_return(&body)
    };
    let flat_body = flat.is_some();
    let returned = if !splice_return && !flat_body && block_has_loop(&body) {
        Some(fresh_var(module, names, fid, "returned", span)?)
    } else {
        None
    };
    let body = if splice_return {
        body
    } else {
        match flat {
            Some(values) => {
                let mut body = body;
                body.stmts.pop();
                if !values.is_empty() {
                    body.stmts.push(Statement::new(
                        StmtKind::Assign {
                            targets: results.iter().map(|var| Place::Var(*var)).collect(),
                            values,
                        },
                        span,
                    ));
                }
                body
            }
            None => rewrite_returns(body, &results, returned),
        }
    };

    // A copied handler may call another handler of the same table. Rewrite the
    // copy with the self binding it now has so the chain is expanded too; the
    // depth bound and the global site budget stop a mutual pair.
    let mut body_scope = scope.clone();
    for var in bound_vars {
        body_scope.declare(module, var);
    }
    let (mut body, nested_sites) = rewrite_block(
        module,
        ctx,
        names,
        fid,
        body,
        &body_scope,
        nested_self,
        depth.saturating_add(1),
        budget,
    );
    if splice_return {
        // The copied returns already return from the caller. A fall-through
        // copy yields no values, exactly like a handler that falls off its
        // end, so a bare return closes the path. The `do` block confines the
        // copied declarations to this statement. When every copy path already
        // returns, dead-code removes the trailing statement.
        let mut inner = Vec::with_capacity(prelude.len() + body.stmts.len() + 1);
        inner.extend(prelude);
        // A copied top-level return already returns from the caller. Appending
        // another return after it is both unreachable and invalid Lua, because
        // a return has to be the last statement of its block. Only a body that
        // falls off its end needs the bare return that closes the path.
        let falls_through = !matches!(
            body.stmts.last().map(|statement| &statement.kind),
            Some(StmtKind::Return { .. })
        );
        inner.extend(body.stmts);
        if falls_through {
            inner.push(Statement::new(
                StmtKind::Return { values: Vec::new() },
                span,
            ));
        }
        let mut out = Vec::with_capacity(1);
        out.push(Statement::new(StmtKind::Do(Block::new(inner)), span));
        budget.sites += 1;
        budget.statements = budget.statements.saturating_add(estimate);
        return Some((out, nested_sites.saturating_add(1)));
    }
    let mut inner = Vec::with_capacity(prelude.len() + 2);
    if let Some(returned) = returned {
        inner.push(Statement::new(
            StmtKind::Local {
                vars: vec![returned],
                values: vec![Expr::Const(Literal::Bool(false))],
            },
            span,
        ));
    }
    inner.extend(prelude);
    if flat_body {
        inner.extend(body.stmts);
    } else {
        body.stmts.push(Statement::new(StmtKind::Break, span));
        inner.push(Statement::new(
            StmtKind::Repeat {
                body,
                cond: Expr::Const(Literal::Bool(true)),
            },
            span,
        ));
    }
    if let Sink::Assign(vars) = &site.sink {
        inner.push(Statement::new(
            StmtKind::Assign {
                targets: vars.iter().map(|var| Place::Var(*var)).collect(),
                values: results.iter().map(|var| Expr::Var(*var)).collect(),
            },
            span,
        ));
    }
    if matches!(&site.sink, Sink::Return) {
        inner.push(Statement::new(
            StmtKind::Return {
                values: results.iter().map(|var| Expr::Var(*var)).collect(),
            },
            span,
        ));
    }
    let mut out = Vec::with_capacity(3);
    out.push(Statement::new(
        StmtKind::Local {
            vars: results.clone(),
            values: Vec::new(),
        },
        span,
    ));
    out.push(Statement::new(StmtKind::Do(Block::new(inner)), span));
    if let Sink::Local(vars) = &site.sink {
        out.push(Statement::new(
            StmtKind::Local {
                vars: vars.clone(),
                values: results.iter().map(|var| Expr::Var(*var)).collect(),
            },
            span,
        ));
    }
    budget.sites += 1;
    budget.statements = budget.statements.saturating_add(estimate);
    Some((out, nested_sites.saturating_add(1)))
}

/// The values of a single return that is the last statement of the block,
/// when no other return exists anywhere in it. Such a body needs no once-only
/// wrapper: the result assignment is reached exactly once and falls through.
fn flat_tail_return(block: &Block) -> Option<Vec<Expr>> {
    let StmtKind::Return { values } = &block.stmts.last()?.kind else {
        return None;
    };
    let values = values.clone();
    let mut returns = 0usize;
    walk::each_block(block, &mut |b| {
        returns += b
            .stmts
            .iter()
            .filter(|st| matches!(st.kind, StmtKind::Return { .. }))
            .count();
    });
    if returns == 1 {
        Some(values)
    } else {
        None
    }
}

fn collect_locals(block: &Block, out: &mut BTreeSet<VarId>) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, .. } => out.extend(vars.iter().copied()),
            StmtKind::Do(b) => collect_locals(b, out),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, body) in branches {
                    collect_locals(body, out);
                }
                if let Some(body) = else_block {
                    collect_locals(body, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_locals(body, out)
            }
            StmtKind::NumericFor { var, body, .. } => {
                out.insert(*var);
                collect_locals(body, out);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                out.extend(vars.iter().copied());
                collect_locals(body, out);
            }
            _ => {}
        }
    }
}

fn fix_decls(block: &mut Block, map: &BTreeMap<VarId, VarId>, upvalues: &BTreeSet<VarId>) -> bool {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Local { vars, .. } => {
                for var in vars {
                    let Some(next) = map.get(var) else {
                        return false;
                    };
                    *var = *next;
                }
            }
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    if let Place::Var(var) = target {
                        if let Some(next) = map.get(var) {
                            *var = *next;
                        } else if !upvalues.contains(var) {
                            return false;
                        }
                    }
                }
            }
            StmtKind::Do(b) => {
                if !fix_decls(b, map, upvalues) {
                    return false;
                }
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, body) in branches {
                    if !fix_decls(body, map, upvalues) {
                        return false;
                    }
                }
                if let Some(body) = else_block {
                    if !fix_decls(body, map, upvalues) {
                        return false;
                    }
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                if !fix_decls(body, map, upvalues) {
                    return false;
                }
            }
            StmtKind::NumericFor { var, body, .. } => {
                let Some(next) = map.get(var) else {
                    return false;
                };
                *var = *next;
                if !fix_decls(body, map, upvalues) {
                    return false;
                }
            }
            StmtKind::GenericFor { vars, body, .. } => {
                for var in vars {
                    let Some(next) = map.get(var) else {
                        return false;
                    };
                    *var = *next;
                }
                if !fix_decls(body, map, upvalues) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// Clone a closure created inside a copied handler into the call site.
///
/// The handler body is copied statement by statement, so every variable it
/// declares is cloned into the caller. A closure created by that body would
/// otherwise still name the handler frame's variables, which no longer exist.
/// Each closure subtree is therefore rebuilt: its own variables become fresh,
/// a reference to a handler local follows `map`, and an enclosing binding stays
/// only when the call site can see the same variable. A capture that the call
/// site cannot resolve refuses the whole site, never the closure alone.
///
/// A failure rolls the module back to the checkpoint: a half-cloned function
/// would be an orphan no output refers to, but it must not survive into later
/// passes either.
fn clone_closure(
    module: &mut Module,
    owner: FuncId,
    old: FuncId,
    map: &BTreeMap<VarId, VarId>,
    keep: &BTreeSet<VarId>,
    scope: &Scope,
    depth: u32,
) -> Option<FuncId> {
    let checkpoint_vars = module.vars.len();
    let checkpoint_funcs = module.functions.len();
    match try_clone_closure(module, owner, old, map, keep, scope, depth) {
        Some(fid) => Some(fid),
        None => {
            module.vars.truncate(checkpoint_vars);
            module.functions.truncate(checkpoint_funcs);
            None
        }
    }
}

fn try_clone_closure(
    module: &mut Module,
    owner: FuncId,
    old: FuncId,
    map: &BTreeMap<VarId, VarId>,
    keep: &BTreeSet<VarId>,
    scope: &Scope,
    depth: u32,
) -> Option<FuncId> {
    if depth > MAX_CLONED_CLOSURE_DEPTH {
        return None;
    }
    let (params, vararg, body, span, origin, name, return_type, vararg_ty) = {
        let source = module.functions.get(old as usize)?;
        (
            source.params.clone(),
            source.vararg,
            source.body.clone(),
            source.span,
            source.origin,
            source.name.clone(),
            source.return_type.clone(),
            source.vararg_ty.clone(),
        )
    };
    let new_fid = u32::try_from(module.functions.len()).ok()?;
    // Every variable owned by the old closure is replaced by a fresh one in
    // the clone. Parameters and locals are both included; an unused id is
    // harmless because nothing in the printed output names it.
    let owned: Vec<(
        VarId,
        String,
        bool,
        bool,
        Option<String>,
        Option<String>,
        Span,
    )> = module
        .vars
        .iter()
        .filter(|var| var.func == old)
        .map(|var| {
            (
                var.id,
                var.name.clone(),
                var.is_param,
                var.synthetic,
                var.ty.clone(),
                var.hint.clone(),
                var.decl_span,
            )
        })
        .collect();
    let mut own: BTreeMap<VarId, VarId> = BTreeMap::new();
    for (var, name, is_param, synthetic, ty, hint, decl_span) in owned {
        let next = push_var(module, new_fid, name, is_param, synthetic, ty, decl_span)?;
        module.vars[next as usize].hint = hint;
        own.insert(var, next);
    }
    let new_params: Vec<VarId> = params
        .iter()
        .map(|param| own.get(param).copied())
        .collect::<Option<Vec<_>>>()?;
    module.functions.push(Function {
        id: new_fid,
        name,
        params: new_params,
        vararg,
        body: Block::default(),
        parent: Some(owner),
        upvalues: Vec::new(),
        span,
        origin,
        return_type,
        vararg_ty,
    });
    let mut combined = map.clone();
    for (var, next) in &own {
        combined.insert(*var, *next);
    }
    let mut body = body;
    if !fix_decls(&mut body, &combined, keep) {
        return None;
    }
    let mut missing = false;
    for st in &mut body.stmts {
        walk::each_stmt_expr_mut(st, &mut |e| {
            if let Expr::Var(var) = e {
                if let Some(next) = combined.get(var) {
                    *e = Expr::Var(*next);
                } else if !keep.contains(var) {
                    missing = true;
                } else if module.var(*var).name == "_ENV" && scope.env != Some(*var) {
                    missing = true;
                }
            }
        });
    }
    if missing {
        return None;
    }
    let mut failed = false;
    for st in &mut body.stmts {
        walk::each_stmt_expr_mut(st, &mut |e| {
            let Expr::Closure(child) = e else {
                return;
            };
            let old_child = *child;
            match clone_closure(
                module,
                new_fid,
                old_child,
                &combined,
                keep,
                scope,
                depth + 1,
            ) {
                Some(next) => *e = Expr::Closure(next),
                None => failed = true,
            }
        });
    }
    if failed {
        return None;
    }
    module.functions[new_fid as usize].body = body;
    recompute_upvalues(module, new_fid);
    Some(new_fid)
}

fn block_has_loop(block: &Block) -> bool {
    block.stmts.iter().any(|st| match &st.kind {
        StmtKind::While { .. } | StmtKind::Repeat { .. } => true,
        StmtKind::NumericFor { .. } | StmtKind::GenericFor { .. } => true,
        StmtKind::Do(b) => block_has_loop(b),
        StmtKind::If {
            branches,
            else_block,
        } => {
            branches.iter().any(|(_, b)| block_has_loop(b))
                || else_block.as_ref().is_some_and(block_has_loop)
        }
        _ => false,
    })
}

fn rewrite_returns(block: Block, results: &[VarId], returned: Option<VarId>) -> Block {
    let mut out = Vec::with_capacity(block.stmts.len());
    for st in block.stmts {
        match st.kind {
            StmtKind::Return { values } => {
                if !values.is_empty() {
                    out.push(Statement::new(
                        StmtKind::Assign {
                            targets: results.iter().map(|var| Place::Var(*var)).collect(),
                            values,
                        },
                        st.span,
                    ));
                }
                if let Some(returned) = returned {
                    out.push(Statement::new(
                        StmtKind::Assign {
                            targets: vec![Place::Var(returned)],
                            values: vec![Expr::Const(Literal::Bool(true))],
                        },
                        st.span,
                    ));
                }
                out.push(Statement::new(StmtKind::Break, st.span));
            }
            mut kind => {
                let mut loop_statement = false;
                match &mut kind {
                    StmtKind::Do(b) => {
                        let taken = std::mem::take(b);
                        *b = rewrite_returns(taken, results, returned);
                    }
                    StmtKind::If {
                        branches,
                        else_block,
                    } => {
                        for (_, body) in branches {
                            let taken = std::mem::take(body);
                            *body = rewrite_returns(taken, results, returned);
                        }
                        if let Some(body) = else_block {
                            let taken = std::mem::take(body);
                            *body = rewrite_returns(taken, results, returned);
                        }
                    }
                    StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                        let taken = std::mem::take(body);
                        *body = rewrite_returns(taken, results, returned);
                        loop_statement = true;
                    }
                    StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                        let taken = std::mem::take(body);
                        *body = rewrite_returns(taken, results, returned);
                        loop_statement = true;
                    }
                    _ => {}
                }
                out.push(Statement::new(kind, st.span));
                // A return inside a copied loop breaks that loop. The check
                // after it breaks the next enclosing loop, all the way out of
                // the once-only repeat.
                if loop_statement {
                    if let Some(returned) = returned {
                        out.push(return_check(returned, st.span));
                    }
                }
            }
        }
    }
    Block::new(out)
}

fn return_check(returned: VarId, span: Span) -> Statement {
    Statement::new(
        StmtKind::If {
            branches: vec![(
                Expr::Var(returned),
                Block::new(vec![Statement::new(StmtKind::Break, span)]),
            )],
            else_block: None,
        },
        span,
    )
}
