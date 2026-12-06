//! Flow-sensitive propagation of literal tables that are built by writes.
//!
//! The immutable table pass only folds a binding whose constructor is the sole
//! write. Obfuscated payloads frequently build a table cell by cell:
//!
//! ~~~lua
//! local out = {}
//! out[1] = "H"
//! out[2] = "i"
//! print(table.concat(out))
//! ~~~
//!
//! This pass tracks such a binding through straight-line stores, folds
//! `table.concat(binding)` and `#binding` at the point of use, and keeps a
//! table only while every branch agrees on its full contents. A binding is a
//! candidate only when it is defined once by a literal constructor and every
//! use is a literal-key store, a literal-key read, `#binding`, the table
//! argument of `table.concat`, or a read whose key the model cannot name.
//! Passing, returning, capturing, storing or calling the binding makes it
//! escape and it is never folded; a computed-key read only makes every nested
//! table in the first level unknown, because it may select any of them.
//!
//! A constructor written in place becomes a nested modelled table, so
//! `local t = { a = { 1 } }` and `t.a[1] = 2` are tracked at any literal-key
//! depth. A nested table handed out as a value (read without being indexed,
//! passed to a call, or returned) becomes unknown at that cell only: the rest
//! of the parent stays foldable. A table reached through an `__index`
//! prototype is never written through, because it belongs to another binding.

use crate::const_eval::format_number;
use crate::library::LibraryKnowledge;
use crate::tables::{
    collect_definitions, list_key_collision, normalize_key, table_entries, Key, LiteralTable,
};
use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

const MAX_CONCAT: usize = 4 * 1024 * 1024;

/// A table binding as the forward walk sees it: the literal-key stores plus an
/// optional table-valued `__index` installed by `setmetatable`.
#[derive(Clone, PartialEq)]
struct TableState {
    entries: FlowTable,
    prototype: Option<Prototype>,
}

/// The modelled contents of one table. A cell that holds a constructor written
/// in place is a table itself; every other non-literal value is unknown.
type FlowTable = BTreeMap<Key, FlowValue>;

/// One cell of a modelled table. `Unknown` is never folded and never aliases a
/// modelled table: another binding, a call or a metatable could change it.
#[derive(Clone, PartialEq)]
enum FlowValue {
    Literal(Literal),
    Table(TableState),
    Unknown,
}

/// How deeply a nested constructor is modelled. A deeper constructor stays
/// unknown; its parent and siblings remain foldable.
const MAX_NESTING: u8 = 24;

/// The `__index` value of a modelled metatable. Only a table prototype is
/// accepted; a function prototype would be arbitrary code.
#[derive(Clone, PartialEq)]
enum Prototype {
    /// An anonymous constructor that only the metatable can reach. Boxed
    /// because a prototype is part of a table state and would otherwise make
    /// the type infinitely large.
    Inline(Box<TableState>),
    /// A tracked local used as the prototype; reads follow its live contents.
    Variable(VarId),
}

/// Bound on a prototype chain. A cycle is refused rather than followed.
const MAX_PROTOTYPE_DEPTH: u8 = 8;

/// Bound on the element count a modelled `table.move` may carry. A larger
/// span is simply not applied; the binding is dropped instead.
const MAX_MOVE: i64 = 1 << 20;

fn plain(entries: FlowTable) -> TableState {
    TableState { entries, prototype: None }
}

/// Model one constructor recursively. `None` means the constructor cannot be
/// modelled at all: a non-literal key could collide with any read, a trailing
/// positional call makes the array length unknown, and a keyed key that
/// collides with a positional field is stored in a dialect-dependent order.
fn flow_table(entries: &[TableEntry], depth: u8) -> Option<FlowTable> {
    if depth > MAX_NESTING {
        return None;
    }
    if let Some(TableEntry::Value(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)) =
        entries.last()
    {
        return None;
    }
    if list_key_collision(entries) {
        return None;
    }
    let mut out = BTreeMap::new();
    let mut next = 1i64;
    for entry in entries {
        let (key, value) = match entry {
            TableEntry::Value(value) => {
                let key = Key::Int(next);
                next = next.checked_add(1)?;
                (key, value)
            }
            TableEntry::Named { name, value } => (Key::Str(name.clone()), value),
            TableEntry::Indexed { key, value } => {
                let key = normalize_key(&key.as_literal()?)?;
                (key, value)
            }
        };
        let value = flow_value(value, depth);
        // Lua stores nil as a removal, so a nil field is an absent key. The
        // positional index still advances: `{ nil, "b" }` has key 2 set.
        if matches!(value, FlowValue::Literal(Literal::Nil)) {
            out.remove(&key);
        } else {
            out.insert(key, value);
        }
    }
    Some(out)
}

/// The stored value of one constructor field. Only a constructor written in
/// place becomes a modelled table; every other expression stays unknown.
fn flow_value(value: &Expr, depth: u8) -> FlowValue {
    if let Some(entries) = table_entries(value) {
        return match flow_table(entries, depth + 1) {
            Some(entries) => FlowValue::Table(plain(entries)),
            None => FlowValue::Unknown,
        };
    }
    match value.as_literal() {
        Some(literal) => FlowValue::Literal(literal),
        None => FlowValue::Unknown,
    }
}

fn is_setmetatable(func: &Expr) -> bool {
    matches!(func, Expr::Global(name) if name == "setmetatable")
}

fn is_table_member(func: &Expr, libs: &LibraryKnowledge, member: &str) -> bool {
    if !libs.pristine {
        return false;
    }
    let Some(path) = libs.path_of(func) else {
        return false;
    };
    path.len() == 2 && path[0] == "table" && path[1] == member
}

fn is_table_move(func: &Expr, libs: &LibraryKnowledge) -> bool {
    is_table_member(func, libs, "move")
}

fn is_table_insert(func: &Expr, libs: &LibraryKnowledge) -> bool {
    is_table_member(func, libs, "insert")
}

fn is_table_remove(func: &Expr, libs: &LibraryKnowledge) -> bool {
    is_table_member(func, libs, "remove")
}

fn is_table_sort(func: &Expr, libs: &LibraryKnowledge) -> bool {
    is_table_member(func, libs, "sort")
}

/// A direct, un-replaced global such as `rawget`, `rawlen` or `rawset`.
/// `LibraryKnowledge::path_of` also resolves a single-definition local alias
/// (`local r = rawset`), so the alias folds exactly like the global.
fn is_raw_global(func: &Expr, libs: &LibraryKnowledge, name: &str) -> bool {
    if !libs.pristine {
        return false;
    }
    match libs.path_of(func) {
        Some(path) => path.len() == 1 && path[0].as_str() == name,
        None => false,
    }
}

/// The integer value of a literal number. `table.move` accepts a float with an
/// exact integer value, so both literal number forms qualify.
fn literal_int(expr: &Expr) -> Option<i64> {
    match expr.as_literal()? {
        Literal::Int(i) => Some(i),
        Literal::Num(n)
            if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 =>
        {
            Some(n as i64)
        }
        _ => None,
    }
}

/// The tracked receiver and integer bounds of a modelled statement
/// `table.move(t, from, to, target)`. Only the four-argument form, where the
/// destination is the source table, is modelled.
fn table_move_target<'a>(
    expr: &'a Expr,
    libs: &LibraryKnowledge,
) -> Option<(&'a Expr, i64, i64, i64)> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    if !is_table_move(func, libs) {
        return None;
    }
    let [receiver, from, to, target] = args.as_slice() else {
        return None;
    };
    Some((
        receiver,
        literal_int(from)?,
        literal_int(to)?,
        literal_int(target)?,
    ))
}

/// The `__index` value of a metatable constructor, when the constructor has
/// exactly that one field. Any other metamethod could change raw reads, writes
/// or length, so a table with such a metatable is not modelled.
fn metatable_index(meta: &Expr) -> Option<&Expr> {
    let Expr::Table(entries) = meta else {
        return None;
    };
    match entries.as_slice() {
        [TableEntry::Named { name, value }] if name.as_slice() == b"__index" => Some(value),
        [TableEntry::Indexed { key, value }]
            if matches!(key, Expr::Const(Literal::Str(name)) if name.as_slice() == b"__index") =>
        {
            Some(value)
        }
        _ => None,
    }
}

/// A metatable the pass can model: an empty one (no metamethods) or exactly
/// one `__index` whose value is a table or a tracked local.
fn modelled_metatable(meta: &Expr) -> bool {
    matches!(meta, Expr::Table(entries) if entries.is_empty())
        || metatable_index(meta).and_then(prototype_of).is_some()
}

fn prototype_of(value: &Expr) -> Option<Prototype> {
    match value {
        Expr::Var(v) => Some(Prototype::Variable(*v)),
        Expr::Table(entries) => flow_table(entries, 1)
            .map(|entries| Prototype::Inline(Box::new(plain(entries)))),
        _ => None,
    }
}

/// The receiver constructor and metatable when `value` is
/// `setmetatable(<constructor>, <modelled metatable>)`.
fn setmetatable_table(value: &Expr) -> Option<(&[TableEntry], &Expr)> {
    let Expr::Call { func, args } = value else {
        return None;
    };
    if !is_setmetatable(func) {
        return None;
    }
    let [receiver, meta] = args.as_slice() else {
        return None;
    };
    let Expr::Table(entries) = receiver else {
        return None;
    };
    metatable_index(meta).and_then(prototype_of)?;
    Some((entries.as_slice(), meta))
}

#[derive(Default)]
pub struct TableFlowStats {
    pub folded_reads: u64,
    pub folded_calls: u64,
}

/// A secondary local name for one confined table (`local u = t`). The pass
/// still tracks the table under the constructor binding; every read or write
/// through an alias is resolved to that binding first. The alias itself must be
/// written exactly once, by the initialiser, and is never used as a value.
#[derive(Default)]
struct Aliases(BTreeMap<VarId, VarId>);

impl Aliases {
    fn canonical(&self, v: VarId) -> VarId {
        let mut current = v;
        for _ in 0..=self.0.len() {
            match self.0.get(&current) {
                Some(next) => current = *next,
                None => return current,
            }
        }
        v
    }

    fn root(&self, v: VarId) -> Option<VarId> {
        self.0.get(&v).map(|_| self.canonical(v))
    }

    fn is_alias_init(
        &self,
        candidates: &BTreeMap<VarId, FlowTable>,
        alias: VarId,
        source: VarId,
    ) -> bool {
        self.0.contains_key(&alias)
            && self.canonical(alias) == self.canonical(source)
            && (candidates.contains_key(&source) || self.0.contains_key(&source))
    }
}

pub fn run(module: &mut Module) -> TableFlowStats {
    let libs = LibraryKnowledge::analyze(module);
    let candidates = collect_fold_candidates(module);
    let aliases = collect_aliases(module, &candidates);
    let escaped = scan_escapes(module, &candidates, &aliases, &libs);
    let mut candidates: BTreeMap<VarId, FlowTable> = candidates
        .into_iter()
        .filter(|(var, _)| !escaped.contains(var))
        .collect();
    escape_unconfined_prototypes(module, &mut candidates, &aliases, &libs);
    if candidates.is_empty() {
        return TableFlowStats::default();
    }
    let prototypes = prototype_vars(module, &aliases);

    let mut stats = TableFlowStats::default();
    for index in 0..module.functions.len() {
        let mut body = std::mem::take(&mut module.functions[index].body);
        let mut env: BTreeMap<VarId, TableState> = BTreeMap::new();
        fold_block(
            &mut body,
            &candidates,
            &aliases,
            &libs,
            &prototypes,
            &mut env,
            &mut stats,
        );
        module.functions[index].body = body;
    }
    stats
}

/// Every binding used as the value of an `__index` field anywhere in the
/// module, resolved through aliases. Such a binding is shared with every proxy
/// that installs it: a nested table stored in it would gain a second owner that
/// the forward walk cannot see, so its cells are kept literal.
fn prototype_vars(module: &Module, aliases: &Aliases) -> BTreeSet<VarId> {
    let mut out = BTreeSet::new();
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |expr| {
            let Expr::Call { func, args } = expr else {
                return;
            };
            if !is_setmetatable(func) {
                return;
            }
            let [_, meta] = args.as_slice() else {
                return;
            };
            if let Some(Expr::Var(var)) = metatable_index(meta) {
                out.insert(aliases.canonical(*var));
            }
        });
    }
    out
}

/// Every `setmetatable(proxy, { __index = proto })` that installs a variable
/// prototype, as `(proxy, proto)` roots.
///
/// The prototype binding is reachable through the proxy's metatable. When the
/// proxy leaves the model, other code can call `getmetatable` on it and mutate
/// the prototype through that metatable, which the forward walk never sees.
/// The prototype therefore stays tracked only while every proxy that installs
/// it stays confined.
fn prototype_links(
    module: &Module,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
) -> Vec<(VarId, VarId)> {
    let mut out = Vec::new();
    if !libs.pristine {
        return out;
    }
    for function in &module.functions {
        collect_prototype_links(&function.body, aliases, &mut out);
    }
    out
}

fn collect_prototype_links(
    block: &Block,
    aliases: &Aliases,
    out: &mut Vec<(VarId, VarId)>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                for (index, value) in values.iter().enumerate() {
                    let Some(var) = vars.get(index) else {
                        continue;
                    };
                    let Some((_, meta)) = setmetatable_table(value) else {
                        continue;
                    };
                    if let Some(Expr::Var(proto)) = metatable_index(meta) {
                        out.push((*var, aliases.canonical(*proto)));
                    }
                }
            }
            StmtKind::Expr(Expr::Call { func, args }) => {
                if !is_setmetatable(func) {
                    continue;
                }
                let [Expr::Var(proxy), meta] = args.as_slice() else {
                    continue;
                };
                if let Some(Expr::Var(proto)) = metatable_index(meta) {
                    out.push((aliases.canonical(*proxy), aliases.canonical(*proto)));
                }
            }
            StmtKind::Do(inner) => collect_prototype_links(inner, aliases, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_prototype_links(body, aliases, out);
                }
                if let Some(body) = else_block {
                    collect_prototype_links(body, aliases, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_prototype_links(body, aliases, out)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_prototype_links(body, aliases, out)
            }
            _ => {}
        }
    }
}

/// Escape a prototype binding once a proxy that installs it left the model,
/// then repeat: an escaped prototype may itself have been a proxy for another
/// prototype. Returns nothing; the tracked map is the source of truth.
fn escape_unconfined_prototypes(
    module: &Module,
    candidates: &mut BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
) {
    let links = prototype_links(module, aliases, libs);
    loop {
        let mut changed = false;
        for (proxy, proto) in &links {
            if candidates.contains_key(proxy) {
                continue;
            }
            if candidates.remove(proto).is_some() {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// A prototype provider may only supply literals. A nested table stored in it
/// is replaced by `Unknown`: the proxy could hand the same object out, and a
/// write through either name would leave the other stale.
fn sanitize_prototypes(env: &mut BTreeMap<VarId, TableState>, prototypes: &BTreeSet<VarId>) {
    for var in prototypes {
        if let Some(state) = env.get_mut(var) {
            for value in state.entries.values_mut() {
                if matches!(value, FlowValue::Table(_)) {
                    *value = FlowValue::Unknown;
                }
            }
        }
    }
}

/// Literal-table bindings that cannot be mutated behind the pass's back: one
/// constructor definition and no use that hands the table out (passing,
/// returning, storing, capturing, an unknown-key write). Values that are not
/// literals only make their own key unknown; the other keys stay foldable.
///
/// The unroll pass reuses this as its confinement proof for a table-field loop
/// cursor: if the table can only be indexed through its own name, the forward
/// walk sees every write that can change a field. It requires fully literal
/// contents, because a cursor comparison needs a value.
pub(crate) fn confined_literal_tables(module: &Module) -> BTreeMap<VarId, LiteralTable> {
    let mut out = BTreeMap::new();
    let libs = LibraryKnowledge::analyze(module);
    for (var, table) in confined_partial_tables(module, &libs) {
        let mut complete = LiteralTable::new();
        let mut fully_literal = true;
        for (key, value) in table {
            match value {
                FlowValue::Literal(value) => {
                    complete.insert(key, value);
                }
                FlowValue::Table(_) | FlowValue::Unknown => {
                    fully_literal = false;
                    break;
                }
            }
        }
        if fully_literal {
            out.insert(var, complete);
        }
    }
    out
}

fn confined_partial_tables(module: &Module, libs: &LibraryKnowledge) -> BTreeMap<VarId, FlowTable> {
    let mut candidates = collect_candidates(module);
    if candidates.is_empty() {
        return candidates;
    }
    // The unroll pass needs every write through every name to be visible in a
    // single forward walk, so aliases are deliberately not accepted here.
    let aliases = Aliases::default();
    let escaped = scan_escapes(module, &candidates, &aliases, libs);
    candidates.retain(|v, _| !escaped.contains(v));
    escape_unconfined_prototypes(module, &mut candidates, &aliases, libs);
    candidates
}

fn collect_candidates(module: &Module) -> BTreeMap<VarId, FlowTable> {
    let defs = collect_definitions(module);
    let mut out = BTreeMap::new();
    for (var, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        // `_ENV` is seeded with the global table before the chunk runs, so a
        // read before its single assignment does not observe the constructor.
        // Do not treat the implicit cell as a literal table at all.
        if module.env == Some(*var) {
            continue;
        }
        let Some(Some(value)) = writes.first() else {
            continue;
        };
        let Some(entries) = table_entries(value) else {
            continue;
        };
        if let Some(table) = flow_table(entries, 0) {
            out.insert(*var, table);
        }
    }
    out
}

/// Fold candidates: the plain constructor bindings plus a binding defined
/// once by `setmetatable(<constructor>, <modelled metatable>)`. The unroll
/// pass keeps the stricter plain list because a cursor needs fully literal
/// contents that no prototype can fill in.
fn collect_fold_candidates(module: &Module) -> BTreeMap<VarId, FlowTable> {
    let mut candidates = collect_candidates(module);
    let defs = collect_definitions(module);
    for (var, writes) in &defs {
        if candidates.contains_key(var) || writes.len() != 1 || module.env == Some(*var) {
            continue;
        }
        let Some(Some(value)) = writes.first() else {
            continue;
        };
        let Some((entries, _)) = setmetatable_table(value) else {
            continue;
        };
        if let Some(table) = flow_table(entries, 0) {
            candidates.insert(*var, table);
        }
    }
    candidates
}

fn collect_aliases(module: &Module, candidates: &BTreeMap<VarId, FlowTable>) -> Aliases {
    let mut aliases = Aliases::default();
    // Chains (`local b = a`) are resolved to a fixpoint, because the alias they
    // name may be declared after them in statement order of another block.
    loop {
        let mut changed = false;
        for function in &module.functions {
            collect_alias_defs(&function.body, candidates, &mut aliases, &mut changed);
        }
        if !changed {
            break;
        }
    }
    aliases
}

fn collect_alias_defs(
    block: &Block,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &mut Aliases,
    changed: &mut bool,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                if let ([alias], [Expr::Var(source)]) = (vars.as_slice(), values.as_slice()) {
                    let tracked = candidates.contains_key(source) || aliases.0.contains_key(source);
                    if tracked
                        && !candidates.contains_key(alias)
                        && !aliases.0.contains_key(alias)
                        && alias != source
                    {
                        aliases.0.insert(*alias, *source);
                        *changed = true;
                    }
                }
            }
            StmtKind::Do(inner) => collect_alias_defs(inner, candidates, aliases, changed),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_alias_defs(body, candidates, aliases, changed);
                }
                if let Some(body) = else_block {
                    collect_alias_defs(body, candidates, aliases, changed);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_alias_defs(body, candidates, aliases, changed)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_alias_defs(body, candidates, aliases, changed)
            }
            _ => {}
        }
    }
}

fn is_table_concat(func: &Expr) -> bool {
    match func {
        Expr::Index(obj, key) => {
            matches!(obj.as_ref(), Expr::Global(name) if name == "table")
                && matches!(key.as_ref(), Expr::Const(Literal::Str(name)) if name.as_slice() == b"concat")
        }
        _ => false,
    }
}

fn scan_escapes(
    module: &Module,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
) -> BTreeSet<VarId> {
    let mut escaped = BTreeSet::new();
    for function in &module.functions {
        for upvalue in &function.upvalues {
            if candidates.contains_key(upvalue) {
                escaped.insert(*upvalue);
            } else if let Some(root) = aliases.root(*upvalue) {
                escaped.insert(root);
            }
        }
        scan_block(&function.body, candidates, aliases, libs, &mut escaped);
    }
    escaped
}

fn scan_block(
    block: &Block,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                // `local u = t` names the same immutable table; it does not
                // hand the table out, so the initialiser is not a value use.
                let alias_init = match (vars.as_slice(), values.as_slice()) {
                    ([alias], [Expr::Var(source)]) => aliases.is_alias_init(candidates, *alias, *source),
                    _ => false,
                };
                for (index, value) in values.iter().enumerate() {
                    if alias_init && index == 0 {
                        continue;
                    }
                    // `local t = setmetatable({...}, { __index = ... })`
                    // defines the table through the call. The receiver and an
                    // inline prototype are fresh tables; a prototype local is
                    // only observed through the modelled metatable.
                    if libs.pristine
                        && matches!(vars.get(index), Some(var) if candidates.contains_key(var))
                    {
                        if let Some((entries, meta)) = setmetatable_table(value) {
                            scan_constructor(entries, candidates, aliases, libs, escaped);
                            scan_metatable(meta, candidates, aliases, libs, escaped);
                            continue;
                        }
                    }
                    scan_expr(value, candidates, aliases, libs, escaped);
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    match target {
                        Place::Var(var) => {
                            if candidates.contains_key(var) {
                                escaped.insert(*var);
                            } else if let Some(root) = aliases.root(*var) {
                                escaped.insert(root);
                            }
                        }
                        Place::Global(_) => {}
                        Place::Index { obj, key } => {
                            match obj {
                                Expr::Var(var)
                                    if candidates.contains_key(var) || aliases.root(*var).is_some() => {}
                                other => scan_expr(other, candidates, aliases, libs, escaped),
                            }
                            scan_expr(key, candidates, aliases, libs, escaped);
                        }
                    }
                }
                for value in values {
                    scan_expr(value, candidates, aliases, libs, escaped);
                }
            }
            StmtKind::Expr(expr) => {
                scan_statement_expr(expr, candidates, aliases, libs, escaped)
            }
            StmtKind::Do(inner) => scan_block(inner, candidates, aliases, libs, escaped),
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    scan_expr(cond, candidates, aliases, libs, escaped);
                    scan_block(body, candidates, aliases, libs, escaped);
                }
                if let Some(body) = else_block {
                    scan_block(body, candidates, aliases, libs, escaped);
                }
            }
            StmtKind::While { cond, body } => {
                scan_expr(cond, candidates, aliases, libs, escaped);
                scan_block(body, candidates, aliases, libs, escaped);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block(body, candidates, aliases, libs, escaped);
                scan_expr(cond, candidates, aliases, libs, escaped);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                scan_expr(start, candidates, aliases, libs, escaped);
                scan_expr(limit, candidates, aliases, libs, escaped);
                if let Some(step) = step {
                    scan_expr(step, candidates, aliases, libs, escaped);
                }
                scan_block(body, candidates, aliases, libs, escaped);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs {
                    scan_expr(expr, candidates, aliases, libs, escaped);
                }
                scan_block(body, candidates, aliases, libs, escaped);
            }
            StmtKind::Return { values } => {
                for value in values {
                    scan_expr(value, candidates, aliases, libs, escaped);
                }
            }
            _ => {}
        }
    }
}

/// Scan the contents of a table constructor without treating the constructor
/// itself as an escaping value.
fn scan_constructor(
    entries: &[TableEntry],
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    for entry in entries {
        match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                scan_expr(value, candidates, aliases, libs, escaped)
            }
            TableEntry::Indexed { key, value } => {
                scan_expr(key, candidates, aliases, libs, escaped);
                scan_expr(value, candidates, aliases, libs, escaped);
            }
        }
    }
}

/// The parts of a modelled metatable that can still escape. An inline
/// prototype is an ordinary constructor; a prototype variable is only read
/// through `__index`, which the forward walk follows.
fn scan_metatable(
    meta: &Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    if let Some(Expr::Table(entries)) = metatable_index(meta) {
        scan_constructor(entries, candidates, aliases, libs, escaped);
    }
}

/// An expression statement that installs a modelled `__index` on a tracked
/// table does not hand that table out. Every other expression is scanned
/// normally, so a nested `setmetatable` call still escapes its receiver.
fn scan_statement_expr(
    expr: &Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    if libs.pristine {
        if let Expr::Call { func, args } = expr {
            if is_setmetatable(func) {
                if let [receiver, meta, ..] = args.as_slice() {
                    let receiver_tracked = match receiver {
                        Expr::Var(var) => {
                            candidates.contains_key(var) || aliases.root(*var).is_some()
                        }
                        _ => false,
                    };
                    if receiver_tracked && modelled_metatable(meta) {
                        scan_metatable(meta, candidates, aliases, libs, escaped);
                        return;
                    }
                }
            }
            // A modelled in-place table.move writes only literal integers;
            // it does not hand the tracked table out.
            if is_table_move(func, libs) && table_move_target(expr, libs).is_some() {
                return;
            }
            // table.insert and table.remove mutate their receiver in place.
            // Their other arguments are still ordinary values: a tracked table
            // passed there is escaping into this one and must be marked.
            if is_table_insert(func, libs) || is_table_remove(func, libs) {
                if let Some(Expr::Var(_)) = args.first() {
                    for arg in args.iter().skip(1) {
                        scan_expr(arg, candidates, aliases, libs, escaped);
                    }
                    return;
                }
            }
            // A default-comparator table.sort reorders the array part only. A
            // custom comparator is left to the ordinary escape rule, because
            // the comparator could capture the table and observe the order.
            // An explicit nil comparator is the default comparator.
            if is_table_sort(func, libs) {
                match args.as_slice() {
                    [Expr::Var(_)] => return,
                    [Expr::Var(_), Expr::Const(Literal::Nil)] => return,
                    _ => {}
                }
            }
            // rawset writes a literal key on its receiver in place. The key and
            // value are still ordinary values and must be scanned.
            if is_raw_global(func, libs, "rawset") {
                if let [Expr::Var(_), ..] = args.as_slice() {
                    for arg in args.iter().skip(1) {
                        scan_expr(arg, candidates, aliases, libs, escaped);
                    }
                    return;
                }
            }
        }
    }
    scan_expr(expr, candidates, aliases, libs, escaped);
}

fn scan_expr(
    expr: &Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    escaped: &mut BTreeSet<VarId>,
) {
    match expr {
        Expr::Var(var) => {
            if candidates.contains_key(var) {
                escaped.insert(*var);
            } else if let Some(root) = aliases.root(*var) {
                escaped.insert(root);
            }
        }
        Expr::Index(obj, key) => {
            match obj.as_ref() {
                Expr::Var(var)
                    if candidates.contains_key(var) || aliases.root(*var).is_some() => {}
                other => scan_expr(other, candidates, aliases, libs, escaped),
            }
            scan_expr(key, candidates, aliases, libs, escaped);
        }
        Expr::FastPow { base, .. } => scan_expr(base, candidates, aliases, libs, escaped),
        Expr::Unary { op: baka_parser::UnOp::Len, operand } => {
            if !matches!(operand.as_ref(), Expr::Var(var) if candidates.contains_key(var) || aliases.root(*var).is_some()) {
                scan_expr(operand, candidates, aliases, libs, escaped);
            }
        }
        Expr::Call { func, args } => {
            let reads_only = libs.pristine
                && libs
                    .path_of(func)
                    .map(|path| LibraryKnowledge::call_reads_only(&path))
                    .unwrap_or(false);
            if !reads_only {
                scan_expr(func, candidates, aliases, libs, escaped);
            }
            for arg in args {
                // A table handed to a member that cannot mutate or retain it
                // stays a read; any other call is an escape.
                if reads_only && is_tracked(arg, candidates, aliases) {
                    continue;
                }
                scan_expr(arg, candidates, aliases, libs, escaped);
            }
        }
        Expr::MethodCall { obj, method, args } => {
            scan_expr(obj, candidates, aliases, libs, escaped);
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
            for arg in args {
                if reads_only && is_tracked(arg, candidates, aliases) {
                    continue;
                }
                scan_expr(arg, candidates, aliases, libs, escaped);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        scan_expr(value, candidates, aliases, libs, escaped)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, candidates, aliases, libs, escaped);
                        scan_expr(value, candidates, aliases, libs, escaped);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, candidates, aliases, libs, escaped);
            scan_expr(rhs, candidates, aliases, libs, escaped);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, candidates, aliases, libs, escaped),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            scan_expr(inner, candidates, aliases, libs, escaped)
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            scan_expr(cond, candidates, aliases, libs, escaped);
            scan_expr(then_body, candidates, aliases, libs, escaped);
            scan_expr(else_body, candidates, aliases, libs, escaped);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    scan_expr(inner, candidates, aliases, libs, escaped);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

fn is_tracked(
    expr: &Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
) -> bool {
    match expr {
        Expr::Var(var) => candidates.contains_key(var) || aliases.root(*var).is_some(),
        _ => false,
    }
}

fn fold_block(
    block: &mut Block,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    prototypes: &BTreeSet<VarId>,
    env: &mut BTreeMap<VarId, TableState>,
    stats: &mut TableFlowStats,
) {
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Local { vars, values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, aliases, libs, env, stats);
                }
                for (index, var) in vars.iter().enumerate() {
                    if !candidates.contains_key(var) {
                        continue;
                    }
                    let Some(value) = values.get(index) else {
                        continue;
                    };
                    if let Some(entries) = table_entries(value) {
                        if let Some(table) = flow_table(entries, 0) {
                            env.insert(*var, plain(table));
                        }
                        continue;
                    }
                    // `local t = setmetatable(<constructor>, meta)` defines
                    // the table through the call; the construction itself is
                    // the receiver constructor plus a modelled prototype.
                    if !libs.pristine {
                        continue;
                    }
                    let Some((entries, meta)) = setmetatable_table(value) else {
                        continue;
                    };
                    let Some(entries) = flow_table(entries, 0) else {
                        continue;
                    };
                    let Some(prototype) = metatable_index(meta).and_then(prototype_of) else {
                        continue;
                    };
                    env.insert(*var, TableState { entries, prototype: Some(prototype) });
                }
            }
            StmtKind::Assign { targets, values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, aliases, libs, env, stats);
                }
                for target in targets.iter_mut() {
                    if let Place::Index { obj, key } = target {
                        fold_expr_at(
                            obj,
                            candidates,
                            aliases,
                            libs,
                            env,
                            stats,
                            ReadMode::Receiver,
                        );
                        fold_expr(key, candidates, aliases, libs, env, stats);
                    }
                }
                apply_writes(targets, values, aliases, libs, env, stats);
            }
            StmtKind::Expr(expr) => {
                fold_statement_expr(expr, candidates, aliases, libs, env, stats);
                // A statement `setmetatable(t, meta)` installs the prototype
                // on t itself; the call also returns t, but that result is
                // discarded here.
                apply_setmetatable(expr, aliases, libs, env);
                apply_table_move(expr, aliases, libs, env);
                apply_table_insert(expr, aliases, libs, env);
                apply_table_remove(expr, aliases, libs, env);
                apply_table_sort(expr, aliases, libs, env);
                apply_rawset(expr, aliases, libs, env);
            }
            StmtKind::Do(inner) => {
                fold_block(inner, candidates, aliases, libs, prototypes, env, stats)
            }
            StmtKind::If { branches, else_block } => {
                let incoming = env.clone();
                let mut states: Vec<BTreeMap<VarId, TableState>> = Vec::new();
                for (cond, body) in branches.iter_mut() {
                    fold_expr(cond, candidates, aliases, libs, env, stats);
                    let mut branch_env = env.clone();
                    fold_block(
                        body,
                        candidates,
                        aliases,
                        libs,
                        prototypes,
                        &mut branch_env,
                        stats,
                    );
                    if !terminates(body) {
                        states.push(branch_env);
                    }
                }
                match else_block {
                    Some(body) => {
                        let mut branch_env = env.clone();
                        fold_block(
                            body,
                            candidates,
                            aliases,
                            libs,
                            prototypes,
                            &mut branch_env,
                            stats,
                        );
                        if !terminates(body) {
                            states.push(branch_env);
                        }
                    }
                    None => states.push(incoming),
                }
                if let Some(joined) = join(states) {
                    *env = joined;
                }
            }
            StmtKind::While { cond, body } => {
                // The condition is evaluated at the top of every iteration,
                // including after the body wrote to a tracked table. Drop those
                // bindings before folding the condition; loop_body removes them
                // again for the body itself.
                for var in written_tables(body, aliases, libs) {
                    env.remove(&var);
                }
                fold_expr(cond, candidates, aliases, libs, env, stats);
                loop_body(body, candidates, aliases, libs, prototypes, env, stats);
            }
            StmtKind::Repeat { body, cond } => {
                loop_body(body, candidates, aliases, libs, prototypes, env, stats);
                fold_expr(cond, candidates, aliases, libs, env, stats);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                fold_expr(start, candidates, aliases, libs, env, stats);
                fold_expr(limit, candidates, aliases, libs, env, stats);
                if let Some(step) = step {
                    fold_expr(step, candidates, aliases, libs, env, stats);
                }
                loop_body(body, candidates, aliases, libs, prototypes, env, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expr in exprs.iter_mut() {
                    fold_expr(expr, candidates, aliases, libs, env, stats);
                }
                loop_body(body, candidates, aliases, libs, prototypes, env, stats);
            }
            StmtKind::Return { values } => {
                for value in values.iter_mut() {
                    fold_expr(value, candidates, aliases, libs, env, stats);
                }
            }
            StmtKind::Label(_) => {
                // Control can arrive from any goto, so a binding proven by the
                // forward walk may not hold on this path: a backward goto
                // re-enters before a loop's first store and the old length is
                // no longer the table's length. A forward goto can skip the
                // store entirely. Drop every flow-sensitive binding at the
                // label, exactly as constant propagation does.
                env.clear();
            }
            _ => {}
        }
        sanitize_prototypes(env, prototypes);
    }
}

/// Install the prototype of a statement `setmetatable(t, meta)` on the
/// tracked table `t`. A metatable the pass cannot model can add
/// `__newindex` or a function `__index`, so the binding is dropped instead
/// of keeping its raw contents.
fn apply_setmetatable(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    if !libs.pristine {
        return;
    }
    let Expr::Call { func, args } = expr else {
        return;
    };
    if !is_setmetatable(func) {
        return;
    }
    let [receiver, meta, ..] = args.as_slice() else {
        return;
    };
    let prototype = match meta {
        // An empty metatable has no metamethods, so it reads as no prototype.
        Expr::Table(entries) if entries.is_empty() => None,
        // `setmetatable(t, nil)` removes the metatable from Lua 5.2 on but
        // raises in 5.1; the dialect-neutral parser cannot tell them apart,
        // so the binding is dropped rather than assuming either behaviour.
        _ => match metatable_index(meta).and_then(prototype_of) {
            Some(prototype) => Some(prototype),
            None => {
                abandon_receiver(receiver, aliases, libs, env);
                return;
            }
        },
    };
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    state.prototype = prototype;
}

/// Apply a modelled statement `table.move(t, from, to, target)` to the
/// tracked contents of `t`. Lua copies the source range as if into a temporary,
/// so overlapping moves must read from a snapshot. A call that matches the
/// modelled shape but cannot be applied (a span too large for the tracking
/// model) drops the binding, because keeping its stale contents would fold a
/// wrong value later.
fn apply_table_move(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Some((receiver, from, to, target)) = table_move_target(expr, libs) else {
        return;
    };
    let (entries, has_prototype) = {
        let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
            abandon_receiver(receiver, aliases, libs, env);
            return;
        };
        (state.entries.clone(), state.prototype.is_some())
    };
    let span = match to.checked_sub(from).and_then(|distance| distance.checked_add(1)) {
        Some(span) if span <= 0 => return,
        Some(span) if span <= MAX_MOVE => span,
        Some(_) => {
            abandon_receiver(receiver, aliases, libs, env);
            return;
        }
        None => {
            abandon_receiver(receiver, aliases, libs, env);
            return;
        }
    };
    // `table.move` reads its source through `__index`, so a source cell the
    // raw table lacks can be supplied by the modelled prototype. The pair
    // list cannot express that read against the raw destination, so the
    // binding is dropped instead of copying a nil.
    if has_prototype {
        for offset in 0..span {
            let Some(index) = from.checked_add(offset) else {
                abandon_receiver(receiver, aliases, libs, env);
                return;
            };
            if !entries.contains_key(&Key::Int(index)) {
                abandon_receiver(receiver, aliases, libs, env);
                return;
            }
        }
    }
    // An outer None removes a key; a value is copied from the snapshot, so an
    // overlapping move never reads a cell it already overwrote.
    let mut moved: Vec<(Key, Option<FlowValue>)> = Vec::with_capacity(span as usize);
    for offset in 0..span {
        let (Some(source), Some(destination)) =
            (from.checked_add(offset), target.checked_add(offset))
        else {
            abandon_receiver(receiver, aliases, libs, env);
            return;
        };
        let value = match entries.get(&Key::Int(source)) {
            Some(FlowValue::Literal(Literal::Nil)) | None => None,
            Some(value) => Some(value.clone()),
        };
        moved.push((Key::Int(destination), value));
    }
    // A moved nested table is the same object at its source and destination.
    // The tree model cannot share a state between two cells, so keeping it
    // would let a write through either name leave the other stale.
    if moved
        .iter()
        .any(|(_, value)| matches!(value, Some(FlowValue::Table(_))))
    {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    }
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    for (key, value) in moved {
        match value {
            Some(value) => {
                state.entries.insert(key, value);
            }
            None => {
                state.entries.remove(&key);
            }
        }
    }
}

/// The tracked table a receiver expression names. A bare local names the root
/// binding; an index chain walks modelled nested tables. A path through an
/// unknown, absent or non-table cell names no modelled table.
fn table_state_mut<'a>(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &'a mut BTreeMap<VarId, TableState>,
) -> Option<&'a mut TableState> {
    // Collect the key chain from the inside out, then walk it downward once.
    let mut keys = Vec::new();
    let mut current = peel(expr);
    loop {
        match current {
            Expr::Var(var) => {
                let state = env.get_mut(&aliases.canonical(*var))?;
                return descend_keys(state, &keys);
            }
            Expr::Index(obj, key) => {
                keys.push(normalize_key(&resolve_literal(key, libs)?)?);
                current = peel(obj);
            }
            _ => return None,
        }
    }
}

/// A type assertion or a truncating wrapper names the same value as its inner
/// expression: only the value position changes, never identity.
fn peel(expr: &Expr) -> &Expr {
    match expr {
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => peel(inner),
        _ => expr,
    }
}

/// Whether every key from the root of `expr` resolves to a literal key. A
/// computed key can name a cell the model tracks, so a mutation that cannot be
/// placed through it must drop the whole binding.
fn literal_path(expr: &Expr, libs: &LibraryKnowledge) -> bool {
    match peel(expr) {
        Expr::Var(_) => true,
        Expr::Index(obj, key) => {
            literal_path(obj, libs)
                && resolve_literal(key, libs)
                    .and_then(|literal| normalize_key(&literal))
                    .is_some()
        }
        _ => false,
    }
}

/// Follow a key chain collected from the outermost key last. Recursion keeps
/// the borrow chain anchored to the root map.
fn descend_keys<'a>(state: &'a mut TableState, keys: &[Key]) -> Option<&'a mut TableState> {
    match keys.split_last() {
        None => Some(state),
        Some((key, rest)) => match state.entries.get_mut(key)? {
            FlowValue::Table(next) => descend_keys(next, rest),
            _ => None,
        },
    }
}

/// The root local of an index chain, if it starts at one.
fn index_root(expr: &Expr) -> Option<VarId> {
    match peel(expr) {
        Expr::Var(var) => Some(*var),
        Expr::Index(obj, _) => index_root(obj),
        _ => None,
    }
}

/// Mark the cell a store or a handed-out value changes as unknown. A missing
/// first-level key filled by a prototype drops the whole binding instead: the
/// proof lives in another tracked table that this write could mutate.
fn taint_index(
    obj: &Expr,
    key: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Some(key) = resolve_literal(key, libs).and_then(|literal| normalize_key(&literal)) else {
        return;
    };
    if let Expr::Var(var) = obj {
        let root = aliases.canonical(*var);
        let filled_by_prototype = match env.get(&root) {
            Some(state) => !state.entries.contains_key(&key) && state.prototype.is_some(),
            None => return,
        };
        if filled_by_prototype {
            env.remove(&root);
            return;
        }
        if let Some(state) = env.get_mut(&root) {
            state.entries.insert(key, FlowValue::Unknown);
        }
        return;
    }
    let Some(parent) = table_state_mut(obj, aliases, libs, env) else {
        return;
    };
    parent.entries.insert(key, FlowValue::Unknown);
}

/// Make every nested table in the first level of a modelled table unknown.
/// A read with a key the model cannot name may select any of those cells, and
/// the selected table would be handed out by identity.
fn taint_nested_cells(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Some(state) = table_state_mut(expr, aliases, libs, env) else {
        return;
    };
    for value in state.entries.values_mut() {
        if matches!(value, FlowValue::Table(_)) {
            *value = FlowValue::Unknown;
        }
    }
}

/// Mark every first-level cell of a table unknown. Used when a computed
/// `rawget` key could hand any cell out by value.
fn taint_table(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    match expr {
        Expr::Var(var) => {
            let root = aliases.canonical(*var);
            if let Some(state) = env.get_mut(&root) {
                for value in state.entries.values_mut() {
                    *value = FlowValue::Unknown;
                }
            }
        }
        Expr::Index(obj, key) => taint_index(obj, key, aliases, libs, env),
        _ => {}
    }
}

/// Drop or taint whatever a mutation receiver names when the mutation cannot
/// be applied to the model. A stale model would fold a wrong cell later.
fn abandon_receiver(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    match peel(expr) {
        Expr::Var(var) => {
            env.remove(&aliases.canonical(*var));
        }
        Expr::Index(obj, key) => {
            // A computed key anywhere on the path can name a modelled cell,
            // so only dropping the root is provably stale-free.
            if !literal_path(expr, libs) {
                if let Some(root) = index_root(expr) {
                    env.remove(&aliases.canonical(root));
                }
                return;
            }
            taint_index(peel(obj), key, aliases, libs, env);
        }
        _ => {}
    }
}

/// The exact array length of a tracked table: every integer key `1..n` is
/// present with a literal non-nil value and no integer key is larger than
/// `n`. Other keys do not affect `#t`; they are left in place by a shift.
fn dense_array_length(entries: &FlowTable) -> Option<i64> {
    let mut max = 0i64;
    for key in entries.keys() {
        if let Key::Int(index) = key {
            if *index > max {
                max = *index;
            }
        }
    }
    // Every index in 1..=max must be a distinct key, so a maximum larger than
    // the entry count cannot be dense. This also bounds the scan: a crafted
    // `t[1e18] = 1` must not spin the engine.
    if max as usize > entries.len() {
        return None;
    }
    for index in 1..=max {
        match entries.get(&Key::Int(index)) {
            Some(FlowValue::Literal(Literal::Nil)) | Some(FlowValue::Unknown) | None => {
                return None;
            }
            // A nested table is a present, non-nil value and counts toward
            // the border even though concat cannot spell it.
            Some(_) => {}
        }
    }
    Some(max)
}

/// Apply a modelled statement `table.insert(t, value)` or
/// `table.insert(t, position, value)` to the tracked contents of `t`. A
/// value that is not provably literal leaves its cell unknown; the shift
/// still moves the cells around it. A shape the pass cannot prove (a hole, an
/// unknown cell in the array part, an out-of-range position) drops the
/// binding.
fn apply_table_insert(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Expr::Call { func, args } = expr else {
        return;
    };
    if !is_table_insert(func, libs) {
        return;
    }
    let Some(receiver) = args.first() else {
        return;
    };
    let Some(n) = table_state_mut(receiver, aliases, libs, env)
        .and_then(|state| dense_array_length(&state.entries))
    else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    let (position, value) = match args.as_slice() {
        [_, value] => (n + 1, value),
        [_, position, value] => {
            let Some(position) = literal_int(position) else {
                abandon_receiver(receiver, aliases, libs, env);
                return;
            };
            (position, value)
        }
        _ => return,
    };
    if position < 1 || position > n + 1 {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    }
    let value = flow_value(value, 0);
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        return;
    };
    for index in (position..=n).rev() {
        if let Some(value) = state.entries.get(&Key::Int(index)).cloned() {
            state.entries.insert(Key::Int(index + 1), value);
        }
    }
    state.entries.insert(Key::Int(position), value);
}

/// Apply a modelled statement `table.remove(t)` or `table.remove(t, position)`
/// to the tracked contents of `t` and drop the vacated last cell. The removed
/// value is only discarded when the call is a statement; a value use escapes
/// the table during the scan and is never tracked here.
fn apply_table_remove(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Expr::Call { func, args } = expr else {
        return;
    };
    if !is_table_remove(func, libs) {
        return;
    }
    let Some(receiver) = args.first() else {
        return;
    };
    let Some(n) = table_state_mut(receiver, aliases, libs, env)
        .and_then(|state| dense_array_length(&state.entries))
    else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    // An explicit nil position means the default, and every argument after
    // the position is ignored, exactly like the reference functions.
    let position = match args.get(1) {
        None | Some(Expr::Const(Literal::Nil)) => n,
        Some(position) => {
            let Some(position) = literal_int(position) else {
                abandon_receiver(receiver, aliases, libs, env);
                return;
            };
            position
        }
    };
    if n == 0 {
        // The default position of an empty array is 0. Lua reads and clears
        // key 0 there; Luau returns before any store. An explicit position 0
        // is the same Lua case and out of range in Luau.
        if !libs.luau && position == 0 {
            if let Some(state) = table_state_mut(receiver, aliases, libs, env) {
                state.entries.remove(&Key::Int(0));
            }
        }
        return;
    }
    if position < 1 || position > n {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    }
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        return;
    };
    for index in position..n {
        match state.entries.get(&Key::Int(index + 1)).cloned() {
            Some(value) => {
                state.entries.insert(Key::Int(index), value);
            }
            None => {
                state.entries.remove(&Key::Int(index));
            }
        }
    }
    state.entries.remove(&Key::Int(n));
}

/// Apply a modelled statement `table.sort(t)` to the tracked contents of
/// `t`. The default comparator is Lua's numeric or bytewise string order, so
/// a homogeneous array of literal numbers or strings has one sorted spelling.
/// A custom comparator, a mixed or non-orderable array and a NaN drop the
/// binding: keeping the old order would fold a wrong cell.
fn sorted_literal_array(mut values: Vec<Literal>) -> Option<Vec<Literal>> {
    if values.iter().all(|v| matches!(v, Literal::Int(_))) {
        values.sort_by_key(|v| match v {
            Literal::Int(value) => *value,
            _ => 0,
        });
        return Some(values);
    }
    if values
        .iter()
        .all(|v| matches!(v, Literal::Num(n) if !n.is_nan()))
    {
        // Lua comparison treats -0.0 and 0.0 as equal, so their relative order
        // after a sort is unspecified. Two bit-different values could end up in
        // either cell; refuse rather than pick one.
        let negative_zero = values
            .iter()
            .any(|v| matches!(v, Literal::Num(n) if *n == 0.0 && n.is_sign_negative()));
        let positive_zero = values
            .iter()
            .any(|v| matches!(v, Literal::Num(n) if *n == 0.0 && n.is_sign_positive()));
        if negative_zero && positive_zero {
            return None;
        }
        values.sort_by(|a, b| match (a, b) {
            (Literal::Num(a), Literal::Num(b)) => a.total_cmp(b),
            _ => std::cmp::Ordering::Equal,
        });
        return Some(values);
    }
    if values.iter().all(|v| matches!(v, Literal::Str(_))) {
        values.sort_by(|a, b| match (a, b) {
            (Literal::Str(a), Literal::Str(b)) => a.cmp(b),
            _ => std::cmp::Ordering::Equal,
        });
        return Some(values);
    }
    None
}

fn apply_table_sort(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Expr::Call { func, args } = expr else {
        return;
    };
    if !is_table_sort(func, libs) {
        return;
    }
    let receiver = match args.as_slice() {
        [receiver] => receiver,
        [receiver, Expr::Const(Literal::Nil)] => receiver,
        _ => return,
    };
    let Some(values) = table_state_mut(receiver, aliases, libs, env)
        .and_then(|state| clean_array(&state.entries))
    else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    let Some(ordered) = sorted_literal_array(values) else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        return;
    };
    for (index, value) in ordered.into_iter().enumerate() {
        state
            .entries
            .insert(Key::Int(index as i64 + 1), FlowValue::Literal(value));
    }
}

/// Apply a statement `rawset(t, key, value)` to the tracked contents of
/// `t`. The key must be provably literal; a computed key drops the binding,
/// exactly like a computed-key store. A nil value removes the key, and an
/// unknown value leaves only its own cell unknown.
fn apply_rawset(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Expr::Call { func, args } = expr else {
        return;
    };
    if !is_raw_global(func, libs, "rawset") {
        return;
    }
    let [receiver, key, value, ..] = args.as_slice() else {
        return;
    };
    let Some(key) = resolve_literal(key, libs).and_then(|literal| normalize_key(&literal)) else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    let value = flow_value(value, 0);
    let Some(state) = table_state_mut(receiver, aliases, libs, env) else {
        abandon_receiver(receiver, aliases, libs, env);
        return;
    };
    if matches!(value, FlowValue::Literal(Literal::Nil)) {
        state.entries.remove(&key);
    } else {
        state.entries.insert(key, value);
    }
}

fn apply_writes(
    targets: &[Place],
    values: &[Expr],
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
    _stats: &mut TableFlowStats,
) {
    let mut seen: BTreeSet<(VarId, Vec<Key>)> = BTreeSet::new();
    let mut poisoned: BTreeSet<VarId> = BTreeSet::new();
    // Every target prefix is evaluated before the first store. When one target
    // path is a strict prefix of another, the later store can replace the
    // table the other target wrote through, and the model would attribute the
    // write to the new table. Drop that root instead.
    let mut literal_paths: Vec<(VarId, Vec<Key>)> = Vec::new();
    for target in targets {
        if let Place::Index { obj, key } = target {
            let Some((root, mut path)) = place_path(obj, libs) else {
                continue;
            };
            let Some(key) = resolve_literal(key, libs).and_then(|literal| normalize_key(&literal))
            else {
                continue;
            };
            path.push(key);
            literal_paths.push((aliases.canonical(root), path));
        }
    }
    for (index, (left_root, left)) in literal_paths.iter().enumerate() {
        for (right_root, right) in literal_paths.iter().skip(index + 1) {
            if left_root != right_root {
                continue;
            }
            let left_prefix = left.len() < right.len() && right.starts_with(left);
            let right_prefix = right.len() < left.len() && left.starts_with(right);
            if left_prefix || right_prefix {
                env.remove(left_root);
                poisoned.insert(*left_root);
            }
        }
    }
    for (index, target) in targets.iter().enumerate() {
        match target {
            Place::Var(var) => {
                env.remove(&aliases.canonical(*var));
            }
            Place::Global(_) => {}
            Place::Index { obj, key } => {
                let Some((raw_root, mut path)) = place_path(obj, libs) else {
                    // A computed key in the receiver chain can reach any cell.
                    if let Some(root) = index_root(obj) {
                        env.remove(&aliases.canonical(root));
                    }
                    continue;
                };
                let root = aliases.canonical(raw_root);
                if poisoned.contains(&root) {
                    continue;
                }
                let Some(key) = resolve_literal(key, libs).and_then(|literal| normalize_key(&literal)) else {
                    env.remove(&root);
                    poisoned.insert(root);
                    continue;
                };
                path.push(key.clone());
                if !seen.insert((root, path.clone())) {
                    env.remove(&root);
                    poisoned.insert(root);
                    continue;
                }
                // A value that is not provably literal makes this one key
                // unknown instead of discarding the whole table. The key stays
                // present, so the model never mistakes it for a hole. A short
                // value list is not provably nil: a truncating call may supply
                // an unknown result.
                let value = match assigned_value(values, targets.len(), index) {
                    Some(expr) => flow_value(expr, 0),
                    None => FlowValue::Unknown,
                };
                let Some(state) = walk_path_mut(env, root, &path[..path.len() - 1]) else {
                    // The write lands in a cell this pass does not model: an
                    // absent key could be filled by a prototype, and a store
                    // into the wrong table would leave the real one stale.
                    env.remove(&root);
                    continue;
                };
                // Storing nil removes the key in Lua; the prototype is
                // consulted again for it.
                if matches!(value, FlowValue::Literal(Literal::Nil)) {
                    state.entries.remove(&key);
                } else {
                    state.entries.insert(key, value);
                }
            }
        }
    }
}

/// The root local and literal keys from it to `expr`, when the expression is
/// an index chain.
fn place_path(expr: &Expr, libs: &LibraryKnowledge) -> Option<(VarId, Vec<Key>)> {
    match peel(expr) {
        Expr::Var(var) => Some((*var, Vec::new())),
        Expr::Index(obj, key) => {
            let (root, mut path) = place_path(obj, libs)?;
            path.push(normalize_key(&resolve_literal(key, libs)?)?);
            Some((root, path))
        }
        _ => None,
    }
}

/// Walk a literal key path from a root binding. Every intermediate cell must be
/// a modelled table.
fn walk_path_mut<'a>(
    env: &'a mut BTreeMap<VarId, TableState>,
    root: VarId,
    path: &[Key],
) -> Option<&'a mut TableState> {
    descend(env.get_mut(&root)?, path)
}

/// Follow a key path down modelled nested tables. Recursion keeps every borrow
/// anchored to the root, which an in-loop reassignment could not prove.
fn descend<'a>(state: &'a mut TableState, path: &[Key]) -> Option<&'a mut TableState> {
    match path.split_first() {
        None => Some(state),
        Some((key, rest)) => match state.entries.get_mut(key)? {
            FlowValue::Table(next) => descend(next, rest),
            _ => None,
        },
    }
}

/// The value bound to target `index`. A short value list whose last entry is a
/// call may expand to several results, so only the entries before it are known.
fn assigned_value(values: &[Expr], targets: usize, index: usize) -> Option<&Expr> {
    if index >= values.len() {
        None
    } else if values.len() >= targets || index + 1 < values.len() {
        values.get(index)
    } else {
        None
    }
}

fn loop_body(
    body: &mut Block,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    prototypes: &BTreeSet<VarId>,
    env: &mut BTreeMap<VarId, TableState>,
    stats: &mut TableFlowStats,
) {
    let written = written_tables(body, aliases, libs);
    let mut inner = env.clone();
    for var in &written {
        inner.remove(var);
    }
    fold_block(body, candidates, aliases, libs, prototypes, &mut inner, stats);
    for var in &written {
        env.remove(var);
    }
    // A binding the body invalidated (a table handed out through a prototype,
    // a mutation the model refused) is not trustworthy after the loop either.
    let invalidated: Vec<VarId> = env
        .keys()
        .copied()
        .filter(|var| !inner.contains_key(var))
        .collect();
    for var in invalidated {
        env.remove(&var);
    }
    // A nested table handed out in the body is unknown for every later
    // iteration and after the loop. Values are not adopted: the body may run
    // zero times. Only the unknown fact is monotone and safe to keep.
    for (var, inner_state) in &inner {
        if written.contains(var) {
            continue;
        }
        if let Some(outer) = env.get_mut(var) {
            merge_unknowns(&mut outer.entries, &inner_state.entries);
        }
    }
}

fn merge_unknowns(outer: &mut FlowTable, inner: &FlowTable) {
    for (key, inner_value) in inner {
        match (outer.get_mut(key), inner_value) {
            (Some(outer_value), FlowValue::Unknown) => *outer_value = FlowValue::Unknown,
            (Some(FlowValue::Table(outer_table)), FlowValue::Table(inner_table)) => {
                merge_unknowns(&mut outer_table.entries, &inner_table.entries);
            }
            _ => {}
        }
    }
}

fn written_tables(block: &Block, aliases: &Aliases, libs: &LibraryKnowledge) -> BTreeSet<VarId> {
    let mut out = BTreeSet::new();
    collect_writes(block, aliases, &mut out);
    // Installing or replacing a metatable changes the observable read
    // behaviour of its receiver. table.move, table.insert, table.remove,
    // table.sort and rawset write cells. A loop body that does any of them
    // invalidates the binding after the loop exactly like a store.
    baka_analysis::walk::each_block_expr(block, &mut |expr| {
        let Expr::Call { func, args } = expr else {
            return;
        };
        if is_setmetatable(func)
            || is_table_move(func, libs)
            || is_table_insert(func, libs)
            || is_table_remove(func, libs)
            || is_table_sort(func, libs)
            || is_raw_global(func, libs, "rawset")
        {
            if let Some(var) = args.first().and_then(index_root) {
                out.insert(aliases.canonical(var));
            }
        }
    });
    out
}

fn collect_writes(block: &Block, aliases: &Aliases, out: &mut BTreeSet<VarId>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    match target {
                        Place::Var(var) => {
                            out.insert(aliases.canonical(*var));
                        }
                        Place::Index { obj, .. } => {
                            if let Some(var) = index_root(obj) {
                                out.insert(aliases.canonical(var));
                            }
                        }
                        Place::Global(_) => {}
                    }
                }
            }
            StmtKind::Do(inner) => collect_writes(inner, aliases, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_writes(body, aliases, out);
                }
                if let Some(body) = else_block {
                    collect_writes(body, aliases, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                collect_writes(body, aliases, out)
            }
            StmtKind::NumericFor { body, .. } | StmtKind::GenericFor { body, .. } => {
                collect_writes(body, aliases, out)
            }
            _ => {}
        }
    }
}

fn terminates(block: &Block) -> bool {
    match block.stmts.last().map(|stmt| &stmt.kind) {
        Some(StmtKind::Return { .. } | StmtKind::Break | StmtKind::Continue) => true,
        Some(StmtKind::If { branches, else_block: Some(else_block) }) => {
            branches.iter().all(|(_, body)| terminates(body)) && terminates(else_block)
        }
        _ => false,
    }
}

fn join(states: Vec<BTreeMap<VarId, TableState>>) -> Option<BTreeMap<VarId, TableState>> {
    let mut iter = states.into_iter();
    let mut out = iter.next()?;
    for state in iter {
        out.retain(|var, table| state.get(var) == Some(table));
    }
    Some(out)
}

fn fold_expr(
    expr: &mut Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
    stats: &mut TableFlowStats,
) {
    fold_expr_at(expr, candidates, aliases, libs, env, stats, ReadMode::Value);
}

/// How the value of an expression is used. A receiver is not read; every other
/// position may hold or mutate the value, so a modelled nested table handed out
/// there becomes unknown. A bare literal cell is a value copy and stays folded.
#[derive(Clone, Copy, PartialEq)]
enum ReadMode {
    Value,
    Receiver,
}

/// Fold the reads inside a statement expression. A modelled mutation reads its
/// receiver in place, so the receiver is not a handed-out value.
fn fold_statement_expr(
    expr: &mut Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
    stats: &mut TableFlowStats,
) {
    if libs.pristine {
        if let Expr::Call { func, args } = expr {
            let modelled = is_setmetatable(func)
                || is_table_move(func, libs)
                || is_table_insert(func, libs)
                || is_table_remove(func, libs)
                || is_table_sort(func, libs)
                || is_raw_global(func, libs, "rawset");
            if modelled {
                fold_expr_at(func, candidates, aliases, libs, env, stats, ReadMode::Receiver);
                for (index, arg) in args.iter_mut().enumerate() {
                    let mode = if index == 0 {
                        ReadMode::Receiver
                    } else {
                        ReadMode::Value
                    };
                    fold_expr_at(arg, candidates, aliases, libs, env, stats, mode);
                }
                return;
            }
        }
    }
    fold_expr(expr, candidates, aliases, libs, env, stats);
}

fn fold_expr_at(
    expr: &mut Expr,
    candidates: &BTreeMap<VarId, FlowTable>,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
    stats: &mut TableFlowStats,
    mode: ReadMode,
) {
    if let Expr::Index(obj, key) = expr {
        fold_expr_at(obj, candidates, aliases, libs, env, stats, ReadMode::Receiver);
        fold_expr(key, candidates, aliases, libs, env, stats);
        // A key the model cannot name can select any first-level cell. A nested
        // table there would gain a second owner through this read, so every
        // nested cell becomes unknown. Literal cells are values, not owners,
        // and the siblings that hold one keep folding.
        if resolve_literal(key, libs)
            .and_then(|literal| normalize_key(&literal))
            .is_none()
        {
            taint_nested_cells(obj, aliases, libs, env);
        }
        if mode != ReadMode::Receiver {
            let resolved = resolve_index_value(obj, key, aliases, libs, env);
            match resolved {
                Some(FlowValue::Literal(value)) => {
                    *expr = Expr::Const(value);
                    stats.folded_reads += 1;
                }
                Some(FlowValue::Table(_)) if mode == ReadMode::Value => {
                    taint_index(obj, key, aliases, libs, env);
                }
                Some(FlowValue::Table(_)) | Some(FlowValue::Unknown) | None => {}
            }
        }
        return;
    }
    if let Expr::Unary { op: baka_parser::UnOp::Len, operand } = expr {
        fold_expr_at(operand, candidates, aliases, libs, env, stats, ReadMode::Receiver);
        if let Some(state) = tracked_table(operand, aliases, libs, env) {
            if let Some(n) = dense_array_length(&state.entries) {
                *expr = Expr::int(n);
                stats.folded_reads += 1;
            }
        }
        return;
    }
    if libs.pristine {
        if let Some(text) = fold_concat(expr, aliases, libs, env) {
            *expr = Expr::str(text);
            stats.folded_calls += 1;
            return;
        }
        // rawget and rawlen read a raw, tracked array without consulting the
        // __index prototype. Only a value position is folded: replacing a nil
        // call result in a receiver chain would change the runtime error text.
        if mode != ReadMode::Receiver {
            let value = fold_raw_read(expr, aliases, libs, env);
            let rawget = matches!(
                expr,
                Expr::Call { func, .. } if is_raw_global(&**func, libs, "rawget")
            );
            match value {
                Some(FlowValue::Literal(value)) => {
                    *expr = Expr::Const(value);
                    stats.folded_calls += 1;
                    return;
                }
                Some(FlowValue::Table(_)) => {
                    if mode == ReadMode::Value {
                        rawget_escape(expr, aliases, libs, env);
                    }
                }
                Some(FlowValue::Unknown) => {}
                // A computed key could select any cell, including a table.
                None if rawget && mode == ReadMode::Value => {
                    rawget_escape(expr, aliases, libs, env);
                }
                None => {}
            }
        }
    }
    match expr {
        Expr::Call { func, args } => {
            fold_expr_at(func, candidates, aliases, libs, env, stats, ReadMode::Receiver);
            for arg in args.iter_mut() {
                fold_expr_at(arg, candidates, aliases, libs, env, stats, ReadMode::Value);
            }
            if let Some(path) = libs.path_of(func) {
                materialize_readonly_arguments(&path, args, aliases, env, libs);
            }
            taint_nested_arguments(args, aliases, libs, env);
        }
        Expr::MethodCall { obj, method, args } => {
            fold_expr_at(obj, candidates, aliases, libs, env, stats, ReadMode::Receiver);
            // A method call passes the receiver as `self`. A nested table it
            // names is handed to arbitrary code; a bare local is already an
            // escape in the module scan.
            if !matches!(obj.as_ref(), Expr::Const(Literal::Str(_)))
                && tracked_table(obj, aliases, libs, env).is_some()
            {
                match obj.as_ref() {
                    Expr::Index(inner, key) => {
                        taint_index(inner, key, aliases, libs, env);
                    }
                    Expr::Var(var) => {
                        env.remove(&aliases.canonical(*var));
                    }
                    _ => {}
                }
            }
            for arg in args.iter_mut() {
                fold_expr_at(arg, candidates, aliases, libs, env, stats, ReadMode::Value);
            }
            taint_nested_arguments(args, aliases, libs, env);
            // `("abc"):gsub(".", map)` names the same read-only member as
            // `string.gsub("abc", ".", map)`; the receiver is a literal, so the
            // method has no metamethod or alias to hide behind.
            if matches!(obj.as_ref(), Expr::Const(Literal::Str(_))) {
                if let Ok(name) = std::str::from_utf8(method) {
                    materialize_readonly_arguments(
                        &["string".to_string(), name.to_string()],
                        args,
                        aliases,
                        env,
                        libs,
                    );
                }
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        fold_expr(value, candidates, aliases, libs, env, stats)
                    }
                    TableEntry::Indexed { key, value } => {
                        fold_expr(key, candidates, aliases, libs, env, stats);
                        fold_expr(value, candidates, aliases, libs, env, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            fold_expr(lhs, candidates, aliases, libs, env, stats);
            fold_expr(rhs, candidates, aliases, libs, env, stats);
        }
        Expr::FastPow { base, .. } => fold_expr(base, candidates, aliases, libs, env, stats),
        Expr::Unary { operand, .. } => fold_expr(operand, candidates, aliases, libs, env, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            fold_expr_at(inner, candidates, aliases, libs, env, stats, mode)
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            fold_expr(cond, candidates, aliases, libs, env, stats);
            fold_expr_at(then_body, candidates, aliases, libs, env, stats, mode);
            fold_expr_at(else_body, candidates, aliases, libs, env, stats, mode);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    fold_expr(inner, candidates, aliases, libs, env, stats);
                }
            }
        }
        _ => {}
    }
}

/// A bare tracked table handed to a read-only member may have its elements
/// exposed by the result (`table.unpack`). Only a nested table can gain a
/// second owner that way: a literal cell handed out is a value copy, but the
/// inner table can be mutated behind this model. So when the table holds a
/// nested table every first-level cell becomes unknown, while a literal-only
/// table keeps folding. A member that returns the table itself (`select`) or
/// stores it in a fresh table (`table.pack`, `table.create`) is not a read:
/// the escape scan drops the whole binding.
fn taint_nested_arguments(
    args: &[Expr],
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    for arg in args {
        let Expr::Var(var) = arg else {
            continue;
        };
        let nested = env
            .get(&aliases.canonical(*var))
            .map(|state| {
                state
                    .entries
                    .values()
                    .any(|value| matches!(value, FlowValue::Table(_)))
            })
            .unwrap_or(false);
        if nested {
            taint_table(arg, aliases, libs, env);
        }
    }
}

/// Mark the source of a `rawget` whose result is a table handed out by value.
fn rawget_escape(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) {
    let Expr::Call { args, .. } = expr else {
        return;
    };
    let Some(receiver) = args.first() else {
        return;
    };
    match args.as_slice() {
        [_, key] => {
            if resolve_literal(key, libs).is_some() {
                let receiver = receiver.clone();
                let key = key.clone();
                taint_index(&receiver, &key, aliases, libs, env);
            } else {
                taint_table(receiver, aliases, libs, env);
            }
        }
        _ => taint_table(receiver, aliases, libs, env),
    }
}

/// Replace a proven fully-literal table argument with its constructor. The
/// callee is a standard-library member that cannot mutate or retain the table,
/// so it observes the same contents; the call evaluator then treats the call as
/// a pure library call over literal arguments.
fn materialize_readonly_arguments(
    path: &[String],
    args: &mut [Expr],
    aliases: &Aliases,
    env: &BTreeMap<VarId, TableState>,
    libs: &LibraryKnowledge,
) {
    // A call whose member was replaced by the program may keep or mutate the
    // table and could observe the identity of the copy. Only the pristine,
    // deterministic member is a pure read of its arguments.
    //
    // A member that allocates a fresh table on every call is not a pure read:
    // it may store the argument inside its result, so replacing a named table
    // with a constructor would make the result hold a copy instead of the
    // caller's object. That member only folds a constructor written at the call
    // site, decided by the call evaluator on the original expression list.
    if !libs.pristine
        || !LibraryKnowledge::call_is_foldable(path)
        || LibraryKnowledge::returns_fresh_table(path)
    {
        return;
    }
    for arg in args.iter_mut() {
        let Expr::Var(v) = arg else {
            continue;
        };
        let Some(state) = env.get(&aliases.canonical(*v)) else {
            continue;
        };
        // A prototype is observable through a library argument; materialising
        // the raw constructor would lose it.
        if state.prototype.is_some() {
            continue;
        }
        let Some(entries) = literal_constructor(&state.entries) else {
            continue;
        };
        *arg = Expr::Table(entries);
    }
}

fn literal_constructor(table: &FlowTable) -> Option<Vec<TableEntry>> {
    let mut entries = Vec::with_capacity(table.len());
    for (key, value) in table {
        // A nested table is passed by identity. Replacing the named argument
        // with a constructor would hand the callee a fresh copy of it, so only
        // primitive contents are materialised.
        let value = match value {
            FlowValue::Literal(literal) => Expr::Const(literal.clone()),
            FlowValue::Table(_) | FlowValue::Unknown => return None,
        };
        match key {
            Key::Int(index) => entries.push(TableEntry::Indexed {
                key: Expr::int(*index),
                value,
            }),
            Key::Str(name) => entries.push(TableEntry::Named {
                name: name.clone(),
                value,
            }),
            Key::Bool(flag) => entries.push(TableEntry::Indexed {
                key: Expr::Const(Literal::Bool(*flag)),
                value,
            }),
        }
    }
    Some(entries)
}

/// The modelled table an expression names. A bare local names its binding; an
/// index reads a nested modelled table through its raw cell only.
///
/// A table reached through an `__index` prototype is deliberately not named:
/// it belongs to another binding, so writing through this path would mutate a
/// table the model tracks under a different name.
fn tracked_table<'a>(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &'a BTreeMap<VarId, TableState>,
) -> Option<&'a TableState> {
    match expr {
        Expr::Var(var) => env.get(&aliases.canonical(*var)),
        Expr::Index(obj, key) => {
            let state = tracked_table(obj, aliases, libs, env)?;
            let key = normalize_key(&resolve_literal(key, libs)?)?;
            match state.entries.get(&key) {
                Some(FlowValue::Table(next)) => Some(next),
                _ => None,
            }
        }
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            tracked_table(inner, aliases, libs, env)
        }
        _ => None,
    }
}

/// The value of one tracked cell. Reads through a modelled prototype only when
/// the raw cell is absent, exactly like the reference runtime.
///
/// A table supplied by another binding's prototype is not returned: the alias
/// could mutate it behind that binding's back. The owner is recorded in
/// `poison` and dropped by the caller, which refuses every later read through
/// it. An inline prototype is anonymous, so a table there stays unknown.
fn resolve_index_value(
    obj: &Expr,
    key: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &mut BTreeMap<VarId, TableState>,
) -> Option<FlowValue> {
    let state = tracked_table(obj, aliases, libs, env)?;
    let key = normalize_key(&resolve_literal(key, libs)?)?;
    let mut poison = None;
    let value = read_cell(state, &key, aliases, env, 0, &mut poison);
    if let Some(var) = poison {
        env.remove(&var);
    }
    value
}

/// Read a raw key, following the modelled `__index` chain when the raw table
/// has no value. A nested table reached through a prototype is not modelled:
/// the proof would sit in another binding that the read does not name. An
/// explicit nil is an absent key, so the prototype is consulted for it too.
fn read_cell(
    state: &TableState,
    key: &Key,
    aliases: &Aliases,
    env: &BTreeMap<VarId, TableState>,
    depth: u8,
    poison: &mut Option<VarId>,
) -> Option<FlowValue> {
    if depth > MAX_PROTOTYPE_DEPTH {
        return None;
    }
    if let Some(value) = state.entries.get(key) {
        if !matches!(value, FlowValue::Literal(Literal::Nil)) {
            return Some(value.clone());
        }
    }
    match &state.prototype {
        None => Some(FlowValue::Literal(Literal::Nil)),
        Some(Prototype::Inline(proto)) => Some(match proto.entries.get(key) {
            Some(FlowValue::Literal(value)) if !matches!(value, Literal::Nil) => {
                FlowValue::Literal(value.clone())
            }
            Some(FlowValue::Table(_)) | Some(FlowValue::Unknown) => FlowValue::Unknown,
            Some(FlowValue::Literal(_)) | None => FlowValue::Literal(Literal::Nil),
        }),
        Some(Prototype::Variable(source)) => {
            let next = aliases.canonical(*source);
            let next_state = env.get(&next)?;
            let value = read_cell(next_state, key, aliases, env, depth + 1, &mut *poison)?;
            if matches!(value, FlowValue::Table(_)) {
                // The cell belongs to the prototype binding. Handing the
                // table out would create a second owner that the model cannot
                // see, so drop the owner and refuse the read.
                *poison = Some(next);
                return Some(FlowValue::Unknown);
            }
            Some(value)
        }
    }
}

/// Fold `rawget(t, key)` and `rawlen(t)` on a tracked table.
///
/// Both read the raw table only: a modelled prototype supplies `__index`, which
/// these calls deliberately bypass. `rawlen` uses the same dense-array proof as
/// `#t` because the border of a table with holes is not portably defined. A
/// bytecode interpreter that stores its registers with `rawset` and reads them
/// with `rawget` therefore keeps folding its cells.
fn fold_raw_read(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &BTreeMap<VarId, TableState>,
) -> Option<FlowValue> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    // Every argument after the modelled ones is ignored by the reference
    // function, which still performs exactly the read modelled here.
    if is_raw_global(func, libs, "rawlen") {
        let [receiver, ..] = args.as_slice() else {
            return None;
        };
        let state = tracked_table(receiver, aliases, libs, env)?;
        let n = dense_array_length(&state.entries)?;
        return Some(FlowValue::Literal(Literal::Int(n)));
    }
    if !is_raw_global(func, libs, "rawget") {
        return None;
    }
    let [receiver, key, ..] = args.as_slice() else {
        return None;
    };
    let state = tracked_table(receiver, aliases, libs, env)?;
    let key = normalize_key(&resolve_literal(key, libs)?)?;
    Some(match state.entries.get(&key) {
        Some(value) => value.clone(),
        // An absent key is nil. rawget never consults __index, so the
        // prototype is not involved here.
        None => FlowValue::Literal(Literal::Nil),
    })
}

fn resolve_literal(expr: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    expr.as_literal()
        .or_else(|| crate::const_eval::eval_with(expr, libs))
}

/// The table contents when it is a clean array `1..n` without holes, unknown
/// cells or extra keys. `#t` and `table.concat(t)` are only folded for that
/// shape; an unknown value could be nil, so it also breaks the array border.
fn clean_array(table: &FlowTable) -> Option<Vec<Literal>> {
    // Only the integer keys matter. A hash key such as `x` is hidden from
    // both `#t` and `table.concat`, so it must not break a clean array.
    let n = dense_array_length(table)?;
    let mut out = Vec::with_capacity(n as usize);
    for index in 1..=n {
        match table.get(&Key::Int(index))? {
            FlowValue::Literal(value) if !matches!(value, Literal::Nil) => {
                out.push(value.clone());
            }
            _ => return None,
        }
    }
    Some(out)
}

fn fold_concat(
    expr: &Expr,
    aliases: &Aliases,
    libs: &LibraryKnowledge,
    env: &BTreeMap<VarId, TableState>,
) -> Option<Vec<u8>> {
    let Expr::Call { func, args } = expr else {
        return None;
    };
    if !is_table_concat(func) {
        return None;
    }
    let state = tracked_table(args.first()?, aliases, libs, env)?;
    let items = clean_array(&state.entries)?;
    let separator: Vec<u8> = match args.get(1) {
        None | Some(Expr::Const(Literal::Nil)) => Vec::new(),
        Some(Expr::Const(Literal::Str(text))) => text.clone(),
        Some(_) => return None,
    };
    let count = items.len() as i64;
    let first = match args.get(2) {
        None | Some(Expr::Const(Literal::Nil)) => 1,
        Some(value) => integer(value)?,
    };
    let last = match args.get(3) {
        None | Some(Expr::Const(Literal::Nil)) => count,
        Some(value) => integer(value)?,
    };
    if first > last {
        return Some(Vec::new());
    }
    if first < 1 || last > count {
        return None;
    }
    let mut out = Vec::new();
    for index in first..=last {
        if index > first {
            out.extend_from_slice(&separator);
        }
        match &items[(index - 1) as usize] {
            Literal::Str(text) => out.extend_from_slice(text),
            Literal::Int(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Literal::Num(value) => {
                let text = if libs.luau {
                    format_number(*value)
                } else {
                    crate::const_eval::format_number_lua(*value)
                };
                out.extend_from_slice(text.as_bytes());
            }
            _ => return None,
        }
        if out.len() > MAX_CONCAT {
            return None;
        }
    }
    Some(out)
}

fn integer(expr: &Expr) -> Option<i64> {
    match expr.as_const()? {
        Literal::Int(value) => Some(*value),
        Literal::Num(value) => baka_ir::num::float_to_int(*value),
        _ => None,
    }
}










