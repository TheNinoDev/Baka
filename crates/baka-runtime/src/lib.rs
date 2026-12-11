//! Sandboxed Lua/Luau analysis runtime.
//!
//! The runtime executes lowered MIR with explicit resource limits, full
//! instrumentation and a configurable Roblox simulation layer. It is designed
//! for observation, not for hosting untrusted games: filesystem access, process
//! execution and real network I/O are unavailable.

mod buffer;
mod chunkid;
mod error;
pub mod interp;
pub mod pack;
pub mod pattern;
pub mod roblox;
pub mod roblox_data;
pub mod roblox_json;
mod rng;
pub mod stdlib;
pub mod trace;
pub mod value;
mod vector;

pub use chunkid::chunk_id;
pub use error::{ErrorKind, Flow, LuaError, LuaResult, Position, PositionMode, RuntimeError};
pub use interp::{ExecResult, Interp, RuntimeConfig, RunStatus};
pub use baka_parser::Language;
pub use trace::{Trace, TraceCounters, TraceEvent, TraceKind, TraceLevel};
pub use value::{
    format_g, format_number, format_number_lua, Frame, Instance, InstanceRef, LuaFunction, LuaKey,
    NativeFunction, Signal, Table, TableRef, Thread, UserData, UserDataKind, Value,
};

use baka_parser::parse;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// Parse, lower and execute a source string in a fresh sandbox.
pub fn execute(source: &str, config: &RuntimeConfig) -> Result<ExecResult, baka_parser::ParseError> {
    let chunk = parse(source)?;
    Ok(execute_chunk(&chunk, source, config))
}

/// Parse, lower and execute a source string under an explicit dialect.
///
/// The union parser accepts both dialects, and a chunk that uses no
/// dialect-specific syntax is detected as Lua. A caller that already knows the
/// dialect, such as verification of a generated Luau chunk, must be able to say
/// so instead of depending on re-detection.
pub fn execute_as(
    source: &str,
    language: baka_parser::Language,
    config: &RuntimeConfig,
) -> Result<ExecResult, baka_parser::ParseError> {
    let chunk = parse(source)?;
    Ok(execute_chunk_as(&chunk, source, language, config))
}

/// Execute an already parsed chunk in a fresh sandbox.
pub fn execute_chunk(chunk: &baka_parser::Chunk, source: &str, config: &RuntimeConfig) -> ExecResult {
    execute_chunk_as(chunk, source, chunk.language, config)
}

/// Execute an already parsed chunk under an explicit dialect.
pub fn execute_chunk_as(
    chunk: &baka_parser::Chunk,
    source: &str,
    language: baka_parser::Language,
    config: &RuntimeConfig,
) -> ExecResult {
    match baka_ir::lower_chunk_as(chunk, language) {
        Ok(module) => execute_module(&module, source, config),
        Err(e) => ExecResult {
            status: RunStatus::Error,
            returns: Vec::new(),
            stdout: Vec::new(),
            output: Vec::new(),
            error: Some(RuntimeError {
                message: format!("lowering error: {}", e.message),
                kind: ErrorKind::Internal,
                line: 0,
                column: 0,
                traceback: Vec::new(),
            }),
            trace: Trace::new(TraceLevel::Off, 64),
            steps: 0,
            elapsed_ms: 0.0,
            unsupported: BTreeSet::new(),
            simulated: BTreeSet::new(),
            watched: std::collections::BTreeMap::new(),
            watched_monotone: std::collections::BTreeSet::new(),
        },
    }
}

/// Execute an already lowered module in a fresh sandbox.
pub fn execute_module(module: &baka_ir::Module, source: &str, config: &RuntimeConfig) -> ExecResult {
    let mut interp = Interp::new(module, source, config.clone());
    interp.run()
}

/// Additional host inputs for a sandboxed run. Only values that a script can
/// observe through its varargs are supplied; globals can be overridden for
/// deterministic differential testing.
#[derive(Clone, Debug, Default)]
pub struct RunInputs {
    pub varargs: Vec<Value>,
    pub globals: Vec<(String, Value)>,
}

/// Execute a lowered module with explicit varargs and global overrides.
pub fn execute_module_with_inputs(
    module: &baka_ir::Module,
    source: &str,
    config: &RuntimeConfig,
    inputs: &RunInputs,
) -> ExecResult {
    let mut interp = Interp::new(module, source, config.clone());
    for (name, value) in &inputs.globals {
        interp.set_global(name, value.clone());
    }
    interp.run_with_args(inputs.varargs.clone())
}

/// Invoke one function of an already lowered module with concrete host
/// arguments. Compile-time evaluation uses this instead of printing and
/// reparsing a call, which keeps the cost proportional to the code that
/// actually runs.
pub fn call_module_function(
    module: &baka_ir::Module,
    fid: baka_ir::FuncId,
    args: Vec<Value>,
    config: &RuntimeConfig,
) -> ExecResult {
    let mut interp = Interp::new(module, "", config.clone());
    interp.run_function_with_args(fid, args)
}

/// Invoke a lowered function with explicit captured values.
///
/// The caller must prove that every capture is immutable and holds the supplied
/// value at every call site. Used by compile-time decoder evaluation, where a
/// closure captures a constant key or alphabet.
pub fn call_module_function_with_env(
    module: &baka_ir::Module,
    fid: baka_ir::FuncId,
    args: Vec<Value>,
    captures: &[(baka_ir::VarId, Value)],
    config: &RuntimeConfig,
) -> ExecResult {
    let mut interp = Interp::new(module, "", config.clone());
    let env = Frame::root();
    for (var, value) in captures {
        env.declare(*var as u32, value.clone());
    }
    interp.run_function_with_env(fid, args, env)
}

/// Invoke a lowered function with constant captures and proven library
/// aliases. A library capture is bound to the sandbox's own pristine table
/// resolved through `path` (for example `["string"]`), so a decoder that
/// captured `local S = string` evaluates exactly as it would in place.
///
/// A helper capture names another pure closure of the same module. The runtime
/// materialises it in the same root frame, so a decoder split over several
/// helpers calls exactly the proven bodies. `helpers` is flat and may contain
/// transitive dependencies in any order: resolution happens when the closure
/// is called, after the whole frame is populated.
pub fn call_module_function_with_captures(
    module: &baka_ir::Module,
    fid: baka_ir::FuncId,
    args: Vec<Value>,
    captures: &[(baka_ir::VarId, Value)],
    libraries: &[(baka_ir::VarId, Vec<String>)],
    helpers: &[(baka_ir::VarId, baka_ir::FuncId)],
    config: &RuntimeConfig,
) -> ExecResult {
    let mut interp = Interp::new(module, "", config.clone());
    let env = captured_root_env(&mut interp, module, captures, libraries, helpers);
    interp.run_function_with_env(fid, args, env)
}

/// Invoke a lowered function that returns exactly one closure, then call that
/// closure with a second argument list in the same sandbox.
///
/// This is the compile-time form of a decoder factory used immediately, such
/// as `make(key)(payload)`. The transform proves the factory has one return
/// of a single closure; the runtime refuses anything else instead of guessing.
pub fn call_module_function_returning_closure_with_captures(
    module: &baka_ir::Module,
    fid: baka_ir::FuncId,
    args: Vec<Value>,
    captures: &[(baka_ir::VarId, Value)],
    libraries: &[(baka_ir::VarId, Vec<String>)],
    helpers: &[(baka_ir::VarId, baka_ir::FuncId)],
    inner_args: Vec<Value>,
    config: &RuntimeConfig,
) -> ExecResult {
    let mut interp = Interp::new(module, "", config.clone());
    let env = captured_root_env(&mut interp, module, captures, libraries, helpers);
    interp.run_function_call_returned_with_env(fid, args, env, inner_args)
}

/// A factory evaluation with an identity probe of the returned closure.
///
/// `first` is the first call's result, which a caller may materialise.
/// `second` holds the second call's return values when that probe call
/// completed. A table reachable from both lists is persistent across calls and
/// must keep its identity; a failed probe refuses table materialisation.
#[derive(Clone, Debug)]
pub struct ClosureProbe {
    pub first: ExecResult,
    pub second: Option<Vec<Value>>,
}

/// Invoke a lowered function that returns exactly one closure, then call that
/// closure twice in one sandbox with separately materialised arguments.
///
/// This is the stored-closure form of
/// [`call_module_function_returning_closure_with_captures`]: the transform has
/// proved the closure reusable, and the second call lets it compare table
/// identity across calls before rebuilding a returned table. A literal table
/// argument is built twice, exactly as two evaluations of the call site would,
/// so a returned argument table is not mistaken for persistent state.
pub fn call_module_function_returning_closure_twice_with_captures(
    module: &baka_ir::Module,
    fid: baka_ir::FuncId,
    args: Vec<Value>,
    captures: &[(baka_ir::VarId, Value)],
    libraries: &[(baka_ir::VarId, Vec<String>)],
    helpers: &[(baka_ir::VarId, baka_ir::FuncId)],
    inner_args: Vec<Value>,
    second_inner_args: Vec<Value>,
    config: &RuntimeConfig,
) -> ClosureProbe {
    let mut interp = Interp::new(module, "", config.clone());
    let env = captured_root_env(&mut interp, module, captures, libraries, helpers);
    let (first, second) = interp.run_function_call_returned_twice_with_env(
        fid,
        args,
        env,
        inner_args,
        second_inner_args,
    );
    ClosureProbe { first, second }
}

fn captured_root_env(
    interp: &mut Interp,
    module: &baka_ir::Module,
    captures: &[(baka_ir::VarId, Value)],
    libraries: &[(baka_ir::VarId, Vec<String>)],
    helpers: &[(baka_ir::VarId, baka_ir::FuncId)],
) -> Rc<Frame> {
    let env = Frame::root();
    for (var, value) in captures {
        env.declare(*var as u32, value.clone());
    }
    for (var, path) in libraries {
        if let Some(value) = interp.global_path(path) {
            env.declare(*var as u32, value);
        }
    }
    for (var, helper) in helpers {
        let name = module.function(*helper).name.clone();
        let function = LuaFunction {
            id: interp.next_func_id(),
            func: *helper,
            env: env.clone(),
            global_env: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            name,
            chunk: None,
        };
        env.declare(*var as u32, Value::Function(Rc::new(function)));
    }
    env
}

/// Invoke a pristine standard-library function by its global path.
///
/// Compile-time folding uses this when an argument is a literal table. The
/// transform layer must not maintain a second model of pattern matching,
/// number formatting or table helpers: the sandbox that verifies a rewrite is
/// also the implementation that produces the folded value.
///
/// Returns `None` when the path does not name a function or the call raises.
pub fn call_library_function(path: &[String], args: Vec<Value>, luau: bool) -> Option<Vec<Value>> {
    let module = baka_ir::Module {
        language: if luau { baka_parser::Language::Luau } else { baka_parser::Language::Lua },
        main: 0,
        functions: vec![baka_ir::Function::placeholder(0, None, baka_parser::Span::default())],
        vars: Vec::new(),
        globals: Default::default(),
        warnings: Vec::new(),
        source_len: 0,
        env: None,
    };
    let config = RuntimeConfig {
        max_steps: 2_000_000,
        max_depth: 32,
        trace: TraceLevel::Off,
        roblox: false,
        capture_output: false,
        stable_strings: true,
        ..Default::default()
    };
    let mut interp = Interp::new(&module, "", config);
    let function = interp.global_path(path)?;
    let values = interp.call_value(&function, args).ok()?;
    // A simulation note means the result depends on the host (a pointer, a NaN
    // spelling, ...). Such a value is not a portable literal, so compile-time
    // folding must refuse it instead of embedding host text in the output.
    if !interp.simulated.borrow().is_empty() {
        return None;
    }
    Some(values)
}

/// A captured value for a callback passed to a library function.
///
/// The transform layer proves that the captured local has one literal
/// definition (or aliases a pristine library). The runtime materialises it in a
/// fresh root frame, so the callback runs in the same sandbox as the library
/// call and cannot reach the host.
pub enum CallbackCapture {
    Literal(baka_ir::VarId, baka_ir::Literal),
    Table(baka_ir::VarId, Vec<(baka_ir::Literal, baka_ir::Literal)>),
    Library(baka_ir::VarId, Vec<String>),
    /// A pure closure of the same module that the callback calls.
    Helper(baka_ir::VarId, baka_ir::FuncId),
}

/// A pure Lua closure supplied to a library function by argument position.
pub struct CallbackArg {
    pub index: usize,
    pub fid: baka_ir::FuncId,
    pub captures: Vec<CallbackCapture>,
}

fn literal_value(l: &baka_ir::Literal) -> Value {
    match l {
        baka_ir::Literal::Nil => Value::Nil,
        baka_ir::Literal::Bool(b) => Value::Bool(*b),
        baka_ir::Literal::Int(i) => Value::Int(*i),
        baka_ir::Literal::Num(n) => Value::Num(*n),
        baka_ir::Literal::Str(bytes) => Value::Str(Rc::from(bytes.as_slice())),
    }
}

fn table_value(pairs: &[(baka_ir::Literal, baka_ir::Literal)]) -> Option<Value> {
    let mut table = Table::new();
    for (k, v) in pairs {
        let key = LuaKey::from_value(&literal_value(k))?;
        table.set(key, literal_value(v));
    }
    Some(Value::Table(Rc::new(RefCell::new(table))))
}

/// Invoke a pristine standard-library function with pure Lua closures among its
/// arguments. The callbacks execute against the supplied module, so a callback
/// may call its own helpers and the standard library, but only through the
/// sandbox globals. Every arithmetic and allocation is bounded by the usual
/// runtime limits.
///
/// Returns None when the path is not a function, an argument index is out of
/// range, a capture cannot be materialised or the call raises.
pub fn call_library_function_with_callbacks(
    module: &baka_ir::Module,
    path: &[String],
    mut args: Vec<Value>,
    callbacks: &[CallbackArg],
) -> Option<Vec<Value>> {
    let config = RuntimeConfig {
        max_steps: 2_000_000,
        max_depth: 32,
        trace: TraceLevel::Off,
        roblox: false,
        capture_output: false,
        stable_strings: true,
        ..Default::default()
    };
    let mut interp = Interp::new(module, "", config);
    for callback in callbacks {
        if callback.index >= args.len() {
            return None;
        }
        let env = Frame::root();
        for capture in &callback.captures {
            match capture {
                CallbackCapture::Literal(var, lit) => {
                    env.declare(*var, literal_value(lit));
                }
                CallbackCapture::Table(var, pairs) => {
                    env.declare(*var, table_value(pairs)?);
                }
                CallbackCapture::Library(var, path) => {
                    env.declare(*var, interp.global_path(path)?);
                }
                // Helpers are created after every literal, table and library
                // capture is declared; resolution happens at call time.
                CallbackCapture::Helper(_, _) => {}
            }
        }
        for capture in &callback.captures {
            let CallbackCapture::Helper(var, fid) = capture else {
                continue;
            };
            let function = LuaFunction {
                id: interp.next_func_id(),
                func: *fid,
                env: env.clone(),
                global_env: RefCell::new(None),
                captures: RefCell::new(Vec::new()),
                name: None,
                chunk: None,
            };
            env.declare(*var, Value::Function(Rc::new(function)));
        }
        let function = LuaFunction {
            id: interp.next_func_id(),
            func: callback.fid,
            env,
            global_env: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            name: None,
            chunk: None,
        };
        args[callback.index] = Value::Function(Rc::new(function));
    }
    let function = interp.global_path(path)?;
    let values = interp.call_value(&function, args).ok()?;
    if !interp.simulated.borrow().is_empty() {
        return None;
    }
    Some(values)
}

/// Parse, lower and execute a source string as a main chunk with varargs.
///
/// This is the host side of a literal load(...) call: it performs exactly what
/// the sandboxed loader would do, without touching the host environment.
/// Compile-time evaluation only uses it after proving the chunk pure.
pub fn call_chunk_with_args(
    source: &str,
    args: Vec<Value>,
    config: &RuntimeConfig,
) -> Option<ExecResult> {
    let chunk = parse(source).ok()?;
    let module = baka_ir::lower_chunk(&chunk).ok()?;
    Some(execute_module_with_inputs(
        &module,
        source,
        config,
        &RunInputs { varargs: args, globals: Vec::new() },
    ))
}

/// Execute a text chunk with a caller-supplied global table, the way `load`
/// with an explicit environment does. Keys and values are primitive values;
/// a standard-library member is reachable only when the table names it.
///
/// A chunk that assigns the implicit `_ENV` is refused: that cell is created
/// once per loaded function and persists across calls, so evaluating the
/// source afresh would fold a wrong constant.
pub fn call_chunk_with_globals(
    source: &str,
    args: Vec<Value>,
    globals: &[(Value, Value)],
    config: &RuntimeConfig,
) -> Option<ExecResult> {
    let chunk = parse(source).ok()?;
    let module = baka_ir::lower_chunk(&chunk).ok()?;
    if module.env.is_some() {
        return None;
    }
    let mut interp = Interp::new(&module, source, config.clone());
    let mut table = Table::new();
    for (key, value) in globals {
        table.set(LuaKey::from_value(key)?, value.clone());
    }
    interp.set_global_environment(Rc::new(RefCell::new(table)));
    Some(interp.run_with_args(args))
}

/// Parse and execute, returning the parse error separately from runtime results.
pub fn execute_report(source: &str, config: &RuntimeConfig) -> (Option<baka_parser::ParseError>, Option<ExecResult>) {
    match parse(source) {
        Ok(chunk) => (None, Some(execute_chunk(&chunk, source, config))),
        Err(e) => (Some(e), None),
    }
}

pub use stdlib::install as install_stdlib;
