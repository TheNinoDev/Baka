//! Independent verification of generated source.
//!
//! Verification answers one narrow, honest question: *does the emitted source
//! behave the same as the input on the paths we can execute?* It never claims a
//! formal proof. Three independent checks are combined:
//!
//! 1. the emitted source must parse and lower again,
//! 2. printing the re-lowered module must be a fixed point, and
//! 3. the input and the re-parsed output must produce the same observable
//!    results (returns, exact stdout bytes, error class) under deterministic sandboxed
//!    execution, across several vararg profiles when the chunk accepts them.
//!    Addresses are process-specific, so a printed table, function or thread is
//!    compared by the per-run ordinal of the object instead of its raw pointer.
//!
//! The original is executed twice on every profile so nondeterminism in the
//! program itself is detected instead of being blamed on the transformation.

use baka_ir::{lower_chunk_as, Block, Expr, Module};
use baka_parser::parse;
use baka_runtime::{execute_module_with_inputs, RunInputs, RunStatus, Value};
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct VerifyConfig {
    /// Run the input and output in sandboxes and compare observations.
    pub differential: bool,
    /// Step limit for a single sandbox run.
    pub max_steps: u64,
    /// Wall-clock limit for a single sandbox run.
    pub max_case_ms: u64,
    /// Maximum number of vararg input profiles to try.
    pub max_profiles: usize,
    /// Execute the original twice to detect nondeterminism.
    pub check_determinism: bool,
    /// `game.PlaceId` in the simulated DataModel of every case.
    pub place_id: i64,
    /// `game.GameId` in the simulated DataModel of every case.
    pub game_id: i64,
    /// Code generation settings used for the printer fixed-point check.
    pub codegen: baka_codegen::CodegenConfig,
    /// Raw name given to the root chunk while the two sides execute. Both
    /// sides use the same name so a diagnostic that quotes it still compares.
    pub chunk_name: String,
    /// Root lines are reported as zero: a rewrite may move a statement, and the
    /// position itself is not what verification is comparing.
    pub position_mode: baka_runtime::PositionMode,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            differential: true,
            max_steps: 5_000_000,
            max_case_ms: 4_000,
            max_profiles: 5,
            check_determinism: true,
            place_id: 0,
            game_id: 0,
            codegen: baka_codegen::CodegenConfig::default(),
            chunk_name: "=(verify)".to_string(),
            position_mode: baka_runtime::PositionMode::CanonicalRoot,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    /// Reparse, printer fixed point and every conclusive differential case
    /// matched.
    Verified,
    /// The output could not be independently executed, or the printer does not
    /// reproduce itself, so only partial evidence exists.
    Unverified,
    /// At least one conclusive case behaved differently.
    Mismatch,
    /// The emitted source could not be parsed or lowered.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseVerdict {
    Match,
    Mismatch,
    Inconclusive,
    Nondeterministic,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CaseOutcome {
    pub status: String,
    pub returns: Vec<String>,
    pub output: Vec<String>,
    /// Exact captured standard-output bytes. Comparison uses these bytes, so
    /// dropping a final newline or interleaving `print` and `io.write`
    /// differently cannot hide behind the display line list.
    #[serde(serialize_with = "serialize_stdout")]
    pub stdout: Vec<u8>,
    pub error: Option<String>,
    pub steps: u64,
    /// Sandbox features the run needed to approximate (e.g. a hosted stdin read).
    /// Two runs that rely on different simulations are not comparable evidence.
    pub simulated: Vec<String>,
    /// Library calls the sandbox does not implement, in sorted order.
    pub unsupported: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DifferentialCase {
    pub profile: String,
    pub varargs: Vec<String>,
    pub original: CaseOutcome,
    pub transformed: CaseOutcome,
    pub verdict: CaseVerdict,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerifyFinding {
    pub kind: String,
    pub severity: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerificationReport {
    pub status: VerifyStatus,
    pub method: String,
    pub scope: String,
    pub reparsed: bool,
    pub relowered: bool,
    pub printer_fixed_point: bool,
    pub reparse_error: Option<String>,
    pub relower_error: Option<String>,
    pub roundtrip_note: Option<String>,
    pub cases: Vec<DifferentialCase>,
    pub matched_cases: usize,
    pub mismatched_cases: usize,
    pub inconclusive_cases: usize,
    pub findings: Vec<VerifyFinding>,
    pub elapsed_ms: f64,
}

pub fn verify(
    original: &Module,
    original_source: &str,
    generated: &str,
    config: &VerifyConfig,
) -> VerificationReport {
    let started = Instant::now();
    let mut findings = Vec::new();
    let mut report = VerificationReport {
        status: VerifyStatus::Unverified,
        method: "structural_reparse + sandboxed_differential_execution".into(),
        scope: "Path-based evidence on deterministic inputs, not a formal proof.".into(),
        reparsed: false,
        relowered: false,
        printer_fixed_point: false,
        reparse_error: None,
        relower_error: None,
        roundtrip_note: None,
        cases: Vec::new(),
        matched_cases: 0,
        mismatched_cases: 0,
        inconclusive_cases: 0,
        findings: Vec::new(),
        elapsed_ms: 0.0,
    };

    let chunk = match parse(generated) {
        Ok(c) => {
            report.reparsed = true;
            c
        }
        Err(e) => {
            let message = format!("{} at line {} column {}", e.message, e.line, e.column);
            report.reparse_error = Some(message.clone());
            findings.push(VerifyFinding {
                kind: "reparse".into(),
                severity: "error".into(),
                message,
            });
            report.status = VerifyStatus::Failed;
            report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            report.findings = findings;
            return report;
        }
    };

    let second = match lower_chunk_as(&chunk, output_language(original, config)) {
        Ok(m) => {
            report.relowered = true;
            m
        }
        Err(e) => {
            let message = e.message.clone();
            report.relower_error = Some(message.clone());
            findings.push(VerifyFinding {
                kind: "relower".into(),
                severity: "error".into(),
                message,
            });
            report.status = VerifyStatus::Failed;
            report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            report.findings = findings;
            return report;
        }
    };

    let roundtrip = baka_codegen::generate(&second, &config.codegen).code;
    report.printer_fixed_point = normalize(&roundtrip) == normalize(generated);
    if !report.printer_fixed_point {
        let diff = first_difference(&roundtrip, generated);
        report.roundtrip_note = Some(diff.clone());
        findings.push(VerifyFinding {
            kind: "printer_fixed_point".into(),
            severity: "warning".into(),
            message: format!("Generated source is not reproduced by a parse/lower/print round trip: {diff}"),
        });
    }

    if config.differential {
        let profiles = profiles(original);
        for (index, varargs) in profiles.into_iter().enumerate() {
            if index >= config.max_profiles.max(1) {
                break;
            }
            let case = run_case(
                original,
                original_source,
                &second,
                generated,
                index,
                varargs,
                config,
            );
            match case.verdict {
                CaseVerdict::Match => report.matched_cases += 1,
                CaseVerdict::Mismatch => report.mismatched_cases += 1,
                CaseVerdict::Inconclusive | CaseVerdict::Nondeterministic => {
                    report.inconclusive_cases += 1
                }
            }
            report.cases.push(case);
        }
    }

    if report.mismatched_cases > 0 {
        report.status = VerifyStatus::Mismatch;
        findings.push(VerifyFinding {
            kind: "differential_mismatch".into(),
            severity: "error".into(),
            message: "The generated program observably differs from the input on at least one executed path.".into(),
        });
    } else if report.matched_cases > 0 && report.printer_fixed_point {
        report.status = VerifyStatus::Verified;
    } else {
        report.status = VerifyStatus::Unverified;
        if report.matched_cases == 0 {
            findings.push(VerifyFinding {
                kind: "no_conclusive_path".into(),
                severity: "warning".into(),
                message: "No input profile produced a conclusive observable comparison.".into(),
            });
        }
    }
    report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    report.findings = findings;
    report
}

/// The dialect the emitted text was produced in, derived the same way
/// `baka_codegen::generate` derives it from `CodegenConfig::dialect`.
///
/// Verification must lower the reprinted text under this intended dialect
/// instead of re-detecting it from the text. Detection works from pragmas and
/// Luau-only syntax, but the printer drops `--!strict` and type annotations and
/// if-expressions are not a detection marker, so generated Luau would be
/// lowered as plain Lua. That silently changes number and typing semantics and
/// turns correct output into a false mismatch.
fn output_language(original: &Module, config: &VerifyConfig) -> baka_parser::Language {
    match config.codegen.dialect {
        baka_codegen::Dialect::MatchInput => {
            if original.language == baka_parser::Language::Luau {
                baka_parser::Language::Luau
            } else {
                // Keep an undetected chunk undetected. The runtime maps
                // `Unknown` to the union surface and Lua number semantics,
                // which is exactly what the original run used; forcing `Lua`
                // here would compare two different global environments and
                // report a false mismatch.
                original.language
            }
        }
        baka_codegen::Dialect::Lua => baka_parser::Language::Lua,
        baka_codegen::Dialect::Luau => baka_parser::Language::Luau,
    }
}

fn run_case(
    original: &Module,
    original_source: &str,
    transformed: &Module,
    generated: &str,
    index: usize,
    varargs: Vec<Value>,
    config: &VerifyConfig,
) -> DifferentialCase {
    let inputs = RunInputs { varargs: varargs.clone(), globals: Vec::new() };
    // In Luau every number is one double type, so an internal integer-shaped
    // value and the same value as a float are observationally equal. Lua 5.4
    // keeps them distinct, so the comparison is dialect-aware.
    let luau = transformed.language == baka_parser::Language::Luau;
    let first = run_sandbox(original, original_source, &inputs, config);
    let mut original_outcome = summarize(&first, luau);
    let mut verdict = CaseVerdict::Match;
    let mut detail = None;

    if config.check_determinism {
        let again = run_sandbox(original, original_source, &inputs, config);
        if outcome_key(&original_outcome) != outcome_key(&summarize(&again, luau)) {
            verdict = CaseVerdict::Nondeterministic;
            detail = Some("The input program does not behave deterministically on this profile.".into());
        }
    }

    let transformed_run = run_sandbox(transformed, generated, &inputs, config);
    let transformed_outcome = summarize(&transformed_run, luau);

    if verdict == CaseVerdict::Match {
        let a = outcome_key(&original_outcome);
        let b = outcome_key(&transformed_outcome);
        if inconclusive(&original_outcome) || inconclusive(&transformed_outcome) {
            verdict = CaseVerdict::Inconclusive;
            detail = Some(format!(
                "Execution did not reach a comparable result (original: {}, transformed: {}).",
                original_outcome.status, transformed_outcome.status
            ));
        } else if a != b {
            verdict = CaseVerdict::Mismatch;
            detail = Some(first_outcome_difference(&original_outcome, &transformed_outcome));
        } else if let Some(simulation) = simulation_difference(&original_outcome, &transformed_outcome) {
            // The observable values agree, but one side needed a different
            // approximation of the runtime. That is not proof of equivalence,
            // so the case stays inconclusive instead of becoming a match.
            verdict = CaseVerdict::Inconclusive;
            detail = Some(simulation);
        }
    }

    // Keep the summary readable for large payloads.
    cap_outcome(&mut original_outcome);
    DifferentialCase {
        profile: if index == 0 { "default".into() } else { format!("varargs-{index}") },
        varargs: varargs.iter().map(|value| value_text(value, luau)).collect(),
        original: original_outcome,
        transformed: transformed_outcome,
        verdict,
        detail,
    }
}

fn run_sandbox(module: &Module, source: &str, inputs: &RunInputs, config: &VerifyConfig) -> baka_runtime::ExecResult {
    let deadline = Instant::now() + Duration::from_millis(config.max_case_ms.max(1));
    let runtime = baka_runtime::RuntimeConfig {
        max_steps: config.max_steps,
        deadline: Some(deadline),
        // A verification run may model an empty standard input so a program
        // that probes the host still reaches a comparable result. The
        // simulation note keeps both sides labelled.
        simulate_host_io: true,
        place_id: config.place_id,
        game_id: config.game_id,
        chunk_name: Some(config.chunk_name.clone()),
        position_mode: config.position_mode,
        ..Default::default()
    };
    execute_module_with_inputs(module, source, &runtime, inputs)
}

fn summarize(r: &baka_runtime::ExecResult, luau: bool) -> CaseOutcome {
    // Addresses differ between two executions of the same program, so the raw
    // text of a printed table, function or thread cannot be compared. Every
    // identity token is replaced by the ordinal of the first time the run
    // rendered that object; a repeated object keeps its number while two
    // distinct objects stay distinct. The substitution is per run, so the
    // determinism rerun and the transformed run each build their own ordinals.
    let mut identity = IdentityText::default();
    let output = r
        .output
        .iter()
        .map(|line| identity.text(line.as_bytes()))
        .collect();
    let stdout = identity.bytes(&r.stdout);
    let error = r.error.as_ref().map(|e| {
        let normalized = normalize_error(&e.message);
        format!(
            "{:?}: {}",
            e.kind,
            String::from_utf8_lossy(&identity.bytes(normalized.as_bytes()))
        )
    });
    CaseOutcome {
        status: match r.status {
            RunStatus::Completed => "completed",
            RunStatus::Error => "error",
            RunStatus::Unsupported => "unsupported",
            RunStatus::BudgetExceeded => "budget",
            RunStatus::Timeout => "timeout",
            RunStatus::Cancelled => "cancelled",
        }
        .into(),
        returns: r.returns.iter().map(|value| value_text(value, luau)).collect(),
        output,
        stdout,
        error,
        steps: r.steps,
        simulated: r.simulated.iter().cloned().collect(),
        unsupported: r.unsupported.iter().cloned().collect(),
    }
}

/// Replaces pointer-bearing identity text with a per-run ordinal.
///
/// Two executions of the same program cannot share an address, so comparing
/// the raw characters is a guaranteed false mismatch (and used to make every
/// program that printed a table look nondeterministic). The ordinal keeps the
/// relationships the program can actually observe: the same object printed
/// twice keeps one number and two distinct objects keep different numbers.
/// Addresses themselves are arbitrary, so a swapped pair is observationally
/// equivalent up to renaming and is accepted like the reference would be.
#[derive(Default)]
struct IdentityText {
    ordinals: BTreeMap<Vec<u8>, usize>,
}

impl IdentityText {
    fn bytes(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                let mut name_end = i + 1;
                while name_end < bytes.len()
                    && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_')
                {
                    name_end += 1;
                }
                // The sandbox spells an identity as `<type>: 0x<address>`,
                // where the type is the value's type name or its `__name`.
                if bytes[name_end..].starts_with(b": 0x") {
                    let digits = name_end + 4;
                    let mut end = digits;
                    while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    let width = end - digits;
                    // A pointer is at least eight hex digits wide and never
                    // wider than sixty-four bits; a shorter or longer run is a
                    // plain number the program printed, not an address.
                    if (8..=16).contains(&width) {
                        let next = self.ordinals.len() + 1;
                        let ordinal = *self
                            .ordinals
                            .entry(bytes[start..end].to_vec())
                            .or_insert(next);
                        out.extend_from_slice(&bytes[start..digits]);
                        out.extend_from_slice(format!("{ordinal:08x}").as_bytes());
                        i = end;
                        continue;
                    }
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        out
    }

    fn text(&mut self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(&self.bytes(bytes)).into_owned()
    }
}

fn inconclusive(o: &CaseOutcome) -> bool {
    matches!(o.status.as_str(), "unsupported" | "budget" | "timeout" | "cancelled")
}

fn outcome_key(o: &CaseOutcome) -> String {
    format!(
        "{}|{:?}|{:?}|{:?}|{:?}",
        o.status, o.returns, o.stdout, o.output, o.error
    )
}

fn simulation_difference(a: &CaseOutcome, b: &CaseOutcome) -> Option<String> {
    if a.simulated == b.simulated && a.unsupported == b.unsupported {
        return None;
    }
    Some(format!(
        "The runs relied on different sandbox approximations (original: {} simulated, {} unsupported; output: {} simulated, {} unsupported).",
        a.simulated.len(),
        a.unsupported.len(),
        b.simulated.len(),
        b.unsupported.len()
    ))
}

fn first_outcome_difference(a: &CaseOutcome, b: &CaseOutcome) -> String {
    if a.status != b.status {
        return format!("status differs: {} vs {}", a.status, b.status);
    }
    if a.returns != b.returns {
        return format!("returns differ: {:?} vs {:?}", a.returns, b.returns);
    }
    if a.stdout != b.stdout {
        return "printed output differs".into();
    }
    if a.error != b.error {
        return "error differs".into();
    }
    "unclassified difference".into()
}

fn cap_outcome(o: &mut CaseOutcome) {
    for s in o.returns.iter_mut().chain(o.output.iter_mut()) {
        if s.len() > 4096 {
            let tail = format!("... ({} bytes)", s.len());
            s.truncate(4096);
            s.push_str(&tail);
        }
    }
}

/// Serialize the exact stdout bytes as lossy UTF-8 for the human-readable
/// report. The proof comparison uses the bytes themselves.
fn serialize_stdout<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&String::from_utf8_lossy(bytes))
}

fn value_text(v: &Value, luau: bool) -> String {
    render_value(v, 0, &mut Vec::new(), luau)
}

/// Render a value so two runs can be compared by content, not identity.
///
/// Tables used to print as the bare word `table`, which hid every content
/// change: a prefix that replayed `{1,2,3}` with a missing element still
/// "matched". The renderer walks the array and hash parts, includes the length
/// border, and renders a metatable's own contents so replacing one literal
/// metamethod field is visible. Keys and values that carry identity (a table,
/// function or userdata key cannot be equal across two runs) keep a coarse form
/// instead of reporting a guaranteed false mismatch.
fn render_value(v: &Value, depth: u32, seen: &mut Vec<usize>, luau: bool) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => format!("bool:{b}"),
        // One number type in Luau: the same arithmetic value must render
        // identically whether an internal operation produced an integer or a
        // float representation.
        Value::Int(i) => {
            if luau {
                format!("num:{:016x}", (*i as f64).to_bits())
            } else {
                format!("int:{i}")
            }
        }
        Value::Num(n) => format!("num:{:016x}", n.to_bits()),
        Value::Str(s) => format!("str:{}", string_text(s)),
        Value::Table(t) => render_table(t, depth, seen, luau),
        Value::Function(_) | Value::Native(_) | Value::Builtin(_) => "function".into(),
        Value::UserData(u) => render_userdata(u),
        Value::Buffer(b) => render_buffer(b),
        Value::Thread(_) => "thread".into(),
    }
}

/// Stable, dependency-free fingerprint for byte content. The comparison needs
/// equality, not cryptographic strength; FNV-1a spreads a one-byte difference
/// into a different value.
fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A buffer is mutable byte storage whose contents are observable through
/// `buffer.read*`, so its length and every byte take part in the comparison
/// instead of the bare word `buffer`.
fn render_buffer(buffer: &std::rc::Rc<std::cell::RefCell<Vec<u8>>>) -> String {
    let bytes = buffer.borrow();
    format!("buffer:{}b:{:016x}", bytes.len(), content_hash(bytes.as_slice()))
}

/// Userdata is compared by content when its kind is deterministic. A handle
/// that carries identity (an Instance, a signal, a connection, an opaque field
/// bag, an upvalue address) cannot be equal across two runs, so it keeps the
/// coarse type name instead of reporting a guaranteed false mismatch.
fn render_userdata(u: &baka_runtime::UserData) -> String {
    use baka_runtime::UserDataKind;
    match &u.kind {
        UserDataKind::Instance(_)
        | UserDataKind::Signal(_)
        | UserDataKind::Connection { .. }
        | UserDataKind::Opaque { .. }
        | UserDataKind::Upvalue(_) => format!("userdata:{}", u.type_name()),
        other => format!("userdata:{:?}", other),
    }
}

fn string_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(shown) if shown.len() <= 2048 => format!("{shown:?}"),
        Ok(shown) => {
            // Show whole characters: slicing bytes at 2048 can split a
            // multi-byte character and panic. The hash covers the whole string,
            // so a same-length tail difference is still visible.
            let head: String = shown.chars().take(1024).collect();
            format!(
                "{head:?}... ({} bytes, {:016x})",
                bytes.len(),
                content_hash(bytes)
            )
        }
        Err(_) => {
            let head: Vec<String> = bytes.iter().take(256).map(|b| format!("{b:02x}")).collect();
            format!(
                "x{}... ({} bytes, {:016x})",
                head.join(""),
                bytes.len(),
                content_hash(bytes)
            )
        }
    }
}

fn render_table(table: &baka_runtime::TableRef, depth: u32, seen: &mut Vec<usize>, luau: bool) -> String {
    let pointer = std::rc::Rc::as_ptr(table) as usize;
    if seen.contains(&pointer) {
        return "table:<cycle>".into();
    }
    if depth >= 4 {
        return "table:<deep>".into();
    }
    let table = table.borrow();
    // Identity keys cannot be compared across runs; keep the old coarse form
    // instead of reporting a guaranteed false mismatch.
    if table.hash.keys().any(|k| matches!(k, baka_runtime::LuaKey::Ref(_, _))) {
        return "table".into();
    }
    seen.push(pointer);
    let length = table.length();
    let mut parts: Vec<String> = Vec::new();
    for (index, item) in table.array.iter().enumerate().take(64) {
        parts.push(format!("{}:{}", index + 1, render_value(item, depth + 1, seen, luau)));
    }
    for (key, value) in table.hash.iter().take(64) {
        if value.is_nil() {
            continue;
        }
        parts.push(format!(
            "{}:{}",
            render_value(&key.to_value(), depth + 1, seen, luau),
            render_value(value, depth + 1, seen, luau)
        ));
    }
    if table.array.len() > 64 || table.hash.len() > 64 {
        parts.push("...".into());
    }
    // A table's metatable is observable through getmetatable, __index and
    // every metamethod lookup. Rendering only its presence accepted an output
    // whose literal __index prototype held a different value, so walk it as a
    // nested table as well. A cycle back to the table renders as a cycle
    // marker because the outer pointer is already in `seen`; a function field
    // stays the coarse `function` text, since two closures cannot be compared
    // by identity across runs.
    let metatable = table
        .metatable
        .as_ref()
        .map(|meta| render_table(meta, depth + 1, seen, luau));
    seen.pop();
    format!(
        "table#{length}{}{}{}{{{}}}",
        if metatable.is_some() { "mt" } else { "" },
        if table.readonly { "ro" } else { "" },
        metatable
            .map(|meta| format!("<{meta}>"))
            .unwrap_or_default(),
        parts.join(",")
    )
}

fn normalize_error(message: &str) -> String {
    // Source positions legitimately change; never compare them.
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(pos) = rest.find(" at line ") {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let tail = &rest[" at line ".len()..];
        let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.lines() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.trim_end().to_string()
}

fn first_difference(a: &str, b: &str) -> String {
    let al: Vec<&str> = a.lines().collect();
    let bl: Vec<&str> = b.lines().collect();
    for i in 0..al.len().max(bl.len()) {
        let x = al.get(i).copied().unwrap_or("");
        let y = bl.get(i).copied().unwrap_or("");
        if x != y {
            return format!("line {}: reprint {:?} vs emitted {:?}", i + 1, x, y);
        }
    }
    "unknown difference".into()
}

/// Deterministic input profiles. The default run is always first. Additional
/// profiles are only meaningful when the chunk accepts varargs.
fn profiles(module: &Module) -> Vec<Vec<Value>> {
    let mut out = vec![Vec::new()];
    let main = &module.functions[module.main as usize];
    if main.vararg {
        out.push(vec![Value::from_str("ba")]);
        out.push(vec![Value::Int(1)]);
        out.push(vec![Value::from_str("payload"), Value::Int(2)]);
        out.push(vec![Value::Bool(true), Value::Nil]);
        out.push(vec![Value::Num(1.5), Value::from_str("x")]);
    }
    out
}

/// Compact count of statements and expressions, used by callers that want a
/// quick structural summary without running the program.
pub fn structural_counts(module: &Module) -> (u64, u64) {
    fn count_expr(e: &Expr, out: &mut (u64, u64)) {
        out.1 += 1;
        match e {
            Expr::Call { func, args } => {
                count_expr(func, out);
                for a in args {
                    count_expr(a, out);
                }
            }
            Expr::MethodCall { obj, args, .. } => {
                count_expr(obj, out);
                for a in args {
                    count_expr(a, out);
                }
            }
            Expr::Index(a, b) => {
                count_expr(a, out);
                count_expr(b, out);
            }
            Expr::Binary { lhs, rhs, .. } => {
                count_expr(lhs, out);
                count_expr(rhs, out);
            }
            Expr::Unary { operand, .. } => count_expr(operand, out),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => count_expr(inner, out),
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        baka_ir::TableEntry::Value(x) => count_expr(x, out),
                        baka_ir::TableEntry::Named { value, .. } => count_expr(value, out),
                        baka_ir::TableEntry::Indexed { key, value } => {
                            count_expr(key, out);
                            count_expr(value, out);
                        }
                    }
                }
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                count_expr(cond, out);
                count_expr(then_body, out);
                count_expr(else_body, out);
            }
            Expr::Interp(parts) => {
                for part in parts {
                    if let baka_ir::InterpPartIr::Expr(x) = part {
                        count_expr(x, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn count_block(b: &Block, out: &mut (u64, u64)) {
        for st in &b.stmts {
            out.0 += 1;
            match &st.kind {
                baka_ir::StmtKind::Local { values, .. } => {
                    for e in values {
                        count_expr(e, out);
                    }
                }
                baka_ir::StmtKind::Assign { targets, values } => {
                    for e in values {
                        count_expr(e, out);
                    }
                    for t in targets {
                        if let baka_ir::Place::Index { obj, key } = t {
                            count_expr(obj, out);
                            count_expr(key, out);
                        }
                    }
                }
                baka_ir::StmtKind::Expr(e) => count_expr(e, out),
                baka_ir::StmtKind::Do(b) => count_block(b, out),
                baka_ir::StmtKind::If { branches, else_block } => {
                    for (c, b) in branches {
                        count_expr(c, out);
                        count_block(b, out);
                    }
                    if let Some(b) = else_block {
                        count_block(b, out);
                    }
                }
                baka_ir::StmtKind::While { cond, body } => {
                    count_expr(cond, out);
                    count_block(body, out);
                }
                baka_ir::StmtKind::Repeat { body, cond } => {
                    count_block(body, out);
                    count_expr(cond, out);
                }
                baka_ir::StmtKind::NumericFor { start, limit, step, body, .. } => {
                    count_expr(start, out);
                    count_expr(limit, out);
                    if let Some(s) = step {
                        count_expr(s, out);
                    }
                    count_block(body, out);
                }
                baka_ir::StmtKind::GenericFor { exprs, body, .. } => {
                    for e in exprs {
                        count_expr(e, out);
                    }
                    count_block(body, out);
                }
                baka_ir::StmtKind::Return { values } => {
                    for e in values {
                        count_expr(e, out);
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = (0, 0);
    for f in &module.functions {
        count_block(&f.body, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use baka_runtime::{UserData, UserDataKind};

    #[test]
    fn buffer_content_is_compared() {
        let render = |bytes: Vec<u8>| value_text(&Value::buffer(bytes), false);
        assert_eq!(render(vec![1, 2, 3]), render(vec![1, 2, 3]));
        assert_ne!(render(vec![1, 2, 3]), render(vec![1, 2, 4]));
        assert_ne!(render(vec![1, 2, 3]), render(vec![1, 2, 3, 0]));
    }

    #[test]
    fn deterministic_userdata_content_is_compared() {
        let render = |kind| value_text(&UserData::new(kind), false);
        assert_eq!(
            render(UserDataKind::Vector3(1.0, 2.0, 3.0)),
            render(UserDataKind::Vector3(1.0, 2.0, 3.0))
        );
        assert_ne!(
            render(UserDataKind::Vector3(1.0, 2.0, 3.0)),
            render(UserDataKind::Vector3(1.0, 2.0, 4.0))
        );
    }

    #[test]
    fn identity_userdata_keeps_the_coarse_form() {
        let a = UserData::new(UserDataKind::Upvalue(1));
        let b = UserData::new(UserDataKind::Upvalue(2));
        assert_eq!(value_text(&a, false), value_text(&b, false));
    }

    #[test]
    fn a_long_string_preview_stops_on_a_character_boundary() {
        // 2048 is the middle of a two-byte character here; slicing bytes at
        // that offset used to panic.
        let mut bytes = vec![b'a'];
        bytes.extend_from_slice("ä".repeat(2000).as_bytes());
        let text = value_text(&Value::str(bytes), false);
        assert!(text.contains("4001 bytes"), "{text}");
    }

    #[test]
    fn a_long_string_tail_difference_is_visible() {
        let first = b"x".repeat(3000);
        let mut second = first.clone();
        second[2999] = b'y';
        let a = value_text(&Value::str(first), false);
        let b = value_text(&Value::str(second), false);
        assert_ne!(a, b);
    }

    #[test]
    fn verification_pins_root_error_lines_but_keeps_loaded_ones() {
        // A rewrite may move the call that raised in the root chunk. Both sides
        // run under the same name, and the line is canonicalised, so the
        // program-visible text still compares.
        let source = "local ok, e = pcall(function() error('boom') end)\nreturn e";
        let chunk = parse(source).expect("parse");
        let module = lower_chunk_as(&chunk, chunk.language).expect("lower");
        let inputs = RunInputs { varargs: Vec::new(), globals: Vec::new() };

        let real = VerifyConfig {
            position_mode: baka_runtime::PositionMode::Reference,
            ..VerifyConfig::default()
        };
        let case = summarize(&run_sandbox(&module, source, &inputs, &real), false);
        assert_eq!(
            case.returns,
            vec![value_text(&Value::str("(verify):1: boom"), false)]
        );

        let canonical = summarize(
            &run_sandbox(&module, source, &inputs, &VerifyConfig::default()),
            false,
        );
        assert_eq!(
            canonical.returns,
            vec![value_text(&Value::str("(verify):0: boom"), false)]
        );

        // A chunk built by `load` is not rewritten, so its line stays real
        // even when the root chunk is canonicalised.
        let loaded = "local f = load(\"error('inner')\", '@in.lua')\nlocal _, e = pcall(f)\nreturn e";
        let chunk = parse(loaded).expect("parse");
        let module = lower_chunk_as(&chunk, chunk.language).expect("lower");
        let case = summarize(
            &run_sandbox(&module, loaded, &inputs, &VerifyConfig::default()),
            false,
        );
        assert_eq!(
            case.returns,
            vec![value_text(&Value::str("in.lua:1: inner"), false)]
        );
    }
}
