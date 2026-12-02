//! Naming suggestions for locals whose spelling carries no meaning.
//!
//! Precondition for any rename: the local is a real, non-synthetic local of
//! the lowered module, it is not `_ENV`, and its current spelling is either
//! considered obfuscated by the printer's own rule or is the printer's generic
//! fallback (`value`, `arg` or `temp`, with a numeric suffix). An explicit
//! rename action may therefore improve the fallback of a reconstructed local;
//! nothing is renamed implicitly. A suggestion is accepted only when it is a
//! valid identifier that is not a keyword, not a global of the module, not
//! already the spelling of a different local, and not already used by another
//! suggestion. The printer additionally sanitises hints and resolves scope
//! collisions, so a rejected or poor suggestion can never change program
//! behaviour.

mod evidence;
#[cfg(feature = "slm")]
pub mod slm;
pub mod prompt;

use std::collections::{BTreeMap, BTreeSet};

use baka_ir::{Module, VarId};

pub use evidence::{collect_evidence, Evidence, MAX_EVIDENCE};
pub use prompt::{clean_name, conversation, describe, EXAMPLES, SYSTEM};

/// Options for the naming step.
#[derive(Clone, Debug, Default)]
pub struct RenameOptions {
    /// Path to a GGUF model. Overrides a model embedded in the binary.
    pub model: Option<std::path::PathBuf>,
    /// Device preference: `auto`, `cpu` or `gpu`.
    pub device: String,
    /// CPU threads for the CPU path.
    pub threads: Option<usize>,
    /// Turn naming off even when the binary embeds a model.
    pub disabled: bool,
}

impl RenameOptions {
    /// True when naming should run: a model was requested, or the binary
    /// embeds one, and naming was not explicitly disabled.
    pub fn enabled(&self) -> bool {
        !self.disabled && (self.model.is_some() || cfg!(feature = "embedded-model"))
    }
}

/// Serializable outcome of the naming step.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct RenameSummary {
    /// Namer that was used.
    pub namer: String,
    /// Accepted suggestions. Duplicate source spellings stay separate entries.
    pub renamed: Vec<RenameHint>,
    /// Spellings offered without a usable suggestion.
    pub skipped: usize,
    /// Device the model ran on, when a model was used.
    pub device: Option<String>,
    /// Why no model was used, when one was requested but unavailable.
    pub unavailable: Option<String>,
}

/// One accepted naming suggestion.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RenameHint {
    /// Spelling in the lowered module.
    pub from: String,
    /// Spelling the printer will use.
    pub to: String,
}

impl RenameSummary {
    pub fn detail(&self) -> String {
        match &self.unavailable {
            Some(w) => format!("unavailable ({w})"),
            None => format!("{} renamed, {} kept", self.renamed.len(), self.skipped),
        }
    }
}

/// Build the configured namer, run the naming pass and return its summary.
///
/// The model is loaded here and dropped before this returns; only the accepted
/// spellings survive as printer hints.
pub fn run(options: &RenameOptions, module: &mut Module) -> RenameSummary {
    let mut summary = RenameSummary {
        namer: "deterministic".to_string(),
        ..Default::default()
    };
    if !options.enabled() {
        return summary;
    }
    #[cfg(feature = "slm")]
    {
        let model = match options.model.clone() {
            Some(path) => path,
            #[cfg(feature = "embedded-model")]
            None => match slm::embedded_model_path() {
                Ok(path) => path,
                Err(error) => {
                    summary.unavailable = Some(error);
                    return summary;
                }
            },
            #[cfg(not(feature = "embedded-model"))]
            None => std::path::PathBuf::new(),
        };
        let cfg = slm::SlmConfig {
            model,
            device: slm::Device::parse(&options.device).unwrap_or_default(),
            threads: options
                .threads
                .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)),
        };
        match slm::SlmNamer::load(&cfg) {
            Ok(mut namer) => {
                summary.namer = "local model".to_string();
                summary.device = Some(namer.device().to_string());
                let report = rename(module, &mut namer);
                fill(&mut summary, module, &report);
            }
            Err(e) => summary.unavailable = Some(e),
        }
        summary
    }
    #[cfg(not(feature = "slm"))]
    {
        let _ = module;
        summary.unavailable = Some(
            "model naming requested but this build was compiled without the slm feature".to_string(),
        );
        summary
    }
}

#[cfg(feature = "slm")]
fn fill(summary: &mut RenameSummary, module: &Module, report: &RenameReport) {
    for (id, new) in &report.renamed {
        summary.renamed.push(RenameHint {
            from: module.var(*id).name.clone(),
            to: new.clone(),
        });
    }
    summary.skipped = report.skipped.len();
}

/// Result of one renaming pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameReport {
    /// VarIds that received a hint, with the chosen name.
    pub renamed: BTreeMap<VarId, String>,
    /// VarIds offered to the namer that received no usable suggestion.
    pub skipped: Vec<VarId>,
}

/// Something that proposes a name for a local from evidence.
pub trait Namer {
    /// Return a snake_case identifier or `None` to keep the current name.
    fn suggest(&mut self, evidence: &Evidence) -> Option<String>;

    /// Human-readable description for the report.
    fn describe(&self) -> &'static str;

    /// Model identifier or path, when the namer runs a model.
    fn model(&self) -> Option<String> {
        None
    }

    /// Device the model ran on, when the namer loads one.
    fn device(&self) -> Option<String> {
        None
    }

    /// Last transport or backend error, when the namer could not answer.
    fn error(&self) -> Option<String> {
        None
    }
}

/// The default: no model, no suggestions, nothing changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeterministicNamer;

impl Namer for DeterministicNamer {
    fn suggest(&mut self, _evidence: &Evidence) -> Option<String> {
        None
    }
    fn describe(&self) -> &'static str {
        "deterministic (no model)"
    }
}

/// Luau keywords a local may not take.
pub const KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while", "continue",
    "export", "type", "self",
];

/// The printer's rule for a spelling that carries no meaning.
///
/// Delegates to the code generator so the renaming offer and the printed
/// fallback can never drift apart.
pub fn is_obfuscated(name: &str) -> bool {
    baka_codegen::is_obfuscated_name(name)
}

/// Validate a suggestion against the module and the names taken so far.
pub fn valid_name(module: &Module, taken: &BTreeSet<String>, old: &str, new: &str) -> bool {
    if new == old || new.is_empty() || new.len() > 48 {
        return false;
    }
    let mut chars = new.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !(first_ok && rest_ok) || KEYWORDS.contains(&new) {
        return false;
    }
    if module.globals.contains_key(new) || taken.contains(new) {
        return false;
    }
    if baka_codegen::BUILTINS.contains(&new) {
        return false;
    }
    true
}

/// The printer's generic fallback spellings. A explicit rename action may also
/// offer these: after reconstruction an obfuscated local is already printed as
/// `value` or `arg`, and the user asking for readable names should be able to
/// improve that fallback. They are never renamed implicitly.
pub fn is_fallback_name(name: &str) -> bool {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
    matches!(stem, "arg" | "value" | "temp")
}

/// Offer every obfuscated local to `namer` and record accepted hints.
pub fn rename(module: &mut Module, namer: &mut dyn Namer) -> RenameReport {
    let mut report = RenameReport::default();
    let evidence = collect_evidence(module);
    let mut taken: BTreeSet<String> = module.vars.iter().map(|v| v.name.clone()).collect();
    taken.extend(module.globals.keys().cloned());
    for (&id, ev) in &evidence {
        let var = module.var(id);
        if var.synthetic
            || var.name == "_ENV"
            || (!is_obfuscated(&var.name) && !is_fallback_name(&var.name))
        {
            continue;
        }
        let Some(suggestion) = namer.suggest(ev) else {
            report.skipped.push(id);
            continue;
        };
        let suggestion = suggestion.trim().to_string();
        if !valid_name(module, &taken, &var.name, &suggestion) {
            report.skipped.push(id);
            continue;
        }
        taken.insert(suggestion.clone());
        module.var_mut(id).hint = Some(suggestion.clone());
        report.renamed.insert(id, suggestion);
    }
    report
}

/// Render evidence as the lines a namer sees.
pub fn evidence_lines(e: &Evidence) -> Vec<String> {
    let mut lines = Vec::new();
    for s in &e.initialised_from {
        lines.push(format!("local ? = {s}"));
    }
    for s in &e.assigned_from {
        lines.push(format!("? = {s}"));
    }
    if let Some(f) = e.function {
        lines.push(format!("local function ? (function #{f})"));
    }
    for c in &e.calls {
        lines.push(format!("?{c}"));
    }
    for m in &e.method_calls {
        lines.push(format!("?{m}(...)"));
    }
    for r in &e.member_reads {
        lines.push(format!("?{r}"));
    }
    for s in &e.read_sites {
        lines.push(s.clone());
    }
    if e.is_loop_var {
        lines.push("loop variable".to_string());
    }
    if e.is_param {
        lines.push("parameter".to_string());
    }
    if e.is_closure_capture {
        lines.push("captured by a closure".to_string());
    }
    lines
}
