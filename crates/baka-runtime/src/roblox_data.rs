//! Roblox data types: Vector3, Vector2, CFrame, Color3, UDim, UDim2,
//! Random, NumberRange, BrickColor, NumberSequence, ColorSequence, Rect,
//! Font, PhysicalProperties, TweenInfo, DateTime, Faces, Axes, Region3 and
//! the integer vectors.
//!
//! The implementation follows Roblox's documented arithmetic closely enough
//! for behavioral analysis: results are deterministic and use the same
//! conventions (LookVector is -Z, CFrame.Angles composes X then Y then Z).
//! Geometry queries that require an actual engine (touching parts, raycasts)
//! live in roblox.rs and are reported as simulated rather than invented.

use crate::error::*;
use crate::interp::Interp;
use crate::value::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

fn mt(i: &Interp, name: &str) -> Option<TableRef> {
    i.world.borrow_mut().mts.get(name).cloned()
}

fn udv(i: &Interp, kind: UserDataKind, mt_name: &str) -> Value {
    Value::UserData(Rc::new(UserData { kind, metatable: RefCell::new(mt(i, mt_name)) }))
}

pub fn mk_vec3(i: &Interp, x: f64, y: f64, z: f64) -> Value {
    udv(i, UserDataKind::Vector3(x, y, z), "Vector3")
}

pub fn mk_vec2(i: &Interp, x: f64, y: f64) -> Value {
    udv(i, UserDataKind::Vector2(x, y), "Vector2")
}

pub(crate) fn mk_cframe(i: &Interp, pos: [f64; 3], rot: [[f64; 3]; 3]) -> Value {
    udv(i, UserDataKind::CFrame { pos, rot }, "CFrame")
}

pub(crate) fn mk_color3(i: &Interp, r: f64, g: f64, b: f64) -> Value {
    udv(i, UserDataKind::Color3(r, g, b), "Color3")
}

pub(crate) fn mk_udim(i: &Interp, scale: f64, offset: f64) -> Value {
    udv(i, UserDataKind::UDim(scale, offset), "UDim")
}

pub(crate) fn mk_udim2(i: &Interp, xs: f64, xo: f64, ys: f64, yo: f64) -> Value {
    udv(i, UserDataKind::UDim2([xs, xo], [ys, yo]), "UDim2")
}

pub(crate) fn mk_vector3int16(i: &Interp, x: i64, y: i64, z: i64) -> Value {
    udv(i, UserDataKind::Vector3int16 { x, y, z }, "Vector3int16")
}

pub(crate) fn mk_vector2int16(i: &Interp, x: i64, y: i64) -> Value {
    udv(i, UserDataKind::Vector2int16 { x, y }, "Vector2int16")
}

pub(crate) fn mk_region3(i: &Interp, min: (f64, f64, f64), max: (f64, f64, f64)) -> Value {
    udv(i, UserDataKind::Region3 { min, max }, "Region3")
}

pub(crate) fn mk_region3int16(
    i: &Interp,
    min: (i64, i64, i64),
    max: (i64, i64, i64),
) -> Value {
    udv(i, UserDataKind::Region3int16 { min, max }, "Region3int16")
}

pub(crate) fn mk_faces(i: &Interp, bits: u8) -> Value {
    udv(i, UserDataKind::Faces(bits), "Faces")
}

pub(crate) fn mk_axes(i: &Interp, bits: u8) -> Value {
    udv(i, UserDataKind::Axes(bits), "Axes")
}

pub(crate) fn mk_datetime(i: &Interp, unix: i64, millis: u32) -> Value {
    udv(i, UserDataKind::DateTime { unix, millis }, "DateTime")
}

pub(crate) fn mk_ray(
    i: &Interp,
    origin: (f64, f64, f64),
    direction: (f64, f64, f64),
    unit: (f64, f64, f64),
) -> Value {
    udv(
        i,
        UserDataKind::Ray {
            origin,
            direction,
            unit,
        },
        "Ray",
    )
}

pub(crate) fn mk_number_range_value(i: &Interp, a: f64, b: f64) -> Value {
    udv(i, UserDataKind::NumberRange(a, b), "NumberRange")
}

fn mk_number_keypoint(i: &Interp, time: f64, value: f64, envelope: f64) -> Value {
    udv(
        i,
        UserDataKind::NumberSequenceKeypoint {
            time,
            value,
            envelope,
        },
        "NumberSequenceKeypoint",
    )
}

pub(crate) fn mk_number_sequence(i: &Interp, points: Vec<(f64, f64, f64)>) -> Value {
    udv(i, UserDataKind::NumberSequence(points), "NumberSequence")
}

fn mk_color_keypoint(i: &Interp, time: f64, color: (f64, f64, f64)) -> Value {
    udv(
        i,
        UserDataKind::ColorSequenceKeypoint { time, color },
        "ColorSequenceKeypoint",
    )
}

pub(crate) fn mk_color_sequence(i: &Interp, points: Vec<(f64, (f64, f64, f64))>) -> Value {
    udv(i, UserDataKind::ColorSequence(points), "ColorSequence")
}

pub(crate) fn mk_rect(i: &Interp, min: (f64, f64), max: (f64, f64)) -> Value {
    udv(i, UserDataKind::Rect { min, max }, "Rect")
}

pub(crate) fn mk_path2d_control_point(
    i: &Interp,
    position: ([f64; 2], [f64; 2]),
    left_tangent: ([f64; 2], [f64; 2]),
    right_tangent: ([f64; 2], [f64; 2]),
) -> Value {
    udv(
        i,
        UserDataKind::Path2DControlPoint {
            position,
            left_tangent,
            right_tangent,
        },
        "Path2DControlPoint",
    )
}

/// Reads a UDim2 userdata as its two scale/offset pairs.
fn as_udim2(v: &Value) -> Option<([f64; 2], [f64; 2])> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::UDim2(x, y) => Some((*x, *y)),
            _ => None,
        },
        _ => None,
    }
}

fn udim2_pair(i: &Interp, v: &([f64; 2], [f64; 2])) -> Value {
    mk_udim2(i, v.0[0], v.0[1], v.1[0], v.1[1])
}

pub(crate) fn mk_font(i: &Interp, family: String, weight: i64, style: i64) -> Value {
    udv(
        i,
        UserDataKind::Font {
            family,
            weight,
            style,
        },
        "Font",
    )
}

pub(crate) fn mk_physical_properties(
    i: &Interp,
    density: f64,
    friction: f64,
    elasticity: f64,
    friction_weight: f64,
    elasticity_weight: f64,
) -> Value {
    udv(
        i,
        UserDataKind::PhysicalProperties {
            density,
            friction,
            elasticity,
            friction_weight,
            elasticity_weight,
        },
        "PhysicalProperties",
    )
}

pub(crate) fn mk_tween_info(
    i: &Interp,
    time: f64,
    easing_style: i64,
    easing_direction: i64,
    repeat_count: i64,
    reverses: bool,
    delay_time: f64,
) -> Value {
    udv(
        i,
        UserDataKind::TweenInfo {
            time,
            easing_style,
            easing_direction,
            repeat_count,
            reverses,
            delay_time,
        },
        "TweenInfo",
    )
}

fn mk_random(i: &Interp, seed: u64) -> Value {
    udv(i, UserDataKind::Random(RefCell::new(seed)), "Random")
}

fn bind(name: &str) -> Value {
    builtin(name, vec![Value::from_str(name)], method)
}

pub(crate) fn identity_rot() -> [[f64; 3]; 3] {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

pub fn as_vec3(v: &Value) -> Option<(f64, f64, f64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector3(x, y, z) => Some((*x, *y, *z)),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_vec2(v: &Value) -> Option<(f64, f64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector2(x, y) => Some((*x, *y)),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_cframe(v: &Value) -> Option<([f64; 3], [[f64; 3]; 3])> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::CFrame { pos, rot } => Some((*pos, *rot)),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_color3(v: &Value) -> Option<(f64, f64, f64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Color3(r, g, b) => Some((*r, *g, *b)),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_vector3int16(v: &Value) -> Option<(i64, i64, i64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector3int16 { x, y, z } => Some((*x, *y, *z)),
            _ => None,
        },
        _ => None,
    }
}

pub fn as_vector2int16(v: &Value) -> Option<(i64, i64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector2int16 { x, y } => Some((*x, *y)),
            _ => None,
        },
        _ => None,
    }
}

fn num(args: &[Value], i: usize, fname: &str) -> LuaResult<f64> {
    expect_number(&args.get(i).cloned().unwrap_or(Value::Nil), fname, i + 1)
}

fn opt_num(args: &[Value], i: usize, fname: &str, default: f64) -> LuaResult<f64> {
    match args.get(i) {
        None | Some(Value::Nil) => Ok(default),
        Some(v) => expect_number(v, fname, i + 1),
    }
}

fn vec_arg(args: &[Value], i: usize, fname: &str) -> LuaResult<(f64, f64, f64)> {
    match args.get(i).and_then(as_vec3) {
        Some(v) => Ok(v),
        None => Err(lua_err(format!("bad argument #{} to '{fname}' (Vector3 expected)", i + 1))),
    }
}

fn one(v: Value) -> LuaResult<Vec<Value>> {
    Ok(vec![v])
}

fn table_ctor(i: &mut Interp, _name: &str, methods: &[(&str, fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>)]) -> TableRef {
    let t = i.table_ref(vec![]);
    for (m, f) in methods {
        i.register_in(&t, m, *f);
    }
    t
}

pub fn install(i: &mut Interp) {
    install_metatables(i);

    let v3 = table_ctor(i, "Vector3", &[
        ("new", rb_vector3_new),
        ("FromNormalId", rb_vector3_from_normal),
        ("FromAxis", rb_vector3_from_axis),
    ]);
    v3.borrow_mut().set_str("zero", mk_vec3(i, 0.0, 0.0, 0.0));
    v3.borrow_mut().set_str("one", mk_vec3(i, 1.0, 1.0, 1.0));
    v3.borrow_mut().set_str("xAxis", mk_vec3(i, 1.0, 0.0, 0.0));
    v3.borrow_mut().set_str("yAxis", mk_vec3(i, 0.0, 1.0, 0.0));
    v3.borrow_mut().set_str("zAxis", mk_vec3(i, 0.0, 0.0, 1.0));
    i.set_global("Vector3", Value::Table(v3));

    let v2 = table_ctor(i, "Vector2", &[("new", rb_vector2_new)]);
    v2.borrow_mut().set_str("zero", mk_vec2(i, 0.0, 0.0));
    v2.borrow_mut().set_str("one", mk_vec2(i, 1.0, 1.0));
    v2.borrow_mut().set_str("xAxis", mk_vec2(i, 1.0, 0.0));
    v2.borrow_mut().set_str("yAxis", mk_vec2(i, 0.0, 1.0));
    i.set_global("Vector2", Value::Table(v2));

    let v3i = table_ctor(i, "Vector3int16", &[("new", rb_vector3int16_new)]);
    i.set_global("Vector3int16", Value::Table(v3i));

    let v2i = table_ctor(i, "Vector2int16", &[("new", rb_vector2int16_new)]);
    i.set_global("Vector2int16", Value::Table(v2i));

    let cf = table_ctor(i, "CFrame", &[
        ("new", rb_cframe_new),
        ("lookAt", rb_cframe_look_at),
        ("Angles", rb_cframe_angles),
        ("fromEulerAnglesXYZ", rb_cframe_angles),
        ("fromEulerAnglesYXZ", rb_cframe_angles_yxz),
        ("fromAxisAngle", rb_cframe_axis_angle),
        ("fromMatrix", rb_cframe_from_matrix),
        ("fromRotationMatrix", rb_cframe_from_rotation_matrix),
    ]);
    cf.borrow_mut().set_str("identity", mk_cframe(i, [0.0; 3], identity_rot()));
    i.set_global("CFrame", Value::Table(cf));

    let color = table_ctor(i, "Color3", &[
        ("new", rb_color3_new),
        ("fromRGB", rb_color3_from_rgb),
        ("fromHSV", rb_color3_from_hsv),
        ("fromHex", rb_color3_from_hex),
    ]);
    i.set_global("Color3", Value::Table(color));

    let udim = table_ctor(i, "UDim", &[("new", rb_udim_new)]);
    i.set_global("UDim", Value::Table(udim));

    let udim2 = table_ctor(i, "UDim2", &[
        ("new", rb_udim2_new),
        ("fromScale", rb_udim2_from_scale),
        ("fromOffset", rb_udim2_from_offset),
    ]);
    i.set_global("UDim2", Value::Table(udim2));

    let random = table_ctor(i, "Random", &[("new", rb_random_new)]);
    i.set_global("Random", Value::Table(random));

    let nr = table_ctor(i, "NumberRange", &[("new", rb_numberrange_new)]);
    i.set_global("NumberRange", Value::Table(nr));

    let nskp = table_ctor(
        i,
        "NumberSequenceKeypoint",
        &[("new", rb_number_keypoint_new)],
    );
    i.set_global("NumberSequenceKeypoint", Value::Table(nskp));

    let ns = table_ctor(i, "NumberSequence", &[("new", rb_number_sequence_new)]);
    i.set_global("NumberSequence", Value::Table(ns));

    let cskp = table_ctor(
        i,
        "ColorSequenceKeypoint",
        &[("new", rb_color_keypoint_new)],
    );
    i.set_global("ColorSequenceKeypoint", Value::Table(cskp));

    let cs = table_ctor(i, "ColorSequence", &[("new", rb_color_sequence_new)]);
    i.set_global("ColorSequence", Value::Table(cs));

    let rect = table_ctor(i, "Rect", &[("new", rb_rect_new)]);
    i.set_global("Rect", Value::Table(rect));

    let path_point = table_ctor(
        i,
        "Path2DControlPoint",
        &[("new", rb_path2d_control_point_new)],
    );
    i.set_global("Path2DControlPoint", Value::Table(path_point));

    let region = table_ctor(i, "Region3", &[("new", rb_region3_new)]);
    i.set_global("Region3", Value::Table(region));

    let region16 = table_ctor(i, "Region3int16", &[("new", rb_region3int16_new)]);
    i.set_global("Region3int16", Value::Table(region16));

    let faces = table_ctor(i, "Faces", &[("new", rb_faces_new)]);
    i.set_global("Faces", Value::Table(faces));

    let axes = table_ctor(i, "Axes", &[("new", rb_axes_new)]);
    i.set_global("Axes", Value::Table(axes));

    let datetime = table_ctor(
        i,
        "DateTime",
        &[
            ("now", rb_datetime_now),
            ("fromUnixTimestamp", rb_datetime_from_unix),
            ("fromUnixTimestampMillis", rb_datetime_from_unix_millis),
            ("fromUniversalTime", rb_datetime_from_universal),
            ("fromLocalTime", rb_datetime_from_universal),
            ("fromIsoDate", rb_datetime_from_iso),
        ],
    );
    i.set_global("DateTime", Value::Table(datetime));

    let font = table_ctor(
        i,
        "Font",
        &[
            ("new", rb_font_new),
            ("fromEnum", rb_font_from_enum),
            ("fromName", rb_font_from_name),
        ],
    );
    i.set_global("Font", Value::Table(font));

    let physical = table_ctor(
        i,
        "PhysicalProperties",
        &[("new", rb_physical_properties_new)],
    );
    i.set_global("PhysicalProperties", Value::Table(physical));

    let tween_info = table_ctor(i, "TweenInfo", &[("new", rb_tween_info_new)]);
    i.set_global("TweenInfo", Value::Table(tween_info));

    let bc = table_ctor(i, "BrickColor", &[
        ("new", rb_brickcolor_new),
        ("palette", rb_brickcolor_palette),
        ("random", rb_brickcolor_random),
        ("White", rb_brickcolor_white),
        ("Red", rb_brickcolor_red),
        ("Blue", rb_brickcolor_blue),
        ("Green", rb_brickcolor_green),
        ("Black", rb_brickcolor_black),
        ("Gray", rb_brickcolor_gray),
        ("DarkGray", rb_brickcolor_darkgray),
        ("Yellow", rb_brickcolor_yellow),
    ]);
    i.set_global("BrickColor", Value::Table(bc));
}

fn install_metatables(i: &mut Interp) {
    let v3 = i.table_ref(vec![]);
    i.register_in(&v3, "__add", v3_add);
    i.register_in(&v3, "__sub", v3_sub);
    i.register_in(&v3, "__mul", v3_mul);
    i.register_in(&v3, "__div", v3_div);
    i.register_in(&v3, "__unm", v3_unm);
    i.register_in(&v3, "__eq", v3_eq);
    i.register_in(&v3, "__tostring", v3_tostring);
    i.world.borrow_mut().mts.insert("Vector3".into(), v3);

    let v2 = i.table_ref(vec![]);
    i.register_in(&v2, "__add", v2_add);
    i.register_in(&v2, "__sub", v2_sub);
    i.register_in(&v2, "__mul", v2_mul);
    i.register_in(&v2, "__div", v2_div);
    i.register_in(&v2, "__unm", v2_unm);
    i.register_in(&v2, "__eq", v2_eq);
    i.register_in(&v2, "__tostring", v2_tostring);
    i.world.borrow_mut().mts.insert("Vector2".into(), v2);

    let v3i = i.table_ref(vec![]);
    i.register_in(&v3i, "__add", v3i_add);
    i.register_in(&v3i, "__sub", v3i_sub);
    i.register_in(&v3i, "__mul", v3i_mul);
    i.register_in(&v3i, "__div", v3i_div);
    i.register_in(&v3i, "__unm", v3i_unm);
    i.register_in(&v3i, "__eq", v3i_eq);
    i.register_in(&v3i, "__tostring", v3i_tostring);
    i.world.borrow_mut().mts.insert("Vector3int16".into(), v3i);

    let v2i = i.table_ref(vec![]);
    i.register_in(&v2i, "__add", v2i_add);
    i.register_in(&v2i, "__sub", v2i_sub);
    i.register_in(&v2i, "__mul", v2i_mul);
    i.register_in(&v2i, "__div", v2i_div);
    i.register_in(&v2i, "__unm", v2i_unm);
    i.register_in(&v2i, "__eq", v2i_eq);
    i.register_in(&v2i, "__tostring", v2i_tostring);
    i.world.borrow_mut().mts.insert("Vector2int16".into(), v2i);

    for name in [
        "Region3",
        "Region3int16",
        "Faces",
        "Axes",
        "DateTime",
        "Ray",
    ] {
        let mt = i.table_ref(vec![]);
        i.register_in(&mt, "__eq", ud_eq);
        i.register_in(&mt, "__tostring", ud_tostring);
        i.world.borrow_mut().mts.insert(name.into(), mt);
    }

    let cf = i.table_ref(vec![]);
    i.register_in(&cf, "__mul", cf_mul);
    i.register_in(&cf, "__add", cf_add);
    i.register_in(&cf, "__sub", cf_sub);
    i.register_in(&cf, "__eq", cf_eq);
    i.register_in(&cf, "__tostring", cf_tostring);
    i.world.borrow_mut().mts.insert("CFrame".into(), cf);

    let c3 = i.table_ref(vec![]);
    i.register_in(&c3, "__eq", c3_eq);
    i.register_in(&c3, "__tostring", c3_tostring);
    i.world.borrow_mut().mts.insert("Color3".into(), c3);

    let u1 = i.table_ref(vec![]);
    i.register_in(&u1, "__eq", udim_eq);
    i.register_in(&u1, "__tostring", udim_tostring);
    i.world.borrow_mut().mts.insert("UDim".into(), u1);

    let u2 = i.table_ref(vec![]);
    i.register_in(&u2, "__eq", udim2_eq);
    i.register_in(&u2, "__tostring", udim2_tostring);
    i.world.borrow_mut().mts.insert("UDim2".into(), u2);

    let nr = i.table_ref(vec![]);
    i.register_in(&nr, "__eq", nr_eq);
    i.register_in(&nr, "__tostring", nr_tostring);
    i.world.borrow_mut().mts.insert("NumberRange".into(), nr);

    for name in [
        "NumberSequenceKeypoint",
        "NumberSequence",
        "ColorSequenceKeypoint",
        "ColorSequence",
        "Rect",
        "Path2DControlPoint",
        "Font",
        "PhysicalProperties",
        "TweenInfo",
    ] {
        let mt = i.table_ref(vec![]);
        i.register_in(&mt, "__eq", ud_eq);
        i.register_in(&mt, "__tostring", ud_tostring);
        i.world.borrow_mut().mts.insert(name.into(), mt);
    }

    let rand = i.table_ref(vec![]);
    i.register_in(&rand, "__tostring", random_tostring);
    i.world.borrow_mut().mts.insert("Random".into(), rand);

    let bc = i.table_ref(vec![]);
    i.register_in(&bc, "__eq", brick_eq);
    i.register_in(&bc, "__tostring", brick_tostring);
    i.world.borrow_mut().mts.insert("BrickColor".into(), bc);
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

fn rb_vector3_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "Vector3.new", 0.0)?;
    let y = opt_num(&args, 1, "Vector3.new", 0.0)?;
    let z = opt_num(&args, 2, "Vector3.new", 0.0)?;
    one(mk_vec3(i, x, y, z))
}

fn rb_vector3_from_normal(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let name = args.first().and_then(|v| v.as_string_lossy()).unwrap_or_default();
    let v = match name.as_str() {
        "Right" => (1.0, 0.0, 0.0),
        "Left" => (-1.0, 0.0, 0.0),
        "Top" => (0.0, 1.0, 0.0),
        "Bottom" => (0.0, -1.0, 0.0),
        "Back" => (0.0, 0.0, 1.0),
        "Front" => (0.0, 0.0, -1.0),
        _ => return Err(lua_err("Vector3.FromNormalId: invalid normal id")),
    };
    one(mk_vec3(i, v.0, v.1, v.2))
}

fn rb_vector3_from_axis(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let name = args.first().and_then(|v| v.as_string_lossy()).unwrap_or_default();
    let v = match name.as_str() {
        "X" => (1.0, 0.0, 0.0),
        "Y" => (0.0, 1.0, 0.0),
        "Z" => (0.0, 0.0, 1.0),
        _ => return Err(lua_err("Vector3.FromAxis: invalid axis")),
    };
    one(mk_vec3(i, v.0, v.1, v.2))
}

fn rb_vector2_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "Vector2.new", 0.0)?;
    let y = opt_num(&args, 1, "Vector2.new", 0.0)?;
    one(mk_vec2(i, x, y))
}

fn wrap_int16(value: i64) -> i64 {
    value as i16 as i64
}

fn to_int16(value: f64) -> i64 {
    wrap_int16(value.trunc() as i64)
}

fn rb_vector3int16_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "Vector3int16.new", 0.0)?;
    let y = opt_num(&args, 1, "Vector3int16.new", 0.0)?;
    let z = opt_num(&args, 2, "Vector3int16.new", 0.0)?;
    one(mk_vector3int16(i, to_int16(x), to_int16(y), to_int16(z)))
}

fn rb_vector2int16_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "Vector2int16.new", 0.0)?;
    let y = opt_num(&args, 1, "Vector2int16.new", 0.0)?;
    one(mk_vector2int16(i, to_int16(x), to_int16(y)))
}

fn rb_region3_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let min = vec_arg(&args, 0, "Region3.new")?;
    let max = vec_arg(&args, 1, "Region3.new")?;
    if min.0 > max.0 || min.1 > max.1 || min.2 > max.2 {
        return Err(lua_err(
            "Region3.new: the minimum extent must not exceed the maximum extent",
        ));
    }
    one(mk_region3(i, min, max))
}

fn rb_region3int16_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let min = args
        .first()
        .and_then(as_vector3int16)
        .ok_or_else(|| lua_err("Region3int16.new: Vector3int16 expected for minimum"))?;
    let max = args
        .get(1)
        .and_then(as_vector3int16)
        .ok_or_else(|| lua_err("Region3int16.new: Vector3int16 expected for maximum"))?;
    one(mk_region3int16(i, min, max))
}

fn normal_id_from_value(v: &Value) -> Option<u8> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::EnumItem { enum_name, value, .. } if enum_name == "NormalId" => {
                u8::try_from(*value).ok().filter(|n| *n <= 5)
            }
            _ => None,
        },
        _ => None,
    }
}

fn axis_from_value(v: &Value) -> Option<u8> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::EnumItem { enum_name, value, .. } if enum_name == "Axis" => {
                u8::try_from(*value).ok().filter(|n| *n <= 2)
            }
            UserDataKind::EnumItem { enum_name, value, .. } if enum_name == "NormalId" => {
                // A NormalId names the same direction as its axis:
                // Right/Left -> X, Top/Bottom -> Y, Back/Front -> Z.
                let n = u8::try_from(*value).ok().filter(|n| *n <= 5)?;
                Some(n % 3)
            }
            _ => None,
        },
        _ => None,
    }
}

fn rb_faces_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut bits = 0u8;
    for v in &args {
        match normal_id_from_value(v) {
            Some(n) => bits |= 1 << n,
            None => {
                return Err(lua_err(
                    "Faces.new: NormalId expected for every argument",
                ))
            }
        }
    }
    one(mk_faces(i, bits))
}

fn rb_axes_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut bits = 0u8;
    for v in &args {
        match axis_from_value(v) {
            Some(n) => bits |= 1 << n,
            None => return Err(lua_err("Axes.new: Axis or NormalId expected for every argument")),
        }
    }
    one(mk_axes(i, bits))
}

fn check_datetime_year(unix: i64) -> LuaResult<()> {
    let year = crate::stdlib::civil_from_unix(unix).0;
    if !(1400..=9999).contains(&year) {
        return Err(lua_err(
            "DateTime: timestamp is outside the supported year range 1400-9999",
        ));
    }
    Ok(())
}

fn rb_datetime_now(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let unix = crate::stdlib::EPOCH_BASE + i.world.borrow_mut().clock as i64;
    one(mk_datetime(i, unix, 0))
}

fn rb_datetime_from_unix(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let unix = num(&args, 0, "DateTime.fromUnixTimestamp")?.trunc() as i64;
    check_datetime_year(unix)?;
    one(mk_datetime(i, unix, 0))
}

fn rb_datetime_from_unix_millis(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let millis = num(&args, 0, "DateTime.fromUnixTimestampMillis")?.trunc() as i64;
    let unix = millis.div_euclid(1000);
    let rem = millis.rem_euclid(1000) as u32;
    check_datetime_year(unix)?;
    one(mk_datetime(i, unix, rem))
}

fn rb_datetime_from_universal(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let year = num(&args, 0, "DateTime.fromUniversalTime")?.trunc() as i64;
    let month = num(&args, 1, "DateTime.fromUniversalTime")?.trunc() as u32;
    let day = num(&args, 2, "DateTime.fromUniversalTime")?.trunc() as u32;
    let hour = opt_num(&args, 3, "DateTime.fromUniversalTime", 0.0)?.trunc() as i64;
    let minute = opt_num(&args, 4, "DateTime.fromUniversalTime", 0.0)?.trunc() as i64;
    let second = opt_num(&args, 5, "DateTime.fromUniversalTime", 0.0)?.trunc() as i64;
    let millis = opt_num(&args, 6, "DateTime.fromUniversalTime", 0.0)?.trunc() as i64;
    if !(1400..=9999).contains(&year) {
        return Err(lua_err(
            "DateTime.fromUniversalTime: year must be between 1400 and 9999",
        ));
    }
    if !(1..=12).contains(&month) {
        return Err(lua_err("DateTime.fromUniversalTime: month must be between 1 and 12"));
    }
    if !(1..=31).contains(&day) {
        return Err(lua_err("DateTime.fromUniversalTime: day must be between 1 and 31"));
    }
    if !(0..=23).contains(&hour) {
        return Err(lua_err("DateTime.fromUniversalTime: hour must be between 0 and 23"));
    }
    if !(0..=59).contains(&minute) {
        return Err(lua_err("DateTime.fromUniversalTime: minute must be between 0 and 59"));
    }
    if !(0..=59).contains(&second) {
        return Err(lua_err("DateTime.fromUniversalTime: second must be between 0 and 59"));
    }
    if !(0..=999).contains(&millis) {
        return Err(lua_err(
            "DateTime.fromUniversalTime: millisecond must be between 0 and 999",
        ));
    }
    let unix = crate::stdlib::days_from_civil(year, month, day) * 86_400
        + hour * 3600
        + minute * 60
        + second;
    one(mk_datetime(i, unix, millis as u32))
}

fn rb_datetime_from_iso(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let text = match args.first() {
        Some(Value::Str(s)) => String::from_utf8_lossy(s).into_owned(),
        _ => return Err(lua_err("DateTime.fromIsoDate: string expected")),
    };
    let (unix, millis) = parse_iso_date(&text)
        .ok_or_else(|| lua_err(format!("DateTime.fromIsoDate: '{text}' is not an ISO 8601 date")))?;
    check_datetime_year(unix)?;
    one(mk_datetime(i, unix, millis))
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff][Z]`. The sandbox has no timezone
/// database, so an explicit offset is accepted only when it is UTC.
pub(crate) fn parse_iso_date(text: &str) -> Option<(i64, u32)> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let chunk = bytes.get(from..from + len)?;
        if !chunk.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(chunk).ok()?.parse().ok()
    };
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits(0, 4)?;
    let month = digits(5, 2)? as u32;
    let day = digits(8, 2)? as u32;
    let sep = *bytes.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let hour = digits(11, 2)?;
    if bytes.get(13) != Some(&b':') || bytes.get(16) != Some(&b':') {
        return None;
    }
    let minute = digits(14, 2)?;
    let second = digits(17, 2)?;
    let mut pos = 19;
    let mut millis = 0u32;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let fraction = &text[start..pos];
        if fraction.is_empty() || fraction.len() > 9 {
            return None;
        }
        let taken = fraction.len().min(3);
        for ch in fraction.bytes().take(taken) {
            millis = millis * 10 + u32::from(ch - b'0');
        }
        for _ in taken..3 {
            millis *= 10;
        }
    }
    match bytes.get(pos) {
        None => {}
        Some(b'Z') | Some(b'z') if pos + 1 == bytes.len() => {}
        _ => return None,
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let unix = crate::stdlib::days_from_civil(year, month, day) * 86_400
        + hour * 3600
        + minute * 60
        + second;
    let check = crate::stdlib::civil_from_unix(unix);
    if check.0 != year || check.1 != month || check.2 != day {
        return None;
    }
    Some((unix, millis))
}

fn rb_cframe_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return one(mk_cframe(i, [0.0; 3], identity_rot()));
    }
    if args.len() == 1 {
        if let Some((p, r)) = as_cframe(&args[0]) {
            return one(mk_cframe(i, p, r));
        }
        if let Some((x, y, z)) = as_vec3(&args[0]) {
            return one(mk_cframe(i, [x, y, z], identity_rot()));
        }
    }
    if args.len() == 2 {
        let p = vec_arg(&args, 0, "CFrame.new")?;
        let t = vec_arg(&args, 1, "CFrame.new")?;
        let (pos, rot) = look_at_rotation([p.0, p.1, p.2], [t.0, t.1, t.2], [0.0, 1.0, 0.0]);
        return one(mk_cframe(i, pos, rot));
    }
    let x = opt_num(&args, 0, "CFrame.new", 0.0)?;
    let y = opt_num(&args, 1, "CFrame.new", 0.0)?;
    let z = opt_num(&args, 2, "CFrame.new", 0.0)?;
    if args.len() >= 6 {
        let lx = num(&args, 3, "CFrame.new")?;
        let ly = num(&args, 4, "CFrame.new")?;
        let lz = num(&args, 5, "CFrame.new")?;
        let (pos, rot) = look_at_rotation([x, y, z], [lx, ly, lz], [0.0, 1.0, 0.0]);
        return one(mk_cframe(i, pos, rot));
    }
    one(mk_cframe(i, [x, y, z], identity_rot()))
}

fn rb_cframe_look_at(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let p = vec_arg(&args, 0, "CFrame.lookAt")?;
    let t = vec_arg(&args, 1, "CFrame.lookAt")?;
    let up = match args.get(2) {
        None | Some(Value::Nil) => (0.0, 1.0, 0.0),
        Some(v) => match as_vec3(v) {
            Some(u) => u,
            None => return Err(lua_err("CFrame.lookAt: up vector must be a Vector3")),
        },
    };
    let (pos, rot) = look_at_rotation([p.0, p.1, p.2], [t.0, t.1, t.2], [up.0, up.1, up.2]);
    one(mk_cframe(i, pos, rot))
}

fn rb_cframe_angles(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let rx = opt_num(&args, 0, "CFrame.Angles", 0.0)?;
    let ry = opt_num(&args, 1, "CFrame.Angles", 0.0)?;
    let rz = opt_num(&args, 2, "CFrame.Angles", 0.0)?;
    one(mk_cframe(i, [0.0; 3], euler_rot(rx, ry, rz)))
}

fn rb_cframe_angles_yxz(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let rx = opt_num(&args, 0, "CFrame.fromEulerAnglesYXZ", 0.0)?;
    let ry = opt_num(&args, 1, "CFrame.fromEulerAnglesYXZ", 0.0)?;
    let rz = opt_num(&args, 2, "CFrame.fromEulerAnglesYXZ", 0.0)?;
    let r = mul3(&rot_y(ry), &mul3(&rot_x(rx), &rot_z(rz)));
    one(mk_cframe(i, [0.0; 3], r))
}

fn rb_cframe_axis_angle(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let axis = vec_arg(&args, 0, "CFrame.fromAxisAngle")?;
    let angle = num(&args, 1, "CFrame.fromAxisAngle")?;
    let len = (axis.0 * axis.0 + axis.1 * axis.1 + axis.2 * axis.2).sqrt();
    if len == 0.0 {
        return one(mk_cframe(i, [0.0; 3], identity_rot()));
    }
    let (x, y, z) = (axis.0 / len, axis.1 / len, axis.2 / len);
    let c = angle.cos();
    let s = angle.sin();
    let t = 1.0 - c;
    let r = [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ];
    one(mk_cframe(i, [0.0; 3], r))
}

fn rb_cframe_from_matrix(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let p = vec_arg(&args, 0, "CFrame.fromMatrix")?;
    let vx = vec_arg(&args, 1, "CFrame.fromMatrix")?;
    let vy = vec_arg(&args, 2, "CFrame.fromMatrix")?;
    let vz = match args.get(3) {
        None | Some(Value::Nil) => {
            let cross = (vy.1 * vx.2 - vy.2 * vx.1, vy.2 * vx.0 - vy.0 * vx.2, vy.0 * vx.1 - vy.1 * vx.0);
            (-cross.0, -cross.1, -cross.2)
        }
        Some(v) => match as_vec3(v) {
            Some(z) => z,
            None => return Err(lua_err("CFrame.fromMatrix: Vector3 expected")),
        },
    };
    let rot = [
        [vx.0, vy.0, vz.0],
        [vx.1, vy.1, vz.1],
        [vx.2, vy.2, vz.2],
    ];
    one(mk_cframe(i, [p.0, p.1, p.2], rot))
}

fn rb_cframe_from_rotation_matrix(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let vx = vec_arg(&args, 0, "CFrame.fromRotationMatrix")?;
    let vy = vec_arg(&args, 1, "CFrame.fromRotationMatrix")?;
    let vz = vec_arg(&args, 2, "CFrame.fromRotationMatrix")?;
    let rot = [
        [vx.0, vy.0, vz.0],
        [vx.1, vy.1, vz.1],
        [vx.2, vy.2, vz.2],
    ];
    one(mk_cframe(i, [0.0; 3], rot))
}

pub fn rb_color3_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let r = opt_num(&args, 0, "Color3.new", 0.0)?.clamp(0.0, 1.0);
    let g = opt_num(&args, 1, "Color3.new", 0.0)?.clamp(0.0, 1.0);
    let b = opt_num(&args, 2, "Color3.new", 0.0)?.clamp(0.0, 1.0);
    one(mk_color3(i, r, g, b))
}

pub fn rb_color3_from_rgb(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let r = (opt_num(&args, 0, "Color3.fromRGB", 0.0)? / 255.0).clamp(0.0, 1.0);
    let g = (opt_num(&args, 1, "Color3.fromRGB", 0.0)? / 255.0).clamp(0.0, 1.0);
    let b = (opt_num(&args, 2, "Color3.fromRGB", 0.0)? / 255.0).clamp(0.0, 1.0);
    one(mk_color3(i, r, g, b))
}

fn rb_color3_from_hsv(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let h = opt_num(&args, 0, "Color3.fromHSV", 0.0)?.rem_euclid(1.0);
    let s = opt_num(&args, 1, "Color3.fromHSV", 0.0)?.clamp(0.0, 1.0);
    let v = opt_num(&args, 2, "Color3.fromHSV", 0.0)?.clamp(0.0, 1.0);
    let (r, g, b) = hsv_to_rgb(h, s, v);
    one(mk_color3(i, r, g, b))
}

fn rb_color3_from_hex(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let text = args.first().and_then(|v| v.as_string_lossy()).unwrap_or_default();
    let hex = text.trim_start_matches('#');
    let parse = |s: &str| u8::from_str_radix(s, 16).unwrap_or(0) as f64 / 255.0;
    if hex.len() != 6 {
        return Err(lua_err("Color3.fromHex: invalid hex color"));
    }
    one(mk_color3(i, parse(&hex[0..2]), parse(&hex[2..4]), parse(&hex[4..6])))
}

fn rb_udim_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let scale = opt_num(&args, 0, "UDim.new", 0.0)?;
    let offset = opt_num(&args, 1, "UDim.new", 0.0)?;
    one(mk_udim(i, scale, offset))
}

fn rb_udim2_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.len() >= 4 {
        let xs = num(&args, 0, "UDim2.new")?;
        let xo = num(&args, 1, "UDim2.new")?;
        let ys = num(&args, 2, "UDim2.new")?;
        let yo = num(&args, 3, "UDim2.new")?;
        return one(mk_udim2(i, xs, xo, ys, yo));
    }
    if args.len() == 2 {
        if let (Value::UserData(a), Value::UserData(b)) = (&args[0], &args[1]) {
            if let (UserDataKind::UDim(xs, xo), UserDataKind::UDim(ys, yo)) = (&a.kind, &b.kind) {
                return one(mk_udim2(i, *xs, *xo, *ys, *yo));
            }
        }
    }
    let xs = opt_num(&args, 0, "UDim2.new", 0.0)?;
    let xo = opt_num(&args, 1, "UDim2.new", 0.0)?;
    let ys = opt_num(&args, 2, "UDim2.new", 0.0)?;
    let yo = opt_num(&args, 3, "UDim2.new", 0.0)?;
    one(mk_udim2(i, xs, xo, ys, yo))
}

fn rb_udim2_from_scale(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "UDim2.fromScale", 0.0)?;
    let y = opt_num(&args, 1, "UDim2.fromScale", 0.0)?;
    one(mk_udim2(i, x, 0.0, y, 0.0))
}

fn rb_udim2_from_offset(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let x = opt_num(&args, 0, "UDim2.fromOffset", 0.0)?;
    let y = opt_num(&args, 1, "UDim2.fromOffset", 0.0)?;
    one(mk_udim2(i, 0.0, x, 0.0, y))
}

fn rb_random_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let seed = match args.first() {
        Some(Value::Int(n)) => *n as u64,
        Some(Value::Num(n)) => n.to_bits(),
        Some(Value::Nil) | None => i.rng_next(),
        Some(_) => return Err(lua_err("Random.new: number expected")),
    };
    one(mk_random(i, seed ^ 0x9E3779B97F4A7C15))
}

fn rb_numberrange_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let a = num(&args, 0, "NumberRange.new")?;
    let b = match args.get(1) {
        None | Some(Value::Nil) => a,
        Some(v) => expect_number(v, "NumberRange.new", 2)?,
    };
    one(udv(i, UserDataKind::NumberRange(a.min(b), a.max(b)), "NumberRange"))
}

fn sequence_time(time: f64, fname: &str) -> LuaResult<f64> {
    if !(0.0..=1.0).contains(&time) {
        return Err(lua_err(format!(
            "{fname}: Time must be between 0 and 1, got {time}"
        )));
    }
    Ok(time)
}

fn number_keypoint_from(v: &Value) -> Option<(f64, f64, f64)> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::NumberSequenceKeypoint {
                time,
                value,
                envelope,
            } => Some((*time, *value, *envelope)),
            _ => None,
        },
        Value::Table(t) => {
            let t = t.borrow();
            let value = t.get_str("Value").as_f64()?;
            let time = t.get_str("Time").as_f64().unwrap_or(0.0);
            let envelope = t.get_str("Envelope").as_f64().unwrap_or(0.0);
            Some((time, value, envelope))
        }
        _ => None,
    }
}

fn color_keypoint_from(v: &Value) -> Option<(f64, (f64, f64, f64))> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::ColorSequenceKeypoint { time, color } => Some((*time, *color)),
            _ => as_color3(v).map(|c| (0.0, c)),
        },
        Value::Table(t) => {
            let t = t.borrow();
            let color = t.get_str("Value");
            let color = as_color3(&color)?;
            let time = t.get_str("Time").as_f64().unwrap_or(0.0);
            Some((time, color))
        }
        _ => None,
    }
}

fn rb_number_keypoint_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let time = sequence_time(num(&args, 0, "NumberSequenceKeypoint.new")?, "NumberSequenceKeypoint.new")?;
    let value = num(&args, 1, "NumberSequenceKeypoint.new")?;
    let envelope = opt_num(&args, 2, "NumberSequenceKeypoint.new", 0.0)?;
    if envelope < 0.0 {
        return Err(lua_err(
            "NumberSequenceKeypoint.new: Envelope must not be negative",
        ));
    }
    one(mk_number_keypoint(i, time, value, envelope))
}

fn rb_number_sequence_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let points = if args.len() >= 2 {
        let first = num(&args, 0, "NumberSequence.new")?;
        let last = num(&args, 1, "NumberSequence.new")?;
        vec![(0.0, first, 0.0), (1.0, last, 0.0)]
    } else if let Some(value) = args.first().and_then(|v| v.as_f64()) {
        vec![(0.0, value, 0.0), (1.0, value, 0.0)]
    } else if let Some(table) = args.first().and_then(|v| v.as_table()) {
        let count = table.borrow().length() as i64;
        let mut points = Vec::new();
        for index in 1..=count {
            let entry = table.borrow().get(&LuaKey::Int(index));
            let point = number_keypoint_from(&entry).ok_or_else(|| {
                lua_err(format!(
                    "NumberSequence.new: keypoint {index} must be a NumberSequenceKeypoint or a table with Time, Value and Envelope"
                ))
            })?;
            sequence_time(point.0, "NumberSequence.new")?;
            if point.2 < 0.0 {
                return Err(lua_err(format!(
                    "NumberSequence.new: keypoint {index} has a negative envelope"
                )));
            }
            points.push(point);
        }
        points
    } else {
        return Err(lua_err(
            "NumberSequence.new: number, pair of numbers or keypoint table expected",
        ));
    };
    if points.len() < 2 {
        return Err(lua_err(
            "NumberSequence.new: at least two keypoints are required",
        ));
    }
    one(mk_number_sequence(i, points))
}

fn rb_color_keypoint_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let time = sequence_time(num(&args, 0, "ColorSequenceKeypoint.new")?, "ColorSequenceKeypoint.new")?;
    let color = args
        .get(1)
        .and_then(as_color3)
        .ok_or_else(|| lua_err("ColorSequenceKeypoint.new: Color3 expected"))?;
    one(mk_color_keypoint(i, time, color))
}

fn rb_color_sequence_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let points = if args.len() >= 2 {
        let first = as_color3(&args[0])
            .ok_or_else(|| lua_err("ColorSequence.new: Color3 expected"))?;
        let last = as_color3(&args[1])
            .ok_or_else(|| lua_err("ColorSequence.new: Color3 expected"))?;
        vec![(0.0, first), (1.0, last)]
    } else if let Some(color) = args.first().and_then(as_color3) {
        vec![(0.0, color), (1.0, color)]
    } else if let Some(table) = args.first().and_then(|v| v.as_table()) {
        let count = table.borrow().length() as i64;
        let mut points = Vec::new();
        for index in 1..=count {
            let entry = table.borrow().get(&LuaKey::Int(index));
            let point = color_keypoint_from(&entry).ok_or_else(|| {
                lua_err(format!(
                    "ColorSequence.new: entry {index} must be a Color3 or ColorSequenceKeypoint"
                ))
            })?;
            let time = if matches!(
                entry,
                Value::UserData(ref u) if matches!(u.kind, UserDataKind::ColorSequenceKeypoint { .. })
            ) {
                sequence_time(point.0, "ColorSequence.new")?
            } else if count <= 1 {
                0.0
            } else {
                (index - 1) as f64 / (count - 1) as f64
            };
            points.push((time, point.1));
        }
        points
    } else {
        return Err(lua_err(
            "ColorSequence.new: Color3, pair of colors or keypoint table expected",
        ));
    };
    if points.len() < 2 {
        return Err(lua_err(
            "ColorSequence.new: at least two keypoints are required",
        ));
    }
    one(mk_color_sequence(i, points))
}

fn rb_rect_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        return one(mk_rect(i, (0.0, 0.0), (0.0, 0.0)));
    }
    if args.len() == 1 {
        if let Value::UserData(u) = &args[0] {
            if let UserDataKind::Rect { min, max } = &u.kind {
                return one(mk_rect(i, *min, *max));
            }
        }
    }
    if args.len() == 2 {
        if let (Some(min), Some(max)) = (as_vec2(&args[0]), as_vec2(&args[1])) {
            return one(mk_rect(i, min, max));
        }
    }
    if args.len() >= 4 {
        let min = (
            num(&args, 0, "Rect.new")?,
            num(&args, 1, "Rect.new")?,
        );
        let max = (
            num(&args, 2, "Rect.new")?,
            num(&args, 3, "Rect.new")?,
        );
        return one(mk_rect(i, min, max));
    }
    Err(lua_err(
        "Rect.new: (minX, minY, maxX, maxY) or (Vector2, Vector2) expected",
    ))
}

fn rb_path2d_control_point_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    const ZERO: ([f64; 2], [f64; 2]) = ([0.0, 0.0], [0.0, 0.0]);
    let position = match args.first() {
        None => return one(mk_path2d_control_point(i, ZERO, ZERO, ZERO)),
        Some(value) => as_udim2(value)
            .ok_or_else(|| lua_err("Path2DControlPoint.new: UDim2 position expected"))?,
    };
    if args.len() == 1 {
        return one(mk_path2d_control_point(i, position, ZERO, ZERO));
    }
    if args.len() == 3 {
        let left = as_udim2(&args[1])
            .ok_or_else(|| lua_err("Path2DControlPoint.new: UDim2 left tangent expected"))?;
        let right = as_udim2(&args[2])
            .ok_or_else(|| lua_err("Path2DControlPoint.new: UDim2 right tangent expected"))?;
        return one(mk_path2d_control_point(i, position, left, right));
    }
    Err(lua_err(
        "Path2DControlPoint.new: (Position, LeftTangent, RightTangent) expected",
    ))
}

fn enum_i64_arg(
    args: &[Value],
    index: usize,
    category: &str,
    default: i64,
    fname: &str,
) -> LuaResult<i64> {
    match args.get(index) {
        None | Some(Value::Nil) => Ok(default),
        Some(Value::UserData(u)) => match &u.kind {
            UserDataKind::EnumItem {
                enum_name, value, ..
            } if enum_name == category => Ok(*value),
            _ => Err(lua_err(format!(
                "{fname}: Enum.{category} expected for argument #{}",
                index + 1
            ))),
        },
        Some(Value::Int(value)) => Ok(*value),
        Some(Value::Num(value)) => Ok(*value as i64),
        Some(_) => Err(lua_err(format!(
            "{fname}: Enum.{category} expected for argument #{}",
            index + 1
        ))),
    }
}

fn legacy_font_parts(item: &str) -> (String, i64, i64) {
    let weight = if let Some(base) = item.strip_suffix("Black") {
        (base.to_string(), 900, 0)
    } else if let Some(base) = item.strip_suffix("ExtraBold") {
        (base.to_string(), 800, 0)
    } else if let Some(base) = item.strip_suffix("Bold") {
        (base.to_string(), 700, 0)
    } else if let Some(base) = item.strip_suffix("Medium") {
        (base.to_string(), 500, 0)
    } else if let Some(base) = item.strip_suffix("Light") {
        (base.to_string(), 300, 0)
    } else if let Some(base) = item.strip_suffix("Italic") {
        (base.to_string(), 400, 1)
    } else {
        return (item.to_string(), 400, 0);
    };
    (weight.0, weight.1, weight.2)
}

fn rb_font_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let family = args
        .first()
        .map(|v| expect_string(v, "Font.new", 1))
        .transpose()?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    if family.is_empty() {
        return Err(lua_err("Font.new: family must be a non-empty string"));
    }
    let weight = enum_i64_arg(&args, 1, "FontWeight", 400, "Font.new")?;
    let style = enum_i64_arg(&args, 2, "FontStyle", 0, "Font.new")?;
    one(mk_font(i, family, weight, style))
}

fn rb_font_from_enum(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (family, weight, style) = match args.first() {
        Some(Value::UserData(u)) => match &u.kind {
            UserDataKind::EnumItem {
                enum_name, item, ..
            } if enum_name == "Font" => legacy_font_parts(item),
            _ => return Err(lua_err("Font.fromEnum: Enum.Font expected")),
        },
        _ => return Err(lua_err("Font.fromEnum: Enum.Font expected")),
    };
    one(mk_font(i, family, weight, style))
}

fn rb_font_from_name(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let family = args
        .first()
        .map(|v| expect_string(v, "Font.fromName", 1))
        .transpose()?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    if family.is_empty() {
        return Err(lua_err("Font.fromName: family must be a non-empty string"));
    }
    let weight = enum_i64_arg(&args, 1, "FontWeight", 400, "Font.fromName")?;
    let style = enum_i64_arg(&args, 2, "FontStyle", 0, "Font.fromName")?;
    one(mk_font(i, family, weight, style))
}

fn rb_physical_properties_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(Value::UserData(u)) = args.first() {
        if let UserDataKind::EnumItem {
            enum_name, item, ..
        } = &u.kind
        {
            if enum_name == "Material" {
                // Only the plastic defaults are documented as concrete
                // numbers; every material keeps them and records the
                // approximation instead of inventing engine constants.
                i.note_simulated(&format!(
                    "PhysicalProperties.new(Enum.Material.{item}) uses plastic defaults"
                ));
                return one(mk_physical_properties(i, 0.7, 0.3, 0.5, 1.0, 1.0));
            }
        }
    }
    let density = num(&args, 0, "PhysicalProperties.new")?;
    let friction = num(&args, 1, "PhysicalProperties.new")?;
    let elasticity = num(&args, 2, "PhysicalProperties.new")?;
    let friction_weight = opt_num(&args, 3, "PhysicalProperties.new", 1.0)?;
    let elasticity_weight = opt_num(&args, 4, "PhysicalProperties.new", 1.0)?;
    if density < 0.0 || friction < 0.0 || elasticity < 0.0 {
        return Err(lua_err(
            "PhysicalProperties.new: density, friction and elasticity must not be negative",
        ));
    }
    if friction_weight <= 0.0 || elasticity_weight <= 0.0 {
        return Err(lua_err(
            "PhysicalProperties.new: friction and elasticity weights must be positive",
        ));
    }
    one(mk_physical_properties(
        i,
        density,
        friction,
        elasticity,
        friction_weight,
        elasticity_weight,
    ))
}

fn rb_tween_info_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let time = opt_num(&args, 0, "TweenInfo.new", 1.0)?;
    let easing_style = enum_i64_arg(&args, 1, "EasingStyle", 3, "TweenInfo.new")?;
    let easing_direction = enum_i64_arg(&args, 2, "EasingDirection", 1, "TweenInfo.new")?;
    let repeat_count = match args.get(3) {
        None | Some(Value::Nil) => 0,
        Some(v) => expect_int(v, "TweenInfo.new", 4)?,
    };
    let reverses = match args.get(4) {
        None | Some(Value::Nil) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(lua_err("TweenInfo.new: boolean expected for argument #5")),
    };
    let delay_time = opt_num(&args, 5, "TweenInfo.new", 0.0)?;
    if time < 0.0 || repeat_count < 0 || delay_time < 0.0 {
        return Err(lua_err(
            "TweenInfo.new: Time, RepeatCount and DelayTime must not be negative",
        ));
    }
    one(mk_tween_info(
        i,
        time,
        easing_style,
        easing_direction,
        repeat_count,
        reverses,
        delay_time,
    ))
}

fn brick_color(i: &Interp, number: i64, name: &str, r: f64, g: f64, b: f64) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("Number".to_string(), Value::Int(number));
    fields.insert("Name".to_string(), Value::from_str(name));
    fields.insert("Color".to_string(), mk_color3(i, r, g, b));
    fields.insert("r".to_string(), Value::Num(r));
    fields.insert("g".to_string(), Value::Num(g));
    fields.insert("b".to_string(), Value::Num(b));
    udv(i, UserDataKind::Opaque { kind: "BrickColor".into(), fields: RefCell::new(fields) }, "BrickColor")
}

fn brick_named(_i: &Interp, name: &str) -> (i64, &'static str, f64, f64, f64) {
    match name.to_ascii_lowercase().as_str() {
        "white" | "institutional white" => (1, "Institutional white", 0.972, 0.972, 0.972),
        "black" | "really black" => (1003, "Really black", 0.106, 0.106, 0.106),
        "red" | "really red" => (1004, "Really red", 0.768, 0.156, 0.109),
        "blue" | "bright blue" => (23, "Bright blue", 0.050, 0.411, 0.674),
        "green" | "bright green" => (37, "Bright green", 0.294, 0.592, 0.294),
        "yellow" | "bright yellow" => (24, "Bright yellow", 0.960, 0.803, 0.188),
        "gray" | "medium stone grey" | "194" => (194, "Medium stone grey", 0.639, 0.635, 0.647),
        "darkgray" | "dark stone grey" | "199" => (199, "Dark stone grey", 0.388, 0.372, 0.384),
        "1" => (1, "Institutional white", 0.972, 0.972, 0.972),
        "1003" => (1003, "Really black", 0.106, 0.106, 0.106),
        "1004" => (1004, "Really red", 0.768, 0.156, 0.109),
        "23" => (23, "Bright blue", 0.050, 0.411, 0.674),
        "37" => (37, "Bright green", 0.294, 0.592, 0.294),
        "24" => (24, "Bright yellow", 0.960, 0.803, 0.188),
        _ => (0, "Custom", 0.5, 0.5, 0.5),
    }
}

pub(crate) fn brickcolor_by_name(i: &Interp, name: &str) -> Value {
    let (num, label, r, g, b) = brick_named(i, name);
    brick_color(i, if num == 0 { 194 } else { num }, label, r, g, b)
}

fn rb_brickcolor_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    match args.first() {
        Some(Value::Int(n)) => {
            let (_num, name, r, g, b) = brick_named(i, &format!("{n}"));
            one(brick_color(i, *n, name, r, g, b))
        }
        Some(Value::Num(n)) => {
            let (_, name, r, g, b) = brick_named(i, &format!("{n}"));
            one(brick_color(i, *n as i64, name, r, g, b))
        }
        Some(Value::Str(s)) => {
            let text = String::from_utf8_lossy(s);
            let (num, name, r, g, b) = brick_named(i, &text);
            one(brick_color(i, if num == 0 { 1000 } else { num }, name, r, g, b))
        }
        Some(Value::UserData(u)) => {
            if let UserDataKind::Color3(r, g, b) = &u.kind {
                one(brick_color(i, 1000, "Custom", *r, *g, *b))
            } else {
                Err(lua_err("BrickColor.new: unsupported argument"))
            }
        }
        _ => Err(lua_err("BrickColor.new: argument expected")),
    }
}

fn rb_brickcolor_palette(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = match args.first() {
        None | Some(Value::Nil) => 1,
        Some(v) => v.as_i64().unwrap_or(1),
    };
    let colors = [
        (1, "Institutional white", 0.972, 0.972, 0.972),
        (1003, "Really black", 0.106, 0.106, 0.106),
        (1004, "Really red", 0.768, 0.156, 0.109),
        (23, "Bright blue", 0.050, 0.411, 0.674),
        (37, "Bright green", 0.294, 0.592, 0.294),
        (24, "Bright yellow", 0.960, 0.803, 0.188),
    ];
    let idx = (n.clamp(1, colors.len() as i64) - 1) as usize;
    let c = colors[idx];
    one(brick_color(i, c.0, c.1, c.2, c.3, c.4))
}

fn rb_brickcolor_random(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let n = (i.rng_next() % 6) as i64 + 1;
    rb_brickcolor_palette(i, vec![Value::Int(n)])
}

fn rb_brickcolor_white(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 1, "Institutional white", 0.972, 0.972, 0.972))
}

fn rb_brickcolor_red(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 1004, "Really red", 0.768, 0.156, 0.109))
}

fn rb_brickcolor_blue(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 23, "Bright blue", 0.050, 0.411, 0.674))
}

fn rb_brickcolor_green(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 37, "Bright green", 0.294, 0.592, 0.294))
}

fn rb_brickcolor_black(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 1003, "Really black", 0.106, 0.106, 0.106))
}

fn rb_brickcolor_gray(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 194, "Medium stone grey", 0.639, 0.635, 0.647))
}

fn rb_brickcolor_darkgray(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 199, "Dark stone grey", 0.388, 0.372, 0.384))
}

fn rb_brickcolor_yellow(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    one(brick_color(i, 24, "Bright yellow", 0.960, 0.803, 0.188))
}

// ---------------------------------------------------------------------------
// Indexing
// ---------------------------------------------------------------------------

pub fn index_userdata(i: &mut Interp, u: &UserData, key: &str) -> Option<Value> {
    match &u.kind {
        UserDataKind::Vector3(x, y, z) => match key {
            "X" => Some(Value::Num(*x)),
            "Y" => Some(Value::Num(*y)),
            "Z" => Some(Value::Num(*z)),
            "Magnitude" => Some(Value::Num((x * x + y * y + z * z).sqrt())),
            "Unit" => {
                let m = (x * x + y * y + z * z).sqrt();
                Some(mk_vec3(i, x / m, y / m, z / m))
            }
            "Dot" | "Cross" | "Lerp" | "FuzzyEq" | "Abs" | "Ceil" | "Floor" | "Sign" | "Round" | "Min" | "Max" | "Angle" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Vector2(x, y) => match key {
            "X" => Some(Value::Num(*x)),
            "Y" => Some(Value::Num(*y)),
            "Magnitude" => Some(Value::Num((x * x + y * y).sqrt())),
            "Unit" => {
                let m = (x * x + y * y).sqrt();
                Some(mk_vec2(i, x / m, y / m))
            }
            "Dot" | "Lerp" | "Abs" | "Ceil" | "Floor" | "Sign" | "Round" | "Min" | "Max" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Vector3int16 { x, y, z } => match key {
            "X" => Some(Value::Int(*x)),
            "Y" => Some(Value::Int(*y)),
            "Z" => Some(Value::Int(*z)),
            _ => None,
        },
        UserDataKind::Vector2int16 { x, y } => match key {
            "X" => Some(Value::Int(*x)),
            "Y" => Some(Value::Int(*y)),
            _ => None,
        },
        UserDataKind::Region3 { min, max } => match key {
            "CFrame" => Some(mk_cframe(
                i,
                [
                    (min.0 + max.0) / 2.0,
                    (min.1 + max.1) / 2.0,
                    (min.2 + max.2) / 2.0,
                ],
                identity_rot(),
            )),
            "Size" => Some(mk_vec3(
                i,
                max.0 - min.0,
                max.1 - min.1,
                max.2 - min.2,
            )),
            _ => None,
        },
        UserDataKind::Region3int16 { min, max } => match key {
            "Min" => Some(mk_vector3int16(i, min.0, min.1, min.2)),
            "Max" => Some(mk_vector3int16(i, max.0, max.1, max.2)),
            _ => None,
        },
        UserDataKind::DateTime { unix, millis } => match key {
            "UnixTimestamp" => Some(Value::Int(*unix)),
            "UnixTimestampMillis" => Some(Value::Int(unix * 1000 + *millis as i64)),
            "Millisecond" => Some(Value::Int(*millis as i64)),
            "Second" | "Minute" | "Hour" | "Day" | "Month" | "Year" => {
                let c = crate::stdlib::civil_from_unix(*unix);
                let field = match key {
                    "Second" => c.5 as i64,
                    "Minute" => c.4 as i64,
                    "Hour" => c.3 as i64,
                    "Day" => c.2 as i64,
                    "Month" => c.1 as i64,
                    _ => c.0,
                };
                Some(Value::Int(field))
            }
            "FormatUniversalTime" | "FormatLocalTime" | "ToIsoDate" | "ToUniversalTime"
            | "ToLocalTime" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Faces(bits) => match key {
            "Top" | "Bottom" | "Left" | "Right" | "Front" | "Back" => {
                let index = match key {
                    "Right" => 0,
                    "Top" => 1,
                    "Back" => 2,
                    "Left" => 3,
                    "Bottom" => 4,
                    _ => 5,
                };
                Some(Value::Bool(bits & (1 << index) != 0))
            }
            _ => None,
        },
        UserDataKind::Axes(bits) => match key {
            "X" | "Left" | "Right" => Some(Value::Bool(bits & 1 != 0)),
            "Y" | "Top" | "Bottom" => Some(Value::Bool(bits & 2 != 0)),
            "Z" | "Front" | "Back" => Some(Value::Bool(bits & 4 != 0)),
            _ => None,
        },
        UserDataKind::Ray {
            origin,
            direction,
            unit,
        } => match key {
            "Origin" => Some(mk_vec3(i, origin.0, origin.1, origin.2)),
            "Direction" => Some(mk_vec3(i, direction.0, direction.1, direction.2)),
            "Unit" => Some(mk_vec3(i, unit.0, unit.1, unit.2)),
            "ClosestPoint" | "Distance" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::CFrame { pos, rot } => match key {
            "X" => Some(Value::Num(pos[0])),
            "Y" => Some(Value::Num(pos[1])),
            "Z" => Some(Value::Num(pos[2])),
            "Position" | "p" => Some(mk_vec3(i, pos[0], pos[1], pos[2])),
            "LookVector" => Some(mk_vec3(i, -rot[0][2], -rot[1][2], -rot[2][2])),
            "RightVector" => Some(mk_vec3(i, rot[0][0], rot[1][0], rot[2][0])),
            "UpVector" => Some(mk_vec3(i, rot[0][1], rot[1][1], rot[2][1])),
            "XVector" | "YVector" | "ZVector" => Some(bind(key)),
            "Rotation" => Some(mk_cframe(i, [0.0; 3], *rot)),
            "Inverse" | "Lerp" | "ToWorldSpace" | "ToObjectSpace" | "PointToWorldSpace"
            | "PointToObjectSpace" | "VectorToWorldSpace" | "VectorToObjectSpace"
            | "ToEulerAnglesXYZ" | "ToEulerAnglesYXZ" | "ToOrientation" | "GetComponents" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Color3(r, g, b) => match key {
            "R" => Some(Value::Num(*r)),
            "G" => Some(Value::Num(*g)),
            "B" => Some(Value::Num(*b)),
            "Lerp" | "ToHex" | "ToHSV" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::UDim(scale, offset) => match key {
            "Scale" => Some(Value::Num(*scale)),
            "Offset" => Some(Value::Num(*offset)),
            _ => None,
        },
        UserDataKind::UDim2(x, y) => match key {
            "X" => Some(mk_udim(i, x[0], x[1])),
            "Y" => Some(mk_udim(i, y[0], y[1])),
            "Width" => Some(mk_udim(i, x[0], x[1])),
            "Height" => Some(mk_udim(i, y[0], y[1])),
            _ => None,
        },
        UserDataKind::NumberRange(a, b) => match key {
            "Min" => Some(Value::Num(*a)),
            "Max" => Some(Value::Num(*b)),
            _ => None,
        },
        UserDataKind::NumberSequenceKeypoint {
            time,
            value,
            envelope,
        } => match key {
            "Time" => Some(Value::Num(*time)),
            "Value" => Some(Value::Num(*value)),
            "Envelope" => Some(Value::Num(*envelope)),
            _ => None,
        },
        UserDataKind::NumberSequence(points) => match key {
            "Keypoints" => {
                let table = i.table_ref(vec![]);
                {
                    let mut table = table.borrow_mut();
                    for (index, (time, value, envelope)) in points.iter().enumerate() {
                        table.set_int(
                            index as i64 + 1,
                            mk_number_keypoint(i, *time, *value, *envelope),
                        );
                    }
                }
                Some(Value::Table(table))
            }
            _ => None,
        },
        UserDataKind::ColorSequenceKeypoint { time, color } => match key {
            "Time" => Some(Value::Num(*time)),
            "Value" => Some(mk_color3(i, color.0, color.1, color.2)),
            _ => None,
        },
        UserDataKind::ColorSequence(points) => match key {
            "Keypoints" => {
                let table = i.table_ref(vec![]);
                {
                    let mut table = table.borrow_mut();
                    for (index, (time, color)) in points.iter().enumerate() {
                        table.set_int(
                            index as i64 + 1,
                            mk_color_keypoint(i, *time, *color),
                        );
                    }
                }
                Some(Value::Table(table))
            }
            _ => None,
        },
        UserDataKind::Rect { min, max } => match key {
            "Min" => Some(mk_vec2(i, min.0, min.1)),
            "Max" => Some(mk_vec2(i, max.0, max.1)),
            "Width" => Some(Value::Num(max.0 - min.0)),
            "Height" => Some(Value::Num(max.1 - min.1)),
            "Contains" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Path2DControlPoint {
            position,
            left_tangent,
            right_tangent,
        } => match key {
            "Position" => Some(udim2_pair(i, position)),
            "LeftTangent" => Some(udim2_pair(i, left_tangent)),
            "RightTangent" => Some(udim2_pair(i, right_tangent)),
            _ => None,
        },
        UserDataKind::Font {
            family,
            weight,
            style,
        } => match key {
            "Family" => Some(Value::from_str(family)),
            "Weight" => Some(crate::roblox::enum_from_int(i, "FontWeight", *weight)),
            "Style" => Some(crate::roblox::enum_from_int(i, "FontStyle", *style)),
            "Bold" => Some(Value::Bool(*weight >= 600)),
            _ => None,
        },
        UserDataKind::PhysicalProperties {
            density,
            friction,
            elasticity,
            friction_weight,
            elasticity_weight,
        } => match key {
            "Density" => Some(Value::Num(*density)),
            "Friction" => Some(Value::Num(*friction)),
            "Elasticity" => Some(Value::Num(*elasticity)),
            "FrictionWeight" => Some(Value::Num(*friction_weight)),
            "ElasticityWeight" => Some(Value::Num(*elasticity_weight)),
            _ => None,
        },
        UserDataKind::TweenInfo {
            time,
            easing_style,
            easing_direction,
            repeat_count,
            reverses,
            delay_time,
        } => match key {
            "Time" => Some(Value::Num(*time)),
            "EasingStyle" => Some(crate::roblox::enum_from_int(i, "EasingStyle", *easing_style)),
            "EasingDirection" => Some(crate::roblox::enum_from_int(
                i,
                "EasingDirection",
                *easing_direction,
            )),
            "RepeatCount" => Some(Value::Int(*repeat_count)),
            "Reverses" => Some(Value::Bool(*reverses)),
            "DelayTime" => Some(Value::Num(*delay_time)),
            _ => None,
        },
        UserDataKind::Random(_) => match key {
            "NextInteger" | "NextNumber" | "NextUnitVector" | "NextUnitVector2" | "Clone" => Some(bind(key)),
            _ => None,
        },
        UserDataKind::Opaque { kind, fields } => {
            if kind == "BrickColor" {
                let f = fields.borrow();
                if let Some(v) = f.get(key) {
                    return Some(v.clone());
                }
                match key {
                    "Number" | "Name" | "Color" => f.get(key).cloned(),
                    _ => None,
                }
            } else {
                fields.borrow().get(key).cloned()
            }
        }
        _ => None,
    }
}

pub fn set_userdata(_i: &mut Interp, _u: &UserData, _key: &str, _value: Value) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Method dispatch
// ---------------------------------------------------------------------------

pub fn method(i: &mut Interp, state: &mut Vec<Value>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let name = state.first().and_then(|v| v.as_string_lossy()).unwrap_or_default();
    let receiver = args.first().cloned().unwrap_or(Value::Nil);
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    match &receiver {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Vector3(x, y, z) => vector3_method(i, name.as_str(), (*x, *y, *z), rest),
            UserDataKind::Vector2(x, y) => vector2_method(i, name.as_str(), (*x, *y), rest),
            UserDataKind::CFrame { pos, rot } => cframe_method(i, name.as_str(), *pos, *rot, rest),
            UserDataKind::Color3(r, g, b) => color3_method(i, name.as_str(), (*r, *g, *b), rest),
            UserDataKind::Random(state_cell) => random_method(i, name.as_str(), state_cell, rest),
            UserDataKind::DateTime { unix, millis } => {
                datetime_method(i, name.as_str(), *unix, *millis, rest)
            }
            UserDataKind::Ray {
                origin,
                direction,
                unit,
            } => ray_method(i, name.as_str(), *origin, *direction, *unit, rest),
            UserDataKind::Rect { min, max } => match name.as_str() {
                "Contains" => {
                    let point = rest
                        .first()
                        .and_then(as_vec2)
                        .ok_or_else(|| lua_err("Rect:Contains: Vector2 expected"))?;
                    one(Value::Bool(
                        point.0 >= min.0
                            && point.0 <= max.0
                            && point.1 >= min.1
                            && point.1 <= max.1,
                    ))
                }
                _ => Err(lua_err(format!("Rect:{name} is not implemented"))),
            },
            _ => Err(lua_err(format!("{name}: unsupported receiver"))),
        },
        _ => Err(lua_err(format!("{name}: method requires a Roblox data type"))),
    }
}

fn ray_method(
    i: &mut Interp,
    name: &str,
    origin: (f64, f64, f64),
    _direction: (f64, f64, f64),
    unit: (f64, f64, f64),
    args: &[Value],
) -> LuaResult<Vec<Value>> {
    let p = args
        .first()
        .and_then(as_vec3)
        .ok_or_else(|| lua_err(format!("Ray:{name}: Vector3 expected")))?;
    let to_point = (p.0 - origin.0, p.1 - origin.1, p.2 - origin.2);
    let projected = to_point.0 * unit.0 + to_point.1 * unit.1 + to_point.2 * unit.2;
    // A ray starts at its origin, so points behind it clamp to the origin.
    let t = projected.max(0.0);
    let closest = (
        origin.0 + unit.0 * t,
        origin.1 + unit.1 * t,
        origin.2 + unit.2 * t,
    );
    match name {
        "ClosestPoint" => one(mk_vec3(i, closest.0, closest.1, closest.2)),
        "Distance" => {
            let dx = p.0 - closest.0;
            let dy = p.1 - closest.1;
            let dz = p.2 - closest.2;
            one(Value::Num((dx * dx + dy * dy + dz * dz).sqrt()))
        }
        _ => Err(lua_err(format!("Ray:{name} is not implemented"))),
    }
}

fn datetime_method(
    i: &mut Interp,
    name: &str,
    unix: i64,
    millis: u32,
    args: &[Value],
) -> LuaResult<Vec<Value>> {
    use crate::stdlib::{civil_from_unix, format_time};
    match name {
        "ToIsoDate" => {
            let (year, month, day, hour, minute, second, _, _) = civil_from_unix(unix);
            let text = if millis == 0 {
                format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
            } else {
                format!(
                    "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
                )
            };
            one(Value::string(text))
        }
        "FormatUniversalTime" | "FormatLocalTime" => {
            let format = match args.first() {
                Some(Value::Str(s)) => String::from_utf8_lossy(s).into_owned(),
                _ => return Err(lua_err(format!("DateTime:{name}: format string expected"))),
            };
            one(Value::string(format_time(&format, unix)))
        }
        "ToUniversalTime" | "ToLocalTime" => {
            let (year, month, day, hour, minute, second, _, _) = civil_from_unix(unix);
            let t = i.table_ref(vec![]);
            {
                let mut t = t.borrow_mut();
                t.set_str("Year", Value::Int(year));
                t.set_str("Month", Value::Int(month as i64));
                t.set_str("Day", Value::Int(day as i64));
                t.set_str("Hour", Value::Int(hour as i64));
                t.set_str("Minute", Value::Int(minute as i64));
                t.set_str("Second", Value::Int(second as i64));
                t.set_str("Millisecond", Value::Int(millis as i64));
            }
            one(Value::Table(t))
        }
        _ => Err(lua_err(format!("DateTime:{name} is not implemented"))),
    }
}

fn vector3_method(i: &mut Interp, name: &str, a: (f64, f64, f64), args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "Dot" => {
            let b = vec_arg(args, 0, "Dot")?;
            one(Value::Num(a.0 * b.0 + a.1 * b.1 + a.2 * b.2))
        }
        "Cross" => {
            let b = vec_arg(args, 0, "Cross")?;
            one(mk_vec3(
                i,
                a.1 * b.2 - a.2 * b.1,
                a.2 * b.0 - a.0 * b.2,
                a.0 * b.1 - a.1 * b.0,
            ))
        }
        "Lerp" => {
            let b = vec_arg(args, 0, "Lerp")?;
            let t = num(args, 1, "Lerp")?;
            one(mk_vec3(i, a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t))
        }
        "FuzzyEq" => {
            let b = vec_arg(args, 0, "FuzzyEq")?;
            let eps = opt_num(args, 1, "FuzzyEq", 1e-5)?;
            let close = (a.0 - b.0).abs() <= eps && (a.1 - b.1).abs() <= eps && (a.2 - b.2).abs() <= eps;
            one(Value::Bool(close))
        }
        "Abs" => one(mk_vec3(i, a.0.abs(), a.1.abs(), a.2.abs())),
        "Ceil" => one(mk_vec3(i, a.0.ceil(), a.1.ceil(), a.2.ceil())),
        "Floor" => one(mk_vec3(i, a.0.floor(), a.1.floor(), a.2.floor())),
        "Sign" => one(mk_vec3(i, a.0.signum(), a.1.signum(), a.2.signum())),
        "Round" => one(mk_vec3(i, a.0.round(), a.1.round(), a.2.round())),
        "Min" => {
            let b = vec_arg(args, 0, "Min")?;
            one(mk_vec3(i, a.0.min(b.0), a.1.min(b.1), a.2.min(b.2)))
        }
        "Max" => {
            let b = vec_arg(args, 0, "Max")?;
            one(mk_vec3(i, a.0.max(b.0), a.1.max(b.1), a.2.max(b.2)))
        }
        "Angle" => {
            let b = vec_arg(args, 0, "Angle")?;
            let cos = (a.0 * b.0 + a.1 * b.1 + a.2 * b.2) / ((a.0 * a.0 + a.1 * a.1 + a.2 * a.2).sqrt() * (b.0 * b.0 + b.1 * b.1 + b.2 * b.2).sqrt());
            one(Value::Num(cos.clamp(-1.0, 1.0).acos()))
        }
        _ => Err(lua_err(format!("Vector3:{name} is not implemented"))),
    }
}

fn vector2_method(i: &mut Interp, name: &str, a: (f64, f64), args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "Dot" => {
            let b = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
            one(Value::Num(a.0 * b.0 + a.1 * b.1))
        }
        "Lerp" => {
            let b = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
            let t = num(args, 1, "Lerp")?;
            one(mk_vec2(i, a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
        }
        "Abs" => one(mk_vec2(i, a.0.abs(), a.1.abs())),
        "Ceil" => one(mk_vec2(i, a.0.ceil(), a.1.ceil())),
        "Floor" => one(mk_vec2(i, a.0.floor(), a.1.floor())),
        "Sign" => one(mk_vec2(i, a.0.signum(), a.1.signum())),
        "Round" => one(mk_vec2(i, a.0.round(), a.1.round())),
        "Min" => {
            let b = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
            one(mk_vec2(i, a.0.min(b.0), a.1.min(b.1)))
        }
        "Max" => {
            let b = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
            one(mk_vec2(i, a.0.max(b.0), a.1.max(b.1)))
        }
        _ => Err(lua_err(format!("Vector2:{name} is not implemented"))),
    }
}

fn cframe_method(i: &mut Interp, name: &str, pos: [f64; 3], rot: [[f64; 3]; 3], args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "Inverse" => {
            let rt = transpose3(&rot);
            let np = mul_vec3(&rt, &[-pos[0], -pos[1], -pos[2]]);
            one(mk_cframe(i, np, rt))
        }
        "Lerp" => {
            let (p2, r2) = as_cframe(&args.first().cloned().unwrap_or(Value::Nil))
                .ok_or_else(|| lua_err("CFrame expected"))?;
            let t = num(args, 1, "Lerp")?;
            let np = [pos[0] + (p2[0] - pos[0]) * t, pos[1] + (p2[1] - pos[1]) * t, pos[2] + (p2[2] - pos[2]) * t];
            let mut nr = [[0.0; 3]; 3];
            for r in 0..3 {
                for c in 0..3 {
                    nr[r][c] = rot[r][c] + (r2[r][c] - rot[r][c]) * t;
                }
            }
            one(mk_cframe(i, np, orthonormalize(&nr)))
        }
        "ToWorldSpace" | "ToObjectSpace" => {
            let other = args.first().cloned().unwrap_or(Value::Nil);
            if let Some((p2, r2)) = as_cframe(&other) {
                let (res, rres) = if name == "ToWorldSpace" {
                    (add_vec3(&pos, &mul_vec3(&rot, &p2)), mul3(&rot, &r2))
                } else {
                    let inv_rot = transpose3(&rot);
                    (mul_vec3(&inv_rot, &sub_vec3(&p2, &pos)), mul3(&inv_rot, &r2))
                };
                return one(mk_cframe(i, res, rres));
            }
            if let Some(p2) = as_vec3(&other) {
                let p = [p2.0, p2.1, p2.2];
                return one(mk_vec3(i, mul_vec3(&rot, &p)[0], mul_vec3(&rot, &p)[1], mul_vec3(&rot, &p)[2]));
            }
            Err(lua_err("CFrame expected"))
        }
        "PointToWorldSpace" => {
            let p = vec_arg(args, 0, "PointToWorldSpace")?;
            let out = add_vec3(&pos, &mul_vec3(&rot, &[p.0, p.1, p.2]));
            one(mk_vec3(i, out[0], out[1], out[2]))
        }
        "PointToObjectSpace" => {
            let p = vec_arg(args, 0, "PointToObjectSpace")?;
            let out = mul_vec3(&transpose3(&rot), &sub_vec3(&[p.0, p.1, p.2], &pos));
            one(mk_vec3(i, out[0], out[1], out[2]))
        }
        "VectorToWorldSpace" => {
            let p = vec_arg(args, 0, "VectorToWorldSpace")?;
            let out = mul_vec3(&rot, &[p.0, p.1, p.2]);
            one(mk_vec3(i, out[0], out[1], out[2]))
        }
        "VectorToObjectSpace" => {
            let p = vec_arg(args, 0, "VectorToObjectSpace")?;
            let out = mul_vec3(&transpose3(&rot), &[p.0, p.1, p.2]);
            one(mk_vec3(i, out[0], out[1], out[2]))
        }
        "ToEulerAnglesXYZ" | "ToOrientation" => {
            let (rx, ry, rz) = euler_from_rot(&rot);
            Ok(vec![Value::Num(rx), Value::Num(ry), Value::Num(rz)])
        }
        "ToEulerAnglesYXZ" => {
            let (rx, ry, rz) = euler_from_rot(&rot);
            Ok(vec![Value::Num(rx), Value::Num(ry), Value::Num(rz)])
        }
        "GetComponents" => {
            let (rx, ry, rz) = euler_from_rot(&rot);
            Ok(vec![
                Value::Num(pos[0]),
                Value::Num(pos[1]),
                Value::Num(pos[2]),
                Value::Num(rx),
                Value::Num(ry),
                Value::Num(rz),
            ])
        }
        "XVecto" | "YVector" | "ZVector" => {
            let idx = if name == "XVecto" { 0 } else if name == "YVector" { 1 } else { 2 };
            one(mk_vec3(i, rot[0][idx], rot[1][idx], rot[2][idx]))
        }
        _ => Err(lua_err(format!("CFrame:{name} is not implemented"))),
    }
}

fn color3_method(i: &mut Interp, name: &str, a: (f64, f64, f64), args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "Lerp" => {
            let b = args.first().and_then(as_color3).ok_or_else(|| lua_err("Color3 expected"))?;
            let t = num(args, 1, "Lerp")?;
            one(mk_color3(i, a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t))
        }
        "ToHex" => {
            let r = (a.0 * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = (a.1 * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = (a.2 * 255.0).round().clamp(0.0, 255.0) as u8;
            one(Value::string(format!("#{r:02X}{g:02X}{b:02X}")))
        }
        "ToHSV" => {
            let (h, s, v) = rgb_to_hsv(a.0, a.1, a.2);
            Ok(vec![Value::Num(h), Value::Num(s), Value::Num(v)])
        }
        _ => Err(lua_err(format!("Color3:{name} is not implemented"))),
    }
}

fn random_method(i: &mut Interp, name: &str, cell: &RefCell<u64>, args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "NextInteger" => {
            let lo = expect_int_luau(&args.first().cloned().unwrap_or(Value::Nil), "NextInteger", 1)?;
            let hi = expect_int_luau(&args.get(1).cloned().unwrap_or(Value::Nil), "NextInteger", 2)?;
            if lo > hi {
                return Err(lua_err("NextInteger: interval is empty"));
            }
            let span = (hi as i128 - lo as i128 + 1) as u128;
            let mut s = cell.borrow_mut();
            *s ^= *s >> 12;
            *s ^= *s << 25;
            *s ^= *s >> 27;
            let x = s.wrapping_mul(0x2545F4914F6CDD1D);
            one(Value::Int((x as u128 % span) as i64 + lo))
        }
        "NextNumber" => {
            let lo = opt_num(args, 0, "NextNumber", 0.0)?;
            let hi = opt_num(args, 1, "NextNumber", 1.0)?;
            let mut s = cell.borrow_mut();
            *s ^= *s >> 12;
            *s ^= *s << 25;
            *s ^= *s >> 27;
            let x = s.wrapping_mul(0x2545F4914F6CDD1D);
            let unit = (x >> 11) as f64 / (1u64 << 53) as f64;
            one(Value::Num(lo + (hi - lo) * unit))
        }
        "NextUnitVector" => {
            let mut s = cell.borrow_mut();
            *s ^= *s >> 12;
            *s ^= *s << 25;
            *s ^= *s >> 27;
            let x = s.wrapping_mul(0x2545F4914F6CDD1D);
            let u = (x >> 11) as f64 / (1u64 << 53) as f64;
            let v = ((x >> 32) & 0xFFFFFFFF) as f64 / 0xFFFFFFFFu64 as f64;
            let theta = u * std::f64::consts::TAU;
            let z = 2.0 * v - 1.0;
            let r = (1.0 - z * z).max(0.0).sqrt();
            one(mk_vec3(i, r * theta.cos(), r * theta.sin(), z))
        }
        "NextUnitVector2" => {
            let mut s = cell.borrow_mut();
            *s ^= *s >> 12;
            *s ^= *s << 25;
            *s ^= *s >> 27;
            let x = s.wrapping_mul(0x2545F4914F6CDD1D);
            let u = (x >> 11) as f64 / (1u64 << 53) as f64;
            let theta = u * std::f64::consts::TAU;
            one(mk_vec2(i, theta.cos(), theta.sin()))
        }
        "Clone" => {
            let seed = *cell.borrow();
            one(mk_random(i, seed))
        }
        _ => Err(lua_err(format!("Random:{name} is not implemented"))),
    }
}

// ---------------------------------------------------------------------------
// Arithmetic metamethods
// ---------------------------------------------------------------------------

fn binary_operands(args: &[Value]) -> (Value, Value) {
    (args.first().cloned().unwrap_or(Value::Nil), args.get(1).cloned().unwrap_or(Value::Nil))
}

fn v3_add(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vec3(&a).ok_or_else(|| lua_err("Vector3 expected"))?;
    let b = as_vec3(&b).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![mk_vec3(_i, a.0 + b.0, a.1 + b.1, a.2 + b.2)])
}

fn v3_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vec3(&a).ok_or_else(|| lua_err("Vector3 expected"))?;
    let b = as_vec3(&b).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![mk_vec3(i, a.0 - b.0, a.1 - b.1, a.2 - b.2)])
}

fn v3_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    if let (Some(v), Some(n)) = (as_vec3(&a), b.as_f64()) {
        return Ok(vec![mk_vec3(i, v.0 * n, v.1 * n, v.2 * n)]);
    }
    if let (Some(n), Some(v)) = (a.as_f64(), as_vec3(&b)) {
        return Ok(vec![mk_vec3(i, v.0 * n, v.1 * n, v.2 * n)]);
    }
    Err(lua_err("attempt to multiply Vector3 with incompatible value"))
}

fn v3_div(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let v = as_vec3(&a).ok_or_else(|| lua_err("Vector3 expected"))?;
    if let Some(n) = b.as_f64() {
        return Ok(vec![mk_vec3(i, v.0 / n, v.1 / n, v.2 / n)]);
    }
    if let Some(w) = as_vec3(&b) {
        return Ok(vec![mk_vec3(i, v.0 / w.0, v.1 / w.1, v.2 / w.2)]);
    }
    Err(lua_err("attempt to divide Vector3 with incompatible value"))
}

fn v3_unm(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args.first().and_then(as_vec3).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![mk_vec3(i, -v.0, -v.1, -v.2)])
}

fn v3_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(as_vec3(&a) == as_vec3(&b))])
}

fn v3_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args.first().and_then(as_vec3).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![Value::string(format_number(v.0) + ", " + &format_number(v.1) + ", " + &format_number(v.2))])
}

fn v2_add(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vec2(&a).ok_or_else(|| lua_err("Vector2 expected"))?;
    let b = as_vec2(&b).ok_or_else(|| lua_err("Vector2 expected"))?;
    Ok(vec![mk_vec2(_i, a.0 + b.0, a.1 + b.1)])
}

fn v2_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vec2(&a).ok_or_else(|| lua_err("Vector2 expected"))?;
    let b = as_vec2(&b).ok_or_else(|| lua_err("Vector2 expected"))?;
    Ok(vec![mk_vec2(i, a.0 - b.0, a.1 - b.1)])
}

fn v2_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    if let (Some(v), Some(n)) = (as_vec2(&a), b.as_f64()) {
        return Ok(vec![mk_vec2(i, v.0 * n, v.1 * n)]);
    }
    if let (Some(n), Some(v)) = (a.as_f64(), as_vec2(&b)) {
        return Ok(vec![mk_vec2(i, v.0 * n, v.1 * n)]);
    }
    Err(lua_err("attempt to multiply Vector2 with incompatible value"))
}

fn v2_div(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let v = as_vec2(&a).ok_or_else(|| lua_err("Vector2 expected"))?;
    if let Some(n) = b.as_f64() {
        return Ok(vec![mk_vec2(i, v.0 / n, v.1 / n)]);
    }
    if let Some(w) = as_vec2(&b) {
        return Ok(vec![mk_vec2(i, v.0 / w.0, v.1 / w.1)]);
    }
    Err(lua_err("attempt to divide Vector2 with incompatible value"))
}

fn v2_unm(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
    Ok(vec![mk_vec2(i, -v.0, -v.1)])
}

fn v2_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(as_vec2(&a) == as_vec2(&b))])
}

fn v2_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args.first().and_then(as_vec2).ok_or_else(|| lua_err("Vector2 expected"))?;
    Ok(vec![Value::string(format_number(v.0) + ", " + &format_number(v.1))])
}

fn v3i_add(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vector3int16(&a).ok_or_else(|| lua_err("Vector3int16 expected"))?;
    let b = as_vector3int16(&b).ok_or_else(|| lua_err("Vector3int16 expected"))?;
    Ok(vec![mk_vector3int16(
        i,
        wrap_int16(a.0 + b.0),
        wrap_int16(a.1 + b.1),
        wrap_int16(a.2 + b.2),
    )])
}

fn v3i_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vector3int16(&a).ok_or_else(|| lua_err("Vector3int16 expected"))?;
    let b = as_vector3int16(&b).ok_or_else(|| lua_err("Vector3int16 expected"))?;
    Ok(vec![mk_vector3int16(
        i,
        wrap_int16(a.0 - b.0),
        wrap_int16(a.1 - b.1),
        wrap_int16(a.2 - b.2),
    )])
}

fn v3i_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    if let Some(v) = as_vector3int16(&a) {
        if let Some(w) = as_vector3int16(&b) {
            return Ok(vec![mk_vector3int16(
                i,
                wrap_int16(v.0 * w.0),
                wrap_int16(v.1 * w.1),
                wrap_int16(v.2 * w.2),
            )]);
        }
        if let Some(n) = b.as_f64() {
            return Ok(vec![mk_vector3int16(
                i,
                to_int16(v.0 as f64 * n),
                to_int16(v.1 as f64 * n),
                to_int16(v.2 as f64 * n),
            )]);
        }
    }
    if let (Some(n), Some(v)) = (a.as_f64(), as_vector3int16(&b)) {
        return Ok(vec![mk_vector3int16(
            i,
            to_int16(v.0 as f64 * n),
            to_int16(v.1 as f64 * n),
            to_int16(v.2 as f64 * n),
        )]);
    }
    Err(lua_err("attempt to multiply Vector3int16 with incompatible value"))
}

fn v3i_div(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let v = as_vector3int16(&a).ok_or_else(|| lua_err("Vector3int16 expected"))?;
    if let Some(n) = b.as_f64() {
        return Ok(vec![mk_vector3int16(
            i,
            to_int16(v.0 as f64 / n),
            to_int16(v.1 as f64 / n),
            to_int16(v.2 as f64 / n),
        )]);
    }
    if let Some(w) = as_vector3int16(&b) {
        return Ok(vec![mk_vector3int16(
            i,
            to_int16(v.0 as f64 / w.0 as f64),
            to_int16(v.1 as f64 / w.1 as f64),
            to_int16(v.2 as f64 / w.2 as f64),
        )]);
    }
    Err(lua_err("attempt to divide Vector3int16 with incompatible value"))
}

fn v3i_unm(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args
        .first()
        .and_then(as_vector3int16)
        .ok_or_else(|| lua_err("Vector3int16 expected"))?;
    Ok(vec![mk_vector3int16(
        i,
        wrap_int16(-v.0),
        wrap_int16(-v.1),
        wrap_int16(-v.2),
    )])
}

fn v3i_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(
        as_vector3int16(&a) == as_vector3int16(&b),
    )])
}

fn v3i_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args
        .first()
        .and_then(as_vector3int16)
        .ok_or_else(|| lua_err("Vector3int16 expected"))?;
    Ok(vec![Value::string(format!("{}, {}, {}", v.0, v.1, v.2))])
}

fn v2i_add(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vector2int16(&a).ok_or_else(|| lua_err("Vector2int16 expected"))?;
    let b = as_vector2int16(&b).ok_or_else(|| lua_err("Vector2int16 expected"))?;
    Ok(vec![mk_vector2int16(
        i,
        wrap_int16(a.0 + b.0),
        wrap_int16(a.1 + b.1),
    )])
}

fn v2i_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let a = as_vector2int16(&a).ok_or_else(|| lua_err("Vector2int16 expected"))?;
    let b = as_vector2int16(&b).ok_or_else(|| lua_err("Vector2int16 expected"))?;
    Ok(vec![mk_vector2int16(
        i,
        wrap_int16(a.0 - b.0),
        wrap_int16(a.1 - b.1),
    )])
}

fn v2i_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    if let Some(v) = as_vector2int16(&a) {
        if let Some(w) = as_vector2int16(&b) {
            return Ok(vec![mk_vector2int16(
                i,
                wrap_int16(v.0 * w.0),
                wrap_int16(v.1 * w.1),
            )]);
        }
        if let Some(n) = b.as_f64() {
            return Ok(vec![mk_vector2int16(
                i,
                to_int16(v.0 as f64 * n),
                to_int16(v.1 as f64 * n),
            )]);
        }
    }
    if let (Some(n), Some(v)) = (a.as_f64(), as_vector2int16(&b)) {
        return Ok(vec![mk_vector2int16(
            i,
            to_int16(v.0 as f64 * n),
            to_int16(v.1 as f64 * n),
        )]);
    }
    Err(lua_err("attempt to multiply Vector2int16 with incompatible value"))
}

fn v2i_div(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let v = as_vector2int16(&a).ok_or_else(|| lua_err("Vector2int16 expected"))?;
    if let Some(n) = b.as_f64() {
        return Ok(vec![mk_vector2int16(
            i,
            to_int16(v.0 as f64 / n),
            to_int16(v.1 as f64 / n),
        )]);
    }
    if let Some(w) = as_vector2int16(&b) {
        return Ok(vec![mk_vector2int16(
            i,
            to_int16(v.0 as f64 / w.0 as f64),
            to_int16(v.1 as f64 / w.1 as f64),
        )]);
    }
    Err(lua_err("attempt to divide Vector2int16 with incompatible value"))
}

fn v2i_unm(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args
        .first()
        .and_then(as_vector2int16)
        .ok_or_else(|| lua_err("Vector2int16 expected"))?;
    Ok(vec![mk_vector2int16(i, wrap_int16(-v.0), wrap_int16(-v.1))])
}

fn v2i_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(
        as_vector2int16(&a) == as_vector2int16(&b),
    )])
}

fn v2i_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args
        .first()
        .and_then(as_vector2int16)
        .ok_or_else(|| lua_err("Vector2int16 expected"))?;
    Ok(vec![Value::string(format!("{}, {}", v.0, v.1))])
}

fn cf_mul(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    if let Some((p1, r1)) = as_cframe(&a) {
        if let Some((p2, r2)) = as_cframe(&b) {
            return Ok(vec![mk_cframe(i, add_vec3(&p1, &mul_vec3(&r1, &p2)), mul3(&r1, &r2))]);
        }
        if let Some(v) = as_vec3(&b) {
            let out = add_vec3(&p1, &mul_vec3(&r1, &[v.0, v.1, v.2]));
            return Ok(vec![mk_vec3(i, out[0], out[1], out[2])]);
        }
    }
    Err(lua_err("attempt to multiply CFrame with incompatible value"))
}

fn cf_add(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let (p, r) = as_cframe(&a).ok_or_else(|| lua_err("CFrame expected"))?;
    let v = as_vec3(&b).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![mk_cframe(i, add_vec3(&p, &[v.0, v.1, v.2]), r)])
}

fn cf_sub(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let (p, r) = as_cframe(&a).ok_or_else(|| lua_err("CFrame expected"))?;
    let v = as_vec3(&b).ok_or_else(|| lua_err("Vector3 expected"))?;
    Ok(vec![mk_cframe(i, sub_vec3(&p, &[v.0, v.1, v.2]), r)])
}

fn cf_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(as_cframe(&a) == as_cframe(&b))])
}

fn cf_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (p, r) = args.first().and_then(as_cframe).ok_or_else(|| lua_err("CFrame expected"))?;
    let (rx, ry, rz) = euler_from_rot(&r);
    let nums = [
        p[0], p[1], p[2], r[0][0], r[0][1], r[0][2],
        r[1][0], r[1][1], r[1][2], r[2][0], r[2][1], r[2][2],
    ];
    let body = nums.iter().map(|n| format_number(*n)).collect::<Vec<_>>().join(", ");
    let _ = (rx, ry, rz);
    Ok(vec![Value::string(body)])
}

fn c3_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    Ok(vec![Value::Bool(as_color3(&a) == as_color3(&b))])
}

fn c3_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let v = args.first().and_then(as_color3).ok_or_else(|| lua_err("Color3 expected"))?;
    Ok(vec![Value::string(format_number(v.0) + ", " + &format_number(v.1) + ", " + &format_number(v.2))])
}

fn udim_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let av = match &a { Value::UserData(u) => match &u.kind { UserDataKind::UDim(x, y) => Some((*x, *y)), _ => None }, _ => None };
    let bv = match &b { Value::UserData(u) => match &u.kind { UserDataKind::UDim(x, y) => Some((*x, *y)), _ => None }, _ => None };
    Ok(vec![Value::Bool(av == bv)])
}

fn udim_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(Value::UserData(u)) = args.first() {
        if let UserDataKind::UDim(x, y) = &u.kind {
            return Ok(vec![Value::string(format!("{{{}, {}}}", format_number(*x), format_number(*y)))]);
        }
    }
    Err(lua_err("UDim expected"))
}

fn udim2_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let av = match &a { Value::UserData(u) => match &u.kind { UserDataKind::UDim2(x, y) => Some((*x, *y)), _ => None }, _ => None };
    let bv = match &b { Value::UserData(u) => match &u.kind { UserDataKind::UDim2(x, y) => Some((*x, *y)), _ => None }, _ => None };
    Ok(vec![Value::Bool(av == bv)])
}

fn udim2_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(Value::UserData(u)) = args.first() {
        if let UserDataKind::UDim2(x, y) = &u.kind {
            return Ok(vec![Value::string(format!(
                "{{{}, {}}}, {{{}, {}}}",
                format_number(x[0]), format_number(x[1]), format_number(y[0]), format_number(y[1])
            ))]);
        }
    }
    Err(lua_err("UDim2 expected"))
}

fn nr_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let av = match &a { Value::UserData(u) => match &u.kind { UserDataKind::NumberRange(x, y) => Some((*x, *y)), _ => None }, _ => None };
    let bv = match &b { Value::UserData(u) => match &u.kind { UserDataKind::NumberRange(x, y) => Some((*x, *y)), _ => None }, _ => None };
    Ok(vec![Value::Bool(av == bv)])
}

fn nr_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(Value::UserData(u)) = args.first() {
        if let UserDataKind::NumberRange(a, b) = &u.kind {
            return Ok(vec![Value::string(format!("{} {}", format_number(*a), format_number(*b)))]);
        }
    }
    Err(lua_err("NumberRange expected"))
}

fn ud_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let equal = match (&a, &b) {
        (Value::UserData(a), Value::UserData(b)) => match (&a.kind, &b.kind) {
            (
                UserDataKind::NumberSequenceKeypoint { time: at, value: av, envelope: ae },
                UserDataKind::NumberSequenceKeypoint { time: bt, value: bv, envelope: be },
            ) => at == bt && av == bv && ae == be,
            (UserDataKind::NumberSequence(a), UserDataKind::NumberSequence(b)) => a == b,
            (
                UserDataKind::ColorSequenceKeypoint { time: at, color: ac },
                UserDataKind::ColorSequenceKeypoint { time: bt, color: bc },
            ) => at == bt && ac == bc,
            (UserDataKind::ColorSequence(a), UserDataKind::ColorSequence(b)) => a == b,
            (
                UserDataKind::Region3 { min: amin, max: amax },
                UserDataKind::Region3 { min: bmin, max: bmax },
            ) => amin == bmin && amax == bmax,
            (
                UserDataKind::Region3int16 { min: amin, max: amax },
                UserDataKind::Region3int16 { min: bmin, max: bmax },
            ) => amin == bmin && amax == bmax,
            (UserDataKind::Faces(a), UserDataKind::Faces(b)) => a == b,
            (UserDataKind::Axes(a), UserDataKind::Axes(b)) => a == b,
            (
                UserDataKind::DateTime { unix: au, millis: am },
                UserDataKind::DateTime { unix: bu, millis: bm },
            ) => au == bu && am == bm,
            (
                UserDataKind::Ray {
                    origin: ao,
                    direction: ad,
                    unit: au,
                },
                UserDataKind::Ray {
                    origin: bo,
                    direction: bd,
                    unit: bu,
                },
            ) => ao == bo && ad == bd && au == bu,
            (
                UserDataKind::Rect { min: amin, max: amax },
                UserDataKind::Rect { min: bmin, max: bmax },
            ) => amin == bmin && amax == bmax,
            (
                UserDataKind::Path2DControlPoint {
                    position: ap,
                    left_tangent: al,
                    right_tangent: ar,
                },
                UserDataKind::Path2DControlPoint {
                    position: bp,
                    left_tangent: bl,
                    right_tangent: br,
                },
            ) => ap == bp && al == bl && ar == br,
            (
                UserDataKind::Font { family: af, weight: aw, style: ast },
                UserDataKind::Font { family: bf, weight: bw, style: bst },
            ) => af == bf && aw == bw && ast == bst,
            (
                UserDataKind::PhysicalProperties {
                    density: ad,
                    friction: af,
                    elasticity: ae,
                    friction_weight: afw,
                    elasticity_weight: aew,
                },
                UserDataKind::PhysicalProperties {
                    density: bd,
                    friction: bf,
                    elasticity: be,
                    friction_weight: bfw,
                    elasticity_weight: bew,
                },
            ) => ad == bd && af == bf && ae == be && afw == bfw && aew == bew,
            (
                UserDataKind::TweenInfo {
                    time: at,
                    easing_style: as_,
                    easing_direction: ad,
                    repeat_count: ar,
                    reverses: av,
                    delay_time: adt,
                },
                UserDataKind::TweenInfo {
                    time: bt,
                    easing_style: bs,
                    easing_direction: bd,
                    repeat_count: br,
                    reverses: bv,
                    delay_time: bdt,
                },
            ) => at == bt && as_ == bs && ad == bd && ar == br && av == bv && adt == bdt,
            _ => false,
        },
        _ => false,
    };
    Ok(vec![Value::Bool(equal)])
}

fn ud_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let Some(Value::UserData(u)) = args.first() else {
        return Err(lua_err("Roblox data type expected"));
    };
    let text = match &u.kind {
        UserDataKind::NumberSequenceKeypoint { time, value, envelope } => format!(
            "NumberSequenceKeypoint({}, {}, {})",
            format_number(*time),
            format_number(*value),
            format_number(*envelope)
        ),
        UserDataKind::NumberSequence(points) => {
            let parts: Vec<String> = points
                .iter()
                .map(|(time, value, envelope)| {
                    format!(
                        "{} {} {}",
                        format_number(*time),
                        format_number(*value),
                        format_number(*envelope)
                    )
                })
                .collect();
            format!("NumberSequence({})", parts.join(", "))
        }
        UserDataKind::ColorSequenceKeypoint { time, color } => format!(
            "ColorSequenceKeypoint({}, {}, {}, {})",
            format_number(*time),
            format_number(color.0),
            format_number(color.1),
            format_number(color.2)
        ),
        UserDataKind::ColorSequence(points) => {
            let parts: Vec<String> = points
                .iter()
                .map(|(time, color)| {
                    format!(
                        "{} {} {} {}",
                        format_number(*time),
                        format_number(color.0),
                        format_number(color.1),
                        format_number(color.2)
                    )
                })
                .collect();
            format!("ColorSequence({})", parts.join(", "))
        }
        UserDataKind::Rect { min, max } => format!(
            "{}, {}, {}, {}",
            format_number(min.0),
            format_number(min.1),
            format_number(max.0),
            format_number(max.1)
        ),
        UserDataKind::Path2DControlPoint {
            position,
            left_tangent,
            right_tangent,
        } => {
            let pair = |v: &([f64; 2], [f64; 2])| {
                format!(
                    "{}, {}, {}, {}",
                    format_number(v.0[0]),
                    format_number(v.0[1]),
                    format_number(v.1[0]),
                    format_number(v.1[1])
                )
            };
            format!(
                "Path2DControlPoint({}; {}; {})",
                pair(position),
                pair(left_tangent),
                pair(right_tangent)
            )
        }
        UserDataKind::Region3 { min, max } => format!(
            "{}, {}, {}; {}, {}, {}",
            format_number(min.0),
            format_number(min.1),
            format_number(min.2),
            format_number(max.0),
            format_number(max.1),
            format_number(max.2)
        ),
        UserDataKind::Region3int16 { min, max } => format!(
            "{}, {}, {}; {}, {}, {}",
            min.0, min.1, min.2, max.0, max.1, max.2
        ),
        UserDataKind::DateTime { unix, millis } => {
            let (year, month, day, hour, minute, second, _, _) =
                crate::stdlib::civil_from_unix(*unix);
            if *millis == 0 {
                format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
            } else {
                format!(
                    "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
                )
            }
        }
        UserDataKind::Faces(bits) => {
            let names: Vec<&str> = [
                (0, "Right"),
                (1, "Top"),
                (2, "Back"),
                (3, "Left"),
                (4, "Bottom"),
                (5, "Front"),
            ]
            .iter()
            .filter(|(n, _)| bits & (1u8 << *n) != 0)
            .map(|(_, name)| *name)
            .collect();
            format!("Faces({})", names.join(", "))
        }
        UserDataKind::Axes(bits) => {
            let names: Vec<&str> = ["X", "Y", "Z"]
                .iter()
                .enumerate()
                .filter(|(n, _)| bits & (1u8 << *n) != 0)
                .map(|(_, name)| *name)
                .collect();
            format!("Axes({})", names.join(", "))
        }
        UserDataKind::Ray {
            origin,
            direction,
            ..
        } => format!(
            "{}, {}, {}; {}, {}, {}",
            format_number(origin.0),
            format_number(origin.1),
            format_number(origin.2),
            format_number(direction.0),
            format_number(direction.1),
            format_number(direction.2)
        ),
        UserDataKind::Font { family, weight, style } => {
            format!("Font({family}, {weight}, {style})")
        }
        UserDataKind::PhysicalProperties {
            density,
            friction,
            elasticity,
            friction_weight,
            elasticity_weight,
        } => format!(
            "PhysicalProperties({}, {}, {}, {}, {})",
            format_number(*density),
            format_number(*friction),
            format_number(*elasticity),
            format_number(*friction_weight),
            format_number(*elasticity_weight)
        ),
        UserDataKind::TweenInfo {
            time,
            easing_style,
            easing_direction,
            repeat_count,
            reverses,
            delay_time,
        } => format!(
            "TweenInfo({}, {}, {}, {}, {}, {})",
            format_number(*time),
            easing_style,
            easing_direction,
            repeat_count,
            reverses,
            format_number(*delay_time)
        ),
        _ => return Err(lua_err("Roblox data type expected")),
    };
    Ok(vec![Value::string(text)])
}

fn random_tostring(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::from_str("Random")])
}

fn brick_eq(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let (a, b) = binary_operands(&args);
    let num = |v: &Value| -> Option<i64> {
        match v {
            Value::UserData(u) => match &u.kind {
                UserDataKind::Opaque { kind, fields } if kind == "BrickColor" => match fields.borrow().get("Number") {
                    Some(Value::Int(n)) => Some(*n),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    };
    Ok(vec![Value::Bool(num(&a) == num(&b))])
}

fn brick_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if let Some(Value::UserData(u)) = args.first() {
        if let UserDataKind::Opaque { kind, fields } = &u.kind {
            if kind == "BrickColor" {
                if let Some(Value::Str(s)) = fields.borrow().get("Name") {
                    return Ok(vec![Value::Str(s.clone())]);
                }
            }
        }
    }
    Ok(vec![Value::from_str("BrickColor")])
}

// ---------------------------------------------------------------------------
// Matrix helpers
// ---------------------------------------------------------------------------

fn mul3(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn transpose3(a: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[c][r];
        }
    }
    out
}

fn mul_vec3(m: &[[f64; 3]; 3], v: &[f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn add_vec3(a: &[f64; 3], b: &[f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub_vec3(a: &[f64; 3], b: &[f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn rot_x(a: f64) -> [[f64; 3]; 3] {
    let (s, c) = a.sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}

fn rot_y(a: f64) -> [[f64; 3]; 3] {
    let (s, c) = a.sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}

fn rot_z(a: f64) -> [[f64; 3]; 3] {
    let (s, c) = a.sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

pub(crate) fn euler_rot_deg(rx: f64, ry: f64, rz: f64) -> [[f64; 3]; 3] {
    euler_rot(rx.to_radians(), ry.to_radians(), rz.to_radians())
}

fn euler_rot(rx: f64, ry: f64, rz: f64) -> [[f64; 3]; 3] {
    mul3(&mul3(&rot_x(rx), &rot_y(ry)), &rot_z(rz))
}

pub(crate) fn euler_from_rot(r: &[[f64; 3]; 3]) -> (f64, f64, f64) {
    let sy = r[0][2].clamp(-1.0, 1.0);
    let ry = sy.asin();
    if ry.cos().abs() < 1e-6 {
        (r[1][0].atan2(r[1][1]), ry, 0.0)
    } else {
        ((-r[1][2]).atan2(r[2][2]), ry, (-r[0][1]).atan2(r[0][0]))
    }
}

fn look_at_rotation(pos: [f64; 3], target: [f64; 3], up: [f64; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut z = sub_vec3(&pos, &target);
    let zlen = (z[0] * z[0] + z[1] * z[1] + z[2] * z[2]).sqrt();
    if zlen < 1e-12 {
        return (pos, identity_rot());
    }
    z = [z[0] / zlen, z[1] / zlen, z[2] / zlen];
    let mut x = [
        up[1] * z[2] - up[2] * z[1],
        up[2] * z[0] - up[0] * z[2],
        up[0] * z[1] - up[1] * z[0],
    ];
    let xlen = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
    if xlen < 1e-12 {
        x = [1.0, 0.0, 0.0];
    } else {
        x = [x[0] / xlen, x[1] / xlen, x[2] / xlen];
    }
    let y = [
        z[1] * x[2] - z[2] * x[1],
        z[2] * x[0] - z[0] * x[2],
        z[0] * x[1] - z[1] * x[0],
    ];
    let rot = [
        [x[0], y[0], z[0]],
        [x[1], y[1], z[1]],
        [x[2], y[2], z[2]],
    ];
    (pos, rot)
}

fn orthonormalize(r: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let x = [r[0][0], r[1][0], r[2][0]];
    let y0 = [r[0][1], r[1][1], r[2][1]];
    let dot = x[0] * y0[0] + x[1] * y0[1] + x[2] * y0[2];
    let mut y = [y0[0] - x[0] * dot, y0[1] - x[1] * dot, y0[2] - x[2] * dot];
    let ylen = (y[0] * y[0] + y[1] * y[1] + y[2] * y[2]).sqrt();
    if ylen > 1e-12 {
        y = [y[0] / ylen, y[1] / ylen, y[2] / ylen];
    }
    let z = [
        x[1] * y[2] - x[2] * y[1],
        x[2] * y[0] - x[0] * y[2],
        x[0] * y[1] - x[1] * y[0],
    ];
    [
        [x[0], y[0], z[0]],
        [x[1], y[1], z[1]],
        [x[2], y[2], z[2]],
    ]
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match (i as i64).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    (h, s, max)
}

