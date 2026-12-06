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
    /// The native call frame that raised this error, when one did. A library
    /// argument error is renamed for the call site that actually invoked the
    /// function, and the epoch tells a direct callee apart from a nested one.
    pub(crate) native_epoch: u64,
    /// True when the diagnostic was built by an argument check in the
    /// standard library. Only such an error may be renamed for its call site:
    /// a user error that happens to quote the same text keeps it verbatim.
    pub(crate) argument: bool,
    pub line: u32,
    /// 1-based byte column of the operation that failed, when it is known.
    /// Minified programs put the whole script on one line, so the line alone
    /// cannot locate a failure.
    pub column: u32,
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
            native_epoch: 0,
            argument: false,
            line: 0,
            column: 0,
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
            native_epoch: 0,
            argument: false,
            line: 0,
            column: 0,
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
            native_epoch: 0,
            argument: false,
            line: 0,
            column: 0,
            traceback: Vec::new(),
            fatal: true,
            kind,
        }
    }

    /// Rename a library argument error for the call site that raised it,
    /// following `luaL_argerror`: an indirect call reports the function's
    /// global name, and a method call does not count its receiver. A message
    /// that is not a `bad argument` diagnostic is left untouched, so a user
    /// error that happens to quote one is never rewritten.
    pub(crate) fn retarget_argument_error(&mut self, name: &str, method: bool, argc: usize) -> bool {
        if !self.argument {
            return false;
        }
        let Some(rest) = self.message.strip_prefix("bad argument #") else {
            return false;
        };
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let Ok(number) = rest[..digits].parse::<usize>() else {
            return false;
        };
        let Some(rest) = rest[digits..].strip_prefix(" to '") else {
            return false;
        };
        let Some(end) = rest.find("' (") else {
            return false;
        };
        // A missing argument and an explicit nil produce the same base text,
        // but the reference calls the absent one "no value". The argument
        // count is the only record of which one this was.
        let detail = if number > argc {
            rest[end + 2..].replace("got nil)", "got no value)")
        } else {
            rest[end + 2..].to_string()
        };
        let detail = detail.as_str();
        let message = match number.checked_sub(1).filter(|_| method) {
            Some(0) => format!("calling '{name}' on bad self {detail}"),
            Some(n) => format!("bad argument #{n} to '{name}' {detail}"),
            None => format!("bad argument #{number} to '{name}' {detail}"),
        };
        if let Value::Str(old) = &self.value {
            if old.as_ref() == self.message.as_bytes() {
                self.value = Value::str(message.clone());
            }
        }
        self.message = message;
        true
    }
}

impl std::fmt::Display for LuaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 && self.column > 0 {
            write!(f, "line {}, column {}: {}", self.line, self.column, self.message)
        } else if self.line > 0 {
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
    /// 1-based byte column of the failing operation, or 0 when unknown.
    pub column: u32,
    pub traceback: Vec<String>,
}

impl From<LuaError> for RuntimeError {
    fn from(e: LuaError) -> Self {
        Self { message: e.message, kind: e.kind, line: e.line, column: e.column, traceback: e.traceback }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 && self.column > 0 {
            write!(f, "{} (line {}, column {})", self.message, self.line, self.column)
        } else if self.line > 0 {
            write!(f, "{} (line {})", self.message, self.line)
        } else {
            f.write_str(&self.message)
        }
    }
}

pub fn lua_err(message: impl Into<String>) -> Flow {
    let mut error = LuaError::new(message);
    // Every argument diagnostic in the library is raised through this
    // constructor. Marking it here lets the call-site rename apply only to
    // diagnostics the library actually produced.
    error.argument = error.message.starts_with("bad argument #");
    Flow::Error(error)
}
