//! Constant evaluation with Lua 5.3/Luau semantics.
//!
//! Only closed expressions over literals and a whitelist of side-effect-free
//! library functions are evaluated. Anything involving a call that could
//! observe the environment, a vararg, a closure, or an unsupported library
//! function returns `None` and is left untouched. That conservative rule is
//! what makes it safe to run this pass on arbitrary untrusted source.
//!
//! Mixed integer/float comparisons, float modulo and float-to-integer
//! conversions use the exact helpers in `baka_ir::num`, so values above 2^53
//! compare and divide the way Lua 5.4 and Luau do. The only library fields
//! folded are the immutable numeric constants of a pristine `math` table
//! (`math.huge`); every other field read stays a runtime expression.

use crate::library::LibraryKnowledge;
use baka_ir::*;
use baka_parser::{BinOp, UnOp};

/// Maximum length of any string produced by constant evaluation. Decoders that
/// would materialise megabytes are left to the runtime trace instead.
const MAX_STRING: usize = 4 * 1024 * 1024;

/// Evaluate a closed expression assuming pristine libraries and no aliases.
/// This entry point is used for expressions that never touch program state.
pub fn eval(e: &Expr) -> Option<Literal> {
    // Callers that do not supply library knowledge must not assume pristine
    // libraries: only closed literal arithmetic is folded here.
    eval_with(e, &LibraryKnowledge::default())
}

/// Evaluate an expression with knowledge about the library aliases the program
/// binds and whether those libraries can have been modified.
pub fn eval_with(e: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    eval_impl(e, libs)
}

fn eval_impl(e: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    match e {
        Expr::Const(l) => Some(l.clone()),
        Expr::Unary { op, operand } => {
            let v = eval_impl(operand, libs)?;
            eval_unary(*op, v)
        }
        Expr::Binary { op, lhs, rhs } => eval_binary(*op, lhs, rhs, libs),
        // The reference Luau compiler evaluates `x ^ 2`, `x ^ 3` and `x ^ 0.5`
        // with multiplication or `sqrt` when the exponent was constant. The
        // node records that spelling, so folding must not silently switch to
        // `pow`.
        Expr::FastPow { base, kind } => fast_pow(*kind, &eval_impl(base, libs)?),
        // Parentheses only truncate multiple returns; a literal is a single value.
        Expr::Truncate(inner) => eval_impl(inner, libs),
        Expr::IfExpr { cond, then_body, else_body } => {
            let c = eval_impl(cond, libs)?;
            if c.truthy() {
                eval_impl(then_body, libs)
            } else {
                eval_impl(else_body, libs)
            }
        }
        Expr::Interp(parts) => {
            let mut out: Vec<u8> = Vec::new();
            for part in parts {
                match part {
                    InterpPartIr::Str(s) => out.extend_from_slice(s),
                    InterpPartIr::Expr(x) => {
                        let v = eval_impl(x, libs)?;
                        let s = tostring_with(&v, libs.luau);
                        if out.len() + s.len() > MAX_STRING {
                            return None;
                        }
                        out.extend_from_slice(s.as_bytes());
                    }
                }
            }
            Some(Literal::Str(out))
        }
        Expr::Call { func, args } => eval_call(func, args, libs),
        Expr::Index(obj, key) => library_constant(obj, key, libs),
        Expr::MethodCall { obj, method, args } => {
            // A method call on a string resolves through the string metatable.
            // Without pristine libraries it may name a replaced function.
            if !libs.pristine {
                return None;
            }
            let receiver = eval_impl(obj, libs)?;
            let m = std::str::from_utf8(method).ok()?;
            let mut all = Vec::with_capacity(args.len() + 1);
            all.push(receiver);
            for a in args {
                all.push(eval_impl(a, libs)?);
            }
            eval_named_call("string", m, &all, libs.luau)
        }
        _ => None,
    }
}

fn fast_pow(kind: FastPowKind, value: &Literal) -> Option<Literal> {
    let base = match value {
        Literal::Int(i) => *i as f64,
        Literal::Num(n) => *n,
        _ => return None,
    };
    let result = match kind {
        FastPowKind::Square => base * base,
        FastPowKind::Cube => base * base * base,
        FastPowKind::Sqrt => base.sqrt(),
    };
    num(result)
}

fn eval_unary(op: UnOp, v: Literal) -> Option<Literal> {
    match op {
        UnOp::Neg => match v {
            Literal::Int(i) => Some(Literal::Int(i.wrapping_neg())),
            Literal::Num(n) => Some(Literal::Num(-n)),
            _ => None,
        },
        UnOp::Not => Some(Literal::Bool(!v.truthy())),
        UnOp::Len => match v {
            Literal::Str(s) => Some(Literal::Int(s.len() as i64)),
            _ => None,
        },
        UnOp::BNot => match v {
            Literal::Int(i) => Some(Literal::Int(!i)),
            _ => None,
        },
    }
}

fn eval_binary(op: BinOp, lhs: &Expr, rhs: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    // Logical operators return one of their operands, and short-circuit.
    match op {
        BinOp::And => {
            let l = eval_impl(lhs, libs)?;
            if l.truthy() {
                eval_impl(rhs, libs)
            } else {
                Some(l)
            }
        }
        BinOp::Or => {
            let l = eval_impl(lhs, libs)?;
            if l.truthy() {
                Some(l)
            } else {
                eval_impl(rhs, libs)
            }
        }
        _ => {
            let a = eval_impl(lhs, libs)?;
            let b = eval_impl(rhs, libs)?;
            eval_values_with(op, a, b, libs.luau)
        }
    }
}

pub fn eval_values(op: BinOp, a: Literal, b: Literal) -> Option<Literal> {
    eval_values_with(op, a, b, false)
}

pub fn eval_values_with(op: BinOp, a: Literal, b: Literal, luau: bool) -> Option<Literal> {
    use Literal::*;
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::IDiv | BinOp::Mod
        | BinOp::Pow => arith(op, a, b, luau),
        BinOp::Concat => {
            if matches!(a, Str(_) | Int(_) | Num(_)) && matches!(b, Str(_) | Int(_) | Num(_)) {
                let sa = tostring_with(&a, luau);
                let sb = tostring_with(&b, luau);
                if sa.len() + sb.len() > MAX_STRING {
                    return None;
                }
                Some(Str([sa.as_bytes(), sb.as_bytes()].concat()))
            } else {
                None
            }
        }
        BinOp::Eq => Some(Bool(lit_eq(&a, &b))),
        BinOp::Ne => Some(Bool(!lit_eq(&a, &b))),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => compare(op, a, b),
        BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr => bitwise(op, a, b),
        BinOp::And | BinOp::Or => None,
    }
}

pub fn lit_eq(a: &Literal, b: &Literal) -> bool {
    match (a, b) {
        (Literal::Nil, Literal::Nil) => true,
        (Literal::Bool(x), Literal::Bool(y)) => x == y,
        (Literal::Int(x), Literal::Int(y)) => x == y,
        (Literal::Num(x), Literal::Num(y)) => x == y,
        (Literal::Int(x), Literal::Num(y)) | (Literal::Num(y), Literal::Int(x)) => {
            baka_ir::num::int_eq_float(*x, *y)
        }
        (Literal::Str(x), Literal::Str(y)) => x == y,
        _ => false,
    }
}

/// A computed float is only a literal when it has a source spelling that
/// survives a parse/print round trip. NaN has none: the printer can only write
/// it as a division, which re-lowers to an expression and breaks the printer
/// fixed point. Refusing the fold keeps the original expression intact.
fn num(value: f64) -> Option<Literal> {
    if value.is_nan() {
        None
    } else {
        Some(Literal::Num(value))
    }
}

fn arith(op: BinOp, a: Literal, b: Literal, luau: bool) -> Option<Literal> {
    use Literal::*;
    // In Luau every literal is a double, so even an integer-shaped literal
    // (a `#` result folded earlier, for example) must follow double
    // arithmetic rather than Lua's 64-bit wrapping integer rules.
    let (a, b) = if luau {
        (Num(num_of(&a)?), Num(num_of(&b)?))
    } else {
        (a, b)
    };
    match (&a, &b) {
        (Int(x), Int(y)) => {
            let (x, y) = (*x, *y);
            match op {
                BinOp::Add => Some(Int(x.wrapping_add(y))),
                BinOp::Sub => Some(Int(x.wrapping_sub(y))),
                BinOp::Mul => Some(Int(x.wrapping_mul(y))),
                BinOp::Div => num(x as f64 / y as f64),
                BinOp::IDiv => {
                    if y == 0 {
                        None
                    } else if x == i64::MIN && y == -1 {
                        Some(Int(i64::MIN))
                    } else {
                        let q = x / y;
                        let r = x % y;
                        Some(Int(if r != 0 && (r < 0) != (y < 0) { q - 1 } else { q }))
                    }
                }
                BinOp::Mod => {
                    if y == 0 {
                        None
                    } else if y == -1 {
                        Some(Int(0))
                    } else {
                        let r = x % y;
                        Some(Int(if r != 0 && (r < 0) != (y < 0) { r + y } else { r }))
                    }
                }
                BinOp::Pow => num((x as f64).powf(y as f64)),
                _ => None,
            }
        }
        _ => {
            let x = num_of(&a)?;
            let y = num_of(&b)?;
            match op {
                BinOp::Add => num(x + y),
                BinOp::Sub => num(x - y),
                BinOp::Mul => num(x * y),
                BinOp::Div => num(x / y),
                BinOp::IDiv => {
                    if y == 0.0 {
                        None
                    } else if luau {
                        num(baka_ir::num::luau_float_idiv(x, y))
                    } else {
                        num((x / y).floor())
                    }
                }
                BinOp::Mod => {
                    // Integer % 0 is an error and stays refused. Lua's float
                    // modulo keeps `5 % math.huge` equal to 5; Luau computes
                    // `a - floor(a / b) * b`, which is NaN there.
                    if y == 0.0 {
                        None
                    } else if luau {
                        num(baka_ir::num::luau_float_mod(x, y))
                    } else {
                        num(baka_ir::num::float_mod(x, y))
                    }
                }
                BinOp::Pow => num(x.powf(y)),
                _ => None,
            }
        }
    }
}

fn num_of(l: &Literal) -> Option<f64> {
    match l {
        Literal::Int(i) => Some(*i as f64),
        Literal::Num(n) => Some(*n),
        _ => None,
    }
}

fn compare(op: BinOp, a: Literal, b: Literal) -> Option<Literal> {
    use Literal::*;
    let ord = match (&a, &b) {
        (Int(x), Int(y)) => x.partial_cmp(y)?,
        (Num(x), Num(y)) => x.partial_cmp(y)?,
        (Int(x), Num(y)) => numeric_ordering(*x, *y)?,
        (Num(x), Int(y)) => numeric_ordering(*y, *x)?.reverse(),
        (Str(x), Str(y)) => x.partial_cmp(y)?,
        _ => return None,
    };
    use std::cmp::Ordering::*;
    let r = match op {
        BinOp::Lt => ord == Less,
        BinOp::Le => ord != Greater,
        BinOp::Gt => ord == Greater,
        BinOp::Ge => ord != Less,
        _ => return None,
    };
    Some(Bool(r))
}

fn bitwise(op: BinOp, a: Literal, b: Literal) -> Option<Literal> {
    let x = int_of(&a)?;
    let y = int_of(&b)?;
    Some(Literal::Int(match op {
        BinOp::BAnd => x & y,
        BinOp::BOr => x | y,
        BinOp::BXor => x ^ y,
        BinOp::Shl => shift_left(x, y),
        BinOp::Shr => shift_right(x, y),
        _ => return None,
    }))
}

fn int_of(l: &Literal) -> Option<i64> {
    match l {
        Literal::Int(i) => Some(*i),
        Literal::Num(n) => baka_ir::num::float_to_int(*n),
        _ => None,
    }
}

/// Exact Lua ordering between an integer and a float. NaN is unordered, which
/// leaves the comparison unfolded (Lua answers false for every operator).
fn numeric_ordering(i: i64, f: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    if f.is_nan() {
        return None;
    }
    if baka_ir::num::int_eq_float(i, f) {
        Some(Equal)
    } else if baka_ir::num::int_lt_float(i, f) {
        Some(Less)
    } else {
        Some(Greater)
    }
}

fn shift_left(a: i64, b: i64) -> i64 {
    if b < 0 {
        shift_right(a, b.wrapping_neg())
    } else if b >= 64 {
        0
    } else {
        ((a as u64) << b) as i64
    }
}

fn shift_right(a: i64, b: i64) -> i64 {
    if b < 0 {
        shift_left(a, b.wrapping_neg())
    } else if b >= 64 {
        0
    } else {
        ((a as u64) >> b) as i64
    }
}

fn eval_call(func: &Expr, args: &[Expr], libs: &LibraryKnowledge) -> Option<Literal> {
    let path = libs.path_of(func)?;
    if path.len() == 1 {
        // Global builtins are only constants while the program has not replaced
        // the corresponding global.
        if !libs.pristine {
            return None;
        }
        return match path[0].as_str() {
            "tostring" => {
                let v = eval_impl(args.first()?, libs)?;
                Some(Literal::Str(tostring_with(&v, libs.luau).into_bytes()))
            }
            "tonumber" => {
                let v = eval_impl(args.first()?, libs)?;
                if let Some(base) = args.get(1) {
                    let base = int_of(&eval_impl(base, libs)?)?;
                    if !(2..=36).contains(&base) {
                        return None;
                    }
                    // Luau stringifies a numeric first argument; Lua refuses
                    // it. With base ten Luau parses the C numeral grammar,
                    // while any other base accumulates digits.
                    let text = match &v {
                        Literal::Str(s) => s.clone(),
                        Literal::Int(_) | Literal::Num(_) if libs.luau => {
                            tostring_with(&v, true).into_bytes()
                        }
                        _ => return None,
                    };
                    let parsed = if libs.luau && base == 10 {
                        baka_runtime::value::parse_number_bytes_luau(&text)
                    } else {
                        baka_runtime::value::parse_digits_bytes(&text, base as u32, libs.luau)
                    };
                    return match parsed? {
                        baka_runtime::value::Number::Int(i) => Some(Literal::Int(i)),
                        baka_runtime::value::Number::Num(n) => num(n),
                    };
                }
                match v {
                    Literal::Int(_) | Literal::Num(_) => Some(v),
                    // Text that is not a numeral is `nil`, not a refusal to
                    // fold: the reference returns nil and the sandbox does the
                    // same, so the constant belongs in the source. Lua reads
                    // Lua's grammar; Luau reads the C grammar, which accepts
                    // `inf`, `nan` and hexadecimal floats.
                    Literal::Str(s) => {
                        let parsed = if libs.luau {
                            baka_runtime::value::parse_number_bytes_luau(&s)
                        } else {
                            baka_runtime::value::parse_number_bytes(&s)
                        };
                        Some(match parsed {
                            Some(baka_runtime::value::Number::Int(i)) => Literal::Int(i),
                            Some(baka_runtime::value::Number::Num(n)) => match num(n) {
                                Some(l) => l,
                                // A NaN result has no source spelling.
                                None => return None,
                            },
                            None => Literal::Nil,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        };
    }
    if path.len() != 2 || !LibraryKnowledge::is_library_root(&path[0]) || !libs.pristine {
        return None;
    }
    let lib = path[0].as_str();
    let name = path[1].as_str();
    if lib == "table" && name == "concat" {
        return table_concat(args, libs);
    }
    let mut values = Vec::with_capacity(args.len());
    for a in args {
        values.push(eval_impl(a, libs)?);
    }
    eval_named_call(lib, name, &values, libs.luau)
}

/// Immutable numeric fields of a pristine standard-library table. These are
/// the only table reads folded: every other field may have been replaced.
fn library_constant(obj: &Expr, key: &Expr, libs: &LibraryKnowledge) -> Option<Literal> {
    if !libs.pristine {
        return None;
    }
    let path = libs.path_of(obj)?;
    if path.len() != 1 || path[0] != "math" {
        return None;
    }
    let name = match key {
        Expr::Const(Literal::Str(s)) => std::str::from_utf8(s).ok()?,
        _ => return None,
    };
    match name {
        "huge" => Some(Literal::Num(f64::INFINITY)),
        _ => None,
    }
}

fn eval_named_call(lib: &str, name: &str, args: &[Literal], luau: bool) -> Option<Literal> {
    match (lib, name) {
        ("string", "len") => Some(Literal::Int(str_arg(args, 0)?.len() as i64)),
        ("string", "rep") => string_rep(args),
        ("string", "sub") => string_sub(args),
        ("string", "upper") => Some(Literal::Str(str_arg(args, 0)?.to_ascii_uppercase())),
        ("string", "lower") => Some(Literal::Str(str_arg(args, 0)?.to_ascii_lowercase())),
        ("string", "reverse") => {
            let mut s = str_arg(args, 0)?.to_vec();
            s.reverse();
            Some(Literal::Str(s))
        }
        ("string", "char") => string_char(args),
        ("string", "byte") => string_byte(args),
        ("string", "format") => string_format(args, luau),
        ("math", "floor") => math_round(args, f64::floor, true),
        ("math", "ceil") => math_round(args, f64::ceil, true),
        ("math", "abs") => match args.first()? {
            Literal::Int(i) => Some(Literal::Int(i.wrapping_abs())),
            Literal::Num(n) => Some(Literal::Num(n.abs())),
            _ => None,
        },
        // A square root of a negative value is NaN, which has no source
        // spelling that survives the printer fixed point; keep the call.
        ("math", "sqrt") => num(num_of(args.first()?)?.sqrt()),
        ("math", "max") => math_minmax(args, true),
        ("math", "min") => math_minmax(args, false),
        ("math", "fmod") => {
            let first = args.first()?;
            let second = args.get(1)?;
            // PUC Lua keeps an integer result when both arguments are
            // integers and raises on an integer zero divisor. Luau has one
            // number type, so it always takes the float form.
            if !luau {
                if let (Literal::Int(a), Literal::Int(b)) = (first, second) {
                    if *b == 0 {
                        return None;
                    }
                    // The reference special-cases |d| == 1 so INT_MIN % -1
                    // cannot overflow.
                    if *b == -1 {
                        return Some(Literal::Int(0));
                    }
                    return Some(Literal::Int(a % b));
                }
            }
            // A float zero divisor produces NaN, which is left unfolded.
            num(num_of(first)? % num_of(second)?)
        }
        ("math", "tointeger") => match args.first()? {
            Literal::Int(i) => Some(Literal::Int(*i)),
            Literal::Num(n) => baka_ir::num::float_to_int(*n).map(Literal::Int),
            _ => None,
        },
        ("bit32", "band") | ("bit32", "bor") | ("bit32", "bxor") => bit32_fold(name, args),
        ("bit32", "bnot") => Some(Literal::Int((!(int_of(args.first()?)? as u32)) as i64)),
        ("bit32", "lshift") => {
            let x = int_of(args.first()?)? as u32;
            let n = int_of(args.get(1)?)?;
            Some(Literal::Int(b32_shift(x, n) as i64))
        }
        ("bit32", "rshift") => {
            let x = int_of(args.first()?)? as u32;
            let n = int_of(args.get(1)?)?;
            Some(Literal::Int(b32_shift(x, -n) as i64))
        }
        ("bit32", "arshift") => bit32_arshift(args),
        ("bit32", "rrotate") => {
            let x = int_of(args.first()?)? as u32;
            let n = int_of(args.get(1)?)?;
            Some(Literal::Int(x.rotate_right(n.rem_euclid(32) as u32) as i64))
        }
        ("bit32", "btest") => {
            let mut acc = u32::MAX;
            for a in args {
                acc &= int_of(a)? as u32;
            }
            Some(Literal::Bool(acc != 0))
        }
        ("bit32", "extract") => {
            let x = int_of(args.first()?)? as u32;
            let field = int_of(args.get(1)?)?;
            let width = match args.get(2) {
                None => 1,
                Some(a) => int_of(a)?,
            };
            if field < 0 || width <= 0 || field + width > 32 {
                return None;
            }
            let mask = if width >= 32 { u32::MAX } else { (1u32 << width) - 1 };
            Some(Literal::Int(((x >> field) & mask) as i64))
        }
        ("bit32", "replace") => {
            let x = int_of(args.first()?)? as u32;
            let value = int_of(args.get(1)?)? as u32;
            let field = int_of(args.get(2)?)?;
            let width = match args.get(3) {
                None => 1,
                Some(a) => int_of(a)?,
            };
            if field < 0 || width <= 0 || field + width > 32 {
                return None;
            }
            let mask = if width >= 32 { u32::MAX } else { ((1u32 << width) - 1) << field };
            Some(Literal::Int(((x & !mask) | ((value << field) & mask)) as i64))
        }
        ("bit32", "countlz") => {
            let x = int_of(args.first()?)? as u32;
            Some(Literal::Int(x.leading_zeros() as i64))
        }
        ("bit32", "countrz") => {
            let x = int_of(args.first()?)? as u32;
            Some(Literal::Int(x.trailing_zeros() as i64))
        }
        ("bit32", "byteswap") => {
            Some(Literal::Int((int_of(args.first()?)? as u32).swap_bytes() as i64))
        }
        ("bit32", "lrotate") => {
            let x = int_of(args.first()?)? as u32;
            let n = int_of(args.get(1)?)?;
            let n = n.rem_euclid(32) as u32;
            Some(Literal::Int(if n == 0 { x } else { (x << n) | (x >> (32 - n)) } as i64))
        }
        ("utf8", "char") => utf8_char(args),
        _ => None,
    }
}

fn str_arg(args: &[Literal], n: usize) -> Option<&[u8]> {
    match args.get(n)? {
        Literal::Str(s) => Some(s),
        _ => None,
    }
}

/// Fold `string.byte` only when the call produces exactly one value. A call
/// that would produce zero or several values is left alone: replacing it with
/// a single literal would change argument counts in a surrounding call.
fn string_byte(args: &[Literal]) -> Option<Literal> {
    let s = str_arg(args, 0)?;
    let len = s.len() as i64;
    let resolve = |value: i64| if value < 0 { len + value + 1 } else { value };
    let first = match args.get(1) {
        None | Some(Literal::Nil) => 1,
        Some(value) => resolve(int_of(value)?),
    };
    let last = match args.get(2) {
        None | Some(Literal::Nil) => first,
        Some(value) => resolve(int_of(value)?),
    };
    if first != last || first < 1 || first > len {
        return None;
    }
    Some(Literal::Int(s[(first - 1) as usize] as i64))
}

fn string_rep(args: &[Literal]) -> Option<Literal> {
    let s = str_arg(args, 0)?;
    let n = int_of(args.get(1)?)?;
    if n <= 0 {
        return Some(Literal::Str(Vec::new()));
    }
    let sep: &[u8] = match args.get(2) {
        None | Some(Literal::Nil) => b"",
        Some(Literal::Str(s)) => s,
        Some(_) => return None,
    };
    let n = n as usize;
    let total = s.len().checked_mul(n)?.checked_add(sep.len().checked_mul(n - 1)?)?;
    if total > MAX_STRING {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for i in 0..n {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(s);
    }
    Some(Literal::Str(out))
}

fn string_sub(args: &[Literal]) -> Option<Literal> {
    let s = str_arg(args, 0)?;
    let len = s.len() as i64;
    let mut i = int_of(args.get(1)?)?;
    let mut j = match args.get(2) {
        None | Some(Literal::Nil) => -1,
        Some(v) => int_of(v)?,
    };
    if i < 0 {
        i = len + i + 1;
    }
    if j < 0 {
        j = len + j + 1;
    }
    let i = i.max(1);
    let j = j.min(len);
    if i > j {
        return Some(Literal::Str(Vec::new()));
    }
    Some(Literal::Str(s[(i - 1) as usize..j as usize].to_vec()))
}

fn string_char(args: &[Literal]) -> Option<Literal> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        let n = int_of(a)?;
        if !(0..=255).contains(&n) {
            return None;
        }
        out.push(n as u8);
    }
    Some(Literal::Str(out))
}

fn utf8_char(args: &[Literal]) -> Option<Literal> {
    let mut out = Vec::new();
    for a in args {
        let cp = int_of(a)?;
        let c = char::from_u32(cp as u32)?;
        let mut buf = [0u8; 4];
        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    }
    Some(Literal::Str(out))
}

fn table_concat(args: &[Expr], libs: &LibraryKnowledge) -> Option<Literal> {
    let table = match args.first()? {
        Expr::Table(entries) => entries,
        _ => return None,
    };
    let sep: Vec<u8> = match args.get(1) {
        None | Some(Expr::Const(Literal::Nil)) => Vec::new(),
        Some(e) => match eval_impl(e, libs)? {
            Literal::Str(s) => s,
            _ => return None,
        },
    };
    let mut items: Vec<Vec<u8>> = Vec::new();
    for entry in table {
        let v = match entry {
            TableEntry::Value(v) => v,
            TableEntry::Named { .. } | TableEntry::Indexed { .. } => return None,
        };
        match eval_impl(v, libs)? {
            Literal::Str(s) => items.push(s),
            Literal::Int(i) => items.push(i.to_string().into_bytes()),
            Literal::Num(n) => items.push(format_number(n).into_bytes()),
            _ => return None,
        }
    }
    let i = match args.get(2) {
        None | Some(Expr::Const(Literal::Nil)) => 1,
        Some(e) => match eval_impl(e, libs)? {
            Literal::Int(i) => i,
            Literal::Num(n) => baka_ir::num::float_to_int(n)?,
            _ => return None,
        },
    };
    let j = match args.get(3) {
        None | Some(Expr::Const(Literal::Nil)) => items.len() as i64,
        Some(e) => match eval_impl(e, libs)? {
            Literal::Int(i) => i,
            Literal::Num(n) => baka_ir::num::float_to_int(n)?,
            _ => return None,
        },
    };
    if i < 1 || j > items.len() as i64 || i > j {
        return Some(Literal::Str(Vec::new()));
    }
    let slice = &items[(i - 1) as usize..j as usize];
    let total: usize = slice.iter().map(|s| s.len()).sum::<usize>()
        + sep.len() * slice.len().saturating_sub(1);
    if total > MAX_STRING {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for (n, item) in slice.iter().enumerate() {
        if n > 0 {
            out.extend_from_slice(&sep);
        }
        out.extend_from_slice(item);
    }
    Some(Literal::Str(out))
}

fn math_round(args: &[Literal], f: fn(f64) -> f64, _integral: bool) -> Option<Literal> {
    match args.first()? {
        Literal::Int(i) => Some(Literal::Int(*i)),
        Literal::Num(n) => {
            let r = f(*n);
            // 2^63 is not an integer in Lua: math.floor(2^63) stays a float.
            match baka_ir::num::float_to_int(r) {
                Some(i) => Some(Literal::Int(i)),
                None => Some(Literal::Num(r)),
            }
        }
        _ => None,
    }
}

fn math_minmax(args: &[Literal], max: bool) -> Option<Literal> {
    if args.is_empty() {
        return None;
    }
    let mut best = args[0].clone();
    for other in &args[1..] {
        let ord = match (&best, other) {
            (Literal::Int(a), Literal::Int(b)) => a.cmp(b),
            (Literal::Int(a), Literal::Num(b)) => numeric_ordering(*a, *b)?,
            (Literal::Num(a), Literal::Int(b)) => numeric_ordering(*b, *a)?.reverse(),
            _ => num_of(&best)?.partial_cmp(&num_of(other)?)?,
        };
        let take = if max { ord.is_lt() } else { ord.is_gt() };
        if take {
            best = other.clone();
        }
    }
    Some(best)
}

fn bit32_arshift(args: &[Literal]) -> Option<Literal> {
    let x = int_of(args.first()?)? as i32;
    let n = int_of(args.get(1)?)?;
    let r = if n <= -32 {
        0
    } else if n < 0 {
        ((x as u32) << (-n) as u32) as i32
    } else if n >= 32 {
        if x < 0 { -1 } else { 0 }
    } else {
        x >> n
    };
    Some(Literal::Int(r as i64))
}

fn bit32_fold(name: &str, args: &[Literal]) -> Option<Literal> {
    let mut acc: u32 = match name {
        "band" => u32::MAX,
        _ => 0,
    };
    for a in args {
        let v = int_of(a)? as u32;
        acc = match name {
            "band" => acc & v,
            "bor" => acc | v,
            _ => acc ^ v,
        };
    }
    Some(Literal::Int(acc as i64))
}

fn b32_shift(x: u32, n: i64) -> u32 {
    if n >= 32 || n <= -32 {
        0
    } else if n >= 0 {
        x << n
    } else {
        x >> (-n)
    }
}

fn string_format(args: &[Literal], luau: bool) -> Option<Literal> {
    let fmt = str_arg(args, 0)?;
    // The text of a NaN is a host property (Windows Lua prints `-nan(ind)`),
    // so no conversion may fold it.
    if args
        .iter()
        .skip(1)
        .any(|arg| matches!(arg, Literal::Num(n) if n.is_nan()))
    {
        return None;
    }
    let values: Vec<baka_runtime::Value> = args.iter().map(literal_value).collect();
    let out = baka_runtime::stdlib::format_literals(&fmt, &values, luau).ok()?;
    if out.len() > MAX_STRING {
        return None;
    }
    Some(Literal::Str(out))
}

fn literal_value(l: &Literal) -> baka_runtime::Value {
    match l {
        Literal::Nil => baka_runtime::Value::Nil,
        Literal::Bool(b) => baka_runtime::Value::Bool(*b),
        Literal::Int(i) => baka_runtime::Value::Int(*i),
        Literal::Num(n) => baka_runtime::Value::Num(*n),
        Literal::Str(s) => baka_runtime::Value::Str(std::rc::Rc::from(s.as_slice())),
    }
}

pub fn tostring(l: &Literal) -> String {
    tostring_with(l, false)
}

pub fn tostring_with(l: &Literal, luau: bool) -> String {
    match l {
        Literal::Nil => "nil".into(),
        Literal::Bool(b) => b.to_string(),
        Literal::Int(i) => i.to_string(),
        Literal::Num(n) => {
            if luau {
                format_number(*n)
            } else {
                format_number_lua(*n)
            }
        }
        Literal::Str(s) => String::from_utf8_lossy(s).into_owned(),
    }
}

/// C `printf("%.*g", precision, n)`, the format Lua and Luau use for
/// numbers. Mirrors the runtime implementation so folded output is identical
/// to what the sandbox prints.
/// Number formatting is the runtime's, so compile-time folding and sandbox
/// execution can never disagree about a number's textual form.
pub use baka_runtime::{format_g, format_number, format_number_lua};

