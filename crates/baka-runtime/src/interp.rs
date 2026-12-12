use crate::chunkid::chunk_id;
use crate::error::*;
use crate::rng::Rng;
use crate::trace::{Trace, TraceKind, TraceLevel};
use crate::value::*;
use baka_ir::{Block, Expr, FastPowKind, FuncId, InterpPartIr, Literal, Module, Place, Statement, StmtKind, TableEntry, VarId};
use baka_parser::{BinOp, Language, SourceMap, Span, UnOp};
use serde::{Deserialize, Serialize};
use std::cell::{Cell as StdCell, RefCell};
use std::collections::{BTreeSet, BTreeMap, HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Configuration and results
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct RuntimeConfig {
    pub max_steps: u64,
    pub max_depth: u32,
    pub max_table_entries: usize,
    pub max_string_len: usize,
    /// Upper bound on distinct load/loadstring chunks per sandbox run.
    pub max_loaded_chunks: u32,
    pub trace: TraceLevel,
    pub trace_cap: usize,
    pub roblox: bool,
    /// Value of `game.PlaceId` in the simulated DataModel. Zero is the
    /// anonymous place used by rewriting proofs; the loader probe and
    /// verification use the request's configured identity.
    pub place_id: i64,
    /// Value of `game.GameId` in the simulated DataModel.
    pub game_id: i64,
    pub capture_output: bool,
    /// Verification runs may approximate a standard input that is empty. This
    /// makes io.read return nil instead of reporting the API as unsupported;
    /// every such read records a simulation note. Rewriting passes keep this
    /// false, so no compiled constant can ever depend on hosted input.
    pub simulate_host_io: bool,
    pub print_limit: usize,
    /// Maximum number of bytes kept in [`ExecResult::stdout`]. A write that
    /// would exceed it raises a fatal budget error, so a runaway `io.write`
    /// can neither grow the sandbox without bound nor leave a truncated
    /// stream that could pass as differential evidence.
    pub max_output_bytes: usize,
    /// Main-chunk locals whose final value is captured in
    /// [`ExecResult::watched`]. Transform passes use this as a runtime type
    /// certificate for a value the program does not return.
    pub watch: Vec<VarId>,
    /// Refuse a default object rendering (`table: 0x...`) instead of producing
    /// it. String conversion of a primitive is deterministic, but the text of a
    /// table, function, thread, userdata or buffer encodes an address and is
    /// not portable. Transform passes set this to turn a successful run into a
    /// proof that every executed conversion observed a primitive value.
    pub stable_strings: bool,
    /// The raw name of the root chunk, in the reference forms `@file`,
    /// `=literal` or plain source text. `None` keeps the engine's historical
    /// behaviour: no root-chunk position is attached to a program value.
    pub chunk_name: Option<String>,
    /// Whether a root-chunk line is reported verbatim or canonicalised for
    /// differential verification.
    pub position_mode: PositionMode,
    pub deadline: Option<Instant>,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_steps: 25_000_000,
            max_depth: 180,
            max_table_entries: 4_000_000,
            max_string_len: 64 * 1024 * 1024,
            max_loaded_chunks: 64,
            trace: TraceLevel::Summary,
            trace_cap: 200_000,
            roblox: true,
            place_id: 0,
            game_id: 0,
            capture_output: true,
            simulate_host_io: false,
            print_limit: 20_000,
            max_output_bytes: 16 * 1024 * 1024,
            watch: Vec::new(),
            stable_strings: false,
            chunk_name: None,
            position_mode: PositionMode::Reference,
            deadline: None,
            cancel: None,
        }
    }
}

impl RuntimeConfig {
    pub fn with_step_limit(mut self, steps: u64) -> Self {
        self.max_steps = steps;
        self
    }

    pub fn quiet(mut self) -> Self {
        self.trace = TraceLevel::Off;
        self.capture_output = false;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Error,
    Unsupported,
    BudgetExceeded,
    Timeout,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct ExecResult {
    pub status: RunStatus,
    pub returns: Vec<Value>,
    /// Exact captured standard-output bytes, in write order.
    pub stdout: Vec<u8>,
    /// Display line list derived from [`Self::stdout`] by splitting on `\n`
    /// and dropping exactly one trailing empty segment when the text ends
    /// with a newline. The API, UI, CLI and transform consume this view.
    pub output: Vec<String>,
    pub error: Option<RuntimeError>,
    pub trace: Trace,
    pub steps: u64,
    pub elapsed_ms: f64,
    pub unsupported: BTreeSet<String>,
    pub simulated: BTreeSet<String>,
    /// Final value of every variable listed in [`RuntimeConfig::watch`] in the
    /// main chunk's frame. Empty for a run that never entered the main chunk.
    pub watched: std::collections::BTreeMap<VarId, Value>,
    /// Watched locals whose every observed write was a non-negative exact
    /// integer and whose value never decreased. Addition and bitwise-or over
    /// such doubles is order-independent because every partial result stays
    /// inside the exact-integer range, so the transform can read the final
    /// value as a certificate for a reduction over an unordered table.
    pub watched_monotone: std::collections::BTreeSet<VarId>,
}

/// Derive the display line list from the exact captured stream.
///
/// An empty stream has no lines. A stream that ends in a newline drops exactly
/// that one trailing empty segment, so `"x\nyz\n"` becomes `["x", "yz"]` and
/// `"\n"` becomes one empty line. Invalid UTF-8 is rendered lossily for
/// display; the bytes in `ExecResult::stdout` stay exact.
fn display_lines(stdout: &[u8]) -> Vec<String> {
    if stdout.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(stdout);
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if stdout.last() == Some(&b'\n') {
        lines.pop();
    }
    lines
}

impl ExecResult {
    pub fn succeeded(&self) -> bool {
        self.status == RunStatus::Completed
    }

    pub fn returned_json(&self) -> Vec<serde_json::Value> {
        self.returns.iter().map(|v| value_to_json(v, 0)).collect()
    }

    pub fn looks_like_error(&self) -> bool {
        match &self.error {
            Some(e) => e.kind == ErrorKind::Runtime || e.kind == ErrorKind::Syntax,
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Compiled operations
// ---------------------------------------------------------------------------

#[allow(dead_code)]
enum OpKind<'a> {
    Local { vars: &'a [VarId], values: &'a [Expr] },
    Assign { targets: &'a [Place], values: &'a [Expr] },
    ExprStmt(&'a Expr),
    Return(&'a [Expr]),
    Jump(usize),
    JumpIfFalse(&'a Expr, usize),
    JumpIfTrue(&'a Expr, usize),
    NumForInit { slot: usize, var: VarId, start: &'a Expr, limit: &'a Expr, step: Option<&'a Expr>, exit: usize },
    NumForNext { slot: usize, var: VarId, exit: usize },
    GenForInit { slot: usize, vars: &'a [VarId], exprs: &'a [Expr], exit: usize },
    GenForNext { slot: usize, vars: &'a [VarId], exit: usize },
}

#[allow(dead_code)]
pub(crate) struct Op<'a> {
    kind: OpKind<'a>,
    line: u32,
    span: Span,
}

/// Interpreter module state saved across a cross-chunk call.
struct SavedModule<'a> {
    module: &'a Module,
    source: Rc<String>,
    map: SourceMap,
    globals: TableRef,
    /// Whether the saved module was entered through a chunk whose explicit
    /// environment is nil.
    nil_env: bool,
    luau: bool,
    chunk: Option<Rc<LoadedChunk>>,
}

#[derive(Default)]
struct LoopCtx {
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct Compiler<'a, 'm> {
    #[allow(dead_code)]
    module: &'a Module,
    map: &'m SourceMap,
    ops: Vec<Op<'a>>,
    labels: Vec<(String, usize, Vec<u32>)>,
    gotos: Vec<(String, usize, Vec<u32>)>,
    loops: Vec<LoopCtx>,
    path: Vec<u32>,
    block_seq: u32,
    for_slots: usize,
    error: Option<String>,
}

impl<'a, 'm> Compiler<'a, 'm> {
    fn new(module: &'a Module, map: &'m SourceMap) -> Self {
        Self {
            module,
            map,
            ops: Vec::new(),
            labels: Vec::new(),
            gotos: Vec::new(),
            loops: Vec::new(),
            path: Vec::new(),
            block_seq: 0,
            for_slots: 0,
            error: None,
        }
    }

    fn line(&self, span: Span) -> u32 {
        self.map.line_col(span.start).0
    }

    fn emit(&mut self, kind: OpKind<'a>, span: Span) -> usize {
        let idx = self.ops.len();
        self.ops.push(Op { kind, line: self.line(span), span });
        idx
    }

    fn patch(&mut self, idx: usize, target: usize) {
        match &mut self.ops[idx].kind {
            OpKind::Jump(t)
            | OpKind::JumpIfFalse(_, t)
            | OpKind::JumpIfTrue(_, t)
            | OpKind::NumForInit { exit: t, .. }
            | OpKind::NumForNext { exit: t, .. }
            | OpKind::GenForInit { exit: t, .. }
            | OpKind::GenForNext { exit: t, .. } => *t = target,
            _ => {}
        }
    }

    fn fail(&mut self, msg: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(msg.into());
        }
    }

    fn block(&mut self, b: &'a Block) {
        self.block_seq += 1;
        let id = self.block_seq;
        self.path.push(id);
        for st in &b.stmts {
            self.stmt(st);
        }
        self.path.pop();
    }

    fn stmt(&mut self, st: &'a Statement) {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                self.emit(OpKind::Local { vars, values }, st.span);
            }
            StmtKind::Assign { targets, values } => {
                self.emit(OpKind::Assign { targets, values }, st.span);
            }
            StmtKind::Expr(e) => {
                self.emit(OpKind::ExprStmt(e), st.span);
            }
            StmtKind::Return { values } => {
                self.emit(OpKind::Return(values), st.span);
            }
            StmtKind::Do(b) => self.block(b),
            StmtKind::If { branches, else_block } => {
                let mut ends = Vec::new();
                for (cond, body) in branches {
                    let jf = self.emit(OpKind::JumpIfFalse(cond, usize::MAX), st.span);
                    self.block(body);
                    ends.push(self.emit(OpKind::Jump(usize::MAX), st.span));
                    let next = self.ops.len();
                    self.patch(jf, next);
                }
                if let Some(eb) = else_block {
                    self.block(eb);
                }
                let end = self.ops.len();
                for j in ends {
                    self.patch(j, end);
                }
            }
            StmtKind::While { cond, body } => {
                let start = self.ops.len();
                let jf = self.emit(OpKind::JumpIfFalse(cond, usize::MAX), st.span);
                self.loops.push(LoopCtx::default());
                self.block(body);
                let ctx = self.loops.pop().unwrap();
                self.emit(OpKind::Jump(start), st.span);
                let end = self.ops.len();
                self.patch(jf, end);
                for j in ctx.breaks {
                    self.patch(j, end);
                }
                for j in ctx.continues {
                    self.patch(j, start);
                }
            }
            StmtKind::Repeat { body, cond } => {
                let start = self.ops.len();
                self.loops.push(LoopCtx::default());
                self.block(body);
                let cont = self.ops.len();
                let jt = self.emit(OpKind::JumpIfTrue(cond, usize::MAX), st.span);
                self.emit(OpKind::Jump(start), st.span);
                let end = self.ops.len();
                self.patch(jt, end);
                let ctx = self.loops.pop().unwrap();
                for j in ctx.breaks {
                    self.patch(j, end);
                }
                for j in ctx.continues {
                    self.patch(j, cont);
                }
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                let slot = self.for_slots;
                self.for_slots += 1;
                let init = self.emit(
                    OpKind::NumForInit { slot, var: *var, start, limit, step: step.as_ref(), exit: usize::MAX },
                    st.span,
                );
                let next = self.ops.len();
                let next_op = self.emit(OpKind::NumForNext { slot, var: *var, exit: usize::MAX }, st.span);
                self.loops.push(LoopCtx::default());
                self.block(body);
                self.emit(OpKind::Jump(next), st.span);
                let end = self.ops.len();
                self.patch(init, end);
                self.patch(next_op, end);
                let ctx = self.loops.pop().unwrap();
                for j in ctx.breaks {
                    self.patch(j, end);
                }
                for j in ctx.continues {
                    self.patch(j, next);
                }
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                let slot = self.for_slots;
                self.for_slots += 1;
                let init = self.emit(
                    OpKind::GenForInit { slot, vars, exprs, exit: usize::MAX },
                    st.span,
                );
                let next = self.ops.len();
                let next_op = self.emit(OpKind::GenForNext { slot, vars, exit: usize::MAX }, st.span);
                self.loops.push(LoopCtx::default());
                self.block(body);
                self.emit(OpKind::Jump(next), st.span);
                let end = self.ops.len();
                self.patch(init, end);
                self.patch(next_op, end);
                let ctx = self.loops.pop().unwrap();
                for j in ctx.breaks {
                    self.patch(j, end);
                }
                for j in ctx.continues {
                    self.patch(j, next);
                }
            }
            StmtKind::Break => {
                let j = self.emit(OpKind::Jump(usize::MAX), st.span);
                match self.loops.last_mut() {
                    Some(ctx) => ctx.breaks.push(j),
                    None => self.fail("break outside a loop"),
                }
            }
            StmtKind::Continue => {
                let j = self.emit(OpKind::Jump(usize::MAX), st.span);
                match self.loops.last_mut() {
                    Some(ctx) => ctx.continues.push(j),
                    None => self.fail("continue outside a loop"),
                }
            }
            StmtKind::Goto(name) => {
                let j = self.emit(OpKind::Jump(usize::MAX), st.span);
                self.gotos.push((name.clone(), j, self.path.clone()));
            }
            StmtKind::Label(name) => {
                self.labels.push((name.clone(), self.ops.len(), self.path.clone()));
            }
            StmtKind::TypeAlias { .. } => {}
        }
    }

    fn finish(mut self) -> Result<Vec<Op<'a>>, String> {
        if let Some(err) = self.error.take() {
            return Err(err);
        }
        for (name, idx, path) in std::mem::take(&mut self.gotos) {
            let mut best: Option<(usize, usize)> = None;
            for (lname, lidx, lpath) in &self.labels {
                if lname != &name {
                    continue;
                }
                if path.starts_with(lpath.as_slice()) {
                    let depth = lpath.len();
                    if best.map_or(true, |(_, bd)| depth > bd) {
                        best = Some((*lidx, depth));
                    }
                }
            }
            match best {
                Some((target, _)) => self.patch(idx, target),
                None => return Err(format!("no visible label '{name}' for goto")),
            }
        }
        Ok(self.ops)
    }
}

// ---------------------------------------------------------------------------
// Interpreter
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct CallInfo {
    name: String,
    /// The line currently executing in this frame. It is updated for every
    /// operation of a Lua frame and stays on the call expression while a
    /// callee runs, which is exactly what `lua_getstack` reports.
    line: u32,
    /// Raw chunk name, or `None` for a C frame and for a root chunk without a
    /// configured name.
    source: Option<Rc<String>>,
    /// Printable chunk identity used in a `short_src:line:` prefix.
    display: Option<Rc<str>>,
    /// The frame belongs to the root chunk (not a `load` chunk).
    root: bool,
    /// A Lua frame updates its line and can carry a position; a native or
    /// builtin frame is a C frame and reports no position.
    is_lua: bool,
    /// The function value this frame is running, when it exists as one. The
    /// root main chunk is executed through its lowered function rather than a
    /// closure, so its frame has none.
    function: Option<Value>,
    /// Definition line for a Lua frame, resolved in that function's own chunk.
    /// The main chunk reports zero, exactly like `lua_getinfo`.
    defined: Option<u32>,
    /// Last definition line for a Lua frame.
    last_defined: Option<u32>,
}

impl CallInfo {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn line(&self) -> u32 {
        self.line
    }

    pub(crate) fn source(&self) -> Option<&Rc<String>> {
        self.source.as_ref()
    }

    pub(crate) fn display(&self) -> Option<&Rc<str>> {
        self.display.as_ref()
    }

    pub(crate) fn is_lua(&self) -> bool {
        self.is_lua
    }

    pub(crate) fn is_root(&self) -> bool {
        self.root
    }

    pub(crate) fn function(&self) -> Option<&Value> {
        self.function.as_ref()
    }

    pub(crate) fn defined(&self) -> Option<u32> {
        self.defined
    }

    pub(crate) fn last_defined(&self) -> Option<u32> {
        self.last_defined
    }
}

/// How a call expression spells its callee. The name is only materialised
/// when a library argument error has to be reworded for the call site, so a
/// successful call pays nothing but a pair of references.
enum CallSite<'a> {
    Expression(&'a Expr),
    Method(&'a [u8]),
}

/// Exact captured standard output, shared by the main chunk and every
/// coroutine of one sandbox run. `print_limit` and `max_output_bytes` are
/// enforced here so a suspended body cannot grow the stream separately.
#[derive(Default)]
pub(crate) struct Output {
    pub(crate) bytes: Vec<u8>,
    /// Newline count in `bytes`, kept in step with every append so the
    /// `print_limit` line budget stays O(1) per write.
    pub(crate) lines: usize,
    /// Set when a write would exceed `RuntimeConfig::max_output_bytes`.
    /// `conclude` turns the run into a budget failure even when a protected
    /// call swallowed the fatal error.
    pub(crate) overflowed: bool,
}

/// The suspension primitive of a running coroutine body.
///
/// The yielder is owned by the fiber frame that calls the body, and it stays
/// valid for every resume of that fiber, including while the body is parked.
/// It is stored as a raw pointer because `Interp` must not carry the
/// `Yielder` lifetime into the thread value; the pointer is only read by
/// `coroutine.yield` while the body is executing on its own stack.
#[derive(Clone, Copy)]
pub(crate) struct FiberHandle {
    pub(crate) yielder: *const corosensei::Yielder<Vec<Value>, Vec<Value>>,
}

/// How a coroutine body leaves its fiber.
pub(crate) enum CoroExit {
    /// The body returned normally.
    Return(Vec<Value>),
    /// The body raised a catchable error.
    Error(LuaError),
}

/// One stackful coroutine execution: the dormant or running body state.
///
/// The interpreter that runs the body lives inside the fiber closure, so a
/// suspended coroutine owns its per-execution frame while every context shares
/// the sandbox state through `Rc`.
pub(crate) struct Coro {
    pub(crate) fiber: corosensei::Coroutine<Vec<Value>, Vec<Value>, CoroExit>,
}

impl Coro {
    pub(crate) fn new(fork: Fork, func: Value) -> LuaResult<Coro> {
        let stack = corosensei::stack::DefaultStack::new(COROUTINE_STACK_BYTES)
            .map_err(|_| LuaError::fatal(ErrorKind::Budget, "not enough memory"))?;
        Ok(Coro {
            fiber: corosensei::Coroutine::with_stack(stack, move |yielder, args| {
                fork.run(yielder, func, args)
            }),
        })
    }
}

/// Native stack reserved for one coroutine fiber.
///
/// The call-depth gate is the semantic limit and the reservation is only its
/// safety margin. A run-sized reserve would be wasteful because a coroutine may
/// stay suspended, while the default depth needs a few MiB even in an
/// unoptimised build; this margin keeps the gate first with room to spare. Both
/// stack implementations reserve address space lazily and commit pages as the
/// body touches them, so an untouched part of the reservation costs no memory.
const COROUTINE_STACK_BYTES: usize = 16 * 1024 * 1024;

impl std::fmt::Debug for Coro {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Coro").field("done", &self.fiber.done()).finish()
    }
}

/// Everything a coroutine interpreter needs from its creator.
///
/// The fiber closure captures this value and builds the body interpreter on
/// its own stack, so the root module is owned here instead of borrowed from
/// the caller. All retained state is `'static`, which is what `Coroutine::new`
/// requires; the borrowed `Interp<'a>` only exists inside the closure body.
pub(crate) struct Fork {
    pub(crate) config: RuntimeConfig,
    pub(crate) module: Rc<Module>,
    pub(crate) source: Rc<String>,
    pub(crate) map: SourceMap,
    pub(crate) root_name: Option<Rc<String>>,
    pub(crate) root_display: Option<Rc<str>>,
    pub(crate) globals: TableRef,
    pub(crate) thread_env: TableRef,
    pub(crate) shared: SharedHandles,
}

impl Fork {
    fn run(
        self,
        yielder: &corosensei::Yielder<Vec<Value>, Vec<Value>>,
        func: Value,
        args: Vec<Value>,
    ) -> CoroExit {
        let Fork {
            config,
            module,
            source,
            map,
            root_name,
            root_display,
            globals,
            thread_env,
            shared,
        } = self;
        // The body may belong to a loaded chunk of the other dialect, which
        // enter_module selects when the function call starts. Until then the
        // root module's dialect is the one this execution context runs in.
        let luau = module.language == Language::Luau;
        let module_ref: &Module = &module;
        let mut interp = Interp {
            module: module_ref,
            config,
            globals,
            root_globals: shared.root_globals.clone(),
            nil_env: false,
            frame: Frame::root(),
            frame_envs: Vec::new(),
            active_funcs: Vec::new(),
            thread_env,
            main_func: None,
            compiled: HashMap::new(),
            source: source.clone(),
            map: map.clone(),
            line: 0,
            depth: 0,
            call_stack: Vec::new(),
            chunk: None,
            root_module: module_ref,
            root_source: source,
            root_map: map,
            root_name,
            root_display,
            luau,
            observed: BTreeMap::new(),
            watch_last: BTreeMap::new(),
            watch_broken: BTreeSet::new(),
            fiber: Some(FiberHandle { yielder: yielder as *const _ }),
            yield_barrier: 0,
            owns_sandbox: false,
            string_lib: shared.string_lib.clone(),
            type_metatables: shared.type_metatables.clone(),
            steps: shared.steps.clone(),
            resume_depth: shared.resume_depth.clone(),
            native_epoch: StdCell::new(0),
            trace: shared.trace.clone(),
            stdout: shared.stdout.clone(),
            stdout_file: shared.stdout_file.clone(),
            stdout_closed: shared.stdout_closed.clone(),
            unsupported: shared.unsupported.clone(),
            simulated: shared.simulated.clone(),
            io_reads: shared.io_reads.clone(),
            func_seq: shared.func_seq.clone(),
            thread_seq: shared.thread_seq.clone(),
            main_thread: shared.main_thread.clone(),
            current_thread: shared.current_thread.clone(),
            threads: shared.threads.clone(),
            world: shared.world.clone(),
            rng: shared.rng.clone(),
            loaded_chunks: shared.loaded_chunks.clone(),
            dumps: shared.dumps.clone(),
            shared_root: shared.shared_root.clone(),
        };
        match interp.call_value(&func, args) {
            Ok(vals) => CoroExit::Return(vals),
            Err(Flow::Error(e)) => CoroExit::Error(e),
            Err(flow) => CoroExit::Error(LuaError::new(format!(
                "unexpected control flow in coroutine body: {flow:?}"
            ))),
        }
    }
}

/// The handles every execution context of one run shares.
///
/// A coroutine fork clones this bundle; the contained `Rc`s point at the same
/// objects as the creator, so globals, the step budget, captured output and
/// the Roblox world are observed and mutated by both.
#[derive(Clone)]
pub(crate) struct SharedHandles {
    pub(crate) root_globals: TableRef,
    pub(crate) string_lib: TableRef,
    pub(crate) type_metatables: Rc<RefCell<BTreeMap<&'static str, TableRef>>>,
    pub(crate) steps: Rc<StdCell<u64>>,
    pub(crate) resume_depth: Rc<StdCell<u32>>,
    pub(crate) trace: Rc<RefCell<Trace>>,
    pub(crate) stdout: Rc<RefCell<Output>>,
    pub(crate) stdout_file: Value,
    pub(crate) stdout_closed: Rc<StdCell<bool>>,
    pub(crate) unsupported: Rc<RefCell<BTreeSet<String>>>,
    pub(crate) simulated: Rc<RefCell<BTreeSet<String>>>,
    pub(crate) io_reads: Rc<StdCell<u64>>,
    pub(crate) func_seq: Rc<StdCell<u64>>,
    pub(crate) thread_seq: Rc<StdCell<u64>>,
    pub(crate) main_thread: Rc<RefCell<Thread>>,
    pub(crate) current_thread: Rc<RefCell<Rc<RefCell<Thread>>>>,
    pub(crate) threads: Rc<RefCell<Vec<Weak<RefCell<Thread>>>>>,
    pub(crate) world: Rc<RefCell<crate::roblox::World>>,
    pub(crate) rng: Rc<RefCell<Rng>>,
    pub(crate) loaded_chunks: Rc<StdCell<u32>>,
    /// Prototypes serialised by `string.dump`, keyed by the exact bytes they
    /// produced. This is the only handle `load` has on a synthetic chunk, and
    /// it is shared so a dump can cross a coroutine boundary.
    pub(crate) dumps: Rc<RefCell<Vec<(Vec<u8>, crate::value::DumpedFunction)>>>,
    pub(crate) shared_root: Rc<RefCell<Option<Rc<Module>>>>,
}

/// The interpreter.
///
/// State is split into two groups. Everything under "shared sandbox state" is
/// reached through an `Rc` and is the same object in the main execution and in
/// every coroutine: globals, the string and type metatables, the step budget,
/// captured output, notes, the sequence counters and the Roblox world. A
/// coroutine suspension never copies those, so a body observes and mutates
/// exactly what its resumer does.
///
/// Everything else belongs to one execution context. A coroutine gets a fresh
/// frame, call stack and module cursor from `Fork::run`, and its body is
/// interpreted on its own native stack, so no `&mut Interp` reborrow survives
/// a suspension.
pub struct Interp<'a> {
    // -- per-execution state -------------------------------------------------

    pub(crate) module: &'a Module,
    pub(crate) config: RuntimeConfig,
    pub(crate) globals: TableRef,
    /// The root chunk's global table, restored when returning from a loaded
    /// chunk with a custom environment.
    pub(crate) root_globals: TableRef,
    /// The active chunk was loaded with an explicit nil environment, so every
    /// global read or write raises until a lexical _ENV rebinding replaces it.
    /// The globals field still points at the root table for internal setup code.
    pub(crate) nil_env: bool,
    pub(crate) frame: Rc<Frame>,
    /// The global environment table of every active frame, innermost last.
    /// The main chunk and each function invocation push one entry, so
    /// `getfenv(level)` can walk the live call chain independently of the
    /// lexical one in `Frame::parent`. Native functions push the thread
    /// environment because that is the environment a C function sees.
    pub(crate) frame_envs: Vec<TableRef>,
    /// The function value behind each active frame, used by `setfenv(level, t)`
    /// to persist the new environment on the function itself. Native frames
    /// have no Lua function and therefore `None`; `setfenv` refuses them.
    pub(crate) active_funcs: Vec<Option<Rc<LuaFunction>>>,
    /// The environment a C function resolves globals against, changed by
    /// `setfenv(0, t)` and returned by `getfenv(0)`.
    pub(crate) thread_env: TableRef,
    /// A stable function value for the main chunk, created when it starts so
    /// `setfenv(1, t)` can return the running chunk and `getfenv` can read it.
    pub(crate) main_func: Option<Rc<LuaFunction>>,
    pub(crate) compiled: HashMap<FuncId, Rc<Vec<Op<'a>>>>,
    pub(crate) source: Rc<String>,
    pub(crate) map: SourceMap,
    /// Source line of the operation that is currently executing, used for
    /// environment-log events so every entry carries the line the script is on.
    pub(crate) line: u32,
    pub(crate) depth: u32,
    pub(crate) call_stack: Vec<CallInfo>,
    /// The loaded chunk whose code this interpreter is currently running.
    pub(crate) chunk: Option<Rc<LoadedChunk>>,
    /// The chunk the interpreter was created for, used to re-enter it from a
    /// loaded callback.
    pub(crate) root_module: &'a Module,
    pub(crate) root_source: Rc<String>,
    pub(crate) root_map: SourceMap,
    /// Raw name of the root chunk, when the caller supplied one.
    pub(crate) root_name: Option<Rc<String>>,
    /// Printable identity of the root chunk for `short_src:line:` prefixes.
    pub(crate) root_display: Option<Rc<str>>,
    pub(crate) luau: bool,
    /// Snapshot of watched main-chunk locals, taken when the main chunk ends.
    pub(crate) observed: BTreeMap<VarId, Value>,
    /// Last exact non-negative integer written to each watched local, and the
    /// watched locals whose history already failed the monotone-exact test.
    watch_last: BTreeMap<VarId, i64>,
    watch_broken: BTreeSet<VarId>,
    /// The body this execution is running, when it is a coroutine.
    pub(crate) fiber: Option<FiberHandle>,
    /// Non-zero while script code runs where the reference refuses to
    /// suspend: the `xpcall` message handler in both dialects, and every
    /// VM-invoked metamethod in Luau (whose VM treats them as C calls, except
    /// `__call`). Every other C boundary is visible as a native frame on
    /// `call_stack`.
    pub(crate) yield_barrier: u32,
    /// True only for the interpreter that owns the run and breaks the `_G`
    /// cycle when it is dropped. A coroutine fork must not do that while the
    /// resumer is still alive.
    pub(crate) owns_sandbox: bool,

    // -- shared sandbox state ------------------------------------------------

    pub(crate) string_lib: TableRef,
    /// The metatables shared by every value of a primitive type. Lua keeps one
    /// metatable per type for numbers, booleans, functions, threads and nil,
    /// and one for every string. The string metatable is installed when the
    /// string library opens, so `getmetatable("")` reaches exactly the same
    /// live table that method lookup uses; user code may replace it through
    /// `debug.setmetatable`.
    pub(crate) type_metatables: Rc<RefCell<BTreeMap<&'static str, TableRef>>>,
    /// Operations executed by every context of the run. Counting is shared so a
    /// coroutine cannot get a fresh budget from its resumer.
    pub(crate) steps: Rc<StdCell<u64>>,
    /// Suspended resumer frames across the whole run. A resume starts a fresh
    /// execution context with its own call depth, so the per-context stack
    /// limit cannot see the resumer chain; this shared count stops a body that
    /// resumes itself from allocating fibers without bound.
    pub(crate) resume_depth: Rc<StdCell<u32>>,
    /// Monotone counter of native invocations in this execution context. A
    /// library error records the frame that raised it, so the call site can
    /// rename the diagnostic only when its own callee produced it, not a
    /// callback deeper inside. Every coroutine starts its own counter; a
    /// suspension never retargets an error across contexts.
    pub(crate) native_epoch: StdCell<u64>,
    pub(crate) trace: Rc<RefCell<Trace>>,
    /// Exact bytes written to the captured standard output.
    pub(crate) stdout: Rc<RefCell<Output>>,
    /// The `io.stdout` file value, shared by every access so identity
    /// comparisons (`io.write("") == io.stdout`) hold.
    pub(crate) stdout_file: Value,
    /// Whether `io.stdout` was closed by the script.
    pub(crate) stdout_closed: Rc<StdCell<bool>>,
    pub(crate) unsupported: Rc<RefCell<BTreeSet<String>>>,
    pub(crate) simulated: Rc<RefCell<BTreeSet<String>>>,
    /// Simulated `io.read` calls in this run. The result reports the total in
    /// its simulation set, so a rewrite that adds or removes a read cannot
    /// look identical to the verifier.
    pub(crate) io_reads: Rc<StdCell<u64>>,
    pub(crate) func_seq: Rc<StdCell<u64>>,
    pub(crate) thread_seq: Rc<StdCell<u64>>,
    /// The main thread. The reference creates one for every state, so
    /// `coroutine.running` reports it and `coroutine.status` calls it
    /// running; nothing ever schedules it.
    pub(crate) main_thread: Rc<RefCell<Thread>>,
    /// The thread whose body is executing right now. It is the main thread
    /// while no resume is in progress, and the innermost resumed coroutine
    /// otherwise. The resumer is normal until control comes back.
    pub(crate) current_thread: Rc<RefCell<Rc<RefCell<Thread>>>>,
    /// Every coroutine thread created in this run, weakly. End-of-run cleanup
    /// drops suspended fibers without executing their remaining bodies.
    pub(crate) threads: Rc<RefCell<Vec<Weak<RefCell<Thread>>>>>,
    pub(crate) world: Rc<RefCell<crate::roblox::World>>,
    pub(crate) rng: Rc<RefCell<Rng>>,
    /// Distinct chunks compiled by load/loadstring in this run.
    pub(crate) loaded_chunks: Rc<StdCell<u32>>,
    /// Prototypes serialised by `string.dump`, keyed by the exact bytes they
    /// produced.
    pub(crate) dumps: Rc<RefCell<Vec<(Vec<u8>, crate::value::DumpedFunction)>>>,
    /// The root module owned by the sandbox, filled lazily when the first
    /// coroutine needs to outlive the interpreter that was built from a borrow.
    pub(crate) shared_root: Rc<RefCell<Option<Rc<Module>>>>,
}

impl<'a> Interp<'a> {
    pub fn new(module: &'a Module, source: &str, config: RuntimeConfig) -> Self {
        let mut interp = Self::base(module, source, config);
        crate::stdlib::install(&mut interp);
        if interp.config.roblox && interp.root_module.language != Language::Lua {
            // Roblox is a Luau environment. A chunk proven to be plain Lua keeps
            // the reference globals only, so `if game then` cannot send it down
            // a Roblox path that the detected dialect cannot execute.
            crate::roblox::install(&mut interp);
        }
        // Shape the library after the optional Roblox layer so a Lua 5.1-5.4
        // chunk does not see Luau-only globals (`typeof`, `buffer`, ...) and a
        // Luau chunk does not see the Lua-only ones.
        crate::stdlib::shape_surface(&mut interp);
        if interp.root_module.language == Language::Luau {
            // A Luau sandbox freezes its library tables; Lua keeps them
            // writable.
            crate::stdlib::freeze_sandbox(&interp);
        }
        interp
    }

    /// An interpreter with no standard library installed. Loaded chunks share
    /// the caller's global table, so rebuilding the library per call would be
    /// wasted work.
    fn base(module: &'a Module, source: &str, config: RuntimeConfig) -> Self {
        let trace = Rc::new(RefCell::new(Trace::new(config.trace, config.trace_cap)));
        let globals: TableRef = Rc::new(RefCell::new(Table::new()));
        let string_lib: TableRef = Rc::new(RefCell::new(Table::new()));
        let string_metatable: TableRef = Rc::new(RefCell::new(Table::new()));
        string_metatable
            .borrow_mut()
            .set_str("__index", Value::Table(string_lib.clone()));
        let mut type_metatables = BTreeMap::new();
        type_metatables.insert("string", string_metatable);
        let world = crate::roblox::World::new();
        let source_rc = Rc::new(source.to_string());
        let map = SourceMap::new(source);
        let main_thread = Rc::new(RefCell::new(Thread::new(0, Value::Nil)));
        main_thread.borrow_mut().status = ThreadStatus::Running;
        let current_thread = Rc::new(RefCell::new(main_thread.clone()));
        let luau = module.language == Language::Luau;
        let root_name = config.chunk_name.as_ref().map(|name| Rc::new(name.clone()));
        let root_display = root_name
            .as_ref()
            .map(|name| Rc::<str>::from(chunk_id(name.as_bytes(), module.language)));
        Interp {
            module,
            config,
            globals: globals.clone(),
            root_globals: globals.clone(),
            nil_env: false,
            thread_env: globals,
            frame: Frame::root(),
            frame_envs: Vec::new(),
            active_funcs: Vec::new(),
            main_func: None,
            compiled: HashMap::new(),
            source: source_rc.clone(),
            map: map.clone(),
            line: 0,
            depth: 0,
            call_stack: Vec::new(),
            chunk: None,
            root_module: module,
            root_source: source_rc,
            root_map: map,
            root_name,
            root_display,
            luau,
            observed: BTreeMap::new(),
            watch_last: BTreeMap::new(),
            watch_broken: BTreeSet::new(),
            fiber: None,
            yield_barrier: 0,
            owns_sandbox: true,
            string_lib,
            type_metatables: Rc::new(RefCell::new(type_metatables)),
            steps: Rc::new(StdCell::new(0)),
            resume_depth: Rc::new(StdCell::new(0)),
            native_epoch: StdCell::new(0),
            trace,
            stdout: Rc::new(RefCell::new(Output::default())),
            stdout_file: Value::Nil,
            stdout_closed: Rc::new(StdCell::new(false)),
            unsupported: Rc::new(RefCell::new(BTreeSet::new())),
            simulated: Rc::new(RefCell::new(BTreeSet::new())),
            io_reads: Rc::new(StdCell::new(0)),
            func_seq: Rc::new(StdCell::new(1)),
            thread_seq: Rc::new(StdCell::new(1)),
            main_thread,
            current_thread,
            threads: Rc::new(RefCell::new(Vec::new())),
            world: Rc::new(RefCell::new(world)),
            rng: Rc::new(RefCell::new(if luau { crate::rng::default_luau() } else { crate::rng::default_lua() })),
            loaded_chunks: Rc::new(StdCell::new(0)),
            dumps: Rc::new(RefCell::new(Vec::new())),
            shared_root: Rc::new(RefCell::new(None)),
        }
    }

    /// The shared handles a coroutine fork receives.
    fn shared_handles(&self) -> SharedHandles {
        SharedHandles {
            root_globals: self.root_globals.clone(),
            string_lib: self.string_lib.clone(),
            type_metatables: self.type_metatables.clone(),
            steps: self.steps.clone(),
            resume_depth: self.resume_depth.clone(),
            trace: self.trace.clone(),
            stdout: self.stdout.clone(),
            stdout_file: self.stdout_file.clone(),
            stdout_closed: self.stdout_closed.clone(),
            unsupported: self.unsupported.clone(),
            simulated: self.simulated.clone(),
            io_reads: self.io_reads.clone(),
            func_seq: self.func_seq.clone(),
            thread_seq: self.thread_seq.clone(),
            main_thread: self.main_thread.clone(),
            current_thread: self.current_thread.clone(),
            threads: self.threads.clone(),
            world: self.world.clone(),
            rng: self.rng.clone(),
            loaded_chunks: self.loaded_chunks.clone(),
            dumps: self.dumps.clone(),
            shared_root: self.shared_root.clone(),
        }
    }

    /// The root module as an owned value, cloned once per run and shared by
    /// every coroutine created from this sandbox.
    fn root_module_owned(&self) -> Rc<Module> {
        if let Some(root) = self.shared_root.borrow().clone() {
            return root;
        }
        let root = Rc::new(self.root_module.clone());
        self.shared_root.borrow_mut().replace(root.clone());
        root
    }

    /// Create a stackful coroutine thread with the same shared sandbox state
    /// and root module as this interpreter.
    ///
    /// The body is not executed here. `coroutine.resume` switches to the fiber
    /// and the body interpreter is built inside it on the first resume.
    pub(crate) fn create_thread(&mut self, func: Value) -> LuaResult<Rc<RefCell<Thread>>> {
        let id = self.thread_seq.get();
        self.thread_seq.set(id + 1);
        let fork = Fork {
            config: self.config.clone(),
            module: self.root_module_owned(),
            source: self.root_source.clone(),
            map: self.root_map.clone(),
            root_name: self.root_name.clone(),
            root_display: self.root_display.clone(),
            globals: self.root_globals.clone(),
            thread_env: self.thread_env.clone(),
            shared: self.shared_handles(),
        };
        let thread = Rc::new(RefCell::new(Thread::new(id, func.clone())));
        thread.borrow_mut().coro = Some(Coro::new(fork, func)?);
        self.threads.borrow_mut().push(Rc::downgrade(&thread));
        Ok(thread)
    }

    /// Drop every suspended coroutine without running its remaining body.
    ///
    /// A suspended fiber holds an interpreter that owns `Rc` handles back into
    /// this sandbox, so a thread reachable from the globals would form a cycle
    /// that outlives the run. Breaking it at the end of the run keeps the
    /// documented rule: a suspended body is stored, never completed.
    fn close_threads(&mut self) {
        let threads = std::mem::take(&mut *self.threads.borrow_mut());
        for weak in threads {
            if let Some(thread) = weak.upgrade() {
                let coro = thread.borrow_mut().coro.take();
                drop(coro);
                let mut thread = thread.borrow_mut();
                if thread.status != ThreadStatus::Dead {
                    thread.status = ThreadStatus::Dead;
                    thread.dead = true;
                }
            }
        }
    }

    // -- public accessors ---------------------------------------------------

    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    pub fn module(&self) -> &'a Module {
        self.module
    }

    pub fn globals(&self) -> TableRef {
        self.globals.clone()
    }

    pub fn string_library(&self) -> TableRef {
        self.string_lib.clone()
    }

    pub fn is_luau(&self) -> bool {
        self.luau
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn line_of(&self, offset: u32) -> u32 {
        self.map.line_col(offset).0
    }

    /// Raw name, printable identity and root flag of the chunk that is
    /// currently executing.
    fn current_chunk_identity(&self) -> (Option<Rc<String>>, Option<Rc<str>>, bool) {
        match &self.chunk {
            Some(chunk) => (Some(chunk.name.clone()), Some(chunk.display.clone()), false),
            None => (self.root_name.clone(), self.root_display.clone(), true),
        }
    }

    /// Chunk identity of a function value, which may belong to a different
    /// module than the frame that is inspecting it.
    pub(crate) fn function_chunk_identity(
        &self,
        function: &Rc<LuaFunction>,
    ) -> (Option<Rc<String>>, Option<Rc<str>>, bool) {
        match &function.chunk {
            Some(chunk) => (Some(chunk.name.clone()), Some(chunk.display.clone()), false),
            None => (self.root_name.clone(), self.root_display.clone(), true),
        }
    }

    /// The module a function value was lowered from.
    pub(crate) fn function_module<'b>(&'b self, function: &'b Rc<LuaFunction>) -> &'b Module {
        match &function.chunk {
            Some(chunk) => chunk.module(),
            None => self.root_module,
        }
    }

    /// A function's definition line, resolved in its own chunk's source map.
    pub(crate) fn function_line_of(
        &self,
        function: &Rc<LuaFunction>,
        offset: u32,
    ) -> u32 {
        match &function.chunk {
            Some(chunk) => chunk.map.line_col(offset).0,
            None => self.root_map.line_col(offset).0,
        }
    }

    /// The line a debug or error surface reports. Differential verification
    /// runs the input and the rewritten output, so a root-chunk line moves
    /// legitimately; it is pinned to zero there. A loaded chunk keeps its line
    /// because rewriting never moves it.
    pub(crate) fn displayed_line(&self, line: u32, root: bool) -> u32 {
        if root && self.config.position_mode == PositionMode::CanonicalRoot {
            0
        } else {
            line
        }
    }

    /// The frame `level` entries below the top, where level zero is the
    /// native function that is asking (`debug.info` itself).
    pub(crate) fn frame_level(&self, level: usize) -> Option<&CallInfo> {
        self.call_stack.iter().rev().nth(level)
    }

    /// The position `luaL_where(level)` names from the currently running
    /// native function: level 1 is its caller. C frames count like Lua frames
    /// and have no position, which is why `pcall(error, "x", 2)` points at the
    /// frame above `pcall` while `error("x", 2)` inside a protected closure
    /// points at the C frame and yields no prefix.
    pub(crate) fn where_position(&self, level: usize) -> Option<Position> {
        if level == 0 {
            return None;
        }
        let index = self.call_stack.len().checked_sub(level + 1)?;
        let frame = self.call_stack.get(index)?;
        if !frame.is_lua || frame.line == 0 {
            return None;
        }
        let display = frame.display.clone()?;
        Some(Position { display, line: frame.line, root: frame.root })
    }

    /// The global table of the currently running function: a table installed
    /// by `setfenv` for this frame, otherwise the active module's globals.
    /// Install `table` as the global environment of the running chunk, the way
    /// `load` does when it is given an explicit environment table.
    ///
    /// The standard library stays installed but is unreachable unless the
    /// table names a member, exactly like a Lua chunk loaded with `env`.
    /// Compile-time evaluation uses this to run a loaded chunk without the
    /// host program's globals.
    pub fn set_global_environment(&mut self, table: TableRef) {
        self.globals = table.clone();
        self.root_globals = table.clone();
        self.thread_env = table;
        self.nil_env = false;
    }

    pub(crate) fn current_globals(&self) -> TableRef {
        self.frame_envs
            .last()
            .cloned()
            .unwrap_or_else(|| self.globals.clone())
    }

    /// The environment a function value resolves globals against.
    pub(crate) fn function_env(&self, f: &Rc<LuaFunction>) -> TableRef {
        if let Some(table) = f.global_env.borrow().clone() {
            return table;
        }
        match &f.chunk {
            Some(chunk) => match &chunk.env {
                LoadedEnv::Root | LoadedEnv::Nil => self.root_globals.clone(),
                LoadedEnv::Table(table) => table.clone(),
            },
            None => self.root_globals.clone(),
        }
    }

    /// Environment of the frame `level` calls out: 1 is the caller of the C
    /// function that is asking. `getfenv` and `setfenv` push their own native
    /// frame, so the queried level is always one entry below the top; this is
    /// exactly what Luau's `lua_getstack` numbering means for a C function.
    pub(crate) fn env_index_at_level(&self, level: usize) -> Option<usize> {
        let len = self.frame_envs.len();
        if level >= 1 && len >= level + 1 {
            Some(len - 1 - level)
        } else {
            None
        }
    }

    pub(crate) fn env_at_level(&self, level: usize) -> Option<TableRef> {
        self.env_index_at_level(level)
            .map(|index| self.frame_envs[index].clone())
    }

    pub fn get_global(&mut self, name: &str) -> LuaResult<Value> {
        // In the Lua dialect `_ENV` is the implicit environment upvalue, not a
        // key in the global table: reading it yields the active environment.
        // A chunk that assigns `_ENV` gets a cell seeded directly by the
        // runtime, so this path serves plain reads such as `print(_ENV)`.
        if !self.luau && name == "_ENV" {
            if self.nil_env {
                return Ok(Value::Nil);
            }
            return Ok(Value::Table(self.current_globals()));
        }
        if self.nil_env {
            return Err(lua_err("attempt to index a nil value (upvalue '_ENV')"));
        }
        // A free name is `_ENV.name`, so it honours the environment's full
        // `__index` chain. The chain may be a table (the common sandbox
        // `setmetatable({}, {__index = _G})` shape) or a function; calling a
        // table-valued `__index` would be wrong.
        let env = Value::Table(self.current_globals());
        self.get_index(&env, &Value::from_str(name))
    }

    /// Resolve a dotted path such as `string.char` in the current global
    /// table without invoking metamethods. Used to bind proven library aliases
    /// into a compile-time evaluation environment.
    pub fn global_path(&self, path: &[String]) -> Option<Value> {
        let first = path.first()?;
        let mut current = self.globals.borrow().get_str(first);
        for key in &path[1..] {
            let table = current.as_table()?;
            current = table.borrow().get_str(key);
        }
        if current.is_nil() {
            None
        } else {
            Some(current)
        }
    }

    /// Raw install into the current global table. Setup code and library
    /// registration use this: the standard library must exist before user
    /// metamethods can intercept anything.
    pub fn set_global(&mut self, name: &str, v: Value) {
        let key = LuaKey::Str(Rc::from(name.as_bytes().to_vec().into_boxed_slice()));
        self.current_globals().borrow_mut().set(key, v);
    }

    /// Store a global from running script code. A global assignment is
    /// `_ENV.name = value`, so the environment's `__newindex` chain applies
    /// exactly as it does for any other table store.
    pub fn set_global_checked(&mut self, name: &str, v: Value) -> LuaResult<()> {
        if self.nil_env {
            return Err(lua_err("attempt to index a nil value (upvalue '_ENV')"));
        }
        let env = Value::Table(self.current_globals());
        self.set_index(&env, &Value::from_str(name), v)
    }

    /// Install a native function into the global table.
    pub fn register(&mut self, name: &str, f: fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>) {
        self.set_global(name, native(name, f));
    }

    /// `luaL_checkinteger` under this dialect. Lua 5.4 rejects a number that
    /// has no exact integer representation; Luau's integer API is a C cast, so
    /// it truncates toward zero and accepts any number.
    pub fn check_int(&self, v: &Value, fname: &str, arg: usize) -> LuaResult<i64> {
        if self.luau {
            expect_int_luau(v, fname, arg)
        } else {
            expect_int(v, fname, arg)
        }
    }

    /// Install a native function into a table.
    pub fn register_in(&mut self, table: &TableRef, name: &str, f: fn(&mut Interp<'_>, Vec<Value>) -> LuaResult<Vec<Value>>) {
        table.borrow_mut().set_str(name, native(name, f));
    }

    pub fn make_table(&mut self, entries: Vec<(&str, Value)>) -> Value {
        let t = Table::new();
        let mut t = t;
        for (k, v) in entries {
            t.set_str(k, v);
        }
        Value::Table(Rc::new(RefCell::new(t)))
    }

    pub fn table_ref(&mut self, entries: Vec<(&str, Value)>) -> TableRef {
        match self.make_table(entries) {
            Value::Table(t) => t,
            _ => unreachable!(),
        }
    }

    pub fn tostring_value(&mut self, v: &Value) -> LuaResult<String> {
        if let Some(mm) = self.metamethod(v, "__tostring") {
            let r = self.call_vm_metamethod(&mm, vec![v.clone()])?;
            let first = r.into_iter().next().unwrap_or(Value::Nil);
            return match &first {
                Value::Str(s) => Ok(String::from_utf8_lossy(s).into_owned()),
                // Lua's `lua_isstring` accepts a number here and converts it,
                // so `__tostring` returning 42 yields "42", not an error.
                Value::Num(_) | Value::Int(_) => Ok(tostring(&first, self.luau)),
                _ => Err(lua_err("'__tostring' must return a string")),
            };
        }
        if self.config.stable_strings
            && matches!(
                v,
                Value::Table(_)
                    | Value::Function(_)
                    | Value::Native(_)
                    | Value::Builtin(_)
                    | Value::UserData(_)
                    | Value::Buffer(_)
                    | Value::Thread(_)
            )
        {
            // The default rendering embeds a process address. A transform that
            // needs portable text must not observe it, even indirectly (for
            // example through the length of the string).
            return Err(lua_err("value has no deterministic text"));
        }
        if matches!(v, Value::Num(n) if n.is_nan()) {
            // Every host spells NaN differently (Windows Lua prints
            // `-nan(ind)`). A value derived from that text is not portable,
            // so the run is marked as approximated.
            self.note_simulated("text of a NaN value");
        }
        let rendered = tostring(v, self.luau);
        // `luaL_tolstring` prefixes a metatable's string `__name`, when there
        // is one, before the address-only rendering (`Name: 0x...`), not
        // before the default `table: 0x...` text.
        if let Some(Value::Str(name)) = self.metamethod(v, "__name") {
            let address = rendered.rsplit(": ").next().unwrap_or(&rendered);
            return Ok(format!("{}: {}", String::from_utf8_lossy(&name), address));
        }
        Ok(rendered)
    }

    pub fn typeof_value(&mut self, v: &Value) -> String {
        match v {
            Value::UserData(u) => {
                if let UserDataKind::Instance(i) = &u.kind {
                    return i.borrow().class.clone();
                }
                u.type_name().to_string()
            }
            Value::Table(t) => {
                if let Some(mm) = t.borrow().get_metamethod("__type") {
                    if let Value::Str(s) = mm {
                        return String::from_utf8_lossy(&s).into_owned();
                    }
                }
                "table".into()
            }
            other => other.type_name().to_string(),
        }
    }

    pub fn metamethod(&self, v: &Value, name: &str) -> Option<Value> {
        match v {
            Value::Table(t) => t.borrow().get_metamethod(name),
            Value::UserData(u) => {
                if let Some(mt) = u.metatable.borrow().as_ref() {
                    let mm = mt.borrow().get_str(name);
                    if !mm.is_nil() {
                        return Some(mm);
                    }
                }
                // A vector read back from a table key has no explicit
                // metatable; its behaviour is the builtin vector one, so the
                // type metatable still applies.
                let type_mt = self.type_metatables.borrow().get(u.type_name()).cloned()?;
                let mm = type_mt.borrow().get_str(name);
                if mm.is_nil() {
                    None
                } else {
                    Some(mm)
                }
            }
            // Every value of a primitive type shares one metatable, which is
            // normally installed with the library (`string`) or by
            // `debug.setmetatable` (numbers, booleans, functions, threads, nil).
            // User code can reach it through `getmetatable` and add any
            // metamethod, so it has to be consulted for every operation.
            other => {
                let table = other.type_name();
                let mt = self.type_metatables.borrow().get(table).cloned()?;
                let mm = mt.borrow().get_str(name);
                if mm.is_nil() {
                    None
                } else {
                    Some(mm)
                }
            }
        }
    }

    /// The metatable of a value without honouring `__metatable`. This is what
    /// `getmetatable` reads before applying the protection, and what
    /// `debug.getmetatable` returns unconditionally.
    pub fn raw_metatable(&self, v: &Value) -> Option<TableRef> {
        match v {
            Value::Table(t) => t.borrow().metatable.clone(),
            Value::UserData(u) => u.metatable.borrow().clone().or_else(|| {
                self.type_metatables.borrow().get(u.type_name()).cloned()
            }),
            other => self.type_metatables.borrow().get(other.type_name()).cloned(),
        }
    }

    /// `luaL_getmetafield`: a field of the value's metatable read through
    /// ordinary indexing. Metamethod dispatch reads its field raw, but the
    /// library helpers use `lua_getfield`, so a metatable whose own `__index`
    /// supplies `__pairs` or `__metatable` is honoured.
    pub fn metafield(&mut self, v: &Value, name: &str) -> LuaResult<Option<Value>> {
        let Some(mt) = self.raw_metatable(v) else {
            return Ok(None);
        };
        let key = Value::Str(Rc::from(name.as_bytes().to_vec().into_boxed_slice()));
        let value = self.get_index(&Value::Table(mt), &key)?;
        if value.is_nil() {
            Ok(None)
        } else {
            Ok(Some(value))
        }
    }

    /// Install a metatable for a whole primitive type, or drop it when `mt` is
    /// `None`. Tables and userdata carry their own metatable and are handled by
    /// the caller.
    pub fn set_type_metatable(&mut self, table: &'static str, mt: Option<TableRef>) {
        let mut map = self.type_metatables.borrow_mut();
        match mt {
            Some(mt) => {
                map.insert(table, mt);
            }
            None => {
                map.remove(table);
            }
        }
    }

    pub fn unsupported_api(&mut self, api: &str) -> Flow {
        self.unsupported.borrow_mut().insert(api.to_string());
        self.trace.borrow_mut().note_unsupported(api);
        Flow::Error(LuaError::unsupported(api))
    }

    pub fn note_unsupported(&mut self, api: &str) {
        self.unsupported.borrow_mut().insert(api.to_string());
        self.trace.borrow_mut().note_unsupported(api);
    }

    /// Record a semantic approximation that is deliberate and documented, as
    /// opposed to an API that cannot be executed at all.
    pub fn note_simulated(&mut self, what: &str) {
        self.simulated.borrow_mut().insert(what.to_string());
    }

    /// Append bytes to the captured standard output.
    ///
    /// This is the only path into the captured stream. A write is dropped
    /// once the newline count reaches `print_limit`, preserving the old
    /// line-count capture limit, and a write that would push the stream past
    /// `RuntimeConfig::max_output_bytes` raises a fatal budget error and
    /// latches `Output::overflowed` so the run can never be verification
    /// evidence even if a protected call caught the error.
    pub(crate) fn write_stdout(&mut self, bytes: &[u8]) -> LuaResult<()> {
        if !self.config.capture_output || bytes.is_empty() {
            return Ok(());
        }
        let mut out = self.stdout.borrow_mut();
        let remaining = self.config.print_limit.saturating_sub(out.lines);
        if remaining == 0 {
            return Ok(());
        }
        // Keep whole lines: append through the newline that fills the line
        // budget and drop the rest of a multi-line write.
        let mut seen = 0usize;
        let mut take = bytes.len();
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                seen += 1;
                if seen == remaining {
                    take = index + 1;
                    break;
                }
            }
        }
        let accepted = &bytes[..take];
        if out.bytes.len().saturating_add(accepted.len()) > self.config.max_output_bytes {
            out.overflowed = true;
            return Err(Flow::Error(LuaError::fatal(
                ErrorKind::Budget,
                "output byte budget exceeded",
            )));
        }
        out.bytes.extend_from_slice(accepted);
        out.lines += accepted.iter().filter(|byte| **byte == b'\n').count();
        Ok(())
    }

    pub fn rng_next(&mut self) -> u64 {
        self.rng.borrow_mut().next_u64()
    }

    pub fn next_func_id(&mut self) -> u64 {
        let id = self.func_seq.get();
        self.func_seq.set(id + 1);
        id
    }

    /// The signature of a chunk produced by `string.dump`.
    ///
    /// The sandbox has no bytecode compiler, so a dumped chunk is a synthetic
    /// handle, not reference bytecode. It still starts with the Lua 5.4 escape
    /// byte and version marker: a script that validates the first byte of a
    /// dump sees the expected shape. The prototype id follows the signature.
    pub(crate) const DUMP_SIGNATURE: &'static [u8] = b"\x1bLuaT\x00\x19\x93\r\n\x1a\n";

    /// Serialise a closure for `string.dump` and return the opaque chunk.
    ///
    /// The bytes are stable for one prototype within a run and distinct
    /// prototypes receive distinct bytes. The prototype id is the entry's
    /// position in the dump table, so numbering can differ between runs; the
    /// chunk is an in-process handle and is never claimed to match the
    /// reference compiler's bytecode.
    pub(crate) fn dump_function(&mut self, f: &LuaFunction) -> Vec<u8> {
        let mut dumps = self.dumps.borrow_mut();
        let existing = dumps.iter().position(|(_, proto)| {
            proto.func == f.func
                && match (&proto.chunk, &f.chunk) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        });
        if let Some(index) = existing {
            return dumps[index].0.clone();
        }
        let mut bytes = Self::DUMP_SIGNATURE.to_vec();
        bytes.extend_from_slice(&(dumps.len() as u32).to_le_bytes());
        dumps.push((
            bytes.clone(),
            DumpedFunction {
                func: f.func,
                chunk: f.chunk.clone(),
                name: f.name.clone(),
            },
        ));
        bytes
    }

    /// The prototype behind a synthetic `string.dump` chunk, when this run
    /// serialised it.
    pub(crate) fn restore_dumped(&self, chunk: &[u8]) -> Option<DumpedFunction> {
        if !chunk.starts_with(Self::DUMP_SIGNATURE) {
            return None;
        }
        self.dumps
            .borrow()
            .iter()
            .find(|(bytes, _)| bytes.as_slice() == chunk)
            .map(|(_, proto)| proto.clone())
    }

    // -- execution ----------------------------------------------------------

    pub fn run(&mut self) -> ExecResult {
        self.run_with_args(Vec::new())
    }

    /// Execute the main chunk with host-provided varargs.
    pub fn run_with_args(&mut self, args: Vec<Value>) -> ExecResult {
        let started = Instant::now();
        let mut result = self.run_main_with_args(args);
        if result.is_ok() {
            if let Err(e) = self.drain_tasks() {
                result = Err(e);
            }
        }
        self.conclude(started, result)
    }

    /// Run a single lowered function directly with host arguments.
    ///
    /// Compile-time evaluation uses this to avoid a codegen, parse and lowering
    /// round trip per call. The function sees a pristine sandbox with the same
    /// limits as any other run.
    pub fn run_function_with_args(&mut self, fid: FuncId, args: Vec<Value>) -> ExecResult {
        self.run_function_with_env(fid, args, Frame::root())
    }

    /// Run a function and immediately call the one closure it returns.
    ///
    /// Compile-time factory folding uses this: the outer call is proven to
    /// return exactly one closure and the inner call observes literal
    /// arguments only. Both stages share one sandbox instance, so the returned
    /// closure keeps the environment it captured during the outer call.
    pub fn run_function_call_returned_with_env(
        &mut self,
        fid: FuncId,
        args: Vec<Value>,
        env: Rc<Frame>,
        inner_args: Vec<Value>,
    ) -> ExecResult {
        let started = Instant::now();
        let func = Value::Function(Rc::new(LuaFunction {
            id: self.next_func_id(),
            func: fid,
            env,
            global_env: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            name: None,
            chunk: None,
        }));
        let mut result = (|| {
            let returns = self.call_value(&func, args)?;
            let callee = match returns.as_slice() {
                [Value::Function(f)] => Value::Function(f.clone()),
                _ => {
                    return Err(lua_err(
                        "compile-time factory did not return exactly one closure",
                    ))
                }
            };
            self.call_value(&callee, inner_args)
        })();
        if result.is_ok() {
            if let Err(e) = self.drain_tasks() {
                result = Err(e);
            }
        }
        self.conclude(started, result)
    }

    /// Invoke a factory that returns exactly one closure, then call that
    /// closure twice in one sandbox.
    ///
    /// The calls carry separate argument lists because an inline table
    /// constructor is a fresh object each time the call site runs. Passing the
    /// same table to both calls would make a returned argument table look like
    /// persistent state. The second call is an identity probe: a certified
    /// reusable closure keeps no state between calls, so a table reachable from
    /// both result lists is persistent (a captured or factory-created constant
    /// table) and rebuilding it as a fresh constructor would change identity.
    /// The probe is best-effort: `None` means the second call failed, and the
    /// caller must not rebuild tables from the first result.
    pub fn run_function_call_returned_twice_with_env(
        &mut self,
        fid: FuncId,
        args: Vec<Value>,
        env: Rc<Frame>,
        inner_args: Vec<Value>,
        second_inner_args: Vec<Value>,
    ) -> (ExecResult, Option<Vec<Value>>) {
        let started = Instant::now();
        let func = Value::Function(Rc::new(LuaFunction {
            id: self.next_func_id(),
            func: fid,
            env,
            global_env: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            name: None,
            chunk: None,
        }));
        let mut second = None;
        let mut result = (|| {
            let returns = self.call_value(&func, args)?;
            let callee = match returns.as_slice() {
                [Value::Function(f)] => Value::Function(f.clone()),
                _ => {
                    return Err(lua_err(
                        "compile-time factory did not return exactly one closure",
                    ))
                }
            };
            let first = self.call_value(&callee, inner_args)?;
            second = self.call_value(&callee, second_inner_args).ok();
            Ok(first)
        })();
        if result.is_ok() {
            if let Err(e) = self.drain_tasks() {
                result = Err(e);
            }
        }
        (self.conclude(started, result), second)
    }

    /// Run a function whose captured upvalues live in an explicit environment.
    /// Compile-time evaluation uses this to bind proven-constant captures.
    pub fn run_function_with_env(
        &mut self,
        fid: FuncId,
        args: Vec<Value>,
        env: Rc<Frame>,
    ) -> ExecResult {
        let started = Instant::now();
        let func = Value::Function(Rc::new(LuaFunction {
            id: self.next_func_id(),
            func: fid,
            env,
            global_env: RefCell::new(None),
            captures: RefCell::new(Vec::new()),
            name: None,
            chunk: None,
        }));
        let mut result = self.call_value(&func, args);
        if result.is_ok() {
            if let Err(e) = self.drain_tasks() {
                result = Err(e);
            }
        }
        self.conclude(started, result)
    }

    fn conclude(&mut self, started: Instant, result: LuaResult<Vec<Value>>) -> ExecResult {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        // A suspended coroutine is never completed at end of run: dropping its
        // fiber releases the shared state without executing the rest of the
        // body, and breaks the globals -> thread -> fiber -> shared cycle.
        self.close_threads();
        let (status, returns, error) = match result {
            Ok(vals) => (RunStatus::Completed, vals, None),
            Err(Flow::Error(e)) => {
                if self.trace.borrow().level == TraceLevel::Full {
                    self.trace.borrow_mut().push(
                        TraceKind::Error,
                        self.line,
                        e.message.clone(),
                        None,
                    );
                }
                let status = match e.kind {
                    ErrorKind::Budget | ErrorKind::Timeout => RunStatus::BudgetExceeded,
                    ErrorKind::Cancelled => RunStatus::Cancelled,
                    ErrorKind::Unsupported => RunStatus::Unsupported,
                    _ => RunStatus::Error,
                };
                (status, Vec::new(), Some(RuntimeError::from(e)))
            }
            Err(Flow::Return(vals)) => (RunStatus::Completed, vals, None),
            Err(flow) => {
                let err = LuaError::new(format!("unexpected control flow in main chunk: {flow:?}"));
                if self.trace.borrow().level == TraceLevel::Full {
                    self.trace.borrow_mut().push(
                        TraceKind::Error,
                        self.line,
                        err.message.clone(),
                        None,
                    );
                }
                (RunStatus::Error, Vec::new(), Some(RuntimeError::from(err)))
            }
        };
        let mut simulated = self.simulated.borrow().clone();
        let io_reads = self.io_reads.get();
        if io_reads > 0 {
            simulated.insert(format!(
                "io.read called {io_reads} time(s) with empty hosted input"
            ));
        }
        let stdout = {
            let mut out = self.stdout.borrow_mut();
            let bytes = std::mem::take(&mut out.bytes);
            out.lines = 0;
            bytes
        };
        let output = display_lines(&stdout);
        let overflowed = {
            let mut out = self.stdout.borrow_mut();
            std::mem::take(&mut out.overflowed)
        };
        // A swallowed fatal budget error still disqualifies the run: a
        // truncated stream must never look like a successful comparison.
        let (status, error) = if overflowed {
            (
                RunStatus::BudgetExceeded,
                Some(RuntimeError::from(LuaError::fatal(
                    ErrorKind::Budget,
                    "output byte budget exceeded",
                ))),
            )
        } else {
            (status, error)
        };
        ExecResult {
            status,
            returns,
            stdout,
            output,
            error,
            trace: self.trace.borrow().clone(),
            steps: self.steps.get(),
            elapsed_ms,
            unsupported: self.unsupported.borrow().clone(),
            simulated,
            watched: std::mem::take(&mut self.observed),
            watched_monotone: self
                .watch_last
                .keys()
                .filter(|var| !self.watch_broken.contains(var))
                .copied()
                .collect(),
        }
    }

    fn drain_tasks(&mut self) -> LuaResult<()> {
        let mut ran = 0usize;
        loop {
            let task = self.world.borrow_mut().pop_task();
            let Some(task) = task else { break };
            let clock = self.world.borrow().clock.max(task.delay);
            self.world.borrow_mut().clock = clock;
            if ran >= 100_000 {
                return Err(LuaError::fatal(ErrorKind::Budget, "task queue budget exhausted").into());
            }
            ran += 1;
            match self.call_value(&task.func, task.args) {
                Ok(_) => {}
                Err(Flow::Error(e)) if !e.fatal => {
                    self.write_stdout(format!("[task error] {}\n", e.message).as_bytes())?;
                }
                Err(other) => return Err(other),
            }
        }
        Ok(())
    }

    /// Track the integer history of a watched local. Only a value that is an
    /// exact non-negative integer within 2^53 can keep the witness; a decrease
    /// or any other value invalidates it permanently. A reduction whose writes
    /// all satisfy this is a sum of non-negative integers every partial result
    /// of which is exact, so the final value is independent of iteration
    /// order even in the single-double number model.
    fn note_watched_write(&mut self, var: VarId, value: &Value) {
        if !self.config.watch.contains(&var) {
            return;
        }
        let n = match value {
            Value::Int(n) if *n >= 0 => *n,
            Value::Num(n)
                if *n >= 0.0
                    && n.is_finite()
                    && n.fract() == 0.0
                    && *n <= 9_007_199_254_740_992.0 =>
            {
                *n as i64
            }
            _ => {
                self.watch_broken.insert(var);
                return;
            }
        };
        if self.watch_last.get(&var).is_some_and(|previous| n < *previous) {
            self.watch_broken.insert(var);
        }
        self.watch_last.insert(var, n);
    }

    pub fn run_main(&mut self) -> LuaResult<Vec<Value>> {
        self.run_main_with_args(Vec::new())
    }

    pub fn run_main_with_args(&mut self, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        self.frame = Frame::root_with_args(args);
        // Seed the implicit Lua `_ENV` cell, when the chunk assigns it, with
        // the module environment: the root/thread table, or the table passed
        // to `load`.
        if let Some(env) = self.module.env {
            let value = if self.nil_env {
                Value::Nil
            } else {
                Value::Table(self.globals.clone())
            };
            self.frame.declare(env, value);
        }
        self.call_stack.clear();
        let (source, display, root) = self.current_chunk_identity();
        self.call_stack.push(CallInfo {
            name: "main chunk".into(),
            line: 0,
            source,
            display,
            root,
            is_lua: true,
            function: None,
            defined: Some(0),
            last_defined: Some(0),
        });
        let main = self.module.main;
        // The main chunk is a function value too: `setfenv(1, t)` returns it
        // and `getfenv` of that handle must read back the live environment.
        let handle = Rc::new(LuaFunction {
            id: self.next_func_id(),
            func: main,
            env: Frame::root(),
            global_env: RefCell::new(Some(self.globals.clone())),
            captures: RefCell::new(Vec::new()),
            name: Some("main chunk".into()),
            chunk: None,
        });
        self.main_func = Some(handle.clone());
        self.frame_envs.clear();
        self.frame_envs.push(self.globals.clone());
        self.active_funcs.clear();
        self.active_funcs.push(Some(handle));
        let ops = self.ops_for(main)?;
        let result = self.exec_ops(ops);
        self.frame_envs.pop();
        self.active_funcs.pop();
        self.call_stack.pop();
        // A tail call from the main chunk leaves its frame: the callee runs
        // after the chunk frame is gone, so its traceback does not list the
        // chunk, exactly as a replaced Lua frame behaves.
        let result = match result {
            Err(Flow::TailCall { func, args }) => self.call_value(&func, args),
            other => other,
        };
        self.observed = self
            .config
            .watch
            .iter()
            .map(|var| (*var, self.frame.get(*var as u32)))
            .collect();
        result
    }

    /// Call a closure from host code, sharing the sandbox state.
    pub fn call_host(&mut self, f: Value, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        self.call_value(&f, args)
    }

    pub fn task_step(&mut self) -> LuaResult<()> {
        self.step()
    }

    fn ops_for(&mut self, fid: FuncId) -> LuaResult<Rc<Vec<Op<'a>>>> {
        if let Some(chunk) = self.chunk.clone() {
            if let Some(ops) = chunk.ops.borrow().get(&fid) {
                return Ok(ops.clone());
            }
            let module = chunk.module();
            let f = module.function(fid);
            let mut c = Compiler::new(module, &chunk.map);
            c.block(&f.body);
            let ops = c.finish().map_err(|e| {
                let mut err = LuaError::new(e);
                err.kind = ErrorKind::Internal;
                Flow::Error(err)
            })?;
            // SAFETY: the operations borrow `module`, which the same
            // `LoadedChunk` owns. They are reachable only through that Rc and
            // the ops map is dropped before the module, so the erased lifetime
            // never outlives its referent.
            let rc: Rc<Vec<Op<'static>>> = unsafe { std::mem::transmute(Rc::new(ops)) };
            chunk.ops.borrow_mut().insert(fid, rc.clone());
            return Ok(rc);
        }
        if let Some(o) = self.compiled.get(&fid) {
            return Ok(o.clone());
        }
        let f = self.module.function(fid);
        let mut c = Compiler::new(self.module, &self.map);
        c.block(&f.body);
        let ops = c.finish().map_err(|e| {
            let mut err = LuaError::new(e);
            err.kind = ErrorKind::Internal;
            Flow::Error(err)
        })?;
        let rc = Rc::new(ops);
        self.compiled.insert(fid, rc.clone());
        Ok(rc)
    }

    pub(crate) fn step(&mut self) -> LuaResult<()> {
        let steps = self.steps.get() + 1;
        self.steps.set(steps);
        if steps >= self.config.max_steps {
            return Err(Flow::Error(LuaError::fatal(ErrorKind::Budget, "execution step budget exhausted")));
        }
        if steps & 0x3FF == 0 {
            if let Some(d) = self.config.deadline {
                if Instant::now() >= d {
                    return Err(Flow::Error(LuaError::fatal(ErrorKind::Timeout, "execution deadline exceeded")));
                }
            }
            if let Some(c) = &self.config.cancel {
                if c.load(Ordering::Relaxed) {
                    return Err(Flow::Error(LuaError::fatal(ErrorKind::Cancelled, "execution cancelled")));
                }
            }
        }
        Ok(())
    }

    fn exec_ops(&mut self, ops: Rc<Vec<Op<'a>>>) -> LuaResult<Vec<Value>> {
        let mut pc = 0usize;
        loop {
            self.step()?;
            if pc >= ops.len() {
                return Ok(Vec::new());
            }
            let op = &ops[pc];
            self.line = op.line;
            if let Some(frame) = self.call_stack.last_mut() {
                if frame.is_lua {
                    frame.line = op.line;
                }
            }
            let outcome = self.exec_op(op, &mut pc);
            match outcome {
                Ok(()) => {}
                Err(Flow::Return(vals)) => return Ok(vals),
                Err(Flow::Error(mut e)) => {
                    if e.line == 0 {
                        e.line = op.line;
                        e.column = self.map.line_col(op.span.start).1;
                    }
                    if e.traceback.is_empty() {
                        e.traceback = self.traceback();
                    }
                    if !e.settled {
                        let position = self.call_stack.last().and_then(|frame| {
                            if !frame.is_lua || frame.line == 0 {
                                return None;
                            }
                            frame.display.clone().map(|display| Position {
                                display,
                                line: frame.line,
                                root: frame.root,
                            })
                        });
                        e.settle(position, self.config.position_mode);
                    }
                    return Err(Flow::Error(e));
                }
                Err(other) => return Err(other),
            }
        }
    }

    fn exec_op(&mut self, op: &Op<'a>, pc: &mut usize) -> LuaResult<()> {
        match &op.kind {
            OpKind::Local { vars, values } => {
                for v in vars.iter() {
                    self.frame.declare(*v, Value::Nil);
                }
                let vals = self.eval_list(values)?;
                for (i, v) in vars.iter().enumerate() {
                    let val = vals.get(i).cloned().unwrap_or(Value::Nil);
                    self.note_watched_write(*v, &val);
                    if let Some(cell) = self.frame.slots.borrow().get(v) {
                        *cell.borrow_mut() = val;
                    } else {
                        self.frame.declare(*v, val);
                    }
                }
                *pc += 1;
            }
            OpKind::Assign { targets, values } => {
                // Lua evaluates the prefix expressions of the assignment
                // variables as they are parsed, before the value list. For
                // `t[f()] = g()`, f runs before g.
                let mut prepared = Vec::with_capacity(targets.len());
                for t in targets.iter() {
                    match t {
                        Place::Var(v) => {
                            let cell = match self.frame.find(*v) {
                                Some(c) => c,
                                None => self.frame.declare(*v, Value::Nil),
                            };
                            prepared.push(Target::Cell(*v, cell));
                        }
                        Place::Global(g) => prepared.push(Target::Global(g.clone())),
                        Place::Index { obj, key } => {
                            let o = self.eval(obj)?;
                            let k = self.eval(key)?;
                            prepared.push(Target::Index(o, k));
                        }
                    }
                }
                let vals = self.eval_list(values)?;
                // PUC Lua stores the targets right to left: the parser emits
                // the store for the last variable first and unwinds, so a
                // target repeated twice keeps the leftmost value. Luau
                // compiles the same statement left to right, so a duplicate
                // keeps the rightmost one. The prefix expressions above run in
                // source order in both dialects.
                let mut stores: Vec<(usize, Target)> = prepared.into_iter().enumerate().collect();
                if !self.luau {
                    stores.reverse();
                }
                for (i, target) in stores {
                    let val = vals.get(i).cloned().unwrap_or(Value::Nil);
                    match target {
                        Target::Cell(v, c) => {
                            self.note_watched_write(v, &val);
                            *c.borrow_mut() = val;
                        }
                        Target::Global(name) => self.set_global_checked(&name, val)?,
                        Target::Index(o, k) => self.set_index(&o, &k, val)?,
                    }
                }
                *pc += 1;
            }
            OpKind::ExprStmt(e) => {
                self.discard_call(e)?;
                *pc += 1;
            }
            OpKind::Return(values) => {
                // `return f(...)` and `return obj:m(...)` are proper tail
                // calls in Lua and Luau: the current frame is replaced by the
                // callee instead of stacking another one. The callee and its
                // arguments are still evaluated here, in reference order, so
                // an error before the call is positioned in this frame. A
                // parenthesised or type-asserted call lowers to `Truncate`
                // and keeps the ordinary call path, because it adjusts the
                // return list to one value.
                if values.len() == 1 {
                    match &values[0] {
                        Expr::Call { func, args } => {
                            let (f, call_args) = self.eval_call_parts(func, args)?;
                            if let Some((handler, handler_args)) =
                                self.tail_handler(&f, &call_args)
                            {
                                return Err(Flow::TailCall {
                                    func: handler,
                                    args: handler_args,
                                });
                            }
                            let vals =
                                self.call_with_site(&f, call_args, CallSite::Expression(func.as_ref()))?;
                            return Err(Flow::Return(vals));
                        }
                        Expr::MethodCall { obj, method, args } => {
                            let (f, call_args) = self.eval_method_parts(obj, method, args)?;
                            if let Some((handler, handler_args)) =
                                self.tail_handler(&f, &call_args)
                            {
                                return Err(Flow::TailCall {
                                    func: handler,
                                    args: handler_args,
                                });
                            }
                            let vals =
                                self.call_with_site(&f, call_args, CallSite::Method(method.as_slice()))?;
                            return Err(Flow::Return(vals));
                        }
                        _ => {}
                    }
                }
                let vals = self.eval_list(values)?;
                return Err(Flow::Return(vals));
            }
            OpKind::Jump(t) => *pc = *t,
            OpKind::JumpIfFalse(e, t) => {
                let v = self.eval(e)?;
                if v.truthy() {
                    *pc += 1;
                } else {
                    *pc = *t;
                }
            }
            OpKind::JumpIfTrue(e, t) => {
                let v = self.eval(e)?;
                if v.truthy() {
                    *pc = *t;
                } else {
                    *pc += 1;
                }
            }
            OpKind::NumForInit { slot, start, limit, step, .. } => {
                let start_v = self.eval(start)?;
                let limit_v = self.eval(limit)?;
                let step_v = match step {
                    Some(s) => self.eval(s)?,
                    None => Value::Int(1),
                };
                let state = match (start_v.number(), limit_v.number(), step_v.number()) {
                    (Some(Number::Int(a)), Some(Number::Int(b)), Some(Number::Int(c))) => {
                        if c == 0 {
                            return Err(lua_err("'for' step is zero"));
                        }
                        IterState::Num { value: a, limit: b, step: c, first: true }
                    }
                    (Some(a), Some(b), Some(c)) => {
                        let (a, b, c) = (a.as_f64(), b.as_f64(), c.as_f64());
                        if c == 0.0 {
                            return Err(lua_err("'for' step is zero"));
                        }
                        IterState::NumF { value: a, limit: b, step: c, first: true }
                    }
                    _ => {
                        return Err(lua_err("'for' initial value must be a number"));
                    }
                };
                self.frame.set_iter(*slot, state);
                *pc += 1;
            }
            OpKind::NumForNext { slot, var, exit } => {
                let mut iters = self.frame.iters.borrow_mut();
                let state = &mut iters[*slot];
                let mut done = false;
                let next_val = match state {
                    IterState::Num { value, limit, step, first } => {
                        if *first {
                            *first = false;
                        } else {
                            match value.checked_add(*step) {
                                Some(v) => *value = v,
                                None => done = true,
                            }
                        }
                        let active = if *step > 0 { *value <= *limit } else { *value >= *limit };
                        done |= !active;
                        Value::Int(*value)
                    }
                    IterState::NumF { value, limit, step, first } => {
                        if *first {
                            *first = false;
                        } else {
                            *value += *step;
                        }
                        let active = if *step > 0.0 { *value <= *limit } else { *value >= *limit };
                        done |= !active;
                        Value::Num(*value)
                    }
                    _ => {
                        done = true;
                        Value::Nil
                    }
                };
                drop(iters);
                if done {
                    *pc = *exit;
                } else {
                    self.frame.declare(*var, next_val);
                    *pc += 1;
                }
            }
            OpKind::GenForInit { slot, exprs, .. } => {
                let mut vals = self.eval_list(exprs)?;
                // Luau generalized iteration accepts a table directly and
                // honours an __iter metamethod. Classic Lua requires all three
                // iterator values, so this branch is language gated.
                let mut direct_table = None;
                if self.luau && exprs.len() == 1 {
                    if let Value::Table(tab) = vals.first().cloned().unwrap_or(Value::Nil) {
                        let iter_mm = { tab.borrow().get_metamethod("__iter") };
                        match iter_mm {
                            Some(mm) => {
                                let mut r =
                                    self.call_vm_metamethod(&mm, vec![Value::Table(tab.clone())])?;
                                while r.len() < 3 {
                                    r.push(Value::Nil);
                                }
                                r.truncate(3);
                                vals = r;
                            }
                            None => direct_table = Some(tab),
                        }
                    }
                }
                if let Some(tab) = direct_table {
                    self.frame.set_iter(
                        *slot,
                        IterState::Table { table: tab, key: Value::Nil },
                    );
                } else {
                    while vals.len() < 3 {
                        vals.push(Value::Nil);
                    }
                    self.frame.set_iter(
                        *slot,
                        IterState::Gen {
                            func: vals[0].clone(),
                            state: vals[1].clone(),
                            control: vals[2].clone(),
                        },
                    );
                }
                *pc += 1;
            }
            OpKind::GenForNext { slot, vars, exit } => {
                let direct = {
                    let iters = self.frame.iters.borrow();
                    match &iters[*slot] {
                        IterState::Table { table, key } => Some((table.clone(), key.clone())),
                        _ => None,
                    }
                };
                if let Some((table, key)) = direct {
                    match table.borrow().next_key(&key)? {
                        Some((next_key, value)) => {
                            if let IterState::Table { key, .. } =
                                &mut self.frame.iters.borrow_mut()[*slot]
                            {
                                *key = next_key.clone();
                            }
                            let results = [next_key, value];
                            for (i, var) in vars.iter().enumerate() {
                                let val = results.get(i).cloned().unwrap_or(Value::Nil);
                                self.frame.declare(*var, val);
                            }
                            *pc += 1;
                        }
                        None => *pc = *exit,
                    }
                    return Ok(());
                }
                let (f, s, ctrl) = {
                    let iters = self.frame.iters.borrow();
                    match &iters[*slot] {
                        IterState::Gen { func, state, control } => (func.clone(), state.clone(), control.clone()),
                        _ => (Value::Nil, Value::Nil, Value::Nil),
                    }
                };
                let results = self.call_value(&f, vec![s, ctrl])?;
                let first = results.first().cloned().unwrap_or(Value::Nil);
                if first.is_nil() {
                    *pc = *exit;
                } else {
                    if let IterState::Gen { control, .. } = &mut self.frame.iters.borrow_mut()[*slot] {
                        *control = first;
                    }
                    for (i, v) in vars.iter().enumerate() {
                        let val = results.get(i).cloned().unwrap_or(Value::Nil);
                        self.frame.declare(*v, val);
                    }
                    *pc += 1;
                }
            }
        }
        Ok(())
    }

    fn discard_call(&mut self, e: &'a Expr) -> LuaResult<()> {
        match e {
            Expr::Call { .. } | Expr::MethodCall { .. } => {
                let _ = self.eval_multi(e)?;
                Ok(())
            }
            _ => {
                let _ = self.eval(e)?;
                Ok(())
            }
        }
    }

    // -- expressions --------------------------------------------------------

    pub(crate) fn eval(&mut self, e: &'a Expr) -> LuaResult<Value> {
        self.step()?;
        match e {
            Expr::Const(lit) => Ok(literal_value(lit)),
            Expr::Var(v) => {
                let cell = self.frame.find(*v);
                match cell {
                    Some(c) => Ok(c.borrow().clone()),
                    None => Ok(Value::Nil),
                }
            }
            Expr::Global(name) => {
                if self.trace.borrow().level == TraceLevel::Full {
                    self.trace.borrow_mut().push(TraceKind::GlobalRead, self.line, name.clone(), None);
                }
                self.get_global(name)
            }
            Expr::Index(obj, key) => {
                let o = self.eval(obj)?;
                let k = self.eval(key)?;
                let origin = self.index_origin(obj);
                let value = self.get_index_at(&o, &k, origin)?;
                // A read that produces nil is ordinary Lua, but when the nil is
                // indexed next, the missing key is the cause. A VM resolves its
                // classes through a copied environment table, so this event is
                // the only place that names which entry was absent.
                if value.is_nil() {
                    let level = self.trace.borrow().level;
                    match level {
                        TraceLevel::Full => {
                            let key = match &k {
                                Value::Str(s) => format!("'{}'", String::from_utf8_lossy(s)),
                                Value::Int(n) => n.to_string(),
                                Value::Num(n) => n.to_string(),
                                other => other.type_name().to_string(),
                            };
                            self.trace.borrow_mut().push(
                                TraceKind::TableRead,
                                self.line,
                                format!("{key} -> nil"),
                                None,
                            );
                        }
                        TraceLevel::Summary => self.trace.borrow_mut().counters.table_reads += 1,
                        TraceLevel::Off => {}
                    }
                }
                Ok(value)
            }
            Expr::Call { .. } | Expr::MethodCall { .. } => {
                let mut vals = self.eval_multi(e)?;
                Ok(if vals.is_empty() { Value::Nil } else { vals.remove(0) })
            }
            Expr::Closure(fid) => {
                let name = self.module.function(*fid).name.clone();
                self.trace.borrow_mut().counters.closures += 1;
                // Snapshot the visible cells now. A loop iteration declares a
                // fresh cell for its control/local variables, so resolving
                // them through `env` at call time would see the last
                // iteration instead of the one this closure was created in.
                //
                // Every visible cell is kept, not only this function's own
                // upvalues: an intermediate closure must ferry the cell that a
                // deeper nested function captures, and the deeper function is
                // created when the intermediate one runs.
                let captures = self.capture_cells();
                // A closure inherits the environment of the function that
                // creates it. Store a strong table only when it differs from
                // the module globals, so a surviving closure does not pin the
                // whole standard library; `None` resolves through the chunk.
                let global_env = match self.frame_envs.last().cloned() {
                    Some(table) if !Rc::ptr_eq(&table, &self.globals) => Some(table),
                    _ => None,
                };
                Ok(Value::Function(Rc::new(LuaFunction {
                    id: self.next_func_id(),
                    func: *fid,
                    env: self.frame.clone(),
                    global_env: RefCell::new(global_env),
                    captures: RefCell::new(captures),
                    name,
                    chunk: self.chunk.clone(),
                })))
            }
            Expr::Table(entries) => self.eval_table(entries),
            Expr::Binary { op, lhs, rhs } => match op {
                BinOp::And => {
                    let l = self.eval(lhs)?;
                    if !l.truthy() {
                        Ok(l)
                    } else {
                        self.eval(rhs)
                    }
                }
                BinOp::Or => {
                    let l = self.eval(lhs)?;
                    if l.truthy() {
                        Ok(l)
                    } else {
                        self.eval(rhs)
                    }
                }
                _ => {
                    let l = self.eval(lhs)?;
                    let r = self.eval(rhs)?;
                    self.binary(*op, &l, &r)
                }
            },
            Expr::Unary { op, operand } => {
                let v = self.eval(operand)?;
                self.unary(*op, &v)
            }
            Expr::FastPow { base, kind } => {
                let value = self.eval(base)?;
                // `LOP_POWK` takes the multiplication shortcut only when the
                // base is already a number. A string base is coerced and a
                // table dispatches `__pow`, both through the ordinary `pow`
                // path with the numeric exponent.
                if matches!(value, Value::Int(_) | Value::Num(_)) {
                    let x = value.as_f64().unwrap_or(f64::NAN);
                    let result = match kind {
                        FastPowKind::Square => x * x,
                        FastPowKind::Cube => x * x * x,
                        FastPowKind::Sqrt => x.sqrt(),
                    };
                    Ok(Value::Num(result))
                } else {
                    let exponent = Value::Num(kind.exponent_value());
                    self.arith(BinOp::Pow, &value, &exponent)
                }
            }
            Expr::Truncate(inner) => self.eval(inner),
            Expr::Vararg => Ok(self.frame.varargs.first().cloned().unwrap_or(Value::Nil)),
            Expr::IfExpr { cond, then_body, else_body } => {
                let c = self.eval(cond)?;
                if c.truthy() {
                    self.eval(then_body)
                } else {
                    self.eval(else_body)
                }
            }
            Expr::Interp(parts) => {
                let mut out = Vec::new();
                for p in parts {
                    match p {
                        InterpPartIr::Str(s) => out.extend_from_slice(s),
                        InterpPartIr::Expr(e) => {
                            let v = self.eval(e)?;
                            let s = self.tostring_value(&v)?;
                            out.extend_from_slice(s.as_bytes());
                        }
                    }
                }
                self.trace.borrow_mut().counters.strings += 1;
                Ok(Value::str(out))
            }
            Expr::TypeAssert(inner, _) => self.eval(inner),
        }
    }

    pub(crate) fn eval_multi(&mut self, e: &'a Expr) -> LuaResult<Vec<Value>> {
        match e {
            Expr::Call { func, args } => {
                let (f, call_args) = self.eval_call_parts(func, args)?;
                self.call_with_site(&f, call_args, CallSite::Expression(func.as_ref()))
            }
            Expr::MethodCall { obj, method, args } => {
                let (f, call_args) = self.eval_method_parts(obj, method, args)?;
                self.call_with_site(&f, call_args, CallSite::Method(method.as_slice()))
            }
            Expr::Vararg => Ok(self.frame.varargs.clone()),
            _ => Ok(vec![self.eval(e)?]),
        }
    }

    /// Evaluate the callee and the arguments of a direct call without invoking
    /// it. A proper tail call uses this so its frame can be replaced by the
    /// callee's frame after both sides are evaluated in reference order.
    fn eval_call_parts(
        &mut self,
        func: &'a Expr,
        args: &'a [Expr],
    ) -> LuaResult<(Value, Vec<Value>)> {
        let f = self.eval(func)?;
        let call_args = self.eval_list(args)?;
        Ok((f, call_args))
    }

    /// Evaluate a method receiver, the method value and the arguments without
    /// invoking the method. The receiver is prepended exactly as a normal
    /// method call does.
    fn eval_method_parts(
        &mut self,
        obj: &'a Expr,
        method: &[u8],
        args: &'a [Expr],
    ) -> LuaResult<(Value, Vec<Value>)> {
        let o = self.eval(obj)?;
        let key = Value::Str(Rc::from(method.to_vec().into_boxed_slice()));
        let origin = self.index_origin(obj);
        let f = self.get_index_at(&o, &key, origin)?;
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(o);
        call_args.extend(self.eval_list(args)?);
        Ok((f, call_args))
    }

    pub(crate) fn eval_list(&mut self, exprs: &'a [Expr]) -> LuaResult<Vec<Value>> {
        let mut out = Vec::with_capacity(exprs.len().max(1));
        for (i, e) in exprs.iter().enumerate() {
            if i + 1 == exprs.len() {
                if matches!(e, Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg) {
                    out.extend(self.eval_multi(e)?);
                } else {
                    out.push(self.eval(e)?);
                }
            } else {
                out.push(self.eval(e)?);
            }
        }
        Ok(out)
    }

    fn eval_table(&mut self, entries: &'a [TableEntry]) -> LuaResult<Value> {
        // Every field expression is evaluated in source order before any field
        // is stored. The constructor's table is not reachable while it is being
        // built, so moving the stores after the evaluations is unobservable,
        // and it keeps error order exact.
        enum Field {
            List(Value),
            Key(Value, Value),
        }
        fn write_list_field(table: &mut Table, index: usize, value: Value) {
            if table.array.len() <= index {
                table.array.resize(index + 1, Value::Nil);
            }
            table.array[index] = value;
        }
        fn flush_list_fields(table: &mut Table, pending: &mut Vec<(usize, Value)>) {
            for (index, value) in pending.drain(..) {
                write_list_field(table, index, value);
            }
        }
        let mut fields: Vec<Field> = Vec::with_capacity(entries.len());
        // A list field is a positional entry; Lua sizes the array part to the
        // number of list fields, so a nil hole still counts toward the border.
        let mut array_index = 0i64;
        for (i, entry) in entries.iter().enumerate() {
            match entry {
                TableEntry::Value(e) => {
                    let is_last = i + 1 == entries.len();
                    if is_last && matches!(e, Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg) {
                        for v in self.eval_multi(e)? {
                            array_index += 1;
                            fields.push(Field::List(v));
                        }
                    } else {
                        let v = self.eval(e)?;
                        array_index += 1;
                        fields.push(Field::List(v));
                    }
                }
                TableEntry::Named { name, value } => {
                    let v = self.eval(value)?;
                    fields.push(Field::Key(
                        Value::Str(Rc::from(name.clone().into_boxed_slice())),
                        v,
                    ));
                }
                TableEntry::Indexed { key, value } => {
                    let k = self.eval(key)?;
                    let v = self.eval(value)?;
                    fields.push(Field::Key(k, v));
                }
            }
        }
        self.trace.borrow_mut().counters.tables += 1;
        if array_index as usize > self.config.max_table_entries {
            return Err(Flow::Error(LuaError::fatal(ErrorKind::Budget, "table entry budget exceeded")));
        }
        let t = Rc::new(RefCell::new(Table::new()));
        t.borrow_mut().array.resize(array_index as usize, Value::Nil);
        // The assignment order of a constructor is not the evaluation order.
        // PUC Lua buffers list fields in batches of 50 and flushes a batch just
        // before the field that follows it, so a keyed field can be overwritten
        // by an earlier list field. Luau assigns in source order, so a keyed
        // field after a list field wins. The sandbox must reproduce the dialect
        // the verifier is checking, or it can accept a rewrite the reference
        // interpreter disproves.
        const LFIELDS_PER_FLUSH: usize = 50;
        let mut pending: Vec<(usize, Value)> = Vec::new();
        let mut next = 0usize;
        for field in fields {
            if !self.luau && pending.len() == LFIELDS_PER_FLUSH {
                flush_list_fields(&mut t.borrow_mut(), &mut pending);
            }
            match field {
                Field::List(v) => {
                    if self.luau {
                        write_list_field(&mut t.borrow_mut(), next, v);
                    } else {
                        pending.push((next, v));
                    }
                    next += 1;
                }
                Field::Key(k, v) => {
                    let key = match LuaKey::from_value(&k) {
                        Some(key) => key,
                        None => return Err(lua_err("table index is nil")),
                    };
                    if t.borrow().len_hint() >= self.config.max_table_entries {
                        return Err(Flow::Error(LuaError::fatal(ErrorKind::Budget, "table entry budget exceeded")));
                    }
                    // A nil keyed field removes the key, exactly like a
                    // statement; a later list flush may store over it.
                    t.borrow_mut().set(key, v);
                }
            }
        }
        flush_list_fields(&mut t.borrow_mut(), &mut pending);
        Ok(Value::Table(t))
    }

    // -- calls --------------------------------------------------------------

    /// Whether the current `yield` call sits behind a native frame that
    /// cannot pass the suspension to its caller.
    ///
    /// The reference only allows a yield across a C function that installed a
    /// continuation; `pcall` and `xpcall` are the standard library's two.
    /// A native library callback (a `table.sort` comparator, a `gsub`
    /// replacement, a metamethod reached from a host routine) is a hard
    /// boundary. The innermost frame is the `yield` call itself, which
    /// `call_value` pushed before entering it.
    pub(crate) fn yield_across_native_boundary(&self) -> bool {
        self.call_stack
            .iter()
            .rev()
            .skip(1)
            .any(|frame| !frame.is_lua && frame.name != "pcall" && frame.name != "xpcall")
    }

    /// Call a metamethod the way the virtual machine does.
    ///
    /// Luau's VM refuses a yield across every metamethod it invokes except
    /// `__call`, which is dispatched as an ordinary call. Lua's VM allows a
    /// yield through its own metamethod calls, so only the Luau dialect takes
    /// the barrier. A metamethod reached from a native library routine is
    /// already a native boundary on `call_stack`.
    fn call_vm_metamethod(&mut self, f: &Value, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        if !self.luau {
            return self.call_value(f, args);
        }
        self.yield_barrier += 1;
        let result = self.call_value(f, args);
        self.yield_barrier -= 1;
        result
    }

    pub(crate) fn call_value(&mut self, f: &Value, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        match f {
            Value::Function(lf) => self.call_lua(lf, args),
            Value::Native(nf) => {
                let epoch = self.native_epoch.get() + 1;
                self.native_epoch.set(epoch);
                let argc = args.len();
                if self.depth >= self.config.max_depth {
                    self.note_simulated("sandbox stack limit reached");
                    return Err(Flow::Error(LuaError::stack_overflow()));
                }
                self.depth += 1;
                self.call_stack.push(CallInfo {
                    name: nf.name.to_string(),
                    line: self.line,
                    source: None,
                    display: None,
                    root: false,
                    is_lua: false,
                    function: Some(f.clone()),
                    defined: None,
                    last_defined: None,
                });
                self.trace.borrow_mut().push(TraceKind::Call, self.line, nf.name.to_string(), Some(self.depth));
                self.frame_envs.push(self.thread_env.clone());
                self.active_funcs.push(None);
                let position = self.where_position(1);
                let result = (nf.func)(self, args);
                self.frame_envs.pop();
                self.active_funcs.pop();
                self.call_stack.pop();
                self.depth -= 1;
                match result {
                    Ok(v) => {
                        self.trace.borrow_mut().push(TraceKind::Return, self.line, nf.name.to_string(), None);
                        Ok(v)
                    }
                    Err(Flow::Error(mut e)) => {
                        if e.native_epoch == 0 {
                            e.native_epoch = epoch;
                        }
                        // A library diagnostic is finished at the native
                        // boundary, where the argument count is still known.
                        // Luau words the same check as an invalid or missing
                        // argument and names the function without its module
                        // prefix; the rewrite is idempotent, so a message that
                        // already crossed an inner native is left alone.
                        if self.luau {
                            e.luau_argument_error(argc);
                        }
                        if e.traceback.is_empty() {
                            e.traceback = self.traceback();
                        }
                        e.settle(position, self.config.position_mode);
                        Err(Flow::Error(e))
                    }
                    Err(other) => Err(other),
                }
            }
            Value::Builtin(bf) => {
                let epoch = self.native_epoch.get() + 1;
                self.native_epoch.set(epoch);
                let argc = args.len();
                if self.depth >= self.config.max_depth {
                    self.note_simulated("sandbox stack limit reached");
                    return Err(LuaError::stack_overflow().into());
                }
                self.depth += 1;
                self.call_stack.push(CallInfo {
                    name: bf.name.to_string(),
                    line: 0,
                    source: None,
                    display: None,
                    root: false,
                    is_lua: false,
                    function: Some(f.clone()),
                    defined: None,
                    last_defined: None,
                });
                self.trace.borrow_mut().counters.stdlib_calls += 1;
                self.frame_envs.push(self.thread_env.clone());
                self.active_funcs.push(None);
                let position = self.where_position(1);
                let mut state = bf.state.borrow_mut();
                let result = (bf.func)(self, &mut state, args);
                drop(state);
                self.frame_envs.pop();
                self.active_funcs.pop();
                self.call_stack.pop();
                self.depth -= 1;
                match result {
                    Ok(v) => Ok(v),
                    Err(Flow::Error(mut e)) => {
                        if e.native_epoch == 0 {
                            e.native_epoch = epoch;
                        }
                        // Builtins produce argument diagnostics the same way
                        // natives do, so Luau needs the same rewrite.
                        if self.luau {
                            e.luau_argument_error(argc);
                        }
                        if e.traceback.is_empty() {
                            e.traceback = self.traceback();
                        }
                        e.settle(position, self.config.position_mode);
                        Err(Flow::Error(e))
                    }
                    Err(other) => Err(other),
                }
            }
            Value::Table(t) => {
                let mm = t.borrow().get_metamethod("__call");
                match mm {
                    Some(mm) => {
                        let mut full = Vec::with_capacity(args.len() + 1);
                        full.push(f.clone());
                        full.extend(args);
                        self.call_value(&mm, full)
                    }
                    None => Err(lua_err(format!("attempt to call a {} value", self.obj_type_name(f)))),
                }
            }
            Value::UserData(u) => {
                let mm = u.metatable.borrow().as_ref().map(|mt| mt.borrow().get_str("__call"));
                match mm {
                    Some(mm) if !mm.is_nil() => {
                        let mut full = Vec::with_capacity(args.len() + 1);
                        full.push(f.clone());
                        full.extend(args);
                        self.call_value(&mm, full)
                    }
                    _ => Err(lua_err(format!("attempt to call a {} value", self.obj_type_name(f)))),
                }
            }
            _ => Err(lua_err(format!("attempt to call a {} value", self.obj_type_name(f)))),
        }
    }


    /// Invoke a call expression and, when the callee itself raised a library
    /// argument error, rename it for the spelling the source used. A nested
    /// error keeps its own call site because its epoch is newer.
    fn call_with_site(
        &mut self,
        f: &Value,
        args: Vec<Value>,
        site: CallSite<'a>,
    ) -> LuaResult<Vec<Value>> {
        let epoch = self.native_epoch.get() + 1;
        let argc = args.len();
        match self.call_value(f, args) {
            Ok(values) => Ok(values),
            Err(Flow::Error(mut e)) => {
                // Luau is already finished at the native boundary. Lua names
                // the call site and does not count a method's receiver, and
                // only this path knows how the callee was spelled.
                if !self.luau
                    && e.native_epoch == epoch
                    && matches!(f, Value::Native(_) | Value::Builtin(_))
                {
                    let (label, method) = match site {
                        CallSite::Expression(func) => (self.call_site_label(func), false),
                        CallSite::Method(name) => (
                            Some(String::from_utf8_lossy(name).into_owned()),
                            true,
                        ),
                    };
                    let name = label
                        .or_else(|| self.global_func_name(f))
                        .unwrap_or_else(|| "?".to_string());
                    e.retarget_argument_error(&name, method, argc);
                }
                Err(Flow::Error(e))
            }
            Err(other) => Err(other),
        }
    }

    /// The name Lua reports for a direct callee: a local or upvalue variable,
    /// a global, or the literal field of an index expression. Any other
    /// expression has no name, so the reference falls back to the function's
    /// global name.
    fn call_site_label(&self, func: &Expr) -> Option<String> {
        match func {
            Expr::Var(v) => Some(self.module.var(*v).name.clone()),
            Expr::Global(name) => Some(name.clone()),
            Expr::Index(_, key) => match key.as_ref() {
                Expr::Const(Literal::Str(field)) => {
                    Some(String::from_utf8_lossy(field).into_owned())
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The name the reference finds for a C function called without a
    /// call-site name: its entry in the global table, or a field of one of the
    /// library tables. `pushglobalfuncname` searches the loaded module table,
    /// so the lookup is one level deep and returns `module.function` for a
    /// module, or the bare name for a base-library global.
    pub(crate) fn global_func_name(&self, f: &Value) -> Option<String> {
        let globals = self.globals.borrow();
        let entries = globals.entries();
        for (key, value) in &entries {
            if let Value::Str(name) = key {
                if value.raw_eq(f) {
                    return Some(String::from_utf8_lossy(name).into_owned());
                }
            }
        }
        for (key, value) in &entries {
            let (Value::Str(name), Value::Table(library)) = (key, value) else {
                continue;
            };
            for (field, member) in library.borrow().entries() {
                if let Value::Str(field) = field {
                    if member.raw_eq(f) {
                        return Some(format!(
                            "{}.{}",
                            String::from_utf8_lossy(name),
                            String::from_utf8_lossy(&field)
                        ));
                    }
                }
            }
        }
        None
    }

    /// Switch the interpreter to a module while a function call runs.
    ///
    /// One interpreter owns the sandbox, so a callback passed from the root
    /// chunk into loaded code (or the other way around) executes against its
    /// own module instead of being interpreted with the wrong function table.
    fn enter_module(&mut self, target: Option<Rc<LoadedChunk>>) -> SavedModule<'a> {
        let saved = SavedModule {
            module: self.module,
            source: self.source.clone(),
            map: self.map.clone(),
            globals: self.globals.clone(),
            nil_env: self.nil_env,
            luau: self.luau,
            chunk: self.chunk.clone(),
        };
        match target {
            Some(chunk) => {
                // SAFETY: the chunk is moved into `self.chunk` below and stays
                // alive while `self.module` points into it. `leave_module`
                // always restores a module owned either by the caller's root
                // borrow or by another live chunk.
                let module: &'a Module = unsafe { &*(chunk.module() as *const Module) };
                self.module = module;
                self.source = chunk.source.clone();
                self.map = chunk.map.clone();
                self.nil_env = matches!(&chunk.env, LoadedEnv::Nil);
                self.globals = match &chunk.env {
                    LoadedEnv::Root | LoadedEnv::Nil => self.root_globals.clone(),
                    LoadedEnv::Table(table) => table.clone(),
                };
                self.luau = module.language == Language::Luau;
                self.chunk = Some(chunk);
            }
            None => {
                self.module = self.root_module;
                self.source = self.root_source.clone();
                self.map = self.root_map.clone();
                self.nil_env = false;
                self.globals = self.root_globals.clone();
                self.luau = self.root_module.language == Language::Luau;
                self.chunk = None;
            }
        }
        saved
    }

    fn leave_module(&mut self, saved: SavedModule<'a>) {
        self.module = saved.module;
        self.source = saved.source;
        self.map = saved.map;
        self.globals = saved.globals;
        self.nil_env = saved.nil_env;
        self.luau = saved.luau;
        self.chunk = saved.chunk;
    }

    /// Every cell visible from the current frame, innermost first. VarIds are
    /// globally unique, so a flat snapshot is unambiguous.
    fn capture_cells(&self) -> Vec<(VarId, Cell)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut frame = Some(self.frame.clone());
        while let Some(f) = frame {
            for (id, cell) in f.slots.borrow().iter() {
                // A callee frame is seeded with its closure's captures, so the
                // same VarId can occur again in an ancestor frame (with a newer
                // cell from a loop iteration). The innermost binding wins.
                if seen.insert(*id) {
                    out.push((*id, cell.clone()));
                }
            }
            frame = f.parent.clone();
        }
        out
    }

    /// Whether a function value belongs to the chunk this interpreter is
    /// currently executing. A tail call may only replace the frame when both
    /// sides run the same module (and therefore the same compiled operations);
    /// a cross-chunk target is entered through the ordinary call path, which
    /// switches the module first.
    fn same_module(&self, lf: &Rc<LuaFunction>) -> bool {
        match (&lf.chunk, &self.chunk) {
            (Some(target), Some(active)) => Rc::ptr_eq(target, active),
            (None, None) => true,
            _ => false,
        }
    }

    /// Whether a value is a Lua closure whose body the current `exec_ops`
    /// loop can execute without switching modules.
    fn is_local_function(&self, value: &Value) -> bool {
        match value {
            Value::Function(lf) => self.same_module(lf),
            _ => false,
        }
    }

    /// The `__call` handler of a callable value, read exactly as the ordinary
    /// call path reads it.
    fn call_handler(&self, value: &Value) -> Option<Value> {
        match value {
            Value::Table(t) => t.borrow().get_metamethod("__call"),
            Value::UserData(u) => u.metatable.borrow().as_ref().and_then(|mt| {
                let handler = mt.borrow().get_str("__call");
                if handler.is_nil() { None } else { Some(handler) }
            }),
            _ => None,
        }
    }

    /// Follow `__call` handlers from a callable target to the value a call
    /// would enter, prepending each callable as the ordinary call path does.
    /// `None` means no handler was resolved, so the target is not callable and
    /// the ordinary call path reports it. The chain is bounded: a target that
    /// keeps resolving to callable values is left to that path.
    fn resolve_call_handler(&self, f: &Value, args: &[Value]) -> Option<(Value, Vec<Value>)> {
        let mut callee = f.clone();
        let mut call_args = args.to_vec();
        let mut resolved = false;
        for _ in 0..64 {
            let Some(handler) = self.call_handler(&callee) else {
                return resolved.then_some((callee, call_args));
            };
            let mut full = Vec::with_capacity(call_args.len() + 1);
            full.push(callee);
            full.extend(call_args);
            callee = handler;
            call_args = full;
            resolved = true;
        }
        resolved.then_some((callee, call_args))
    }

    /// The local Lua closure a tail call would enter for `f`, with the
    /// arguments the ordinary call path would pass it. A callable table or
    /// userdata resolves through its `__call` handlers, exactly as a direct
    /// call does, so `return t(...)` replaces the frame when the handler is a
    /// closure of this chunk. `None` means the ordinary path must run the
    /// call: the value is not callable, or it resolves to something that is
    /// not a local closure.
    fn tail_handler(&self, f: &Value, args: &[Value]) -> Option<(Value, Vec<Value>)> {
        if self.is_local_function(f) {
            return Some((f.clone(), args.to_vec()));
        }
        match f {
            Value::Table(_) | Value::UserData(_) => {
                let (handler, handler_args) = self.resolve_call_handler(f, args)?;
                self.is_local_function(&handler)
                    .then_some((handler, handler_args))
            }
            _ => None,
        }
    }

    fn call_lua(&mut self, lf: &Rc<LuaFunction>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        if self.same_module(lf) {
            return self.call_lua_active(lf, args);
        }
        let saved = self.enter_module(lf.chunk.clone());
        let result = self.call_lua_active(lf, args);
        self.leave_module(saved);
        result
    }

    fn call_lua_active(&mut self, lf: &Rc<LuaFunction>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
        let mut current = lf.clone();
        let mut current_args = args;
        // A proper tail call replaces the calling frame, so the loop below
        // reuses this native frame for every link of a tail-recursive chain.
        // The depth counter is decremented when the old frame is popped and
        // incremented again for the replacement, so a tail call never grows
        // the call stack and the budget only measures frames that are truly
        // nested.
        loop {
            if self.depth >= self.config.max_depth {
                self.note_simulated("sandbox stack limit reached");
                let mut error = LuaError::stack_overflow();
                // A tail-call chain has no enclosing `exec_ops` left to build
                // the traceback, so record the frames that are still active
                // here, exactly as an ordinary nested call would.
                error.traceback = self.traceback();
                return Err(Flow::Error(error));
            }
            let func = self.module.function(current.func);
            let nparams = func.params.len();
            let varargs: Vec<Value> = if func.vararg && current_args.len() > nparams {
                current_args[nparams..].to_vec()
            } else {
                Vec::new()
            };
            let frame = Frame::child(current.env.clone(), varargs);
            // Bind the exact cells captured when the closure was created.
            for (id, cell) in current.captures.borrow().iter() {
                frame.slots.borrow_mut().insert(*id, cell.clone());
            }
            // A loaded chunk's main function has no closure captures, so its
            // implicit `_ENV` cell starts from the chunk environment instead.
            // A cell already bound by the closure is the persistent upvalue and
            // must not be replaced: every call of a loaded chunk shares it.
            if current.func == self.module.main {
                if let Some(env) = self.module.env {
                    let bound = frame.slots.borrow().contains_key(&env);
                    if !bound {
                        let value = if self.nil_env {
                            Value::Nil
                        } else {
                            Value::Table(self.globals.clone())
                        };
                        frame.declare(env, value);
                    }
                }
            }
            for (i, p) in func.params.iter().enumerate() {
                frame.declare(*p, current_args.get(i).cloned().unwrap_or(Value::Nil));
            }
            let ops = match self.ops_for(current.func) {
                Ok(o) => o,
                Err(e) => return Err(e),
            };
            let line = self.map.line_col(func.span.start).0;
            let main = current.func == self.module.main;
            let (defined, last_defined) = if main {
                (0, 0)
            } else {
                (
                    self.map.line_col(func.span.start).0,
                    self.map.line_col(func.span.end).0,
                )
            };
            let name = current.name.clone().unwrap_or_else(|| "anonymous".into());
            let (source, display, root) = self.current_chunk_identity();
            self.depth += 1;
            self.call_stack.push(CallInfo {
                name: name.clone(),
                line,
                source,
                display,
                root,
                is_lua: true,
                function: Some(Value::Function(current.clone())),
                defined: Some(defined),
                last_defined: Some(last_defined),
            });
            self.trace.borrow_mut().push(TraceKind::Call, self.line, name, Some(self.depth));
            let frame_env = self.function_env(&current);
            self.frame_envs.push(frame_env);
            self.active_funcs.push(Some(current.clone()));
            let old = std::mem::replace(&mut self.frame, frame);
            let result = self.exec_ops(ops);
            self.frame_envs.pop();
            self.active_funcs.pop();
            self.frame = old;
            self.call_stack.pop();
            self.depth -= 1;
            match result {
                Ok(v) => {
                    self.trace.borrow_mut().push(TraceKind::Return, self.line, "return", None);
                    return Ok(v);
                }
                Err(Flow::TailCall { func: next, args: next_args }) => {
                    self.trace.borrow_mut().push(TraceKind::Return, self.line, "return", None);
                    match next {
                        Value::Function(next) if self.same_module(&next) => {
                            current = next;
                            current_args = next_args;
                            continue;
                        }
                        other => return self.call_value(&other, next_args),
                    }
                }
                Err(Flow::Error(mut e)) => {
                    if e.traceback.is_empty() {
                        e.traceback = self.traceback();
                    }
                    return Err(Flow::Error(e));
                }
                Err(Flow::Return(v)) => return Ok(v),
                Err(other) => return Err(other),
            }
        }
    }

    pub(crate) fn traceback(&self) -> Vec<String> {
        let mut out = Vec::new();
        for frame in self.call_stack.iter().rev() {
            if frame.line > 0 {
                out.push(format!("{} (line {})", frame.name, frame.line));
            } else {
                out.push(frame.name.clone());
            }
        }
        out.reverse();
        out
    }


    // -- indexing -----------------------------------------------------------

    /// Name the expression a failing index operation came from, in the form the
    /// reference interpreters use: `local 't'`, `upvalue 'f'`, `global 'g'` or
    /// `field 'x'`. Returns `None` when the expression has no printable origin.
    fn index_origin(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::Global(name) => Some(format!("global '{name}'")),
            Expr::Var(id) => {
                let var = self.module.var(*id);
                if var.synthetic || var.name.is_empty() {
                    return None;
                }
                let upvalue = self
                    .active_funcs
                    .last()
                    .and_then(|f| f.as_ref())
                    .is_some_and(|f| self.module.function(f.func).upvalues.contains(id));
                let name = &var.name;
                if upvalue {
                    Some(format!("upvalue '{name}'"))
                } else {
                    Some(format!("local '{name}'"))
                }
            }
            Expr::Index(_, key) => match key.as_const() {
                Some(Literal::Str(s)) => {
                    String::from_utf8(s.clone()).ok().map(|s| format!("field '{s}'"))
                }
                Some(Literal::Int(_)) => Some("field 'integer index'".to_string()),
                Some(_) => Some("field '?'".to_string()),
                None => None,
            },
            _ => None,
        }
    }

    /// True when `table` is a live environment, so a read through it is a global
    /// read even though it is written as an ordinary index in the source. A VM
    /// that keeps a captured `getfenv()` table resolves globals this way.
    fn is_environment_table(&self, table: &TableRef) -> bool {
        Rc::ptr_eq(table, &self.globals)
            || Rc::ptr_eq(table, &self.thread_env)
            || self.frame_envs.iter().any(|env| Rc::ptr_eq(table, env))
    }

    fn index_error(&self, obj: &Value, key: &Value, origin: Option<&str>) -> String {
        if self.luau {
            let key_text = match key {
                Value::Str(s) => format!("'{}'", String::from_utf8_lossy(s)),
                other => other.type_name().to_string(),
            };
            return format!("attempt to index {} with {}", obj.type_name(), key_text);
        }
        match origin {
            Some(origin) => format!("attempt to index a {} value ({origin})", self.obj_type_name(obj)),
            None => format!("attempt to index a {} value", self.obj_type_name(obj)),
        }
    }

    pub(crate) fn get_index(&mut self, obj: &Value, key: &Value) -> LuaResult<Value> {
        self.get_index_at(obj, key, None)
    }

    /// Index a value and, for a failure, name the expression the object came
    /// from. Lua reports `attempt to index a nil value (local 't')` while Luau
    /// reports `attempt to index nil with 'x'`; both name the operation that
    /// actually failed instead of only the types involved.
    pub(crate) fn get_index_at(
        &mut self,
        obj: &Value,
        key: &Value,
        origin: Option<String>,
    ) -> LuaResult<Value> {
        let mut cur = obj.clone();
        let k = key.clone();
        let mut first = true;
        for _ in 0..100 {
            match &cur {
                Value::Table(t) => {
                    let key_n = match LuaKey::from_value(&k) {
                        Some(kn) => kn,
                        None => return Ok(Value::Nil),
                    };
                    // A captured getfenv() table is how a VM usually resolves
                    // globals. Recording the key names the global that a later
                    // failure was reached through, which direct `Expr::Global`
                    // tracing cannot see.
                    if self.trace.borrow().level == TraceLevel::Full && self.is_environment_table(t) {
                        if let Value::Str(s) = &k {
                            if let Ok(name) = std::str::from_utf8(s) {
                                self.trace.borrow_mut().push(
                                    TraceKind::GlobalRead,
                                    self.line,
                                    name.to_string(),
                                    None,
                                );
                            }
                        }
                    }
                    let v = t.borrow().get(&key_n);
                    if !v.is_nil() {
                        return Ok(v);
                    }
                    let mm = t.borrow().get_metamethod("__index");
                    match mm {
                        Some(mm) => {
                            if matches!(mm, Value::Table(_)) {
                                cur = mm;
                                first = false;
                                continue;
                            }
                            let r = self.call_vm_metamethod(&mm, vec![cur.clone(), k.clone()])?;
                            return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                        }
                        None => return Ok(Value::Nil),
                    }
                }
                Value::Str(_s) => {
                    // A string indexes through its shared metatable, whose
                    // `__index` is the string library. Following the chain
                    // instead of reading `string_lib` directly keeps user
                    // edits to `getmetatable("").__index` visible, and a
                    // missing field resolves to nil exactly like Lua.
                    match self.metamethod(&cur, "__index") {
                        Some(mm) => {
                            if matches!(mm, Value::Table(_)) {
                                cur = mm;
                                first = false;
                                continue;
                            }
                            let r = self.call_vm_metamethod(&mm, vec![cur.clone(), k.clone()])?;
                            return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                        }
                        None => {
                            let origin = if first { origin.as_deref() } else { None };
                            return Err(lua_err(self.index_error(&cur, &k, origin)));
                        }
                    }
                }
                Value::UserData(u) => {
                    if let Some(r) = crate::roblox::index_userdata(self, u, &k)? {
                        return Ok(r);
                    }
                    if let Some(mm) = self.metamethod(&cur, "__index") {
                        if matches!(mm, Value::Table(_)) {
                            cur = mm;
                            first = false;
                            continue;
                        }
                        let r = self.call_vm_metamethod(&mm, vec![cur.clone(), k.clone()])?;
                        return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                    }
                    return Err(lua_err(format!(
                        "attempt to index {} with '{}'",
                        u.type_name(),
                        k.as_string_lossy().unwrap_or_default()
                    )));
                }
                other => {
                    if let Some(mm) = self.metamethod(other, "__index") {
                        if matches!(mm, Value::Table(_)) {
                            cur = mm;
                            first = false;
                            continue;
                        }
                        let r = self.call_vm_metamethod(&mm, vec![cur.clone(), k.clone()])?;
                        return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                    }
                    let origin = if first { origin.as_deref() } else { None };
                    return Err(lua_err(self.index_error(&cur, &k, origin)));
                }
            }
        }
        Err(lua_err("'__index' chain too long; possible loop"))
    }

    pub(crate) fn set_index(&mut self, obj: &Value, key: &Value, value: Value) -> LuaResult<()> {
        let mut cur = obj.clone();
        for _ in 0..100 {
            match &cur {
                Value::Table(t) => {
                    let key_n = match LuaKey::from_value(key) {
                        Some(kn) => kn,
                        None => {
                            return Err(lua_err(if key.is_nil() {
                                "table index is nil"
                            } else {
                                "table index is NaN"
                            }));
                        }
                    };
                    let existing = t.borrow().get(&key_n);
                    let mm = if existing.is_nil() {
                        t.borrow().get_metamethod("__newindex")
                    } else {
                        None
                    };
                    match mm {
                        Some(mm) => {
                            if matches!(mm, Value::Table(_)) {
                                cur = mm;
                                continue;
                            }
                            let _ = self.call_vm_metamethod(&mm, vec![cur.clone(), key.clone(), value])?;
                            return Ok(());
                        }
                        None => {
                            if t.borrow().readonly {
                                return Err(lua_err("attempt to modify a readonly table"));
                            }
                            if t.borrow().len_hint() >= self.config.max_table_entries && existing.is_nil() {
                                return Err(Flow::Error(LuaError::fatal(
                                    ErrorKind::Budget,
                                    "table entry budget exceeded",
                                )));
                            }
                            self.trace.borrow_mut().push(TraceKind::TableWrite, self.line, key.type_name().to_string(), None);
                            t.borrow_mut().set(key_n, value);
                            return Ok(());
                        }
                    }
                }
                Value::UserData(u) => {
                    if crate::roblox::set_userdata(self, u, key, &value)? {
                        return Ok(());
                    }
                    if let Some(mm) = self.metamethod(&cur, "__newindex") {
                        if matches!(mm, Value::Table(_)) {
                            cur = mm;
                            continue;
                        }
                        let _ = self.call_vm_metamethod(&mm, vec![cur.clone(), key.clone(), value])?;
                        return Ok(());
                    }
                    return Err(lua_err(format!("attempt to index {} value", u.type_name())));
                }
                other => {
                    if let Some(mm) = self.metamethod(other, "__newindex") {
                        if matches!(mm, Value::Table(_)) {
                            cur = mm;
                            continue;
                        }
                        let _ = self.call_vm_metamethod(&mm, vec![cur.clone(), key.clone(), value])?;
                        return Ok(());
                    }
                    return Err(lua_err(format!("attempt to index a {} value", other.type_name())));
                }
            }
        }
        Err(lua_err("'__newindex' chain too long; possible loop"))
    }

    // -- operators ----------------------------------------------------------

    fn metamethod2(&self, a: &Value, b: &Value, name: &str) -> Option<Value> {
        self.metamethod(a, name).or_else(|| self.metamethod(b, name))
    }

    fn coerce_number(&self, v: &Value) -> Option<Number> {
        v.number().or_else(|| match v {
            Value::Str(s) => parse_number_bytes(s),
            _ => None,
        })
    }


    fn binary(&mut self, op: BinOp, a: &Value, b: &Value) -> LuaResult<Value> {
        match op {
            BinOp::Eq => {
                if a.raw_eq(b) {
                    return Ok(Value::Bool(true));
                }
                let both_complex = matches!((a, b), (Value::Table(_), Value::Table(_)) | (Value::UserData(_), Value::UserData(_)));
                if both_complex {
                    if let Some(mm) = self.metamethod2(a, b, "__eq") {
                        let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
                        return Ok(Value::Bool(r.first().map(|v| v.truthy()).unwrap_or(false)));
                    }
                }
                Ok(Value::Bool(false))
            }
            BinOp::Ne => {
                let eq = self.binary(BinOp::Eq, a, b)?;
                Ok(Value::Bool(!eq.truthy()))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => self.compare(op, a, b),
            BinOp::And | BinOp::Or => unreachable!("logical operators are short-circuited"),
            BinOp::Concat => self.concat(a, b),
            BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr => self.bitwise(op, a, b),
            _ => self.arith(op, a, b),
        }
    }

    fn compare(&mut self, op: BinOp, a: &Value, b: &Value) -> LuaResult<Value> {
        if let (Value::Int(i), Value::Int(j)) = (a, b) {
            return Ok(Value::Bool(match op {
                BinOp::Lt => i < j,
                BinOp::Le => i <= j,
                BinOp::Gt => i > j,
                BinOp::Ge => i >= j,
                _ => false,
            }));
        }
        if let (Some(x), Some(y)) = (a.number(), b.number()) {
            let result = match op {
                BinOp::Lt => x.lt(y),
                BinOp::Le => x.le(y),
                BinOp::Gt => y.lt(x),
                BinOp::Ge => y.le(x),
                _ => false,
            };
            return Ok(Value::Bool(result));
        }
        if let (Value::Str(x), Value::Str(y)) = (a, b) {
            let ord = x.as_ref().cmp(y.as_ref());
            return Ok(Value::Bool(match op {
                BinOp::Lt => ord == std::cmp::Ordering::Less,
                BinOp::Le => ord != std::cmp::Ordering::Greater,
                BinOp::Gt => ord == std::cmp::Ordering::Greater,
                BinOp::Ge => ord != std::cmp::Ordering::Less,
                _ => false,
            }));
        }
        // Lua evaluates `a > b` as `b < a` and `a >= b` as `b <= a`, so the
        // operand order is swapped for the reversed comparisons before the
        // metamethod is looked up. `<=` must prefer `__le`; `__lt` is only the
        // compatibility fallback (Lua 5.1-5.3 and Luau negate `b < a`, while
        // Lua 5.4 requires `__le`). The union runtime follows Luau here.
        let (l, r) = if matches!(op, BinOp::Gt | BinOp::Ge) {
            (b, a)
        } else {
            (a, b)
        };
        let result = match op {
            BinOp::Lt | BinOp::Gt => self.order_lt(l, r)?,
            BinOp::Le | BinOp::Ge => self.order_le(l, r)?,
            _ => false,
        };
        Ok(Value::Bool(result))
    }

    /// The language's own `<` comparison, including the `__lt` metamethod.
    /// The table library uses it for its default sort comparator, which Lua
    /// evaluates with the ordinary operator instead of a raw primitive check.
    pub(crate) fn less_than(&mut self, a: &Value, b: &Value) -> LuaResult<bool> {
        match self.compare(BinOp::Lt, a, b)? {
            Value::Bool(result) => Ok(result),
            _ => Ok(false),
        }
    }

    /// The name a value reports in an order error. Lua's `luaT_objtypename`
    /// prefers a string `__name` in the metatable of a table or full userdata,
    /// so two instances of a named class raise "two Point values".
    fn obj_type_name(&self, v: &Value) -> String {
        if matches!(v, Value::Table(_) | Value::UserData(_)) {
            if let Some(Value::Str(name)) = self.metamethod(v, "__name") {
                return String::from_utf8_lossy(&name).into_owned();
            }
        }
        v.type_name().to_string()
    }

    /// Lua names the two operand types and collapses an equal pair into "two
    /// X values"; Luau prints the operator instead ("attempt to compare X < Y").
    fn order_error_text(&self, op: BinOp, a: &Value, b: &Value) -> String {
        if self.luau {
            let symbol = if op == BinOp::Le { "<=" } else { "<" };
            return format!("attempt to compare {} {} {}", a.type_name(), symbol, b.type_name());
        }
        let (left, right) = (self.obj_type_name(a), self.obj_type_name(b));
        if left == right {
            format!("attempt to compare two {} values", left)
        } else {
            format!("attempt to compare {} with {}", left, right)
        }
    }

    fn order_lt(&mut self, a: &Value, b: &Value) -> LuaResult<bool> {
        if let Some(mm) = self.metamethod2(a, b, "__lt") {
            let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
            return Ok(r.first().map(|v| v.truthy()).unwrap_or(false));
        }
        Err(lua_err(self.order_error_text(BinOp::Lt, a, b)))
    }

    fn order_le(&mut self, a: &Value, b: &Value) -> LuaResult<bool> {
        if let Some(mm) = self.metamethod2(a, b, "__le") {
            let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
            return Ok(r.first().map(|v| v.truthy()).unwrap_or(false));
        }
        // Lua 5.4 removed the `not (b < a)` fallback and raises an order
        // error when __le is absent. Luau keeps the Lua 5.1 fallback, so the
        // union runtime follows the dialect of the source: Luau negates the
        // swapped __lt call, Lua refuses.
        if self.luau {
            if let Some(mm) = self.metamethod2(b, a, "__lt") {
                let r = self.call_vm_metamethod(&mm, vec![b.clone(), a.clone()])?;
                return Ok(!r.first().map(|v| v.truthy()).unwrap_or(false));
            }
        }
        Err(lua_err(self.order_error_text(BinOp::Le, a, b)))
    }

    fn arith(&mut self, op: BinOp, a: &Value, b: &Value) -> LuaResult<Value> {
        if let (Some(x), Some(y)) = (self.coerce_number(a), self.coerce_number(b)) {
            // Luau has no integer type, so division and modulo by zero are
            // infinity or NaN rather than an error.
            if !self.luau {
                if let (Number::Int(_), Number::Int(0)) = (x, y) {
                    if matches!(op, BinOp::IDiv | BinOp::Mod) {
                        return Err(lua_err(if op == BinOp::IDiv {
                            "attempt to divide by zero"
                        } else {
                            "attempt to perform 'n%0'"
                        }));
                    }
                }
            }
            return Ok(arith_numbers(op, x, y, self.luau).to_value());
        }
        let name = match op {
            BinOp::Add => "__add",
            BinOp::Sub => "__sub",
            BinOp::Mul => "__mul",
            BinOp::Div => "__div",
            BinOp::IDiv => "__idiv",
            BinOp::Mod => "__mod",
            BinOp::Pow => "__pow",
            _ => "__add",
        };
        if let Some(mm) = self.metamethod2(a, b, name) {
            let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
            return Ok(r.into_iter().next().unwrap_or(Value::Nil));
        }
        let bad = if self.coerce_number(a).is_none() { a } else { b };
        if self.luau {
            // Luau names the operation and both operand types instead of
            // naming a single "value" of the offending type.
            let op_name = match op {
                BinOp::Add => "add",
                BinOp::Sub => "sub",
                BinOp::Mul => "mul",
                BinOp::Div => "div",
                BinOp::IDiv => "idiv",
                BinOp::Mod => "mod",
                BinOp::Pow => "pow",
                _ => "add",
            };
            return Err(lua_err(format!(
                "attempt to perform arithmetic ({op_name}) on {} and {}",
                a.type_name(),
                b.type_name()
            )));
        }
        Err(lua_err(format!("attempt to perform arithmetic on a {} value", self.obj_type_name(bad))))
    }

    fn bitwise(&mut self, op: BinOp, a: &Value, b: &Value) -> LuaResult<Value> {
        let name = match op {
            BinOp::BAnd => "__band",
            BinOp::BOr => "__bor",
            BinOp::BXor => "__bxor",
            BinOp::Shl => "__shl",
            BinOp::Shr => "__shr",
            _ => "__band",
        };
        let ia = integral(a);
        let ib = integral(b);
        if let (Some(x), Some(y)) = (ia, ib) {
            let r = match op {
                BinOp::BAnd => x & y,
                BinOp::BOr => x | y,
                BinOp::BXor => x ^ y,
                BinOp::Shl => shift_left(x, y),
                BinOp::Shr => shift_right(x, y),
                _ => 0,
            };
            return Ok(Value::Int(r));
        }
        if let Some(mm) = self.metamethod2(a, b, name) {
            let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
            return Ok(r.into_iter().next().unwrap_or(Value::Nil));
        }
        // Lua distinguishes a fractional number ("number has no integer
        // representation") from an operand the operator cannot accept at all,
        // and names that operand's value type.
        if matches!(a, Value::Int(_) | Value::Num(_)) && matches!(b, Value::Int(_) | Value::Num(_)) {
            return Err(lua_err("number has no integer representation"));
        }
        let bad = if matches!(a, Value::Int(_) | Value::Num(_)) { b } else { a };
        Err(lua_err(format!(
            "attempt to perform bitwise operation on a {} value",
            self.obj_type_name(bad)
        )))
    }

    fn concat(&mut self, a: &Value, b: &Value) -> LuaResult<Value> {
        if matches!(a, Value::Num(n) if n.is_nan()) || matches!(b, Value::Num(n) if n.is_nan()) {
            self.note_simulated("text of a NaN value");
        }
        let luau = self.luau;
        let as_bytes = |v: &Value| -> Option<Rc<[u8]>> {
            match v {
                Value::Str(s) => Some(s.clone()),
                Value::Int(i) => Some(Rc::from(i.to_string().into_bytes().into_boxed_slice())),
                Value::Num(n) => {
                    let text = if luau { format_number(*n) } else { format_number_lua(*n) };
                    Some(Rc::from(text.into_bytes().into_boxed_slice()))
                }
                _ => None,
            }
        };
        match (as_bytes(a), as_bytes(b)) {
            (Some(x), Some(y)) => {
                if x.len() + y.len() > self.config.max_string_len {
                    return Err(LuaError::fatal(ErrorKind::Budget, "string length budget exceeded").into());
                }
                let mut out = Vec::with_capacity(x.len() + y.len());
                out.extend_from_slice(&x);
                out.extend_from_slice(&y);
                self.trace.borrow_mut().counters.strings += 1;
                Ok(Value::str(out))
            }
            _ => {
                if let Some(mm) = self.metamethod2(a, b, "__concat") {
                    let r = self.call_vm_metamethod(&mm, vec![a.clone(), b.clone()])?;
                    return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                }
                // Lua 5.4 names the offending value ("a table value"); Luau
                // prints both operand types ("table with string").
                if self.luau {
                    return Err(lua_err(format!(
                        "attempt to concatenate {} with {}",
                        a.type_name(),
                        b.type_name()
                    )));
                }
                let bad = if as_bytes(a).is_some() { b } else { a };
                Err(lua_err(format!("attempt to concatenate a {} value", self.obj_type_name(bad))))
            }
        }
    }

    fn unary(&mut self, op: UnOp, v: &Value) -> LuaResult<Value> {
        match op {
            UnOp::Not => Ok(Value::Bool(!v.truthy())),
            UnOp::Neg => {
                if let Some(n) = self.coerce_number(v) {
                    return Ok(match n {
                        Number::Int(i) => Value::Int(i.wrapping_neg()),
                        Number::Num(n) => Value::Num(-n),
                    });
                }
                if let Some(mm) = self.metamethod(v, "__unm") {
                    let r = self.call_vm_metamethod(&mm, vec![v.clone(), v.clone()])?;
                    return Ok(r.into_iter().next().unwrap_or(Value::Nil));
                }
                Err(lua_err(if self.luau {
                    format!("attempt to perform arithmetic (unm) on {}", v.type_name())
                } else {
                    format!("attempt to perform arithmetic on a {} value", self.obj_type_name(v))
                }))
            }
            UnOp::Len => match v {
                Value::Str(s) => Ok(Value::Int(s.len() as i64)),
                Value::Table(t) => {
                    if let Some(mm) = t.borrow().get_metamethod("__len") {
                        let r = self.call_vm_metamethod(&mm, vec![v.clone()])?;
                        Ok(r.into_iter().next().unwrap_or(Value::Nil))
                    } else {
                        let holey = t.borrow().has_holes();
                        if holey {
                            self.note_simulated("length of a table with holes");
                        }
                        Ok(Value::Int(t.borrow().length()))
                    }
                }
                _ => {
                    if let Some(mm) = self.metamethod(v, "__len") {
                        let r = self.call_vm_metamethod(&mm, vec![v.clone()])?;
                        Ok(r.into_iter().next().unwrap_or(Value::Nil))
                    } else {
                        Err(lua_err(format!("attempt to get length of a {} value", self.obj_type_name(v))))
                    }
                }
            },
            UnOp::BNot => match integral(v) {
                Some(i) => Ok(Value::Int(!i)),
                None => {
                    if let Some(mm) = self.metamethod(v, "__bnot") {
                        let r = self.call_vm_metamethod(&mm, vec![v.clone(), v.clone()])?;
                        Ok(r.into_iter().next().unwrap_or(Value::Nil))
                    } else if matches!(v, Value::Int(_) | Value::Num(_)) {
                        Err(lua_err("number has no integer representation"))
                    } else {
                        Err(lua_err(format!(
                            "attempt to perform bitwise operation on a {} value",
                            self.obj_type_name(v)
                        )))
                    }
                }
            },
        }
    }
}

enum Target {
    Cell(VarId, Cell),
    Global(String),
    Index(Value, Value),
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn literal_value(lit: &Literal) -> Value {
    match lit {
        Literal::Nil => Value::Nil,
        Literal::Bool(b) => Value::Bool(*b),
        Literal::Int(i) => Value::Int(*i),
        Literal::Num(n) => Value::Num(*n),
        Literal::Str(s) => Value::Str(Rc::from(s.clone().into_boxed_slice())),
    }
}

fn integral(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Num(n) => baka_ir::num::float_to_int(*n),
        _ => None,
    }
}

fn shift_left(a: i64, b: i64) -> i64 {
    if b < 0 {
        shift_right(a, b.wrapping_neg())
    } else if b >= 64 {
        0
    } else {
        (a as u64).wrapping_shl(b as u32) as i64
    }
}

fn shift_right(a: i64, b: i64) -> i64 {
    if b < 0 {
        shift_left(a, b.wrapping_neg())
    } else if b >= 64 {
        0
    } else {
        ((a as u64) >> b) as i64
    }
}

fn arith_numbers(op: BinOp, a: Number, b: Number, luau: bool) -> Number {
    if luau {
        // Luau has a single number type: every arithmetic operation is IEEE
        // double arithmetic, including `//` and `%`, which use floor and
        // `a - floor(a / b) * b` rather than the Lua 5.4 fmod fix-up.
        let (x, y) = (a.as_f64(), b.as_f64());
        return match op {
            BinOp::Add => Number::Num(x + y),
            BinOp::Sub => Number::Num(x - y),
            BinOp::Mul => Number::Num(x * y),
            BinOp::Div => Number::Num(x / y),
            BinOp::IDiv => Number::Num(baka_ir::num::luau_float_idiv(x, y)),
            BinOp::Mod => Number::Num(baka_ir::num::luau_float_mod(x, y)),
            BinOp::Pow => Number::Num(x.powf(y)),
            _ => Number::Num(f64::NAN),
        };
    }
    match (a, b) {
        (Number::Int(x), Number::Int(y)) => match op {
            BinOp::Add => Number::Int(x.wrapping_add(y)),
            BinOp::Sub => Number::Int(x.wrapping_sub(y)),
            BinOp::Mul => Number::Int(x.wrapping_mul(y)),
            BinOp::Div => Number::Num(x as f64 / y as f64),
            BinOp::IDiv => {
                if x == i64::MIN && y == -1 {
                    Number::Int(i64::MIN)
                } else {
                    let q = x / y;
                    let r = x % y;
                    Number::Int(if r != 0 && (r < 0) != (y < 0) { q - 1 } else { q })
                }
            }
            BinOp::Mod => {
                if y == -1 {
                    Number::Int(0)
                } else {
                    let r = x % y;
                    Number::Int(if r != 0 && (r < 0) != (y < 0) { r + y } else { r })
                }
            }
            BinOp::Pow => Number::Num((x as f64).powf(y as f64)),
            _ => Number::Num(f64::NAN),
        },
        (a, b) => {
            let (x, y) = (a.as_f64(), b.as_f64());
            match op {
                BinOp::Add => Number::Num(x + y),
                BinOp::Sub => Number::Num(x - y),
                BinOp::Mul => Number::Num(x * y),
                BinOp::Div => Number::Num(x / y),
                BinOp::IDiv => Number::Num((x / y).floor()),
                BinOp::Mod => Number::Num(baka_ir::num::float_mod(x, y)),
                BinOp::Pow => Number::Num(x.powf(y)),
                _ => Number::Num(f64::NAN),
            }
        }
    }
}

/// The sandbox installs `_G` as the global table itself, exactly like Lua.
/// That value is a strong reference cycle, so every table reachable from the
/// globals would survive the interpreter that created it. Break the cycle when
/// the interpreter is dropped: `_G` behaves normally for the whole run, and a
/// table inspected after the run simply no longer lists itself under `_G`.
impl Drop for Interp<'_> {
    fn drop(&mut self) {
        // Only the interpreter that owns the sandbox tears down the cycle; a
        // coroutine fork shares the same tables and must leave them alive for
        // its resumer.
        if !self.owns_sandbox {
            return;
        }
        for table in [&self.globals, &self.root_globals] {
            let is_self = matches!(
                table.borrow().get_str("_G"),
                Value::Table(t) if Rc::ptr_eq(&t, table)
            );
            if is_self {
                table.borrow_mut().set_str("_G", Value::Nil);
            }
        }
    }
}

#[cfg(test)]
mod cycle_tests {
    use super::*;

    /// `_G` is the global table during the run, and the self-reference is gone
    /// once the interpreter ends. A regression here is unbounded memory growth:
    /// every sandboxed run would retain its whole environment.
    #[test]
    fn dropping_the_interpreter_breaks_the_globals_self_reference() {
        let source = "_G.shared = 7\nreturn _G == _G, shared\n";
        let chunk = baka_parser::parse(source).expect("parse");
        let module = baka_ir::lower_chunk(&chunk).expect("lower");
        let globals;
        {
            let mut interp = Interp::new(&module, source, RuntimeConfig::default());
            globals = interp.globals();
            assert!(
                matches!(
                    globals.borrow().get_str("_G"),
                    Value::Table(t) if Rc::ptr_eq(&t, &globals)
                ),
                "_G must be the global table itself during the run"
            );
            let result = interp.run();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert_eq!(result.returns.len(), 2);
            assert_eq!(result.returns[0].as_bool(), Some(true));
            assert!(result.returns[1].raw_eq(&Value::Int(7)));
        }
        assert!(globals.borrow().get_str("_G").is_nil());
        assert_eq!(Rc::strong_count(&globals), 1, "the global table is still retained");
    }

    /// A loaded chunk inherits the root environment. A local closure can keep
    /// the chunk alive after the run (frame cycle), but that must not keep the
    /// whole standard library alive with it.
    #[test]
    fn dropping_the_interpreter_releases_the_root_globals_of_a_loaded_chunk() {
        let source = "local f = load(\"return 1\")\nlocal function hold() return hold end\nreturn f()\n";
        let chunk = baka_parser::parse(source).expect("parse");
        let module = baka_ir::lower_chunk(&chunk).expect("lower");
        let globals;
        {
            let mut interp = Interp::new(&module, source, RuntimeConfig::default());
            globals = interp.globals();
            let result = interp.run();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert!(result.returns[0].raw_eq(&Value::Int(1)));
        }
        assert_eq!(
            Rc::strong_count(&globals),
            1,
            "a loaded chunk still retains the global table"
        );
    }
}
