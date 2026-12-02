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
    pub max_source_bytes: usize,
    /// Return the faithful reprint instead of a rewrite when verification fails.
    pub fallback_on_mismatch: bool,
    /// Collect findings and metrics before transforming.
    pub analysis: bool,
    /// Ask a local model for readable names for obfuscated locals. Off by
    /// default: reconstruction never depends on it and the default build does
    /// not contain the model backend.
    pub rename: baka_rename::RenameOptions,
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
            max_steps: 5_000_000,
            max_source_bytes: 32 * 1024 * 1024,
            fallback_on_mismatch: true,
            analysis: true,
            rename: baka_rename::RenameOptions::default(),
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
        VerifyConfig {
            differential: self.differential,
            max_steps: self.max_steps,
            max_profiles: self.compare_profiles.max(1),
            codegen: self.codegen(),
            ..VerifyConfig::default()
        }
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
    pub evaluated_prefixes: u64,
    pub unrolled_loops: u64,
    pub unrolled_iterations: u64,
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
            evaluated_prefixes: r.evaluated_prefixes,
            unrolled_loops: r.unrolled_loops,
            unrolled_iterations: r.unrolled_iterations,
            passes: r.passes.into_iter().map(|p| (p.kind, p.changes)).collect(),
        }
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
    /// Naming suggestions; `None` when no model was configured.
    pub rename: Option<baka_rename::RenameSummary>,
    pub verification: Option<VerificationReport>,
    pub fallback_used: bool,
    pub timings: Timings,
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

/// Process one source text end to end.
pub fn deobfuscate(source: &str, options: &EngineOptions) -> DeobfuscateReport {
    deobfuscate_with_progress(source, options, &mut |_| {})
}

pub fn deobfuscate_with_progress(
    source: &str,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
) -> DeobfuscateReport {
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
                    deobfuscate_impl(source, options, &mut emit)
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
        rename: None,
        verification: None,
        fallback_used: false,
        timings: Timings::default(),
    }
}

fn deobfuscate_impl(
    source: &str,
    options: &EngineOptions,
    progress: &mut ProgressFn<'_>,
) -> DeobfuscateReport {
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

    // -- 5. transforms -------------------------------------------------------
    let t = Instant::now();
    let transform = baka_transform::transform(&mut module, &options.transform);
    timings.transform_ms = t.elapsed().as_secs_f64() * 1000.0;
    report.transform = TransformSummary::from(transform);
    progress(&Progress {
        stage: "transform",
        fraction: 0.55,
        detail: format!("{} changes", report.transform.total_changes),
    });

    // -- 5b. naming suggestions ---------------------------------------------
    // Names are cosmetic to the printer: a hint is sanitised and checked for
    // scope collisions, and the output is verified exactly like any other.
    // Reconstruction never depends on this step.
    if options.rename.enabled() {
        let t = Instant::now();
        let summary = baka_rename::run(&options.rename, &mut module);
        timings.rename_ms = t.elapsed().as_secs_f64() * 1000.0;
        if let Some(w) = summary.unavailable.as_deref() {
            diagnostics.push(
                Diagnostic::warning("rename/unavailable", w.to_string()).stage("rename"),
            );
        }
        progress(&Progress {
            stage: "rename",
            fraction: 0.65,
            detail: summary.detail(),
        });
        report.rename = Some(summary);
    }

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

    // -- 7. verification -----------------------------------------------------
    let mut status = Status::Unverified;
    if options.verify {
        let t = Instant::now();
        let vcfg = options.verify_config();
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
            Ok(baka_verify::verify(&module, &orig, generated, &options.verify_config()))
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
    pub output: Vec<String>,
    pub error: Option<String>,
    pub simulated: Vec<String>,
    pub notes: Vec<String>,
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
        max_steps: options.max_steps,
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
        output: result.output.clone(),
        error: result.error.as_ref().map(|e| format!("{:?}: {}", e.kind, e.message)),
        simulated: result.simulated.iter().cloned().collect(),
        notes: Vec::new(),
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
                format!("{}... ({} bytes)", &text[..4096], s.len())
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
