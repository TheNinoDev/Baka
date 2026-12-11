use crate::value::Value;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// Control transfer inside the interpreter. Anything that is not a normal
/// completion is represented here so errors cannot be silently discarded.
#[derive(Clone, Debug)]
pub enum Flow {
    Error(LuaError),
    Return(Vec<Value>),
    /// A proper tail call. The current Lua frame leaves through the call, so
    /// the interpreter replaces it with the callee's frame instead of growing
    /// the native stack. The callee and arguments are already evaluated.
    TailCall { func: Value, args: Vec<Value> },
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

/// A reference source position rendered as `short_src:line`.
///
/// The display name is resolved once per chunk and shared by every frame the
/// chunk runs, so a diagnostic does not repeat the truncation and bracketing
/// rules of `luaO_chunkid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub display: Rc<str>,
    pub line: u32,
    /// True when the frame belongs to the root chunk rather than a loaded
    /// chunk. Differential verification canonicalises only this line.
    pub root: bool,
}

/// How the sandbox reports source lines in observable values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionMode {
    /// Report the line the reference interpreter would report.
    #[default]
    Reference,
    /// Report every root-chunk line as zero. Verification uses this because a
    /// rewrite legitimately moves statements while the chunk name stays the
    /// same; loaded chunks keep their real lines.
    CanonicalRoot,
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
    /// True once a boundary has decided the position, including a deliberate
    /// decision to add none. A later boundary must not prefix the same value a
    /// second time.
    pub(crate) settled: bool,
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
            settled: false,
        }
    }

    /// A runtime error raised by a native function whose frame adds no source
    /// information, like `luaG_runerror` while the current frame is C. The
    /// reference reports it without a `short_src:line:` prefix, so no later
    /// boundary may attach one.
    pub(crate) fn raw_runtime(message: impl Into<String>) -> Self {
        let mut error = Self::new(message);
        error.settled = true;
        error
    }

    /// Attach the position a boundary chose, once. The program-visible value
    /// is a string for a reference error; a table, number or nil error keeps
    /// its identity and receives no prefix, exactly like `lua_error`.
    ///
    /// Fatal, unsupported and internal diagnostics are engine concerns rather
    /// than program errors, so they stay unprefixed even when a caller reports
    /// them through the sandbox surface.
    pub(crate) fn settle(&mut self, position: Option<Position>, mode: PositionMode) {
        if self.settled {
            return;
        }
        self.settled = true;
        if self.fatal
            || matches!(
                self.kind,
                ErrorKind::Unsupported | ErrorKind::Internal | ErrorKind::Syntax
            )
        {
            return;
        }
        let Some(mut position) = position else {
            return;
        };
        if mode == PositionMode::CanonicalRoot && position.root {
            position.line = 0;
        }
        let Value::Str(text) = &self.value else {
            return;
        };
        self.value = Value::str(format!(
            "{}:{}: {}",
            position.display,
            position.line,
            String::from_utf8_lossy(text)
        ));
    }

    /// Mark the value as already raised by its original site. Coroutine
    /// resumption and `coroutine.wrap` hand the same object across frames, and
    /// the reference does not prefix it again.
    pub(crate) fn keep_raised_value(&mut self) {
        self.settled = true;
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
            settled: false,
        }
    }

    /// A hard resource limit or cancellation is not catchable by pcall;
    /// reporting it as an ordinary error would let analyzed code swallow the
    /// budget. The call-stack limit is the one exception: the reference raises
    /// a catchable error there, see [`LuaError::stack_overflow`].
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
            settled: false,
        }
    }

    /// The reference's call-stack limit.
    ///
    /// Lua and Luau raise a catchable `stack overflow` runtime error when the
    /// call stack is exhausted, so a script that protects its work with
    /// `pcall` or `xpcall` can observe the failure and take another path. The
    /// sandbox keeps the budget kind so an uncaught overflow is still reported
    /// as a resource limit rather than a program fault, and the ordinary error
    /// boundary settles the reference `short_src:line:` prefix.
    pub fn stack_overflow() -> Self {
        let mut error = Self::new("stack overflow");
        error.kind = ErrorKind::Budget;
        error
    }

    /// Replace the diagnostic text inside the program-visible error value,
    /// keeping any position an outer boundary already attached. The message
    /// is renamed after the native boundary has settled the value, so the old
    /// text can be either the whole value or its suffix after
    /// `short_src:line: `.
    fn rewrite_value_message(&mut self, message: &str) {
        let Value::Str(old) = &self.value else {
            return;
        };
        let text = String::from_utf8_lossy(old).into_owned();
        if text == self.message {
            self.value = Value::str(message.to_string());
        } else if let Some(prefix) = text.strip_suffix(self.message.as_str()) {
            self.value = Value::str(format!("{prefix}{message}"));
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
        self.rewrite_value_message(&message);
        self.message = message;
        true
    }

    /// Rewrite a library argument diagnostic for Luau.
    ///
    /// The library builds the Lua form. Luau names the function without its
    /// module prefix and words a type check as `missing argument` when the
    /// checked slot was never filled, omitting the observed type; every other
    /// check, including a range or option error on an absent slot, is an
    /// `invalid argument` because Luau's plain argerror does not inspect the
    /// slot. `argc` is the number of arguments actually passed, which is the
    /// only record of absence: an explicit nil is still an invalid argument.
    pub(crate) fn luau_argument_error(&mut self, argc: usize) -> bool {
        if !self.argument {
            return false;
        }
        let (kind, rest) = if let Some(rest) = self.message.strip_prefix("bad argument #") {
            ("bad", rest)
        } else if let Some(rest) = self.message.strip_prefix("invalid argument #") {
            ("invalid", rest)
        } else if let Some(rest) = self.message.strip_prefix("missing argument #") {
            ("missing", rest)
        } else {
            return false;
        };
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let Ok(number) = rest[..digits].parse::<usize>() else {
            return false;
        };
        let tail = &rest[digits..];
        // A bare missing argument carries no name, so there is nothing to
        // normalise.
        if tail.is_empty() {
            return false;
        }
        let Some(tail) = tail.strip_prefix(" to '") else {
            return false;
        };
        let Some(end) = tail.find("' (") else {
            return false;
        };
        let name = &tail[..end];
        let Some(detail) = tail[end + 2..].strip_prefix('(').and_then(|d| d.strip_suffix(')')) else {
            return false;
        };
        // Luau reports the function's own name; the module prefix is not part
        // of it even when the library built a qualified diagnostic.
        let short = name.rsplit('.').next().unwrap_or(name);
        let message = if kind != "bad" {
            // The diagnostic is already worded for Luau; only a qualified name
            // still has to lose its module prefix.
            format!("{kind} argument #{number} to '{short}' ({detail})")
        } else if number > argc && detail == "no value" {
            // `string.format` reports a bare missing argument in the reference.
            format!("missing argument #{number}")
        } else if number > argc && detail.contains(" expected, got ") {
            let expected = detail.split_once(", got ").map_or(detail, |(e, _)| e);
            format!("missing argument #{number} to '{short}' ({expected})")
        } else {
            format!("invalid argument #{number} to '{short}' ({detail})")
        };
        self.rewrite_value_message(&message);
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
    error.argument = error.message.starts_with("bad argument #")
        || error.message.starts_with("invalid argument #")
        || error.message.starts_with("missing argument #");
    Flow::Error(error)
}
