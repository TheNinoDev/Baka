//! Lua 5.1-compatible pattern matching.
//!
//! Implements the same backtracking algorithm as Lua's \`lstrlib.c\`, including
//! character classes, sets, anchors, captures, position captures, balanced
//! matches, frontier patterns and all quantifiers. Malformed patterns return
//! descriptive errors instead of panicking.

use crate::error::{lua_err, LuaResult};
use crate::value::Value;
use std::rc::Rc;

const MAX_CAPTURES: usize = 32;
const MAX_DEPTH: u32 = 200;

#[derive(Debug, Clone, Copy)]
enum Capture {
    Open(usize),
    Closed(usize, usize),
    /// A position capture, `()`, which evaluates to a 1-based integer.
    Position(usize),
}

pub struct MatchState<'a> {
    src: &'a [u8],
    pat: &'a [u8],
    captures: Vec<Capture>,
    depth: u32,
}

#[derive(Debug, Clone)]
pub struct MatchResult {
    pub start: usize,
    pub end: usize,
    pub captures: Vec<Option<CaptureValue>>,
}

impl MatchResult {
    pub fn whole<'s>(&self, src: &'s [u8]) -> &'s [u8] {
        &src[self.start..self.end]
    }
}

fn class_match(c: u8, cl: u8) -> bool {
    let base = cl.to_ascii_lowercase();
    if !base.is_ascii_alphabetic() {
        return c == cl;
    }
    let ok = match base {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => c.is_ascii_whitespace(),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        // Lua keeps the deprecated %z class: it matches the zero byte, which
        // is what makes %f[%z] able to anchor a frontier at the end.
        b'z' => c == 0,
        _ => return c == cl,
    };
    if cl.is_ascii_uppercase() {
        !ok
    } else {
        ok
    }
}

impl<'a> MatchState<'a> {
    fn new(src: &'a [u8], pat: &'a [u8]) -> Self {
        Self { src, pat, captures: Vec::new(), depth: 0 }
    }

    /// Returns the index just past the pattern element starting at \`p\`.
    fn class_end(&self, p: usize) -> LuaResult<usize> {
        if p >= self.pat.len() {
            return Err(lua_err("malformed pattern (ends with '%')"));
        }
        let c = self.pat[p];
        match c {
            b'%' => {
                let next = p + 1;
                if next >= self.pat.len() {
                    return Err(lua_err("malformed pattern (ends with '%')"));
                }
                let d = self.pat[next];
                if d == b'b' {
                    if next + 2 >= self.pat.len() {
                        return Err(lua_err("malformed pattern (missing arguments to '%b')"));
                    }
                    return Ok(next + 3);
                }
                if d == b'f' {
                    if next + 1 >= self.pat.len() || self.pat[next + 1] != b'[' {
                        return Err(lua_err("missing '[' after '%f' in pattern"));
                    }
                    let mut i = next + 2;
                    if i < self.pat.len() && self.pat[i] == b'^' {
                        i += 1;
                    }
                    if i < self.pat.len() && self.pat[i] == b']' {
                        i += 1;
                    }
                    while i < self.pat.len() && self.pat[i] != b']' {
                        i += 1;
                    }
                    if i >= self.pat.len() {
                        return Err(lua_err("malformed pattern (missing ']')"));
                    }
                    return Ok(i + 1);
                }
                Ok(next + 1)
            }
            b'[' => {
                let mut i = p + 1;
                if i < self.pat.len() && self.pat[i] == b'^' {
                    i += 1;
                }
                if i < self.pat.len() && self.pat[i] == b']' {
                    i += 1;
                }
                while i < self.pat.len() && self.pat[i] != b']' {
                    if self.pat[i] == b'%' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= self.pat.len() {
                    return Err(lua_err("malformed pattern (missing ']')"));
                }
                Ok(i + 1)
            }
            _ => Ok(p + 1),
        }
    }

    fn match_bracket(&self, set_start: usize, c: u8) -> LuaResult<bool> {
        let mut i = set_start + 1;
        let mut negate = false;
        if i < self.pat.len() && self.pat[i] == b'^' {
            negate = true;
            i += 1;
        }
        let mut matched = false;
        if i < self.pat.len() && self.pat[i] == b']' {
            if c == b']' {
                matched = true;
            }
            i += 1;
        }
        while i < self.pat.len() && self.pat[i] != b']' {
            if self.pat[i] == b'%' && i + 1 < self.pat.len() {
                if class_match(c, self.pat[i + 1]) {
                    matched = true;
                }
                i += 2;
            } else if i + 2 < self.pat.len() && self.pat[i + 1] == b'-' && self.pat[i + 2] != b']' {
                if self.pat[i] <= c && c <= self.pat[i + 2] {
                    matched = true;
                }
                i += 3;
            } else {
                if self.pat[i] == c {
                    matched = true;
                }
                i += 1;
            }
        }
        if i >= self.pat.len() {
            return Err(lua_err("malformed pattern (missing ']')"));
        }
        Ok(if negate { !matched } else { matched })
    }

    fn single_match(&self, s: usize, p: usize) -> LuaResult<bool> {
        if s >= self.src.len() {
            return Ok(false);
        }
        let c = self.src[s];
        match self.pat[p] {
            b'.' => Ok(true),
            b'%' => Ok(class_match(c, self.pat[p + 1])),
            b'[' => self.match_bracket(p, c),
            other => Ok(other == c),
        }
    }

    fn match_balance(&self, s: usize, p: usize) -> LuaResult<Option<usize>> {
        let open = self.pat[p + 2];
        let close = self.pat[p + 3];
        if s >= self.src.len() || self.src[s] != open {
            return Ok(None);
        }
        let mut count = 1i32;
        let mut i = s + 1;
        while i < self.src.len() {
            if self.src[i] == close {
                count -= 1;
                if count == 0 {
                    return Ok(Some(i + 1));
                }
            } else if self.src[i] == open {
                count += 1;
            }
            i += 1;
        }
        Ok(None)
    }

    /// Resolve a `%N` back-reference. Lua reports both an out-of-range and an
    /// unfinished capture as "invalid capture index %N"; a position capture is
    /// not a string and therefore simply fails to match.
    fn capture_by_index(&self, digit: u8) -> LuaResult<Option<(usize, usize)>> {
        let idx = (digit - b'0') as usize;
        if idx == 0 || idx > self.captures.len() {
            return Err(lua_err(format!("invalid capture index %{}", digit as char)));
        }
        match self.captures[idx - 1] {
            Capture::Closed(a, b) => Ok(Some((a, b))),
            Capture::Open(_) => Err(lua_err(format!("invalid capture index %{}", digit as char))),
            Capture::Position(_) => Ok(None),
        }
    }

    fn max_expand(&mut self, s: usize, p: usize, ep: usize) -> LuaResult<Option<usize>> {
        let mut i = 0usize;
        while self.single_match(s + i, p)? {
            i += 1;
        }
        loop {
            if let Some(res) = self.match_at(s + i, ep)? {
                return Ok(Some(res));
            }
            if i == 0 {
                return Ok(None);
            }
            i -= 1;
        }
    }

    fn min_expand(&mut self, mut s: usize, p: usize, ep: usize) -> LuaResult<Option<usize>> {
        loop {
            if let Some(res) = self.match_at(s, ep)? {
                return Ok(Some(res));
            }
            if !self.single_match(s, p)? {
                return Ok(None);
            }
            s += 1;
        }
    }

    fn match_at(&mut self, mut s: usize, mut p: usize) -> LuaResult<Option<usize>> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err(lua_err("pattern too complex"));
        }
        let result = self.match_inner(&mut s, &mut p);
        self.depth -= 1;
        result
    }

    fn match_inner(&mut self, s: &mut usize, p: &mut usize) -> LuaResult<Option<usize>> {
        loop {
            if *p >= self.pat.len() {
                return Ok(Some(*s));
            }
            // Validate the element before any branch indexes past it. This is
            // what turns a trailing '%' or a truncated '%b'/'%f' into Lua's
            // "malformed pattern" error instead of a panic.
            let _ = self.class_end(*p)?;
            match self.pat[*p] {
                b'(' => {
                    if *p + 1 < self.pat.len() && self.pat[*p + 1] == b')' {
                        if self.captures.len() >= MAX_CAPTURES {
                            return Err(lua_err("too many captures"));
                        }
                        let pos = *s;
                        self.captures.push(Capture::Position(pos));
                        let r = self.match_at(*s, *p + 2)?;
                        if r.is_none() {
                            self.captures.pop();
                        }
                        return Ok(r);
                    }
                    if self.captures.len() >= MAX_CAPTURES {
                        return Err(lua_err("too many captures"));
                    }
                    self.captures.push(Capture::Open(*s));
                    let r = self.match_at(*s, *p + 1)?;
                    if r.is_none() {
                        self.captures.pop();
                    }
                    return Ok(r);
                }
                b')' => {
                    // Lua's `end_capture` closes the capture, matches the rest
                    // of the pattern and reopens the capture when that match
                    // fails. The reopen is what makes a lazy capture
                    // (`(.-)$`) and any capture followed by a backtrack point
                    // work: the whole rest of the pattern is one recursive
                    // step, not a tail continuation, so a failure above can
                    // undo the close.
                    let last_open = self
                        .captures
                        .iter()
                        .rposition(|c| matches!(c, Capture::Open(_)));
                    match last_open {
                        Some(idx) => {
                            let Capture::Open(start) = self.captures[idx] else {
                                unreachable!("rposition matched an open capture");
                            };
                            self.captures[idx] = Capture::Closed(start, *s);
                            let r = self.match_at(*s, *p + 1)?;
                            if r.is_none() {
                                self.captures[idx] = Capture::Open(start);
                            }
                            return Ok(r);
                        }
                        None => return Err(lua_err("invalid pattern capture")),
                    }
                }
                b'$' if *p + 1 == self.pat.len() => {
                    return Ok(if *s == self.src.len() { Some(*s) } else { None });
                }
                b'%' => {
                    let next = self.pat[*p + 1];
                    if next == b'b' {
                        match self.match_balance(*s, *p)? {
                            Some(ns) => {
                                *s = ns;
                                *p += 4;
                                continue;
                            }
                            None => return Ok(None),
                        }
                    } else if next == b'f' {
                        let i = *p + 2;
                        if i >= self.pat.len() || self.pat[i] != b'[' {
                            return Err(lua_err("missing '[' after '%f' in pattern"));
                        }
                        // Lua tests the NUL byte at the string boundaries like
                        // any other byte, so '%f[%A]' matches at the end.
                        let prev = if *s > 0 { self.src[*s - 1] } else { 0 };
                        let cur = if *s < self.src.len() { self.src[*s] } else { 0 };
                        let prev_in = self.match_bracket(i, prev)?;
                        let cur_in = self.match_bracket(i, cur)?;
                        let ep = self.class_end(i)?;
                        if !prev_in && cur_in {
                            *p = ep;
                            continue;
                        }
                        return Ok(None);
                    } else if next.is_ascii_digit() {
                        let Some((a, b)) = self.capture_by_index(next)? else {
                            return Ok(None);
                        };
                        let len = b - a;
                        if *s + len <= self.src.len() && self.src[*s..*s + len] == self.src[a..b] {
                            *s += len;
                            *p += 2;
                            continue;
                        }
                        return Ok(None);
                    }
                }
                _ => {}
            }

            let ep = self.class_end(*p)?;
            let quant = if ep < self.pat.len() { self.pat[ep] } else { 0 };
            let matched = self.single_match(*s, *p)?;
            match quant {
                b'?' => {
                    if matched {
                        if let Some(r) = self.match_at(*s + 1, ep + 1)? {
                            return Ok(Some(r));
                        }
                    }
                    *p = ep + 1;
                    continue;
                }
                b'+' => {
                    if !matched {
                        return Ok(None);
                    }
                    // Lua consumes the mandatory first repetition and only
                    // then expands. Starting the expansion at the same
                    // position would let the fallback try zero repetitions,
                    // so `a+[a-z]` could match the `a` with `[a-z]` alone.
                    return self.max_expand(*s + 1, *p, ep + 1);
                }
                b'*' => return self.max_expand(*s, *p, ep + 1),
                b'-' => return self.min_expand(*s, *p, ep + 1),
                _ => {
                    if !matched {
                        return Ok(None);
                    }
                    *s += 1;
                    *p = ep;
                    continue;
                }
            }
        }
    }

}

fn find_from(src: &[u8], pat: &[u8], init: usize, anchor: bool) -> LuaResult<Option<MatchResult>> {
    let anchored = anchor && pat.first() == Some(&b'^');
    let pstart = usize::from(anchored);
    let mut s = init.min(src.len());
    loop {
        let mut state = MatchState::new(src, pat);
        if let Some(end) = state.match_at(s, pstart)? {
            let captures = state
                .captures
                .iter()
                .map(|c| match c {
                    Capture::Closed(a, b) if *b >= *a => Some(CaptureValue::Text(src[*a..*b].to_vec())),
                    Capture::Position(pos) => Some(CaptureValue::Position(*pos)),
                    _ => None,
                })
                .collect();
            return Ok(Some(MatchResult { start: s, end, captures }));
        }
        if anchored || s >= src.len() {
            return Ok(None);
        }
        s += 1;
    }
}

/// string.find/string.match scan semantics: a leading '^' anchors the
/// match to the initial position.
pub fn find(src: &[u8], pat: &[u8], init: usize) -> LuaResult<Option<MatchResult>> {
    find_from(src, pat, init, true)
}

/// string.gmatch scan semantics: Lua calls the matcher directly, so a
/// leading '^' is an ordinary character rather than an anchor.
pub fn find_raw(src: &[u8], pat: &[u8], init: usize) -> LuaResult<Option<MatchResult>> {
    find_from(src, pat, init, false)
}

pub fn find_all(src: &[u8], pat: &[u8], max: usize) -> LuaResult<Vec<MatchResult>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos <= src.len() {
        let m = match find(src, pat, pos)? {
            Some(m) => m,
            None => break,
        };
        let next = if m.end == m.start { m.end + 1 } else { m.end };
        out.push(m);
        if out.len() >= max {
            break;
        }
        pos = next;
    }
    Ok(out)
}

/// Every value string.gmatch(src, pat) would yield, up to max matches.
///
/// The scan is the one gmatch_iter performs in the sandbox: the pattern is
/// matched with gmatch semantics (a leading caret is an ordinary character, not
/// an anchor) and an empty match at the end of the previous match is skipped so
/// the scan still advances. The caller supplies a bound because both the match
/// count and the pattern engine's backtracking are inputs from untrusted code.
pub fn gmatch_all(src: &[u8], pat: &[u8], max: usize, luau: bool) -> LuaResult<Vec<MatchResult>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut last_match: Option<usize> = None;
    while pos <= src.len() {
        let m = loop {
            match find_raw(src, pat, pos)? {
                Some(m) if !luau && m.end == m.start && Some(m.end) == last_match => {
                    // Identical to the iterator: in the Lua dialect an empty
                    // match at the end of the previous one advances one byte
                    // instead of yielding. Luau yields it instead.
                    if m.end >= src.len() {
                        break None;
                    }
                    pos = m.end + 1;
                }
                other => break other,
            }
        };
        let Some(m) = m else { break };
        pos = if m.end == m.start { m.end + 1 } else { m.end };
        last_match = Some(m.end);
        out.push(m);
        if out.len() >= max {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str, pattern: &str) -> Vec<String> {
        texts_in(source, pattern, false)
    }

    fn texts_in(source: &str, pattern: &str, luau: bool) -> Vec<String> {
        gmatch_all(source.as_bytes(), pattern.as_bytes(), 256, luau)
            .expect("pattern")
            .iter()
            .map(|m| {
                if m.captures.is_empty() {
                    return String::from_utf8_lossy(m.whole(source.as_bytes())).into_owned();
                }
                m.captures
                    .iter()
                    .map(|capture| match capture {
                        Some(CaptureValue::Text(bytes)) => {
                            String::from_utf8_lossy(bytes).into_owned()
                        }
                        Some(CaptureValue::Position(position)) => {
                            (position + 1).to_string()
                        }
                        None => "<open>".to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }

    #[test]
    fn gmatch_all_follows_the_luau_empty_match_rule() {
        // Luau yields the empty match that ends a non-empty one; Lua skips it.
        assert_eq!(texts_in("aaa", "a*", true), ["aaa", ""]);
        assert_eq!(texts_in("abc", "a*", true), ["a", "", "", ""]);
        assert_eq!(texts_in("abc", "", true), ["", "", "", ""]);
        assert_eq!(texts_in("abc", "b*", true), ["", "b", "", ""]);
        assert_eq!(texts_in("aaa", "a*", false), ["aaa"]);
    }

    #[test]
    fn gmatch_all_reproduces_the_iterator_sequence() {
        assert_eq!(texts("a,b,c", "[^,]+"), ["a", "b", "c"]);
        assert_eq!(texts("a1b2", "(%a)(%d)"), ["a|1", "b|2"]);
        // Lua yields one empty match per position, including the end.
        assert_eq!(texts("abc", ""), ["", "", "", ""]);
        // A position capture counts from one and advances through the end.
        assert_eq!(texts("abc", "()"), ["1", "2", "3", "4"]);
        // gmatch treats a leading caret as an ordinary character.
        assert_eq!(texts("^a^b", "^"), ["^", "^"]);
        // No match means no iteration.
        assert!(texts("abc", "x").is_empty());
    }
}

#[derive(Debug, Clone)]
pub enum CaptureValue {
    Text(Vec<u8>),
    Position(usize),
}

pub fn capture_values(m: &MatchResult) -> LuaResult<Vec<Value>> {
    let mut out = Vec::with_capacity(m.captures.len());
    for c in &m.captures {
        match c {
            Some(CaptureValue::Text(bytes)) => out.push(Value::Str(Rc::from(bytes.clone().into_boxed_slice()))),
            Some(CaptureValue::Position(pos)) => out.push(Value::Int(*pos as i64 + 1)),
            // An opening '(' whose ')' never matched is an error in Lua when
            // the captures are handed to the caller, not an implicit capture
            // running to the end of the subject.
            None => return Err(lua_err("unfinished capture")),
        }
    }
    Ok(out)
}
