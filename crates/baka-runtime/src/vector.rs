//! Luau `vector` library.
//!
//! A Luau vector is a three-component value type, not a table: it has no
//! length, cannot be concatenated, and its components are immutable. The
//! reference implementation stores single-precision components, so every
//! arithmetic result is rounded to `f32`; that rounding is observable through
//! `tostring`, and a decoder that derives its key material from vector
//! components would diverge if the sandbox kept `f64` precision.
//!
//! Only the documented surface is provided: `create`, the component-wise
//! helpers, `dot`, `cross`, `magnitude`, `normalize`, `angle`, `clamp`,
//! `lerp`, and the `zero`/`one` constants. Unknown component names and
//! component writes are errors, matching the reference, because a script can
//! distinguish an error from a nil field with `pcall`.
//!
//! The error wording is part of the observable surface. Luau names a missing
//! argument ("missing argument #1 ..."), a value of the wrong type ("invalid
//! argument #1 ... got string") and an unknown component ("attempt to index
//! vector with 'name'") differently, and an obfuscator can compare the text.

use crate::error::*;
use crate::interp::Interp;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

/// A vector as single-precision components.
type V3 = (f32, f32, f32);

fn one(v: Value) -> LuaResult<Vec<Value>> {
    Ok(vec![v])
}

fn arg(args: &[Value], n: usize) -> Value {
    args.get(n).cloned().unwrap_or(Value::Nil)
}

/// Read a vector argument. A different userdata kind is a type error, not a
/// silent conversion.
fn as_vector(v: &Value) -> Option<V3> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector(x, y, z) => Some((*x, *y, *z)),
            _ => None,
        },
        _ => None,
    }
}

/// The wording Luau uses for an absent argument.
fn missing(n: usize, fname: &str, expected: &str) -> Flow {
    lua_err(format!(
        "missing argument #{} to '{fname}' ({expected} expected)",
        n + 1
    ))
}

/// The wording Luau uses for an argument of the wrong type.
fn invalid(n: usize, fname: &str, expected: &str, value: &Value) -> Flow {
    lua_err(format!(
        "invalid argument #{} to '{fname}' ({expected} expected, got {})",
        n + 1,
        value.type_name()
    ))
}

fn vector_arg(args: &[Value], n: usize, fname: &str) -> LuaResult<V3> {
    match args.get(n) {
        None => Err(missing(n, fname, "vector")),
        Some(value) => match as_vector(value) {
            Some(vector) => Ok(vector),
            None => Err(invalid(n, fname, "vector", value)),
        },
    }
}

fn number_arg(args: &[Value], n: usize, fname: &str) -> LuaResult<f32> {
    match args.get(n) {
        None => Err(missing(n, fname, "number")),
        Some(value) => match value.as_f64() {
            Some(number) => Ok(number as f32),
            None => Err(invalid(n, fname, "number", value)),
        },
    }
}

/// Build a vector with the shared metatable. Every constructor path goes
/// through here, so the `f32` rounding happens exactly once.
fn mk(i: &Interp, x: f32, y: f32, z: f32) -> Value {
    let metatable = i.type_metatables.borrow().get("vector").cloned();
    Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Vector(x, y, z),
        metatable: RefCell::new(metatable),
    }))
}

pub fn install(i: &mut Interp) {
    let mt = i.table_ref(vec![]);
    i.register_in(&mt, "__index", v_index);
    i.register_in(&mt, "__newindex", v_newindex);
    i.register_in(&mt, "__add", v_add);
    i.register_in(&mt, "__sub", v_sub);
    i.register_in(&mt, "__mul", v_mul);
    i.register_in(&mt, "__div", v_div);
    i.register_in(&mt, "__idiv", v_idiv);
    i.register_in(&mt, "__unm", v_unm);
    i.register_in(&mt, "__eq", v_eq);
    i.register_in(&mt, "__tostring", v_tostring);
    i.type_metatables.borrow_mut().insert("vector", mt);

    type Builtin = fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>;
    let lib = i.table_ref(vec![]);
    let entries: [(&str, Builtin); 14] = [
        ("create", v_create),
        ("magnitude", v_magnitude),
        ("normalize", v_normalize),
        ("cross", v_cross),
        ("dot", v_dot),
        ("angle", v_angle),
        ("floor", v_floor),
        ("ceil", v_ceil),
        ("abs", v_abs),
        ("sign", v_sign),
        ("clamp", v_clamp),
        ("max", v_max),
        ("min", v_min),
        ("lerp", v_lerp),
    ];
    for (name, function) in entries {
        i.register_in(&lib, name, function);
    }
    lib.borrow_mut().set_str("zero", mk(i, 0.0, 0.0, 0.0));
    lib.borrow_mut().set_str("one", mk(i, 1.0, 1.0, 1.0));
    i.set_global("vector", Value::Table(lib));
}

// ---------------------------------------------------------------------------
// Metatable
// ---------------------------------------------------------------------------

/// The reference checks the component key with `luaL_checkstring`, which
/// accepts numbers (as text) and rejects every other type before the vector
/// code ever sees it. The number coercion is observable through the error.
fn key_text(key: &Value) -> Result<String, Flow> {
    match key {
        Value::Str(s) => Ok(String::from_utf8_lossy(s).into_owned()),
        Value::Int(n) => Ok(n.to_string()),
        Value::Num(n) => Ok(format_number(*n)),
        other => Err(lua_err(format!(
            "invalid argument #2 (string expected, got {})",
            other.type_name()
        ))),
    }
}

fn v_index(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (x, y, z) = match args.first().and_then(as_vector) {
        Some(v) => v,
        None => return Err(lua_err("invalid vector receiver")),
    };
    let key = arg(&args, 1);
    let name = key_text(&key)?;
    match name.as_str() {
        "x" | "X" => one(Value::Num(x as f64)),
        "y" | "Y" => one(Value::Num(y as f64)),
        "z" | "Z" => one(Value::Num(z as f64)),
        _ => Err(lua_err(format!("attempt to index vector with '{name}'"))),
    }
}

fn v_newindex(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    // The components are immutable. A string key is quoted, while every other
    // key reports its type: the reference says "with 'x'" for a read or a
    // string write, but "with number"/"with boolean" for a non-string write.
    let key = arg(&args, 1);
    let message = match &key {
        Value::Str(text) => format!(
            "attempt to index vector with '{}'",
            String::from_utf8_lossy(text)
        ),
        other => format!("attempt to index vector with {}", other.type_name()),
    };
    Err(lua_err(message))
}

fn v_add(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = match as_vector(&arg(&args, 0)) {
        Some(v) => v,
        None => return Err(arith_error("add", &arg(&args, 0), &arg(&args, 1))),
    };
    let (bx, by, bz) = match as_vector(&arg(&args, 1)) {
        Some(v) => v,
        None => return Err(arith_error("add", &arg(&args, 0), &arg(&args, 1))),
    };
    Ok(vec![mk(i, ax + bx, ay + by, az + bz)])
}

fn v_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = match as_vector(&arg(&args, 0)) {
        Some(v) => v,
        None => return Err(arith_error("sub", &arg(&args, 0), &arg(&args, 1))),
    };
    let (bx, by, bz) = match as_vector(&arg(&args, 1)) {
        Some(v) => v,
        None => return Err(arith_error("sub", &arg(&args, 0), &arg(&args, 1))),
    };
    Ok(vec![mk(i, ax - bx, ay - by, az - bz)])
}

/// Multiplication, division and floor division accept a scalar on either
/// side or two vectors; the operation is always component-wise.
fn componentwise(
    i: &mut Interp,
    name: &str,
    a: &Value,
    b: &Value,
    op: impl Fn(f32, f32) -> f32,
) -> LuaResult<Vec<Value>> {
    if let (Some(v), Some(s)) = (as_vector(a), b.as_f64()) {
        let s = s as f32;
        return Ok(vec![mk(i, op(v.0, s), op(v.1, s), op(v.2, s))]);
    }
    if let Some(s) = a.as_f64() {
        if let Some(v) = as_vector(b) {
            let s = s as f32;
            return Ok(vec![mk(i, op(s, v.0), op(s, v.1), op(s, v.2))]);
        }
    }
    if let (Some(x), Some(y)) = (as_vector(a), as_vector(b)) {
        return Ok(vec![mk(i, op(x.0, y.0), op(x.1, y.1), op(x.2, y.2))]);
    }
    Err(arith_error(name, a, b))
}

fn v_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise(i, "mul", &arg(&args, 0), &arg(&args, 1), |a, b| a * b)
}

fn v_div(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise(i, "div", &arg(&args, 0), &arg(&args, 1), |a, b| a / b)
}

fn v_idiv(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise(i, "idiv", &arg(&args, 0), &arg(&args, 1), |a, b| {
        (a / b).floor()
    })
}

fn v_unm(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match as_vector(&arg(&args, 0)) {
        Some((x, y, z)) => Ok(vec![mk(i, -x, -y, -z)]),
        None => Err(arith_error("unm", &arg(&args, 0), &Value::Nil)),
    }
}

fn v_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let equal = match (as_vector(&arg(&args, 0)), as_vector(&arg(&args, 1))) {
        (Some(a), Some(b)) => a.0 == b.0 && a.1 == b.1 && a.2 == b.2,
        _ => false,
    };
    one(Value::Bool(equal))
}

fn v_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (x, y, z) = match args.first().and_then(as_vector) {
        Some(v) => v,
        None => return Ok(vec![Value::from_str("vector")]),
    };
    let text = format!(
        "{}, {}, {}",
        format_number(x as f64),
        format_number(y as f64),
        format_number(z as f64)
    );
    one(Value::string(text))
}

/// The reference reports arithmetic name and both operand types:
/// `attempt to perform arithmetic (add) on vector and number`.
fn arith_error(name: &str, a: &Value, b: &Value) -> Flow {
    lua_err(format!(
        "attempt to perform arithmetic ({name}) on {} and {}",
        a.type_name(),
        b.type_name()
    ))
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

fn v_create(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = number_arg(&args, 0, "create")?;
    let y = number_arg(&args, 1, "create")?;
    let z = number_arg(&args, 2, "create")?;
    Ok(vec![mk(i, x, y, z)])
}

fn magnitude(v: V3) -> f32 {
    let (x, y, z) = v;
    (x * x + y * y + z * z).sqrt()
}

fn v_magnitude(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = vector_arg(&args, 0, "magnitude")?;
    one(Value::Num(magnitude(v) as f64))
}

fn v_normalize(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (x, y, z) = vector_arg(&args, 0, "normalize")?;
    let m = magnitude((x, y, z));
    Ok(vec![mk(i, x / m, y / m, z / m)])
}

fn v_cross(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "cross")?;
    let (bx, by, bz) = vector_arg(&args, 1, "cross")?;
    Ok(vec![mk(
        i,
        ay * bz - az * by,
        az * bx - ax * bz,
        ax * by - ay * bx,
    )])
}

fn v_dot(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "dot")?;
    let (bx, by, bz) = vector_arg(&args, 1, "dot")?;
    one(Value::Num((ax * bx + ay * by + az * bz) as f64))
}

fn v_angle(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "angle")?;
    let (bx, by, bz) = vector_arg(&args, 1, "angle")?;
    let axis = match args.get(2) {
        None | Some(Value::Nil) => None,
        Some(value) => match as_vector(value) {
            Some(vector) => Some(vector),
            None => return Err(invalid(2, "angle", "vector", value)),
        },
    };
    // `atan2(|a x b|, a . b)` stays defined for a zero vector and for parallel
    // vectors, where `acos(dot / (|a||b|))` would divide by zero. The
    // reference computes the cross product and the dot product in `f32` but
    // takes the square root and `atan2` in `f64`, so the sum of squares is
    // rounded to single precision first and only then promoted.
    let cross = (
        ay * bz - az * by,
        az * bx - ax * bz,
        ax * by - ay * bx,
    );
    let dot = ax * bx + ay * by + az * bz;
    let sin = ((cross.0 * cross.0 + cross.1 * cross.1 + cross.2 * cross.2) as f64).sqrt();
    let mut angle = sin.atan2(dot as f64);
    // An axis turns the unsigned angle into a signed one.
    if let Some(axis) = axis {
        let signed = cross.0 * axis.0 + cross.1 * axis.1 + cross.2 * axis.2;
        if signed < 0.0 {
            angle = -angle;
        }
    }
    one(Value::Num(angle))
}

fn componentwise_component(
    i: &mut Interp,
    args: &[Value],
    fname: &str,
    op: impl Fn(f32) -> f32,
) -> LuaResult<Vec<Value>> {
    let (x, y, z) = vector_arg(args, 0, fname)?;
    Ok(vec![mk(i, op(x), op(y), op(z))])
}

fn v_floor(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise_component(i, &args, "floor", |x| x.floor())
}

fn v_ceil(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise_component(i, &args, "ceil", |x| x.ceil())
}

fn v_abs(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise_component(i, &args, "abs", |x| x.abs())
}

fn v_sign(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    componentwise_component(i, &args, "sign", |x| {
        if x > 0.0 {
            1.0
        } else if x < 0.0 {
            -1.0
        } else {
            0.0
        }
    })
}

fn clamp_component(value: f32, min: f32, max: f32) -> f32 {
    // Written as comparisons, not `f32::max`/`min`: those discard NaN, while
    // the reference propagates a NaN component through clamp.
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn v_clamp(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (x, y, z) = vector_arg(&args, 0, "clamp")?;
    let (min_x, min_y, min_z) = vector_arg(&args, 1, "clamp")?;
    let (max_x, max_y, max_z) = vector_arg(&args, 2, "clamp")?;
    // The reference rejects an inverted range per component instead of
    // silently picking one bound. The check is `!(min <= max)`, so a NaN
    // bound is rejected too (the reference raises for it).
    for (component, min, max) in [
        ("x", min_x, max_x),
        ("y", min_y, max_y),
        ("z", min_z, max_z),
    ] {
        if !(min <= max) {
            return Err(lua_err(format!(
                "invalid argument #3 to 'clamp' (max.{component} must be greater than or equal to min.{component})"
            )));
        }
    }
    Ok(vec![mk(
        i,
        clamp_component(x, min_x, max_x),
        clamp_component(y, min_y, max_y),
        clamp_component(z, min_z, max_z),
    )])
}

/// Luau's vector `max`/`min` return the first operand when the comparison is
/// false, so a NaN in either position keeps the first component. `f32::max`
/// would instead drop the NaN, which is observable through `tostring`.
fn max_component(a: f32, b: f32) -> f32 {
    if a < b {
        b
    } else {
        a
    }
}

fn min_component(a: f32, b: f32) -> f32 {
    if a > b {
        b
    } else {
        a
    }
}

fn v_max(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "max")?;
    let (bx, by, bz) = vector_arg(&args, 1, "max")?;
    Ok(vec![mk(
        i,
        max_component(ax, bx),
        max_component(ay, by),
        max_component(az, bz),
    )])
}

fn v_min(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "min")?;
    let (bx, by, bz) = vector_arg(&args, 1, "min")?;
    Ok(vec![mk(
        i,
        min_component(ax, bx),
        min_component(ay, by),
        min_component(az, bz),
    )])
}

fn v_lerp(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (ax, ay, az) = vector_arg(&args, 0, "lerp")?;
    let (bx, by, bz) = vector_arg(&args, 1, "lerp")?;
    let t = number_arg(&args, 2, "lerp")?;
    Ok(vec![mk(
        i,
        ax + (bx - ax) * t,
        ay + (by - ay) * t,
        az + (bz - az) * t,
    )])
}
