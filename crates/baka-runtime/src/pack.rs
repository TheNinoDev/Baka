//! \`string.pack\`, \`string.unpack\` and \`string.packsize\`.
//!
//! Lua 5.3 grew a binary packing library and Luau inherits it, so obfuscated
//! payloads use it to hide floating point constants and length-prefixed byte
//! strings. The implementation follows the Lua 5.4 manual: native endianness by
//! default, \`<\`/\`>\`/\`=\` to select an order, \`!n\` for a maximum alignment and
//! \`Xop\` for an empty item aligned like \`op\`. Integers are 1 to 16 bytes wide.
//!
//! Every failure is reported instead of approximated: an invalid format, an
//! integer that does not fit, a short data string or a missing zero terminator
//! raises the same kind of error a real Lua runtime raises.

use crate::error::*;
use crate::interp::Interp;
use crate::value::{expect_int, expect_number, expect_string, Value};

const MAX_INT_SIZE: usize = 16;
/// \`!\` without a number uses the largest native scalar alignment.
const NATIVE_MAX_ALIGN: usize = 8;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Int { signed: bool },
    Float { size: usize },
    /// \`cN\`: exactly N bytes, zero padded on pack.
    Fixed,
    /// \`z\`: bytes terminated by a zero.
    Zero,
    /// \`sN\`: a length field of N bytes followed by that many bytes.
    Sized { len: usize },
    /// \`x\`: one padding byte.
    Pad,
    /// \`Xop\`: padding only.
    Align,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    kind: Kind,
    /// Bytes of payload for fixed-size items.
    size: usize,
    /// Required alignment; 1 means none.
    align: usize,
    little: bool,
}

#[derive(Clone, Copy)]
enum Opt {
    Item(Kind, usize),
    Align,
    MaxAlign(Option<usize>),
    Endian(bool),
    Space,
}

struct Header {
    max_align: usize,
    little: bool,
}

impl Header {
    fn new() -> Self {
        Self {
            max_align: 1,
            little: cfg!(target_endian = "little"),
        }
    }
}

fn base_align(kind: &Kind, size: usize) -> usize {
    match kind {
        Kind::Fixed | Kind::Zero | Kind::Align => 0,
        Kind::Sized { len } => *len,
        Kind::Int { .. } | Kind::Float { .. } => size,
        Kind::Pad => 1,
    }
}

fn parse_option(fmt: &[u8], at: &mut usize, luau: bool) -> Result<Opt, String> {
    let c = fmt[*at];
    *at += 1;
    let opt = match c {
        b' ' => Opt::Space,
        b'<' => Opt::Endian(true),
        b'>' => Opt::Endian(false),
        b'=' => Opt::Endian(cfg!(target_endian = "little")),
        b'!' => Opt::MaxAlign(read_num(fmt, at)),
        b'b' => Opt::Item(Kind::Int { signed: true }, 1),
        b'B' => Opt::Item(Kind::Int { signed: false }, 1),
        b'h' => Opt::Item(Kind::Int { signed: true }, std::mem::size_of::<i16>()),
        b'H' => Opt::Item(Kind::Int { signed: false }, std::mem::size_of::<u16>()),
        b'l' => Opt::Item(
            Kind::Int { signed: true },
            if luau { 8 } else { std::mem::size_of::<std::ffi::c_long>() },
        ),
        b'L' => Opt::Item(
            Kind::Int { signed: false },
            if luau { 8 } else { std::mem::size_of::<std::ffi::c_ulong>() },
        ),
        // Luau pins `j`/`J`/`T` to four bytes regardless of the host.
        b'j' => Opt::Item(Kind::Int { signed: true }, if luau { 4 } else { 8 }),
        b'J' => Opt::Item(Kind::Int { signed: false }, if luau { 4 } else { 8 }),
        b'T' => Opt::Item(
            Kind::Int { signed: false },
            if luau { 4 } else { std::mem::size_of::<usize>() },
        ),
        b'i' => {
            let n = read_num(fmt, at).unwrap_or(std::mem::size_of::<i32>());
            check_int_size(n)?;
            Opt::Item(Kind::Int { signed: true }, n)
        }
        b'I' => {
            let n = read_num(fmt, at).unwrap_or(std::mem::size_of::<i32>());
            check_int_size(n)?;
            Opt::Item(Kind::Int { signed: false }, n)
        }
        b'f' => Opt::Item(Kind::Float { size: 4 }, 4),
        b'd' => Opt::Item(Kind::Float { size: 8 }, 8),
        b'n' => Opt::Item(Kind::Float { size: 8 }, 8),
        b's' => {
            // Luau's default length prefix is four bytes; Lua 5.4 uses size_t.
            let n = read_num(fmt, at)
                .unwrap_or(if luau { 4 } else { std::mem::size_of::<usize>() });
            check_int_size(n)?;
            Opt::Item(Kind::Sized { len: n }, 0)
        }
        b'c' => {
            let n = read_num(fmt, at)
                .ok_or_else(|| "missing size for format option 'c'".to_string())?;
            Opt::Item(Kind::Fixed, n)
        }
        b'z' => Opt::Item(Kind::Zero, 0),
        b'x' => Opt::Item(Kind::Pad, 1),
        b'X' => Opt::Align,
        other => {
            let shown = if other.is_ascii_graphic() {
                format!("'{}'", other as char)
            } else {
                format!("'\\{}'", other)
            };
            return Err(format!("invalid format option {shown}"));
        }
    };
    Ok(opt)
}

fn check_int_size(n: usize) -> Result<(), String> {
    if (1..=MAX_INT_SIZE).contains(&n) {
        Ok(())
    } else {
        Err(format!(
            "integral size ({n}) out of limits [1,{}]",
            MAX_INT_SIZE
        ))
    }
}

/// Read an optional decimal number; the cursor is left unchanged on failure.
fn read_num(fmt: &[u8], at: &mut usize) -> Option<usize> {
    let start = *at;
    let mut n: usize = 0;
    while *at < fmt.len() && fmt[*at].is_ascii_digit() {
        n = n.saturating_mul(10).saturating_add((fmt[*at] - b'0') as usize);
        *at += 1;
    }
    if *at == start {
        None
    } else {
        Some(n)
    }
}

/// Parse a format string into fixed items. Alignment is resolved here, so
/// pack, unpack and packsize walk the same representation.
fn parse_format(fmt: &[u8], luau: bool) -> Result<Vec<Item>, String> {
    let mut h = Header::new();
    let mut items = Vec::new();
    let mut at = 0usize;
    while at < fmt.len() {
        match parse_option(fmt, &mut at, luau)? {
            Opt::Space => {}
            Opt::Endian(little) => h.little = little,
            Opt::MaxAlign(n) => {
                let n = n.unwrap_or(NATIVE_MAX_ALIGN);
                if n == 0 || n > MAX_INT_SIZE {
                    return Err(format!(
                        "integral size ({n}) out of limits [1,{}]",
                        MAX_INT_SIZE
                    ));
                }
                h.max_align = n;
            }
            Opt::Align => {
                if at >= fmt.len() {
                    return Err("invalid next option for option 'X'".to_string());
                }
                let (kind, size) = match parse_option(fmt, &mut at, luau)? {
                    Opt::Item(kind, size) => (kind, size),
                    _ => return Err("invalid next option for option 'X'".to_string()),
                };
                let align = base_align(&kind, size);
                if align == 0 || matches!(kind, Kind::Fixed) {
                    return Err("invalid next option for option 'X'".to_string());
                }
                let align = align.min(h.max_align);
                check_power_of_two(align)?;
                items.push(Item {
                    kind: Kind::Align,
                    size: 0,
                    align,
                    little: h.little,
                });
            }
            Opt::Item(kind, size) => {
                let mut align = base_align(&kind, size);
                if align > 1 {
                    align = align.min(h.max_align);
                    check_power_of_two(align)?;
                } else {
                    align = 1;
                }
                items.push(Item {
                    kind,
                    size,
                    align,
                    little: h.little,
                });
            }
        }
    }
    Ok(items)
}

fn check_power_of_two(align: usize) -> Result<(), String> {
    if (align & (align - 1)) != 0 {
        Err("format asks for alignment not power of 2".to_string())
    } else {
        Ok(())
    }
}

fn pad_for(pos: usize, align: usize) -> usize {
    if align <= 1 {
        0
    } else {
        (align - (pos & (align - 1))) & (align - 1)
    }
}

fn value_error(fname: &str, arg: usize, msg: impl std::fmt::Display) -> Flow {
    lua_err(format!("bad argument #{arg} to '{fname}' ({msg})"))
}

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn put_uint(out: &mut Vec<u8>, value: u64, size: usize, little: bool) {
    for i in 0..size {
        let shift = if little { i } else { size - 1 - i };
        let byte = if shift >= 8 {
            if (value >> 63) & 1 == 1 {
                0xFF
            } else {
                0x00
            }
        } else {
            ((value >> (shift * 8)) & 0xFF) as u8
        };
        out.push(byte);
    }
}

fn get_uint(bytes: &[u8], little: bool) -> u64 {
    let mut value = 0u64;
    for (i, b) in bytes.iter().enumerate() {
        let shift = if little { i } else { bytes.len() - 1 - i };
        value |= (*b as u64) << (shift * 8);
    }
    value
}

fn check_signed_range(value: i64, size: usize) -> bool {
    if size >= 8 {
        true
    } else {
        let bits = size * 8;
        let min = -(1i64 << (bits - 1));
        let max = (1i64 << (bits - 1)) - 1;
        (min..=max).contains(&value)
    }
}

fn check_unsigned_range(value: i64, size: usize) -> bool {
    if value < 0 {
        return false;
    }
    if size >= 8 {
        true
    } else {
        let max = (1i64 << (size * 8)) - 1;
        value <= max
    }
}

pub fn s_pack(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let fmt = expect_string(&arg(&args, 0), "pack", 1)?;
    // Lua raises format errors with luaL_error, not as an argument error.
    let items = parse_format(&fmt, i.luau).map_err(lua_err)?;
    let mut out: Vec<u8> = Vec::new();
    let mut argi = 1usize;
    for item in &items {
        out.resize(out.len() + pad_for(out.len(), item.align), 0);
        match item.kind {
            Kind::Align => {}
            Kind::Int { signed } => {
                let value = if i.luau {
                    // Luau reads every integer option with `luaL_checknumber`
                    // and casts to `long long`, so a fractional argument is
                    // truncated instead of rejected.
                    crate::value::luau_number_to_int(expect_number(&arg(&args, argi), "pack", argi + 1)?)
                } else {
                    expect_int(&arg(&args, argi), "pack", argi + 1)?
                };
                argi += 1;
                let ok = if signed {
                    check_signed_range(value, item.size)
                } else {
                    check_unsigned_range(value, item.size)
                };
                if !ok {
                    let msg = if signed { "integer overflow" } else { "unsigned overflow" };
                    return Err(value_error("string.pack", argi, msg));
                }
                put_uint(&mut out, value as u64, item.size, item.little);
            }
            Kind::Float { size } => {
                let value = expect_number(&arg(&args, argi), "pack", argi + 1)?;
                argi += 1;
                if size == 4 {
                    let bits = (value as f32).to_bits();
                    let bytes = if item.little {
                        bits.to_le_bytes()
                    } else {
                        bits.to_be_bytes()
                    };
                    out.extend_from_slice(&bytes);
                } else {
                    let bits = value.to_bits();
                    let bytes = if item.little {
                        bits.to_le_bytes()
                    } else {
                        bits.to_be_bytes()
                    };
                    out.extend_from_slice(&bytes);
                }
            }
            Kind::Fixed => {
                let s = expect_string(&arg(&args, argi), "pack", argi + 1)?;
                argi += 1;
                if s.len() > item.size {
                    return Err(value_error(
                        "string.pack",
                        argi,
                        "string longer than given size",
                    ));
                }
                out.extend_from_slice(&s);
                out.resize(out.len() + (item.size - s.len()), 0);
            }
            Kind::Zero => {
                let s = expect_string(&arg(&args, argi), "pack", argi + 1)?;
                argi += 1;
                if s.contains(&0) {
                    return Err(value_error("string.pack", argi, "string contains zeros"));
                }
                out.extend_from_slice(&s);
                out.push(0);
            }
            Kind::Sized { len } => {
                let s = expect_string(&arg(&args, argi), "pack", argi + 1)?;
                argi += 1;
                if len < 8 && s.len() >= (1usize << (len * 8)) {
                    return Err(value_error(
                        "string.pack",
                        argi,
                        "string length does not fit in given size",
                    ));
                }
                put_uint(&mut out, s.len() as u64, len, item.little);
                out.extend_from_slice(&s);
            }
            Kind::Pad => out.push(0),
        }
    }
    Ok(vec![Value::str(out)])
}

pub fn s_packsize(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let fmt = expect_string(&arg(&args, 0), "packsize", 1)?;
    let items = parse_format(&fmt, i.luau).map_err(lua_err)?;
    let mut size = 0usize;
    for item in &items {
        size += pad_for(size, item.align);
        match item.kind {
            Kind::Zero | Kind::Sized { .. } => {
                return Err(value_error("string.packsize", 1, "variable-length format"))
            }
            Kind::Align => {}
            Kind::Pad => size += 1,
            Kind::Fixed | Kind::Int { .. } | Kind::Float { .. } => size += item.size,
        }
    }
    Ok(vec![Value::Int(size as i64)])
}

pub fn s_unpack(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let fmt = expect_string(&arg(&args, 0), "unpack", 1)?;
    let data = expect_string(&arg(&args, 1), "unpack", 2)?;
    let items = parse_format(&fmt, i.luau).map_err(lua_err)?;
    let start = match args.get(2) {
        None | Some(Value::Nil) => 1i64,
        // Luau's `luaL_checkinteger` truncates a fractional position toward
        // zero; Lua 5.4 requires an exact integer representation.
        Some(v) if i.luau => crate::value::expect_int_luau(v, "unpack", 3)?,
        Some(v) => expect_int(v, "unpack", 3)?,
    };
    let len = data.len() as i64;
    let start = if start < 0 { len + start + 1 } else { start };
    if start < 1 || start > len + 1 {
        return Err(value_error("string.unpack", 3, "initial position out of string"));
    }
    let mut pos = (start - 1) as usize;
    let mut values = Vec::new();
    for item in &items {
        let pad = pad_for(pos, item.align);
        if pos + pad > data.len() {
            return Err(value_error("string.unpack", 2, "data string too short"));
        }
        pos += pad;
        match item.kind {
            Kind::Align => {}
            Kind::Int { signed } => {
                if pos + item.size > data.len() {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                let value = unpack_int(&data[pos..pos + item.size], signed, item.little)
                    .ok_or_else(|| {
                        lua_err(format!(
                            "{}-byte integer does not fit into Lua Integer",
                            item.size
                        ))
                    })?;
                pos += item.size;
                values.push(Value::Int(value));
            }
            Kind::Float { size } => {
                if pos + size > data.len() {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                let bytes = &data[pos..pos + size];
                let value = if size == 4 {
                    let mut b = [0u8; 4];
                    b.copy_from_slice(bytes);
                    let bits = if item.little {
                        u32::from_le_bytes(b)
                    } else {
                        u32::from_be_bytes(b)
                    };
                    f32::from_bits(bits) as f64
                } else {
                    let mut b = [0u8; 8];
                    b.copy_from_slice(bytes);
                    let bits = if item.little {
                        u64::from_le_bytes(b)
                    } else {
                        u64::from_be_bytes(b)
                    };
                    f64::from_bits(bits)
                };
                pos += size;
                values.push(Value::Num(value));
            }
            Kind::Fixed => {
                if pos + item.size > data.len() {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                values.push(Value::str(data[pos..pos + item.size].to_vec()));
                pos += item.size;
            }
            Kind::Zero => {
                let rel = data[pos..]
                    .iter()
                    .position(|b| *b == 0)
                    .ok_or_else(|| {
                        value_error(
                            "string.unpack",
                            2,
                            "unfinished string for format 'z'",
                        )
                    })?;
                values.push(Value::str(data[pos..pos + rel].to_vec()));
                pos += rel + 1;
            }
            Kind::Sized { len } => {
                if pos + len > data.len() {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                let n = sized_length(&data[pos..pos + len], item.little).ok_or_else(|| {
                    lua_err(format!(
                        "{}-byte integer does not fit into Lua Integer",
                        len
                    ))
                })?;
                pos += len;
                if n > (data.len() - pos) as u64 {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                let n = n as usize;
                values.push(Value::str(data[pos..pos + n].to_vec()));
                pos += n;
            }
            Kind::Pad => {
                if pos >= data.len() {
                    return Err(value_error("string.unpack", 2, "data string too short"));
                }
                pos += 1;
            }
        }
    }
    values.push(Value::Int(pos as i64 + 1));
    Ok(values)
}

/// A length field wider than the native integer must not be truncated.
fn sized_length(bytes: &[u8], little: bool) -> Option<u64> {
    if bytes.len() <= 8 {
        Some(get_uint(bytes, little))
    } else {
        let (head, tail) = if little {
            (&bytes[..8], &bytes[8..])
        } else {
            (&bytes[bytes.len() - 8..], &bytes[..bytes.len() - 8])
        };
        if tail.iter().any(|b| *b != 0) {
            return None;
        }
        Some(get_uint(head, little))
    }
}

fn unpack_int(bytes: &[u8], signed: bool, little: bool) -> Option<i64> {
    if bytes.len() <= 8 {
        let value = get_uint(bytes, little);
        if signed && bytes.len() < 8 {
            let shift = 64 - bytes.len() * 8;
            Some(((value << shift) as i64) >> shift)
        } else {
            Some(value as i64)
        }
    } else {
        let (head, tail) = if little {
            (&bytes[..8], &bytes[8..])
        } else {
            (&bytes[bytes.len() - 8..], &bytes[..bytes.len() - 8])
        };
        let value = get_uint(head, little);
        let sign_byte = if signed && (value as i64) < 0 { 0xFF } else { 0x00 };
        if tail.iter().any(|b| *b != sign_byte) {
            return None;
        }
        Some(value as i64)
    }
}
