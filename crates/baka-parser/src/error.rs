use crate::span::{line_col, Span};
use serde::{Deserialize, Serialize};

/// A syntax or lexing error with a precise source location.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
    pub line: u32,
    pub column: u32,
    pub notes: Vec<String>,
}

impl ParseError {
    pub fn new(source: &str, span: Span, message: impl Into<String>) -> Self {
        let (line, column) = line_col(source, span.start);
        Self { message: message.into(), span, line, column, notes: Vec::new() }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn display(&self) -> String {
        let mut out = format!("{}:{}: {}", self.line, self.column, self.message);
        for note in &self.notes {
            out.push_str("\n  note: ");
            out.push_str(note);
        }
        out
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for ParseError {}
