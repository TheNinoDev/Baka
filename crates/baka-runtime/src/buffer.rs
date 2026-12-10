//! Luau \`buffer\` library.
//!
//! A Luau buffer is a fixed-size mutable byte array. Obfuscated Luau scripts
//! increasingly use it as a staging area for encrypted payloads because it
//! avoids the per-character overhead of strings. This implementation follows
//! the Luau manual: offsets are zero based, integers use native byte order and
//! truncate on write, floating point values are IEEE-754, and every access is
//! bounds checked instead of silently clamping.
//!
//! The library is deterministic and bounded by the sandbox string budget. A
//! buffer has reference identity, cannot be used as a table and cannot be
//! concatenated or indexed; \`buffer.tostring\` is the only way back to a string.

use crate::error::*;
use crate::interp::Interp;
use crate::value::*;
use std::rc::Rc;

const MAX_BIT_COUNT: i64 = 32;

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

/// A missing buffer argument is reported as an absent value rather than as an
/// explicit nil; the Luau rewrite at the native boundary then words it as
/// `missing argument #n to '<name>' (buffer expected)`, which is what the
/// reference prints.
fn buffer_arg(args: &[Value], i: usize, fname: &str) -> LuaResult<BufferRef> {
    match args.get(i) {
        Some(v) => expect_buffer(v, fname, i + 1),
        None => Err(lua_err(format!(
            "bad argument #{} to '{}' (buffer expected, got no value)",
            i + 1,
            fname
        ))),
    }
}

fn int_arg(args: &[Value], i: usize, fname: &str) -> LuaResult<i64> {
    match args.get(i) {
        Some(v) => expect_int_luau(v, fname, i + 1),
        None => Err(lua_err(format!(
            "bad argument #{} to '{}' (number expected, got no value)",
            i + 1,
            fname
        ))),
    }
}

fn str_arg(args: &[Value], i: usize, fname: &str) -> LuaResult<Rc<[u8]>> {
    match args.get(i) {
        Some(v) => expect_string(v, fname, i + 1),
        None => Err(lua_err(format!(
            "bad argument #{} to '{}' (string expected, got no value)",
            i + 1,
            fname
        ))),
    }
}

fn opt_int(args: &[Value], i: usize, fname: &str, default: i64) -> LuaResult<i64> {
    match args.get(i) {
        None | Some(Value::Nil) => Ok(default),
        Some(v) => expect_int_luau(v, fname, i + 1),
    }
}

fn bounds_error() -> Flow {
    lua_err("buffer access out of bounds")
}

/// Resolve \`offset\` and \`count\` against a buffer length. Negative values and
/// ranges that leave the buffer are errors, never clamped.
fn span(len: usize, offset: i64, count: i64) -> LuaResult<(usize, usize)> {
    if offset < 0 || count < 0 {
        return Err(bounds_error());
    }
    let end = offset.checked_add(count).ok_or_else(bounds_error)?;
    if end as u64 > len as u64 {
        return Err(bounds_error());
    }
    Ok((offset as usize, count as usize))
}

pub fn b_create(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let size = int_arg(&args, 0, "buffer.create")?;
    if size < 0 {
        // The reference reports this as a range check on the argument, not as
        // a generic message.
        return Err(lua_err("invalid argument #1 to 'create' (size)"));
    }
    let size = size as usize;
    if size > i.config.max_string_len {
        return Err(lua_err("buffer size exceeds the sandbox string budget"));
    }
    Ok(vec![Value::buffer(vec![0u8; size])])
}

pub fn b_fromstring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let text = expect_string(&arg(&args, 0), "buffer.fromstring", 1)?;
    Ok(vec![Value::buffer(text.to_vec())])
}

pub fn b_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.tostring")?;
    let bytes = buf.borrow().clone();
    Ok(vec![Value::str(bytes)])
}

pub fn b_len(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.len")?;
    let len = buf.borrow().len();
    Ok(vec![Value::Int(len as i64)])
}

pub fn b_copy(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let target = buffer_arg(&args, 0, "buffer.copy")?;
    let target_offset = int_arg(&args, 1, "buffer.copy")?;
    let source = buffer_arg(&args, 2, "buffer.copy")?;
    let source_offset = opt_int(&args, 3, "buffer.copy", 0)?;
    let source_len = source.borrow().len();
    let count = opt_int(
        &args,
        4,
        "buffer.copy",
        source_len as i64 - source_offset,
    )?;
    let (to, count) = span(target.borrow().len(), target_offset, count)?;
    let (from, _) = span(source_len, source_offset, count as i64)?;
    // Copy through a temporary so overlapping ranges inside one buffer behave
    // as if the source was read before any destination byte was written.
    let bytes: Vec<u8> = source.borrow()[from..from + count].to_vec();
    target.borrow_mut()[to..to + count].copy_from_slice(&bytes);
    Ok(vec![])
}

pub fn b_fill(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.fill")?;
    let offset = int_arg(&args, 1, "buffer.fill")?;
    let value = int_arg(&args, 2, "buffer.fill")?;
    let len = buf.borrow().len();
    let count = opt_int(&args, 3, "buffer.fill", len as i64 - offset)?;
    let (start, count) = span(len, offset, count)?;
    let byte = value as u8;
    let mut data = buf.borrow_mut();
    for slot in &mut data[start..start + count] {
        *slot = byte;
    }
    Ok(vec![])
}

pub fn b_readstring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.readstring")?;
    let offset = int_arg(&args, 1, "buffer.readstring")?;
    let count = int_arg(&args, 2, "buffer.readstring")?;
    let len = buf.borrow().len();
    let (start, count) = span(len, offset, count)?;
    let bytes = buf.borrow()[start..start + count].to_vec();
    Ok(vec![Value::str(bytes)])
}

pub fn b_writestring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.writestring")?;
    let offset = int_arg(&args, 1, "buffer.writestring")?;
    let text = str_arg(&args, 2, "buffer.writestring")?;
    let count = opt_int(&args, 3, "buffer.writestring", text.len() as i64)?;
    if count < 0 || count as usize > text.len() {
        return Err(lua_err("buffer.writestring: string length does not fit"));
    }
    let (start, count) = span(buf.borrow().len(), offset, count)?;
    buf.borrow_mut()[start..start + count].copy_from_slice(&text[..count]);
    Ok(vec![])
}

fn read_bits(
    bit_offset: i64,
    bit_count: i64,
    data: &[u8],
) -> LuaResult<u32> {
    if !(1..=MAX_BIT_COUNT).contains(&bit_count) {
        return Err(lua_err("bit count is out of range"));
    }
    let total_bits = (data.len() as u64) * 8;
    if bit_offset < 0 || bit_offset as u64 + bit_count as u64 > total_bits {
        return Err(bounds_error());
    }
    let mut value = 0u32;
    for i in 0..bit_count {
        let bit = (bit_offset + i) as usize;
        let set = (data[bit / 8] >> (bit % 8)) & 1;
        value |= (set as u32) << i;
    }
    Ok(value)
}

pub fn b_readbits(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.readbits")?;
    let bit_offset = int_arg(&args, 1, "buffer.readbits")?;
    let bit_count = int_arg(&args, 2, "buffer.readbits")?;
    let data = buf.borrow();
    let value = read_bits(bit_offset, bit_count, &data)?;
    Ok(vec![Value::Int(value as i64)])
}

pub fn b_writebits(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let buf = buffer_arg(&args, 0, "buffer.writebits")?;
    let bit_offset = int_arg(&args, 1, "buffer.writebits")?;
    let bit_count = int_arg(&args, 2, "buffer.writebits")?;
    let value = int_arg(&args, 3, "buffer.writebits")? as u32;
    let mut data = buf.borrow_mut();
    if !(1..=MAX_BIT_COUNT).contains(&bit_count) {
        return Err(lua_err("bit count is out of range"));
    }
    let total_bits = (data.len() as u64) * 8;
    if bit_offset < 0 || bit_offset as u64 + bit_count as u64 > total_bits {
        return Err(bounds_error());
    }
    for i in 0..bit_count {
        let bit = (bit_offset + i) as usize;
        let mask = 1u8 << (bit % 8);
        if (value >> i) & 1 == 1 {
            data[bit / 8] |= mask;
        } else {
            data[bit / 8] &= !mask;
        }
    }
    Ok(vec![])
}

/// The registered name of a buffer function. Rust identifiers carry the `b_`
/// prefix that keeps them unique in this module; the reference names the
/// function by its library entry (`readu8`).
macro_rules! buffer_name {
    ($name:ident) => {
        match stringify!($name).strip_prefix("b_") {
            Some(short) => short,
            None => stringify!($name),
        }
    };
}

macro_rules! read_int {
    ($name:ident, $ty:ty) => {
        pub fn $name(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
            let fname = buffer_name!($name);
            let buf = buffer_arg(&args, 0, fname)?;
            let offset = int_arg(&args, 1, fname)?;
            let size = std::mem::size_of::<$ty>() as i64;
            let (start, _) = span(buf.borrow().len(), offset, size)?;
            let mut raw = [0u8; std::mem::size_of::<$ty>()];
            raw.copy_from_slice(&buf.borrow()[start..start + size as usize]);
            let value = <$ty>::from_ne_bytes(raw) as i64;
            Ok(vec![Value::Int(value)])
        }
    };
}

macro_rules! write_int {
    ($name:ident, $ty:ty) => {
        pub fn $name(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
            let fname = buffer_name!($name);
            let buf = buffer_arg(&args, 0, fname)?;
            let offset = int_arg(&args, 1, fname)?;
            let value = int_arg(&args, 2, fname)? as $ty;
            let size = std::mem::size_of::<$ty>() as i64;
            let (start, _) = span(buf.borrow().len(), offset, size)?;
            buf.borrow_mut()[start..start + size as usize]
                .copy_from_slice(&value.to_ne_bytes());
            Ok(vec![])
        }
    };
}

macro_rules! read_float {
    ($name:ident, $ty:ty) => {
        pub fn $name(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
            let fname = buffer_name!($name);
            let buf = buffer_arg(&args, 0, fname)?;
            let offset = int_arg(&args, 1, fname)?;
            let size = std::mem::size_of::<$ty>() as i64;
            let (start, _) = span(buf.borrow().len(), offset, size)?;
            let mut raw = [0u8; std::mem::size_of::<$ty>()];
            raw.copy_from_slice(&buf.borrow()[start..start + size as usize]);
            Ok(vec![Value::Num(<$ty>::from_ne_bytes(raw) as f64)])
        }
    };
}

macro_rules! write_float {
    ($name:ident, $ty:ty) => {
        pub fn $name(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
            let fname = buffer_name!($name);
            let buf = buffer_arg(&args, 0, fname)?;
            let offset = int_arg(&args, 1, fname)?;
            let value = expect_number(&arg(&args, 2), fname, 3)? as $ty;
            let size = std::mem::size_of::<$ty>() as i64;
            let (start, _) = span(buf.borrow().len(), offset, size)?;
            buf.borrow_mut()[start..start + size as usize]
                .copy_from_slice(&value.to_ne_bytes());
            Ok(vec![])
        }
    };
}

read_int!(b_readi8, i8);
read_int!(b_readu8, u8);
read_int!(b_readi16, i16);
read_int!(b_readu16, u16);
read_int!(b_readi32, i32);
read_int!(b_readu32, u32);
write_int!(b_writei8, i8);
write_int!(b_writeu8, u8);
write_int!(b_writei16, i16);
write_int!(b_writeu16, u16);
write_int!(b_writei32, i32);
write_int!(b_writeu32, u32);
read_float!(b_readf32, f32);
read_float!(b_readf64, f64);
write_float!(b_writef32, f32);
write_float!(b_writef64, f64);
