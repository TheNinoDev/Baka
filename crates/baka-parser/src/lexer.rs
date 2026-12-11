use crate::error::ParseError;
use crate::number::lua_hex_float;
use crate::span::Span;
use crate::token::{InterpPart, Keyword, NumberTok, Sym, Token, TokenKind};

pub struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self { src, bytes: src.as_bytes(), pos: 0 }
    }

    pub fn tokenize(mut self) -> Result<Vec<Token>, ParseError> {
        if self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
        }
        if self.bytes.get(self.pos) == Some(&b'#') && self.bytes.get(self.pos + 1) == Some(&b'!') {
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                self.pos += 1;
            }
        }
        let mut tokens = Vec::new();
        loop {
            self.skip_trivia()?;
            let start = self.pos;
            if self.pos >= self.bytes.len() {
                tokens.push(Token::new(TokenKind::Eof, Span::new(start, start)));
                break;
            }
            let b = self.bytes[self.pos];
            if is_ident_start(b) {
                let name = self.read_ident();
                let span = Span::new(start, self.pos);
                let kind = match Keyword::from_str(&name) {
                    Some(k) => TokenKind::Kw(k),
                    None => TokenKind::Name(name),
                };
                tokens.push(Token::new(kind, span));
                continue;
            }
            if b.is_ascii_digit() || (b == b'.' && self.peek(1).is_some_and(|c| c.is_ascii_digit())) {
                let tok = self.read_number()?;
                tokens.push(tok);
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    let value = self.read_short_string(b)?;
                    tokens.push(Token::new(TokenKind::Str(value), Span::new(start, self.pos)));
                }
                b'`' => {
                    let parts = self.read_interp()?;
                    tokens.push(Token::new(TokenKind::Interp(parts), Span::new(start, self.pos)));
                }
                b'[' => {
                    if let Some(level) = self.long_bracket_level(self.pos) {
                        let value = self.read_long_string(level)?;
                        tokens.push(Token::new(TokenKind::Str(value), Span::new(start, self.pos)));
                    } else {
                        self.pos += 1;
                        tokens.push(Token::new(TokenKind::Sym(Sym::LBracket), Span::new(start, self.pos)));
                    }
                }
                _ => {
                    let (sym, len) = self.read_symbol()?;
                    self.pos += len;
                    tokens.push(Token::new(TokenKind::Sym(sym), Span::new(start, self.pos)));
                }
            }
        }
        Ok(tokens)
    }

    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.pos + ahead).copied()
    }

    fn skip_trivia(&mut self) -> Result<(), ParseError> {
        loop {
            match self.peek(0) {
                Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') | Some(0x0B) | Some(0x0C) => {
                    self.pos += 1;
                }
                Some(b'-') if self.peek(1) == Some(b'-') => {
                    self.pos += 2;
                    if self.pos < self.bytes.len() && self.bytes[self.pos] == b'[' {
                        if let Some(level) = self.long_bracket_level(self.pos) {
                            self.skip_long_bracket(level)?;
                            continue;
                        }
                    }
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
            self.pos += 1;
        }
        self.src[start..self.pos].to_string()
    }

    fn read_number(&mut self) -> Result<Token, ParseError> {
        let start = self.pos;
        let mut is_int = true;
        let value: f64;

        if self.peek(0) == Some(b'0') && matches!(self.peek(1), Some(b'x') | Some(b'X')) {
            self.pos += 2;
            // Lua reads a hexadecimal integer as an unsigned 64-bit value and
            // wraps; 0xFFFFFFFFFFFFFFFF is -1, not a float.
            let mut int_acc: u64 = 0;
            let mut digits = 0usize;
            while let Some(c) = self.peek(0) {
                if c == b'_' {
                    self.pos += 1;
                    continue;
                }
                if let Some(d) = hex_digit(c) {
                    int_acc = int_acc.wrapping_mul(16).wrapping_add(d as u64);
                    digits += 1;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let mut is_float = false;
            if self.peek(0) == Some(b'.') && self.peek(1) != Some(b'.') {
                is_float = true;
                self.pos += 1;
                while let Some(c) = self.peek(0) {
                    if c == b'_' {
                        self.pos += 1;
                        continue;
                    }
                    if hex_digit(c).is_some() {
                        digits += 1;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            if matches!(self.peek(0), Some(b'p') | Some(b'P')) {
                is_float = true;
                self.pos += 1;
                if matches!(self.peek(0), Some(b'+') | Some(b'-')) {
                    self.pos += 1;
                }
                let exp_start = self.pos;
                while let Some(c) = self.peek(0) {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == exp_start {
                    return Err(ParseError::new(self.src, Span::new(start, self.pos), "malformed hexadecimal exponent"));
                }
            }
            if digits == 0 {
                return Err(ParseError::new(self.src, Span::new(start, self.pos), "malformed hexadecimal number"));
            }
            let raw = self.src[start..self.pos].to_string();
            let (value, int_value) = if is_float {
                // The lexer accepts `_` digit separators, which Lua's numeral
                // converter does not; strip them before reproducing it.
                let text = &raw[2..];
                let value = if text.contains('_') {
                    lua_hex_float(&text.replace('_', ""))
                } else {
                    lua_hex_float(text)
                };
                let Some(value) = value else {
                    return Err(ParseError::new(self.src, Span::new(start, self.pos), "malformed hexadecimal number"));
                };
                (value, None)
            } else {
                let int_value = int_acc as i64;
                (int_value as f64, Some(int_value))
            };
            return Ok(Token::new(
                TokenKind::Number(NumberTok { raw, value, int_value, is_int: int_value.is_some() }),
                Span::new(start, self.pos),
            ));
        }

        if self.peek(0) == Some(b'0') && matches!(self.peek(1), Some(b'b') | Some(b'B')) {
            self.pos += 2;
            let mut v = 0u64;
            let mut digits = 0;
            while let Some(c) = self.peek(0) {
                if c == b'_' {
                    self.pos += 1;
                    continue;
                }
                if c == b'0' || c == b'1' {
                    v = v.saturating_mul(2).saturating_add((c - b'0') as u64);
                    digits += 1;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if digits == 0 {
                return Err(ParseError::new(self.src, Span::new(start, self.pos), "malformed binary number"));
            }
            let raw = self.src[start..self.pos].to_string();
            return Ok(Token::new(
                TokenKind::Number(NumberTok {
                    raw,
                    value: (v as i64) as f64,
                    int_value: Some(v as i64),
                    is_int: true,
                }),
                Span::new(start, self.pos),
            ));
        }

        let mut has_dot = false;
        let mut has_exp = false;
        while let Some(c) = self.peek(0) {
            if c.is_ascii_digit() || c == b'_' {
                self.pos += 1;
            } else if c == b'.' {
                if self.peek(1) == Some(b'.') || has_exp {
                    break;
                }
                has_dot = true;
                self.pos += 1;
            } else if c == b'e' || c == b'E' {
                has_exp = true;
                self.pos += 1;
                if matches!(self.peek(0), Some(b'+') | Some(b'-')) {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
        let raw = self.src[start..self.pos].to_string();
        if raw.ends_with('e') || raw.ends_with('E') {
            return Err(ParseError::new(self.src, Span::new(start, self.pos), format!("malformed number '{}'", raw)));
        }
        let cleaned: String = raw.chars().filter(|c| *c != '_').collect();
        if !has_dot && !has_exp {
            // Decimal integers stay exact. Lua turns an integer that does not
            // fit into a float, so `parse::<i64>` is the test, not `f64`.
            if let Ok(i) = cleaned.parse::<i64>() {
                value = i as f64;
                return Ok(Token::new(
                    TokenKind::Number(NumberTok { raw, value, int_value: Some(i), is_int: true }),
                    Span::new(start, self.pos),
                ));
            }
            value = cleaned.parse::<f64>().map_err(|_| {
                ParseError::new(self.src, Span::new(start, self.pos), format!("malformed number '{}'", raw))
            })?;
            return Ok(Token::new(
                TokenKind::Number(NumberTok { raw, value, int_value: None, is_int: false }),
                Span::new(start, self.pos),
            ));
        }
        // `1.` and `1.e2` are valid Lua floats; Rust's float parser wants a
        // digit after the point, so normalise the spelling before parsing.
        let mut float_src = cleaned;
        if float_src.contains(".e") || float_src.contains(".E") {
            float_src = float_src.replace(".e", "e").replace(".E", "E");
        }
        if float_src.ends_with('.') {
            float_src.pop();
        }
        value = float_src.parse::<f64>().map_err(|_| {
            ParseError::new(self.src, Span::new(start, self.pos), format!("malformed number '{}'", raw))
        })?;
        is_int = false;
        Ok(Token::new(
            TokenKind::Number(NumberTok { raw, value, int_value: None, is_int }),
            Span::new(start, self.pos),
        ))
    }

    fn read_short_string(&mut self, quote: u8) -> Result<Vec<u8>, ParseError> {
        let start = self.pos;
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(ParseError::new(self.src, Span::new(start, self.pos), "unfinished string"));
            }
            let c = self.bytes[self.pos];
            if c == quote {
                self.pos += 1;
                return Ok(out);
            }
            if c == b'\n' || c == b'\r' {
                return Err(ParseError::new(self.src, Span::new(start, self.pos), "unfinished string (newline in short string)"));
            }
            if c != b'\\' {
                out.push(c);
                self.pos += 1;
                continue;
            }
            self.pos += 1;
            out.extend_from_slice(&self.read_escape_bytes(start)?);
        }
    }

    fn read_escape_bytes(&mut self, string_start: usize) -> Result<Vec<u8>, ParseError> {
        let esc_start = self.pos;
        let Some(e) = self.peek(0) else {
            return Err(ParseError::new(self.src, Span::new(string_start, self.pos), "unfinished escape sequence"));
        };
        match e {
            b'a' => { self.pos += 1; Ok(vec![7]) }
            b'b' => { self.pos += 1; Ok(vec![8]) }
            b'f' => { self.pos += 1; Ok(vec![12]) }
            b'n' => { self.pos += 1; Ok(vec![b'\n']) }
            b'r' => { self.pos += 1; Ok(vec![b'\r']) }
            b't' => { self.pos += 1; Ok(vec![b'\t']) }
            b'v' => { self.pos += 1; Ok(vec![11]) }
            b'\\' => { self.pos += 1; Ok(vec![b'\\']) }
            b'"' => { self.pos += 1; Ok(vec![b'"']) }
            b'\'' => { self.pos += 1; Ok(vec![b'\'']) }
            b'\n' => { self.pos += 1; Ok(vec![b'\n']) }
            b'\r' => {
                self.pos += 1;
                if self.peek(0) == Some(b'\n') {
                    self.pos += 1;
                }
                Ok(vec![b'\n'])
            }
            b'z' => {
                self.pos += 1;
                while let Some(c) = self.peek(0) {
                    if c.is_ascii_whitespace() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(Vec::new())
            }
            b'x' => {
                self.pos += 1;
                let h1 = self.peek(0).and_then(hex_digit);
                let h2 = self.peek(1).and_then(hex_digit);
                match (h1, h2) {
                    (Some(a), Some(b)) => {
                        self.pos += 2;
                        Ok(vec![a * 16 + b])
                    }
                    _ => Err(ParseError::new(self.src, Span::new(esc_start, self.pos), "hexadecimal digit expected")),
                }
            }
            b'u' => {
                self.pos += 1;
                if self.peek(0) != Some(b'{') {
                    return Err(ParseError::new(self.src, Span::new(esc_start, self.pos), "'{' expected after '\\u'"));
                }
                self.pos += 1;
                let mut cp: u32 = 0;
                let mut n = 0;
                while let Some(c) = self.peek(0) {
                    if let Some(d) = (c as char).to_digit(16) {
                        cp = cp.saturating_mul(16).saturating_add(d);
                        n += 1;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.peek(0) != Some(b'}') || n == 0 || cp > 0x10FFFF {
                    return Err(ParseError::new(self.src, Span::new(esc_start, self.pos), "invalid UTF-8 escape"));
                }
                self.pos += 1;
                if let Some(ch) = char::from_u32(cp) {
                    let mut buf = [0u8; 4];
                    Ok(ch.encode_utf8(&mut buf).as_bytes().to_vec())
                } else {
                    Err(ParseError::new(self.src, Span::new(esc_start, self.pos), "invalid UTF-8 codepoint"))
                }
            }
            b'0'..=b'9' => {
                let mut v: u32 = 0;
                let mut n = 0;
                while n < 3 {
                    match self.peek(0) {
                        Some(c @ b'0'..=b'9') => {
                            v = v * 10 + (c - b'0') as u32;
                            n += 1;
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                if v > 255 {
                    return Err(ParseError::new(self.src, Span::new(esc_start, self.pos), "decimal escape too large"));
                }
                Ok(vec![v as u8])
            }
            _ => {
                // Permissive: preserve unknown escapes as the literal character.
                self.pos += 1;
                Ok(vec![e])
            }
        }
    }

    fn long_bracket_level(&self, at: usize) -> Option<usize> {
        if self.bytes.get(at) != Some(&b'[') {
            return None;
        }
        let mut p = at + 1;
        let mut level = 0;
        while self.bytes.get(p) == Some(&b'=') {
            level += 1;
            p += 1;
        }
        if self.bytes.get(p) == Some(&b'[') {
            Some(level)
        } else {
            None
        }
    }

    fn read_long_string(&mut self, level: usize) -> Result<Vec<u8>, ParseError> {
        let start = self.pos;
        self.pos += level + 2;
        let content_start = self.pos;
        let close = self.find_long_close(content_start, level).ok_or_else(|| {
            ParseError::new(self.src, Span::new(start, self.bytes.len()), "unfinished long string")
        })?;
        self.pos = close + level + 2;
        Ok(normalize_long(&self.bytes[content_start..close]))
    }

    fn find_long_close(&self, from: usize, level: usize) -> Option<usize> {
        let mut p = from;
        while p < self.bytes.len() {
            if self.bytes[p] == b']' {
                let mut q = p + 1;
                let mut l = 0;
                while self.bytes.get(q) == Some(&b'=') {
                    l += 1;
                    q += 1;
                }
                if l == level && self.bytes.get(q) == Some(&b']') {
                    return Some(p);
                }
            }
            p += 1;
        }
        None
    }

    fn skip_long_bracket(&mut self, level: usize) -> Result<(), ParseError> {
        let start = self.pos;
        self.pos += level + 2;
        let close = self.find_long_close(self.pos, level).ok_or_else(|| {
            ParseError::new(self.src, Span::new(start, self.bytes.len()), "unfinished long comment")
        })?;
        self.pos = close + level + 2;
        Ok(())
    }

    fn read_interp(&mut self) -> Result<Vec<InterpPart>, ParseError> {
        let start = self.pos;
        self.pos += 1;
        let mut parts = Vec::new();
        let mut literal = Vec::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(ParseError::new(self.src, Span::new(start, self.pos), "unfinished interpolated string"));
            }
            let c = self.bytes[self.pos];
            if c == b'`' {
                self.pos += 1;
                break;
            }
            if c == b'{' {
                // Luau refuses `{{` outright; it is not a way to escape a
                // literal brace. The reference asks for `\{`, and accepting
                // the doubled form parsed the rest as a table constructor and
                // silently rewrote an invalid chunk.
                if self.peek(1) == Some(b'{') {
                    return Err(ParseError::new(
                        self.src,
                        Span::new(self.pos, self.pos + 2),
                        "Double braces are not permitted within interpolated strings; did you mean '\\{'?",
                    ));
                }
                if !literal.is_empty() {
                    parts.push(InterpPart::Str(std::mem::take(&mut literal)));
                }
                let expr_start = self.pos + 1;
                let expr_end = self.scan_interp_expr(expr_start)?;
                let raw = self.src[expr_start..expr_end].to_string();
                parts.push(InterpPart::Expr(raw, Span::new(expr_start, expr_end)));
                self.pos = expr_end + 1;
                continue;
            }
            if c == b'\\' {
                self.pos += 1;
                // Interpolated strings share the escape language of ordinary
                // strings: \ddd, \x, \u{}, \z and control escapes. The old
                // hand-written map dropped the backslash for everything else.
                let bytes = self.read_escape_bytes(start)?;
                literal.extend_from_slice(&bytes);
                continue;
            }
            if c == b'\n' || c == b'\r' {
                self.pos += 1;
                if c == b'\r' && self.peek(0) == Some(b'\n') {
                    self.pos += 1;
                }
                literal.push(b'\n');
                continue;
            }
            literal.push(c);
            self.pos += 1;
        }
        if !literal.is_empty() || parts.is_empty() {
            parts.push(InterpPart::Str(literal));
        }
        Ok(parts)
    }

    fn scan_interp_expr(&self, from: usize) -> Result<usize, ParseError> {
        let mut p = from;
        let mut depth = 0usize;
        while p < self.bytes.len() {
            match self.bytes[p] {
                b'{' => { depth += 1; p += 1; }
                b'}' => {
                    if depth == 0 {
                        return Ok(p);
                    }
                    depth -= 1;
                    p += 1;
                }
                b'"' | b'\'' => {
                    let quote = self.bytes[p];
                    p += 1;
                    while p < self.bytes.len() {
                        if self.bytes[p] == b'\\' {
                            p += 2;
                            continue;
                        }
                        if self.bytes[p] == quote {
                            p += 1;
                            break;
                        }
                        p += 1;
                    }
                }
                b'`' => {
                    p += 1;
                    while p < self.bytes.len() {
                        if self.bytes[p] == b'\\' { p += 2; continue; }
                        if self.bytes[p] == b'`' { p += 1; break; }
                        p += 1;
                    }
                }
                b'[' => {
                    if let Some(level) = self.long_bracket_level(p) {
                        let close = self.find_long_close(p + level + 2, level).ok_or_else(|| {
                            ParseError::new(self.src, Span::new(from, self.bytes.len()), "unfinished long string in interpolation")
                        })?;
                        p = close + level + 2;
                    } else {
                        p += 1;
                    }
                }
                b'-' if p + 1 < self.bytes.len() && self.bytes[p + 1] == b'-' => {
                    p += 2;
                    if let Some(level) = self.long_bracket_level(p) {
                        let close = self.find_long_close(p + level + 2, level).ok_or_else(|| {
                            ParseError::new(self.src, Span::new(from, self.bytes.len()), "unfinished long comment in interpolation")
                        })?;
                        p = close + level + 2;
                    } else {
                        while p < self.bytes.len() && self.bytes[p] != b'\n' { p += 1; }
                    }
                }
                _ => p += 1,
            }
        }
        Err(ParseError::new(self.src, Span::new(from, self.bytes.len()), "unfinished interpolation expression"))
    }

    fn read_symbol(&self) -> Result<(Sym, usize), ParseError> {
        use Sym::*;
        let p = self.pos;
        let b = self.bytes;
        let at = |i: usize| b.get(i).copied();
        let sym = match b[p] {
            b'+' => { if at(p + 1) == Some(b'=') { (PlusEq, 2) } else { (Plus, 1) } }
            b'-' => {
                if at(p + 1) == Some(b'=') { (MinusEq, 2) }
                else if at(p + 1) == Some(b'>') { (Arrow, 2) }
                else { (Minus, 1) }
            }
            b'*' => { if at(p + 1) == Some(b'=') { (StarEq, 2) } else { (Star, 1) } }
            b'/' => {
                if at(p + 1) == Some(b'/') {
                    if at(p + 2) == Some(b'=') { (SlashSlashEq, 3) } else { (SlashSlash, 2) }
                } else if at(p + 1) == Some(b'=') { (SlashEq, 2) } else { (Slash, 1) }
            }
            b'%' => { if at(p + 1) == Some(b'=') { (PercentEq, 2) } else { (Percent, 1) } }
            b'^' => { if at(p + 1) == Some(b'=') { (CaretEq, 2) } else { (Caret, 1) } }
            b'#' => (Hash, 1),
            b'&' => {
                if at(p + 1) == Some(b'&') { return Err(self.sym_error("'&&' is not a Lua operator")); }
                if at(p + 1) == Some(b'=') { (AmpEq, 2) } else { (Amp, 1) }
            }
            b'~' => { if at(p + 1) == Some(b'=') { (NotEq, 2) } else { (Tilde, 1) } }
            b'|' => {
                if at(p + 1) == Some(b'|') { return Err(self.sym_error("'||' is not a Lua operator")); }
                if at(p + 1) == Some(b'=') { (PipeEq, 2) } else { (Pipe, 1) }
            }
            b'=' => {
                if at(p + 1) == Some(b'=') { (EqEq, 2) } else { (Eq, 1) }
            }
            b'<' => {
                if at(p + 1) == Some(b'=') { (LtEq, 2) }
                else if at(p + 1) == Some(b'<') {
                    if at(p + 2) == Some(b'=') { (ShlEq, 3) } else { (Shl, 2) }
                } else { (Lt, 1) }
            }
            b'>' => {
                if at(p + 1) == Some(b'=') { (GtEq, 2) }
                else if at(p + 1) == Some(b'>') {
                    if at(p + 2) == Some(b'=') { (ShrEq, 3) } else { (Shr, 2) }
                } else { (Gt, 1) }
            }
            b'.' => {
                if at(p + 1) == Some(b'.') {
                    if at(p + 2) == Some(b'.') { (Ellipsis, 3) }
                    else if at(p + 2) == Some(b'=') { (ConcatEq, 3) }
                    else { (DotDot, 2) }
                } else { (Dot, 1) }
            }
            b',' => (Comma, 1),
            b';' => (Semicolon, 1),
            b':' => { if at(p + 1) == Some(b':') { (DoubleColon, 2) } else { (Colon, 1) } }
            b'?' => (Question, 1),
            b'(' => (LParen, 1),
            b')' => (RParen, 1),
            b'{' => (LBrace, 1),
            b'}' => (RBrace, 1),
            b'[' => (LBracket, 1),
            b']' => (RBracket, 1),
            other => {
                return Err(self.sym_error(&format!("unexpected character '{}'", show_byte(other))));
            }
        };
        Ok(sym)
    }

    fn sym_error(&self, msg: &str) -> ParseError {
        ParseError::new(self.src, Span::new(self.pos, self.pos + 1), msg)
    }
}

fn normalize_long(bytes: &[u8]) -> Vec<u8> {
    let mut body = bytes;
    if body.starts_with(b"\r\n") {
        body = &body[2..];
    } else if body.starts_with(b"\n") || body.starts_with(b"\r") {
        body = &body[1..];
    }
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        if body[i] == b'\r' {
            out.push(b'\n');
            i += 1;
            if i < body.len() && body[i] == b'\n' {
                i += 1;
            }
        } else if body[i] == b'\n' {
            out.push(b'\n');
            i += 1;
            if i < body.len() && body[i] == b'\r' {
                i += 1;
            }
        } else {
            out.push(body[i]);
            i += 1;
        }
    }
    out
}

fn is_ident_start(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphabetic() || b >= 0x80
}

fn is_ident_continue(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn show_byte(b: u8) -> String {
    if b.is_ascii_graphic() || b == b' ' {
        (b as char).to_string()
    } else {
        format!("\\x{b:02x}")
    }
}
