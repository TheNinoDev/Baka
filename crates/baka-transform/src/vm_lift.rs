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
//! bound (`pc <= #code`), the equivalent `repeat ... until pc > #code` form,
//! whose exit test is negated once the first iteration is proven in range, a
//! numeric `for` whose start, limit and step are literal integers
//! (`for pc = 1, #code, 4 do ... end`, where the advance is implicit and a
//! negative step counts down), or the equivalent `while true` form that states the
//! exit at the top of the body: a leading `if <exit> then break end` guard, a
//! `if <test> then <body> else <exit> end` choice, or either spelling with a
//! `return` exit. A `break` exit is the loop's own termination and the lifted
//! code reproduces it by falling through; a `return` exit leaves the enclosing
//! function, so the lift appends the same `return` after the copied arms when
//! the counter leaves its range. The counter is a local with an integer literal
//! initial value in the same block, or one literal-key cell of a
//! single-definition literal table in that block (`local st = {1}`,
//! `while st[1] <= #code`). A cell shape first copies the cell to a loop-local
//! (`local pc = st[1]`); the read, the conditions and the advance use the
//! copy, while the cell carries the state. The body is then exactly one
//! `local op = <read>` followed by one `if` chain; the read evaluates to a
//! literal for every simulated counter value under pristine libraries, every
//! condition is a closed literal test, and every arm ends in exactly one
//! counter advance, a `break` or a `return`. A numeric `for` omits the
//! terminal advance: its variable steps implicitly, every read of it becomes
//! the simulated literal, and it is not visible after the loop, so no final
//! store is emitted. No other statement may write the
//! counter, the opcode local, the stream or any local the condition depends
//! on; no goto/label or escaping break/continue may appear; an explicitly
//! written arm may not be captured by a closure, while a synthesized handler
//! arm reads the state its closure captured and is checked separately. A cell
//! table must never escape, every index
//! through it must name a literal key, and every write to the cell must be one
//! of the terminal advances the lift reproduces.
//!
//! The dispatch may also go through a handler table: `local op = <read>`,
//! `local handler = <table>[<key>]`, an optional `if not handler then error(...)
//! end` guard and `pc = handler(pc)`. The table is accepted only when its one
//! declaration is a literal constructor (or an empty constructor followed by
//! consecutive literal-key closure stores) and every reference to the table
//! variable in the module is that construction plus the one dynamic read. Each
//! handler must be a plain single-return function whose parameter is the
//! counter; its body is copied into the loop's function and its return
//! expression, which becomes the next counter value, must fold to a literal.
//! A handler that creates a closure, writes a value the simulation holds
//! constant, stores a global, or names a binding that is not visible at the
//! loop is refused.
//! The decoded stream itself may be a literal table read by the counter
//! (`local code = {2, 1, 0}; local op = code[pc]`), either a local table or a
//! field reached from one through literal keys (`local vm = { code = {...} };
//! vm.code[pc]`). A stream is accepted only when the root has a single
//! declaration in the loop's own block and is never rebound or written, when
//! every table on the path is a constructor whose keys and values are literals
//! or further such constructors and whose keys do not repeat, when a `#` bound
//! is the length of a dense array, and when every table on the path is only
//! used as an index base or a `#` operand, never as a value. A computed-key
//! read drops the nested fields it could select, and a dropped field stays
//! opaque so a read of it is never mistaken for nil. A read at a key that folds
//! to a literal is replaced by the stored value, or by nil when the constructor
//! does not hold the key.
//!
//! The opcode may also be produced by one pure local decoder of the element: a
//! direct call (`local function dec(x) return (x * 7 + 3) % 4 end; local op =
//! dec(code[pc])`) whose callee is the only write of a local declaration, a
//! closure that captures only proven literal locals, is not vararg and creates
//! no nested closure. A straight line of `local` declarations followed by one
//! return of one expression folds through the closed constant domain; a body
//! with a loop, a store or a branch folds in the MIR sandbox when a purity proof
//! shows it reads and writes nothing outside its literal arguments and the
//! tables it builds. A captured literal is substituted for its cell, which is
//! exact because the module proves the cell has one write and that write is a
//! literal. An argument that does not fold, a body both proofs refuse, and a
//! sandbox run that does not complete with one primitive return all leave the
//! loop. A decoder call is evaluated away wherever the simulation computes a
//! value (the opcode read, a dispatch condition and the counter advance), while
//! a decoder call inside a copied arm stays a call.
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

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use baka_ir::*;
use baka_parser::{BinOp, Span, UnOp};

use crate::library::LibraryKnowledge;
use crate::tables::{normalize_key, Key};

/// Upper bound on the number of executed instructions in one lifted loop. A
/// larger interpreter stays a loop; lifting exists to expose a short payload,
/// not to emit a megabyte of source.
const MAX_INSTRUCTIONS: usize = 512;

/// Upper bound on the statements one lifted loop may emit.
const MAX_EMITTED_STATEMENTS: usize = 4096;

/// Upper bound on the entries of a literal dispatch stream. A larger table is
/// left as a table; folding it would not pay for the proof.
const MAX_STREAM_ENTRIES: usize = 4096;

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

/// A literal table a dispatch loop can read as a fixed map.
///
/// A stream is a constructor whose keys and values are literals or further
/// such constructors, reached from a single local binding through literal keys
/// (`code`, or `vm.code`). A repeated key is refused because Lua leaves the
/// constructor order unspecified, so the final field is not portable. The root
/// may only be referenced as an index base or a `#` operand, the root is never
/// written or rebound, and every table on a path stays reachable through
/// literal keys only and never escapes as a value. A `#table` bound is folded
/// only for a dense array, exactly the case in which the border is portable.
#[derive(Default)]
struct StreamFacts {
    trees: BTreeMap<VarId, StreamTree>,
}

/// The value stored under one literal key of a stream tree.
enum StreamNode {
    Literal(Literal),
    Table(StreamTree),
    /// A field that was a constructor but whose table is not provably fixed:
    /// it was aliased or selected by a computed key. Reading it must not fold
    /// to nil, so the key stays known and only this field is left unmodelled.
    Opaque,
}

/// The literal keys of a stream table. A key absent from the map reads as nil,
/// which is sound because a surviving stream is never written.
type StreamTree = BTreeMap<Key, StreamNode>;

/// How deeply a stream may nest. A deeper constructor is left opaque.
const MAX_STREAM_DEPTH: u8 = 8;

/// Upper bound on the total number of fields one stream tree may model.
const MAX_STREAM_NODES: usize = 4096;

impl StreamFacts {
    fn collect(module: &Module) -> Self {
        let mut candidates: BTreeMap<VarId, StreamTree> = BTreeMap::new();
        for function in &module.functions {
            baka_analysis::walk::each_block(&function.body, &mut |block| {
                for stmt in &block.stmts {
                    let StmtKind::Local { vars, values } = &stmt.kind else {
                        continue;
                    };
                    for (slot, var) in vars.iter().enumerate() {
                        let Some(Expr::Table(entries)) = values.get(slot) else {
                            continue;
                        };
                        if let Some(tree) = literal_stream(entries) {
                            candidates.insert(*var, tree);
                        }
                    }
                }
            });
        }
        let mut facts = StreamFacts::default();
        if candidates.is_empty() {
            return facts;
        }
        let mut bindings: BTreeMap<VarId, usize> = BTreeMap::new();
        let mut writes: BTreeSet<VarId> = BTreeSet::new();
        let mut uses: BTreeMap<VarId, usize> = BTreeMap::new();
        // A reference a fixed table may have: the base of an index read or the
        // operand of a length read. Every other position could let a stream
        // table escape, so it would no longer be provably unchanged.
        let mut allowed: BTreeMap<VarId, usize> = BTreeMap::new();
        // The same accounting for every nested table a literal path reaches.
        let mut path_uses: BTreeMap<(VarId, Vec<Key>), usize> = BTreeMap::new();
        let mut path_allowed: BTreeMap<(VarId, Vec<Key>), usize> = BTreeMap::new();
        // A nested table read through a computed key may be the one that
        // escapes, and a read of the root with a computed key may hand out any
        // of its table fields.
        let mut escaped: BTreeSet<(VarId, Vec<Key>)> = BTreeSet::new();
        for function in &module.functions {
            baka_analysis::walk::each_block(&function.body, &mut |block| {
                for stmt in &block.stmts {
                    match &stmt.kind {
                        StmtKind::Local { vars, .. } => {
                            for var in vars {
                                *bindings.entry(*var).or_default() += 1;
                            }
                        }
                        StmtKind::Assign { targets, .. } => {
                            for target in targets {
                                match target {
                                    Place::Var(var) => {
                                        *bindings.entry(*var).or_default() += 1;
                                    }
                                    Place::Index { obj, .. } => {
                                        // A store anywhere under the root can
                                        // replace a stream cell, so no stream in
                                        // that root is fixed.
                                        if let Some((root, _, _)) = rooted_path(obj) {
                                            writes.insert(root);
                                        }
                                    }
                                    Place::Global(_) => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });
            baka_analysis::walk::each_block_expr(&function.body, &mut |expr| {
                match &*expr {
                    Expr::Var(var) => {
                        *uses.entry(*var).or_default() += 1;
                    }
                    Expr::Index(obj, key) => {
                        if let Expr::Var(var) = obj.as_ref() {
                            *allowed.entry(*var).or_default() += 1;
                        }
                        // The node itself is a use of the table it resolves
                        // to; only being the base of another index or a `#`
                        // operand consumes that use.
                        if let Some((root, path)) = literal_path(expr) {
                            if stream_table_at(&candidates, root, &path).is_some() {
                                *path_uses.entry((root, path)).or_default() += 1;
                            }
                        }
                        if let Some((root, path)) = literal_path(obj) {
                            if stream_table_at(&candidates, root, &path).is_some() {
                                *path_allowed.entry((root, path.clone())).or_default() += 1;
                                if key
                                    .as_literal()
                                    .and_then(|literal| normalize_key(&literal))
                                    .is_none()
                                {
                                    if let Some(table) =
                                        stream_table_at(&candidates, root, &path)
                                    {
                                        for (child_key, child) in table {
                                            if matches!(child, StreamNode::Table(_)) {
                                                let mut child_path = path.clone();
                                                child_path.push(child_key.clone());
                                                escaped.insert((root, child_path));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Expr::Unary {
                        op: UnOp::Len,
                        operand,
                    } => {
                        if let Expr::Var(var) = operand.as_ref() {
                            *allowed.entry(*var).or_default() += 1;
                        }
                        if let Some((root, path)) = literal_path(operand) {
                            if stream_table_at(&candidates, root, &path).is_some() {
                                *path_allowed.entry((root, path)).or_default() += 1;
                            }
                        }
                    }
                    _ => {}
                }
            });
        }
        for (var, tree) in candidates {
            if module.var(var).is_param
                || writes.contains(&var)
                || bindings.get(&var).copied().unwrap_or(0) != 1
                || uses.get(&var).copied() != allowed.get(&var).copied()
            {
                continue;
            }
            let mut filtered = StreamTree::new();
            let mut path = Vec::new();
            filter_stream_tree(
                &tree,
                var,
                &mut path,
                &escaped,
                &path_uses,
                &path_allowed,
                &mut filtered,
            );
            facts.trees.insert(var, filtered);
        }
        facts
    }

    /// The streams declared before one loop in the loop's own block.
    fn scope<'a>(&'a self, before: &[Statement]) -> StreamScope<'a> {
        let mut maps = BTreeMap::new();
        for stmt in before {
            let StmtKind::Local { vars, .. } = &stmt.kind else {
                continue;
            };
            for var in vars {
                if let Some(tree) = self.trees.get(var) {
                    maps.insert(*var, tree);
                }
            }
        }
        StreamScope { maps }
    }
}

/// The literal streams visible at one loop.
struct StreamScope<'a> {
    maps: BTreeMap<VarId, &'a StreamTree>,
}

impl StreamScope<'_> {
    fn is_empty(&self) -> bool {
        self.maps.is_empty()
    }

    /// Resolve a literal-index chain to the stream table it denotes.
    fn table(&self, expr: &Expr) -> Option<&StreamTree> {
        match expr {
            Expr::Var(var) => self.maps.get(var).copied(),
            Expr::Index(obj, key) => {
                let table = self.table(obj)?;
                let key = normalize_key(&key.as_literal()?)?;
                match table.get(&key)? {
                    StreamNode::Table(inner) => Some(inner),
                    StreamNode::Literal(_) | StreamNode::Opaque => None,
                }
            }
            _ => None,
        }
    }
}

/// Keep only the tables of a stream tree that no value reference escaped.
/// A literal leaf is a copy, so only its ancestor tables have to be stable.
fn filter_stream_tree(
    tree: &StreamTree,
    root: VarId,
    path: &mut Vec<Key>,
    escapes: &BTreeSet<(VarId, Vec<Key>)>,
    uses: &BTreeMap<(VarId, Vec<Key>), usize>,
    allowed: &BTreeMap<(VarId, Vec<Key>), usize>,
    out: &mut StreamTree,
) {
    for (key, node) in tree {
        path.push(key.clone());
        match node {
            StreamNode::Literal(literal) => {
                out.insert(key.clone(), StreamNode::Literal(literal.clone()));
            }
            StreamNode::Table(child) => {
                let table_path = (root, path.clone());
                let balanced = uses.get(&table_path).copied().unwrap_or(0)
                    == allowed.get(&table_path).copied().unwrap_or(0);
                let escaped = escapes.iter().any(|(var, prefix)| {
                    *var == root && prefix_of(prefix.as_slice(), path.as_slice())
                });
                if balanced && !escaped {
                    let mut sub = StreamTree::new();
                    filter_stream_tree(child, root, path, escapes, uses, allowed, &mut sub);
                    out.insert(key.clone(), StreamNode::Table(sub));
                } else {
                    // The key exists, but its table does not have a fixed
                    // value; an absent-key fold would wrongly produce nil.
                    out.insert(key.clone(), StreamNode::Opaque);
                }
            }
            StreamNode::Opaque => {
                out.insert(key.clone(), StreamNode::Opaque);
            }
        }
        path.pop();
    }
}

fn prefix_of(prefix: &[Key], path: &[Key]) -> bool {
    path.starts_with(prefix)
}

/// The table a literal-key chain denotes, if it reaches a modelled one.
fn stream_table_at<'a>(
    trees: &'a BTreeMap<VarId, StreamTree>,
    root: VarId,
    path: &[Key],
) -> Option<&'a StreamTree> {
    let mut table = trees.get(&root)?;
    for key in path {
        let StreamNode::Table(inner) = table.get(key)? else {
            return None;
        };
        table = inner;
    }
    Some(table)
}

/// The literal-key chain of an index expression rooted at a variable.
fn literal_path(expr: &Expr) -> Option<(VarId, Vec<Key>)> {
    match expr {
        Expr::Var(var) => Some((*var, Vec::new())),
        Expr::Index(obj, key) => {
            let (root, mut path) = literal_path(obj)?;
            path.push(normalize_key(&key.as_literal()?)?);
            Some((root, path))
        }
        _ => None,
    }
}

/// The variable root of an index chain, the literal prefix before the first
/// computed key, and whether such a key was met.
fn rooted_path(expr: &Expr) -> Option<(VarId, Vec<Key>, bool)> {
    match expr {
        Expr::Var(var) => Some((*var, Vec::new(), false)),
        Expr::Index(obj, key) => {
            let (root, mut path, mut dynamic) = rooted_path(obj)?;
            if !dynamic {
                match key.as_literal().and_then(|literal| normalize_key(&literal)) {
                    Some(key) => path.push(key),
                    None => dynamic = true,
                }
            }
            Some((root, path, dynamic))
        }
        _ => None,
    }
}

/// The complete literal tree of a stream constructor.
///
/// `literal_fields` applies the dialect rules for keys and refuses a trailing
/// positional call and an ambiguous positional/keyed collision; every value
/// must then be a literal or another such constructor. A repeated key collapses
/// two entries into one, and its final value would come from an unspecified
/// constructor order, so such a map is refused instead of guessing the winner.
fn literal_stream(entries: &[TableEntry]) -> Option<StreamTree> {
    let mut budget = MAX_STREAM_NODES;
    literal_tree(entries, 0, &mut budget)
}

fn literal_tree(entries: &[TableEntry], depth: u8, budget: &mut usize) -> Option<StreamTree> {
    if depth > MAX_STREAM_DEPTH || entries.len() > MAX_STREAM_ENTRIES {
        return None;
    }
    let fields = crate::tables::literal_fields(entries)?;
    if *budget < fields.len() {
        return None;
    }
    *budget -= fields.len();
    let mut tree = StreamTree::new();
    for (key, value) in fields {
        let node = match value {
            Expr::Table(inner) => StreamNode::Table(literal_tree(inner, depth + 1, budget)?),
            value => StreamNode::Literal(value.as_literal()?),
        };
        if tree.insert(key, node).is_some() {
            return None;
        }
    }
    Some(tree)
}

/// The portable `#table` of a literal map: the largest border such that every
/// integer key 1..border holds a non-nil value and no larger integer key
/// exists. A hole or a nil inside the array makes the length
/// implementation-defined, so it is refused.
fn dense_stream_length(map: &StreamTree) -> Option<i64> {
    let mut max = 0i64;
    for key in map.keys() {
        if let Key::Int(index) = key {
            if *index > max {
                max = *index;
            }
        }
    }
    // Every index up to the border must be present, so a border larger than
    // the number of entries necessarily has a hole. This also bounds the scan
    // when a constructor writes a huge literal index such as [1_000_000_000].
    if max > map.len() as i64 {
        return None;
    }
    for index in 1..=max {
        match map.get(&Key::Int(index)) {
            Some(StreamNode::Literal(Literal::Nil)) | None => return None,
            Some(_) => {}
        }
    }
    Some(max)
}

/// Replace a read of a proven literal stream at a literal key with the stored
/// value, or nil when the key is absent, and `#stream` of a dense stream with
/// its border. The walk is pre-order, so a nested stream key folds over a few
/// bounded rounds.
fn fold_stream_reads(expr: &mut Expr, streams: &StreamScope<'_>, libs: &LibraryKnowledge) {
    if streams.is_empty() {
        return;
    }
    for _ in 0..4 {
        let mut changed = false;
        baka_analysis::walk::each_expr_mut(expr, &mut |node| {
            let replacement = match node {
                Expr::Index(obj, key) => {
                    let Some(map) = streams.table(obj.as_ref()) else {
                        return;
                    };
                    let Some(key) = crate::const_eval::eval_with(key.as_ref(), libs) else {
                        return;
                    };
                    let Some(key) = normalize_key(&key) else {
                        return;
                    };
                    match map.get(&key) {
                        Some(StreamNode::Literal(literal)) => Expr::Const(literal.clone()),
                        Some(StreamNode::Table(_) | StreamNode::Opaque) => return,
                        None => Expr::Const(Literal::Nil),
                    }
                }
                Expr::Unary {
                    op: UnOp::Len,
                    operand,
                } => {
                    let Some(map) = streams.table(operand.as_ref()) else {
                        return;
                    };
                    let Some(length) = dense_stream_length(map) else {
                        return;
                    };
                    Expr::int(length)
                }
                _ => return,
            };
            *node = replacement;
            changed = true;
        });
        if !changed {
            break;
        }
    }
}

/// Evaluate a closed expression with proven literal locals and stream reads
/// folded first.
fn eval_static_streams(
    expr: &Expr,
    literals: &BTreeMap<VarId, Literal>,
    streams: &StreamScope<'_>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_literals(&mut probe, literals);
    fold_stream_reads(&mut probe, streams, libs);
    crate::const_eval::eval_with(&probe, libs)
}

/// Opcode tables proven to be immutable dispatch maps.
///
/// The declaration is one literal constructor, either with every handler field
/// written in the constructor or with the closures stored into consecutive
/// literal integer keys right after an empty constructor. Every reference to
/// the table variable in the module is accounted for: the construction plus
/// exactly one dynamic read at a dispatch site. A table that escapes, is
/// reassigned, is indexed through a computed key, or whose fields are anything
/// but closures is not a dispatch map this pass can simulate.
#[derive(Default)]
struct HandlerFacts {
    tables: BTreeMap<VarId, HandlerMap>,
}

struct HandlerMap {
    handlers: BTreeMap<i64, FuncId>,
    stores: usize,
}

impl HandlerFacts {
    fn collect(module: &Module) -> Self {
        let mut refs: BTreeMap<VarId, usize> = BTreeMap::new();
        for function in &module.functions {
            baka_analysis::walk::each_block_expr(&function.body, &mut |expr| {
                if let Expr::Var(var) = expr {
                    *refs.entry(*var).or_default() += 1;
                }
            });
        }
        // A whole-table assignment such as `ops = {}` is a second
        // construction even though it is not an expression occurrence.
        for function in &module.functions {
            baka_analysis::walk::each_block(&function.body, &mut |block| {
                for stmt in &block.stmts {
                    let StmtKind::Assign { targets, .. } = &stmt.kind else {
                        continue;
                    };
                    for target in targets {
                        if let Place::Var(var) = target {
                            *refs.entry(*var).or_default() += 1;
                        }
                    }
                }
            });
        }
        let mut facts = HandlerFacts::default();
        for function in &module.functions {
            collect_handler_tables(&function.body, &refs, &mut facts.tables);
        }
        facts
    }

    fn get(&self, table: VarId) -> Option<&HandlerMap> {
        self.tables.get(&table)
    }
}

fn collect_handler_tables(
    block: &Block,
    refs: &BTreeMap<VarId, usize>,
    out: &mut BTreeMap<VarId, HandlerMap>,
) {
    for (index, stmt) in block.stmts.iter().enumerate() {
        let StmtKind::Local { vars, values } = &stmt.kind else {
            continue;
        };
        for (slot, var) in vars.iter().enumerate() {
            let Some(Expr::Table(entries)) = values.get(slot) else {
                continue;
            };
            let mut handlers = BTreeMap::new();
            let mut stores = 0;
            let mut ok = true;
            if entries.is_empty() {
                let mut next = index + 1;
                while let Some(store) = block.stmts.get(next) {
                    let StmtKind::Assign { targets, values } = &store.kind else {
                        break;
                    };
                    let [Place::Index { obj, key }] = targets.as_slice() else {
                        break;
                    };
                    let Expr::Var(target) = obj else {
                        break;
                    };
                    if target != var {
                        break;
                    }
                    let [Expr::Closure(handler)] = values.as_slice() else {
                        break;
                    };
                    let Some(Literal::Int(key)) = key.as_const() else {
                        break;
                    };
                    // A repeated key leaves the final field of the constructor
                    // implementation-defined in Lua, so the map is not proven.
                    if handlers.insert(*key, *handler).is_some() {
                        ok = false;
                        break;
                    }
                    stores += 1;
                    next += 1;
                }
            } else {
                for entry in entries {
                    let TableEntry::Indexed { key, value } = entry else {
                        ok = false;
                        break;
                    };
                    let (Some(Literal::Int(key)), Expr::Closure(handler)) = (key.as_const(), value)
                    else {
                        ok = false;
                        break;
                    };
                    if handlers.insert(*key, *handler).is_some() {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok || handlers.is_empty() || refs.get(var).copied().unwrap_or(0) != stores + 1 {
                continue;
            }
            out.insert(*var, HandlerMap { handlers, stores });
        }
    }
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Do(inner) => collect_handler_tables(inner, refs, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_handler_tables(body, refs, out);
                }
                if let Some(body) = else_block {
                    collect_handler_tables(body, refs, out);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => collect_handler_tables(body, refs, out),
            _ => {}
        }
    }
}

/// Whether the table variable's declaration and all its handler stores are
/// statements before the loop in the same block. The module-wide reference
/// count already proves there is no other construction; this proves the map is
/// complete when the loop runs.
fn handler_table_defined_before(before: &[Statement], table: VarId, map: &HandlerMap) -> bool {
    for (index, stmt) in before.iter().enumerate() {
        let StmtKind::Local { vars, values } = &stmt.kind else {
            continue;
        };
        let Some(slot) = vars.iter().position(|var| *var == table) else {
            continue;
        };
        let Some(Expr::Table(entries)) = values.get(slot) else {
            return false;
        };
        if entries.is_empty() {
            if map.stores == 0 {
                return false;
            }
            let Some(stores) = before.get(index + 1..index + 1 + map.stores) else {
                return false;
            };
            let mut seen = 0;
            for store in stores {
                let StmtKind::Assign { targets, values } = &store.kind else {
                    return false;
                };
                let [Place::Index { obj, key }] = targets.as_slice() else {
                    return false;
                };
                if !matches!(obj, Expr::Var(var) if *var == table) {
                    return false;
                }
                let (Some(Literal::Int(key)), [Expr::Closure(handler)]) =
                    (key.as_const(), values.as_slice())
                else {
                    return false;
                };
                if map.handlers.get(key) != Some(handler) {
                    return false;
                }
                seen += 1;
            }
            return seen == map.handlers.len();
        }
        if map.stores != 0 {
            return false;
        }
        let mut seen = BTreeMap::new();
        for entry in entries {
            let TableEntry::Indexed { key, value } = entry else {
                return false;
            };
            let (Some(Literal::Int(key)), Expr::Closure(handler)) = (key.as_const(), value) else {
                return false;
            };
            seen.insert(*key, *handler);
        }
        return seen == map.handlers;
    }
    false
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

#[derive(Default, Debug)]
pub struct VmLiftStats {
    pub loops: u64,
    pub instructions: u64,
}

pub fn run(module: &mut Module) -> VmLiftStats {
    let mut stats = VmLiftStats::default();
    // Most modules contain no dispatch loop at all; skip the library analysis
    // and definition map in that case.
    if !module.functions.iter().any(|f| has_bounded_loop(&f.body)) {
        return stats;
    }
    // Environment introspection can rebind a cell or a library without a
    // syntactic write, so no literal is trustworthy in such a module. Loading
    // a chunk can run the same writes behind a string, and reading the
    // metatable of a string or number exposes a table a later arm can rewrite,
    // so those names also disqualify the module. An indexed global table can
    // reach the same introspection through `_G.debug` or `_G.load`.
    //
    // The root-environment certificate proves that `_G` and a zero-argument
    // `getfenv()` only read the stock table, so those two spellings no longer
    // hide a rebind. Every other introspection name is still refused, and the
    // path-aware scan resolves aliases before matching.
    let libs = LibraryKnowledge::analyze(module);
    if crate::vm_handler::env_introspection(module, libs.root_env, &libs.dead)
        || crate::vm_handler::global_table_indexed(module, libs.root_env, &libs.dead)
        || mentions_dynamic_environment(module, &libs.aliases, &libs.dead)
    {
        return stats;
    }
    let captured: BTreeSet<VarId> = module
        .functions
        .iter()
        .flat_map(|f| f.upvalues.iter().copied())
        .collect();
    let defs = crate::library::collect_definitions(module);
    let literals = literal_locals(module, &defs, &libs);
    let decoders = DecoderFacts::collect(module, &defs, &literals, &libs);
    let cells = CellFacts::collect(module);
    let handlers = HandlerFacts::collect(module);
    let streams = StreamFacts::collect(module);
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
            &decoders,
            &streams,
            &cells,
            &handlers,
            &mut stats,
        );
        module.functions[fid as usize].body = body;
    }
    stats
}

/// Whether the module names a global that can run or reach code this pass
/// cannot see: a dynamic chunk, a module loader, a primitive metatable, or the
/// debug library (already covered by `env_introspection` for the last one).
///
/// The scan resolves aliases and literal indexes first, so `_G.load`,
/// `_G["debug"]` and `local l = load` reach the same refusal as the direct
/// name. A certified `_G` read alone is not enough to make a module unsafe;
/// only a path that actually names one of these entry points is.
fn mentions_dynamic_environment(
    module: &Module,
    aliases: &std::collections::BTreeMap<VarId, Vec<String>>,
    dead: &std::collections::BTreeSet<FuncId>,
) -> bool {
    let mut found = false;
    for function in &module.functions {
        if dead.contains(&function.id) {
            continue;
        }
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            let Some(path) = crate::library::path_with(aliases, e) else {
                return;
            };
            if let Some(first) = path.first() {
                if matches!(
                    first.as_str(),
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

/// Whether any block in the function holds a loop the lift can recognise: a
/// condition-first `while`, a condition-last `repeat` or a numeric `for`
/// whose header states the bound and the advance. The scan only decides whether
/// the module is worth analysing; a miss just means the pass finds nothing.
fn has_bounded_loop(block: &Block) -> bool {
    let mut found = false;
    baka_analysis::walk::each_block(block, &mut |b| {
        if b.stmts.iter().any(|st| {
            matches!(
                &st.kind,
                StmtKind::While { .. }
                    | StmtKind::Repeat { .. }
                    | StmtKind::NumericFor { .. }
            )
        }) {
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
/// the same literal. A captured binding is accepted: a closure can replace its
/// cell only through an assignment, which the module-wide sole-write proof
/// already counts, and the environment checks rule out `debug` and `_ENV`
/// tricks that could reach the cell without one.
fn literal_locals(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    libs: &LibraryKnowledge,
) -> BTreeMap<VarId, Literal> {
    let mut candidates: Vec<(VarId, Expr)> = Vec::new();
    for function in &module.functions {
        collect_local_candidates(&function.body, defs, &mut candidates);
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
    out: &mut Vec<(VarId, Expr)>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Local { vars, values } => {
                for (index, var) in vars.iter().enumerate() {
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
            StmtKind::Do(inner) => collect_local_candidates(inner, defs, out),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches {
                    collect_local_candidates(body, defs, out);
                }
                if let Some(body) = else_block {
                    collect_local_candidates(body, defs, out);
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => collect_local_candidates(body, defs, out),
            _ => {}
        }
    }
}

/// Pure local functions that fold a stream element into an opcode.
///
/// A decoder is accepted only when its name is a `local` declaration whose
/// single write is the closure, it is not vararg and creates no nested closure.
/// The closure may capture outer locals only when the whole module proves each
/// captured cell has one write and that write is a literal, so binding that
/// literal is exact. A straight-line body of declarations and one return folds
/// through the closed constant domain; any other body is accepted only when the
/// sandbox purity proof shows it cannot observe or change state outside its
/// arguments and the tables it builds, and it must complete with one primitive
/// return.
#[derive(Default)]
struct DecoderFacts {
    decoders: BTreeMap<VarId, Decoder>,
}

/// One pure local closure the lift may call for a concrete literal argument
/// list.
struct Decoder {
    fid: FuncId,
    params: Vec<VarId>,
    upvalues: Vec<VarId>,
    /// The straight-line shape the closed constant evaluator folds directly.
    fast: Option<StaticBody>,
    /// The body passed the sandbox purity proof.
    sandboxed: bool,
    /// Interpreter steps every sandboxed decoder call of this pass may still
    /// consume, shared by all decoder closures.
    steps: Rc<Cell<u64>>,
    /// One sandboxed result per concrete argument list.
    cache: RefCell<BTreeMap<String, Option<Literal>>>,
}

/// Straight-line declarations followed by the one returned expression.
struct StaticBody {
    setup: Vec<(Vec<VarId>, Vec<Expr>)>,
    value: Expr,
}

/// Steps one sandboxed decoder call may consume before it gives up.
const DECODER_STEPS_PER_CALL: u64 = 1_000_000;
/// Total interpreter steps every sandboxed decoder call of one pass may
/// consume. The budget is shared, so a module with many decoder closures cannot
/// multiply the work of a single lift.
const MAX_DECODER_STEPS: u64 = 16_000_000;
/// Largest number of cached results per decoder closure.
const MAX_DECODER_CACHE: usize = 512;

impl DecoderFacts {
    fn collect(
        module: &Module,
        defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
        literals: &BTreeMap<VarId, Literal>,
        libs: &LibraryKnowledge,
    ) -> Self {
        let mut facts = DecoderFacts::default();
        let steps = Rc::new(Cell::new(MAX_DECODER_STEPS));
        for function in &module.functions {
            baka_analysis::walk::each_block(&function.body, &mut |block| {
                for stmt in &block.stmts {
                    let StmtKind::Local { vars, values } = &stmt.kind else {
                        continue;
                    };
                    for (index, var) in vars.iter().enumerate() {
                        let Some(Expr::Closure(gid)) = values.get(index) else {
                            continue;
                        };
                        // The declaration must be the binding's only write, so
                        // the name cannot denote any other function at a call.
                        let single = defs.get(var).is_some_and(|writes| {
                            matches!(writes.as_slice(), [Some(Expr::Closure(id))] if id == gid)
                        });
                        if !single {
                            continue;
                        }
                        let Some(decoder) = decoder_body(
                            module,
                            &module.functions[*gid as usize],
                            literals,
                            defs,
                            libs,
                            Rc::clone(&steps),
                        ) else {
                            continue;
                        };
                        facts.decoders.insert(*var, decoder);
                    }
                }
            });
        }
        facts
    }

    fn get(&self, var: VarId) -> Option<&Decoder> {
        self.decoders.get(&var)
    }
}

/// The body of a closure that can be folded for a concrete literal call.
///
/// A body that keeps the straight-line shape folds through the closed constant
/// evaluator directly. A body with a loop, a store or a branch is accepted for
/// the sandbox when [`crate::evalcalls::reusable_body_ok`] proves it cannot read
/// or write anything outside its literal arguments and the tables it builds.
/// Either way the closure must not be vararg, every captured cell must be a
/// proven literal and no nested closure may appear.
fn decoder_body(
    module: &Module,
    function: &Function,
    literals: &BTreeMap<VarId, Literal>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    libs: &LibraryKnowledge,
    steps: Rc<Cell<u64>>,
) -> Option<Decoder> {
    if function.vararg {
        return None;
    }
    // A captured cell is only closed when the module proves it never changes.
    // `literal_locals` already requires the binding's single write to be a
    // literal, so binding that literal is exact.
    if function
        .upvalues
        .iter()
        .any(|upvalue| !literals.contains_key(upvalue))
    {
        return None;
    }
    let mut nested = false;
    baka_analysis::walk::each_block_expr(&function.body, &mut |expr| {
        if matches!(expr, Expr::Closure(_)) {
            nested = true;
        }
    });
    if nested {
        return None;
    }
    let fast = static_body(function);
    let sandboxed = crate::evalcalls::reusable_body_ok(module, function, defs, libs);
    if fast.is_none() && !sandboxed {
        return None;
    }
    Some(Decoder {
        fid: function.id,
        params: function.params.clone(),
        upvalues: function.upvalues.clone(),
        fast,
        sandboxed,
        steps,
        cache: RefCell::new(BTreeMap::new()),
    })
}

/// A straight line of `local` declarations followed by one `return`.
fn static_body(function: &Function) -> Option<StaticBody> {
    let (last, setup) = function.body.stmts.split_last()?;
    let StmtKind::Return { values } = &last.kind else {
        return None;
    };
    let [value] = values.as_slice() else {
        return None;
    };
    // A call in return position expands to all of its values, and the decoder
    // call is substituted as one expression without its call-site context. A
    // body that returns a call therefore folds only through the sandbox, which
    // observes the actual return count and accepts exactly one value.
    if matches!(
        value,
        Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg
    ) {
        return None;
    }
    let mut declarations = Vec::with_capacity(setup.len());
    for stmt in setup {
        let StmtKind::Local { vars, values } = &stmt.kind else {
            return None;
        };
        // A shorter value list fills the trailing names with nil. That is exact
        // unless the last value could yield more than one value.
        if values.len() > vars.len()
            || (values.len() < vars.len()
                && matches!(
                    values.last(),
                    Some(Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg)
                ))
        {
            return None;
        }
        declarations.push((vars.clone(), values.clone()));
    }
    Some(StaticBody {
        setup: declarations,
        value: value.clone(),
    })
}

impl Decoder {
    /// The value the call yields for these concrete arguments.
    ///
    /// The closed constant evaluator is tried first because it is exact and
    /// cheap. When it refuses and the body passed the sandbox proof, the call
    /// runs in the MIR interpreter with its captured literals bound, so a body
    /// with a loop, a store or a branch folds too. Only a completed run with one
    /// primitive return is a value.
    fn eval(
        &self,
        args: &[Literal],
        literals: &BTreeMap<VarId, Literal>,
        libs: &LibraryKnowledge,
        module: &Module,
    ) -> Option<Literal> {
        if let Some(fast) = &self.fast {
            if let Some(value) = self.eval_static(fast, args, literals, libs) {
                return Some(value);
            }
        }
        if !self.sandboxed {
            return None;
        }
        self.eval_sandboxed(args, literals, module)
    }

    fn eval_static(
        &self,
        fast: &StaticBody,
        args: &[Literal],
        literals: &BTreeMap<VarId, Literal>,
        libs: &LibraryKnowledge,
    ) -> Option<Literal> {
        let mut body = fast.value.clone();
        let mut bindings: BTreeMap<VarId, Literal> = self
            .params
            .iter()
            .copied()
            .zip(args.iter().cloned())
            .collect();
        for upvalue in &self.upvalues {
            bindings.insert(*upvalue, literals.get(upvalue)?.clone());
        }
        // A declaration's value folds with everything bound before it. Lowering
        // gives every name a fresh VarId, so no value can read the name it
        // declares, and the statement's order therefore does not matter.
        for (vars, values) in &fast.setup {
            for (index, var) in vars.iter().enumerate() {
                let value = match values.get(index) {
                    Some(value) => {
                        let mut value = value.clone();
                        substitute_literals(&mut value, &bindings);
                        crate::const_eval::eval_with(&value, libs)?
                    }
                    None => Literal::Nil,
                };
                bindings.insert(*var, value);
            }
        }
        substitute_literals(&mut body, &bindings);
        crate::const_eval::eval_with(&body, libs)
    }

    /// Run the call in the MIR interpreter with its literal captures bound.
    ///
    /// [`crate::evalcalls::reusable_body_ok`] proved the body reads and writes
    /// nothing outside its arguments and the tables it builds, so a fresh
    /// sandbox sees the same stock globals the original run does. Only a
    /// completed run with no simulation note, no unsupported API and one
    /// primitive return is a value: a multi-value decoder could only be
    /// substituted in a single-value position, and the call site is not known
    /// here. The step budget is shared by every decoder call of this pass, so a
    /// body that loops cannot make the transform unbounded.
    fn eval_sandboxed(
        &self,
        args: &[Literal],
        literals: &BTreeMap<VarId, Literal>,
        module: &Module,
    ) -> Option<Literal> {
        let key = format!("{args:?}");
        if let Some(cached) = self.cache.borrow().get(&key) {
            return cached.clone();
        }
        let remaining = self.steps.get();
        if remaining == 0 {
            return None;
        }
        let mut captured = Vec::with_capacity(self.upvalues.len());
        for upvalue in &self.upvalues {
            captured.push((
                *upvalue,
                crate::evalcalls::literal_value(literals.get(upvalue)?),
            ));
        }
        let values: Vec<baka_runtime::Value> =
            args.iter().map(crate::evalcalls::literal_value).collect();
        let config = baka_runtime::RuntimeConfig {
            max_steps: remaining.min(DECODER_STEPS_PER_CALL),
            max_depth: 64,
            max_table_entries: 1_000_000,
            max_string_len: 4 * 1024 * 1024,
            trace: baka_runtime::TraceLevel::Off,
            capture_output: false,
            roblox: false,
            stable_strings: true,
            ..Default::default()
        };
        let result = baka_runtime::call_module_function_with_env(
            module,
            self.fid,
            values,
            &captured,
            &config,
        );
        self.steps.set(remaining.saturating_sub(result.steps));
        let value = if result.status == baka_runtime::RunStatus::Completed
            && result.simulated.is_empty()
            && result.unsupported.is_empty()
            && result.returns.len() == 1
        {
            crate::evalcalls::primitive_literal(&result.returns[0])
        } else {
            None
        };
        let mut cache = self.cache.borrow_mut();
        if cache.len() < MAX_DECODER_CACHE {
            cache.insert(key, value.clone());
        }
        value
    }
}

/// Evaluate an expression this iteration sees.
///
/// The per-iteration substitutions are applied first and every direct call to a
/// proven decoder is then replaced by the value its body computes for the
/// literal arguments. A decoded element therefore folds in the opcode read, in
/// a dispatch condition and in the counter advance, while a call the decoder
/// proof did not accept stays a call and the evaluation refuses.
fn eval_decoded(
    expr: &Expr,
    decoders: &DecoderFacts,
    module: &Module,
    counter: &Counter,
    read_var: VarId,
    value: i64,
    op: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
    streams: &StreamScope<'_>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_expr(&mut probe, counter, read_var, value, op, opcode, literals);
    fold_stream_reads(&mut probe, streams, libs);
    fold_decoder_calls(
        &mut probe, decoders, module, counter, read_var, value, op, opcode, literals, streams, libs,
    );
    crate::const_eval::eval_with(&probe, libs)
}

/// Replace every direct call to a proven decoder whose arguments fold.
///
/// A decoder may appear inside a larger comparison or arithmetic expression, so
/// the whole probe is rewritten bottom-up. A call whose arguments or body do not
/// fold is left in place; the outer evaluation then refuses.
fn fold_decoder_calls(
    expr: &mut Expr,
    decoders: &DecoderFacts,
    module: &Module,
    counter: &Counter,
    read_var: VarId,
    value: i64,
    op: VarId,
    opcode: i64,
    literals: &BTreeMap<VarId, Literal>,
    streams: &StreamScope<'_>,
    libs: &LibraryKnowledge,
) {
    // A call whose argument contains another decoder call only folds after the
    // inner one, so a bounded fixpoint handles the nesting.
    for _ in 0..4 {
        let mut changed = false;
        baka_analysis::walk::each_expr_mut(expr, &mut |e| {
            let Expr::Call { func, args } = e else {
                return;
            };
            let Expr::Var(var) = func.as_ref() else {
                return;
            };
            let Some(decoder) = decoders.get(*var) else {
                return;
            };
            if decoder.params.len() != args.len() {
                return;
            }
            let mut values = Vec::with_capacity(args.len());
            for arg in args.iter() {
                let Some(literal) = eval_iteration(
                    arg, counter, read_var, value, op, opcode, literals, streams, libs,
                ) else {
                    return;
                };
                values.push(literal);
            }
            let Some(result) = decoder.eval(&values, literals, libs, module) else {
                return;
            };
            *e = Expr::Const(result);
            changed = true;
        });
        if !changed {
            break;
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
    streams: &StreamScope<'_>,
    libs: &LibraryKnowledge,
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
        // The counter is a literal now, so a stream read at the counter or at
        // an operand derived from it folds in this second walk.
        baka_analysis::walk::each_stmt_expr_mut(stmt, &mut |expr| {
            fold_stream_reads(expr, streams, libs);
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
    module: &mut Module,
    fid: FuncId,
    block: &mut Block,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamFacts,
    cells: &CellFacts,
    handlers: &HandlerFacts,
    stats: &mut VmLiftStats,
) {
    // Nested loops are lifted first. An arm copied by an outer lift then holds
    // the already-specialised inner loop.
    for stmt in &mut block.stmts {
        match &mut stmt.kind {
            StmtKind::Do(inner) => lift_block(
                module, fid, inner, libs, captured, literals, decoders, streams, cells, handlers, stats,
            ),
            StmtKind::If { branches, else_block } => {
                for (_, body) in branches.iter_mut() {
                    lift_block(
                        module, fid, body, libs, captured, literals, decoders, streams, cells, handlers, stats,
                    );
                }
                if let Some(body) = else_block {
                    lift_block(
                        module, fid, body, libs, captured, literals, decoders, streams, cells, handlers, stats,
                    );
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::Repeat { body, .. }
            | StmtKind::NumericFor { body, .. }
            | StmtKind::GenericFor { body, .. } => lift_block(
                module, fid, body, libs, captured, literals, decoders, streams, cells, handlers, stats,
            ),
            _ => {}
        }
    }

    let mut index = 0;
    while index < block.stmts.len() {
        let span = block.stmts[index].span;
        let before = &block.stmts[..index];
        let scope = streams.scope(before);
        let lifted = match &block.stmts[index].kind {
            // A repeat loop tests its condition after the body; its recogniser
            // negates the test and proves the first iteration runs.
            StmtKind::While { cond, body } => lift_dispatch(
                module,
                fid,
                before,
                cond,
                body,
                span,
                libs,
                captured,
                literals,
                decoders,
                &scope,
                cells,
                handlers,
                false,
            ),
            StmtKind::Repeat { body, cond } => lift_dispatch(
                module,
                fid,
                before,
                cond,
                body,
                span,
                libs,
                captured,
                literals,
                decoders,
                &scope,
                cells,
                handlers,
                true,
            ),
            // A numeric `for` states the counter advance implicitly. It is the
            // same bounded loop once the bound and the step become a
            // condition and a shared tail; the advance is simulated but never
            // emitted because the loop variable is not visible afterwards.
            StmtKind::NumericFor {
                var,
                start,
                limit,
                step,
                body,
            } => lift_numeric_for(
                module,
                fid,
                before,
                *var,
                start,
                limit,
                step.as_ref(),
                body,
                span,
                libs,
                captured,
                literals,
                decoders,
                &scope,
                cells,
            ),
            _ => None,
        };
        let Some(lifted) = lifted else {
            index += 1;
            continue;
        };
        let (replacement, instructions, terminates) = lifted;
        let emitted = replacement.len();
        block.stmts.splice(index..=index, replacement);
        // A lifted loop that returns from the function leaves the rest of the
        // block unreachable, and a `return` has to be the last statement of its
        // block, so the dead tail is dropped.
        if terminates {
            block.stmts.truncate(index + emitted);
        }
        stats.loops += 1;
        stats.instructions += instructions;
        // Continue after the emitted copies so an arm's inner loop is not
        // lifted a second time (and so the next original statement after an
        // empty replacement is not skipped).
        index += emitted;
    }
}

/// Prove that a `repeat` body runs at least one iteration whose counter is in
/// the continuation range of its `until` test, so the pre-tested lift and the
/// original execute the same number of iterations.
///
/// `repeat <body> until <exit>` continues while the exit comparison is false.
/// A counter already outside that range would make the original run one body
/// execution that a condition-first trace never emits, so it refuses.
fn repeat_entry_holds(
    exit: &Expr,
    before: &[Statement],
    libs: &LibraryKnowledge,
    literals: &BTreeMap<VarId, Literal>,
    streams: &StreamScope<'_>,
) -> Option<()> {
    let (counter, cmp, bound_expr) = counter_condition(exit)?;
    let limit = counter_int(
        &eval_static_streams(bound_expr, literals, streams, libs)?,
        libs.luau,
    )?;
    let initial = match &counter {
        Counter::Var(var) => initial_counter(before, *var, literals, libs)?,
        Counter::Cell(cell) => initial_cell(before, cell, literals, libs)?,
    };
    let continues = match cmp {
        BinOp::Gt => initial <= limit,
        BinOp::Ge => initial < limit,
        BinOp::Lt => initial >= limit,
        BinOp::Le => initial > limit,
        _ => false,
    };
    if !continues {
        return None;
    }
    Some(())
}

/// Lift one dispatch loop in its plain or its guarded spelling.
///
/// The third value reports that the replacement ends by returning from the
/// enclosing function, so the statements after the loop are unreachable. A
/// `break` exit needs nothing: the lifted code reaches the same point by
/// falling out of the copied arms.
fn lift_dispatch(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
    handlers: &HandlerFacts,
    inverted: bool,
) -> Option<(Vec<Statement>, u64, bool)> {
    // A `repeat ... until <exit>` loop runs its body before the first test, so
    // it is only the equivalent condition-first loop when that first iteration
    // provably runs; a pre-tested trace would otherwise drop a body execution.
    let negated = if inverted {
        repeat_entry_holds(cond, before, libs, literals, streams)?;
        Some(crate::unroll::negate_comparison(cond)?)
    } else {
        None
    };
    let cond = negated.as_ref().unwrap_or(cond);
    if let Some((statements, instructions, stop)) = lift_loop(
        module, fid, before, cond, body, span, libs, captured, literals, decoders, streams, cells, handlers,
    ) {
        // A condition-first loop has no exit arm of its own, but one of its
        // arms may still return from the function.
        return Some((statements, instructions, stop == LiftStop::Return));
    }
    // A guarded loop is the same loop once the guard becomes its condition. A
    // guard can also precede a shared tail, so the tail recogniser is offered
    // the same body.
    if let Some((condition, rest, exit)) = guarded_loop(cond, body) {
        let lifted = lift_loop(
            module,
            fid,
            before,
            &condition,
            &rest,
            span,
            libs,
            captured,
            literals,
            decoders,
            streams,
            cells,
            handlers,
        )
        .or_else(|| {
            lift_tail_loop(
                module,
                fid,
                before,
                &condition,
                &rest,
                span,
                libs,
                captured,
                literals,
                decoders,
                streams,
                cells,
                true,
            )
        });
        if let Some((mut statements, instructions, stop)) = lifted {
            // A `return` exit is not the loop's own, so the lifted code keeps
            // it. An arm that returned already ends the function, so its exit
            // arm never runs.
            let terminates = match (stop, exit) {
                (LiftStop::Return, _) => true,
                (LiftStop::Bound, LoopExit::Return(statement)) => {
                    statements.push(statement);
                    true
                }
                _ => false,
            };
            return Some((statements, instructions, terminates));
        }
    }
    let (statements, instructions, stop) = lift_tail_loop(
        module, fid, before, cond, body, span, libs, captured, literals, decoders, streams, cells, true,
    )?;
    Some((statements, instructions, stop == LiftStop::Return))
}

/// Lift a numeric `for` over a literal instruction stream.
///
/// `for pc = 1, #code, 4 do ... end` is a bounded loop whose advance is
/// implicit. Once the start, limit and step are proven literals it is the same
/// shared-tail shape the while recogniser accepts: the condition is
/// `pc <= limit` for a positive step and `pc >= limit` for a negative one, and
/// the tail is `pc = pc + step`. The simulated advance is dropped from every
/// emitted arm because the for variable is not visible after the loop.
///
/// The body must have the tail shape: the read, exactly one `if` dispatch and
/// the shared tail. A handler table has no `if` and stays a loop. A captured,
/// parameter or foreign loop variable refuses, as does a non-integral or
/// overflowing bound and any arm that writes the variable.
fn lift_numeric_for(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    var: VarId,
    start: &Expr,
    limit: &Expr,
    step: Option<&Expr>,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
) -> Option<(Vec<Statement>, u64, bool)> {
    let binding = module.var(var);
    if binding.func != fid || binding.is_param || captured.contains(&var) {
        return None;
    }
    let start = counter_int(&eval_static_streams(start, literals, streams, libs)?, libs.luau)?;
    let limit = counter_int(
        &eval_static_streams(limit, literals, streams, libs)?,
        libs.luau,
    )?;
    let step = match step {
        Some(step) => {
            counter_int(&eval_static_streams(step, literals, streams, libs)?, libs.luau)?
        }
        None => 1,
    };
    if step == 0 {
        return None;
    }
    // At most MAX_INSTRUCTIONS additions are simulated, and every value stays
    // inside an i64. A bound outside this range could wrap before the budget
    // stops the trace, so it is left to the loop.
    const SAFE: u64 = 1 << 62;
    if start.unsigned_abs() > SAFE || limit.unsigned_abs() > SAFE || step.unsigned_abs() > SAFE {
        return None;
    }
    let condition = Expr::Binary {
        op: if step > 0 { BinOp::Le } else { BinOp::Ge },
        lhs: Box::new(Expr::Var(var)),
        rhs: Box::new(Expr::int(limit)),
    };
    let advance = Expr::Binary {
        op: BinOp::Add,
        lhs: Box::new(Expr::Var(var)),
        rhs: Box::new(Expr::int(step)),
    };
    let mut normalized = body.clone();
    normalized.stmts.push(Statement::new(
        StmtKind::Assign {
            targets: vec![Place::Var(var)],
            values: vec![advance],
        },
        span,
    ));
    let mut synthetic_before = before.to_vec();
    synthetic_before.push(Statement::new(
        StmtKind::Local {
            vars: vec![var],
            values: vec![Expr::int(start)],
        },
        span,
    ));
    lift_tail_loop(
        module,
        fid,
        &synthetic_before,
        &condition,
        &normalized,
        span,
        libs,
        captured,
        literals,
        decoders,
        streams,
        cells,
        false,
    )
    .map(|(statements, instructions, stop)| {
        (statements, instructions, stop == LiftStop::Return)
    })
}

/// How a lifted loop stopped: its counter left the range, so the exit arm
/// runs, or one of its arms broke out of the loop or returned from the
/// function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiftStop {
    Bound,
    Break,
    Return,
}

/// The statement a guarded loop's exit arm runs.
enum LoopExit {
    /// The loop ends and execution continues after it.
    Break,
    /// The enclosing function returns. The lift re-emits the statement.
    Return(Statement),
}

/// Classify a loop-exit arm. It must be exactly one `break` or `return`;
/// anything before the jump would be re-executed by the lift in a position the
/// original never runs.
fn loop_exit(block: &Block) -> Option<LoopExit> {
    let [only] = block.stmts.as_slice() else {
        return None;
    };
    match &only.kind {
        StmtKind::Break => Some(LoopExit::Break),
        StmtKind::Return { .. } => Some(LoopExit::Return(only.clone())),
        _ => None,
    }
}

/// The condition-first form of a guarded loop.
///
/// A `while true` loop states its exit in one of two ways, and both are the
/// same bounded loop as `while <condition> do <body> end`:
///
/// ```text
/// if <exit> then break end        -- a leading guard, before the body
/// <body>
/// ```
///
/// ```text
/// if <test> then <body> else <exit> end
/// ```
///
/// The guard must be the first statement, the choice must be the whole body,
/// the exit arm must be exactly one jump, and the condition must be a
/// comparison the counter proof understands; anything else is refused.
fn guarded_loop(cond: &Expr, body: &Block) -> Option<(Expr, Block, LoopExit)> {
    if !matches!(cond.as_const(), Some(Literal::Bool(true))) {
        return None;
    }
    let first = body.stmts.first()?;
    let StmtKind::If { branches, else_block } = &first.kind else {
        return None;
    };
    let [(test, then_body)] = branches.as_slice() else {
        return None;
    };
    // The choice form: one test selects between the body and the exit, so the
    // loop body is exactly that `if`.
    if let Some(else_body) = else_block {
        if body.stmts.len() != 1 {
            return None;
        }
        if let Some(exit) = loop_exit(then_body) {
            // `if <exit> then <jump> else <body> end` runs the body only while
            // the exit test is false.
            if else_body.stmts.is_empty() {
                return None;
            }
            return Some((
                crate::unroll::negate_comparison(test)?,
                else_body.clone(),
                exit,
            ));
        }
        let exit = loop_exit(else_body)?;
        // `if <test> then <body> else <jump> end` runs the body while the test
        // holds and jumps when it fails.
        if then_body.stmts.is_empty() {
            return None;
        }
        return Some((test.clone(), then_body.clone(), exit));
    }
    // The guard form: `if <exit> then <jump> end` before the body.
    let exit = loop_exit(then_body)?;
    let rest = Block {
        stmts: body.stmts[1..].to_vec(),
    };
    if rest.stmts.is_empty() {
        return None;
    }
    Some((crate::unroll::negate_comparison(test)?, rest, exit))
}

/// Recognise one dispatch loop. Everything is proven before a single statement
/// is emitted, so a refusal leaves the input untouched.
fn lift_loop(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
    handlers: &HandlerFacts,
) -> Option<(Vec<Statement>, u64, LiftStop)> {
    // A copied arm allocates bindings for its declarations while the iteration
    // list is being emitted. A refusal must leave the module exactly as it was,
    // so the bookkeeping is rolled back.
    let vars = module.vars.len();
    let lifted = lift_loop_inner(
        module, fid, before, cond, body, span, libs, captured, literals, decoders, streams, cells, handlers,
    );
    if lifted.is_none() {
        module.vars.truncate(vars);
    }
    lifted
}

fn lift_loop_inner(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
    handlers: &HandlerFacts,
) -> Option<(Vec<Statement>, u64, LiftStop)> {
    let (counter, cmp, bound_expr) = counter_condition(cond)?;
    // The orientation is the loop's own: an increasing counter is bounded
    // above (`pc <= #code`) and a decreasing one below (`state > 0`). The
    // simulation walks the counter value by value in either direction.
    // Equality cannot bound a loop that changes its counter.
    if !matches!(cmp, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return None;
    }
    let bound = counter_int(
        &eval_static_streams(bound_expr, literals, streams, libs)?,
        libs.luau,
    )?;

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
    let read_stmt = rest.first()?;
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

    let advance_place = match &counter {
        Counter::Var(var) => Place::Var(*var),
        Counter::Cell(cell) => cell.place(),
    };

    // The conditions and the read name the only mutable inputs. No arm may
    // write one of them: the simulation would no longer describe the loop. A
    // cell table is part of the relation so any other store into it is caught
    // before the advance.
    let mut relation: BTreeSet<VarId> = BTreeSet::new();
    collect_vars(read, &mut relation);
    collect_vars(bound_expr, &mut relation);
    relation.insert(read_var);
    relation.insert(*op);
    if let Counter::Cell(cell) = &counter {
        relation.insert(cell.table);
    }

    // The dispatch is either an explicit if chain or a handler table whose
    // selected closure is copied into one arm per opcode. Both become the same
    // guarded arm list, and everything after this point is shared. A handler
    // lookup may be the read itself (`local handler = ops[<key>]`) or the
    // local right after it (`local op = <read>; local handler = ops[op]`); the
    // expression whose value selects the arm is the opcode expression.
    let dispatch = rest.get(1)?;
    let read_is_handler = matches!(
        read,
        Expr::Index(obj, _)
            if matches!(obj.as_ref(), Expr::Var(table) if handlers.get(*table).is_some())
    );
    let (branches, else_block, strict_captures, synthesized, opcode_expr) = if read_is_handler
        || !matches!(&dispatch.kind, StmtKind::If { .. })
    {
        let (branches, opcode_expr) = synthesize_handler_arms(
            module,
            fid,
            before,
            read_var,
            *op,
            read,
            read_is_handler,
            &rest[1..],
            &counter,
            &advance_place,
            handlers,
            &relation,
            span,
        )?;
        (branches, None, false, true, opcode_expr)
    } else {
        // An explicit chain is the whole body after the read: a handler
        // lookup or any other trailing statement would be dropped, so the
        // shape must be exactly the read and the chain.
        if rest.len() != 2 {
            return None;
        }
        let StmtKind::If {
            branches,
            else_block,
        } = &dispatch.kind
        else {
            return None;
        };
        (branches.clone(), else_block.clone(), true, false, read.clone())
    };
    if branches.is_empty() {
        return None;
    }
    for (branch_cond, _) in &branches {
        collect_vars(branch_cond, &mut relation);
    }

    let mut arms = Vec::with_capacity(branches.len());
    for (branch_cond, arm) in branches {
        let terminal =
            checked_arm(&arm, &advance_place, &relation, captured, strict_captures)?;
        arms.push((branch_cond, arm, terminal));
    }
    // The final else is the last arm: it runs when every condition was false.
    // An else shape that is not a clean arm (for example an `error` call) is
    // left out; the lift then refuses only if the simulation reaches it.
    let fallback = else_block.as_ref().and_then(|arm| {
        checked_arm(arm, &advance_place, &relation, captured, strict_captures)
            .map(|end| (arm.clone(), end))
    });

    if let Counter::Cell(cell) = &counter {
        // The table must never escape and every write to the cell in the
        // module must be one of the terminal advances this lift reproduces;
        // any other store could move the counter behind the simulation's back.
        if cells.escaped(cell.table) {
            return None;
        }
        // A handler dispatch has one textual advance, the `pc = handler(pc)`
        // call every synthesized arm replaces; an explicit chain has one
        // advance statement per arm plus one in the else block.
        let advances = if synthesized {
            1
        } else {
            arms.iter()
                .filter(|arm| matches!(arm.2, ArmEnd::Advance))
                .count()
                + fallback
                    .as_ref()
                    .filter(|arm| matches!(arm.1, ArmEnd::Advance))
                    .is_some() as usize
        };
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
    let mut stop = LiftStop::Bound;
    let mut statements = 0usize;
    let mut value = initial;
    let mut instructions = 0u64;
    loop {
        let in_range = match cmp {
            BinOp::Lt => value < bound,
            BinOp::Le => value <= bound,
            BinOp::Gt => value > bound,
            BinOp::Ge => value >= bound,
            _ => false,
        };
        if !in_range {
            break;
        }
        if instructions as usize >= MAX_INSTRUCTIONS {
            return None;
        }
        let opcode = counter_int(
            &eval_decoded(
                &opcode_expr,
                decoders,
                module,
                &counter,
                read_var,
                value,
                u32::MAX,
                0,
                literals,
                streams,
                libs,
            )?,
            libs.luau,
        )?;

        // Evaluate the dispatch conditions in source order. The first true
        // branch is the arm the interpreter enters.
        let mut selected = None;
        for (branch_cond, arm, terminal) in &arms {
            let test = eval_decoded(
                branch_cond,
                decoders,
                module,
                &counter,
                read_var,
                value,
                *op,
                opcode,
                literals,
                streams,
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
                let advance = eval_decoded(
                    values.first()?,
                    decoders,
                    module,
                    &counter,
                    read_var,
                    value,
                    *op,
                    opcode,
                    literals,
                    streams,
                    libs,
                )?;
                let next = counter_int(&advance, libs.luau)?;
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
        substitute_iteration(
            &mut arm, &counter, read_var, value, *op, opcode, streams, libs,
        );
        // The same arm is emitted once per iteration, so every local it
        // declares needs its own binding per copy; a shared `VarId` declared
        // in two sibling blocks would let a later pass merge the values.
        fresh_arm_vars(module, fid, &mut arm)?;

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
        match terminal {
            ArmEnd::Break => {
                stop = LiftStop::Break;
                break;
            }
            ArmEnd::Return => {
                stop = LiftStop::Return;
                break;
            }
            ArmEnd::Advance => {}
        }
        value = next;
    }

    Some((emitted, instructions, stop))
}

/// One iteration's literal substitutions.
struct Iteration<'a, 's> {
    decoders: &'a DecoderFacts,
    module: &'a Module,
    counter: &'a Counter,
    read_var: VarId,
    value: i64,
    op: VarId,
    opcode: i64,
    literals: &'a BTreeMap<VarId, Literal>,
    streams: &'a StreamScope<'s>,
    libs: &'a LibraryKnowledge,
}

impl Iteration<'_, '_> {
    fn eval(&self, expr: &Expr) -> Option<Literal> {
        eval_decoded(
            expr,
            self.decoders,
            self.module,
            self.counter,
            self.read_var,
            self.value,
            self.op,
            self.opcode,
            self.literals,
            self.streams,
            self.libs,
        )
    }

    fn substitute(&self, block: &mut Block) {
        substitute_iteration(
            block,
            self.counter,
            self.read_var,
            self.value,
            self.op,
            self.opcode,
            self.streams,
            self.libs,
        );
    }
}

/// What a dispatch tree reaches. A block whose only statement is an `if` is
/// another level of the tree; anything else is a leaf.
enum Leaf<'a> {
    Empty,
    Block(&'a Block),
}

/// How a leaf ends: it falls through to the shared tail, leaves the loop, or
/// leaves the function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafEnd {
    Fall,
    Break,
    Return,
}

/// Walk one test of a dispatch tree. Branches are tried in source order, so the
/// tree selects the same leaf the interpreter would. An `if` without a matching
/// branch and without an `else` runs nothing.
fn descend_choice<'a>(statement: &'a Statement, it: &Iteration<'_, '_>) -> Option<Leaf<'a>> {
    let StmtKind::If {
        branches,
        else_block,
    } = &statement.kind
    else {
        return None;
    };
    for (condition, body) in branches {
        if it.eval(condition)?.truthy() {
            return descend(body, it);
        }
    }
    match else_block {
        Some(body) => descend(body, it),
        None => Some(Leaf::Empty),
    }
}

fn descend<'a>(block: &'a Block, it: &Iteration<'_, '_>) -> Option<Leaf<'a>> {
    if let [only] = block.stmts.as_slice() {
        if matches!(&only.kind, StmtKind::If { .. }) {
            return descend_choice(only, it);
        }
    }
    Some(Leaf::Block(block))
}

/// The counter named by a shared tail: its last statement stores one place.
fn tail_counter(body: &Block) -> Option<Counter> {
    let last = body.stmts.last()?;
    let StmtKind::Assign { targets, values } = &last.kind else {
        return None;
    };
    let [target] = targets.as_slice() else {
        return None;
    };
    let [_] = values.as_slice() else {
        return None;
    };
    match target {
        Place::Var(var) => Some(Counter::Var(*var)),
        Place::Index { obj, key } => {
            let Expr::Var(table) = obj else {
                return None;
            };
            let key = key.as_literal()?;
            normalize_key(&key)?;
            Some(Counter::Cell(Cell { table: *table, key }))
        }
        Place::Global(_) => None,
    }
}

fn leaf_end(block: &Block) -> LeafEnd {
    match block.stmts.last().map(|stmt| &stmt.kind) {
        Some(StmtKind::Return { .. }) => LeafEnd::Return,
        Some(StmtKind::Break) => LeafEnd::Break,
        _ => LeafEnd::Fall,
    }
}

fn collect_dispatch_conditions<'a>(statement: &'a Statement, out: &mut Vec<&'a Expr>) {
    let StmtKind::If {
        branches,
        else_block,
    } = &statement.kind
    else {
        return;
    };
    for (condition, body) in branches {
        out.push(condition);
        collect_tree_conditions(body, out);
    }
    if let Some(body) = else_block {
        collect_tree_conditions(body, out);
    }
}

fn collect_tree_conditions<'a>(block: &'a Block, out: &mut Vec<&'a Expr>) {
    if let [only] = block.stmts.as_slice() {
        if matches!(&only.kind, StmtKind::If { .. }) {
            collect_dispatch_conditions(only, out);
        }
    }
}

/// Check every leaf of a dispatch tree before anything is emitted.
fn check_dispatch(
    statement: &Statement,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
) -> Option<()> {
    let StmtKind::If {
        branches,
        else_block,
    } = &statement.kind
    else {
        return None;
    };
    for (_, body) in branches {
        check_tree(body, relation, captured)?;
    }
    if let Some(body) = else_block {
        check_tree(body, relation, captured)?;
    }
    Some(())
}

fn check_tree(
    block: &Block,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
) -> Option<()> {
    if let [only] = block.stmts.as_slice() {
        if matches!(&only.kind, StmtKind::If { .. }) {
            return check_dispatch(only, relation, captured);
        }
    }
    check_leaf(block, relation, captured)
}

/// A leaf falls through to the shared tail, so it may not carry a loop transfer
/// before its end, and it may not write anything the simulation depends on. A
/// trailing `return` or `break` is the leaf's own exit and is kept: it skips the
/// tail, exactly like the original iteration.
fn check_leaf(
    block: &Block,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
) -> Option<()> {
    let mut checked: &[Statement] = &block.stmts[..];
    if matches!(
        block.stmts.last().map(|stmt| &stmt.kind),
        Some(StmtKind::Return { .. }) | Some(StmtKind::Break)
    ) {
        checked = &block.stmts[..block.stmts.len() - 1];
    }
    let checked_block = Block {
        stmts: checked.to_vec(),
    };
    if assigns_any(&checked_block, relation) || has_loop_transfer(&checked_block) {
        return None;
    }
    let mut arm_vars = BTreeSet::new();
    crate::unroll::collect_body_vars(block, &mut arm_vars);
    if arm_vars.iter().any(|var| captured.contains(var)) {
        return None;
    }
    Some(())
}

/// Lift a dispatch loop whose arms fall through to one shared advance.
///
/// A hand-optimised interpreter pays for the counter advance once, after the
/// dispatch, instead of repeating it in every arm:
///
/// ```text
/// while pc <= #code do
///   local op = string.byte(code, pc)
///   if op < 3 then ... elseif op < 9 then ... else ... end
///   pc = pc + 1
/// end
/// ```
///
/// The dispatch may also be a binary range tree (`if op >= 42 then if op < 63
/// then ... end end`), and the loop may be written as `while true` whose leaves
/// leave the function by returning or the loop by breaking. The executed order
/// is still fully determined by the literal counter and the folded read, so
/// every reached leaf is emitted with the tail appended. A leaf that returns
/// ends the trace and the enclosing function; a leaf that breaks ends the trace
/// and falls through to the statements after the loop.
///
/// Rejection is unchanged: a read that does not fold, a condition that is not
/// closed, a leaf or tail statement that writes the counter, the stream or any
/// other input of the simulation refuses.
fn lift_tail_loop(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
    emit_advance: bool,
) -> Option<(Vec<Statement>, u64, LiftStop)> {
    let vars = module.vars.len();
    let lifted = lift_tail_loop_inner(
        module,
        fid,
        before,
        cond,
        body,
        span,
        libs,
        captured,
        literals,
        decoders,
        streams,
        cells,
        emit_advance,
    );
    if lifted.is_none() {
        module.vars.truncate(vars);
    }
    lifted
}

fn lift_tail_loop_inner(
    module: &mut Module,
    fid: FuncId,
    before: &[Statement],
    cond: &Expr,
    body: &Block,
    span: Span,
    libs: &LibraryKnowledge,
    captured: &BTreeSet<VarId>,
    literals: &BTreeMap<VarId, Literal>,
    decoders: &DecoderFacts,
    streams: &StreamScope<'_>,
    cells: &CellFacts,
    emit_advance: bool,
) -> Option<(Vec<Statement>, u64, LiftStop)> {
    // A shared tail is the whole point of this recogniser; the flat shape keeps
    // its own proof.
    if body.stmts.len() < 3 {
        return None;
    }
    // The loop is bounded by its condition (`while pc <= #code`) or by one of
    // its leaves (`while true do ... return ... end`).
    let (counter, bound, bound_expr) = match counter_condition(cond) {
        Some((counter, cmp, bound_expr)) => {
            if !matches!(cmp, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
                return None;
            }
            let limit = counter_int(
                &eval_static_streams(bound_expr, literals, streams, libs)?,
                libs.luau,
            )?;
            (counter, Some((cmp, limit)), Some(bound_expr))
        }
        None => {
            if !matches!(cond.as_const(), Some(Literal::Bool(true))) {
                return None;
            }
            (tail_counter(body)?, None, None)
        }
    };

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
    // The read, the dispatch and at least the shared advance.
    if rest.len() < 3 {
        return None;
    }
    let read_stmt = rest.first()?;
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
    let dispatch = &rest[1];
    let StmtKind::If { .. } = &dispatch.kind else {
        return None;
    };
    let tail = &rest[2..];
    let advance_place = match &counter {
        Counter::Var(var) => Place::Var(*var),
        Counter::Cell(cell) => cell.place(),
    };
    // The body's last statement is the one shared advance. It must store the
    // place the counter proof reads, or the two describe different loops.
    let advance = tail.last()?;
    let StmtKind::Assign { targets, values } = &advance.kind else {
        return None;
    };
    let [target] = targets.as_slice() else {
        return None;
    };
    if !same_place(target, &advance_place) {
        return None;
    }
    let [advance_expr] = values.as_slice() else {
        return None;
    };
    let tail_prefix = &tail[..tail.len() - 1];

    // Everything the simulation depends on. No leaf and no tail statement may
    // change one of these, so the trace stays the loop's own.
    let mut relation: BTreeSet<VarId> = BTreeSet::new();
    collect_vars(read, &mut relation);
    if let Some(bound_expr) = bound_expr {
        collect_vars(bound_expr, &mut relation);
    }
    let mut conditions: Vec<&Expr> = Vec::new();
    collect_dispatch_conditions(dispatch, &mut conditions);
    for condition in &conditions {
        collect_vars(condition, &mut relation);
    }
    relation.insert(read_var);
    relation.insert(*op);
    if let Counter::Cell(cell) = &counter {
        relation.insert(cell.table);
    }

    check_dispatch(dispatch, &relation, captured)?;
    let tail_prefix_block = Block {
        stmts: tail_prefix.to_vec(),
    };
    if assigns_any(&tail_prefix_block, &relation) || has_loop_transfer(&tail_prefix_block) {
        return None;
    }
    let mut tail_vars = BTreeSet::new();
    crate::unroll::collect_body_vars(&tail_prefix_block, &mut tail_vars);
    if tail_vars.iter().any(|var| captured.contains(var)) {
        return None;
    }

    if let Counter::Cell(cell) = &counter {
        // The cell must never escape and every store to it must be the single
        // shared advance this lift reproduces.
        if cells.escaped(cell.table)
            || count_cell_writes(body, cell) != 1
            || cells.writes(cell) != 1
        {
            return None;
        }
    }

    let initial = match cell_initial {
        Some(value) => value,
        None => initial_counter(before, read_var, literals, libs)?,
    };

    let mut emitted: Vec<Statement> = Vec::new();
    let mut stop = LiftStop::Bound;
    let mut statements = 0usize;
    let mut value = initial;
    let mut instructions = 0u64;
    loop {
        if let Some((cmp, limit)) = bound {
            let in_range = match cmp {
                BinOp::Lt => value < limit,
                BinOp::Le => value <= limit,
                BinOp::Gt => value > limit,
                BinOp::Ge => value >= limit,
                _ => false,
            };
            if !in_range {
                break;
            }
        }
        if instructions as usize >= MAX_INSTRUCTIONS {
            // An unbounded loop that has not left the function within the
            // budget cannot be specialised: the remaining iterations are
            // described by the loop itself.
            return None;
        }
        let opcode = counter_int(
            &eval_decoded(
                read,
                decoders,
                module,
                &counter,
                read_var,
                value,
                u32::MAX,
                0,
                literals,
                streams,
                libs,
            )?,
            libs.luau,
        )?;
        let iteration = Iteration {
            decoders,
            module,
            counter: &counter,
            read_var,
            value,
            op: *op,
            opcode,
            literals,
            streams,
            libs,
        };
        let leaf = descend_choice(dispatch, &iteration)?;
        let (mut arm, end) = match leaf {
            Leaf::Empty => (Block::default(), LeafEnd::Fall),
            Leaf::Block(block) => (block.clone(), leaf_end(block)),
        };
        if matches!(end, LeafEnd::Fall) {
            let next = counter_int(
                &eval_decoded(
                    advance_expr,
                    decoders,
                    module,
                    &counter,
                    read_var,
                    value,
                    *op,
                    opcode,
                    literals,
                    streams,
                    libs,
                )?,
                libs.luau,
            )?;
            iteration.substitute(&mut arm);
            let mut tail_copy = Block {
                stmts: tail_prefix.to_vec(),
            };
            iteration.substitute(&mut tail_copy);
            arm.stmts.extend(tail_copy.stmts);
            // A numeric `for` advances its variable implicitly and the binding
            // ends with the loop, so the simulated advance is not emitted
            // there. Every other loop keeps the literal counter write.
            if emit_advance {
                arm.stmts.push(Statement::new(
                    StmtKind::Assign {
                        targets: vec![advance_place.clone()],
                        values: vec![Expr::int(next)],
                    },
                    span,
                ));
            }
            value = next;
        } else {
            // A terminal leaf skips the tail. A `break` has no loop left to
            // leave, so it becomes a fall-through to the statements after the
            // replaced loop.
            iteration.substitute(&mut arm);
            if matches!(end, LeafEnd::Break) {
                arm.stmts.pop();
            }
        }
        // Every copy declares its own bindings; a shared `VarId` declared in
        // two sibling blocks would let a later pass merge the values.
        fresh_arm_vars(module, fid, &mut arm)?;

        let mut arm_vars = BTreeSet::new();
        crate::unroll::collect_body_vars(&arm, &mut arm_vars);
        statements += crate::unroll::count_statements(&arm) + usize::from(emit_advance);
        if statements > MAX_EMITTED_STATEMENTS {
            return None;
        }
        let declares_locals = arm_vars.iter().any(|var| *var != read_var && *var != *op);
        if declares_locals {
            emitted.push(Statement::new(StmtKind::Do(arm), span));
        } else {
            emitted.extend(arm.stmts);
        }
        instructions += 1;
        match end {
            LeafEnd::Break => {
                stop = LiftStop::Break;
                break;
            }
            LeafEnd::Return => {
                stop = LiftStop::Return;
                break;
            }
            LeafEnd::Fall => {}
        }
    }
    Some((emitted, instructions, stop))
}

/// Rewrite a handler-table dispatch into the same guarded arm list an explicit
/// if chain produces. Only the closures of a proven literal table can be
/// selected, so every handler becomes one `key == opcode` arm carrying the
/// handler body and its return value as the counter advance. The body is
/// copied into the loop's function, its parameter reads become reads of the
/// loop counter and its locals are re-homed. The returned expression is the
/// one the simulation evaluates for the opcode: the lookup key when the read
/// is the lookup itself, otherwise the read that produced the key.
fn synthesize_handler_arms(
    module: &Module,
    fid: FuncId,
    before: &[Statement],
    read_var: VarId,
    op: VarId,
    read: &Expr,
    read_is_handler: bool,
    tail: &[Statement],
    counter: &Counter,
    advance_place: &Place,
    handlers: &HandlerFacts,
    relation: &BTreeSet<VarId>,
    span: Span,
) -> Option<(Vec<(Expr, Block)>, Expr)> {
    // Form 1: the first local is the selected handler itself.
    //   local handler = ops[<key>]
    // Form 2: the first local is the opcode and the second the lookup.
    //   local op = <read>
    //   local handler = ops[<key>]
    let mut handler = op;
    let (key, opcode_expr, map, rest): (&Expr, Expr, &HandlerMap, &[Statement]) =
        if read_is_handler {
            let Expr::Index(obj, key) = read else {
                return None;
            };
            let Expr::Var(table) = obj.as_ref() else {
                return None;
            };
            let map = handlers.get(*table)?;
            if !handler_table_defined_before(before, *table, map) {
                return None;
            }
            (key.as_ref(), key.as_ref().clone(), map, tail)
        } else {
            let (handler_read, rest) = tail.split_first()?;
            let StmtKind::Local {
                vars: handler_vars,
                values: handler_values,
            } = &handler_read.kind
            else {
                return None;
            };
            let [candidate] = handler_vars.as_slice() else {
                return None;
            };
            let [Expr::Index(obj, key)] = handler_values.as_slice() else {
                return None;
            };
            let Expr::Var(table) = obj.as_ref() else {
                return None;
            };
            let map = handlers.get(*table)?;
            if !handler_table_defined_before(before, *table, map) {
                return None;
            }
            handler = *candidate;
            (key.as_ref(), read.clone(), map, rest)
        };
    let (guard, advance) = match rest {
        [advance] => (None, advance),
        [guard, advance] => (Some(guard), advance),
        _ => return None,
    };
    if let Some(guard) = guard {
        let StmtKind::If {
            branches,
            else_block,
        } = &guard.kind
        else {
            return None;
        };
        let [(condition, _)] = branches.as_slice() else {
            return None;
        };
        if else_block.is_some() {
            return None;
        }
        let Expr::Unary {
            op: UnOp::Not,
            operand,
        } = condition
        else {
            return None;
        };
        if !matches!(operand.as_ref(), Expr::Var(var) if *var == handler) {
            return None;
        }
    }
    let StmtKind::Assign { targets, values } = &advance.kind else {
        return None;
    };
    let [target] = targets.as_slice() else {
        return None;
    };
    if !same_place(target, advance_place) {
        return None;
    }
    let [Expr::Call { func, args }] = values.as_slice() else {
        return None;
    };
    let Expr::Var(callee) = func.as_ref() else {
        return None;
    };
    if *callee != handler {
        return None;
    }
    let [arg] = args.as_slice() else {
        return None;
    };
    if !matches!(arg, Expr::Var(var) if *var == read_var) && !counter.matches(arg) {
        return None;
    }

    // A handler copied into the loop's function can name an enclosing local
    // only when that exact binding is visible here. The loop body's own
    // locals shadow those names, so a handler global or captured name that
    // collides with one is refused. Handler-owned locals are re-homed, so they
    // introduce no shadowing of the surrounding code.
    let mut visible: BTreeMap<String, VarId> = BTreeMap::new();
    for param in &module.functions[fid as usize].params {
        visible.insert(module.var(*param).name.clone(), *param);
    }
    for stmt in before {
        if let StmtKind::Local { vars, .. } = &stmt.kind {
            for var in vars {
                visible.insert(module.var(*var).name.clone(), *var);
            }
        }
    }
    let shadowed: BTreeSet<String> = [read_var, op, handler]
        .iter()
        .map(|var| module.var(*var).name.clone())
        .collect();
    let mut forbidden = relation.clone();
    forbidden.insert(read_var);
    forbidden.insert(op);
    forbidden.insert(handler);

    let mut branches = Vec::with_capacity(map.handlers.len());
    for (value, handler_id) in &map.handlers {
        let (body, next) =
            handler_arm(module, fid, *handler_id, &visible, &shadowed, &forbidden, arg)?;
        let condition = Expr::Binary {
            op: BinOp::Eq,
            lhs: Box::new(key.clone()),
            rhs: Box::new(Expr::int(*value)),
        };
        let mut arm = Block::default();
        arm.stmts.push(Statement::new(StmtKind::Do(body), span));
        arm.stmts.push(Statement::new(
            StmtKind::Assign {
                targets: vec![advance_place.clone()],
                values: vec![next],
            },
            span,
        ));
        branches.push((condition, arm));
    }
    Some((branches, opcode_expr))
}

/// Copy one handler body into the loop's function. The handler must be a plain
/// single-return closure of the loop's function, every name it reads must be
/// visible at the loop, and it may not write the counter, the opcode, the
/// stream or a global. Its locals are re-homed so the printed names resolve to
/// fresh bindings owned by the loop's function.
fn handler_arm(
    module: &Module,
    fid: FuncId,
    hfid: FuncId,
    visible: &BTreeMap<String, VarId>,
    shadowed: &BTreeSet<String>,
    forbidden: &BTreeSet<VarId>,
    arg: &Expr,
) -> Option<(Block, Expr)> {
    let function = module.functions.get(hfid as usize)?;
    if function.parent != Some(fid) || function.params.len() != 1 || function.vararg {
        return None;
    }
    let param = function.params[0];
    let mut body = function.body.clone();

    // Exactly one return, as the last root statement, and no other control
    // transfer. A break, continue, goto or label could leave the copied body
    // in a place the original closure did not.
    let mut returns = 0usize;
    let mut unsafe_shape = false;
    baka_analysis::walk::each_block(&body, &mut |block| {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Return { .. } => returns += 1,
                StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Goto(_)
                | StmtKind::Label(_)
                | StmtKind::TypeAlias { .. } => unsafe_shape = true,
                _ => {}
            }
        }
    });
    if returns != 1 || unsafe_shape {
        return None;
    }
    let return_expr = match &body.stmts.last()?.kind {
        StmtKind::Return { values } => match values.as_slice() {
            [value] => value.clone(),
            _ => return None,
        },
        _ => return None,
    };

    // Only a plain function: a nested closure would capture the handler's
    // frame and cannot be re-homed by copying its statements. A captured or
    // global name must resolve to the same binding at the loop, so one that
    // the loop body shadows is refused and one the loop body cannot see is
    // refused too.
    let mut ok = true;
    baka_analysis::walk::each_block_expr(&body, &mut |expr| match expr {
        Expr::Closure(_) => ok = false,
        Expr::Var(var) => {
            if *var == param {
                return;
            }
            let owner = module.var(*var).func;
            if owner == hfid {
                return;
            }
            if owner != fid || visible.get(&module.var(*var).name) != Some(var) {
                ok = false;
            }
        }
        Expr::Global(name) => {
            // Copied into another function, an `error` call would report a
            // different stack position, so a handler that raises keeps its
            // dispatch call.
            if name.as_str() == "error"
                || visible.contains_key(name)
                || shadowed.contains(name)
            {
                ok = false;
            }
        }
        _ => {}
    });
    if !ok {
        return None;
    }

    // The copied body may write its own locals and a captured local that is
    // not part of the simulation. It may not write the counter, the opcode,
    // the stream or the handler table, and it may not store a global.
    let mut writes = true;
    baka_analysis::walk::each_block(&body, &mut |block| {
        for stmt in &block.stmts {
            let StmtKind::Assign { targets, .. } = &stmt.kind else {
                continue;
            };
            for target in targets {
                match target {
                    Place::Var(var) => {
                        let owner = module.var(*var).func;
                        if *var == param
                            || (owner == fid
                                && (forbidden.contains(var)
                                    || visible.get(&module.var(*var).name) != Some(var)))
                            || (owner != fid && owner != hfid)
                        {
                            writes = false;
                        }
                    }
                    Place::Global(_) => writes = false,
                    Place::Index { .. } => {}
                }
            }
        }
    });
    if !writes {
        return None;
    }

    // Planning is read-only: the copied body keeps the handler's own VarIds
    // and every emitted copy re-binds them in the loop's function
    // (fresh_arm_vars), so a refusal never allocates a binding.
    baka_analysis::walk::each_block_mut(&mut body, &mut |block| {
        for stmt in &mut block.stmts {
            baka_analysis::walk::each_stmt_expr_mut(stmt, &mut |expr| {
                if let Expr::Var(var) = expr {
                    if *var == param {
                        *expr = arg.clone();
                    }
                }
            });
        }
    });

    let mut next = return_expr;
    baka_analysis::walk::each_expr_mut(&mut next, &mut |expr| {
        if let Expr::Var(var) = expr {
            if *var == param {
                *expr = arg.clone();
            }
        }
    });
    body.stmts.pop();
    // A handler often advances through a temporary ("local npc = pc + 2;
    // return npc"). The simulation evaluates only the returned expression, so
    // a returned local is followed to its single declaration. A local written
    // more than once, or one whose declaration has no value, is not a literal
    // and refuses the handler.
    resolve_return_alias(&body, &mut next)?;
    Some((body, next))
}

/// Follow a returned local to the single declaration that writes it.
///
/// The handler body was already rewritten so its parameter reads name the
/// loop's counter expression. A returned binding that the body does not
/// declare is left alone: the caller's literal evaluation decides whether it
/// is the counter, a proven literal or something runtime-dependent. A body
/// local with exactly one declaration is substituted so the terminal value can
/// fold; any second write makes the binding non-literal.
fn resolve_return_alias(body: &Block, next: &mut Expr) -> Option<()> {
    for _ in 0..8 {
        let Expr::Var(var) = next else {
            return Some(());
        };
        let var = *var;
        let mut init: Option<Expr> = None;
        let mut writes = 0usize;
        baka_analysis::walk::each_block(body, &mut |block| {
            for stmt in &block.stmts {
                match &stmt.kind {
                    StmtKind::Local { vars, values } => {
                        for (slot, declared) in vars.iter().enumerate() {
                            if *declared == var {
                                writes += 1;
                                init = values.get(slot).cloned();
                            }
                        }
                    }
                    StmtKind::Assign { targets, .. } => {
                        for target in targets {
                            if matches!(target, Place::Var(written) if *written == var) {
                                writes += 1;
                            }
                        }
                    }
                    StmtKind::NumericFor { var: binding, .. } => {
                        if *binding == var {
                            writes += 1;
                        }
                    }
                    StmtKind::GenericFor { vars, .. } => {
                        if vars.contains(&var) {
                            writes += 1;
                        }
                    }
                    _ => {}
                }
            }
        });
        match writes {
            0 => return Some(()),
            1 => *next = init?,
            _ => return None,
        }
    }
    None
}

/// Give every variable the arm declares its own binding.
///
/// One arm is emitted once per iteration it runs, so the same declaration
/// appears in several sibling scopes. Reusing one `VarId` for all of them
/// would describe one variable with several declarations, which a scope
/// analysis may merge; a fresh binding per copy keeps the declarations apart
/// exactly as the original loop's repeated block entry did.
///
/// Only declarations *inside* the arm are renamed. A reference to a binding
/// declared outside it (a register table, the stream, the counter) keeps its
/// identity: that is the state the copied statements must still read and
/// write. No copy can be inside a closure, because a handler body may not
/// create one and an explicit arm that captures its own local is refused.
fn fresh_arm_vars(module: &mut Module, fid: FuncId, arm: &mut Block) -> Option<()> {
    let mut declared: BTreeSet<VarId> = BTreeSet::new();
    baka_analysis::walk::each_block(arm, &mut |block| {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Local { vars, .. } => declared.extend(vars.iter().copied()),
                StmtKind::NumericFor { var, .. } => {
                    declared.insert(*var);
                }
                StmtKind::GenericFor { vars, .. } => declared.extend(vars.iter().copied()),
                _ => {}
            }
        }
    });
    let mut fresh: BTreeMap<VarId, VarId> = BTreeMap::new();
    for var in declared {
        let source = module.vars.get(var as usize)?.clone();
        let id = u32::try_from(module.vars.len()).ok()?;
        module.vars.push(Var {
            id,
            name: source.name,
            func: fid,
            is_param: false,
            synthetic: source.synthetic,
            ty: source.ty,
            hint: source.hint,
            decl_span: source.decl_span,
        });
        fresh.insert(var, id);
    }
    if fresh.is_empty() {
        return Some(());
    }
    baka_analysis::walk::each_block_mut(arm, &mut |block| {
        for stmt in &mut block.stmts {
            match &mut stmt.kind {
                StmtKind::Local { vars, .. } => {
                    for var in vars {
                        if let Some(next) = fresh.get(var) {
                            *var = *next;
                        }
                    }
                }
                StmtKind::Assign { targets, .. } => {
                    for target in targets {
                        if let Place::Var(var) = target {
                            if let Some(next) = fresh.get(var) {
                                *var = *next;
                            }
                        }
                    }
                }
                StmtKind::NumericFor { var, .. } => {
                    if let Some(next) = fresh.get(var) {
                        *var = *next;
                    }
                }
                StmtKind::GenericFor { vars, .. } => {
                    for var in vars {
                        if let Some(next) = fresh.get(var) {
                            *var = *next;
                        }
                    }
                }
                _ => {}
            }
        }
    });
    baka_analysis::walk::each_block_mut(arm, &mut |block| {
        for stmt in &mut block.stmts {
            baka_analysis::walk::each_stmt_expr_mut(stmt, &mut |expr| {
                if let Expr::Var(var) = expr {
                    if let Some(next) = fresh.get(var) {
                        *expr = Expr::Var(*next);
                    }
                }
            });
        }
    });
    Some(())
}

/// Validate one arm before it can be selected: it must end in exactly one
/// advance, break or return, and may not write an input the simulation holds
/// constant or escape through a goto, label or nested break.
fn checked_arm(
    arm: &Block,
    advance: &Place,
    relation: &BTreeSet<VarId>,
    captured: &BTreeSet<VarId>,
    strict_captures: bool,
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
    // A synthesized handler arm references the state its closure captured
    // (registers, constants, the stream). Those bindings are the ones the
    // inlined body names, so copying the statements preserves them; only the
    // terminal advance must be a closed literal, and the simulation evaluates
    // it before the arm is accepted. An explicit arm keeps the stricter rule.
    if strict_captures && arm_vars.iter().any(|var| captured.contains(var)) {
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
    streams: &StreamScope<'_>,
    libs: &LibraryKnowledge,
) -> Option<Literal> {
    let mut probe = expr.clone();
    substitute_expr(&mut probe, counter, read_var, value, op, opcode, literals);
    fold_stream_reads(&mut probe, streams, libs);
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
    let block = Block { stmts: vec![stmt.clone()] };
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
