use crate::error::{lua_err, LuaResult};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};

pub type Cell = Rc<RefCell<Value>>;
pub type TableRef = Rc<RefCell<Table>>;
/// Luau `buffer`: a fixed-size mutable byte array.
pub type BufferRef = Rc<RefCell<Vec<u8>>>;

#[derive(Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(Rc<[u8]>),
    Table(TableRef),
    Function(Rc<LuaFunction>),
    Native(Rc<NativeFunction>),
    Builtin(Rc<BuiltinFn>),
    UserData(Rc<UserData>),
    Buffer(BufferRef),
    Thread(Rc<RefCell<Thread>>),
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Nil => write!(f, "nil"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Num(n) => write!(f, "{n}"),
            Value::Str(s) => write!(f, "{:?}", String::from_utf8_lossy(s)),
            Value::Table(t) => write!(f, "table#{}", Rc::as_ptr(t) as *const u8 as usize),
            Value::Function(g) => write!(f, "function#{}", g.id),
            Value::Native(n) => write!(f, "native:{}", n.name),
            Value::Builtin(b) => write!(f, "builtin:{}", b.name),
            Value::UserData(u) => write!(f, "userdata:{}", u.type_name()),
            Value::Buffer(b) => write!(f, "buffer#{}:{}b", Rc::as_ptr(b) as *const u8 as usize, b.borrow().len()),
            Value::Thread(t) => write!(f, "thread#{}", Rc::as_ptr(t) as *const u8 as usize),
        }
    }
}

impl Value {
    pub fn str(s: impl Into<Vec<u8>>) -> Value {
        Value::Str(Rc::from(s.into().into_boxed_slice()))
    }

    pub fn from_str(s: &str) -> Value {
        Value::Str(Rc::from(s.as_bytes().to_vec().into_boxed_slice()))
    }

    pub fn string(s: String) -> Value {
        Value::Str(Rc::from(s.into_bytes().into_boxed_slice()))
    }

    pub fn table() -> Value {
        Value::Table(Rc::new(RefCell::new(Table::new())))
    }

    pub fn buffer(bytes: Vec<u8>) -> Value {
        Value::Buffer(Rc::new(RefCell::new(bytes)))
    }

    pub fn as_buffer(&self) -> Option<BufferRef> {
        match self {
            Value::Buffer(b) => Some(b.clone()),
            _ => None,
        }
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    pub fn truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Bool(_) => "boolean",
            Value::Int(_) | Value::Num(_) => "number",
            Value::Str(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) | Value::Native(_) | Value::Builtin(_) => "function",
            // A Luau `vector` is a builtin value type with its own `type()`
            // name. Every other userdata stays a generic `userdata`, which is
            // what the Lua and Roblox layers report.
            Value::UserData(u) if matches!(&u.kind, UserDataKind::Vector(..)) => "vector",
            Value::UserData(_) => "userdata",
            Value::Buffer(_) => "buffer",
            Value::Thread(_) => "thread",
        }
    }

    pub fn as_bytes(&self) -> Option<Rc<[u8]>> {
        match self {
            Value::Str(s) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn as_string_lossy(&self) -> Option<String> {
        match self {
            Value::Str(s) => Some(String::from_utf8_lossy(s).into_owned()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Num(n) => Some(*n),
            Value::Str(s) => parse_number_bytes(s).map(|n| n.as_f64()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            // The upper bound is exclusive: f64 cannot represent i64::MAX, and
            // 2^63 itself is out of range (Lua's lua_numbertointeger).
            Value::Num(n) if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n < i64::MAX as f64 => Some(*n as i64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<TableRef> {
        match self {
            Value::Table(t) => Some(t.clone()),
            _ => None,
        }
    }

    pub fn as_function(&self) -> Option<Value> {
        match self {
            Value::Function(_) | Value::Native(_) | Value::Builtin(_) => Some(self.clone()),
            _ => None,
        }
    }

    /// Raw equality without metamethods.
    pub fn raw_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Int(a), Value::Num(b)) => baka_ir::num::int_eq_float(*a, *b),
            (Value::Num(a), Value::Int(b)) => baka_ir::num::int_eq_float(*b, *a),
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Table(a), Value::Table(b)) => Rc::ptr_eq(a, b),
            (Value::Function(a), Value::Function(b)) => Rc::ptr_eq(a, b),
            (Value::Native(a), Value::Native(b)) => Rc::ptr_eq(a, b),
            (Value::Builtin(a), Value::Builtin(b)) => Rc::ptr_eq(a, b),
            // A Luau vector is a value type: raw equality (and therefore
            // `rawequal` and `table.find`) compares components, not identity.
            // Component `==` is false for NaN, matching the reference.
            (Value::UserData(a), Value::UserData(b)) => match (&a.kind, &b.kind) {
                (
                    UserDataKind::Vector(ax, ay, az),
                    UserDataKind::Vector(bx, by, bz),
                ) => ax == bx && ay == by && az == bz,
                // A `debug.upvalueid` handle is a light userdata: two calls
                // that name the same upvalue cell produce equal handles even
                // though each call builds a new value.
                (UserDataKind::Upvalue(a), UserDataKind::Upvalue(b)) => a == b,
                _ => Rc::ptr_eq(a, b),
            },
            (Value::Buffer(a), Value::Buffer(b)) => Rc::ptr_eq(a, b),
            (Value::Thread(a), Value::Thread(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Numeric value if this is a number (never coerces strings).
    pub fn number(&self) -> Option<Number> {
        match self {
            Value::Int(i) => Some(Number::Int(*i)),
            Value::Num(n) => Some(Number::Num(*n)),
            _ => None,
        }
    }

    /// Identity used for table keys and trace output.
    pub fn identity(&self) -> usize {
        match self {
            Value::Table(t) => Rc::as_ptr(t) as *const u8 as usize,
            Value::Function(f) => Rc::as_ptr(f) as *const u8 as usize,
            Value::Native(f) => Rc::as_ptr(f) as *const u8 as usize,
            Value::Builtin(f) => Rc::as_ptr(f) as *const u8 as usize,
            Value::UserData(u) => Rc::as_ptr(u) as *const u8 as usize,
            Value::Buffer(b) => Rc::as_ptr(b) as *const u8 as usize,
            Value::Thread(t) => Rc::as_ptr(t) as *const u8 as usize,
            Value::Str(s) => Rc::as_ptr(s) as *const u8 as usize,
            Value::Bool(b) => usize::from(*b),
            Value::Int(i) => *i as usize,
            Value::Num(n) => n.to_bits() as usize,
            Value::Nil => 0,
        }
    }
}

/// The environment a loaded chunk resolves globals against.
///
/// A chunk that inherits the interpreter's root environment must not pin that
/// table: a local closure can outlive the interpreter through a frame cycle,
/// and the chunk would then keep every standard-library table alive. `Root` is
/// resolved against the interpreter that calls the chunk instead. An explicit
/// `load` environment, or one inherited from a chunk that already had one, is a
/// real table and stays strongly referenced exactly as Lua keeps its `_ENV`.
#[derive(Clone)]
pub(crate) enum LoadedEnv {
    Root,
    /// An explicit nil fourth argument to load installs nil as the chunk's
    /// environment. A global access then raises, exactly as indexing nil does;
    /// a chunk that never touches a global runs normally.
    Nil,
    Table(TableRef),
}

/// A text chunk compiled by load/loadstring.
///
/// Function values created inside the chunk carry an Rc to this record, so the
/// lowered module and its compiled operations die with the last value that can
/// reach them. No memory is leaked: the module is owned here instead of being
/// stored in a static allocation.
pub struct LoadedChunk {
    /// Compiled operations borrow the module owned by the same record. This
    /// field is declared before `module` so the references are dropped first.
    pub(crate) ops: RefCell<HashMap<baka_ir::FuncId, Rc<Vec<crate::interp::Op<'static>>>>>,
    pub(crate) module: Box<baka_ir::Module>,
    pub(crate) source: Rc<String>,
    /// The raw chunk name, exactly as `debug.getinfo` reports `source`.
    /// Loaded chunks always have one; they are created by `load`.
    pub(crate) name: Rc<String>,
    /// The printable identity used in a diagnostic prefix (`short_src`).
    pub(crate) display: Rc<str>,
    pub(crate) map: baka_parser::SourceMap,
    /// The environment table this chunk resolves globals against. Loaded
    /// chunks inherit the caller's current environment unless `load` given an
    /// explicit table.
    pub(crate) env: LoadedEnv,
}

impl LoadedChunk {
    /// The module this chunk owns. The returned borrow cannot outlive the
    /// `Rc<LoadedChunk>` that holds it.
    pub(crate) fn module(&self) -> &baka_ir::Module {
        &self.module
    }

    /// Number of lowered functions whose operations are cached in this chunk.
    pub fn cached_op_count(&self) -> usize {
        self.ops.borrow().len()
    }
}

impl std::fmt::Debug for LoadedChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedChunk")
            .field("source_len", &self.source.len())
            .field("functions", &self.module.functions.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct LuaFunction {
    pub id: u64,
    pub func: baka_ir::FuncId,
    pub env: Rc<Frame>,
    /// The table this closure resolves free globals against.
    ///
    /// `None` means "the module globals of the chunk this function belongs to",
    /// which is the common case and lets a loaded chunk inherit its own
    /// environment without pinning the root table in every closure. `setfenv`
    /// stores a concrete table here and `getfenv` reads it back.
    pub global_env: RefCell<Option<TableRef>>,
    /// The variables this closure captured *at creation time*. Lua binds
    /// upvalues per closure, so a later `declare` of the same VarId in a loop
    /// must not retarget an existing closure; seeding the callee frame with
    /// these cells preserves that identity while still sharing mutations.
    ///
    /// Interior mutability is required because `debug.upvaluejoin` retargets a
    /// live closure's upvalue to another closure's cell.
    pub captures: RefCell<Vec<(u32, Cell)>>,
    pub name: Option<String>,
    /// Set when this function was compiled from load/loadstring.
    pub chunk: Option<Rc<LoadedChunk>>,
}

/// A function prototype serialised by `string.dump`.
///
/// The sandbox has no Lua bytecode compiler, so the bytes are a synthetic
/// chunk: a Lua 5.4 header followed by a prototype id local to this run. The
/// bytes are deterministic for one prototype within a run, distinct prototypes
/// serialise differently, and `load` rebuilds a closure from the prototype
/// with fresh upvalues, exactly as the reference does.
#[derive(Clone)]
pub struct DumpedFunction {
    /// The prototype inside the module that owns it.
    pub func: baka_ir::FuncId,
    /// The loaded chunk the prototype came from, or `None` for the root module.
    pub chunk: Option<Rc<LoadedChunk>>,
    /// The name the reference would report for the closure.
    pub name: Option<String>,
}

#[derive(Clone)]
pub struct NativeFunction {
    pub name: Rc<str>,
    pub func: fn(&mut crate::interp::Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>,
}

impl std::fmt::Debug for NativeFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeFunction").field("name", &self.name).finish()
    }
}

pub fn native(name: &str, func: fn(&mut crate::interp::Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>) -> Value {
    Value::Native(Rc::new(NativeFunction { name: Rc::from(name), func }))
}

/// A native function carrying mutable state (iterators, gmatch, deferred
/// tasks, event connections). State is per-instance; the function is a plain
/// pointer so this stays cheap and cloneable.
pub struct BuiltinFn {
    pub name: Rc<str>,
    pub state: RefCell<Vec<Value>>,
    pub func: fn(&mut crate::interp::Interp<'_>, &mut Vec<Value>, Vec<Value>) -> LuaResult<Vec<Value>>,
}

impl std::fmt::Debug for BuiltinFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "builtin:{}", self.name)
    }
}

pub fn builtin(
    name: &str,
    state: Vec<Value>,
    func: fn(&mut crate::interp::Interp<'_>, &mut Vec<Value>, Vec<Value>) -> LuaResult<Vec<Value>>,
) -> Value {
    Value::Builtin(Rc::new(BuiltinFn { name: Rc::from(name), state: RefCell::new(state), func }))
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// A function activation record. Locals live in reference-counted cells so
/// closures observe mutations, and every execution of a local declaration
/// installs a fresh cell (Lua's per-iteration capture semantics).
#[derive(Debug)]
pub enum IterState {
    Empty,
    Num { value: i64, limit: i64, step: i64, first: bool },
    NumF { value: f64, limit: f64, step: f64, first: bool },
    Gen { func: Value, state: Value, control: Value },
    /// Luau generalized iteration over a table: raw next-key traversal.
    Table { table: TableRef, key: Value },
}

#[derive(Debug)]
pub struct Frame {
    pub slots: RefCell<BTreeMap<u32, Cell>>,
    pub parent: Option<Rc<Frame>>,
    pub varargs: Vec<Value>,
    pub iters: RefCell<Vec<IterState>>,
}

impl Frame {
    pub fn root() -> Rc<Frame> {
        Self::root_with_args(Vec::new())
    }

    pub fn root_with_args(varargs: Vec<Value>) -> Rc<Frame> {
        Rc::new(Frame {
            slots: RefCell::new(BTreeMap::new()),
            parent: None,
            varargs,
            iters: RefCell::new(Vec::new()),
        })
    }

    pub fn child(parent: Rc<Frame>, varargs: Vec<Value>) -> Rc<Frame> {
        Rc::new(Frame {
            slots: RefCell::new(BTreeMap::new()),
            parent: Some(parent),
            varargs,
            iters: RefCell::new(Vec::new()),
        })
    }

    pub fn set_iter(&self, slot: usize, state: IterState) {
        let mut iters = self.iters.borrow_mut();
        if iters.len() <= slot {
            iters.resize_with(slot + 1, || IterState::Empty);
        }
        iters[slot] = state;
    }

    pub fn declare(&self, id: u32, value: Value) -> Cell {
        let cell = Rc::new(RefCell::new(value));
        self.slots.borrow_mut().insert(id, cell.clone());
        cell
    }

    pub fn find(&self, id: u32) -> Option<Cell> {
        if let Some(c) = self.slots.borrow().get(&id) {
            return Some(c.clone());
        }
        self.parent.as_ref().and_then(|p| p.find(id))
    }

    pub fn get(&self, id: u32) -> Value {
        self.find(id).map(|c| c.borrow().clone()).unwrap_or(Value::Nil)
    }
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub array: Vec<Value>,
    pub hash: BTreeMap<LuaKey, Value>,
    pub metatable: Option<TableRef>,
    pub readonly: bool,
}

impl Table {
    pub fn new() -> Table {
        Table { array: Vec::new(), hash: BTreeMap::new(), metatable: None, readonly: false }
    }

    pub fn len_hint(&self) -> usize {
        self.array.len() + self.hash.len()
    }

    pub fn get(&self, key: &LuaKey) -> Value {
        match key {
            LuaKey::Int(i) if *i >= 1 => {
                let idx = (*i - 1) as usize;
                if idx < self.array.len() {
                    return self.array[idx].clone();
                }
                self.hash.get(key).cloned().unwrap_or(Value::Nil)
            }
            _ => self.hash.get(key).cloned().unwrap_or(Value::Nil),
        }
    }

    /// Raw set. Returns false when the table is readonly.
    ///
    /// Clearing an existing field leaves a dead slot instead of dropping the
    /// key, exactly like PUC Lua's dead nodes. The manual allows setting
    /// existing fields to nil during traversal, and `next` must then continue
    /// from the key it just returned; a key that never existed is still
    /// rejected. A cleared array field also keeps its slot, because both
    /// references accept a continuation key anywhere inside the array part.
    pub fn set(&mut self, key: LuaKey, value: Value) -> bool {
        if self.readonly {
            return false;
        }
        let nil = value.is_nil();
        match key {
            LuaKey::Int(i) if i >= 1 => {
                let idx = (i - 1) as usize;
                if idx < self.array.len() {
                    self.array[idx] = value;
                    return true;
                }
                if idx == self.array.len() && !nil {
                    self.array.push(value);
                    // Absorb any continuation stored in the hash part.
                    let mut next = self.array.len() as i64 + 1;
                    loop {
                        let k = LuaKey::Int(next);
                        match self.hash.remove(&k) {
                            Some(v) if !v.is_nil() => {
                                self.array.push(v);
                                next += 1;
                            }
                            _ => break,
                        }
                    }
                    return true;
                }
                self.set_hash(key, value, nil);
                true
            }
            _ => {
                self.set_hash(key, value, nil);
                true
            }
        }
    }

    fn set_hash(&mut self, key: LuaKey, value: Value, nil: bool) {
        if nil {
            if let Some(slot) = self.hash.get_mut(&key) {
                *slot = Value::Nil;
            }
        } else {
            self.hash.insert(key, value);
        }
    }

    pub fn set_int(&mut self, i: i64, v: Value) {
        let _ = self.set(LuaKey::Int(i), v);
    }

    pub fn get_str(&self, s: &str) -> Value {
        self.hash.get(&LuaKey::Str(Rc::from(s.as_bytes().to_vec().into_boxed_slice()))).cloned().unwrap_or(Value::Nil)
    }

    pub fn set_str(&mut self, s: &str, v: Value) {
        let _ = self.set(LuaKey::Str(Rc::from(s.as_bytes().to_vec().into_boxed_slice())), v);
    }

    pub fn insert(&mut self, t: &mut Table, _unused: ()) {
        let _ = t;
    }

    /// Lua length operator: a border, computed over the array part and the
    /// dense continuation in the hash part. When the array part ends in a nil
    /// hole, the border is found by binary search, exactly like luaH_getn.
    pub fn length(&self) -> i64 {
        let size = self.array.len();
        let mut n = size as i64;
        if size > 0 && self.array[size - 1].is_nil() {
            if size >= 2 && !self.array[size - 2].is_nil() {
                return (size - 1) as i64;
            }
            let (mut lo, mut hi) = (0usize, size);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if self.array[mid - 1].is_nil() {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            return lo as i64;
        }
        while !self.hash.get(&LuaKey::Int(n + 1)).map(|v| v.is_nil()).unwrap_or(true) {
            n += 1;
        }
        n
    }

    /// True when `#` may return any of several borders, which the manual
    /// leaves unspecified. A table has several borders exactly when a missing
    /// integer key sits before a live integer key. Trailing nil slots are not
    /// holes: a drained array keeps a single border, just like the compacted
    /// array the reference would have kept, and a dead key from a cleared
    /// field is not an entry.
    pub fn has_holes(&self) -> bool {
        let live_hash_int = self
            .hash
            .iter()
            .any(|(key, value)| !value.is_nil() && matches!(key, LuaKey::Int(i) if *i >= 1));
        let mut live_after = live_hash_int;
        for value in self.array.iter().rev() {
            if value.is_nil() {
                if live_after {
                    return true;
                }
            } else {
                live_after = true;
            }
        }
        let dense = self.array.len() as i64;
        let mut expected = dense + 1;
        for (key, value) in &self.hash {
            if value.is_nil() {
                continue;
            }
            if let LuaKey::Int(i) = key {
                if *i >= 1 && *i > dense {
                    if *i > expected {
                        return true;
                    }
                    expected += 1;
                }
            }
        }
        false
    }

    /// Deterministic iteration order: dense array then sorted hash keys.
    pub fn next_key(&self, prev: &Value) -> LuaResult<Option<(Value, Value)>> {
        if prev.is_nil() {
            for (i, v) in self.array.iter().enumerate() {
                if !v.is_nil() {
                    return Ok(Some((Value::Int(i as i64 + 1), v.clone())));
                }
            }
            return Ok(self.hash_first_live());
        }
        if let Some(i) = prev.as_i64() {
            if i >= 1 {
                let mut idx = i as usize;
                while idx < self.array.len() {
                    if !self.array[idx].is_nil() {
                        return Ok(Some((Value::Int(idx as i64 + 1), self.array[idx].clone())));
                    }
                    idx += 1;
                }
                if (i as usize) <= self.array.len() {
                    return Ok(self.hash_first_live());
                }
            }
        }
        let key = match LuaKey::from_value(prev) {
            Some(k) => k,
            None => return Err(lua_err("invalid key to 'next'")),
        };
        // A dead key is a legal continuation, a key that never existed is not.
        if !self.hash.contains_key(&key) {
            return Err(lua_err("invalid key to 'next'"));
        }
        Ok(self
            .hash
            .range((std::ops::Bound::Excluded(key), std::ops::Bound::Unbounded))
            .find(|(_, v)| !v.is_nil())
            .map(|(k, v)| (k.to_value(), v.clone())))
    }

    fn hash_first_live(&self) -> Option<(Value, Value)> {
        self
            .hash
            .iter()
            .find(|(_, v)| !v.is_nil())
            .map(|(k, v)| (k.to_value(), v.clone()))
    }
    pub fn entries(&self) -> Vec<(Value, Value)> {
        let mut out = Vec::with_capacity(self.len_hint());
        for (i, v) in self.array.iter().enumerate() {
            if !v.is_nil() {
                out.push((Value::Int(i as i64 + 1), v.clone()));
            }
        }
        for (k, v) in &self.hash {
            if !v.is_nil() {
                out.push((k.to_value(), v.clone()));
            }
        }
        out
    }

    pub fn get_metamethod(&self, name: &str) -> Option<Value> {
        let mt = self.metatable.as_ref()?;
        let v = mt.borrow().get_str(name);
        if v.is_nil() {
            None
        } else {
            Some(v)
        }
    }
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum LuaKey {
    Bool(bool),
    Int(i64),
    Num(u64),
    Str(Rc<[u8]>),
    /// A Luau vector key, stored as the three `f32` bit patterns. Component
    /// `==` treats `-0` and `+0` as equal, so `Eq`/`Ord` below compare with
    /// float equality and keep the stored bits for `next`/`pairs`.
    Vector(u32, u32, u32),
    /// A `debug.upvalueid` handle: the address of the upvalue cell. Lua uses a
    /// light userdata for the same purpose, so keys compare by that address.
    Upvalue(usize),
    Ref(u8, usize),
}

impl LuaKey {
    pub fn from_value(v: &Value) -> Option<LuaKey> {
        match v {
            Value::Nil => None,
            Value::Bool(b) => Some(LuaKey::Bool(*b)),
            Value::Int(i) => Some(LuaKey::Int(*i)),
            Value::Num(n) => {
                if n.is_nan() {
                    None
                } else if let Some(i) = baka_ir::num::float_to_int(*n) {
                    Some(LuaKey::Int(i))
                } else {
                    Some(LuaKey::Num(n.to_bits()))
                }
            }
            Value::Str(s) => Some(LuaKey::Str(s.clone())),
            Value::UserData(u) => match &u.kind {
                UserDataKind::Vector(x, y, z) => {
                    // Luau refuses a vector containing NaN as a table index:
                    // component `==` is false for NaN, so it can never be a
                    // usable key. `set_index` reports "table index is NaN".
                    if x.is_nan() || y.is_nan() || z.is_nan() {
                        None
                    } else {
                        Some(LuaKey::Vector(x.to_bits(), y.to_bits(), z.to_bits()))
                    }
                }
                UserDataKind::Upvalue(cell) => Some(LuaKey::Upvalue(*cell)),
                _ => Some(LuaKey::Ref(4, Rc::as_ptr(u) as *const u8 as usize)),
            },
            Value::Table(t) => Some(LuaKey::Ref(1, Rc::as_ptr(t) as *const u8 as usize)),
            Value::Function(f) => Some(LuaKey::Ref(2, Rc::as_ptr(f) as *const u8 as usize)),
            Value::Native(f) => Some(LuaKey::Ref(3, Rc::as_ptr(f) as *const u8 as usize)),
            Value::Builtin(f) => Some(LuaKey::Ref(6, Rc::as_ptr(f) as *const u8 as usize)),
            Value::Thread(t) => Some(LuaKey::Ref(5, Rc::as_ptr(t) as *const u8 as usize)),
            Value::Buffer(b) => Some(LuaKey::Ref(7, Rc::as_ptr(b) as *const u8 as usize)),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            LuaKey::Bool(b) => Value::Bool(*b),
            LuaKey::Int(i) => Value::Int(*i),
            LuaKey::Num(bits) => Value::Num(f64::from_bits(*bits)),
            LuaKey::Str(s) => Value::Str(s.clone()),
            // A key read back through `next`/`pairs` must still behave like a
            // vector, so it carries no explicit metatable; `Interp::metamethod`
            // falls back to the type metatable for a vector userdata.
            LuaKey::Vector(x, y, z) => Value::UserData(Rc::new(UserData {
                kind: UserDataKind::Vector(
                    f32::from_bits(*x),
                    f32::from_bits(*y),
                    f32::from_bits(*z),
                ),
                metatable: RefCell::new(None),
            })),
            LuaKey::Upvalue(cell) => UserData::new(UserDataKind::Upvalue(*cell)),
            LuaKey::Ref(_, _) => Value::Nil,
        }
    }
}

impl PartialEq for LuaKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (LuaKey::Bool(a), LuaKey::Bool(b)) => a == b,
            (LuaKey::Int(a), LuaKey::Int(b)) => a == b,
            (LuaKey::Num(a), LuaKey::Num(b)) => a == b,
            (LuaKey::Str(a), LuaKey::Str(b)) => a == b,
            (LuaKey::Vector(ax, ay, az), LuaKey::Vector(bx, by, bz)) => {
                f32::from_bits(*ax) == f32::from_bits(*bx)
                    && f32::from_bits(*ay) == f32::from_bits(*by)
                    && f32::from_bits(*az) == f32::from_bits(*bz)
            }
            (LuaKey::Upvalue(a), LuaKey::Upvalue(b)) => a == b,
            (LuaKey::Ref(ta, a), LuaKey::Ref(tb, b)) => ta == tb && a == b,
            _ => false,
        }
    }
}

impl Eq for LuaKey {}

impl PartialOrd for LuaKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LuaKey {
    fn cmp(&self, other: &Self) -> Ordering {
        fn rank(k: &LuaKey) -> u8 {
            match k {
                LuaKey::Bool(_) => 0,
                LuaKey::Int(_) | LuaKey::Num(_) => 1,
                LuaKey::Str(_) => 2,
                // Refs use ranks 4..=10 (3 + tag), so 11 is a free group for
                // vectors and 12 for upvalue handles. The rank only decides map
                // iteration order, which Lua leaves unspecified; it must not
                // alias another type because `cmp` falls through to `Equal` for
                // mixed groups.
                LuaKey::Vector(..) => 11,
                LuaKey::Upvalue(_) => 12,
                LuaKey::Ref(t, _) => 3 + *t,
            }
        }
        let (ra, rb) = (rank(self), rank(other));
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (self, other) {
            (LuaKey::Bool(a), LuaKey::Bool(b)) => a.cmp(b),
            (LuaKey::Int(a), LuaKey::Int(b)) => a.cmp(b),
            (LuaKey::Num(a), LuaKey::Num(b)) => f64::from_bits(*a).total_cmp(&f64::from_bits(*b)),
            // Component float equality, so `-0` and `+0` are the same key and
            // the ordering stays consistent with `PartialEq` for the BTreeMap.
            (LuaKey::Vector(ax, ay, az), LuaKey::Vector(bx, by, bz)) => {
                let component = |a: u32, b: u32| {
                    f32::from_bits(a)
                        .partial_cmp(&f32::from_bits(b))
                        .unwrap_or(Ordering::Equal)
                };
                component(*ax, *bx)
                    .then_with(|| component(*ay, *by))
                    .then_with(|| component(*az, *bz))
            }
            // `from_value` canonicalises every integral float to `Int`, so an
            // Int/Num pair is never numerically equal. The comparison must still
            // be total, because a BTreeMap treats `Equal` as the same key:
            // `2^63` (Num) must not alias `0x7FFFFFFFFFFFFFFF` (Int).
            (LuaKey::Int(a), LuaKey::Num(b)) => {
                let b = f64::from_bits(*b);
                if baka_ir::num::int_lt_float(*a, b) || baka_ir::num::int_eq_float(*a, b) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (LuaKey::Num(a), LuaKey::Int(b)) => {
                let a = f64::from_bits(*a);
                if baka_ir::num::int_lt_float(*b, a) || baka_ir::num::int_eq_float(*b, a) {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (LuaKey::Str(a), LuaKey::Str(b)) => a.cmp(b),
            (LuaKey::Upvalue(a), LuaKey::Upvalue(b)) => a.cmp(b),
            (LuaKey::Ref(_, a), LuaKey::Ref(_, b)) => a.cmp(b),
            _ => Ordering::Equal,
        }
    }
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum Number {
    Int(i64),
    Num(f64),
}

impl Number {
    pub fn as_f64(self) -> f64 {
        match self {
            Number::Int(i) => i as f64,
            Number::Num(n) => n,
        }
    }

    pub fn as_i64(self) -> Option<i64> {
        match self {
            Number::Int(i) => Some(i),
            Number::Num(n) if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n < i64::MAX as f64 => Some(n as i64),
            _ => None,
        }
    }

    pub fn is_int(self) -> bool {
        matches!(self, Number::Int(_))
    }

    /// Lua ordering between two numbers without a precision-losing conversion
    /// to `f64`. This is `LTnum` from the reference interpreter.
    pub fn lt(self, other: Number) -> bool {
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => a < b,
            (Number::Int(a), Number::Num(b)) => baka_ir::num::int_lt_float(a, b),
            (Number::Num(a), Number::Int(b)) => baka_ir::num::float_lt_int(a, b),
            (Number::Num(a), Number::Num(b)) => a < b,
        }
    }

    pub fn le(self, other: Number) -> bool {
        self.lt(other) || self.num_eq(other)
    }

    /// Numeric equality; NaN is never equal to anything.
    pub fn num_eq(self, other: Number) -> bool {
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => a == b,
            (Number::Int(a), Number::Num(b)) => baka_ir::num::int_eq_float(a, b),
            (Number::Num(a), Number::Int(b)) => baka_ir::num::int_eq_float(b, a),
            (Number::Num(a), Number::Num(b)) => a == b,
        }
    }

    pub fn to_value(self) -> Value {
        match self {
            Number::Int(i) => Value::Int(i),
            Number::Num(n) => Value::Num(n),
        }
    }
}

/// Lua-style numeral parsing: decimal and hexadecimal integers, decimal
/// floats and C99 hexadecimal floats. "inf" and "nan" are not numerals in Lua,
/// unlike in Rust's float parser, so the grammar is checked before delegating.
pub fn parse_number_bytes(s: &[u8]) -> Option<Number> {
    let text = std::str::from_utf8(s).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    // Surrounding whitespace is allowed, whitespace *after* the sign is not:
    // the reference reads `"+ 5"` as nil and `"  +5"` as 5.
    let (neg, body) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    // Lua accepts at most one sign.
    if body.is_empty() || body.starts_with(['+', '-']) {
        return None;
    }
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        if hex.contains('.') || hex.contains('p') || hex.contains('P') {
            let f = parse_hex_float(hex)?;
            return Some(Number::Num(if neg { -f } else { f }));
        }
        // Lua accumulates hex integers in an unsigned value and wraps, so
        // "0xFFFFFFFFFFFFFFFF" is the integer -1 rather than an error.
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut value: u64 = 0;
        for b in hex.bytes() {
            value = value.wrapping_mul(16).wrapping_add((b as char).to_digit(16)? as u64);
        }
        return Some(Number::Int(if neg { 0u64.wrapping_sub(value) as i64 } else { value as i64 }));
    }
    if body.contains('.') || body.contains('e') || body.contains('E') {
        if !valid_decimal_float(body) {
            return None;
        }
        let f: f64 = body.parse().ok()?;
        return Some(Number::Num(if neg { -f } else { f }));
    }
    // Decimal integer digits. A magnitude of exactly 2^63 is accepted only
    // with a leading '-'; anything larger becomes a float.
    if !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match body.parse::<u128>() {
        Ok(magnitude) => {
            let limit = i64::MAX as u128;
            if magnitude <= limit {
                let value = magnitude as i64;
                return Some(Number::Int(if neg { -value } else { value }));
            }
            if neg && magnitude == limit + 1 {
                return Some(Number::Int(i64::MIN));
            }
            let f: f64 = body.parse().ok()?;
            Some(Number::Num(if neg { -f } else { f }))
        }
        Err(_) => {
            let f: f64 = body.parse().ok()?;
            Some(Number::Num(if neg { -f } else { f }))
        }
    }
}

/// Luau's numeral parsing, which delegates to the C runtime's `strtod`.
///
/// The grammar is the C one, not Lua's: `inf`, `infinity` and `nan` are
/// numbers in any case (nan may carry a parenthesised payload), C99
/// hexadecimal floats are accepted, and whitespace may surround the text.
/// Luau has a single number type, so the result is always a double; this is
/// also why `tonumber("0xFFFFFFFFFFFFFFFF")` is the rounded double
/// 18446744073709551616 rather than Lua's wrapping integer -1.
pub fn parse_number_bytes_luau(s: &[u8]) -> Option<Number> {
    let text = std::str::from_utf8(s).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    let (neg, body) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    // C accepts at most one sign.
    if body.is_empty() || body.starts_with(['+', '-']) {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("inf") {
        let rest = rest.strip_prefix("inity").unwrap_or(rest);
        if !rest.is_empty() {
            return None;
        }
        return Some(Number::Num(if neg { f64::NEG_INFINITY } else { f64::INFINITY }));
    }
    if let Some(rest) = lower.strip_prefix("nan") {
        let payload = rest.is_empty() || (rest.starts_with('(') && rest.ends_with(')'));
        if !payload {
            return None;
        }
        let value = f64::NAN;
        return Some(Number::Num(if neg { -value } else { value }));
    }
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        // Luau's `tonumber` is correctly rounded, unlike Lua's
        // `lua_strx2number`; the reference was checked on random literals.
        let value = baka_parser::number::exact_hex_float(hex)?;
        return Some(Number::Num(if neg { -value } else { value }));
    }
    if !valid_decimal_float(body) {
        return None;
    }
    let value: f64 = body.parse().ok()?;
    Some(Number::Num(if neg { -value } else { value }))
}

/// `tonumber(text, base)` for a base other than ten.
///
/// The reference accumulates an unsigned value and wraps, then converts it.
/// Luau's helper accepts the `0x` prefix when the base is sixteen (C
/// `strtoul` behaviour) and produces a double because it has one number type.
pub fn parse_digits_bytes(s: &[u8], base: u32, luau: bool) -> Option<Number> {
    let text = std::str::from_utf8(s).ok()?.trim();
    let (neg, body) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    if body.is_empty() || body.starts_with(['+', '-']) {
        return None;
    }
    let body = if luau && base == 16 {
        body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")).unwrap_or(body)
    } else {
        body
    };
    if body.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    for b in body.bytes() {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'z' => (b - b'a') as u32 + 10,
            b'A'..=b'Z' => (b - b'A') as u32 + 10,
            _ => return None,
        };
        if digit >= base {
            return None;
        }
        value = value.wrapping_mul(base as u64).wrapping_add(digit as u64);
    }
    if neg {
        value = 0u64.wrapping_sub(value);
    }
    Some(if luau { Number::Num(value as f64) } else { Number::Int(value as i64) })
}

/// C-style decimal float grammar: digits with an optional fraction and an
/// optional exponent, at least one mantissa digit. This excludes Rust's
/// "inf"/"NaN" extensions.
fn valid_decimal_float(body: &str) -> bool {
    let b = body.as_bytes();
    let mut i = 0;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// A hexadecimal float as Lua 5.4 converts it.
///
/// The reference keeps at most 30 significant digits in a `double` and
/// scales once with `ldexp`, which is not always the correctly rounded
/// value; `baka_parser::number::lua_hex_float` reproduces that conversion
/// digit for digit, so `tonumber` and a literal agree with the oracle even
/// where a perfect conversion would differ. Luau uses `exact_hex_float`
/// instead.
fn parse_hex_float(hex: &str) -> Option<f64> {
    baka_parser::number::lua_hex_float(hex)
}

/// The text C's `printf` produces for a NaN on this host.
///
/// Every C library spells a NaN differently, and Lua forwards the conversion
/// to it, so the spelling is part of the observable output. The Windows UCRT
/// prints the indefinite quiet NaN that `0.0/0.0` produces as `-nan(ind)`,
/// a signaling NaN as `nan(snan)`, and every other NaN as `nan` behind its
/// sign bit. A C99 platform prints `nan` or `-nan`. Luau has its own
/// formatter (`format_number`) and always prints `nan`.
pub fn nan_text(n: f64, upper: bool) -> String {
    debug_assert!(n.is_nan());
    let bits = n.to_bits();
    let sign = bits >> 63 == 1;
    let mut text = if cfg!(windows) {
        // The 64-bit indefinite value is the one UCRT labels "(ind)"; the
        // quiet bit distinguishes a quiet NaN from a signaling one.
        let suffix = if bits == 0xfff8_0000_0000_0000 {
            "(ind)"
        } else if bits & (1u64 << 51) == 0 {
            "(snan)"
        } else {
            ""
        };
        format!("{}nan{suffix}", if sign { "-" } else { "" })
    } else if sign {
        "-nan".into()
    } else {
        "nan".into()
    };
    if upper {
        text.make_ascii_uppercase();
    }
    text
}

/// C `printf("%.*g", precision, n)` formatting, which is what Lua and Luau
/// use for numbers (`%.14g` for `tostring`). Rust's default float formatting
/// prints full precision, which is not the same text and changes concatenated
/// and printed output.
pub fn format_g(n: f64, precision: usize, alt: bool, upper: bool) -> String {
    if n.is_nan() {
        return nan_text(n, upper);
    }
    if n.is_infinite() {
        return if n < 0.0 { "-inf".into() } else { "inf".into() };
    }
    let p = precision.max(1);
    let neg = n.is_sign_negative();
    if n == 0.0 {
        let sign = if neg { "-" } else { "" };
        if !alt {
            return format!("{sign}0");
        }
        let mut out = String::from(sign);
        out.push('0');
        // '#' always keeps the radix point; with precision above one the
        // significant zeros follow it, but `%.1g`/`%.0g` still print `0.`.
        out.push('.');
        if p > 1 {
            out.push_str(&"0".repeat(p - 1));
        }
        return out;
    }
    let abs = n.abs();
    let sci = format!("{:.*e}", p - 1, abs);
    let (mantissa, exp_text) = sci.split_once('e').expect("scientific format");
    let exp: i32 = exp_text.parse().expect("exponent");
    let body = if exp < -4 || exp >= p as i32 {
        let mut m = mantissa.to_string();
        if !alt {
            while m.contains('.') && m.ends_with('0') {
                m.pop();
            }
            if m.ends_with('.') {
                m.pop();
            }
        } else if !m.contains('.') {
            // '#' keeps the radix point when rounding removed all decimals.
            m.push('.');
        }
        let e = if upper { 'E' } else { 'e' };
        format!("{m}{e}{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let mut f = format!("{:.*}", decimals, abs);
        if !alt {
            if f.contains('.') {
                while f.ends_with('0') {
                    f.pop();
                }
                if f.ends_with('.') {
                    f.pop();
                }
            }
        } else if !f.contains('.') {
            f.push('.');
        }
        f
    };
    if neg { format!("-{body}") } else { body }
}

/// Luau number-to-string, matching `luai_num2str` in `VM/src/lnumprint.cpp`.
///
/// Luau prints the shortest decimal that round-trips (Schubfach), uses fixed
/// point while the decimal point falls in `[-5, 21]` and scientific notation
/// otherwise, prints every NaN as `nan` without a sign, and keeps the sign of
/// infinity and negative zero. This is not `%.14g`: `tostring(1e15)` is
/// `1000000000000000`, not `1e+15`.
pub fn format_number(n: f64) -> String {
    if n.is_nan() {
        return "nan".into();
    }
    if n.is_infinite() {
        return if n.is_sign_negative() { "-inf".into() } else { "inf".into() };
    }
    let negative = n.is_sign_negative();
    let mut out = luau_finite_number(n.abs());
    if negative {
        out.insert(0, '-');
    }
    out
}

/// One finite, non-negative Luau number.
fn luau_finite_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    let (mut digits, mut scale) = shortest_digits(value);
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
        scale += 1;
    }
    let dot = digits.len() as i32 + scale;
    if (-5..=21).contains(&dot) {
        if dot <= 0 {
            let mut out = String::from("0.");
            out.extend(std::iter::repeat('0').take((-dot) as usize));
            out.push_str(&digits);
            out
        } else if dot as usize >= digits.len() {
            let mut out = digits;
            out.extend(std::iter::repeat('0').take(dot as usize - out.len()));
            out
        } else {
            let at = dot as usize;
            format!("{}.{}", &digits[..at], &digits[at..])
        }
    } else {
        let mut out = String::new();
        out.push(digits.as_bytes()[0] as char);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let exponent = dot - 1;
        out.push('e');
        out.push(if exponent < 0 { '-' } else { '+' });
        let magnitude = exponent.unsigned_abs();
        out.push_str(&format!("{magnitude:02}"));
        out
    }
}

/// Shortest decimal digits of a finite positive double and the power of ten
/// that scales them into the value.
///
/// The digits come from Ryu, which picks the closest shortest decimal and
/// breaks an exact tie toward the even digit, exactly like Luau's Schubfach
/// port. Rust's own `Display` prints the same digits except at an exact tie,
/// where it rounds away from zero: `8.1240386962890625` is
/// `8.124038696289062` in Luau and Ryu but `8.124038696289063` in `Display`.
fn shortest_digits(value: f64) -> (String, i32) {
    let mut buffer = ryu::Buffer::new();
    let text = buffer.format_finite(value);
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(at) => (&text[..at], text[at + 1..].parse::<i32>().unwrap_or(0)),
        None => (text, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((a, b)) => (a, b),
        None => (mantissa, ""),
    };
    let mut digits = String::from(int_part);
    digits.push_str(frac_part);
    let mut point = int_part.len() as i32 + exponent;
    let leading = digits.bytes().take_while(|b| *b == b'0').count();
    if leading > 0 {
        digits.drain(..leading);
        point -= leading as i32;
    }
    let scale = point - digits.len() as i32;
    (digits, scale)
}

/// Lua 5.4 number-to-string: `%.14g` plus `.0` when the result looks like an
/// integer, so a float stays visibly a float (`tostring(1.0) == "1.0"`).
pub fn format_number_lua(n: f64) -> String {
    let mut s = format_g(n, 14, false, false);
    if s.bytes().all(|b| b == b'-' || b.is_ascii_digit()) {
        s.push_str(".0");
    }
    s
}

// ---------------------------------------------------------------------------
// Userdata
// ---------------------------------------------------------------------------

pub struct UserData {
    pub kind: UserDataKind,
    pub metatable: RefCell<Option<TableRef>>,
}

impl std::fmt::Debug for UserData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "userdata:{}", self.type_name())
    }
}

#[derive(Debug)]
pub enum UserDataKind {
    Instance(InstanceRef),
    /// A Luau `vector`: three single-precision components. It is not a Roblox
    /// `Vector3`; the two are distinct value types with different surfaces.
    Vector(f32, f32, f32),
    Vector3(f64, f64, f64),
    Vector2(f64, f64),
    Color3(f64, f64, f64),
    CFrame { pos: [f64; 3], rot: [[f64; 3]; 3] },
    UDim(f64, f64),
    UDim2([f64; 2], [f64; 2]),
    NumberRange(f64, f64),
    Vector3int16 { x: i64, y: i64, z: i64 },
    Vector2int16 { x: i64, y: i64 },
    Region3 { min: (f64, f64, f64), max: (f64, f64, f64) },
    Region3int16 { min: (i64, i64, i64), max: (i64, i64, i64) },
    DateTime { unix: i64, millis: u32 },
    Faces(u8),
    Axes(u8),
    Ray {
        origin: (f64, f64, f64),
        direction: (f64, f64, f64),
        unit: (f64, f64, f64),
    },
    NumberSequenceKeypoint { time: f64, value: f64, envelope: f64 },
    NumberSequence(Vec<(f64, f64, f64)>),
    ColorSequenceKeypoint { time: f64, color: (f64, f64, f64) },
    ColorSequence(Vec<(f64, (f64, f64, f64))>),
    Rect { min: (f64, f64), max: (f64, f64) },
    /// A 2D path control point: a position and two tangents, each a UDim2.
    Path2DControlPoint {
        position: ([f64; 2], [f64; 2]),
        left_tangent: ([f64; 2], [f64; 2]),
        right_tangent: ([f64; 2], [f64; 2]),
    },
    Font { family: String, weight: i64, style: i64 },
    PhysicalProperties {
        density: f64,
        friction: f64,
        elasticity: f64,
        friction_weight: f64,
        elasticity_weight: f64,
    },
    TweenInfo {
        time: f64,
        easing_style: i64,
        easing_direction: i64,
        repeat_count: i64,
        reverses: bool,
        delay_time: f64,
    },
    Random(RefCell<u64>),
    EnumItem { enum_name: String, item: String, value: i64 },
    EnumCategory(String),
    Signal(Rc<Signal>),
    Connection { signal: Rc<Signal>, id: u64 },
    Opaque { kind: String, fields: RefCell<BTreeMap<String, Value>> },
    /// A `debug.upvalueid` handle. Lua reports a light userdata that is the
    /// address of the shared upvalue cell; ours stores that address so two
    /// handles to the same cell compare equal and act as the same table key.
    Upvalue(usize),
}

impl UserData {
    pub fn new(kind: UserDataKind) -> Value {
        Value::UserData(Rc::new(UserData { kind, metatable: RefCell::new(None) }))
    }

    pub fn type_name(&self) -> &str {
        match &self.kind {
            UserDataKind::Instance(_) => "Instance",
            UserDataKind::Vector(..) => "vector",
            UserDataKind::Vector3(..) => "Vector3",
            UserDataKind::Vector2(..) => "Vector2",
            UserDataKind::Color3(..) => "Color3",
            UserDataKind::CFrame { .. } => "CFrame",
            UserDataKind::UDim(..) => "UDim",
            UserDataKind::UDim2(..) => "UDim2",
            UserDataKind::NumberRange(..) => "NumberRange",
            UserDataKind::Vector3int16 { .. } => "Vector3int16",
            UserDataKind::Vector2int16 { .. } => "Vector2int16",
            UserDataKind::Region3 { .. } => "Region3",
            UserDataKind::Region3int16 { .. } => "Region3int16",
            UserDataKind::DateTime { .. } => "DateTime",
            UserDataKind::Faces(..) => "Faces",
            UserDataKind::Axes(..) => "Axes",
            UserDataKind::Ray { .. } => "Ray",
            UserDataKind::NumberSequenceKeypoint { .. } => "NumberSequenceKeypoint",
            UserDataKind::NumberSequence(..) => "NumberSequence",
            UserDataKind::ColorSequenceKeypoint { .. } => "ColorSequenceKeypoint",
            UserDataKind::ColorSequence(..) => "ColorSequence",
            UserDataKind::Rect { .. } => "Rect",
            UserDataKind::Path2DControlPoint { .. } => "Path2DControlPoint",
            UserDataKind::Font { .. } => "Font",
            UserDataKind::PhysicalProperties { .. } => "PhysicalProperties",
            UserDataKind::TweenInfo { .. } => "TweenInfo",
            UserDataKind::Random(_) => "Random",
            UserDataKind::EnumItem { .. } => "EnumItem",
            UserDataKind::EnumCategory(_) => "Enum",
            UserDataKind::Signal(_) => "RBXScriptSignal",
            UserDataKind::Connection { .. } => "RBXScriptConnection",
            UserDataKind::Opaque { kind, .. } => kind,
            UserDataKind::Upvalue(_) => "userdata",
        }
    }
}

// ---------------------------------------------------------------------------
// Instances and signals
// ---------------------------------------------------------------------------

pub type InstanceRef = Rc<RefCell<Instance>>;

#[derive(Debug)]
pub struct Instance {
    pub id: u64,
    pub class: String,
    pub name: String,
    pub parent: Option<Weak<RefCell<Instance>>>,
    pub children: Vec<InstanceRef>,
    pub props: BTreeMap<String, Value>,
    pub signals: BTreeMap<String, Rc<Signal>>,
    pub attributes: BTreeMap<String, Value>,
    pub destroyed: bool,
}

impl Instance {
    pub fn new(id: u64, class: &str, name: &str) -> InstanceRef {
        Rc::new(RefCell::new(Instance {
            id,
            class: class.to_string(),
            name: name.to_string(),
            parent: None,
            children: Vec::new(),
            props: BTreeMap::new(),
            signals: BTreeMap::new(),
            attributes: BTreeMap::new(),
            destroyed: false,
        }))
    }

    pub fn signal(inst: &InstanceRef, name: &str) -> Rc<Signal> {
        if let Some(sig) = inst.borrow().signals.get(name) {
            return sig.clone();
        }
        let sig = Rc::new(Signal::new(name));
        inst.borrow_mut().signals.insert(name.to_string(), sig.clone());
        sig
    }

    pub fn set_parent(child: &InstanceRef, parent: Option<&InstanceRef>) {
        if let Some(old) = child.borrow().parent.as_ref().and_then(|w| w.upgrade()) {
            old.borrow_mut().children.retain(|c| !Rc::ptr_eq(c, child));
        }
        match parent {
            Some(p) => {
                child.borrow_mut().parent = Some(Rc::downgrade(p));
                p.borrow_mut().children.push(child.clone());
            }
            None => child.borrow_mut().parent = None,
        }
    }

    pub fn full_name(inst: &InstanceRef) -> String {
        let mut parts = vec![inst.borrow().name.clone()];
        let mut cur = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
        let mut guard = 0;
        while let Some(p) = cur {
            parts.push(p.borrow().name.clone());
            cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        parts.reverse();
        parts.join(".")
    }
}

#[derive(Clone, Debug)]
pub struct SignalHandler {
    pub func: Value,
    pub once: bool,
    pub id: u64,
}

#[derive(Debug)]
pub struct Signal {
    pub name: String,
    pub handlers: RefCell<Vec<SignalHandler>>,
}

impl Signal {
    pub fn new(name: &str) -> Signal {
        Signal { name: name.to_string(), handlers: RefCell::new(Vec::new()) }
    }
}

// ---------------------------------------------------------------------------
// Threads (coroutines)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Thread {
    pub id: u64,
    pub status: ThreadStatus,
    pub func: Value,
    pub started: bool,
    pub dead: bool,
    pub resumed: bool,
    /// `coroutine.finally` handler, run once when the body finishes.
    pub finally: Option<Value>,
    /// The error value that ended the body, kept so `coroutine.close` can
    /// report it once, exactly as the reference does for a failed thread.
    pub error: Option<Value>,
    /// The suspended native stack of this coroutine. It is taken out of the
    /// thread while the body runs and put back when the body yields, so no
    /// borrow of the thread survives a context switch.
    pub(crate) coro: Option<crate::interp::Coro>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    Suspended,
    Running,
    Normal,
    Dead,
}

impl Thread {
    pub fn new(id: u64, func: Value) -> Thread {
        Thread {
            id,
            status: ThreadStatus::Suspended,
            func,
            started: false,
            dead: false,
            resumed: false,
            finally: None,
            error: None,
            coro: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Conversions and helpers
// ---------------------------------------------------------------------------

pub fn tostring(v: &Value, luau: bool) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        // A Luau integer-shaped value came from a double, so it must be shown
        // with Luau's double layout; `Int(i64::MAX)` in Lua would print all 19
        // digits, which no Luau number can hold.
        Value::Int(i) => {
            if luau {
                format_number(*i as f64)
            } else {
                i.to_string()
            }
        }
        Value::Num(n) => {
            if luau {
                format_number(*n)
            } else {
                format_number_lua(*n)
            }
        }
        Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
        Value::Table(t) => format!("table: 0x{:08x}", Rc::as_ptr(t) as *const u8 as usize),
        Value::Function(f) => format!("function: 0x{:08x}", f.id),
        Value::Native(f) => format!("function: 0x{:08x}", Rc::as_ptr(f) as *const u8 as usize),
        Value::Builtin(f) => format!("function: 0x{:08x}", Rc::as_ptr(f) as *const u8 as usize),
        Value::Buffer(b) => format!("buffer: 0x{:08x}", Rc::as_ptr(b) as *const u8 as usize),
        Value::UserData(u) => match &u.kind {
            UserDataKind::Instance(i) => format!("{}", i.borrow().name),
            UserDataKind::EnumItem { enum_name, item, .. } => format!("Enum.{enum_name}.{item}"),
            UserDataKind::Vector3(x, y, z) => format!("{x}, {y}, {z}"),
            UserDataKind::Vector2(x, y) => format!("{x}, {y}"),
            UserDataKind::Color3(r, g, b) => format!("{r}, {g}, {b}"),
            UserDataKind::Upvalue(cell) => format!("userdata: 0x{cell:08x}"),
            _ => format!("{}: 0x{:08x}", u.type_name(), Rc::as_ptr(u) as *const u8 as usize),
        },
        Value::Thread(t) => format!("thread: 0x{:08x}", Rc::as_ptr(t) as *const u8 as usize),
    }
}

/// The text an error object contributes to a diagnostic without invoking a
/// metamethod. `error` and `assert` accept any value; only strings are
/// positioned by the reference, and a number is coerced to text by Luau's
/// error path. A table, function, userdata, buffer or thread keeps its
/// identity and is never rendered here.
pub fn safe_error_text(v: &Value, luau: bool) -> String {
    match v {
        Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
        Value::Int(_) | Value::Num(_) => tostring(v, luau),
        other => other.type_name().to_string(),
    }
}

pub fn describe(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("{:?}", String::from_utf8_lossy(s)),
        other => format!("{other:?}"),
    }
}

pub fn expect_table(v: &Value, fname: &str, arg: usize) -> LuaResult<TableRef> {
    match v {
        Value::Table(t) => Ok(t.clone()),
        other => Err(lua_err(format!("bad argument #{arg} to '{fname}' (table expected, got {})", other.type_name()))),
    }
}

pub fn expect_string(v: &Value, fname: &str, arg: usize) -> LuaResult<Rc<[u8]>> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        Value::Int(_) | Value::Num(_) => Ok(Rc::from(tostring(v, false).into_bytes().into_boxed_slice())),
        other => Err(lua_err(format!("bad argument #{arg} to '{fname}' (string expected, got {})", other.type_name()))),
    }
}

pub fn expect_buffer(v: &Value, fname: &str, arg: usize) -> LuaResult<BufferRef> {
    match v {
        Value::Buffer(b) => Ok(b.clone()),
        other => Err(lua_err(format!(
            "bad argument #{arg} to '{fname}' (buffer expected, got {})",
            other.type_name()
        ))),
    }
}

/// C's `(int64_t)` cast of a double as Luau performs it: truncation toward
/// zero, and the indefinite value for NaN and anything outside the range.
pub fn luau_number_to_int(n: f64) -> i64 {
    // 2^63 is exactly representable; -2^63 is in range, +2^63 is not.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if !n.is_finite() || n >= LIMIT || n < -LIMIT {
        i64::MIN
    } else {
        n.trunc() as i64
    }
}

/// Luau's `luaL_checkinteger`: every number is truncated toward zero, and a
/// string that parses as a number is accepted. The message names the expected
/// type instead of demanding an exact integer representation.
pub fn expect_int_luau(v: &Value, fname: &str, arg: usize) -> LuaResult<i64> {
    match v {
        Value::Int(n) => Ok(*n),
        Value::Num(n) => Ok(luau_number_to_int(*n)),
        Value::Str(s) => match parse_number_bytes(s) {
            Some(n) => Ok(luau_number_to_int(n.as_f64())),
            None => Err(lua_err(format!(
                "invalid argument #{} to '{}' (number expected, got string)",
                arg, fname
            ))),
        },
        other => Err(lua_err(format!(
            "invalid argument #{} to '{}' (number expected, got {})",
            arg,
            fname,
            other.type_name()
        ))),
    }
}

pub fn expect_number(v: &Value, fname: &str, arg: usize) -> LuaResult<f64> {
    v.as_f64().ok_or_else(|| lua_err(format!("bad argument #{arg} to '{fname}' (number expected, got {})", v.type_name())))
}

pub fn expect_int(v: &Value, fname: &str, arg: usize) -> LuaResult<i64> {
    // luaL_checkinteger accepts numeric strings as well as numbers.
    let converted = match v {
        Value::Int(i) => Some(*i),
        Value::Num(n) => Number::Num(*n).as_i64(),
        Value::Str(s) => parse_number_bytes(s).and_then(|n| n.as_i64()),
        _ => None,
    };
    match converted {
        Some(n) => Ok(n),
        None => {
            // Lua's interror: a value that *is* a number (directly or through
            // string coercion) gets the representation message; anything else
            // gets the plain type error.
            let numeric = match v {
                Value::Num(_) => true,
                Value::Str(s) => parse_number_bytes(s).is_some(),
                _ => false,
            };
            if numeric {
                Err(lua_err(format!(
                    "bad argument #{arg} to '{fname}' (number has no integer representation)"
                )))
            } else {
                Err(lua_err(format!(
                    "bad argument #{arg} to '{fname}' (number expected, got {})",
                    v.type_name()
                )))
            }
        }
    }
}

/// Lossy JSON rendering used by reports and API responses.
pub fn value_to_json(v: &Value, depth: usize) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Nil => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::from(*i),
        Value::Num(n) => serde_json::Number::from_f64(*n).map(J::Number).unwrap_or_else(|| J::String(format_number(*n))),
        Value::Str(s) => J::String(String::from_utf8_lossy(s).into_owned()),
        Value::Table(t) => {
            if depth >= 3 {
                return J::String(format!("table: 0x{:08x}", Rc::as_ptr(t) as *const u8 as usize));
            }
            let mut map = serde_json::Map::new();
            for (k, val) in t.borrow().entries().into_iter().take(512) {
                let key = match &k {
                    Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
                    other => tostring(other, false),
                };
                map.insert(key, value_to_json(&val, depth + 1));
            }
            if t.borrow().metatable.is_some() {
                map.insert("__metatable".into(), J::Bool(true));
            }
            J::Object(map)
        }
        Value::Function(f) => J::String(format!("function#{}", f.id)),
        Value::Native(f) => J::String(format!("function:{}", f.name)),
        Value::Builtin(f) => J::String(format!("function:{}", f.name)),
        Value::Buffer(b) => J::String(format!("buffer: 0x{:08x}", Rc::as_ptr(b) as *const u8 as usize)),
        Value::Thread(_) => J::String("thread".into()),
        Value::UserData(u) => match &u.kind {
            UserDataKind::Instance(i) => {
                let inst = i.borrow();
                let mut map = serde_json::Map::new();
                map.insert("class".into(), J::String(inst.class.clone()));
                map.insert("name".into(), J::String(inst.name.clone()));
                map.insert("children".into(), J::from(inst.children.len() as i64));
                J::Object(map)
            }
            UserDataKind::Vector3(x, y, z) => J::String(format!("Vector3({x}, {y}, {z})")),
            UserDataKind::Vector2(x, y) => J::String(format!("Vector2({x}, {y})")),
            UserDataKind::Color3(r, g, b) => J::String(format!("Color3({r}, {g}, {b})")),
            UserDataKind::EnumItem { enum_name, item, .. } => J::String(format!("Enum.{enum_name}.{item}")),
            other => J::String(format!("{other:?}")),
        },
    }
}



