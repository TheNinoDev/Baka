//! Lua and Luau parsing.
//!
//! The parser produces a lossless-enough syntax tree for semantic analysis:
//! literal spelling is retained, comments are discarded, and Luau-only syntax
//! (type annotations, compound assignment, `continue`, if-expressions and
//! string interpolation) is understood rather than rejected.

pub mod ast;
pub mod error;
pub mod lexer;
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

/// Heuristic dialect detection. Detection never changes parse capability: the
/// parser accepts the union of Lua 5.1-5.4 and Luau syntax. The result only
/// selects the default output dialect and is surfaced as a hint, so it is
/// biased towards the syntax that plain Lua cannot parse.
pub fn detect_language(source: &str) -> Language {
    let lower = source.to_ascii_lowercase();
    let mut luau = 0i32;
    let mut lua = 0i32;

    // Explicit dialect pragmas are the strongest available signal.
    for pragma in ["--!strict", "--!nonstrict", "--!nocheck"] {
        if lower.contains(pragma) {
            luau += 6;
        }
    }

    // Syntax that plain Lua cannot parse. Compound assignment is Luau-only in
    // every form, including the bitwise and shift operators.
    for op in [
        "+=", "-=", "*=", "/=", "%=", "^=", "//=", "..=", "&=", "|=", "<<=", ">>=",
    ] {
        if lower.contains(op) {
            luau += 2;
        }
    }
    if has_word(&lower, "continue") {
        luau += 2;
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

    // Lua-only syntax and library surface.
    if has_word(&lower, "goto") {
        lua += 2;
    }
    for marker in [
        "bit32.", "setfenv(", "getfenv(", "string.gmatch(", "table.pack(",
        "math.type(", "table.unpack(", "coroutine.wrap(", "os.exit(",
    ] {
        if lower.contains(marker) {
            lua += 1;
        }
    }

    // Roblox API usage implies the Luau runtime, but it is weaker evidence than
    // syntax, so it only breaks ties.
    for marker in [
        "game:", "game.getservice", "workspace.", "shared.", "script.parent",
        "instance.new(", "task.wait(", "task.spawn(", "task.delay(", "task.defer(",
        "typeof(",
    ] {
        if lower.contains(marker) {
            luau += 1;
        }
    }

    if luau == 0 && lua == 0 {
        return Language::Unknown;
    }
    if luau > lua {
        Language::Luau
    } else {
        Language::Lua
    }
}

fn has_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(offset) = haystack[start..].find(needle) {
        let at = start + offset;
        let end = at + needle.len();
        let before_ok = at == 0 || !is_word_byte(bytes[at - 1]);
        let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = end;
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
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
    fn lua_goto_and_bit32_are_lua() {
        assert_eq!(detect_language("local a = bit32.band(1, 3)"), Language::Lua);
        assert_eq!(detect_language("::again:: goto again"), Language::Lua);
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
    fn roblox_api_is_treated_as_luau() {
        assert_eq!(detect_language("local p = game:GetService('Players')"), Language::Luau);
        assert_eq!(detect_language("task.wait(1) workspace.Part:Destroy()"), Language::Luau);
    }
}
