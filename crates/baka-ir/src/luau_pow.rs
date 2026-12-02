//! Reproduce the Luau compiler's constant-power classification.
//!
//! Luau is one of the rare languages whose floating-point results depend on
//! whether the compiler knew the exponent. `compileExprBinary` emits `LOP_POWK`
//! whenever the right operand is a compile-time constant, and that opcode
//! evaluates `x ^ 2` as `x * x`, `x ^ 3` as `x * x * x` and `x ^ 0.5` as
//! `sqrt(x)` instead of calling `pow`. The products differ from `pow` in the
//! last bit, which is observable through the shortest-round-trip printer.
//!
//! Two details matter for fidelity:
//!
//! * a constant exponent produced by a constant expression or by a local with
//!   a constant initialiser is still a constant (`x ^ (1 + 2)`, `x ^ k`);
//! * when *both* operands are compile-time constants the constant folder in
//!   the reference compiler evaluates the whole expression with `pow` before
//!   the VM ever runs, so that spelling must keep plain `pow`.
//!
//! A local is a compile-time constant only if it has one declaration with an
//! initialiser and is never assigned anywhere, including inside a nested
//! closure. That is the reference compiler's `Variable::written` rule. A local
//! that is assigned (even to the same value) loses the classification, which
//! is why `local k; k = 3; x ^ k` uses `pow`.
//!
//! The pass runs after lowering on the whole module, so closures see the same
//! binding identities as their enclosing chunk.

use std::collections::{BTreeMap, HashMap, HashSet};

use baka_parser::{BinOp, Language, UnOp};

use crate::mir::*;
use crate::num::{luau_float_idiv, luau_float_mod};

/// Rewrite the module in place when it is Luau. A Lua module is untouched:
/// Lua 5.4 evaluates `^` with `pow` in every position.
pub(crate) fn classify(module: &mut Module) {
    if module.language != Language::Luau {
        return;
    }

    let mut declarations: HashMap<VarId, Expr> = HashMap::new();
    let mut written: HashSet<VarId> = HashSet::new();
    for function in &module.functions {
        for param in &function.params {
            written.insert(*param);
        }
        scan_block(&function.body, &mut declarations, &mut written);
    }

    // Resolve initialisers through other constant locals until nothing new is
    // known. A declaration that refers to a non-constant local stays unknown.
    //
    // A table initialiser is deliberately not recorded: the reference only
    // treats a table local as constant after `buildTableConstantMap` proves it
    // never escapes or mutates, so a read through the local must stay unknown
    // rather than assume the literal's contents still hold.
    let mut constants: HashMap<VarId, Constant> = HashMap::new();
    loop {
        let mut changed = false;
        for (var, value) in &declarations {
            if written.contains(var) || constants.contains_key(var) {
                continue;
            }
            match evaluate(value, &constants) {
                Some(Constant::Table(_)) | None => {}
                Some(constant) => {
                    constants.insert(*var, constant);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    for function in &mut module.functions {
        rewrite_block(&mut function.body, &constants);
    }
}

fn scan_block(block: &Block, declarations: &mut HashMap<VarId, Expr>, written: &mut HashSet<VarId>) {
    for statement in &block.stmts {
        match &statement.kind {
            StmtKind::Local { vars, values } => {
                for (index, var) in vars.iter().enumerate() {
                    if let Some(value) = values.get(index) {
                        declarations.insert(*var, value.clone());
                    }
                }
            }
            StmtKind::Assign { targets, .. } => {
                for target in targets {
                    if let Place::Var(var) = target {
                        written.insert(*var);
                    }
                }
            }
            StmtKind::Do(inner) => scan_block(inner, declarations, written),
            StmtKind::If { branches, else_block } => {
                for (_, branch) in branches {
                    scan_block(branch, declarations, written);
                }
                if let Some(block) = else_block {
                    scan_block(block, declarations, written);
                }
            }
            StmtKind::While { body, .. } => scan_block(body, declarations, written),
            StmtKind::Repeat { body, .. } => scan_block(body, declarations, written),
            StmtKind::NumericFor { var, body, .. } => {
                written.insert(*var);
                scan_block(body, declarations, written);
            }
            StmtKind::GenericFor { vars, body, .. } => {
                written.extend(vars.iter().copied());
                scan_block(body, declarations, written);
            }
            StmtKind::Expr(_)
            | StmtKind::Return { .. }
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Goto(_)
            | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => {}
        }
    }
}

/// A compile-time constant, mirroring the reference folder's `Constant` for
/// the value kinds a source expression can produce.
///
/// Tables are modelled only when they are written as a literal and every entry
/// is a constant with a non-empty string key, which is exactly when
/// `ConstantVisitor::analyze` records a `Type_Table` constant. That matters
/// because a constant table is truthful and folds `not {}`, `{} and 3` and
/// `{} == {}`, and because `({a = 3}).a` is a numeric exponent.
///
/// Two bounds remain, both deliberate:
///
/// * a table read through a local is never modelled, because the reference
///   only does that for a local that provably never escapes or mutates
///   (`buildTableConstantMap`), and this pass does not repeat that escape
///   analysis;
/// * vector constants and library-member constants are not modelled either.
///
/// In those cases the pass reports "unknown", which keeps the power on the
/// plain `pow` path instead of guessing a value the reference folder may not
/// have known.
#[derive(Clone)]
enum Constant {
    Nil,
    Bool(bool),
    Number(f64),
    Str(Vec<u8>),
    Table(BTreeMap<Vec<u8>, Constant>),
}

impl Constant {
    fn truthful(&self) -> bool {
        !matches!(self, Constant::Nil | Constant::Bool(false))
    }
}

/// The value the reference compiler's constant folder proves for an expression.
///
/// This mirrors `ConstantVisitor::analyze` in `ConstantFolding.cpp`: literals,
/// reads of non-written constant locals, unary minus, `#` on a literal string,
/// numeric arithmetic, string concatenation below the reference 4096-byte
/// limit, comparisons, `and`/`or`, if-expressions, interpolated strings and
/// string indexing of a constant table literal. Calls, reads of a table local
/// and every other dynamic operation stay unknown, so the classification never
/// assumes a value the reference interpreter would have to compute at run
/// time. That distinction is what keeps `x ^ math.floor(3.7)` on the `pow`
/// path, exactly like the reference.
fn evaluate(expression: &Expr, constants: &HashMap<VarId, Constant>) -> Option<Constant> {
    let number = |value: &Expr| match evaluate(value, constants)? {
        Constant::Number(number) => Some(number),
        _ => None,
    };
    match expression {
        Expr::Const(Literal::Nil) => Some(Constant::Nil),
        Expr::Const(Literal::Bool(flag)) => Some(Constant::Bool(*flag)),
        Expr::Const(Literal::Int(value)) => Some(Constant::Number(*value as f64)),
        Expr::Const(Literal::Num(value)) => Some(Constant::Number(*value)),
        Expr::Const(Literal::Str(text)) => Some(Constant::Str(text.clone())),
        Expr::Var(var) => constants.get(var).cloned(),
        Expr::Unary { op: UnOp::Not, operand } => {
            Some(Constant::Bool(!evaluate(operand, constants)?.truthful()))
        }
        Expr::Unary { op: UnOp::Neg, operand } => Some(Constant::Number(-number(operand)?)),
        // `#` on a literal string is a byte count in the reference folder.
        Expr::Unary { op: UnOp::Len, operand } => match evaluate(operand, constants)? {
            Constant::Str(text) => Some(Constant::Number(text.len() as f64)),
            _ => None,
        },
        Expr::Unary { .. } => None,
        Expr::Binary { op, lhs, rhs } => match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::IDiv | BinOp::Mod
            | BinOp::Pow => {
                let left = number(lhs)?;
                let right = number(rhs)?;
                let result = match op {
                    BinOp::Add => left + right,
                    BinOp::Sub => left - right,
                    BinOp::Mul => left * right,
                    BinOp::Div => left / right,
                    BinOp::IDiv => luau_float_idiv(left, right),
                    BinOp::Mod => luau_float_mod(left, right),
                    BinOp::Pow => left.powf(right),
                    _ => return None,
                };
                Some(Constant::Number(result))
            }
            BinOp::Concat => {
                let Constant::Str(left) = evaluate(lhs, constants)? else {
                    return None;
                };
                let Constant::Str(right) = evaluate(rhs, constants)? else {
                    return None;
                };
                if left.len() + right.len() > 4096 {
                    return None;
                }
                let mut joined = left;
                joined.extend_from_slice(&right);
                Some(Constant::Str(joined))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let left = number(lhs)?;
                let right = number(rhs)?;
                let result = match op {
                    BinOp::Lt => left < right,
                    BinOp::Le => left <= right,
                    BinOp::Gt => left > right,
                    _ => left >= right,
                };
                Some(Constant::Bool(result))
            }
            BinOp::Eq | BinOp::Ne => {
                let left = evaluate(lhs, constants)?;
                let right = evaluate(rhs, constants)?;
                // `constantsEqual` is false across types and between two
                // distinct table constants. Two table literals are always
                // distinct nodes, and a table reached through a local is never
                // modelled here, so distinct tables are the only case that can
                // occur and `false` is exact.
                let equal = match (&left, &right) {
                    (Constant::Nil, Constant::Nil) => true,
                    (Constant::Bool(a), Constant::Bool(b)) => a == b,
                    (Constant::Number(a), Constant::Number(b)) => a == b,
                    (Constant::Str(a), Constant::Str(b)) => a == b,
                    _ => false,
                };
                Some(Constant::Bool(if *op == BinOp::Eq { equal } else { !equal }))
            }
            // `and`/`or` fold on a constant left operand even when the other
            // branch is dynamic; only the value actually selected matters.
            BinOp::And => {
                let left = evaluate(lhs, constants)?;
                if left.truthful() {
                    evaluate(rhs, constants)
                } else {
                    Some(left)
                }
            }
            BinOp::Or => {
                let left = evaluate(lhs, constants)?;
                if left.truthful() {
                    Some(left)
                } else {
                    evaluate(rhs, constants)
                }
            }
            _ => None,
        },
        // A literal table is constant when every entry has a constant value
        // and a non-empty string key, exactly like `ConstantVisitor`'s table
        // branch. A positional entry, a nested table, a dynamic key or a
        // duplicate key leaves the whole constructor unknown.
        Expr::Table(entries) => {
            let mut props = BTreeMap::new();
            for entry in entries {
                let (key, value) = match entry {
                    TableEntry::Named { name, value } => (name.clone(), value),
                    TableEntry::Indexed { key, value } => match evaluate(key, constants)? {
                        Constant::Str(text) => (text, value),
                        _ => return None,
                    },
                    TableEntry::Value(_) => return None,
                };
                if key.is_empty() {
                    return None;
                }
                match evaluate(value, constants)? {
                    Constant::Table(_) => return None,
                    constant => {
                        if props.insert(key, constant).is_some() {
                            return None;
                        }
                    }
                }
            }
            Some(Constant::Table(props))
        }
        // `t.a` and `t["a"]` on a constant table read the recorded property.
        // A property the constructor does not contain is unknown, not nil.
        Expr::Index(obj, key) => {
            let Constant::Table(props) = evaluate(obj, constants)? else {
                return None;
            };
            let Constant::Str(text) = evaluate(key, constants)? else {
                return None;
            };
            if text.is_empty() {
                return None;
            }
            props.get(&text).cloned()
        }
        // Parentheses only truncate multiple returns and assertions do not
        // change a value the folder already proved.
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => evaluate(inner, constants),
        Expr::IfExpr { cond, then_body, else_body } => {
            if evaluate(cond, constants)?.truthful() {
                evaluate(then_body, constants)
            } else {
                evaluate(else_body, constants)
            }
        }
        // Interpolation folds only when every embedded expression is a string
        // constant of bounded size, matching `foldInterpString`.
        Expr::Interp(parts) => {
            let mut out = Vec::new();
            for part in parts {
                match part {
                    InterpPartIr::Str(text) => out.extend_from_slice(text),
                    InterpPartIr::Expr(inner) => match evaluate(inner, constants)? {
                        Constant::Str(text) => out.extend_from_slice(&text),
                        _ => return None,
                    },
                }
                if out.len() > 4096 {
                    return None;
                }
            }
            Some(Constant::Str(out))
        }
        _ => None,
    }
}

fn rewrite_block(block: &mut Block, constants: &HashMap<VarId, Constant>) {
    for statement in &mut block.stmts {
        match &mut statement.kind {
            StmtKind::Local { values, .. } => {
                for value in values {
                    rewrite_expr(value, constants);
                }
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    if let Place::Index { obj, key } = target {
                        rewrite_expr(obj, constants);
                        rewrite_expr(key, constants);
                    }
                }
                for value in values {
                    rewrite_expr(value, constants);
                }
            }
            StmtKind::Expr(expression) => rewrite_expr(expression, constants),
            StmtKind::Do(inner) => rewrite_block(inner, constants),
            StmtKind::If { branches, else_block } => {
                for (condition, branch) in branches {
                    rewrite_expr(condition, constants);
                    rewrite_block(branch, constants);
                }
                if let Some(block) = else_block {
                    rewrite_block(block, constants);
                }
            }
            StmtKind::While { cond, body } => {
                rewrite_expr(cond, constants);
                rewrite_block(body, constants);
            }
            StmtKind::Repeat { body, cond } => {
                rewrite_block(body, constants);
                rewrite_expr(cond, constants);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                rewrite_expr(start, constants);
                rewrite_expr(limit, constants);
                if let Some(step) = step {
                    rewrite_expr(step, constants);
                }
                rewrite_block(body, constants);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for expression in exprs {
                    rewrite_expr(expression, constants);
                }
                rewrite_block(body, constants);
            }
            StmtKind::Return { values } => {
                for value in values {
                    rewrite_expr(value, constants);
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

fn rewrite_expr(expression: &mut Expr, constants: &HashMap<VarId, Constant>) {
    match expression {
        Expr::Index(obj, key) => {
            rewrite_expr(obj, constants);
            rewrite_expr(key, constants);
        }
        Expr::Call { func, args } => {
            rewrite_expr(func, constants);
            for arg in args {
                rewrite_expr(arg, constants);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            rewrite_expr(obj, constants);
            for arg in args {
                rewrite_expr(arg, constants);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(value) | TableEntry::Named { value, .. } => {
                        rewrite_expr(value, constants)
                    }
                    TableEntry::Indexed { key, value } => {
                        rewrite_expr(key, constants);
                        rewrite_expr(value, constants);
                    }
                }
            }
        }
        Expr::Binary { op, lhs, rhs } => {
            rewrite_expr(lhs, constants);
            rewrite_expr(rhs, constants);
            if *op == BinOp::Pow {
                let exponent = match evaluate(rhs, constants) {
                    Some(Constant::Number(number)) => FastPowKind::from_exponent(number),
                    _ => None,
                };
                if let Some(kind) = exponent {
                    // A numeric constant base is folded by the reference
                    // compiler with `pow` before the VM runs, so it must stay
                    // a plain binary expression. A non-number constant base
                    // still reaches `POWK` and takes the generic `pow` path at
                    // run time, which the node models by falling back.
                    if !matches!(evaluate(lhs, constants), Some(Constant::Number(_))) {
                        let base = std::mem::replace(lhs.as_mut(), Expr::Const(Literal::Nil));
                        *expression = Expr::FastPow { base: Box::new(base), kind };
                    }
                }
            }
        }
        Expr::Unary { operand, .. } => rewrite_expr(operand, constants),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => rewrite_expr(inner, constants),
        Expr::IfExpr { cond, then_body, else_body } => {
            rewrite_expr(cond, constants);
            rewrite_expr(then_body, constants);
            rewrite_expr(else_body, constants);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let InterpPartIr::Expr(inner) = part {
                    rewrite_expr(inner, constants);
                }
            }
        }
        Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg | Expr::FastPow { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Count how a source was classified: which powers kept the plain `pow`
    /// path and which became a constant-power node.
    #[derive(Default)]
    struct Powers {
        fast: Vec<FastPowKind>,
        plain: Vec<f64>,
    }

    fn classify(source: &str, language: Language) -> Powers {
        let chunk = baka_parser::parse(source).unwrap();
        let module = crate::lower_chunk_as(&chunk, language).unwrap();
        let mut out = Powers::default();
        for function in &module.functions {
            walk_block(&function.body, &mut out);
        }
        out
    }

    fn walk_block(block: &Block, out: &mut Powers) {
        for statement in &block.stmts {
            match &statement.kind {
                StmtKind::Local { values, .. } => {
                    for value in values {
                        walk_expr(value, out);
                    }
                }
                StmtKind::Assign { targets, values } => {
                    for target in targets {
                        if let Place::Index { obj, key } = target {
                            walk_expr(obj, out);
                            walk_expr(key, out);
                        }
                    }
                    for value in values {
                        walk_expr(value, out);
                    }
                }
                StmtKind::Expr(e) => walk_expr(e, out),
                StmtKind::Do(inner) => walk_block(inner, out),
                StmtKind::If { branches, else_block } => {
                    for (condition, inner) in branches {
                        walk_expr(condition, out);
                        walk_block(inner, out);
                    }
                    if let Some(inner) = else_block {
                        walk_block(inner, out);
                    }
                }
                StmtKind::While { cond, body } => {
                    walk_expr(cond, out);
                    walk_block(body, out);
                }
                StmtKind::Repeat { body, cond } => {
                    walk_block(body, out);
                    walk_expr(cond, out);
                }
                StmtKind::NumericFor { start, limit, step, body, .. } => {
                    walk_expr(start, out);
                    walk_expr(limit, out);
                    if let Some(step) = step {
                        walk_expr(step, out);
                    }
                    walk_block(body, out);
                }
                StmtKind::GenericFor { exprs, body, .. } => {
                    for e in exprs {
                        walk_expr(e, out);
                    }
                    walk_block(body, out);
                }
                StmtKind::Return { values } => {
                    for value in values {
                        walk_expr(value, out);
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

    fn walk_expr(e: &Expr, out: &mut Powers) {
        match e {
            Expr::FastPow { base, kind } => {
                out.fast.push(*kind);
                walk_expr(base, out);
            }
            Expr::Binary { op: BinOp::Pow, lhs, rhs } => {
                out.plain.push(match rhs.as_ref() {
                    Expr::Const(Literal::Num(n)) => *n,
                    _ => f64::NAN,
                });
                walk_expr(lhs, out);
                walk_expr(rhs, out);
            }
            Expr::Binary { lhs, rhs, .. } => {
                walk_expr(lhs, out);
                walk_expr(rhs, out);
            }
            Expr::Unary { operand, .. } => walk_expr(operand, out),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => walk_expr(inner, out),
            Expr::Index(obj, key) => {
                walk_expr(obj, out);
                walk_expr(key, out);
            }
            Expr::Call { func, args } => {
                walk_expr(func, out);
                for arg in args {
                    walk_expr(arg, out);
                }
            }
            Expr::MethodCall { obj, args, .. } => {
                walk_expr(obj, out);
                for arg in args {
                    walk_expr(arg, out);
                }
            }
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) | TableEntry::Named { value: v, .. } => walk_expr(v, out),
                        TableEntry::Indexed { key, value } => {
                            walk_expr(key, out);
                            walk_expr(value, out);
                        }
                    }
                }
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                walk_expr(cond, out);
                walk_expr(then_body, out);
                walk_expr(else_body, out);
            }
            Expr::Interp(parts) => {
                for part in parts {
                    if let InterpPartIr::Expr(inner) = part {
                        walk_expr(inner, out);
                    }
                }
            }
            Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Closure(_) | Expr::Vararg => {}
        }
    }

    #[test]
    fn literal_exponent_uses_the_constant_power_path() {
        let powers = classify(
            "local function square(x) return x ^ 2 end\n\
             local function cube(x) return x ^ 3 end\n\
             local function root(x) return x ^ 0.5 end\n\
             local function other(x) return x ^ 4 end\n",
            Language::Luau,
        );
        assert_eq!(
            powers.fast,
            vec![FastPowKind::Square, FastPowKind::Cube, FastPowKind::Sqrt]
        );
        assert_eq!(powers.plain.len(), 1);
    }

    #[test]
    fn constant_exponent_through_locals_and_arithmetic() {
        let powers = classify(
            "local exponent = 3\n\
             local function via_local(x) return x ^ exponent end\n\
             local function sum(x) return x ^ (1 + 2) end\n\
             local third = 1 / 2\n\
             local function half(x) return x ^ third end\n\
             local function negative(x) return x ^ -3 end\n\
             local function length(x) return x ^ #\"abc\" end\n\
             local function selected(x) return x ^ (true and 3 or 4) end\n\
             local function comparison(x) return x ^ ((1 < 2) and 3 or 4) end\n\
             local function nested(x) return x ^ (2 ^ 1) end\n",
            Language::Luau,
        );
        assert_eq!(
            powers.fast,
            vec![
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Sqrt,
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Square,
            ]
        );
        // `x ^ -3` is an exponent of -3, which has no VM shortcut.
        assert_eq!(powers.plain.len(), 1);
    }

    #[test]
    fn constant_table_literals_fold_like_the_reference_folder() {
        // Every fast-path expectation here was verified against
        // `luau-compile 0.748`: the first five compile to `POWK` with a
        // fast-path exponent, the rest to plain `POW`.
        let powers = classify(
            "local function field(x) return x ^ (({a = 3}).a) end\n\
             local function indexed(x) return x ^ (({a = 3})[\"a\"]) end\n\
             local function computed(x) return x ^ (({a = 1 + 2}).a) end\n\
             local function selected(x) return x ^ (if ({} == {}) then 2 else 3) end\n\
             local function truthy(x) return x ^ ({} and 3) end\n\
             local function missing(x) return x ^ (({a = 3}).b) end\n\
             local function duplicate(x) return x ^ (({a = 3, a = 4}).a) end\n\
             local function positional(x) return x ^ (({1}).x) end\n\
             local function nested(x) return x ^ (({a = {}, b = 2}).b) end\n\
             local function empty_key(x) return x ^ (({[\"\"] = 3}).x) end\n",
            Language::Luau,
        );
        assert_eq!(
            powers.fast,
            vec![
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Cube,
                FastPowKind::Cube,
            ]
        );
        assert_eq!(powers.plain.len(), 5);
    }

    #[test]
    fn runtime_calls_keep_the_plain_power_path() {
        let powers = classify(
            "local function floor(x) return x ^ math.floor(3.7) end\n\
             local function abs(x) return x ^ math.abs(-3) end\n\
             local function parsed(x) return x ^ tonumber(\"3\") end\n\
             local function counted(x) return x ^ select(\"#\", 1, 2, 3) end\n",
            Language::Luau,
        );
        assert!(powers.fast.is_empty());
        assert_eq!(powers.plain.len(), 4);
    }

    #[test]
    fn a_write_anywhere_removes_the_constant_classification() {
        let powers = classify(
            "local exponent = 3\n\
             local function cube(x) return x ^ exponent end\n\
             exponent = 2\n",
            Language::Luau,
        );
        assert!(powers.fast.is_empty());

        let powers = classify(
            "local exponent = 3\n\
             local function writer() exponent += 1 end\n\
             local function cube(x) return x ^ exponent end\n",
            Language::Luau,
        );
        assert!(powers.fast.is_empty());
    }

    #[test]
    fn two_constants_keep_the_constant_folder_result() {
        let powers = classify(
            "local base = -4.7\n\
             local exponent = 3\n\
             print(base ^ exponent)\n\
             print((-4.7) ^ 3)\n\
             print(base ^ 0.5)\n",
            Language::Luau,
        );
        assert!(powers.fast.is_empty());
        assert_eq!(powers.plain.len(), 3);
    }

    #[test]
    fn a_parameter_or_loop_variable_is_never_constant() {
        let powers = classify(
            "local function cube(x) return x ^ 3 end\n\
             for i = 1, 3 do print(i ^ 2) end\n",
            Language::Luau,
        );
        assert_eq!(
            powers.fast,
            vec![FastPowKind::Square, FastPowKind::Cube]
        );
    }

    #[test]
    fn plain_lua_never_uses_the_fast_path() {
        let powers = classify("local function cube(x) return x ^ 3 end\n", Language::Lua);
        assert!(powers.fast.is_empty());
        assert_eq!(powers.plain.len(), 1);
    }
}
