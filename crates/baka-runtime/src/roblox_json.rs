//! HttpService-compatible JSON encoding for the analysis runtime.
//!
//! Roblox's JSONEncode accepts nil, booleans, numbers, strings and tables whose
//! keys are strings or numbers; it rejects cycles, functions and userdata.
//! The implementation preserves that contract so a script's JSON-dependent
//! branch behaves the way it would in Roblox instead of silently succeeding on
//! values the real API refuses.

use crate::error::*;
use crate::interp::Interp;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

pub fn to_json_compatible(_i: &Interp, v: &Value, _depth: usize) -> LuaResult<serde_json::Value> {
    let mut stack: Vec<usize> = Vec::new();
    encode(v, 0, &mut stack)
}

fn encode(v: &Value, depth: usize, stack: &mut Vec<usize>) -> LuaResult<serde_json::Value> {
    use serde_json::Value as J;
    if depth > 200 {
        return Err(lua_err("JSONEncode: table nesting is too deep"));
    }
    match v {
        Value::Nil => Ok(J::Null),
        Value::Bool(b) => Ok(J::Bool(*b)),
        Value::Int(i) => Ok(J::from(*i)),
        Value::Num(n) => {
            if n.is_finite() {
                serde_json::Number::from_f64(*n)
                    .map(J::Number)
                    .ok_or_else(|| lua_err("JSONEncode: number cannot be represented"))
            } else {
                Err(lua_err("JSONEncode: cannot encode NaN or infinity"))
            }
        }
        Value::Str(s) => Ok(J::String(String::from_utf8_lossy(s).into_owned())),
        Value::Table(t) => {
            let id = Rc::as_ptr(t) as *const u8 as usize;
            if stack.contains(&id) {
                return Err(lua_err("JSONEncode: cannot encode a cyclic table"));
            }
            stack.push(id);
            let result = encode_table(t, depth, stack);
            stack.pop();
            result
        }
        Value::Function(_) | Value::Native(_) | Value::Builtin(_) => {
            Err(lua_err("JSONEncode: cannot encode a function"))
        }
        Value::Thread(_) => Err(lua_err("JSONEncode: cannot encode a thread")),
        Value::Buffer(_) => Err(lua_err("JSONEncode: cannot encode a buffer")),
        Value::UserData(_) => Err(lua_err("JSONEncode: cannot encode userdata")),
    }
}

fn encode_table(t: &TableRef, depth: usize, stack: &mut Vec<usize>) -> LuaResult<serde_json::Value> {
    use serde_json::Value as J;
    let entries = t.borrow().entries();
    let len = t.borrow().length();
    let is_array = len >= 0
        && entries.len() == len as usize
        && entries.iter().all(|(k, _)| match k {
            Value::Int(n) => *n >= 1 && *n <= len,
            _ => false,
        });
    if is_array {
        let mut items: Vec<J> = vec![J::Null; len as usize];
        for (k, val) in entries {
            if let Value::Int(n) = k {
                if n >= 1 && n <= len {
                    items[(n - 1) as usize] = encode(&val, depth + 1, stack)?;
                }
            }
        }
        return Ok(J::Array(items));
    }
    let mut map = serde_json::Map::new();
    for (k, val) in entries {
        if val.is_nil() {
            continue;
        }
        let key = match &k {
            Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
            Value::Int(n) => n.to_string(),
            Value::Num(n) => format_number(*n),
            _ => return Err(lua_err("JSONEncode: table keys must be strings or numbers")),
        };
        map.insert(key, encode(&val, depth + 1, stack)?);
    }
    Ok(J::Object(map))
}

pub fn from_json(_i: &mut Interp, v: &serde_json::Value) -> Value {
    use serde_json::Value as J;
    match v {
        J::Null => Value::Nil,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else {
                Value::Num(n.as_f64().unwrap_or(0.0))
            }
        }
        J::String(s) => Value::string(s.clone()),
        J::Array(items) => {
            let mut table = Table::new();
            for (idx, item) in items.iter().enumerate() {
                table.set_int(idx as i64 + 1, from_json(_i, item));
            }
            Value::Table(Rc::new(RefCell::new(table)))
        }
        J::Object(map) => {
            let mut table = Table::new();
            for (key, item) in map {
                table.set_str(key, from_json(_i, item));
            }
            Value::Table(Rc::new(RefCell::new(table)))
        }
    }
}
