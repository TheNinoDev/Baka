//! BAKA engine: parse, analyze, reconstruct, generate and verify in one place.
//!
//! Every surface (CLI, HTTP API, desktop UI) drives this crate, so a result is
//! identical no matter how it was requested. The engine never executes a
//! downloaded script outside the sandbox, and it refuses to present an
//! unverified rewrite as a verified one.

pub mod analyze;
pub mod capabilities;

pub use analyze::{AnalysisReport, CallEdge, FunctionSummary, LiteralInventory, StringLiteral};
pub use capabilities::{Capability, Support};

use baka_codegen::{CodegenConfig, Dialect, OutputMode};
use baka_diagnostics::{Diagnostic, DiagnosticBag};
use baka_ir::lower_chunk;
use baka_parser::{parse, Language};
use baka_transform::{TransformConfig, TransformReport};
use baka_verify::{VerifyConfig, VerifyStatus, VerificationReport};
use serde::Serialize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Why the engine did or did not produce output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Transformed, and the generated source passed verification.
    Verified,
    /// Transformed, but verification was disabled or inconclusive.
    Unverified,
    /// Verification found a behavioral difference; the faithful reprint of the
    /// input is returned instead of the rewrite.
    Rejected,
    /// The input could not be processed at all.
    Error,
}

impl Status {
    /// Success means the output was behaviourally verified. `Unverified` is a
    /// produced output, not a success claim: `--no-verify` output may be wrong,
    /// and `ok` must never advertise it as correct.
    pub fn ok(self) -> bool {
        matches!(self, Status::Verified)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Verified => "verified",
            Status::Unverified => "unverified",
            Status::Rejected => "rejected",
            Status::Error => "error",
        }
    }
}

/// The stock step budget for one sandbox run.
///
/// A caller that leaves this value in place asks for the automatic budget,
/// which grows with the input size. Any other value is used exactly as given.
pub const DEFAULT_MAX_STEPS: u64 = 5_000_000;

/// The stock wall-clock limit for one sandbox run.
///
/// A caller that leaves this value in place asks for the automatic limit, which
/// grows with the input size. Any other value is used exactly as given.
pub const DEFAULT_MAX_CASE_MS: u64 = 4_000;

/// The largest automatic step budget, matching the CLI and API clamp.
pub const MAX_SANDBOX_STEPS: u64 = 500_000_000;

/// Steps granted per source byte by the automatic budget.
///
/// A program that decodes a payload spends a step for every byte it inspects,
/// so a byte-wise decoder in a large chunk legitimately needs hundreds of
/// millions of steps. The stock five-million budget is sized for an ordinary
/// script and would otherwise report a spurious budget verdict for both sides
/// of a differential run.
const STEPS_PER_SOURCE_BYTE: u64 = 512;

/// Steps per millisecond assumed when the automatic wall-clock limit is derived.
///
/// The step budget is the real work bound; this keeps the wall-clock limit
/// proportional so a slow host reports a timeout instead of silently shrinking
/// the work the budget allows.
const STEPS_PER_MILLISECOND: u64 = 8_000;

/// Options for a full deobfuscation request.
#[derive(Clone, Debug)]
pub struct EngineOptions {
    pub output_mode: OutputMode,
    pub dialect: Dialect,
    pub indent: usize,
    pub blank_lines: bool,
    pub emit_types: bool,
    pub transform: TransformConfig,
    pub verify: bool,
    pub differential: bool,
    pub compare_profiles: usize,
    pub max_steps: u64,
    /// Wall-clock limit in milliseconds for one differential verification run.
    pub verify_case_ms: u64,
    pub max_source_bytes: usize,
    /// Return the faithful reprint instead of a rewrite when verification fails.
    pub fallback_on_mismatch: bool,
    /// Collect findings and metrics before transforming.
    pub analysis: bool,
    /// When deterministic rewriting leaves a `load`/`loadstring` call
    /// unresolved, execute the original in the sandbox and capture the chunks
    /// it builds. This is evidence, never a rewrite input.
    pub dynamic: bool,
    /// How many levels of captured code to reconstruct after the probe. Zero
    /// reports the captured text only; one reconstructs every chunk the input
    /// loads; each further level reconstructs code those chunks load in turn.
    /// Bounded by [`MAX_DYNAMIC_RECOVERY_DEPTH`] and
    /// [`MAX_DYNAMIC_RECOVERY`].
    pub dynamic_depth: u32,
    /// `game.PlaceId` in the loader probe and in differential verification.
    /// Zero keeps the anonymous place used by rewriting proofs.
    pub place_id: i64,
    /// `game.GameId` in the loader probe and in differential verification.
    pub game_id: i64,
    /// Record sandbox tracing while `run` executes. Off for reconstruction and
    /// verification; the explicit environment log turns it on.
    pub trace: baka_runtime::TraceLevel,
    /// Maximum number of trace events kept at full detail.
    pub trace_cap: usize,
    /// Raw root-chunk name in the reference forms `@file`, `=literal` or
    /// plain text. `None` keeps sandbox values free of a root position,
    /// which is what library-style callers without a source name want.
    pub chunk_name: Option<String>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            output_mode: OutputMode::Clean,
            dialect: Dialect::MatchInput,
            indent: 2,
            blank_lines: true,
            emit_types: true,
            transform: TransformConfig::default(),
            verify: true,
            differential: true,
            compare_profiles: 5,
            max_steps: DEFAULT_MAX_STEPS,
            verify_case_ms: DEFAULT_MAX_CASE_MS,
            max_source_bytes: 32 * 1024 * 1024,
            fallback_on_mismatch: true,
            analysis: true,
            dynamic: true,
            dynamic_depth: 0,
            place_id: 0,
            game_id: 0,
            trace: baka_runtime::TraceLevel::Off,
            trace_cap: 20_000,
            chunk_name: None,
        }
    }
}

impl EngineOptions {
    pub fn codegen(&self) -> CodegenConfig {
        CodegenConfig {
            indent: self.indent.clamp(1, 8),
            mode: self.output_mode,
            dialect: self.dialect,
            emit_types: self.emit_types,
            blank_lines: self.blank_lines,
        }
    }

    pub fn verify_config(&self) -> VerifyConfig {
        self.verify_config_for(0)
    }

    /// The verification configuration for a source of `source_len` bytes.
    ///
    /// A differential run has to execute the original and the output, and a
    /// large payload decoder can need far more steps than the stock budget.
    /// Reporting `budget` for both sides would leave a correct reconstruction
    /// unverified, so the stock limits scale with the input. A caller that set
    /// either limit explicitly keeps it unchanged.
    pub fn verify_config_for(&self, source_len: usize) -> VerifyConfig {
        VerifyConfig {
            differential: self.differential,
            max_steps: self.steps_for(source_len),
            max_case_ms: self.case_ms_for(source_len),
            max_profiles: self.compare_profiles.max(1),
            place_id: self.place_id,
            game_id: self.game_id,
            codegen: self.codegen(),
            ..VerifyConfig::default()
        }
    }

    /// The step budget for one sandbox run over a source of `source_len` bytes.
    pub fn steps_for(&self, source_len: usize) -> u64 {
        if self.max_steps != DEFAULT_MAX_STEPS {
            return self.max_steps;
        }
        (source_len as u64)
            .saturating_mul(STEPS_PER_SOURCE_BYTE)
            .clamp(DEFAULT_MAX_STEPS, MAX_SANDBOX_STEPS)
    }

    /// The wall-clock limit for one sandbox run over a source of
    /// `source_len` bytes, derived from the automatic step budget.
    pub fn case_ms_for(&self, source_len: usize) -> u64 {
        if self.verify_case_ms != DEFAULT_MAX_CASE_MS {
            return self.verify_case_ms.clamp(100, 60_000);
        }
        (self.steps_for(source_len) / STEPS_PER_MILLISECOND).clamp(DEFAULT_MAX_CASE_MS, 60_000)
    }
}

/// Per-stage wall-clock timings.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Timings {
    pub parse_ms: f64,
    pub analyze_ms: f64,
    pub transform_ms: f64,
    pub codegen_ms: f64,
    pub rename_ms: f64,
    pub verify_ms: f64,
    pub total_ms: f64,
}

/// Flat summary of what the transform pipeline did.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TransformSummary {
    pub rounds: u32,
    pub total_changes: u64,
    pub unflattened_dispatchers: u64,
    pub recovered_blocks: u64,
    pub inlined_sites: u64,
    pub removed_statements: u64,
    pub folded_branches: u64,
    pub substituted_values: u64,
    pub evaluated_calls: u64,
    pub folded_table_reads: u64,
    pub evaluated_programs: u64,
    pub evaluated_regions: u64,
    pub unrolled_loops: u64,
    pub unrolled_iterations: u64,
    pub handler_sites: u64,
    pub lifted_vms: u64,
    pub lifted_instructions: u64,
    pub passes: Vec<(String, u64)>,
}

impl From<TransformReport> for TransformSummary {
    fn from(r: TransformReport) -> Self {
        Self {
            rounds: r.rounds,
            total_changes: r.total_changes,
            unflattened_dispatchers: r.unflattened_dispatchers,
            recovered_blocks: r.recovered_blocks,
            inlined_sites: r.inlined_sites,
            removed_statements: r.removed_statements,
            folded_branches: r.folded_branches,
            substituted_values: r.substituted_values,
            evaluated_calls: r.evaluated_calls,
            folded_table_reads: r.folded_table_reads,
            evaluated_programs: r.evaluated_programs,
            evaluated_regions: r.evaluated_regions,
            unrolled_loops: r.unrolled_loops,
            unrolled_iterations: r.unrolled_iterations,
            handler_sites: r.handler_sites,
            lifted_vms: r.lifted_vms,
            lifted_instructions: r.lifted_instructions,
            passes: r.passes.into_iter().map(|p| (p.kind, p.changes)).collect(),
        }
    }
}

/// One text chunk that the original script built and passed to
/// `load`/`loadstring` while the dynamic probe ran. The text is the evidence,
/// not a rewrite: reconstruction never injects it into the parent program.
#[derive(Clone, Debug, Serialize)]
pub struct DynamicChunk {
    /// Loaded through `load` (true) or `loadstring` (false).
    pub via_load: bool,
    /// Byte length of the chunk the script produced.
    pub bytes: usize,
    /// Number of lines in that chunk.
    pub lines: usize,
    /// The chunk parsed and lowered in the sandbox.
    pub compiled: bool,
    /// The captured text is a prefix of a longer chunk.
    pub truncated: bool,
    /// Captured source, capped by the sandbox.
    pub code: String,
    /// Reconstruction of the captured text when `dynamic_depth` allowed it.
    /// This is a full engine report for the chunk (its own diagnostics,
    /// verification and, at a greater depth, the chunks it loads). It is never
    /// injected into the parent output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Box<DeobfuscateReport>>,
    /// Set when a reconstruction was attempted and the engine failed
    /// internally. The captured text stays available untouched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_error: Option<String>,
}

/// Deepest loaded-code reconstruction level a request may ask for. Each level
/// runs the whole pipeline on another captured chunk, so the depth is bounded
/// as well as the total number of reconstructions.
pub const MAX_DYNAMIC_RECOVERY_DEPTH: u32 = 4;

/// Most captured chunks reconstructed in one request, summed across every
/// depth. The bound keeps an opt-in deep probe predictable.
pub const MAX_DYNAMIC_RECOVERY: usize = 16;

/// Request-wide accounting for loaded-code reconstruction. Only the shared
/// remaining count lives here: every report derives its own skipped and failed
/// counts from the chunks it actually saw, so a nested report never repeats a
/// note that belongs to its parent.
struct DynamicBudget {
    remaining: usize,
}

impl DynamicBudget {
    fn new() -> Self {
        Self { remaining: MAX_DYNAMIC_RECOVERY }
    }
}

/// Result of a deobfuscation request.
#[derive(Clone, Debug, Serialize)]
pub struct DeobfuscateReport {
    pub status: Status,
    pub ok: bool,
    pub language: String,
    pub output_dialect: String,
    pub code: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub input_lines: u64,
    pub output_lines: u64,
    pub diagnostics: DiagnosticBag,
    pub notes: Vec<String>,
    pub findings: Vec<baka_analysis::Finding>,
    pub metrics_before: Option<baka_analysis::ProgramMetrics>,
    pub metrics_after: Option<baka_analysis::ProgramMetrics>,
    pub transform: TransformSummary,
    /// Text chunks the original script built at runtime, when deterministic
    /// rewriting left a dynamic loader unresolved and the probe was allowed.
    pub dynamic: Vec<DynamicChunk>,
    /// Always `None`: naming is a separate, explicit action and never runs as
    /// part of reconstruction.
    pub rename: Option<baka_rename::RenameSummary>,
    pub verification: Option<VerificationReport>,
    pub fallback_used: bool,
    pub timings: Timings,
}

/// Result of the explicit naming action.
///
/// This is a cosmetic pass over already-reconstructed source. It never runs as
/// part of [`deobfuscate`] and never changes the meaning of the program: hints
/// are validated against the module and the printer resolves collisions.
#[derive(Clone, Debug, Serialize)]
pub struct RenameOutcome {
    /// Source with the accepted hints printed.
    pub code: String,
    /// Dialect of the output.
    pub language: String,
    /// Namer that produced the hints.
    pub namer: String,
    /// Model identifier or path, when a model was used.
    pub model: Option<String>,
    /// Device the model ran on, when a model was used.
    pub device: Option<String>,
    /// Accepted suggestions.
    pub renamed: Vec<baka_rename::RenameHint>,
    /// Spellings offered without a usable suggestion.
    pub skipped: usize,
    /// Why the namer could not run, when it could not.
    pub unavailable: Option<String>,
    pub elapsed_ms: f64,
}

/// Build the configured local model namer for the explicit naming action.
///
/// `model` overrides a model embedded in the binary. The path must name a GGUF
/// file; llama.cpp refuses anything else at load time, but the extension is
/// checked here so a mistyped log or text file is reported before loading.
pub fn local_namer(
    model: Option<&std::path::Path>,
    device: &str,
    threads: Option<usize>,
) -> Result<Box<dyn baka_rename::Namer>, String> {
    #[cfg(feature = "slm")]
    {
        use baka_rename::slm::{Device, SlmConfig, SlmNamer};

        if let Some(path) = model {
            let is_gguf = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.eq_ignore_ascii_case("gguf"))
                .unwrap_or(false);
            if !is_gguf {
                return Err("a local naming model must be a .gguf file".to_string());
            }
        }
        let path = match model {
            Some(path) => path.to_path_buf(),
            #[cfg(any(feature = "slm-embedded", feature = "slm-embedded-cpu"))]
            None => baka_rename::slm::embedded_model_path()?,
            #[cfg(not(any(feature = "slm-embedded", feature = "slm-embedded-cpu")))]
            None => {
                return Err(
                    "this build has no embedded model; choose a local .gguf file".to_string(),
                )
            }
        };
        let device = Device::parse(device)
            .ok_or_else(|| format!("unknown device '{device}'; use auto, cpu or gpu"))?;
        let config = SlmConfig {
            threads: threads.unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
            }),
            model: path,
            device,
        };
        let namer = SlmNamer::load(&config)?;
        Ok(Box::new(namer))
    }
    #[cfg(not(feature = "slm"))]
    {
        let _ = (model, device, threads);
        Err("this build was compiled without the local model backend".to_string())
    }
}

/// Apply an explicit naming pass to already-reconstructed source.
///
/// The input is parsed and lowered again, every obfuscated local is offered to
/// `namer`, and the accepted hints are printed with the normal code generator.
/// The result is reparsed before it is returned, so a broken suggestion can
/// never produce text that no longer parses. This is not a deobfuscation run:
/// no rewrite, decoder evaluation or verification is performed here.
pub fn rename_source(
    source: &str,
    namer: &mut dyn baka_rename::Namer,
) -> Result<RenameOutcome, String> {
    let started = Instant::now();
    let chunk = parse(source).map_err(|e| format!("parse: {}", e.message))?;
    let mut module = lower_chunk(&chunk).map_err(|e| format!("lower: {}", e.message))?;
    let language = match module.language {
        Language::Luau => "luau",
        _ => "lua",
    };
    let report = baka_rename::rename(&mut module, namer);
    let mut renamed = Vec::with_capacity(report.renamed.len());
    for (id, new) in &report.renamed {
        renamed.push(baka_rename::RenameHint {
            from: module.var(*id).name.clone(),
            to: new.clone(),
        });
    }
    let config = CodegenConfig::default();
    let generated = baka_codegen::generate(&module, &config);
    if let Err(error) = parse(&generated.code) {
        return Err(format!(
            "the renamed source did not parse again: {}",
            error.message
        ));
    }
    Ok(RenameOutcome {
        code: generated.code,
        language: language.to_string(),
        namer: namer.describe().to_string(),
        model: namer.model(),
        device: namer.device(),
        renamed,
        skipped: report.skipped.len(),
        unavailable: namer.error(),
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// Progress callback payload. Fractions are real stage boundaries, not an
/// animation: they only advance when a stage actually completes.
#[derive(Clone, Debug)]
pub struct Progress {
    pub stage: &'static str,
    pub fraction: f32,
    pub detail: String,
}

pub type ProgressFn<'a> = dyn FnMut(&Progress) + 'a;

/// A cooperative cancellation flag for a long engine run.
///
/// The engine checks the flag between pipeline stages. A stage that has
/// already started (one transform round, one verification run) is allowed to
/// finish, so a cancelled run always leaves a consistent report and never
/// aborts in the middle of a rewrite. Cloning the token shares the flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Ask the run to stop after the current stage.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The report for a run stopped by a [`CancelToken`].
///
/// It is deliberately an error, not an empty reconstruction: the unchanged
/// input is returned so a caller can never mistake cancellation for a rewrite.
fn cancelled_report(
    source: &str,
    options: &EngineOptions,
    started: Instant,
    stage: &str,
) -> DeobfuscateReport {
    let mut diagnostics = DiagnosticBag::new();
    diagnostics.push(
        Diagnostic::error(
            "engine/cancelled",
            format!("The run was cancelled between stages while it was in '{stage}'."),
        )
        .stage(stage),
    );
    DeobfuscateReport {
        status: Status::Error,
        ok: false,
        language: "unknown".into(),
        output_dialect: options.dialect_label(),
        code: source.to_string(),
        input_bytes: source.len() as u64,
        output_bytes: source.len() as u64,
        input_lines: source.lines().count() as u64,
        output_lines: source.lines().count() as u64,
        diagnostics,
        notes: vec!["The input was returned unchanged because the request was cancelled.".into()],
        findings: Vec::new(),
        metrics_before: None,
        metrics_after: None,
        transform: TransformSummary::default(),
        dynamic: Vec::new(),
        rename: None,
        verification: None,
        fallback_used: false,
        timings: Timings {
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            ..Timings::default()
        },
    }
}

/// Process one source text end to end.
pub fn deobfuscate(source: &str, options: &EngineOptions) -> DeobfuscateReport {
    deobfuscate_with_progress(source, options, &mut |_| {})
}

pub fn deobfuscate_with_progress(
    source: &str,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
) -> DeobfuscateReport {
    deobfuscate_with_cancel(source, options, progress, &CancelToken::new())
}

/// Process one source text and stop at the next stage boundary when `cancel`
/// is set.
///
/// Cancellation is cooperative. A stage that has already started finishes
/// first, so the result is either the normal report or the unchanged input with
/// an `engine/cancelled` diagnostic; there is no partially rewritten output.
pub fn deobfuscate_with_cancel(
    source: &str,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
    cancel: &CancelToken,
) -> DeobfuscateReport {
    let cancel = cancel.clone();
    // A library bug must never abort the process that is merely inspecting an
    // untrusted script. Unwinding here converts an internal panic into an
    // honest error report; the input is never executed outside the sandbox.
    match catch_unwind(AssertUnwindSafe(|| {
        // Stage updates are forwarded over a channel so the caller's callback
        // stays on its own thread while the engine runs on the big stack.
        let (sender, receiver) = std::sync::mpsc::channel::<Progress>();
        std::thread::scope(|scope| {
            let handle = std::thread::Builder::new()
                .name("baka-engine".into())
                .stack_size(ENGINE_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    let mut emit = |update: &Progress| {
                        // A closed channel only means the caller stopped
                        // caring about stage updates; the run continues.
                        let _ = sender.send(update.clone());
                    };
                    deobfuscate_impl(
                        source,
                        options,
                        &mut emit,
                        &cancel,
                        &mut DynamicBudget::new(),
                    )
                })
                .expect("failed to start the engine stack");
            for update in receiver.iter() {
                progress(&update);
            }
            match handle.join() {
                Ok(report) => report,
                Err(payload) => std::panic::resume_unwind(payload),
            }
        })
    })) {
        Ok(report) => report,
        Err(payload) => panicked_report(source, options, panic_message(&payload)),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown internal panic".to_string()
    }
}

/// Stack size for the recursive parse/lower/print pipeline.
///
/// The parser deliberately accepts deeply nested input up to its own guard,
/// and every stage from lowering to printing recurses over the same structure.
/// The default 1 MiB main-thread stack is exhausted long before the guard would
/// fire, which turns an honest rejection into a process abort. The engine
/// therefore runs on a dedicated, generously sized stack; the guard remains the
/// semantic limit and the stack is only the safety margin.
const ENGINE_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Run a recursive engine stage on the dedicated stack. Scoped so borrows of
/// the caller's data stay valid without copying the input.
fn on_engine_stack<T, F>(f: F) -> T
where
    T: Send,
    F: FnOnce() -> T + Send,
{
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("baka-engine".into())
            .stack_size(ENGINE_STACK_BYTES)
            .spawn_scoped(scope, f)
            .expect("failed to start the engine stack");
        match handle.join() {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

fn panicked_report(source: &str, options: &EngineOptions, message: String) -> DeobfuscateReport {
    let mut diagnostics = DiagnosticBag::new();
    diagnostics.push(
        Diagnostic::error(
            "engine/panic",
            format!("An internal error stopped processing before a result was produced: {message}"),
        )
        .stage("engine"),
    );
    DeobfuscateReport {
        status: Status::Error,
        ok: false,
        language: "unknown".into(),
        output_dialect: options.dialect_label(),
        code: String::new(),
        input_bytes: source.len() as u64,
        output_bytes: 0,
        input_lines: source.lines().count() as u64,
        output_lines: 0,
        diagnostics,
        notes: Vec::new(),
        findings: Vec::new(),
        metrics_before: None,
        metrics_after: None,
        transform: TransformSummary::default(),
        dynamic: Vec::new(),
        rename: None,
        verification: None,
        fallback_used: false,
        timings: Timings::default(),
    }
}

/// True when the module still names `load` or `loadstring` anywhere.
///
/// A direct call is the common case, but an alias that survived propagation is
/// equally evidence that the program builds a chunk at runtime. The probe runs
/// the original and simply finds nothing when no chunk is produced.
fn has_unresolved_loader(module: &baka_ir::Module) -> bool {
    let mut found = false;
    for function in &module.functions {
        baka_analysis::each_block_expr(&function.body, &mut |expr| {
            if found {
                return;
            }
            if let baka_ir::Expr::Global(name) = expr {
                if name == "load" || name == "loadstring" {
                    found = true;
                }
            }
        });
        if found {
            break;
        }
    }
    found
}

/// Execute the original with full tracing and collect the text chunks it built.
///
/// A chunk that interpolates its varargs produces a different text per input,
/// so the probe runs a few deterministic profiles and merges what they build.
/// Every run is a fresh sandbox, so no state leaks between profiles.
fn dynamic_chunks(
    module: &baka_ir::Module,
    text: &str,
    options: &EngineOptions,
) -> Vec<DynamicChunk> {
    let runtime = baka_runtime::RuntimeConfig {
        max_steps: options.steps_for(text.len()),
        trace: baka_runtime::TraceLevel::Full,
        trace_cap: 2_000,
        place_id: options.place_id,
        game_id: options.game_id,
        chunk_name: options.chunk_name.clone(),
        ..Default::default()
    };
    let profiles = [
        Vec::new(),
        vec![baka_runtime::Value::Int(1)],
        vec![baka_runtime::Value::str("probe")],
    ];
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for varargs in profiles {
        let result = baka_runtime::execute_module_with_inputs(
            module,
            text,
            &runtime,
            &baka_runtime::RunInputs { varargs, globals: Vec::new() },
        );
        for chunk in &result.trace.chunks {
            if chunk.bytes < 8 || out.len() >= 12 || !seen.insert(chunk.text.clone()) {
                continue;
            }
            out.push(DynamicChunk {
                via_load: chunk.via_load,
                bytes: chunk.bytes,
                lines: chunk.lines,
                compiled: chunk.compiled,
                truncated: chunk.truncated,
                code: chunk.text.clone(),
                recovered: None,
                recovery_error: None,
            });
        }
        if out.len() >= 12 {
            break;
        }
    }
    out
}

/// Reconstruct captured chunks one level below the run that captured them.
///
/// The nested request uses the same options with one less level and shares the
/// request-wide budget, so a chunk that is itself a loader is probed again
/// without letting a chain of loaders multiply the work without bound.
fn recover_captured_chunks(
    chunks: Vec<DynamicChunk>,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
    cancel: &CancelToken,
    budget: &mut DynamicBudget,
) -> Vec<DynamicChunk> {
    let depth = options.dynamic_depth.min(MAX_DYNAMIC_RECOVERY_DEPTH);
    if depth == 0 {
        return chunks;
    }
    let total = chunks.len();
    let mut out = Vec::with_capacity(total);
    for (index, mut chunk) in chunks.into_iter().enumerate() {
        if cancel.is_cancelled() {
            // The caller returns a cancelled report right after this stage, so
            // the unrecovered remainder is never presented as a result.
            break;
        }
        if chunk.truncated {
            // The captured text is only a prefix; the missing tail could hold
            // the real program, so a reconstruction would describe a different
            // chunk. Keep the evidence untouched.
            out.push(chunk);
            continue;
        }
        if !chunk.compiled {
            out.push(chunk);
            continue;
        }
        if budget.remaining == 0 {
            out.push(chunk);
            continue;
        }
        budget.remaining -= 1;
        progress(&Progress {
            stage: "dynamic",
            fraction: 0.97,
            detail: format!("reconstructing loaded code {}/{}", index + 1, total),
        });
        let mut nested = options.clone();
        nested.dynamic_depth = depth - 1;
        let mut ignore = |_: &Progress| {};
        let attempt = catch_unwind(AssertUnwindSafe(|| {
            deobfuscate_impl(&chunk.code, &nested, &mut ignore, cancel, budget)
        }));
        match attempt {
            Ok(recovered) => chunk.recovered = Some(Box::new(recovered)),
            Err(payload) => {
                chunk.recovery_error = Some(format!(
                    "The chunk reconstruction failed internally: {}",
                    panic_message(&payload)
                ));
            }
        }
        out.push(chunk);
    }
    out
}

fn deobfuscate_impl(
    source: &str,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
    cancel: &CancelToken,
    budget: &mut DynamicBudget,
) -> DeobfuscateReport {
    macro_rules! cancel_check {
        ($started:expr, $stage:expr) => {
            if cancel.is_cancelled() {
                return cancelled_report(source, options, $started, $stage);
            }
        };
    }
    let started = Instant::now();
    let mut diagnostics = DiagnosticBag::new();
    let mut notes = Vec::new();
    let mut timings = Timings::default();

    let mut report = DeobfuscateReport {
        status: Status::Error,
        ok: false,
        language: "unknown".into(),
        output_dialect: options.dialect_label(),
        code: String::new(),
        input_bytes: source.len() as u64,
        output_bytes: 0,
        input_lines: source.lines().count() as u64,
        output_lines: 0,
        diagnostics: DiagnosticBag::new(),
        notes: Vec::new(),
        findings: Vec::new(),
        metrics_before: None,
        metrics_after: None,
        transform: TransformSummary::default(),
        dynamic: Vec::new(),
        rename: None,
        verification: None,
        fallback_used: false,
        timings,
    };

    // -- 1. input validation ------------------------------------------------
    let (text, prepared) = match prepare_source(source, options) {
        Ok(v) => v,
        Err((bag, code)) => {
            report.diagnostics = bag;
            timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            report.timings = timings;
            report.notes = notes;
            report.code = code;
            return report;
        }
    };
    cancel_check!(started, "prepare");
    notes.extend(prepared);

    // -- 2. parse ------------------------------------------------------------
    let t = Instant::now();
    let chunk = match parse(&text) {
        Ok(c) => c,
        Err(e) => {
            let d = baka_diagnostics::from_parse_error(&e);
            diagnostics.push(d);
            report.diagnostics = diagnostics;
            report.code = text;
            report.notes = notes;
            timings.parse_ms = t.elapsed().as_secs_f64() * 1000.0;
            timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            report.timings = timings;
            return report;
        }
    };
    cancel_check!(started, "parse");
    timings.parse_ms = t.elapsed().as_secs_f64() * 1000.0;
    // The union parser accepts every dialect; when no dialect marker exists the
    // syntax is reported as plain Lua rather than as an unknown language.
    report.language = match chunk.language {
        Language::Unknown => Language::Lua.as_str().to_string(),
        other => other.as_str().to_string(),
    };
    progress(&Progress {
        stage: "parse",
        fraction: 0.15,
        detail: format!("{} bytes parsed", text.len()),
    });

    // -- 3. lower ------------------------------------------------------------
    let mut module = match lower_chunk(&chunk) {
        Ok(m) => m,
        Err(e) => {
            diagnostics.push(
                Diagnostic::error("lower/failed", e.message.clone())
                    .stage("ir")
                    .span(e.span),
            );
            report.diagnostics = diagnostics;
            report.code = text;
            report.notes = notes;
            timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            report.timings = timings;
            return report;
        }
    };
    for warning in &module.warnings {
        diagnostics.push(
            Diagnostic::warning("lower/approximation", warning.message.clone())
                .stage("ir")
                .span(warning.span),
        );
    }
    let original = module.clone();
    cancel_check!(started, "lower");

    // -- 4. analysis ---------------------------------------------------------
    if options.analysis {
        let t = Instant::now();
        let before = baka_analysis::measure(&module, &text);
        report.findings = baka_analysis::detect(&module, &text);
        report.metrics_before = Some(before);
        timings.analyze_ms = t.elapsed().as_secs_f64() * 1000.0;
        progress(&Progress {
            stage: "analyze",
            fraction: 0.3,
            detail: format!("{} findings", report.findings.len()),
        });
    }
    cancel_check!(started, "analysis");

    // -- 5. transforms -------------------------------------------------------
    // The whole-program probe and every closed-region probe can execute a
    // large part of the chunk, so they get the request's sandbox budget
    // instead of the transform default. Verification uses the same limit,
    // which keeps a deep fold verifiable instead of inconclusive.
    let mut transform_config = options.transform.clone();
    transform_config.whole_program_steps = options.max_steps;
    transform_config.closed_region_steps = options.max_steps;
    let t = Instant::now();
    let transform = baka_transform::transform(&mut module, &transform_config);
    timings.transform_ms = t.elapsed().as_secs_f64() * 1000.0;
    report.transform = TransformSummary::from(transform);
    progress(&Progress {
        stage: "transform",
        fraction: 0.55,
        detail: format!("{} changes", report.transform.total_changes),
    });
    cancel_check!(started, "transform");

    // -- 5b. naming ----------------------------------------------------------
    // Naming is deliberately not part of reconstruction. It is a separate,
    // explicit action (`rename_source`) because it is slow and, with a hosted
    // provider, may leave the machine. Deobfuscation never waits for it.

    // -- 6. code generation --------------------------------------------------
    let t = Instant::now();
    let cfg = options.codegen();
    let generated = baka_codegen::generate(&module, &cfg);
    timings.codegen_ms = t.elapsed().as_secs_f64() * 1000.0;
    for warning in &generated.warnings {
        diagnostics.push(Diagnostic::warning("codegen/degraded", warning.clone()).stage("codegen"));
    }
    let mut code = generated.code.clone();
    let mut output_dialect = match cfg.dialect {
        Dialect::MatchInput => {
            if module.language == Language::Luau {
                "luau"
            } else {
                "lua"
            }
        }
        Dialect::Lua => "lua",
        Dialect::Luau => "luau",
    };
    progress(&Progress {
        stage: "codegen",
        fraction: 0.7,
        detail: format!("{} lines", generated.lines),
    });
    cancel_check!(started, "codegen");

    // -- 7. verification -----------------------------------------------------
    let mut status = Status::Unverified;
    if options.verify {
        let t = Instant::now();
        let vcfg = options.verify_config_for(text.len());
        let verification = baka_verify::verify(&original, &text, &generated.code, &vcfg);
        timings.verify_ms = t.elapsed().as_secs_f64() * 1000.0;
        status = match verification.status {
            VerifyStatus::Verified => Status::Verified,
            VerifyStatus::Unverified => Status::Unverified,
            VerifyStatus::Mismatch | VerifyStatus::Failed => {
                if options.fallback_on_mismatch {
                    // Returning the same MIR through the same printer would
                    // inherit whatever printer or parser defect broke the
                    // round trip. The only provably faithful fallback is the
                    // input text itself.
                    code = text.clone();
                    output_dialect = if original.language == Language::Luau { "luau" } else { "lua" };
                    report.fallback_used = true;
                    notes.push(
                        "Verification detected a behavioral difference, so the rewrite was rejected and the faithful reprint of the input is returned."
                            .into(),
                    );
                    diagnostics.push(
                        Diagnostic::error(
                            "verify/rejected",
                            "The reconstructed output did not match the input under sandboxed differential execution.",
                        )
                        .stage("verify"),
                    );
                    Status::Rejected
                } else {
                    Status::Rejected
                }
            }
        };
        report.verification = Some(verification);
        progress(&Progress {
            stage: "verify",
            fraction: 0.95,
            detail: status.as_str().to_string(),
        });
    } else {
        notes.push("Verification was disabled for this request; the output is not behaviorally confirmed.".into());
    }
    cancel_check!(started, "verify");

    // -- 7b. dynamic evidence ------------------------------------------------
    // Static rewriting can reach a fixpoint while the script still builds a
    // chunk at runtime. Executing the *original* in the sandbox reveals those
    // chunks; they are reported as evidence and never injected into the output.
    if options.dynamic && status != Status::Error && has_unresolved_loader(&module) {
        progress(&Progress {
            stage: "dynamic",
            fraction: 0.97,
            detail: "probing loaders".into(),
        });
        let probe = catch_unwind(AssertUnwindSafe(|| {
            dynamic_chunks(&original, &text, options)
        }));
        match probe {
            Ok(chunks) if !chunks.is_empty() => {
                let captured = chunks.len();
                let chunks = recover_captured_chunks(chunks, options, progress, cancel, budget);
                let recovered = chunks.iter().filter(|c| c.recovered.is_some()).count();
                let truncated = chunks.iter().filter(|c| c.truncated).count();
                let failed = chunks.iter().filter(|c| c.recovery_error.is_some()).count();
                let over_budget = chunks
                    .iter()
                    .filter(|c| {
                        c.compiled && !c.truncated && c.recovered.is_none() && c.recovery_error.is_none()
                    })
                    .count();
                if options.dynamic_depth == 0 {
                    notes.push(format!(
                        "The runtime probe captured {} text chunk(s) that the original builds and loads; they are evidence, not part of the verified output.",
                        captured
                    ));
                } else {
                    notes.push(format!(
                        "The runtime probe captured {} text chunk(s) that the original builds and loads; {} were reconstructed. The captured text is evidence, not part of the verified output.",
                        captured, recovered
                    ));
                }
                if options.dynamic_depth > 0 {
                    if truncated > 0 {
                        notes.push(format!(
                            "{} captured chunk(s) are prefixes of a longer text, so they were reported but not reconstructed.",
                            truncated
                        ));
                    }
                    if over_budget > 0 {
                        notes.push(format!(
                            "{} captured chunk(s) were left as text because the request reached its budget of {} reconstructed chunks.",
                            over_budget, MAX_DYNAMIC_RECOVERY
                        ));
                    }
                    if failed > 0 {
                        notes.push(format!(
                            "{} captured chunk(s) could not be reconstructed because the engine failed internally; the parent result is unaffected.",
                            failed
                        ));
                    }
                }
                report.dynamic = chunks;
            }
            Ok(_) => notes.push(
                "A reference to load or loadstring remained, but the sandbox observed no text chunk: the call may be unreachable, or it may depend on input the analysis environment does not provide."
                    .into(),
            ),
            Err(_) => notes.push(
                "The runtime probe failed internally; the deterministic reconstruction is unaffected."
                    .into(),
            ),
        }
    }

    cancel_check!(started, "dynamic");
    if options.analysis {
        // After a fallback the returned `code` is the input again, so the
        // metrics of the attempted rewrite would describe a program the caller
        // never receives. Omitting them is the honest result.
        if report.fallback_used {
            notes.push(
                "Post-transform metrics are omitted because the rewrite was rejected and the input was returned."
                    .into(),
            );
        } else {
            report.metrics_after = Some(baka_analysis::measure(&module, &text));
        }
    }

    cancel_check!(started, "finish");
    report.status = status;
    report.ok = status.ok();
    report.code = code;
    report.output_dialect = output_dialect.to_string();
    report.output_bytes = report.code.len() as u64;
    report.output_lines = report.code.lines().count() as u64;
    report.diagnostics = diagnostics;
    report.notes = notes;
    timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    report.timings = timings;
    progress(&Progress { stage: "done", fraction: 1.0, detail: status.as_str().to_string() });
    report
}

impl EngineOptions {
    pub fn dialect_label(&self) -> String {
        match self.dialect {
            Dialect::MatchInput => "match-input".into(),
            Dialect::Lua => "lua".into(),
            Dialect::Luau => "luau".into(),
        }
    }
}

/// Validate and normalise the source text.
fn prepare_source(source: &str, options: &EngineOptions) -> Result<(String, Vec<String>), (DiagnosticBag, String)> {
    let mut bag = DiagnosticBag::new();
    let mut notes = Vec::new();
    if source.len() > options.max_source_bytes {
        bag.push(Diagnostic::error(
            "input/too-large",
            format!(
                "Input is {} bytes, which exceeds the {} byte limit.",
                source.len(),
                options.max_source_bytes
            ),
        ));
        return Err((bag, String::new()));
    }
    if source.contains('\u{0}') {
        bag.push(Diagnostic::error(
            "input/binary",
            "Input contains NUL bytes and does not look like Lua source text.",
        ));
        return Err((bag, String::new()));
    }
    if source.trim().is_empty() {
        bag.push(Diagnostic::error("input/empty", "Input is empty."));
        return Err((bag, String::new()));
    }
    let mut text = source.to_string();
    if text.starts_with('\u{feff}') {
        text = text.trim_start_matches('\u{feff}').to_string();
        notes.push("A leading byte-order mark was removed before parsing.".into());
    }
    Ok((text, notes))
}

/// Analyze a source text without transforming it.
#[derive(Clone, Debug, Serialize)]
pub struct AnalysisOutcome {
    pub ok: bool,
    pub diagnostics: DiagnosticBag,
    pub report: Option<AnalysisReport>,
    pub elapsed_ms: f64,
}

pub fn analyze_source(source: &str, options: &EngineOptions) -> AnalysisOutcome {
    match catch_unwind(AssertUnwindSafe(|| {
        on_engine_stack(|| analyze_source_impl(source, options))
    })) {
        Ok(outcome) => outcome,
        Err(payload) => {
            let mut diagnostics = DiagnosticBag::new();
            diagnostics.push(
                Diagnostic::error(
                    "engine/panic",
                    format!("Analysis failed internally: {}", panic_message(&payload)),
                )
                .stage("analysis"),
            );
            AnalysisOutcome {
                ok: false,
                diagnostics,
                report: None,
                elapsed_ms: 0.0,
            }
        }
    }
}

fn analyze_source_impl(source: &str, options: &EngineOptions) -> AnalysisOutcome {
    let started = Instant::now();
    let mut bag = DiagnosticBag::new();
    let (text, notes) = match prepare_source(source, options) {
        Ok(v) => v,
        Err((bag, _)) => {
            return AnalysisOutcome {
                ok: false,
                diagnostics: bag,
                report: None,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            };
        }
    };
    let _ = notes;
    let chunk = match parse(&text) {
        Ok(c) => c,
        Err(e) => {
            bag.push(baka_diagnostics::from_parse_error(&e));
            return AnalysisOutcome {
                ok: false,
                diagnostics: bag,
                report: None,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            };
        }
    };
    let module = match lower_chunk(&chunk) {
        Ok(m) => m,
        Err(e) => {
            bag.push(Diagnostic::error("lower/failed", e.message.clone()).stage("ir").span(e.span));
            return AnalysisOutcome {
                ok: false,
                diagnostics: bag,
                report: None,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            };
        }
    };
    let mut report = analyze::analyze(&module, &text);
    for warning in &module.warnings {
        bag.push(
            Diagnostic::warning("lower/approximation", warning.message.clone())
                .stage("ir")
                .span(warning.span),
        );
    }
    report.notes.extend(notes);
    AnalysisOutcome {
        ok: true,
        diagnostics: bag,
        report: Some(report),
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Verify an already generated source against an original source, without
/// running the transform pipeline. Used by the API's verify endpoint and by
/// external tooling that produced its own rewrite.
pub fn verify_sources(
    original: &str,
    generated: &str,
    options: &EngineOptions,
) -> Result<VerificationReport, DiagnosticBag> {
    match catch_unwind(AssertUnwindSafe(|| {
        on_engine_stack(|| {
            let mut bag = DiagnosticBag::new();
            let (orig, _) = prepare_source(original, options).map_err(|(b, _)| b)?;
            let chunk = parse(&orig).map_err(|e| {
                bag.push(baka_diagnostics::from_parse_error(&e));
                bag.clone()
            })?;
            let module = lower_chunk(&chunk).map_err(|e| {
                bag.push(Diagnostic::error("lower/failed", e.message.clone()).span(e.span));
                bag.clone()
            })?;
            Ok(baka_verify::verify(
                &module,
                &orig,
                generated,
                &options.verify_config_for(orig.len()),
            ))
        })
    })) {
        Ok(result) => result,
        Err(payload) => {
            let mut bag = DiagnosticBag::new();
            bag.push(
                Diagnostic::error(
                    "engine/panic",
                    format!("Verification failed internally: {}", panic_message(&payload)),
                )
                .stage("verify"),
            );
            Err(bag)
        }
    }
}

/// Sandboxed behavioral run.
#[derive(Clone, Debug, Serialize)]
pub struct SandboxReport {
    pub status: String,
    pub steps: u64,
    pub elapsed_ms: f64,
    pub returns: Vec<String>,
    /// Exact captured standard-output bytes as lossy UTF-8. `output` is the
    /// line view; this keeps interleaving and a missing final newline.
    pub stdout: String,
    pub output: Vec<String>,
    pub error: Option<String>,
    /// 1-based source line of the failing operation, when the run stopped with
    /// a Lua error on a known line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_line: Option<u32>,
    /// 1-based byte column of the failing operation. A minified program puts
    /// every statement on one line, so this is often the only locator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_column: Option<u32>,
    /// Call-stack entries from the innermost frame outwards, when the run
    /// stopped with a Lua error. Empty for every other status.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub traceback: Vec<String>,
    pub simulated: Vec<String>,
    pub notes: Vec<String>,
    /// Environment log for an explicit traced run: events and the text chunks
    /// the script passed to `load`/`loadstring`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<baka_runtime::Trace>,
}

pub fn run_sandboxed(source: &str, options: &EngineOptions) -> Result<SandboxReport, DiagnosticBag> {
    match catch_unwind(AssertUnwindSafe(|| {
        on_engine_stack(|| run_sandboxed_impl(source, options))
    })) {
        Ok(result) => result,
        Err(payload) => {
            let mut bag = DiagnosticBag::new();
            bag.push(
                Diagnostic::error(
                    "sandbox/panic",
                    format!(
                        "Processing the input failed internally before the sandbox finished: {}",
                        panic_message(&payload)
                    ),
                )
                .stage("runtime"),
            );
            Err(bag)
        }
    }
}

fn run_sandboxed_impl(
    source: &str,
    options: &EngineOptions,
) -> Result<SandboxReport, DiagnosticBag> {
    let started = Instant::now();
    let (text, _) = prepare_source(source, options).map_err(|(bag, _)| bag)?;
    let chunk = parse(&text).map_err(|e| {
        let mut bag = DiagnosticBag::new();
        bag.push(baka_diagnostics::from_parse_error(&e));
        bag
    })?;
    let module = lower_chunk(&chunk).map_err(|e| {
        let mut bag = DiagnosticBag::new();
        bag.push(Diagnostic::error("lower/failed", e.message.clone()).span(e.span));
        bag
    })?;
    let runtime = baka_runtime::RuntimeConfig {
        max_steps: options.steps_for(text.len()),
        trace: options.trace,
        trace_cap: options.trace_cap,
        place_id: options.place_id,
        game_id: options.game_id,
        chunk_name: options.chunk_name.clone(),
        ..Default::default()
    };
    let result = match catch_unwind(AssertUnwindSafe(|| {
        baka_runtime::execute_module(&module, &text, &runtime)
    })) {
        Ok(result) => result,
        Err(payload) => {
            let mut bag = DiagnosticBag::new();
            bag.push(
                Diagnostic::error(
                    "sandbox/panic",
                    format!("The sandbox interpreter failed internally: {}", panic_message(&payload)),
                )
                .stage("runtime"),
            );
            return Err(bag);
        }
    };
    use baka_runtime::RunStatus;
    Ok(SandboxReport {
        status: match result.status {
            RunStatus::Completed => "completed",
            RunStatus::Error => "error",
            RunStatus::Unsupported => "unsupported",
            RunStatus::BudgetExceeded => "budget_exceeded",
            RunStatus::Timeout => "timeout",
            RunStatus::Cancelled => "cancelled",
        }
        .into(),
        steps: result.steps,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        returns: result.returns.iter().map(value_text).collect(),
        stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
        output: result.output.clone(),
        error: result.error.as_ref().map(|e| format!("{:?}: {}", e.kind, e.message)),
        error_line: result.error.as_ref().map(|e| e.line).filter(|line| *line > 0),
        error_column: result.error.as_ref().map(|e| e.column).filter(|column| *column > 0),
        traceback: result
            .error
            .as_ref()
            .map(|e| e.traceback.clone())
            .unwrap_or_default(),
        simulated: result.simulated.iter().cloned().collect(),
        notes: Vec::new(),
        trace: if options.trace == baka_runtime::TraceLevel::Off {
            None
        } else {
            Some(result.trace.clone())
        },
    })
}

fn value_text(v: &baka_runtime::Value) -> String {
    use baka_runtime::Value;
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => format!("{b}"),
        Value::Int(i) => format!("{i}"),
        Value::Num(n) => format!("{n}"),
        Value::Str(s) => {
            let text = String::from_utf8_lossy(s);
            if text.len() > 4096 {
                // The limit is in bytes, but a slice must end on a character
                // boundary: a multi-byte character at the offset would panic.
                let mut cut = 4096;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}... ({} bytes)", &text[..cut], s.len())
            } else {
                text.into_owned()
            }
        }
        Value::Table(_) => "table".into(),
        Value::Function(_) | Value::Native(_) | Value::Builtin(_) => "function".into(),
        Value::UserData(u) => format!("userdata<{}>", u.type_name()),
        Value::Buffer(_) => "buffer".into(),
        Value::Thread(_) => "thread".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_automatic_sandbox_budget_scales_with_the_input() {
        let options = EngineOptions::default();
        assert_eq!(options.verify_config_for(0).max_steps, 5_000_000);
        assert_eq!(options.verify_config_for(4 * 1024).max_steps, 5_000_000);
        assert_eq!(options.verify_config_for(200_000).max_steps, 102_400_000);
        assert_eq!(options.verify_config_for(200_000).max_case_ms, 12_800);
        assert_eq!(
            options.verify_config_for(32 * 1024 * 1024).max_steps,
            MAX_SANDBOX_STEPS
        );
        assert_eq!(options.verify_config_for(32 * 1024 * 1024).max_case_ms, 60_000);
    }

    #[test]
    fn an_explicit_sandbox_budget_is_not_scaled() {
        let options = EngineOptions {
            max_steps: 7_000_000,
            verify_case_ms: 9_000,
            ..EngineOptions::default()
        };
        let config = options.verify_config_for(1_000_000);
        assert_eq!(config.max_steps, 7_000_000);
        assert_eq!(config.max_case_ms, 9_000);
    }

    #[test]
    fn verify_case_budget_is_clamped_into_the_config() {
        let exact = EngineOptions {
            verify_case_ms: 9_000,
            ..EngineOptions::default()
        };
        assert_eq!(exact.verify_config().max_case_ms, 9_000);
        let high = EngineOptions {
            verify_case_ms: 900_000,
            ..EngineOptions::default()
        };
        assert_eq!(high.verify_config().max_case_ms, 60_000);
        let low = EngineOptions {
            verify_case_ms: 1,
            ..EngineOptions::default()
        };
        assert_eq!(low.verify_config().max_case_ms, 100);
    }
}

