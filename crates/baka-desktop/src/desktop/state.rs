//! Application state: the editor, the engine options, the last results and the
//! modal that is open.
//!
//! Every value the view reads lives here. Background engine runs never touch
//! it directly: they finish through `AppHandle::update`, which applies their
//! result on the UI thread only when no newer run has started in between.

use std::time::Instant;

use baka_codegen::{Dialect, OutputMode};
use baka_core::{
    AnalysisOutcome, CancelToken, DeobfuscateReport, EngineOptions, RenameOutcome, SandboxReport,
};
use baka_runtime::TraceLevel;
use baka_update::UpdateStatus;
use baka_verify::VerificationReport;
use rune::{AppHandle, Span, TextEdit};
use serde::{Deserialize, Serialize};

/// Which output tab is visible.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Code,
    Diff,
    Diagnostics,
    Analysis,
    Verify,
    Rename,
    Runtime,
}

impl Tab {
    pub fn from_name(name: &str) -> Tab {
        match name {
            "Diff" => Tab::Diff,
            "Diagnostics" => Tab::Diagnostics,
            "Analysis" => Tab::Analysis,
            "Verification" => Tab::Verify,
            "Renamer" => Tab::Rename,
            "Runtime" => Tab::Runtime,
            _ => Tab::Code,
        }
    }

    pub fn all() -> [Tab; 7] {
        [
            Tab::Code,
            Tab::Diff,
            Tab::Diagnostics,
            Tab::Analysis,
            Tab::Verify,
            Tab::Rename,
            Tab::Runtime,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Code => "Result",
            Tab::Diff => "Diff",
            Tab::Diagnostics => "Diagnostics",
            Tab::Analysis => "Analysis",
            Tab::Verify => "Verify",
            Tab::Rename => "Renamer",
            Tab::Runtime => "Runtime",
        }
    }
}

/// Settings sections.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Ai,
    About,
}

impl SettingsTab {
    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Ai => "AI",
            SettingsTab::About => "About",
        }
    }
}

/// The modal that is open, if any.
#[derive(Clone, PartialEq, Eq)]
pub enum Dialog {
    None,
    Settings(SettingsTab),
    Url,
    Share,
    Report,
    Capabilities,
}

/// Output style.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Mode {
    Clean,
    Faithful,
    Aggressive,
    Analysis,
}

impl Mode {
    fn output(self) -> OutputMode {
        match self {
            Mode::Clean => OutputMode::Clean,
            Mode::Faithful => OutputMode::Faithful,
            Mode::Aggressive => OutputMode::Aggressive,
            Mode::Analysis => OutputMode::Analysis,
        }
    }
}

/// Output dialect.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum DialectSel {
    Match,
    Lua,
    Luau,
}

impl DialectSel {
    fn dialect(self) -> Dialect {
        match self {
            DialectSel::Match => Dialect::MatchInput,
            DialectSel::Lua => Dialect::Lua,
            DialectSel::Luau => Dialect::Luau,
        }
    }
}

/// Trace detail for the explicit environment log.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum TraceSel {
    Summary,
    Full,
}

impl TraceSel {
    pub fn level(self) -> TraceLevel {
        match self {
            TraceSel::Summary => TraceLevel::Summary,
            TraceSel::Full => TraceLevel::Full,
        }
    }
}

/// Naming provider for the explicit renamer.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum AiProvider {
    Embedded,
    Gguf,
}

/// Which kind of run produced the last report.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    Reconstruct,
    Analyze,
}

/// Engine options as the settings dialog edits them.
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Options {
    pub mode: Mode,
    pub dialect: DialectSel,
    pub verify: bool,
    pub differential: bool,
    pub analysis: bool,
    pub evaluate_calls: bool,
    pub closed_region: bool,
    pub inline: bool,
    pub handler_summary: bool,
    pub unroll: bool,
    pub whole_program: bool,
    pub blank_lines: bool,
    pub emit_types: bool,
    pub dynamic: bool,
    pub dynamic_depth: u32,
    pub place_id: i64,
    pub game_id: i64,
    pub fallback_on_mismatch: bool,
    pub indent: u32,
    pub max_rounds: u32,
    pub compare_profiles: u32,
    pub max_steps: u64,
    pub verify_case_ms: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Clean,
            dialect: DialectSel::Match,
            verify: true,
            differential: true,
            analysis: true,
            evaluate_calls: true,
            closed_region: true,
            inline: true,
            handler_summary: true,
            unroll: true,
            whole_program: true,
            blank_lines: true,
            emit_types: true,
            dynamic: true,
            dynamic_depth: 0,
            place_id: 0,
            game_id: 0,
            fallback_on_mismatch: true,
            indent: 2,
            max_rounds: 16,
            compare_profiles: 5,
            max_steps: 5_000_000,
            verify_case_ms: 4_000,
        }
    }
}

impl Options {
    /// Translate the workspace options into engine options.
    pub fn engine(&self) -> EngineOptions {
        let mut options = EngineOptions::default();
        options.output_mode = self.mode.output();
        options.dialect = self.dialect.dialect();
        options.indent = self.indent.clamp(1, 8) as usize;
        options.blank_lines = self.blank_lines;
        options.emit_types = self.emit_types;
        options.verify = self.verify;
        options.differential = self.verify && self.differential;
        options.compare_profiles = self.compare_profiles.clamp(1, 16) as usize;
        options.max_steps = self.max_steps.clamp(1_000, 500_000_000);
        options.verify_case_ms = self.verify_case_ms.clamp(100, 60_000);
        options.fallback_on_mismatch = self.fallback_on_mismatch;
        options.analysis = self.analysis;
        options.dynamic = self.dynamic;
        options.dynamic_depth = self.dynamic_depth.min(baka_core::MAX_DYNAMIC_RECOVERY_DEPTH);
        options.place_id = self.place_id.max(0);
        options.game_id = self.game_id.max(0);
        options.transform.max_rounds = self.max_rounds.clamp(1, 64);
        options.transform.evaluate_calls = self.evaluate_calls;
        options.transform.closed_region = self.closed_region;
        options.transform.inlining = self.inline;
        options.transform.handler_summary = self.handler_summary;
        options.transform.unroll = self.unroll;
        options.transform.whole_program = self.whole_program;
        options
    }

    /// Options for the explicit traced run.
    pub fn trace_engine(&self, level: TraceSel, cap: usize) -> EngineOptions {
        let mut options = self.engine();
        options.trace = level.level();
        options.trace_cap = cap.clamp(64, 2_000_000);
        options.analysis = false;
        options
    }
}

/// A persisted identity rendered for its text field. Zero is shown as an
/// empty field so the default reads as "not set".
fn identity_text(value: i64) -> String {
    if value == 0 {
        String::new()
    } else {
        value.to_string()
    }
}

/// Parse an identity field. An empty field means zero; an unparseable field
/// keeps the previously stored value instead of silently changing the run.
fn identity_value(text: &str, current: i64) -> i64 {
    let text = text.trim();
    if text.is_empty() {
        0
    } else {
        text.parse::<i64>().map(|value| value.max(0)).unwrap_or(current)
    }
}

/// Progress of the running engine request.
#[derive(Clone)]
pub struct ProgressView {
    pub fraction: f32,
    pub stage: String,
    pub detail: String,
}

/// A transient message in the corner.
#[derive(Clone)]
pub struct Toast {
    pub message: String,
    pub error: bool,
}

/// Status bar tone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Idle,
    Live,
    Ok,
    Warn,
}

/// One row of the line diff.
#[derive(Clone)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Same,
    Add,
    Del,
}

/// Split text into lines, dropping the trailing empty line.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// Longest-common-subsequence line diff, bounded like the workspace's.
pub fn diff_rows(before: &str, after: &str) -> (Vec<DiffLine>, usize, usize, bool) {
    let a = split_lines(before);
    let b = split_lines(after);
    let n = a.len();
    let m = b.len();
    if n.saturating_mul(m) > 1_200_000 {
        return (Vec::new(), 0, 0, true);
    }
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut rows = Vec::new();
    let mut added = 0;
    let mut removed = 0;
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            rows.push(DiffLine {
                kind: DiffKind::Same,
                old: Some(i + 1),
                new: Some(j + 1),
                text: a[i].to_string(),
            });
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            rows.push(DiffLine {
                kind: DiffKind::Del,
                old: Some(i + 1),
                new: None,
                text: a[i].to_string(),
            });
            removed += 1;
            i += 1;
        } else {
            rows.push(DiffLine {
                kind: DiffKind::Add,
                old: None,
                new: Some(j + 1),
                text: b[j].to_string(),
            });
            added += 1;
            j += 1;
        }
    }
    while i < n {
        rows.push(DiffLine {
            kind: DiffKind::Del,
            old: Some(i + 1),
            new: None,
            text: a[i].to_string(),
        });
        removed += 1;
        i += 1;
    }
    while j < m {
        rows.push(DiffLine {
            kind: DiffKind::Add,
            old: None,
            new: Some(j + 1),
            text: b[j].to_string(),
        });
        added += 1;
        j += 1;
    }
    (rows, added, removed, false)
}

/// Everything the window shows.
pub struct State {
    // Text models.
    pub source: TextEdit,
    pub filename: TextEdit,
    pub code_edit: TextEdit,
    /// Highlighted spans of `code_edit`, computed once when a result is applied.
    pub code_spans: Vec<Span>,
    pub rename_code: TextEdit,
    /// Highlighted spans of `rename_code`, computed once when a result is applied.
    pub rename_spans: Vec<Span>,
    pub url_input: TextEdit,
    pub share_url: TextEdit,
    pub report_title: TextEdit,
    pub report_obfuscator: TextEdit,
    pub report_obf_version: TextEdit,
    pub report_notes: TextEdit,
    pub model_path: TextEdit,

    // Options and navigation.
    pub options: Options,
    pub tab: Tab,
    pub dialog: Dialog,
    pub settings_tab: SettingsTab,
    pub trace_level: TraceSel,
    pub trace_cap: u32,
    pub trace_cap_text: TextEdit,
    /// Text form of `game.PlaceId` and `game.GameId` for the environment
    /// fields. Read into the options when a run starts, so a partially typed
    /// number never changes a run that is already going.
    pub place_id_text: TextEdit,
    pub game_id_text: TextEdit,
    pub ai_provider: AiProvider,
    pub ai_device: u8,
    pub ai_threads: u32,

    /// Fraction of the workspace width given to the input pane.
    pub split: f32,

    // Running job.
    pub running: bool,
    pub cancel: Option<CancelToken>,
    pub progress: Option<ProgressView>,
    pub status: String,
    pub tone: Tone,
    pub seq: u64,
    pub handle: Option<AppHandle<State>>,

    // Startup assets.
    pub brand_ready: bool,
    pub logo: Option<rune::Pixels>,

    // Last results.
    pub report: Option<DeobfuscateReport>,
    pub report_input: String,
    pub analysis: Option<AnalysisOutcome>,
    pub verification: Option<VerificationReport>,
    pub trace: Option<SandboxReport>,
    pub rename: Option<RenameOutcome>,
    pub rename_base: String,
    pub last_kind: RunKind,

    // Diff of the current result.
    pub diff: Vec<DiffLine>,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub diff_too_large: bool,
    pub rename_diff: Vec<DiffLine>,
    pub rename_added: usize,
    pub rename_removed: usize,
    pub rename_too_large: bool,

    // Updates.
    pub update: Option<UpdateStatus>,
    pub update_line: String,
    pub update_busy: bool,

    // Toast and persistence.
    pub toast: Option<Toast>,
    pub toast_until: Option<Instant>,
    pub last_save: Instant,

    // Report dialog state.
    pub report_type_error: bool,
    pub report_dialect: usize,
    pub report_attach_input: bool,
    pub report_attach_output: bool,
    /// An issue submission is uploading its attachments.
    pub issue_busy: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            source: TextEdit::new(""),
            filename: TextEdit::new("untitled.lua"),
            code_edit: TextEdit::new(""),
            code_spans: Vec::new(),
            rename_code: TextEdit::new(""),
            rename_spans: Vec::new(),
            url_input: TextEdit::new(""),
            share_url: TextEdit::new(""),
            report_title: TextEdit::new(""),
            report_obfuscator: TextEdit::new(""),
            report_obf_version: TextEdit::new(""),
            report_notes: TextEdit::new(""),
            model_path: TextEdit::new(""),
            options: Options::default(),
            tab: Tab::Code,
            dialog: Dialog::None,
            settings_tab: SettingsTab::General,
            trace_level: TraceSel::Full,
            trace_cap: 20_000,
            trace_cap_text: TextEdit::new("20000"),
            place_id_text: TextEdit::new(""),
            game_id_text: TextEdit::new(""),
            ai_provider: AiProvider::Embedded,
            ai_device: 0,
            ai_threads: 0,
            split: 0.465,
            running: false,
            cancel: None,
            progress: None,
            status: "Ready".into(),
            tone: Tone::Idle,
            seq: 0,
            handle: None,
            brand_ready: false,
            logo: None,
            report: None,
            report_input: String::new(),
            analysis: None,
            verification: None,
            trace: None,
            rename: None,
            rename_base: String::new(),
            last_kind: RunKind::Reconstruct,
            diff: Vec::new(),
            diff_added: 0,
            diff_removed: 0,
            diff_too_large: false,
            rename_diff: Vec::new(),
            rename_added: 0,
            rename_removed: 0,
            rename_too_large: false,
            update: None,
            update_line: "Updates have not been checked yet.".into(),
            update_busy: false,
            toast: None,
            toast_until: None,
            last_save: Instant::now(),
            report_type_error: false,
            report_dialect: 0,
            report_attach_input: false,
            report_attach_output: false,
            issue_busy: false,
        }
    }
}

impl State {
    /// Load the persisted workspace, then start from the defaults when the
    /// file is missing or unreadable.
    pub fn load() -> State {
        let mut state = State::default();
        if let Some(stored) = storage::load() {
            state.source = TextEdit::new(stored.source);
            state.filename = TextEdit::new(stored.filename);
            state.options = stored.options;
            state.trace_level = stored.trace_level;
            state.trace_cap = stored.trace_cap;
            state.trace_cap_text = TextEdit::new(stored.trace_cap.to_string());
            state.place_id_text = TextEdit::new(identity_text(state.options.place_id));
            state.game_id_text = TextEdit::new(identity_text(state.options.game_id));
            state.ai_provider = stored.ai_provider;
            state.ai_device = stored.ai_device;
            state.ai_threads = stored.ai_threads;
            state.model_path = TextEdit::new(stored.model_path);
            state.split = stored.split.clamp(0.2, 0.8);
        }
        state
    }

    /// Persist the workspace. Throttled: called on every edit, written at most
    /// about once a second.
    pub fn save(&mut self, force: bool) {
        if !force && self.last_save.elapsed().as_millis() < 900 {
            return;
        }
        self.last_save = Instant::now();
        storage::save(&storage::Stored {
            source: self.source.text.clone(),
            filename: self.filename.text.clone(),
            options: self.options.clone(),
            trace_level: self.trace_level,
            trace_cap: self.trace_cap,
            ai_provider: self.ai_provider,
            ai_device: self.ai_device,
            ai_threads: self.ai_threads,
            model_path: self.model_path.text.clone(),
            split: self.split,
        });
    }

    pub fn show_tab(&mut self, tab: Tab) {
        self.tab = tab;
    }

    /// Show a transient message. The poll clears it once it expires.
    pub fn toast(&mut self, message: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            error,
        });
        self.toast_until = Some(Instant::now() + std::time::Duration::from_millis(4200));
    }

    /// Called every frame: drop an expired toast.
    pub fn poll(&mut self) -> bool {
        if let Some(until) = self.toast_until {
            if Instant::now() >= until {
                self.toast = None;
                self.toast_until = None;
                return true;
            }
        }
        false
    }

    /// Read the trace cap field into the persisted budget.
    pub fn sync_trace_cap(&mut self) {
        if let Ok(value) = self.trace_cap_text.text.trim().parse::<u32>() {
            self.trace_cap = value.clamp(64, 2_000_000);
        }
    }

    /// Read the environment identity fields into the persisted options.
    pub fn sync_identity(&mut self) {
        self.options.place_id = identity_value(&self.place_id_text.text, self.options.place_id);
        self.options.game_id = identity_value(&self.game_id_text.text, self.options.game_id);
    }

    /// Editor text as the engine sees it.
    pub fn source_text(&self) -> String {
        self.source.text.clone()
    }

    pub fn filename_text(&self) -> String {
        let name = self.filename.text.trim();
        if name.is_empty() {
            "untitled.lua".into()
        } else {
            name.to_string()
        }
    }

    /// Load a file into the editor.
    pub fn load_file(&mut self, path: &std::path::Path) {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.source.replace_text(text);
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    self.filename.replace_text(name.to_string());
                }
                self.toast(format!("Loaded {}", path.display()), false);
                self.save(true);
            }
            Err(error) => self.toast(format!("Could not read {}: {error}", path.display()), true),
        }
    }

    /// A run starts: invalidate the sequence of older runs.
    pub fn begin_run(&mut self, label: &str) -> u64 {
        self.seq += 1;
        self.running = true;
        self.progress = None;
        // Verification belongs to one output. A new run must not let its tab be
        // read against a reconstruction it did not check.
        self.verification = None;
        self.status = label.to_string();
        self.tone = Tone::Live;
        self.seq
    }

    /// The current run ended (finished, failed or was cancelled).
    pub fn end_run(&mut self) {
        self.running = false;
        self.cancel = None;
        self.progress = None;
    }

    pub fn handle(&self) -> AppHandle<State> {
        self.handle
            .clone()
            .expect("the app handle is installed at startup")
    }

    /// Stop waiting for the running request.
    pub fn stop(&mut self) {
        // Only a reconstruction carries a cancel token: the engine checks it at
        // its stage boundaries. Every other call runs to completion and its
        // result is dropped, so the status must not promise a stop it cannot do.
        let cancellable = self.cancel.is_some();
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        self.seq += 1;
        self.end_run();
        if cancellable {
            self.status =
                "Cancellation requested - the engine stops at its next stage boundary".into();
            self.toast("Cancellation requested. No partial result is shown.", false);
        } else {
            self.status =
                "Stopped waiting - this run cannot be interrupted; its result will be discarded"
                    .into();
            self.toast(
                "Stopped waiting. The running request finishes in the background and its result is discarded.",
                false,
            );
        }
        self.tone = Tone::Warn;
    }
}

/// On-disk workspace persistence.
pub mod storage {
    use super::*;

    #[derive(Serialize, Deserialize)]
    pub struct Stored {
        pub source: String,
        pub filename: String,
        pub options: Options,
        pub trace_level: TraceSel,
        pub trace_cap: u32,
        pub ai_provider: AiProvider,
        pub ai_device: u8,
        pub ai_threads: u32,
        pub model_path: String,
        #[serde(default = "default_split")]
        pub split: f32,
    }

    fn default_split() -> f32 {
        0.465
    }

    fn path() -> Option<std::path::PathBuf> {
        let base = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::temp_dir().into());
        base.map(|dir| dir.join("BAKA").join("workspace.json"))
    }

    pub fn load() -> Option<Stored> {
        let path = path()?;
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(stored: &Stored) {
        let Some(path) = path() else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(stored) {
            // A quota or a permission error must never break the UI.
            let _ = std::fs::write(path, text);
        }
    }
}
