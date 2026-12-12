//! Literal table folding.
//!
//! A local table constructed entirely from literals and proven not to escape
//! behaves as a fixed map. Reading a literal key from it yields the stored
//! literal, or nil when the key is absent. This recovers lookup tables that
//! obfuscators use to hide strings and numbers:
//!
//! ~~~lua
//! local t = { [1] = "He", [2] = "llo" }
//! return t[1] .. t[2]
//! ~~~
//!
//! A value that is itself a constructor is modelled recursively, so a nested
//! path (`vm.code[pc]`, `#vm.code`) folds when every key is literal and every
//! receiver is part of the same constructor:
//!
//! ~~~lua
//! local vm = { code = { 1, 2, 3 } }
//! return #vm.code, vm.code[2]
//! ~~~
//!
//! A table declared empty and filled immediately is folded like the inline
//! form: a straight-line prefix of literal-key stores of literal-only values is
//! merged into the constructor before the model is built, so
//!
//! ~~~lua
//! local vm = {}
//! vm.code = { 1, 2, 3 }
//! ~~~
//!
//! is modelled as `local vm = { code = { 1, 2, 3 } }`. A computed key, a call
//! value or any intervening statement stops the merge, and the stores that stay
//! taint the cell they write.
//!
//! Preconditions, all proved by scanning the whole module:
//!
//! * the binding has exactly one definition;
//! * that definition is a table constructor whose keys are literals; a value
//!   that is not a literal (or a constructor, for nested paths) only makes its
//!   own key unknown, so the surrounding literal keys stay foldable;
//! * an index assignment taints the first-level cell it changes, so that cell
//!   and everything below it stops folding while its siblings stay foldable;
//! * every read of the binding never hands a nested table out: it is a literal
//!   read, a length, or one more index into the nested table.
//!
//! A local whose sole definition is a bare reference to a proving binding is
//! modelled as an alias of the same immutable table. The alias initializer is
//! not an escape, but any value use of the alias invalidates the root.
//!
//! Passing, returning, storing or iterating the binding by value taints the
//! whole root, because a callee could hold or mutate any cell. Handing out a
//! nested table taints the first-level cell that holds it, because a caller
//! could mutate a cell the reader would otherwise fold. The length of a nested
//! table stays foldable only while no integer key of that cell is tainted,
//! since only the array part can change its border.
//!
//! Duplicate keyed fields are resolved in constructor order. A keyed integer
//! key that also names a positional field is refused instead: PUC Lua and Luau
//! assign the two in a different order, so the final value depends on the
//! dialect and a single model would fold the wrong one.

use baka_ir::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct TableStats {
    pub folded_reads: u64,
    /// Construction stores merged into the constructor they extend.
    pub materialized: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Int(i64),
    Str(Vec<u8>),
    Bool(bool),
}

pub(crate) type LiteralTable = BTreeMap<Key, Literal>;

/// A value stored in a modelled table. Only a constructor written in the cell
/// can create `Table`: a table reached through a variable, a call or any other
/// expression is `Unknown`, because another binding could mutate it behind the
/// pass. `Unknown` is never folded and never aliases a modelled `Table`.
#[derive(Clone, Debug, PartialEq)]
enum TableValue {
    Literal(Literal),
    Table(TableNode),
    Unknown,
}

/// The literal keys of a modelled table. A key absent from the map reads as
/// nil; a nil field is absent from the map because Lua does not store it.
/// A constructor expression with a non-literal key cannot be modelled, because
/// the key could collide with any read.
type TableNode = BTreeMap<Key, TableValue>;

/// How deeply a nested constructor is modelled. A deeper constructor stays
/// `Unknown`; its parent and siblings remain foldable.
const MAX_NESTING: u8 = 24;

/// A table whose literal keys are modelled even when some values are not
/// literals. `None` means "this key exists, but its value is not provably a
/// literal"; a key that is absent from the map was never written and therefore
/// reads as nil. Constructor expressions with a non-literal key disable the
/// whole model, because the key could collide with any read.
pub(crate) type PartialTable = BTreeMap<Key, Option<Literal>>;

/// Every literal-table binding that may be folded, plus the locals that only
/// alias one of them. Aliases are names for the same immutable table, so an
/// escape through any name invalidates the root.
#[derive(Default)]
struct KnownTables {
    roots: BTreeMap<VarId, TableNode>,
    aliases: BTreeMap<VarId, VarId>,
}

impl KnownTables {
    fn canonical(&self, v: VarId) -> Option<VarId> {
        if self.roots.contains_key(&v) {
            Some(v)
        } else {
            self.aliases.get(&v).copied()
        }
    }
}

/// Which first-level cells of a modelled table may have changed or been handed
/// out. A tainted cell is never folded; its siblings still are.
#[derive(Clone, Debug, Default, PartialEq)]
enum Taint {
    #[default]
    Clean,
    Fields(BTreeSet<Key>),
    All,
}

impl Taint {
    fn field(&mut self, key: Key) {
        match self {
            Taint::All => {}
            Taint::Fields(fields) => {
                fields.insert(key);
            }
            Taint::Clean => {
                let mut fields = BTreeSet::new();
                fields.insert(key);
                *self = Taint::Fields(fields);
            }
        }
    }

    fn all(&mut self) {
        *self = Taint::All;
    }

    fn allows(&self, key: &Key) -> bool {
        match self {
            Taint::All => false,
            Taint::Fields(fields) => !fields.contains(key),
            Taint::Clean => true,
        }
    }
}

/// Per-root taints found by the whole-module escape scan.
#[derive(Default)]
struct Escapes(BTreeMap<VarId, Taint>);

impl Escapes {
    fn all(&mut self, root: VarId) {
        self.0.entry(root).or_default().all();
    }

    fn field(&mut self, root: VarId, key: Key) {
        self.0.entry(root).or_default().field(key);
    }

    fn allows(&self, root: VarId, key: &Key) -> bool {
        self.0.get(&root).is_none_or(|taint| taint.allows(key))
    }

    fn all_tainted(&self, root: VarId) -> bool {
        matches!(self.0.get(&root), Some(Taint::All))
    }
}

/// What an index chain rooted at a modelled binding reads. `first` is the
/// first-level key of the chain when it is literal; `None` means the chain is
/// a bare binding or a first-level computed key.
enum ReadRef<'a> {
    /// Every key is literal and the chain ends at a stored table.
    Node {
        root: VarId,
        first: Option<Key>,
        node: &'a TableNode,
    },
    /// Every key is literal and the chain ends at a stored value, or at a
    /// proven absent key (`None`, which reads as nil).
    Value {
        root: VarId,
        first: Option<Key>,
        value: Option<&'a TableValue>,
    },
    /// A computed key stops the static path; the read yields one of the values
    /// stored in `node`.
    Dynamic {
        root: VarId,
        first: Option<Key>,
        node: &'a TableNode,
    },
    /// A literal key reaches a value that is not a table while further keys
    /// remain: the read either raises or resolves through that value's
    /// metatable, so it never yields a table of the modelled binding.
    Opaque,
    /// The chain is not rooted at a modelled binding.
    Foreign,
}

/// Walk an index chain down to its receiver. The keys are collected outermost
/// first, then applied innermost first, so `a.b[1]` reads leaf `1` of table
/// `b` of table `a`.
fn resolve_read<'a>(expr: &'a Expr, group: &'a KnownTables) -> ReadRef<'a> {
    let mut keys: Vec<&'a Expr> = Vec::new();
    let mut cursor = expr;
    loop {
        match cursor {
            Expr::Index(obj, key) => {
                keys.push(key);
                cursor = obj;
            }
            // A Luau type assertion or a multi-return truncation around the
            // receiver names the same value; the read is unchanged.
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
                cursor = inner;
            }
            Expr::Var(var) => {
                let Some(root) = group.canonical(*var) else {
                    return ReadRef::Foreign;
                };
                let Some(mut node) = group.roots.get(&root) else {
                    return ReadRef::Foreign;
                };
                let mut first: Option<Key> = None;
                let mut remaining = keys.iter().rev().peekable();
                while let Some(key) = remaining.next() {
                    let Some(key) = key.as_literal().and_then(|lit| normalize_key(&lit)) else {
                        return ReadRef::Dynamic { root, first, node };
                    };
                    if first.is_none() {
                        first = Some(key.clone());
                    }
                    match node.get(&key) {
                        Some(TableValue::Table(child)) => node = child,
                        Some(value) => {
                            return match remaining.peek() {
                                Some(_) => ReadRef::Opaque,
                                None => ReadRef::Value {
                                    root,
                                    first,
                                    value: Some(value),
                                },
                            };
                        }
                        None => {
                            return match remaining.peek() {
                                Some(_) => ReadRef::Opaque,
                                None => ReadRef::Value {
                                    root,
                                    first,
                                    value: None,
                                },
                            };
                        }
                    }
                }
                return ReadRef::Node { root, first, node };
            }
            _ => return ReadRef::Foreign,
        }
    }
}

/// The literal a read is proven to produce. A table read is never replaced:
/// a copy is a distinct object, so the identity difference would be observable.
fn read_literal(expr: &Expr, group: &KnownTables, escapes: &Escapes) -> Option<Literal> {
    match resolve_read(expr, group) {
        ReadRef::Value {
            root,
            first: Some(first),
            value: Some(TableValue::Literal(lit)),
        } if escapes.allows(root, &first) => Some(lit.clone()),
        ReadRef::Value {
            root,
            first: Some(first),
            value: None,
        } if escapes.allows(root, &first) => Some(Literal::Nil),
        _ => None,
    }
}

/// The exact border of a dense array, when every integer key `1..n` holds a
/// non-nil value and no integer key is larger. A table with a hole, an unknown
/// array cell or anything beyond the border has no portable length.
fn dense_node_length(node: &TableNode) -> Option<i64> {
    let mut max = 0i64;
    for key in node.keys() {
        if let Key::Int(index) = key {
            if *index > max {
                max = *index;
            }
        }
    }
    // A dense array holds one key per index, so a border larger than the number
    // of stored keys leaves a hole. This also bounds the scan below when a
    // constructor writes a huge literal index such as [1_000_000_000].
    if max > node.len() as i64 {
        return None;
    }
    for index in 1..=max {
        match node.get(&Key::Int(index)) {
            Some(TableValue::Table(_)) => {}
            Some(TableValue::Literal(lit)) if !matches!(lit, Literal::Nil) => {}
            _ => return None,
        }
    }
    Some(max)
}

/// `#t` is an exact border only while no tainted integer key can change the
/// array part. A tainted string or boolean key cannot.
fn length_taint_allows(root: VarId, escapes: &Escapes) -> bool {
    match escapes.0.get(&root) {
        None | Some(Taint::Clean) => true,
        Some(Taint::All) => false,
        Some(Taint::Fields(fields)) => fields.iter().all(|key| !matches!(key, Key::Int(_))),
    }
}

/// The length a read is proven to have, for the `#` fold.
fn read_length(expr: &Expr, group: &KnownTables, escapes: &Escapes) -> Option<i64> {
    match resolve_read(expr, group) {
        ReadRef::Node {
            root,
            first: None,
            node,
        } if length_taint_allows(root, escapes) => dense_node_length(node),
        ReadRef::Node {
            root,
            first: Some(first),
            node,
        } if escapes.allows(root, &first) => dense_node_length(node),
        _ => None,
    }
}

pub fn run(module: &mut Module) -> TableStats {
    let mut stats = TableStats::default();
    for f in &mut module.functions {
        let merged = materialize_constructors(&mut f.body);
        stats.materialized += merged;
    }
    let defs = collect_definitions(module);
    let mut group = KnownTables::default();
    for (v, writes) in &defs {
        if writes.len() != 1 {
            continue;
        }
        // The synthetic `_ENV` cell exists before its first write: at chunk
        // entry it holds the real global table. A read that precedes the
        // assignment therefore sees globals, not the literal table. The
        // immutable pass has no flow position, so it must not treat the cell as
        // that table.
        if module.env == Some(*v) {
            continue;
        }
        let value = match writes.first() {
            Some(Some(e)) => e,
            _ => continue,
        };
        if let Some(entries) = table_entries(value) {
            if let Some(table) = table_node(entries, 0) {
                group.roots.insert(*v, table);
            }
        }
    }
    if group.roots.is_empty() {
        return stats;
    }
    group.aliases = collect_aliases(&defs, &group.roots);
    let mut escapes = Escapes::default();
    for f in &module.functions {
        scan_block(&f.body, &group, &mut escapes);
    }
    // A wholly tainted root has no foldable cell left.
    group.roots.retain(|v, _| !escapes.all_tainted(*v));
    let live: BTreeSet<VarId> = group.roots.keys().copied().collect();
    group.aliases.retain(|_, root| live.contains(root));
    if group.roots.is_empty() {
        return stats;
    }
    for f in 0..module.functions.len() {
        let mut body = module.functions[f].body.clone();
        fold_block(&mut body, &group, &escapes, &mut stats);
        module.functions[f].body = body;
    }
    stats
}

/// Whether a value can be moved ahead of the statement it used to follow: a
/// literal, or a constructor made only of such values. It has no side effect,
/// so evaluating it earlier is unobservable.
fn literal_only(value: &Expr) -> bool {
    if value.as_literal().is_some() {
        return true;
    }
    let Some(entries) = table_entries(value) else {
        return false;
    };
    entries.iter().all(|entry| match entry {
        TableEntry::Value(v) | TableEntry::Named { value: v, .. } => literal_only(v),
        TableEntry::Indexed { key, value } => {
            key.as_literal()
                .and_then(|lit| normalize_key(&lit))
                .is_some()
                && literal_only(value)
        }
    })
}

/// The field a construction store appends, together with the literal-key path
/// from `root` to the constructor it extends.
///
/// `root.a = v` yields the empty path and the field `a = v`; `root.a.b = v`
/// yields the path `["a"]` and the field `b = v`. Every step must be a literal
/// key, because a computed step could name a different table at run time. A
/// nil value is refused: the store clears the key, while a constructor field
/// with nil stores nothing, so the merged form could keep an earlier value the
/// store removed.
fn merged_entry(stmt: &Statement, root: VarId) -> Option<(Vec<Expr>, TableEntry)> {
    let StmtKind::Assign { targets, values } = &stmt.kind else {
        return None;
    };
    if targets.len() != 1 || values.len() != 1 {
        return None;
    }
    let Place::Index { obj, key } = &targets[0] else {
        return None;
    };
    let mut cursor = Expr::Index(Box::new(obj.clone()), Box::new(key.clone()));
    // Keys are collected leaf first, so the walk backs out through the chain.
    let mut keys: Vec<Expr> = Vec::new();
    let owner = loop {
        let Expr::Index(obj, key) = cursor else {
            return None;
        };
        normalize_key(&key.as_literal()?)?;
        keys.push((*key).clone());
        match *obj {
            Expr::Var(var) => break var,
            parent @ Expr::Index(..) => cursor = parent,
            _ => return None,
        }
    };
    if owner != root {
        return None;
    }
    keys.reverse();
    let key = keys.pop()?;
    let value = &values[0];
    if !literal_only(value) || matches!(value.as_literal(), Some(Literal::Nil)) {
        return None;
    }
    Some((
        keys,
        TableEntry::Indexed {
            key,
            value: value.clone(),
        },
    ))
}

/// The position of `key` among a constructor's fields, using the same key
/// assignment as the static model: positional fields count from 1 and a keyed
/// field carries its normalized literal key.
fn entry_index(entries: &[TableEntry], key: &Key) -> Option<usize> {
    let mut next = 1i64;
    for (index, entry) in entries.iter().enumerate() {
        let field = match entry {
            TableEntry::Value(_) => {
                let field = Key::Int(next);
                next = next.checked_add(1)?;
                field
            }
            TableEntry::Named { name, .. } => Key::Str(name.clone()),
            TableEntry::Indexed { key, .. } => normalize_key(&key.as_literal()?)?,
        };
        if field == *key {
            return Some(index);
        }
    }
    None
}

fn entry_value_mut(entry: &mut TableEntry) -> &mut Expr {
    match entry {
        TableEntry::Value(value)
        | TableEntry::Named { value, .. }
        | TableEntry::Indexed { value, .. } => value,
    }
}

/// Whether a keyed field may be appended at this constructor level. A
/// positional call expands to an unknown number of keys, so a field after it
/// could collide with one of them; a keyed field that already collides with a
/// positional field is stored in a dialect-dependent order. Neither shape can
/// be modelled, and appending must not turn a readable constructor into one.
fn appendable(entries: &[TableEntry]) -> bool {
    if let Some(TableEntry::Value(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)) =
        entries.last()
    {
        return false;
    }
    !list_key_collision(entries)
}

/// Append `entry` to the constructor a store path names. Every intermediate
/// cell must already be a constructor written in place: a missing or
/// non-constructor cell would raise on the index at run time, and the merged
/// source must not invent a table the original never built. A key that would
/// collide with a positional field at the target level is refused, because the
/// merged constructor would then store the two fields in a dialect-dependent
/// order and the original two statements would not.
fn append_entry(entries: &mut Vec<TableEntry>, path: &[Expr], entry: TableEntry) -> bool {
    if !appendable(entries) {
        return false;
    }
    let Some((step, rest)) = path.split_first() else {
        entries.push(entry);
        if list_key_collision(entries) {
            entries.pop();
            return false;
        }
        return true;
    };
    let Some(key) = step
        .as_literal()
        .and_then(|literal| normalize_key(&literal))
    else {
        return false;
    };
    let Some(index) = entry_index(entries, &key) else {
        return false;
    };
    let Some(inner) = table_entries_mut(entry_value_mut(&mut entries[index])) else {
        return false;
    };
    append_entry(inner, rest, entry)
}

fn table_entries_mut(e: &mut Expr) -> Option<&mut Vec<TableEntry>> {
    match e {
        Expr::Table(entries) => Some(entries),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => table_entries_mut(inner),
        _ => None,
    }
}

/// Merge a straight-line construction prefix into the constructor it extends:
///
/// ~~~lua
/// local vm = {}
/// vm.code = { 1, 2, 3 }
/// vm.code[4] = 4
/// ~~~
///
/// becomes
///
/// ~~~lua
/// local vm = { code = { 1, 2, 3, [4] = 4 } }
/// ~~~
///
/// so the immutable model can fold the later reads instead of refusing the
/// binding at the first store. A store moves only when it directly follows the
/// declaration (or another moved store) in the same block, targets a literal
/// key path of that binding, and its value is a literal or a constructor of
/// literals. Every intermediate cell on the path must already be a constructor
/// written in place, because the store would otherwise index nil. No statement
/// between the declaration and the store may read the binding, and a
/// literal-only value has no side effect, so moving it can change nothing. A
/// store that does not qualify stops the run; later stores stay where they
/// are.
fn materialize_constructors(block: &mut Block) -> u64 {
    let mut merged = 0u64;
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Do(inner) => merged += materialize_constructors(inner),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (_, inner) in branches {
                    merged += materialize_constructors(inner);
                }
                if let Some(inner) = else_block {
                    merged += materialize_constructors(inner);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => merged += materialize_constructors(body),
            _ => {}
        }
    }
    let mut index = 0;
    while index < block.stmts.len() {
        let root = match &block.stmts[index].kind {
            StmtKind::Local { vars, values } if vars.len() == 1 && values.len() == 1 => {
                match table_entries(&values[0]) {
                    // The model must already be valid, so appending a field
                    // cannot turn a trailing positional call into a fixed one.
                    Some(entries) if table_node(entries, 0).is_some() => Some(vars[0]),
                    _ => None,
                }
            }
            _ => None,
        };
        let Some(root) = root else {
            index += 1;
            continue;
        };
        let declared = match &block.stmts[index].kind {
            StmtKind::Local { values, .. } => table_entries(&values[0]).cloned(),
            _ => None,
        };
        let Some(mut probe) = declared else {
            index += 1;
            continue;
        };
        // The merge is an AST rewrite, not just a model: every appended keyed
        // field must keep the constructor's dialect-independent meaning. A
        // colliding key or a shape the model cannot represent would make the
        // rewritten source behave differently, so the run stops before it.
        let mut moved: Vec<(Vec<Expr>, TableEntry)> = Vec::new();
        while let Some((path, entry)) = block
            .stmts
            .get(index + 1 + moved.len())
            .and_then(|stmt| merged_entry(stmt, root))
        {
            if !append_entry(&mut probe, &path, entry.clone()) || table_node(&probe, 0).is_none() {
                break;
            }
            moved.push((path, entry));
        }
        if moved.is_empty() {
            index += 1;
            continue;
        }
        let count = moved.len();
        let appended = match &mut block.stmts[index].kind {
            StmtKind::Local { values, .. } => match table_entries_mut(&mut values[0]) {
                Some(target) => moved
                    .iter()
                    .all(|(path, entry)| append_entry(target, path, entry.clone())),
                None => false,
            },
            _ => false,
        };
        if appended {
            block.stmts.drain(index + 1..index + 1 + count);
            merged += count as u64;
        }
        index += 1;
    }
    merged
}

/// Resolve `local alias = table` chains to the immutable constructor binding.
/// A binding qualifies only when its single definition is a bare read of a
/// root or of another proven alias, so no branch, call or store can change
/// what it names. The fixpoint makes alias order irrelevant.
fn collect_aliases(
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    roots: &BTreeMap<VarId, TableNode>,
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

pub(crate) fn table_entries(e: &Expr) -> Option<&Vec<TableEntry>> {
    match e {
        Expr::Table(entries) => Some(entries),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => table_entries(inner),
        _ => None,
    }
}

/// Whether a keyed integer field names the same key as a positional field.
///
/// `{ 10, [1] = 20 }` stores 20 in Luau and 10 in PUC Lua, because Lua flushes
/// the buffered list fields after the keyed field while Luau assigns in source
/// order. A model cannot fold either value, so every consumer refuses such a
/// constructor. Keyed fields that do not collide with the list are ordered the
/// same way in both dialects and stay modelable.
pub(crate) fn list_key_collision(entries: &[TableEntry]) -> bool {
    let mut list = 0i64;
    let mut keyed: Vec<i64> = Vec::new();
    for entry in entries {
        match entry {
            TableEntry::Value(_) => list += 1,
            TableEntry::Indexed { key, .. } => {
                if let Some(Key::Int(index)) =
                    key.as_literal().and_then(|lit| normalize_key(&lit))
                {
                    keyed.push(index);
                }
            }
            TableEntry::Named { .. } => {}
        }
    }
    // A trailing positional call expands to an unknown number of fields; the
    // callers already refuse that shape before asking, but checking the static
    // count alone would miss a collision past it.
    if matches!(
        entries.last(),
        Some(TableEntry::Value(
            Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg
        ))
    ) {
        return !keyed.is_empty() || list > 0;
    }
    keyed.into_iter().any(|index| index >= 1 && index <= list)
}

/// Model one constructor. `None` means the constructor cannot be modelled at
/// all: a non-literal key could collide with any read, a trailing positional
/// call makes the array length unknown, and a keyed key that collides with a
/// positional field is stored in a dialect-dependent order.
fn table_node(entries: &[TableEntry], depth: u8) -> Option<TableNode> {
    if depth > MAX_NESTING {
        return None;
    }
    // A trailing positional call expands to an unknown number of entries, so
    // the array part has no static length and even "missing" keys cannot be
    // proven nil. A later pass expands the call into literal fields, after
    // which the table can be modelled again.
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
        let value = table_value(value, depth);
        // Lua stores nil as a removal, so a nil field is an absent key. The
        // positional index still advances: `{ nil, "b" }` has key 2 set.
        if matches!(value, TableValue::Literal(Literal::Nil)) {
            out.remove(&key);
        } else {
            out.insert(key, value);
        }
    }
    Some(out)
}

/// The stored value of one constructor field. Only a constructor written in
/// place becomes a modelled table; every other expression stays unknown.
fn table_value(value: &Expr, depth: u8) -> TableValue {
    if let Some(entries) = table_entries(value) {
        return match table_node(entries, depth + 1) {
            Some(node) => TableValue::Table(node),
            None => TableValue::Unknown,
        };
    }
    match value.as_literal() {
        Some(lit) => TableValue::Literal(lit),
        None => TableValue::Unknown,
    }
}

pub(crate) fn literal_table(entries: &[TableEntry]) -> Option<LiteralTable> {
    partial_literal_table(entries)?
        .into_iter()
        .map(|(key, value)| Some((key, value?)))
        .collect()
}

/// The literal key and value expression of every constructor field, in source
/// order. A trailing positional call expands to an unknown number of fields, a
/// non-literal key cannot be modelled, and a positional field that also names
/// an integer key is resolved differently by the dialects, so each of those
/// refuses the whole list. A repeated key stays in the list; the caller decides
/// whether the last write wins or the table is refused.
pub(crate) fn literal_fields(entries: &[TableEntry]) -> Option<Vec<(Key, &Expr)>> {
    if let Some(TableEntry::Value(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)) =
        entries.last()
    {
        return None;
    }
    if list_key_collision(entries) {
        return None;
    }
    let mut out = Vec::with_capacity(entries.len());
    let mut next = 1i64;
    for entry in entries {
        match entry {
            TableEntry::Value(value) => {
                out.push((Key::Int(next), value));
                next = next.checked_add(1)?;
            }
            TableEntry::Named { name, value } => out.push((Key::Str(name.clone()), value)),
            TableEntry::Indexed { key, value } => {
                out.push((normalize_key(&key.as_literal()?)?, value));
            }
        }
    }
    Some(out)
}

/// Construct the table model even when some values are not literals. A
/// non-literal key still disables the whole model, because it could collide
/// with any future read; a non-literal value only makes that one key unknown.
pub(crate) fn partial_literal_table(entries: &[TableEntry]) -> Option<PartialTable> {
    Some(
        literal_fields(entries)?
            .into_iter()
            .map(|(key, value)| (key, value.as_literal()))
            .collect(),
    )
}

/// Lua treats 1 and 1.0 as the same table key; integral floats are normalised
/// to integers. The upper bound is exclusive, so 2^63 stays a float key
/// instead of collapsing onto `i64::MAX`. Non-integral, out-of-range and nil
/// keys are not folded.
pub(crate) fn normalize_key(lit: &Literal) -> Option<Key> {
    match lit {
        Literal::Int(i) => Some(Key::Int(*i)),
        Literal::Num(n) => baka_ir::num::float_to_int(*n).map(Key::Int),
        Literal::Str(s) => Some(Key::Str(s.clone())),
        Literal::Bool(b) => Some(Key::Bool(*b)),
        _ => None,
    }
}

pub(crate) fn collect_definitions(module: &Module) -> BTreeMap<VarId, Vec<Option<Expr>>> {
    let mut defs: BTreeMap<VarId, Vec<Option<Expr>>> = BTreeMap::new();
    for f in &module.functions {
        for p in &f.params {
            defs.entry(*p).or_default().push(None);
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
            StmtKind::If {
                branches,
                else_block,
            } => {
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

/// Whether `local u = t` is the alias declaration itself, which must not count
/// as the table escaping by value.
fn is_alias_init(group: &KnownTables, var: Option<&VarId>, value: &Expr) -> bool {
    let Some(var) = var else {
        return false;
    };
    let Some(root) = group.aliases.get(var) else {
        return false;
    };
    matches!(value, Expr::Var(src) if group.canonical(*src) == Some(*root))
}

fn scan_block(block: &Block, group: &KnownTables, escapes: &mut Escapes) {
    for st in &block.stmts {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                for (index, e) in values.iter().enumerate() {
                    // `local u = t` copies a name for the same immutable
                    // table; the initializer is not an escape. If `u` is used
                    // as a value anywhere, that use taints the root.
                    if is_alias_init(group, vars.get(index), e) {
                        continue;
                    }
                    scan_expr(e, group, escapes);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    match t {
                        Place::Var(_) => {}
                        Place::Global(_) => {}
                        Place::Index { obj, key } => {
                            // Writing through the table, or through any value
                            // stored in it, taints the cell that was written.
                            taint_write_target(obj, key, group, escapes);
                            scan_chain_keys(obj, group, escapes);
                            scan_expr(key, group, escapes);
                        }
                    }
                }
                for e in values {
                    scan_expr(e, group, escapes);
                }
            }
            StmtKind::Expr(e) => scan_expr(e, group, escapes),
            StmtKind::Do(inner) => scan_block(inner, group, escapes),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (cond, b) in branches {
                    scan_expr(cond, group, escapes);
                    scan_block(b, group, escapes);
                }
                if let Some(b) = else_block {
                    scan_block(b, group, escapes);
                }
            }
            StmtKind::While { cond, body } => {
                scan_expr(cond, group, escapes);
                scan_block(body, group, escapes);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block(body, group, escapes);
                scan_expr(cond, group, escapes);
            }
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                scan_expr(start, group, escapes);
                scan_expr(limit, group, escapes);
                if let Some(e) = step {
                    scan_expr(e, group, escapes);
                }
                scan_block(body, group, escapes);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    scan_expr(e, group, escapes);
                }
                scan_block(body, group, escapes);
            }
            StmtKind::Return { values } => {
                for e in values {
                    scan_expr(e, group, escapes);
                }
            }
            _ => {}
        }
    }
}

/// Whether `expr` is the binding itself (possibly through an alias or a Luau
/// type assertion), rather than a table stored inside it.
fn is_binding(expr: &Expr, group: &KnownTables, root: VarId) -> bool {
    match expr {
        Expr::Var(var) => group.canonical(*var) == Some(root),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => is_binding(inner, group, root),
        _ => false,
    }
}

/// The modelled binding and its first-level key at the bottom of an index
/// chain. A computed first-level key can hit any cell, so it is `None`; a bare
/// binding also yields `None` because the caller supplies the written key.
fn chain_origin<'a>(expr: &'a Expr, group: &'a KnownTables) -> Option<(VarId, Option<Key>)> {
    let mut first: Option<&Expr> = None;
    let mut cursor = expr;
    loop {
        match cursor {
            Expr::Index(obj, key) => {
                first = Some(key);
                cursor = obj;
            }
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => cursor = inner,
            Expr::Var(var) => {
                let root = group.canonical(*var)?;
                let key =
                    first.and_then(|key| key.as_literal().and_then(|lit| normalize_key(&lit)));
                return Some((root, key));
            }
            _ => return None,
        }
    }
}

/// Taint the cell a store changes. `t[k] = v` taints key `k` (or the whole
/// root for a computed key); `t.a[k] = v` taints the nested subtree `a`.
fn taint_write_target(obj: &Expr, key: &Expr, group: &KnownTables, escapes: &mut Escapes) {
    match chain_origin(obj, group) {
        Some((root, Some(first))) => escapes.field(root, first),
        Some((root, None)) if is_binding(obj, group, root) => {
            match key.as_literal().and_then(|lit| normalize_key(&lit)) {
                Some(key) => escapes.field(root, key),
                None => escapes.all(root),
            }
        }
        Some((root, None)) => escapes.all(root),
        None => scan_expr(obj, group, escapes),
    }
}

/// Scan the key expressions of an index chain without treating the receiver
/// names as value uses.
fn scan_chain_keys(expr: &Expr, group: &KnownTables, escapes: &mut Escapes) {
    let mut cursor = expr;
    loop {
        match cursor {
            Expr::Index(obj, key) => {
                scan_expr(key, group, escapes);
                cursor = obj;
            }
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => cursor = inner,
            _ => break,
        }
    }
}

/// Taint the first-level cell a table read hands out or exposes.
fn taint_read(root: VarId, first: Option<Key>, escapes: &mut Escapes) {
    match first {
        Some(key) => escapes.field(root, key),
        None => escapes.all(root),
    }
}

/// Scan a read chain (`t.a[1]` or the operand of `#`). A chain rooted at a
/// modelled binding is a confined read: its receiver names are not value uses.
/// Reading a table out of the chain still taints it, because the receiver can
/// keep and mutate it.
fn scan_read_chain(
    expr: &Expr,
    group: &KnownTables,
    escapes: &mut Escapes,
    confined: bool,
) -> bool {
    match resolve_read(expr, group) {
        ReadRef::Foreign => return false,
        ReadRef::Node { root, first, .. } => {
            if !confined {
                taint_read(root, first, escapes);
            }
        }
        ReadRef::Value { root, first, value } => {
            if !confined && matches!(value, Some(TableValue::Table(_))) {
                taint_read(root, first, escapes);
            }
        }
        ReadRef::Dynamic { root, first, node } => {
            if !confined {
                match first {
                    Some(key) => escapes.field(root, key),
                    None => {
                        // A first-level computed key can select any cell, so
                        // every nested table in the root may be handed out.
                        for (key, value) in node {
                            if matches!(value, TableValue::Table(_)) {
                                escapes.field(root, key.clone());
                            }
                        }
                    }
                }
            }
        }
        ReadRef::Opaque => {}
    }
    scan_chain_keys(expr, group, escapes);
    true
}

fn scan_expr(e: &Expr, group: &KnownTables, escapes: &mut Escapes) {
    match e {
        Expr::Var(v) => {
            if let Some(root) = group.canonical(*v) {
                // A bare reference can be passed, stored, returned or
                // captured; any of those lets another scope mutate it. An
                // alias is the same table, so the root is what is tainted.
                escapes.all(root);
            }
        }
        Expr::Index(..) => {
            if !scan_read_chain(e, group, escapes, false) {
                if let Expr::Index(obj, key) = e {
                    scan_expr(obj, group, escapes);
                    scan_expr(key, group, escapes);
                }
            }
        }
        Expr::Unary {
            op: baka_parser::UnOp::Len,
            operand,
        } => {
            // `#t` and `#t.a` read a length; they never hand the table out.
            if !scan_read_chain(operand, group, escapes, true) {
                scan_expr(operand, group, escapes);
            }
        }
        Expr::FastPow { base, .. } => scan_expr(base, group, escapes),
        Expr::Call { func, args } => {
            scan_expr(func, group, escapes);
            for a in args {
                scan_expr(a, group, escapes);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            scan_expr(obj, group, escapes);
            for a in args {
                scan_expr(a, group, escapes);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        scan_expr(v, group, escapes)
                    }
                    TableEntry::Indexed { key, value } => {
                        scan_expr(key, group, escapes);
                        scan_expr(value, group, escapes);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, group, escapes);
            scan_expr(rhs, group, escapes);
        }
        Expr::Unary { operand, .. } => scan_expr(operand, group, escapes),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => scan_expr(inner, group, escapes),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            scan_expr(cond, group, escapes);
            scan_expr(then_body, group, escapes);
            scan_expr(else_body, group, escapes);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    scan_expr(x, group, escapes);
                }
            }
        }
        Expr::Const(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
    }
}

fn fold_block(block: &mut Block, group: &KnownTables, escapes: &Escapes, stats: &mut TableStats) {
    for st in &mut block.stmts {
        match &mut st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    fold_expr(e, group, escapes, stats);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        fold_expr_at(obj, group, escapes, stats, false);
                        fold_expr(key, group, escapes, stats);
                    }
                }
                for e in values {
                    fold_expr(e, group, escapes, stats);
                }
            }
            StmtKind::Expr(e) => fold_expr(e, group, escapes, stats),
            StmtKind::Do(inner) => fold_block(inner, group, escapes, stats),
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (cond, b) in branches {
                    fold_expr(cond, group, escapes, stats);
                    fold_block(b, group, escapes, stats);
                }
                if let Some(b) = else_block {
                    fold_block(b, group, escapes, stats);
                }
            }
            StmtKind::While { cond, body } => {
                fold_expr(cond, group, escapes, stats);
                fold_block(body, group, escapes, stats);
            }
            StmtKind::Repeat { body, cond } => {
                fold_block(body, group, escapes, stats);
                fold_expr(cond, group, escapes, stats);
            }
            StmtKind::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                fold_expr(start, group, escapes, stats);
                fold_expr(limit, group, escapes, stats);
                if let Some(e) = step {
                    fold_expr(e, group, escapes, stats);
                }
                fold_block(body, group, escapes, stats);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    fold_expr(e, group, escapes, stats);
                }
                fold_block(body, group, escapes, stats);
            }
            StmtKind::Return { values } => {
                for e in values {
                    fold_expr(e, group, escapes, stats);
                }
            }
            _ => {}
        }
    }
}

fn fold_expr(e: &mut Expr, group: &KnownTables, escapes: &Escapes, stats: &mut TableStats) {
    fold_expr_at(e, group, escapes, stats, true);
}

/// `allow_read` is false for the receiver of an index or call. A read that is
/// proven nil would fold to `nil`, but the reference runtime names that read in
/// the error (`attempt to index a nil value (field 'missing')`), so replacing
/// it would change an observable message. The receiver chain stays intact and
/// only the expressions inside it are folded.
fn fold_expr_at(
    e: &mut Expr,
    group: &KnownTables,
    escapes: &Escapes,
    stats: &mut TableStats,
    allow_read: bool,
) {
    // A proven length is a number, not a possibly-nil table read: replacing it
    // cannot change an error message that names the receiver.
    if let Expr::Unary {
        op: baka_parser::UnOp::Len,
        operand,
    } = e
    {
        if let Some(length) = read_length(operand, group, escapes) {
            *e = Expr::int(length);
            stats.folded_reads += 1;
            return;
        }
        fold_expr_at(operand, group, escapes, stats, false);
        return;
    }
    if let Expr::Index(..) = e {
        if allow_read {
            if let Some(lit) = read_literal(e, group, escapes) {
                *e = Expr::Const(lit);
                stats.folded_reads += 1;
                return;
            }
        }
        if let Expr::Index(obj, key) = e {
            fold_expr_at(obj, group, escapes, stats, false);
            fold_expr(key, group, escapes, stats);
        }
        return;
    }
    match e {
        Expr::Call { func, args } => {
            fold_expr_at(func, group, escapes, stats, false);
            for a in args {
                fold_expr(a, group, escapes, stats);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            fold_expr_at(obj, group, escapes, stats, false);
            for a in args {
                fold_expr(a, group, escapes, stats);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) | TableEntry::Named { value: v, .. } => {
                        fold_expr(v, group, escapes, stats)
                    }
                    TableEntry::Indexed { key, value } => {
                        fold_expr(key, group, escapes, stats);
                        fold_expr(value, group, escapes, stats);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            fold_expr(lhs, group, escapes, stats);
            fold_expr(rhs, group, escapes, stats);
        }
        Expr::Unary { operand, .. } => fold_expr(operand, group, escapes, stats),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => {
            fold_expr(inner, group, escapes, stats)
        }
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            fold_expr(cond, group, escapes, stats);
            fold_expr(then_body, group, escapes, stats);
            fold_expr(else_body, group, escapes, stats);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(x) = part {
                    fold_expr(x, group, escapes, stats);
                }
            }
        }
        _ => {}
    }
}
