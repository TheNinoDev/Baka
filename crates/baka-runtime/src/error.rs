use crate::value::Value;
use serde::{Deserialize, Serialize};

/// Control transfer inside the interpreter. Anything that is not a normal
/// completion is represented here so errors cannot be silently discarded.
#[derive(Clone, Debug)]
pub enum Flow {
    Error(LuaError),
    Return(Vec<Value>),
    Break,
    Continue,
    Goto(String),
}

pub type LuaResult<T> = Result<T, Flow>;

impl From<LuaError> for Flow {
    fn from(error: LuaError) -> Flow {
        Flow::Error(error)
    }
}

#[derive(Clone, Debug)]
pub struct LuaError {
    pub message: String,
    pub value: Value,
    pub line: u32,
    pub traceback: Vec<String>,
    /// Resource exhaustion and cancellation are not catchable by pcall.
    pub fatal: bool,
    pub kind: ErrorKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Syntax,
    Runtime,
    Budget,
    Timeout,
    Cancelled,
    Unsupported,
    Internal,
}

impl LuaError {
    pub fn new(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            value: Value::str(message.clone()),
            message,
            line: 0,
            traceback: Vec::new(),
            fatal: false,
            kind: ErrorKind::Runtime,
        }
    }

    /// An API that the sandbox deliberately refuses to emulate. The engine
    /// records these separately so a script's failure is attributed to the
    /// environment rather than to incorrect reconstruction.
    pub fn unsupported(api: impl Into<String>) -> Self {
        let api = api.into();
        Self {
            value: Value::str(format!("'{}' is not available in the analysis runtime", api)),
            message: format!("'{}' is not available in the analysis runtime", api),
            line: 0,
            traceback: Vec::new(),
            fatal: false,
            kind: ErrorKind::Unsupported,
        }
    }

    /// Resource limits and cancellation cannot be caught by pcall; reporting
    /// them as ordinary errors would let analyzed code swallow the budget.
    pub fn fatal(kind: ErrorKind, message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            value: Value::str(message.clone()),
            message,
            line: 0,
            traceback: Vec::new(),
            fatal: true,
            kind,
        }
    }
}

impl std::fmt::Display for LuaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(f, "line {}: {}", self.line, self.message)
        } else {
            write!(f, "{}", self.message)
        }
    }
}

impl std::error::Error for LuaError {}

/// Public, JSON-friendly error surface.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeError {
    pub message: String,
    pub kind: ErrorKind,
    pub line: u32,
    pub traceback: Vec<String>,
}

impl From<LuaError> for RuntimeError {
    fn from(e: LuaError) -> Self {
        Self { message: e.message, kind: e.kind, line: e.line, traceback: e.traceback }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(f, "{} (line {})", self.message, self.line)
        } else {
            f.write_str(&self.message)
        }
    }
}

pub fn lua_err(message: impl Into<String>) -> Flow {
    Flow::Error(LuaError::new(message))
}
