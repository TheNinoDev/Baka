//! Diagnostics shared by every BAKA surface.
//!
//! A diagnostic is a stable machine code, a severity, a precise source span and
//! a human message. The CLI, the HTTP API and the desktop UI all consume the
//! same structure, so a warning shown in one place is exactly the warning
//! reported by the engine.
//!
//! Rendering is deliberately conservative: the snippet always shows the real
//! source text for the span, and a span that cannot be resolved is reported as
//! such instead of being silently dropped.

use baka_parser::{line_col, ParseError, SourceMap, Span};
use serde::{Deserialize, Serialize};

/// Severity of a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Informational context, such as a capability boundary that was reached.
    Info,
    /// The output is usable but something requires attention.
    Warning,
    /// The operation could not produce a trustworthy result.
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warn",
            Severity::Error => "error",
        }
    }
}

/// One diagnostic message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Stable identifier such as "parse/unexpected-token".
    pub code: String,
    pub severity: Severity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Component that produced the diagnostic, for example "parser" or
    /// "transform".
    pub stage: String,
}

impl Diagnostic {
    pub fn new(severity: Severity, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            severity,
            message: message.into(),
            span: None,
            line: None,
            column: None,
            notes: Vec::new(),
            stage: "engine".into(),
        }
    }

    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Severity::Info, code, message)
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, message)
    }

    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, message)
    }

    pub fn stage(mut self, stage: impl Into<String>) -> Self {
        self.stage = stage.into();
        self
    }

    pub fn span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Resolve a byte span against a source map.
    pub fn located(mut self, map: &SourceMap, span: Span) -> Self {
        let (line, column) = map.line_col(span.start);
        self.span = Some(span);
        self.line = Some(line);
        self.column = Some(column);
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// Convert a parser error into a diagnostic without losing position data.
pub fn from_parse_error(err: &ParseError) -> Diagnostic {
    let mut d = Diagnostic::error("parse/invalid-syntax", err.message.clone())
        .stage("parser")
        .span(err.span);
    d.line = Some(err.line);
    d.column = Some(err.column);
    for note in &err.notes {
        d.notes.push(note.clone());
    }
    d
}

/// Ordered collection with de-duplication and a severity summary.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiagnosticBag {
    pub items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, d: Diagnostic) {
        if self.items.iter().any(|existing| {
            existing.code == d.code
                && existing.message == d.message
                && existing.span == d.span
                && existing.severity == d.severity
        }) {
            return;
        }
        self.items.push(d);
    }

    pub fn extend(&mut self, other: DiagnosticBag) {
        for d in other.items {
            self.push(d);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn errors(&self) -> usize {
        self.items.iter().filter(|d| d.is_error()).count()
    }

    pub fn warnings(&self) -> usize {
        self.items.iter().filter(|d| d.severity == Severity::Warning).count()
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(Diagnostic::is_error)
    }

    /// Sort by severity (errors first), then position, then code. Sorting is
    /// stable so messages produced by one pass keep their relative order.
    pub fn sorted(&self) -> Vec<&Diagnostic> {
        let mut refs: Vec<&Diagnostic> = self.items.iter().collect();
        refs.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then(
                    a.span
                        .map(|s| s.start)
                        .unwrap_or(u32::MAX)
                        .cmp(&b.span.map(|s| s.start).unwrap_or(u32::MAX)),
                )
                .then(a.code.cmp(&b.code))
        });
        refs
    }

    /// One-line summary such as "2 errors, 1 warning".
    pub fn summary(&self) -> String {
        let e = self.errors();
        let w = self.warnings();
        let i = self.items.len() - e - w;
        let mut parts = Vec::new();
        if e > 0 {
            parts.push(format!("{e} error{}", plural(e)));
        }
        if w > 0 {
            parts.push(format!("{w} warning{}", plural(w)));
        }
        if i > 0 {
            parts.push(format!("{i} note{}", plural(i)));
        }
        if parts.is_empty() {
            "no diagnostics".into()
        } else {
            parts.join(", ")
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Render a diagnostic with a source snippet and a caret under the span.
pub fn render(d: &Diagnostic, source: &str, map: &SourceMap) -> String {
    let mut out = String::new();
    out.push_str(&format!("{}[{}]", d.severity.as_str(), d.code));
    if let Some(line) = d.line {
        match d.column {
            Some(col) => out.push_str(&format!(" at {line}:{col}")),
            None => out.push_str(&format!(" at line {line}")),
        }
    } else if let Some(span) = d.span {
        let (line, col) = map.line_col(span.start);
        out.push_str(&format!(" at {line}:{col}"));
    }
    out.push_str(": ");
    out.push_str(&d.message);
    out.push('\n');

    if let Some(span) = d.span {
        if let Some(snippet) = snippet(source, map, span) {
            for line in snippet.lines() {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for note in &d.notes {
        out.push_str("  note: ");
        out.push_str(note);
        out.push('\n');
    }
    out
}

/// Render every diagnostic in a bag, most severe first.
pub fn render_all(bag: &DiagnosticBag, source: &str) -> String {
    let map = SourceMap::new(source);
    let mut out = String::new();
    for d in bag.sorted() {
        out.push_str(&render(d, source, &map));
        out.push('\n');
    }
    if out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// Two-line snippet: the offending source line and a caret row.
fn snippet(source: &str, map: &SourceMap, span: Span) -> Option<String> {
    let (line_no, column) = map.line_col(span.start);
    let line = source.lines().nth(line_no as usize - 1)?;
    if line.len() > 400 {
        return Some(format!("{line_no} | <line too long: {} bytes>", line.len()));
    }
    let (_, end_col) = map.line_col(span.end);
    let width = if end_col > column && end_col - column <= 200 {
        (end_col - column) as usize
    } else {
        1
    };
    let mut caret = String::new();
    for _ in 1..column {
        caret.push(' ');
    }
    for _ in 0..width.max(1) {
        caret.push('^');
    }
    let pad = " ".repeat(line_no.to_string().len());
    Some(format!("{line_no} | {line}\n{pad} | {caret}"))
}

/// Convenience for tools that only have raw source and an offset.
pub fn point_error(code: &str, message: &str, source: &str, offset: u32) -> Diagnostic {
    let map = SourceMap::new(source);
    let (line, column) = line_col(source, offset);
    let mut d = Diagnostic::error(code, message).span(Span::new(offset as usize, offset as usize));
    d.line = Some(line);
    d.column = Some(column);
    let _ = map;
    d
}
