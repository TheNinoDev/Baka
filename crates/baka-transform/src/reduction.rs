//! Order-independent table reductions.
//!
//! Lua leaves the order of `pairs`/`next` unspecified, and Luau generalized
//! iteration has the same freedom, so a pass that executes such a loop in the
//! sandbox and bakes its result into the output must prove that the result is
//! the same in *every* order. This module recognises one general shape that
//! satisfies that proof:
//!
//! ~~~lua
//! local total = 0
//! for k, v in pairs(t) do
//!   total = total + v
//! end
//! ~~~
//!
//! The same shape with `for k, v in t` (Luau generalized iteration) is
//! recognised as well; the single non-call expression is still accepted only
//! when the subject is a fresh literal table or a parameter bound to one.
//! The accumulator must be a local with exactly two writes (the integer
//! initializer and the loop update), the update must be one associative and
//! commutative integer operation (`+`, `*`, `&`, `|`, `~`), and the other
//! operand must be a pure function of the current entry. After the loop, the
//! runtime type of the accumulator is a certificate: an `Int` result means every
//! value was an integer, because an integer operation never widens to a float.
//! Since every order visits the same elements, the same multiset of integer
//! values is folded in every order, and integer arithmetic modulo 2^64 is
//! associative and commutative.
//!
//! The subject must be a fresh local table with a single constructor definition,
//! no closure capture, and no escaping use: every remaining reference after the
//! sanctioned loop is the object of an index. A table that is only indexed
//! cannot be handed a metatable whose `__pairs`/`__index`/`__len` would redefine
//! iteration or reads.
//!
//! Everything else is refused: a reassigned accumulator, an addend that reads
//! the accumulator, a non-integer initializer, calls inside the addend, a
//! non-integer-capable reduction (division, subtraction, concatenation,
//! comparisons), or a loaded chunk (its frame is not watched).

use baka_ir::*;
use baka_parser::BinOp;
use baka_runtime::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug)]
pub(crate) struct PairsReduction {
    pub accumulator: VarId,
    pub subject: VarId,
    pub op: BinOp,
}

impl PairsReduction {
    /// Whether the final accumulator value proves the fold is independent of
    /// iteration order.
    fn certified(
        &self,
        value: Option<&Value>,
        monotone: &BTreeSet<VarId>,
    ) -> bool {
        certified_value(value, self.op, self.accumulator, monotone)
    }
}

/// The runtime certificate for one recognised reduction.
///
/// A Lua integer result proves every addend was an integer, because integer
/// arithmetic never widens to a float and wraps modulo 2^64 associatively. A
/// Luau accumulator is a double even when every entry is an integer, so the
/// runtime also records whether every value written to the accumulator was a
/// non-negative exact integer and the value never decreased. Under that
/// witness the fold is a sum of non-negative integers whose every partial
/// result is exact, hence commutative despite floating-point addition not
/// being associative in general. Multiplication is not covered: a different
/// order can overflow the exact range at an intermediate step even when the
/// observed order stayed inside it.
pub(crate) fn certified_value(
    value: Option<&Value>,
    op: BinOp,
    accumulator: VarId,
    monotone: &BTreeSet<VarId>,
) -> bool {
    match value {
        Some(Value::Int(_)) => true,
        Some(Value::Num(n)) => {
            op == BinOp::Add
                && monotone.contains(&accumulator)
                && *n >= 0.0
                && n.is_finite()
                && n.fract() == 0.0
                && *n <= 9_007_199_254_740_992.0
        }
        _ => false,
    }
}

/// Locals captured by any closure in the module. A captured accumulator could
/// be observed with an intermediate value that depends on the iteration order,
/// and a captured subject could be given a metatable through a helper.
pub(crate) fn captured(module: &Module) -> BTreeSet<VarId> {
    module
        .functions
        .iter()
        .flat_map(|function| function.upvalues.iter().copied())
        .collect()
}

/// Recognise the loop shape. `defs` comes from the module-wide definition
/// collector in `crate::library`.
pub(crate) fn recognize(
    exprs: &[Expr],
    body: &Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> Option<PairsReduction> {
    // A main-chunk subject must be a fresh table from one constructor: no
    // parameter or library table can sneak in a `__pairs` metamethod.
    recognize_with(exprs, body, captured, defs, &|subject| {
        matches!(defs.get(&subject).map(Vec::as_slice), Some([Some(Expr::Table(_))]))
    })
}

/// Recognise a reduction whose subject is a parameter of the enclosing
/// closure. The parameter must be bound only by the call itself (no writes in
/// the body), and the caller must pass a freshly constructed literal table.
/// This is used by the call evaluator, which executes the closure with
/// concrete literal arguments in the sandbox and reads the returned `Int` as
/// the certificate.
pub(crate) fn recognize_parameter(
    exprs: &[Expr],
    body: &Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    params: &[VarId],
) -> Option<PairsReduction> {
    recognize_with(exprs, body, captured, defs, &|subject| {
        params.contains(&subject)
            && matches!(defs.get(&subject).map(Vec::as_slice), Some([None]))
    })
}

fn recognize_with(
    exprs: &[Expr],
    body: &Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    subject_ok: &dyn Fn(VarId) -> bool,
) -> Option<PairsReduction> {
    let subject = iteration_subject(exprs)?;
    let [statement] = body.stmts.as_slice() else {
        return None;
    };
    let StmtKind::Assign { targets, values } = &statement.kind else {
        return None;
    };
    let [Place::Var(accumulator)] = targets.as_slice() else {
        return None;
    };
    let [Expr::Binary { op, lhs, rhs }] = values.as_slice() else {
        return None;
    };
    // Only associative and commutative integer operations: the fold order is
    // unobservable modulo 2^64.
    if !matches!(
        op,
        BinOp::Add | BinOp::Mul | BinOp::BAnd | BinOp::BOr | BinOp::BXor
    ) {
        return None;
    }
    let addend = match (lhs.as_ref(), rhs.as_ref()) {
        (Expr::Var(v), other) if v == accumulator => other,
        (other, Expr::Var(v)) if v == accumulator => other,
        _ => return None,
    };
    if *accumulator == subject {
        return None;
    }
    // Exactly the integer initializer and the loop update. Any other write
    // (before or after the loop) would make the final type uninformative.
    let writes = defs.get(accumulator)?;
    if writes.len() != 2 {
        return None;
    }
    match writes.first()? {
        Some(Expr::Const(Literal::Int(_))) => {}
        // In Luau every numeral lowers to a double, so an integer-shaped
        // initializer is a `Num` there. Certification still happens at runtime;
        // acceptance here only means the shape can be a reduction.
        Some(Expr::Const(Literal::Num(n)))
            if n.is_finite() && n.fract() == 0.0 => {}
        _ => return None,
    }
    if !subject_ok(subject) {
        return None;
    }
    if captured.contains(accumulator) || captured.contains(&subject) {
        return None;
    }
    if !addend_ok(addend, *accumulator) {
        return None;
    }
    Some(PairsReduction {
        accumulator: *accumulator,
        subject,
        op: *op,
    })
}

/// A closure whose only iteration is a parameter-subject reduction and whose
/// return value is that accumulator.
pub(crate) struct HelperReduction {
    /// The body with the sanctioned iterator expression cleared, for the
    /// remaining purity scans. The executed module keeps the real loop.
    pub sanitized: Block,
    /// The reduction the helper performs, used to read and validate the
    /// runtime certificate of the evaluated return value.
    pub accumulator: VarId,
    pub op: BinOp,
}

/// Prove that `fid` is a decoder helper of the shape
///
/// ~~~lua
/// local function total(t)
///   local s = 0
///   for k, v in pairs(t) do s = s + v end
///   return s
/// end
/// ~~~
///
/// The returned `Int` is the runtime certificate: an integer addition never
/// widens to a float, so every entry was an exact integer and the fold is
/// order-independent. A helper that returns anything but the accumulator, has
/// a second loop or writes the subject is refused.
pub(crate) fn helper_reduction(
    module: &Module,
    fid: FuncId,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    captured: &BTreeSet<VarId>,
) -> Option<HelperReduction> {
    let function = module.functions.get(fid as usize)?;
    if function.vararg || function.params.is_empty() {
        return None;
    }
    // The final statement must return the accumulator itself. If the helper
    // transforms the sum (or returns something else) the runtime value is not
    // a certificate for the fold.
    let StmtKind::Return { values } = &function.body.stmts.last()?.kind else {
        return None;
    };
    let [Expr::Var(accumulator)] = values.as_slice() else {
        return None;
    };
    // Exactly one top-level iterator, and it must be the sanctioned shape.
    let mut loop_index = None;
    let mut reduction = None;
    for (index, statement) in function.body.stmts.iter().enumerate() {
        if let StmtKind::GenericFor { exprs, body, .. } = &statement.kind {
            let found = recognize_parameter(exprs, body, captured, defs, &function.params)?;
            if found.accumulator != *accumulator || loop_index.replace(index).is_some() {
                return None;
            }
            reduction = Some(found);
        }
    }
    let loop_index = loop_index?;
    let reduction = reduction?;
    let mut sanitized = function.body.clone();
    if let StmtKind::GenericFor { exprs, .. } = &mut sanitized.stmts[loop_index].kind {
        exprs.clear();
    }
    Some(HelperReduction {
        sanitized,
        accumulator: reduction.accumulator,
        op: reduction.op,
    })
}

/// `pairs(t)`, its desugared `next, t` form, or Luau generalized iteration
/// over a table value. A single non-call expression is only produced for a
/// generalized loop; `recognize_with` still requires the subject to be a fresh
/// literal table or a parameter whose caller passes one, so an iterator
/// function kept in a variable can never satisfy the proof.
fn iteration_subject(exprs: &[Expr]) -> Option<VarId> {
    match exprs {
        [Expr::Call { func, args }] => match (func.as_ref(), args.as_slice()) {
            (Expr::Global(name), [Expr::Var(table)]) if name == "pairs" => Some(*table),
            _ => None,
        },
        [Expr::Global(name), Expr::Var(table)] if name == "next" => Some(*table),
        [Expr::Global(name), Expr::Var(table), Expr::Const(Literal::Nil)] if name == "next" => {
            Some(*table)
        }
        [Expr::Var(table)] => Some(*table),
        _ => None,
    }
}

/// An expression whose value for one entry is independent of the iteration
/// order and of the accumulator. Calls, closures, globals, constructors and
/// varargs are refused: they either have effects, create identity, or need
/// runtime state this proof does not cover.
fn addend_ok(e: &Expr, accumulator: VarId) -> bool {
    match e {
        Expr::Const(_) => true,
        Expr::Var(v) => *v != accumulator,
        Expr::Index(obj, key) => addend_ok(obj, accumulator) && addend_ok(key, accumulator),
        Expr::Unary { operand, .. } => addend_ok(operand, accumulator),
        Expr::Binary { lhs, rhs, .. } => addend_ok(lhs, accumulator) && addend_ok(rhs, accumulator),
        Expr::FastPow { base, .. } => addend_ok(base, accumulator),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => addend_ok(inner, accumulator),
        Expr::IfExpr {
            cond,
            then_body,
            else_body,
        } => {
            addend_ok(cond, accumulator)
                && addend_ok(then_body, accumulator)
                && addend_ok(else_body, accumulator)
        }
        Expr::Global(_)
        | Expr::Closure(_)
        | Expr::Table(_)
        | Expr::Call { .. }
        | Expr::MethodCall { .. }
        | Expr::Vararg
        | Expr::Interp(_) => false,
    }
}

/// Every recognised reduction in the main chunk, nested blocks included.
/// Reductions inside helper functions are not collected; even when their own
/// accumulation is order-independent, their frame is not watched and the
/// certificate cannot be read.
pub(crate) fn shapes(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> Vec<PairsReduction> {
    let captured = captured(module);
    let mut out = Vec::new();
    shapes_block(
        &module.functions[module.main as usize].body,
        &captured,
        defs,
        &mut out,
    );
    out
}

fn shapes_block(
    block: &Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    out: &mut Vec<PairsReduction>,
) {
    for statement in &block.stmts {
        match &statement.kind {
            StmtKind::GenericFor { exprs, body, .. } => {
                if let Some(reduction) = recognize(exprs, body, captured, defs) {
                    out.push(reduction);
                }
                shapes_block(body, captured, defs, out);
            }
            StmtKind::Do(inner) => shapes_block(inner, captured, defs, out),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    shapes_block(inner, captured, defs, out);
                }
                if let Some(inner) = else_block {
                    shapes_block(inner, captured, defs, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                shapes_block(body, captured, defs, out)
            }
            StmtKind::NumericFor { body, .. } => shapes_block(body, captured, defs, out),
            _ => {}
        }
    }
}

/// Clear the iterator expression of every loop whose shape is recognised. The
/// empty list is the internal marker [`crate::program::portable_generic_for`]
/// accepts as already sanctioned; it cannot be produced by the parser. This is
/// only applied to a probe clone used for the purity scan, never to the module
/// that is executed.
pub(crate) fn neutralize_all(
    block: &mut Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) {
    neutralize(block, None, captured, defs)
}

fn neutralize(
    block: &mut Block,
    sanctioned: Option<&BTreeSet<VarId>>,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) {
    for statement in &mut block.stmts {
        match &mut statement.kind {
            StmtKind::GenericFor { exprs, body, .. } => {
                if let Some(reduction) = recognize(exprs, body, captured, defs) {
                    if sanctioned.map_or(true, |set| set.contains(&reduction.subject)) {
                        exprs.clear();
                    }
                }
                neutralize(body, sanctioned, captured, defs);
            }
            StmtKind::Do(inner) => neutralize(inner, sanctioned, captured, defs),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    neutralize(inner, sanctioned, captured, defs);
                }
                if let Some(inner) = else_block {
                    neutralize(inner, sanctioned, captured, defs);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                neutralize(body, sanctioned, captured, defs)
            }
            StmtKind::NumericFor { body, .. } => neutralize(body, sanctioned, captured, defs),
            _ => {}
        }
    }
}

/// Subjects with at least one use that is not the object of an index.
///
/// `block` must be a clone whose recognised iterator expressions were cleared
/// first, so the sanctioned `pairs(t)` argument is gone. What remains of a
/// subject is either an index receiver (`t[k]`, `t.x`) or an escaping use
/// (`f(t)`, `{ t }`, `t:m()`). Counting is exact: every `Expr::Var(subject)`
/// node is visited once, and an index receiver is additionally counted as one
/// index object.
pub(crate) fn escaped_subjects(
    block: &Block,
    subjects: &BTreeSet<VarId>,
) -> BTreeSet<VarId> {
    let mut uses: BTreeMap<VarId, usize> = BTreeMap::new();
    let mut receivers: BTreeMap<VarId, usize> = BTreeMap::new();
    baka_analysis::walk::each_block_expr(block, &mut |e| match e {
        Expr::Var(v) if subjects.contains(v) => *uses.entry(*v).or_default() += 1,
        Expr::Index(obj, _) => {
            if let Expr::Var(v) = obj.as_ref() {
                if subjects.contains(v) {
                    *receivers.entry(*v).or_default() += 1;
                }
            }
        }
        _ => {}
    });
    subjects
        .iter()
        .copied()
        .filter(|subject| {
            uses.get(subject).copied().unwrap_or(0) != receivers.get(subject).copied().unwrap_or(0)
        })
        .collect()
}

// -- order-independent table construction -----------------------------------

/// A fresh table filled by an order-independent `pairs` loop:
///
/// ~~~lua
/// local source = { a = 1, b = 2 }
/// local out = {}
/// for k, v in pairs(source) do
///   out[k] = v * 2
/// end
/// ~~~
///
/// Every iteration writes one key of `out` and the written value is a pure
/// function of that entry, so the final mapping is the same in every order.
/// When the write is keyed by the entry value (`out[v] = k`, the inverse-map
/// idiom), the subject's values must be pairwise distinct literals so the
/// writes still target distinct keys. `out` is a fresh local table and may be
/// read or written only by index; any other use would expose the iteration
/// order or the table identity.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BuildReduction {
    pub subject: VarId,
    pub output: VarId,
}

/// One loop shape the whole-program pass may execute without an iteration
/// order assumption.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LoopReduction {
    Fold(PairsReduction),
    Build(BuildReduction),
}

impl LoopReduction {
    pub(crate) fn subject(&self) -> VarId {
        match self {
            LoopReduction::Fold(reduction) => reduction.subject,
            LoopReduction::Build(reduction) => reduction.subject,
        }
    }

    /// The pair that identifies this exact loop's effect: the watched
    /// accumulator for a fold, the filled table for a build.
    pub(crate) fn key(&self) -> (VarId, VarId) {
        match self {
            LoopReduction::Fold(reduction) => (reduction.subject, reduction.accumulator),
            LoopReduction::Build(reduction) => (reduction.subject, reduction.output),
        }
    }
}

/// A recognised loop and its position among all generic-for statements in a
/// preorder walk, so the clearing probe can identify the same statement in a
/// clone without relying on source spans (synthetic statements may share one).
pub(crate) struct ProgramLoop {
    pub index: usize,
    pub reduction: LoopReduction,
}

/// Every order-independent loop in the main chunk, nested blocks included.
/// Fold entries are certified at runtime; build entries are certified by their
/// construction proof. The caller still filters a subject that escapes.
pub(crate) fn program_shapes(
    module: &Module,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> Vec<ProgramLoop> {
    let captured = captured(module);
    let root = &module.functions[module.main as usize].body;
    let mut out = Vec::new();
    let mut index = 0usize;
    program_shapes_block(root, root, &captured, defs, &mut index, &mut out);
    out
}

fn program_shapes_block(
    block: &Block,
    root: &Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    index: &mut usize,
    out: &mut Vec<ProgramLoop>,
) {
    for statement in &block.stmts {
        match &statement.kind {
            StmtKind::GenericFor { vars, exprs, body } => {
                let position = *index;
                *index += 1;
                let reduction = if let Some(fold) = recognize(exprs, body, captured, defs) {
                    Some(LoopReduction::Fold(fold))
                } else {
                    recognize_build(exprs, body, vars, captured, defs, root)
                        .map(LoopReduction::Build)
                };
                if let Some(reduction) = reduction {
                    out.push(ProgramLoop {
                        index: position,
                        reduction,
                    });
                }
                program_shapes_block(body, root, captured, defs, index, out);
            }
            StmtKind::Do(inner) => program_shapes_block(inner, root, captured, defs, index, out),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    program_shapes_block(inner, root, captured, defs, index, out);
                }
                if let Some(inner) = else_block {
                    program_shapes_block(inner, root, captured, defs, index, out);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                program_shapes_block(body, root, captured, defs, index, out)
            }
            StmtKind::NumericFor { body, .. } => {
                program_shapes_block(body, root, captured, defs, index, out)
            }
            _ => {}
        }
    }
}

/// Recognise a build loop and prove that the filled table never escapes as a
/// bare value. `root` is the whole main chunk, because the table may be read
/// after the loop.
fn recognize_build(
    exprs: &[Expr],
    body: &Block,
    vars: &[VarId],
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    root: &Block,
) -> Option<BuildReduction> {
    let build = recognize_build_shape(exprs, body, vars, captured, defs)?;
    let (uses, receivers) = output_uses(root, build.output);
    match uses.checked_sub(receivers)? {
        0 => {}
        1 => {
            // The only permitted bare use is returning the table itself. A
            // bare use anywhere else could observe the table object, its
            // identity or a structural property that depends on insertion
            // order.
            let last = root.stmts.last()?;
            let StmtKind::Return { values } = &last.kind else {
                return None;
            };
            if !matches!(values.as_slice(), [Expr::Var(v)] if *v == build.output) {
                return None;
            }
        }
        _ => return None,
    }
    Some(build)
}

/// The structural half of the build proof, without the use scan. The clearing
/// probe reuses it because it runs on a mutable block.
fn recognize_build_shape(
    exprs: &[Expr],
    body: &Block,
    vars: &[VarId],
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> Option<BuildReduction> {
    let subject = iteration_subject(exprs)?;
    let [statement] = body.stmts.as_slice() else {
        return None;
    };
    let StmtKind::Assign { targets, values } = &statement.kind else {
        return None;
    };
    let [Place::Index { obj, key }] = targets.as_slice() else {
        return None;
    };
    let [value] = values.as_slice() else {
        return None;
    };
    let Expr::Var(output) = obj else {
        return None;
    };
    let output = *output;
    let Expr::Var(key_var) = key else {
        return None;
    };
    let key_var = *key_var;
    let position = vars.iter().position(|v| *v == key_var)?;
    // The first loop variable is the pair key. Keying by the value needs the
    // subject's values to be pairwise distinct; a literal constructor proves
    // that for the inverse-map idiom, anything else does not.
    if position > 1 || (position == 1 && !distinct_entry_values(subject, defs)) {
        return None;
    }
    if output == subject || key_var == output {
        return None;
    }
    if !matches!(
        defs.get(&subject).map(Vec::as_slice),
        Some([Some(Expr::Table(_))])
    ) {
        return None;
    }
    if !matches!(
        defs.get(&output).map(Vec::as_slice),
        Some([Some(Expr::Table(_))])
    ) {
        return None;
    }
    if captured.contains(&subject) || captured.contains(&output) {
        return None;
    }
    // The stored value must be a pure function of this entry. Reading the
    // output would see earlier entries; calls, globals, constructors, varargs
    // and closures either have effects or create identity.
    if !addend_ok(value, output) {
        return None;
    }
    Some(BuildReduction { subject, output })
}

/// Count uses of `output` and how many of them are the receiver of an index.
/// The difference is the number of bare uses, which the caller restricts to a
/// final return. A store target (`out[k] = v`) is an index receiver as well;
/// the expression walker visits its receiver and key but not the target place,
/// so those receivers are counted separately.
fn output_uses(block: &Block, output: VarId) -> (usize, usize) {
    let mut uses = 0;
    let mut receivers = 0;
    baka_analysis::walk::each_block_expr(block, &mut |e| match e {
        Expr::Var(v) if *v == output => uses += 1,
        Expr::Index(obj, _) => {
            if matches!(obj.as_ref(), Expr::Var(v) if *v == output) {
                receivers += 1;
            }
        }
        _ => {}
    });
    baka_analysis::walk::each_block(block, &mut |inner| {
        for statement in &inner.stmts {
            if let StmtKind::Assign { targets, .. } = &statement.kind {
                for target in targets {
                    if let Place::Index { obj: Expr::Var(v), .. } = target {
                        if *v == output {
                            receivers += 1;
                        }
                    }
                }
            }
        }
    });
    (uses, receivers)
}

/// Whether every value in the subject's literal constructor is a distinct
/// primitive. Two equal values would become the same output key, so the last
/// iteration would win and the result would depend on the order.
fn distinct_entry_values(
    subject: VarId,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) -> bool {
    let Some([Some(Expr::Table(entries))]) = defs.get(&subject).map(Vec::as_slice) else {
        return false;
    };
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    for entry in entries {
        let value = match entry {
            TableEntry::Value(value) | TableEntry::Named { value, .. } => value,
            TableEntry::Indexed { value, .. } => value,
        };
        let Expr::Const(literal) = value else {
            return false;
        };
        let Some(identity) = key_identity(literal) else {
            return false;
        };
        if !seen.insert(identity) {
            return false;
        }
    }
    true
}

/// The identity a literal has as a table key. An integral float and an integer
/// with the same value are the same key in Lua, so both use the integer form;
/// a nil or NaN key raises at runtime and refuses the proof.
fn key_identity(literal: &Literal) -> Option<Vec<u8>> {
    let mut identity = Vec::new();
    match literal {
        Literal::Nil => return None,
        Literal::Bool(value) => {
            identity.push(b'b');
            identity.push(u8::from(*value));
        }
        Literal::Str(bytes) => {
            identity.push(b's');
            identity.extend_from_slice(bytes);
        }
        Literal::Int(value) => {
            identity.push(b'i');
            identity.extend_from_slice(&value.to_le_bytes());
        }
        Literal::Num(value) => {
            if !value.is_finite() {
                return None;
            }
            if let Some(int) = baka_ir::num::float_to_int(*value) {
                identity.push(b'i');
                identity.extend_from_slice(&int.to_le_bytes());
            } else {
                identity.push(b'n');
                identity.extend_from_slice(&value.to_bits().to_le_bytes());
            }
        }
    }
    Some(identity)
}

/// Clear every loop that is order-independent by shape. Used for the escape
/// scan, which must not count the sanctioned iterator argument itself.
pub(crate) fn neutralize_program_all(
    block: &mut Block,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) {
    let mut index = 0usize;
    neutralize_program(block, None, captured, defs, &mut index)
}

/// Clear only the loops whose exact sanctioned effect is recorded in the span
/// map. Used for the purity probe, so a refused loop still fails the scan.
pub(crate) fn neutralize_program_sanctioned(
    block: &mut Block,
    sanctioned: &BTreeMap<usize, (VarId, VarId)>,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
) {
    let mut index = 0usize;
    neutralize_program(block, Some(sanctioned), captured, defs, &mut index)
}

fn neutralize_program(
    block: &mut Block,
    sanctioned: Option<&BTreeMap<usize, (VarId, VarId)>>,
    captured: &BTreeSet<VarId>,
    defs: &BTreeMap<VarId, Vec<Option<Expr>>>,
    index: &mut usize,
) {
    for statement in &mut block.stmts {
        match &mut statement.kind {
            StmtKind::GenericFor { vars, exprs, body } => {
                let position = *index;
                *index += 1;
                let key = if let Some(fold) = recognize(exprs, body, captured, defs) {
                    Some((fold.subject, fold.accumulator))
                } else {
                    recognize_build_shape(exprs, body, vars, captured, defs)
                        .map(|build| (build.subject, build.output))
                };
                if let Some(key) = key {
                    if sanctioned.map_or(true, |map| {
                        map.get(&position).copied() == Some(key)
                    }) {
                        exprs.clear();
                    }
                }
                neutralize_program(body, sanctioned, captured, defs, index);
            }
            StmtKind::Do(inner) => neutralize_program(inner, sanctioned, captured, defs, index),
            StmtKind::If { branches, else_block } => {
                for (_, inner) in branches {
                    neutralize_program(inner, sanctioned, captured, defs, index);
                }
                if let Some(inner) = else_block {
                    neutralize_program(inner, sanctioned, captured, defs, index);
                }
            }
            StmtKind::While { body, .. } | StmtKind::Repeat { body, .. } => {
                neutralize_program(body, sanctioned, captured, defs, index)
            }
            StmtKind::NumericFor { body, .. } => {
                neutralize_program(body, sanctioned, captured, defs, index)
            }
            _ => {}
        }
    }
}

/// Every fold must present its runtime certificate; a build is certified by
/// its construction proof.
pub(crate) fn certified_program(
    watched: &BTreeMap<VarId, Value>,
    monotone: &BTreeSet<VarId>,
    loops: &[ProgramLoop],
) -> bool {
    loops.iter().all(|entry| match &entry.reduction {
        LoopReduction::Fold(reduction) => {
            reduction.certified(watched.get(&reduction.accumulator), monotone)
        }
        LoopReduction::Build(_) => true,
    })
}

