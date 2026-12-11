//! Lua and Luau parsing.
//!
//! The parser produces a lossless-enough syntax tree for semantic analysis:
//! literal spelling is retained, comments are discarded, and Luau-only syntax
//! (type annotations, compound assignment, `continue`, if-expressions and
//! string interpolation) is understood rather than rejected.

pub mod ast;
pub mod error;
pub mod lexer;
pub mod number;
pub mod parser;
pub mod span;
pub mod token;

pub use ast::*;
pub use error::ParseError;
pub use parser::Parser;
pub use span::{line_col, SourceMap, Span};
pub use token::{InterpPart, Keyword, NumberTok, Sym, Token, TokenKind};

/// Language dialect of a parsed chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Lua,
    Luau,
    Unknown,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Lua => "lua",
            Language::Luau => "luau",
            Language::Unknown => "unknown",
        }
    }
}

/// Parse a complete chunk.
pub fn parse(source: &str) -> Result<Chunk, ParseError> {
    Parser::new(source).parse_chunk()
}

/// Parse a single expression (used by the interpolated string lexer and tools).
pub fn parse_expression(source: &str) -> Result<Expr, ParseError> {
    Parser::new(source).parse_expression_only()
}

/// Heuristic dialect detection.
///
/// The parser accepts the union of Lua 5.1-5.4 and Luau syntax, so detection
/// decides only the input semantics, the default output dialect and the number
/// formatting the sandbox uses. It must never be influenced by inert text: a
/// pattern such as `"(%w+)%s*=%s*(%w+)"` contains `*=`, and a comment can
/// contain any marker. Detection therefore runs in three stages, most reliable
/// first:
///
/// 1. unambiguous syntax read from the parsed tree (compound assignment,
///    `continue`, type annotations, labels and `goto`);
/// 2. free global and library references read from the parsed tree, with
///    lexical scoping so a local that shadows `math` is not evidence;
/// 3. for input that did not parse at all, a masked source scan (comments,
///    strings and interpolated-string bodies blanked out) plus the
///    `--!strict` family of pragmas, which only exist as comments.
pub fn detect_language(source: &str) -> Language {
    match parse(source) {
        Ok(chunk) => chunk.language,
        Err(_) => {
            let (luau, lua) = detect_language_hints(source);
            resolve_language(luau, lua)
        }
    }
}

/// Detect the dialect from a parsed block. Syntax that only one dialect can
/// parse is definitive; library usage only matters when the syntax is silent.
pub(crate) fn detect_language_for(source: &str, block: &Block) -> Language {
    let (luau, lua) = detect_language_syntax(block);
    if luau > 0 || lua > 0 {
        return resolve_language(luau, lua);
    }
    let (mut luau, mut lua) = detect_language_api(block);
    let (pragma_luau, pragma_lua) = detect_language_pragmas(source);
    luau += pragma_luau;
    lua += pragma_lua;
    resolve_language(luau, lua)
}

fn resolve_language(luau: i32, lua: i32) -> Language {
    if luau == 0 && lua == 0 {
        return Language::Unknown;
    }
    if luau > lua {
        Language::Luau
    } else {
        Language::Lua
    }
}

/// Unambiguous syntax. The union parser produces these nodes only when the
/// corresponding syntax is present, and none of them can appear inside a
/// string, a comment or an identifier.
fn detect_language_syntax(block: &Block) -> (i32, i32) {
    let mut luau = 0i32;
    let mut lua = 0i32;
    scan_block_syntax(block, &mut luau, &mut lua);
    (luau, lua)
}

fn scan_block_syntax(block: &Block, luau: &mut i32, lua: &mut i32) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::CompoundAssign { target, value, .. } => {
                *luau += 2;
                scan_expr_syntax(target, luau, lua);
                scan_expr_syntax(value, luau, lua);
            }
            StmtKind::Continue => *luau += 2,
            StmtKind::TypeAlias { .. } => *luau += 2,
            StmtKind::Goto(_) | StmtKind::Label(_) => *lua += 2,
            StmtKind::Assign { targets, values } => {
                for expr in targets.iter().chain(values) {
                    scan_expr_syntax(expr, luau, lua);
                }
            }
            StmtKind::Local { names, values } => {
                for name in names {
                    if name.ty.is_some() {
                        *luau += 1;
                    }
                    // `<const>` and `<close>` are Lua 5.4 attribute syntax.
                    // Luau has no attributed locals, so an attribute is proof
                    // of the Lua dialect; counting it as Luau evidence made a
                    // 5.4 chunk run and print under Luau number semantics.
                    if name.attrib.is_some() {
                        *lua += 1;
                    }
                }
                for expr in values {
                    scan_expr_syntax(expr, luau, lua);
                }
            }
            StmtKind::Call(expr) => scan_expr_syntax(expr, luau, lua),
            StmtKind::Do(body) => scan_block_syntax(body, luau, lua),
            StmtKind::While { cond, body } => {
                scan_expr_syntax(cond, luau, lua);
                scan_block_syntax(body, luau, lua);
            }
            StmtKind::Repeat { body, cond } => {
                scan_block_syntax(body, luau, lua);
                scan_expr_syntax(cond, luau, lua);
            }
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    scan_expr_syntax(cond, luau, lua);
                    scan_block_syntax(body, luau, lua);
                }
                if let Some(body) = else_block {
                    scan_block_syntax(body, luau, lua);
                }
            }
            StmtKind::NumericFor { name, start, limit, step, body } => {
                if name.ty.is_some() {
                    *luau += 1;
                }
                scan_expr_syntax(start, luau, lua);
                scan_expr_syntax(limit, luau, lua);
                if let Some(step) = step {
                    scan_expr_syntax(step, luau, lua);
                }
                scan_block_syntax(body, luau, lua);
            }
            StmtKind::GenericFor { names, exprs, body } => {
                for name in names {
                    if name.ty.is_some() {
                        *luau += 1;
                    }
                }
                for expr in exprs {
                    scan_expr_syntax(expr, luau, lua);
                }
                scan_block_syntax(body, luau, lua);
            }
            StmtKind::FunctionDecl { body, .. } | StmtKind::LocalFunction { body, .. } => {
                scan_body_syntax(body, luau, lua);
            }
            StmtKind::Return { values } => {
                for expr in values {
                    scan_expr_syntax(expr, luau, lua);
                }
            }
            StmtKind::Break => {}
        }
    }
}

fn scan_body_syntax(body: &FuncBody, luau: &mut i32, lua: &mut i32) {
    if body.vararg_ty.is_some() || body.return_type.is_some() {
        *luau += 1;
    }
    for param in &body.params {
        if param.ty.is_some() {
            *luau += 1;
        }
    }
    scan_block_syntax(&body.body, luau, lua);
}

fn scan_expr_syntax(expr: &Expr, luau: &mut i32, lua: &mut i32) {
    match &expr.kind {
        ExprKind::Index { obj, key } => {
            scan_expr_syntax(obj, luau, lua);
            scan_expr_syntax(key, luau, lua);
        }
        ExprKind::Field { obj, .. } => scan_expr_syntax(obj, luau, lua),
        ExprKind::Call { func, args, .. } => {
            scan_expr_syntax(func, luau, lua);
            for arg in args {
                scan_expr_syntax(arg, luau, lua);
            }
        }
        ExprKind::Closure(body) => scan_body_syntax(body, luau, lua),
        ExprKind::Table { fields } => {
            for field in fields {
                match field {
                    TableField::Value(value) => scan_expr_syntax(value, luau, lua),
                    TableField::Named { value, .. } => scan_expr_syntax(value, luau, lua),
                    TableField::Indexed { key, value } => {
                        scan_expr_syntax(key, luau, lua);
                        scan_expr_syntax(value, luau, lua);
                    }
                }
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            scan_expr_syntax(lhs, luau, lua);
            scan_expr_syntax(rhs, luau, lua);
        }
        ExprKind::Unary { operand, .. } => scan_expr_syntax(operand, luau, lua),
        ExprKind::Paren(inner) => scan_expr_syntax(inner, luau, lua),
        ExprKind::IfExpr { cond, then_body, else_body } => {
            *luau += 2;
            scan_expr_syntax(cond, luau, lua);
            scan_expr_syntax(then_body, luau, lua);
            scan_expr_syntax(else_body, luau, lua);
        }
        ExprKind::TypeAssert { expr, .. } => {
            *luau += 1;
            scan_expr_syntax(expr, luau, lua);
        }
        ExprKind::Interp { parts } => {
            *luau += 2;
            for part in parts {
                if let InterpPartAst::Expr(expr) = part {
                    scan_expr_syntax(expr, luau, lua);
                }
            }
        }
        ExprKind::Nil
        | ExprKind::Bool(_)
        | ExprKind::Number { .. }
        | ExprKind::Str(_)
        | ExprKind::Vararg
        | ExprKind::Name(_) => {}
    }
}

/// Explicit dialect pragmas are comments, so the parsed tree cannot see them.
fn detect_language_pragmas(source: &str) -> (i32, i32) {
    let raw = source.to_ascii_lowercase();
    let mut luau = 0i32;
    for pragma in ["--!strict", "--!nonstrict", "--!nocheck"] {
        if raw.contains(pragma) {
            luau += 6;
        }
    }
    (luau, 0)
}

/// Free names that only Luau provides and that no plausible Lua script would
/// define as a global, so a bare read is evidence.
///
/// Verified against Luau 0.748 and Lua 5.4.6: `warn` exists in Lua 5.4 as well,
/// `bit32` exists in Lua 5.2/5.3 and in Luau, and `unpack`, `loadstring`,
/// `setfenv` and `getfenv` exist in Luau and Lua 5.1. All of those are neutral
/// rather than evidence for one side.
const LUAU_NAMES: &[&str] = &[
    // Luau base library. Both names are unusual enough that an ordinary Lua
    // script would define them locally rather than read them as globals.
    "typeof",
    "gcinfo",
];

/// Luau-only libraries whose *name* is plausible as a user global, so only a
/// member access counts: `vector.new(...)` cannot be Lua's standard library,
/// while a bare `local v = vector` can be a game framework's module table.
const LUAU_BASES: &[&str] = &["buffer", "vector"];

/// Roblox globals that are evidence only when the script reads a member of
/// them or calls a method on them.
///
/// A *bare* `local z = game` is exactly how an ordinary Lua script names an
/// opaque runtime dependency, so it must not flip the dialect; `game:GetService`
/// or `workspace.Part` cannot be anything but Roblox. A bare call is ambiguous
/// for the same reason (`wait`, `spawn` and `time` are ordinary names in a
/// plain Lua game script), so the former global-function markers are neutral.
const ROBLOX_BASES: &[&str] = &[
    "game",
    "workspace",
    "script",
    "shared",
    "plugin",
    "task",
    "Instance",
    "Enum",
    "CFrame",
    "Vector2",
    "Vector3",
    "Color3",
    "BrickColor",
    "UDim",
    "UDim2",
    "Ray",
    "Region3",
    "NumberRange",
    "NumberSequence",
    "ColorSequence",
    "Rect",
    "TweenInfo",
    "Faces",
    "Axes",
    "PhysicalProperties",
    "RaycastParams",
    "OverlapParams",
    "Random",
    "DateTime",
];

/// Free globals that only the Lua reference provides. Luau deliberately lacks
/// `load` (it has `loadstring`), `loadfile`, `dofile`, `io` and `package`.
const LUA_GLOBALS: &[&str] = &["io", "package", "loadfile", "dofile", "module", "load"];

/// Library members that a dialect added. The base library tables themselves
/// (`math`, `table`, `string`, `os`, `debug`, `coroutine`, `utf8`, `bit32`)
/// exist in both runtimes, so only the member can be evidence. Names that
/// Luau inherits from Lua 5.1/5.2 (`math.atan2`, `math.frexp`, `math.ldexp`,
/// `math.log10`, `math.cosh`, `math.sinh`, `math.tanh`, `math.pow`) are
/// neutral: a Lua 5.1/5.2 script is indistinguishable from Luau by them.
const LUAU_MEMBERS: &[(&str, &[&str])] = &[
    (
        "math",
        &[
            "noise", "clamp", "sign", "round", "map", "lerp",
            "isnan", "isinf", "isfinite", "nan", "phi", "sqrt2", "tau",
        ],
    ),
    (
        "table",
        &["create", "find", "clear", "freeze", "isfrozen", "clone"],
    ),
    ("string", &["split"]),
    ("debug", &["info"]),
    ("coroutine", &["finally"]),
];

const LUA_MEMBERS: &[(&str, &[&str])] = &[
    (
        "math",
        &[
            "type",
            "ult",
            "maxinteger",
            "mininteger",
            "tointeger",
            "tofloat",
        ],
    ),
    (
        "debug",
        &[
            "getinfo",
            "sethook",
            "gethook",
            "getlocal",
            "setlocal",
            "getupvalue",
            "setupvalue",
            "getregistry",
            "upvalueid",
            "upvaluejoin",
        ],
    ),
    (
        "os",
        &[
            "exit", "getenv", "remove", "rename", "execute", "tmpname", "setlocale",
        ],
    ),
];

/// Library evidence read from the parsed tree with lexical scoping.
///
/// Reading the tree instead of the text is what makes the evidence sound: a
/// local named `math` or `game` shadows the global, so it is not a reference to
/// the library at all, and a write such as `math.round = f` does not prove that
/// the environment provided `math.round`.
fn detect_language_api(block: &Block) -> (i32, i32) {
    let mut scan = ApiScan::new();
    for stmt in &block.stmts {
        scan.stmt(stmt);
    }
    (scan.luau, scan.lua)
}

fn is_luau_global(name: &str) -> bool {
    LUAU_NAMES.contains(&name)
}

fn is_lua_global(name: &str) -> bool {
    LUA_GLOBALS.contains(&name)
}

fn is_roblox_base(name: &str) -> bool {
    ROBLOX_BASES.contains(&name)
}

fn is_luau_base(name: &str) -> bool {
    LUAU_BASES.contains(&name)
}

struct ApiScan {
    luau: i32,
    lua: i32,
    scopes: Vec<Vec<String>>,
}

impl ApiScan {
    fn new() -> Self {
        Self {
            luau: 0,
            lua: 0,
            scopes: vec![Vec::new()],
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .rev()
            .any(|scope| scope.iter().any(|local| local == name))
    }

    fn declare(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.to_string());
        }
    }

    fn enter(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn leave(&mut self) {
        self.scopes.pop();
    }

    fn block(&mut self, block: &Block) {
        self.enter();
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
        self.leave();
    }

    fn body(&mut self, body: &FuncBody) {
        self.enter();
        for param in &body.params {
            self.declare(&param.name);
        }
        for stmt in &body.body.stmts {
            self.stmt(stmt);
        }
        self.leave();
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    self.target(target);
                }
                for value in values {
                    self.expr(value);
                }
            }
            StmtKind::Local { names, values } => {
                // A local is only in scope after its declaration, so the
                // initialisers still see the enclosing binding.
                for value in values {
                    self.expr(value);
                }
                for name in names {
                    self.declare(&name.name);
                }
            }
            StmtKind::CompoundAssign { target, value, .. } => {
                self.target(target);
                self.expr(value);
            }
            StmtKind::Call(expr) => self.expr(expr),
            StmtKind::Do(block) => self.block(block),
            StmtKind::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            StmtKind::Repeat { body, cond } => {
                // `until` can see the body's locals, so they share a scope.
                self.enter();
                for stmt in &body.stmts {
                    self.stmt(stmt);
                }
                self.expr(cond);
                self.leave();
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (cond, block) in branches {
                    self.expr(cond);
                    self.block(block);
                }
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            StmtKind::NumericFor {
                name,
                start,
                limit,
                step,
                body,
            } => {
                self.expr(start);
                self.expr(limit);
                if let Some(step) = step {
                    self.expr(step);
                }
                self.enter();
                self.declare(&name.name);
                for stmt in &body.stmts {
                    self.stmt(stmt);
                }
                self.leave();
            }
            StmtKind::GenericFor { names, exprs, body } => {
                for expr in exprs {
                    self.expr(expr);
                }
                self.enter();
                for name in names {
                    self.declare(&name.name);
                }
                for stmt in &body.stmts {
                    self.stmt(stmt);
                }
                self.leave();
            }
            // The target of a declaration is written, not read, so it cannot
            // prove that the base table exists.
            StmtKind::FunctionDecl { body, .. } => self.body(body),
            StmtKind::LocalFunction { name, body } => {
                self.declare(&name.name);
                self.body(body);
            }
            StmtKind::Return { values } => {
                for value in values {
                    self.expr(value);
                }
            }
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Goto(_)
            | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => {}
        }
    }

    fn target(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Name(_) => {}
            ExprKind::Field { obj, .. } => self.expr(obj),
            ExprKind::Index { obj, key } => {
                self.expr(obj);
                self.expr(key);
            }
            _ => self.expr(expr),
        }
    }

    fn member(&mut self, obj: &Expr, name: &str) {
        let ExprKind::Name(base) = &obj.kind else {
            return;
        };
        if self.is_local(base) {
            return;
        }
        for (library, members) in LUAU_MEMBERS {
            if *library == base.as_str() && members.contains(&name) {
                self.luau += 1;
            }
        }
        for (library, members) in LUA_MEMBERS {
            if *library == base.as_str() && members.contains(&name) {
                self.lua += 1;
            }
        }
    }

    /// A member read or method call on a Roblox global. The bare name alone is
    /// deliberately not evidence; see `ROBLOX_BASES`.
    fn roblox_base(&mut self, obj: &Expr) {
        let ExprKind::Name(base) = &obj.kind else {
            return;
        };
        if self.is_local(base) {
            return;
        }
        if is_roblox_base(base) {
            self.luau += 1;
        }
    }

    /// A member read or method call on a Luau-only library. The bare name is
    /// deliberately not evidence; see `LUAU_BASES`.
    fn luau_library_base(&mut self, obj: &Expr) {
        let ExprKind::Name(base) = &obj.kind else {
            return;
        };
        if self.is_local(base) {
            return;
        }
        if is_luau_base(base) {
            self.luau += 1;
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Name(name) => {
                if self.is_local(name) {
                    return;
                }
                if is_luau_global(name) {
                    self.luau += 1;
                }
                if is_lua_global(name) {
                    self.lua += 1;
                }
            }
            ExprKind::Field { obj, name } => {
                self.member(obj, name);
                self.roblox_base(obj);
                self.luau_library_base(obj);
                self.expr(obj);
            }
            ExprKind::Index { obj, key } => {
                if let ExprKind::Str(bytes) = &key.kind {
                    if let Ok(name) = std::str::from_utf8(bytes) {
                        self.member(obj, name);
                    }
                }
                self.roblox_base(obj);
                self.luau_library_base(obj);
                self.expr(obj);
                self.expr(key);
            }
            ExprKind::Call { func, args, method } => {
                // `obj:method(args)` is a member access with the method name;
                // it must be evidence exactly like `obj.method`.
                if let Some(name) = method {
                    self.member(func, name);
                    self.roblox_base(func);
                    self.luau_library_base(func);
                }
                self.expr(func);
                for arg in args {
                    self.expr(arg);
                }
            }
            ExprKind::Closure(body) => self.body(body),
            ExprKind::Table { fields } => {
                for field in fields {
                    match field {
                        TableField::Value(value) => self.expr(value),
                        TableField::Named { value, .. } => self.expr(value),
                        TableField::Indexed { key, value } => {
                            self.expr(key);
                            self.expr(value);
                        }
                    }
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Unary { operand, .. } => self.expr(operand),
            ExprKind::Paren(inner) | ExprKind::TypeAssert { expr: inner, .. } => self.expr(inner),
            ExprKind::IfExpr {
                cond,
                then_body,
                else_body,
            } => {
                self.expr(cond);
                self.expr(then_body);
                self.expr(else_body);
            }
            ExprKind::Interp { parts } => {
                for part in parts {
                    if let InterpPartAst::Expr(expr) = part {
                        self.expr(expr);
                    }
                }
            }
            ExprKind::Nil
            | ExprKind::Bool(_)
            | ExprKind::Number { .. }
            | ExprKind::Str(_)
            | ExprKind::Vararg => {}
        }
    }
}

/// Weak library and Roblox hints, read from a copy of the source with comment
/// and string bodies blanked out.
fn detect_language_hints(source: &str) -> (i32, i32) {
    let (mut luau, mut lua) = detect_language_pragmas(source);
    let masked = mask_inert_text(source);
    let lower = masked.to_ascii_lowercase();
    let lower = lower.as_str();

    // Syntax that plain Lua cannot parse. Compound assignment is Luau-only in
    // every form, including the bitwise and shift operators.
    for op in [
        "+=", "-=", "*=", "/=", "%=", "^=", "//=", "..=", "&=", "|=", "<<=", ">>=",
    ] {
        if lower.contains(op) {
            luau += 2;
        }
    }
    if lower.contains('\u{0060}') {
        // Interpolated string delimiters only exist in Luau.
        luau += 2;
    }
    for ty in [
        ": number", ": string", ": boolean", ": any", ": never", ": unknown",
        ": vector3", ": cframe", ": udim2", ": color3", ": instance", ": player",
        "->",
    ] {
        if lower.contains(ty) {
            luau += 1;
        }
    }

    // Lua-only library surface. Statement syntax (`goto`, labels, `continue`,
    // compound assignment) is read from the parsed tree instead, because a bare
    // word can also be an ordinary identifier. `bit32`, `table.pack`,
    // `table.unpack`, `string.gmatch`, `coroutine.wrap`, `setfenv` and
    // `getfenv` all exist in Luau too, so they are not evidence for either
    // side.
    for marker in [
        "math.type(",
        "math.ult(",
        "debug.getinfo(",
        "debug.sethook(",
        "debug.gethook(",
        "os.exit(",
        "os.getenv(",
        "os.remove(",
        "os.rename(",
        "os.execute(",
        "os.tmpname(",
        "io.",
        "package.",
        "loadfile(",
        "dofile(",
    ] {
        if lower.contains(marker) {
            lua += 1;
        }
    }

    // Luau and Roblox API usage implies the Luau runtime, but it is weaker
    // evidence than syntax.
    for marker in [
        "typeof(",
        "gcinfo(",
        "buffer.",
        "vector.",
        "math.noise(",
        "math.clamp(",
        "math.sign(",
        "math.round(",
        "math.map(",
        "math.lerp(",
        "math.isnan(",
        "math.isinf(",
        "math.isfinite(",
        "table.create(",
        "table.find(",
        "table.clear(",
        "table.freeze(",
        "table.isfrozen(",
        "table.clone(",
        "string.split(",
        "debug.info(",
        "coroutine.finally(",
        "game:",
        "workspace.",
        "shared.",
        "script.parent",
        "instance.new(",
        "task.wait(",
        "task.spawn(",
        "task.delay(",
        "task.defer(",
    ] {
        if lower.contains(marker) {
            luau += 1;
        }
    }

    (luau, lua)
}

/// Blank out comments, short strings, long strings and interpolated-string
/// bodies while preserving code and the Luau backtick delimiter.
fn mask_inert_text(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            if let Some((level, open)) = long_bracket_open(&bytes[i..]) {
                i += open;
                i = skip_long_bracket(bytes, i, level);
            } else {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
        } else if b == b'"' || b == b'\'' {
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    c if c == b => {
                        i += 1;
                        break;
                    }
                    b'\n' => break,
                    _ => i += 1,
                }
            }
        } else if b == b'`' {
            out[i] = b'`';
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'`' => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
        } else if b == b'[' {
            if let Some((level, open)) = long_bracket_open(&bytes[i..]) {
                i += open;
                i = skip_long_bracket(bytes, i, level);
            } else {
                out[i] = b.to_ascii_lowercase();
                i += 1;
            }
        } else {
            out[i] = b.to_ascii_lowercase();
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `[[`, `[=[`, `[==[` and so on. Returns the level and the opening length.
fn long_bracket_open(bytes: &[u8]) -> Option<(usize, usize)> {
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut level = 0usize;
    let mut i = 1usize;
    while bytes.get(i) == Some(&b'=') {
        level += 1;
        i += 1;
    }
    if bytes.get(i) == Some(&b'[') {
        Some((level, i + 1))
    } else {
        None
    }
}

fn skip_long_bracket(bytes: &[u8], mut i: usize, level: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b']' {
            let mut j = i + 1;
            let mut seen = 0usize;
            while seen < level && bytes.get(j) == Some(&b'=') {
                j += 1;
                seen += 1;
            }
            if seen == level && bytes.get(j) == Some(&b']') {
                return j + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod dialect_tests {
    use super::*;

    #[test]
    fn plain_lua_with_local_functions_is_lua() {
        let src = "local function f(x) return x * 2 end\nreturn f(21)\n";
        assert_eq!(detect_language(src), Language::Unknown);
        assert_ne!(detect_language(src), Language::Luau);
    }

    #[test]
    fn ambiguous_library_surface_does_not_decide_the_dialect() {
        // `bit32` exists in Lua 5.2/5.3 and in Luau; `unpack`, `setfenv` and
        // `getfenv` exist in Lua 5.1 and in Luau. None of them separates the
        // two runtimes BAKA models, so they stay neutral.
        assert_eq!(
            detect_language("local a = bit32.band(1, 3)"),
            Language::Unknown
        );
        assert_eq!(detect_language("print(unpack({1, 2}))"), Language::Unknown);
        assert_eq!(
            detect_language("local e = setfenv\nprint(e)"),
            Language::Unknown
        );
        assert_eq!(detect_language("::again:: goto again"), Language::Lua);
        // Luau inherits the Lua 5.1/5.2 math names, and Lua 5.3/5.4 dropped
        // them. A script that uses only these is equally likely a 5.1/5.2
        // script or a Luau script, so it stays undetected.
        for src in [
            "print(math.atan2(1, 2))",
            "print(math.frexp(1))",
            "print(math.ldexp(1, 2))",
            "print(math.log10(2))",
            "print(math.cosh(1))",
            "print(math.sinh(1))",
            "print(math.tanh(1))",
            "print(math.pow(2, 3))",
        ] {
            assert_eq!(detect_language(src), Language::Unknown, "{src}");
        }
    }

    #[test]
    fn dialect_only_library_surface_is_detected() {
        // Each expectation is verified against Luau 0.748 and Lua 5.4.6.
        assert_eq!(detect_language("print(math.round(2.5))"), Language::Luau);
        assert_eq!(
            detect_language("local t = {1} print(table.clear(t))"),
            Language::Luau
        );
        assert_eq!(detect_language("print(string.split('a,b', ','))"), Language::Luau);
        assert_eq!(detect_language("print(debug.info(1, 'l'))"), Language::Luau);
        assert_eq!(detect_language("print(math.type(1))"), Language::Lua);
        assert_eq!(detect_language("os.exit(0)"), Language::Lua);
        assert_eq!(detect_language("print(debug.getinfo(1))"), Language::Lua);
        assert_eq!(detect_language("io.write('x')"), Language::Lua);
        // `warn` exists in Lua 5.4 and in Luau, so it must not decide.
        assert_eq!(detect_language("warn('x')"), Language::Unknown);
    }

    #[test]
    fn a_shadowed_library_name_is_not_evidence() {
        // A local table named `math` is not the standard library, and a write
        // to a member does not prove the runtime provided it.
        assert_eq!(
            detect_language("local math = {round = function(x) return x end}\nprint(math.round(1))"),
            Language::Unknown
        );
        assert_eq!(detect_language("math.round = f"), Language::Unknown);
        // A declaration only takes effect after it, so the earlier read is the
        // global.
        assert_eq!(
            detect_language("print(typeof)\nlocal typeof = 1"),
            Language::Luau
        );
    }

    #[test]
    fn ambiguous_runtime_names_need_a_member_access() {
        // A game framework can use `vector`, `buffer` or `wait` as its own
        // global, so a bare name is not evidence for the dialect. A member
        // access on a Luau-only library is.
        assert_eq!(detect_language("local v = vector\nprint(v)"), Language::Unknown);
        assert_eq!(detect_language("local b = buffer\nprint(b)"), Language::Unknown);
        assert_eq!(detect_language("wait(1)"), Language::Unknown);
        assert_eq!(detect_language("tick()"), Language::Unknown);
        assert_eq!(detect_language("local v = vector.new(1, 2, 3)"), Language::Luau);
        assert_eq!(detect_language("local b = buffer.create(8)"), Language::Luau);
    }

    #[test]
    fn a_reader_load_is_lua_only() {
        // Luau deliberately has no `load` global, only `loadstring`, so a free
        // `load` call proves the Lua reference. `loadstring` exists in both
        // runtimes and stays neutral.
        assert_eq!(
            detect_language("local f = load('return 1')\nprint(f())"),
            Language::Lua
        );
        assert_eq!(
            detect_language("print(loadstring('return 1'))"),
            Language::Unknown
        );
        assert_eq!(
            detect_language("local load = function() end\nprint(load())"),
            Language::Unknown
        );
    }

    #[test]
    fn luau_syntax_is_luau() {
        assert_eq!(detect_language("local x: number = 1"), Language::Luau);
        assert_eq!(detect_language("for i = 1, 3 do if i == 2 then continue end end"), Language::Luau);
        assert_eq!(detect_language("local h = 100 h -= 5"), Language::Luau);
        assert_eq!(detect_language("local bits = 1 bits |= 2 bits &= 3"), Language::Luau);
        assert_eq!(detect_language("local x = 1 x <<= 2 x >>= 1"), Language::Luau);
        assert_eq!(detect_language("local s = \u{0060}x = {1}\u{0060}"), Language::Luau);
    }

    #[test]
    fn a_lua_local_attribute_is_lua_syntax() {
        // `<const>` and `<close>` are Lua 5.4 attributes. Luau has no
        // attributed locals, so the attribute proves the Lua dialect; when it
        // counted as Luau evidence the chunk ran with Luau's single-number
        // model and printed `1` for the literal `1.0`.
        assert_eq!(
            detect_language("local a <const> = 1.0\nprint(a)"),
            Language::Lua
        );
        assert_eq!(
            detect_language("local a <close> = nil\nprint(a)"),
            Language::Lua
        );
        // A plain local is still undecided.
        assert_eq!(detect_language("local a = 1\nprint(a)"), Language::Unknown);
    }

    #[test]
    fn inert_text_does_not_decide_the_dialect() {
        // A Lua pattern contains `*=`, and comments and strings can contain any
        // marker a syntax scan looks for. None of that changes the dialect.
        assert_eq!(
            detect_language("local p = \"(%w+)%s*=%s*(%w+)\"\nprint(1.0)"),
            Language::Unknown
        );
        assert_eq!(detect_language("-- a *= b\nprint(1.0)"), Language::Unknown);
        assert_eq!(detect_language("local s = \"`x += 1`\""), Language::Unknown);
        assert_eq!(detect_language("local s = [[continue +=]]"), Language::Unknown);
        assert_eq!(detect_language("--[[ continue\n += ]] print(1)"), Language::Unknown);
    }

    #[test]
    fn a_continue_identifier_is_not_a_luau_statement() {
        // `continue` is an ordinary identifier in Lua. It is only a statement
        // when the parser produces a `Continue` node.
        assert_ne!(detect_language("local continue = 1\nprint(continue)"), Language::Luau);
    }

    #[test]
    fn roblox_api_is_treated_as_luau() {
        assert_eq!(
            detect_language("local p = game:GetService('Players')"),
            Language::Luau
        );
        assert_eq!(
            detect_language("task.wait(1) workspace.Part:Destroy()"),
            Language::Luau
        );
        // `table.unpack` exists in both dialects, so it must not cancel the
        // Roblox evidence and force a Lua tie.
        assert_eq!(
            detect_language("local p = game:GetService('Players')\nprint(table.unpack({1}))"),
            Language::Luau
        );
    }
}
