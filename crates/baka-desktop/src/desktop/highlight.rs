//! Lua/Luau syntax highlighting as Rune text spans.
//!
//! This is the same classifier the web workspace uses, ported to Rust: it
//! scans the source and tags keywords, strings, numbers, comments, function
//! names, globals and operators. Spans carry UTF-8 byte ranges, which is what
//! Rune's text decorations expect.

use rune::{Color, Span};

fn hex(value: &str) -> Color {
    rune::color::hex(value).unwrap_or(Color::WHITE)
}

const KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while", "continue",
    "type", "export", "typeof",
];

const GLOBALS: &[&str] = &[
    "print",
    "warn",
    "error",
    "assert",
    "pcall",
    "xpcall",
    "select",
    "type",
    "typeof",
    "tostring",
    "tonumber",
    "pairs",
    "ipairs",
    "next",
    "rawget",
    "rawset",
    "rawequal",
    "rawlen",
    "setmetatable",
    "getmetatable",
    "unpack",
    "require",
    "loadstring",
    "load",
    "getfenv",
    "setfenv",
    "collectgarbage",
    "game",
    "workspace",
    "script",
    "shared",
    "tick",
    "task",
    "Instance",
    "Vector3",
    "Vector2",
    "CFrame",
    "Color3",
    "UDim",
    "UDim2",
    "Enum",
    "math",
    "string",
    "table",
    "os",
    "io",
    "coroutine",
    "utf8",
    "bit32",
    "debug",
    "buffer",
    "vector",
];

fn keyword_color() -> Color {
    hex("#ff7a8c")
}
fn string_color() -> Color {
    hex("#a6d8a8")
}
fn number_color() -> Color {
    hex("#efb76c")
}
fn comment_color() -> Color {
    hex("#5a5a68")
}
fn function_color() -> Color {
    hex("#7fb5ff")
}
fn operator_color() -> Color {
    hex("#8a8a97")
}
fn global_color() -> Color {
    hex("#c4a8ff")
}

/// Length of a long-bracket opener at `i` (`[`, `[=`, `[==` ... followed by
/// `[`), including both brackets; 0 when there is none.
fn long_open(bytes: &[u8], i: usize) -> usize {
    if bytes.get(i) != Some(&b'[') {
        return 0;
    }
    let mut j = i + 1;
    while bytes.get(j) == Some(&b'=') {
        j += 1;
    }
    if bytes.get(j) == Some(&b'[') {
        j - i + 1
    } else {
        0
    }
}

/// End byte of a long bracket with `level` equals signs.
fn long_close(bytes: &[u8], from: usize, level: usize) -> Option<usize> {
    let mut j = from;
    while j < bytes.len() {
        if bytes[j] == b']' {
            let mut k = j + 1;
            let mut eq = 0;
            while eq < level && bytes.get(k) == Some(&b'=') {
                k += 1;
                eq += 1;
            }
            if eq == level && bytes.get(k) == Some(&b']') {
                return Some(k + 1);
            }
        }
        j += 1;
    }
    None
}

fn push(out: &mut Vec<Span>, start: usize, end: usize, color: Color, bold: bool, italic: bool) {
    if start >= end {
        return;
    }
    let mut span = Span::new(start, end).color(color);
    if bold {
        span = span.bold();
    }
    if italic {
        span = span.italic();
    }
    out.push(span);
}

/// Highlight `code` for a text element: every byte range gets at most one span
/// and unclassified text keeps the element's own colour.
pub fn spans(code: &str) -> Vec<Span> {
    let bytes = code.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = bytes[i];

        if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let open = long_open(bytes, i + 2);
            let end = if open > 0 {
                let level = open - 2;
                long_close(bytes, i + 2 + open, level).unwrap_or(n)
            } else {
                code[i..].find('\n').map(|off| i + off).unwrap_or(n)
            };
            push(&mut out, i, end, comment_color(), false, true);
            i = end;
            continue;
        }

        if c == b'[' {
            let open = long_open(bytes, i);
            if open > 0 {
                let level = open - 2;
                let end = long_close(bytes, i + open, level).unwrap_or(n);
                push(&mut out, i, end, string_color(), false, false);
                i = end;
                continue;
            }
        }

        if c == b'"' || c == b'\'' {
            let quote = c;
            let mut j = i + 1;
            while j < n {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == quote {
                    j += 1;
                    break;
                }
                if bytes[j] == b'\n' {
                    break;
                }
                j += 1;
            }
            let end = j.min(n);
            push(&mut out, i, end, string_color(), false, false);
            i = end;
            continue;
        }

        if c.is_ascii_digit() || (c == b'.' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()))
        {
            let start = i;
            let mut j = i;
            if c == b'0' && matches!(bytes.get(i + 1), Some(b'x') | Some(b'X')) {
                j += 2;
                while bytes.get(j).is_some_and(|b| b.is_ascii_hexdigit()) {
                    j += 1;
                }
            } else {
                while bytes.get(j).is_some_and(|b| b.is_ascii_digit()) {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'.') {
                    j += 1;
                    while bytes.get(j).is_some_and(|b| b.is_ascii_digit()) {
                        j += 1;
                    }
                }
                if matches!(bytes.get(j), Some(b'e') | Some(b'E')) {
                    let mut k = j + 1;
                    if matches!(bytes.get(k), Some(b'+') | Some(b'-')) {
                        k += 1;
                    }
                    if bytes.get(k).is_some_and(|b| b.is_ascii_digit()) {
                        j = k;
                        while bytes.get(j).is_some_and(|b| b.is_ascii_digit()) {
                            j += 1;
                        }
                    }
                }
            }
            push(&mut out, start, j, number_color(), false, false);
            i = j;
            continue;
        }

        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            let mut j = i;
            while bytes
                .get(j)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                j += 1;
            }
            let word = &code[start..j];
            // The lookahead window is a byte offset; a multi-byte character can
            // start inside it. End on a character boundary so the slice never
            // splits UTF-8, which would panic while the tab is drawn.
            let mut end = (j + 12).min(n);
            while end > j && !code.is_char_boundary(end) {
                end -= 1;
            }
            let rest = &code[j..end];
            if KEYWORDS.contains(&word) {
                push(&mut out, start, j, keyword_color(), true, false);
            } else if rest.trim_start().starts_with('(') {
                push(&mut out, start, j, function_color(), false, false);
            } else if GLOBALS.contains(&word) {
                push(&mut out, start, j, global_color(), false, false);
            }
            i = j;
            continue;
        }

        if b"+-*/%^#=<>~&|".contains(&c) {
            push(&mut out, i, i + 1, operator_color(), false, false);
            i += 1;
            continue;
        }

        // Any other character (including multi-byte text) keeps its default
        // style; advance one whole UTF-8 character.
        let width = code[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += width;
    }
    out
}
