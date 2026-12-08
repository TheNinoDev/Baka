//! Result views: what the engine returned, rendered natively.
//!
//! Every number here comes from the engine's own report types, never from a
//! second computation in the UI.

use baka_analysis::{RiskLevel, Severity};
use baka_core::{AnalysisOutcome, AnalysisReport, DeobfuscateReport, RenameOutcome, SandboxReport};
use baka_diagnostics::DiagnosticBag as CoreDiagnostics;
use baka_runtime::{TraceKind, TraceLevel};
use baka_verify::{CaseVerdict, VerificationReport, VerifyStatus};
use rune::{col, el, row, text, Align, Color, El, TextStyle};

use super::format;
use super::state::{diff_rows, DiffKind, RunKind, State, Tab, TraceSel};
use super::theme::{self, styles, Icon, Palette};

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
    }
}

fn risk_name(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::None => "none",
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}

fn verify_name(status: VerifyStatus) -> &'static str {
    match status {
        VerifyStatus::Verified => "verified",
        VerifyStatus::Unverified => "unverified",
        VerifyStatus::Mismatch => "mismatch",
        VerifyStatus::Failed => "failed",
    }
}

fn verdict_name(verdict: CaseVerdict) -> &'static str {
    match verdict {
        CaseVerdict::Match => "match",
        CaseVerdict::Mismatch => "mismatch",
        CaseVerdict::Inconclusive => "inconclusive",
        CaseVerdict::Nondeterministic => "nondeterministic",
    }
}

fn trace_name(level: TraceLevel) -> &'static str {
    match level {
        TraceLevel::Off => "off",
        TraceLevel::Summary => "summary",
        TraceLevel::Full => "full",
    }
}

fn event_name(kind: TraceKind) -> String {
    // The serde name keeps the underscore between two words, which a Debug
    // lower-case would lose ("globalread").
    match kind {
        TraceKind::GlobalRead => "global_read".into(),
        TraceKind::GlobalWrite => "global_write".into(),
        TraceKind::TableWrite => "table_write".into(),
        TraceKind::TableRead => "table_read".into(),
        _ => format!("{kind:?}").to_lowercase(),
    }
}

pub fn support_name(support: baka_core::Support) -> &'static str {
    match support {
        baka_core::Support::Supported => "supported",
        baka_core::Support::Partial => "partial",
        baka_core::Support::Detected => "detected",
        baka_core::Support::Planned => "planned",
        baka_core::Support::Unsupported => "unsupported",
    }
}

/// A tab header: what the tab shows and its one explicit action.
fn tab_header(p: &Palette, title: &str, sub: &str, action: El) -> El {
    row()
        .w_full()
        .gap(16.0)
        .items_start()
        .justify_between()
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    row()
                        .gap(9.0)
                        .items_center()
                        .child(el().w(2.5).h(13.0).radius(1.5).fill(p.red))
                        .child(text(title).font(styles::title()).color(p.ink)),
                )
                .child(
                    text(sub.to_string())
                        .font(styles::small())
                        .color(p.ink3)
                        .wrap(),
                ),
        )
        .child(action)
}

/// A centred hint inside a tab that also has a header.
fn empty_hint(p: &Palette, title: &str, hint: &str) -> El {
    col()
        .w_full()
        .padding(46.0)
        .items_center()
        .gap(10.0)
        .child(
            el().w(38.0)
                .h(38.0)
                .center()
                .radius(11.0)
                .fill(p.s2)
                .border(1.0, p.hair)
                .child(theme::icon(Icon::Info, 17.0, p.ink3)),
        )
        .child(text(title).font(styles::display()).color(p.ink2))
        .child(
            text(hint)
                .max_w(420.0)
                .align(Align::Center)
                .wrap()
                .font(styles::small())
                .color(p.ink3),
        )
}

/// One metric tile.
fn metric(p: &Palette, label: &str, value: String) -> El {
    col()
        .min_w(0.0)
        .padding(12.0)
        .gap(5.0)
        .radius(10.0)
        .border(1.0, p.hair)
        .fill(p.s2)
        .child(
            text(label.to_uppercase())
                .font(styles::micro())
                .color(p.ink3),
        )
        .child(text(value).font(styles::metric()).color(p.ink))
}

fn metrics_row(_p: &Palette, tiles: Vec<El>) -> El {
    let mut rows = Vec::new();
    let mut row_tiles = Vec::new();
    for tile in tiles {
        row_tiles.push(tile.grow(1.0).min_w(0.0));
        if row_tiles.len() == 4 {
            rows.push(
                row()
                    .w_full()
                    .gap(8.0)
                    .children(std::mem::take(&mut row_tiles)),
            );
        }
    }
    if !row_tiles.is_empty() {
        while row_tiles.len() < 4 {
            row_tiles.push(el().grow(1.0));
        }
        rows.push(row().w_full().gap(8.0).children(row_tiles));
    }
    col().w_full().gap(8.0).children(rows)
}

/// A finding row with its severity badge.
fn finding(
    p: &Palette,
    severity: &str,
    title: &str,
    detail: &str,
    meta: &str,
    evidence: Vec<String>,
) -> El {
    row()
        .w_full()
        .gap(13.0)
        .padding(11.0)
        .px(13.0)
        .items_start()
        .border(1.0, p.hair)
        .fill(p.s1)
        .radius(10.0)
        .child(theme::severity_badge(p, severity))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(title.to_string())
                        .font(TextStyle::new(13.0, 550.0))
                        .color(p.ink),
                )
                .child(
                    text(detail.to_string())
                        .wrap_anywhere()
                        .font(styles::small())
                        .color(p.ink2),
                )
                .child(
                    text(meta.to_string())
                        .font(styles::mono(10.5))
                        .color(p.ink3),
                )
                .children(if evidence.is_empty() {
                    Vec::new()
                } else {
                    vec![theme::chips(p, evidence)]
                }),
        )
}

/// The standard diagnostic list.
fn diagnostics_list(p: &Palette, bag: &CoreDiagnostics) -> El {
    col()
        .w_full()
        .gap(8.0)
        .children(bag.items.iter().map(|item| {
            let position = match (item.line, item.column) {
                (Some(line), Some(column)) => format!("line {line}, column {column}"),
                (Some(line), None) => format!("line {line}"),
                _ => item.stage.clone(),
            };
            finding(
                p,
                item.severity.as_str(),
                &item.code,
                &item.message,
                &position,
                item.notes.clone(),
            )
        }))
}

impl State {
    /// Apply a finished reconstruction.
    pub fn apply_report(&mut self, report: DeobfuscateReport) {
        self.code_edit.replace_text(report.code.clone());
        self.code_spans = super::highlight::spans(&report.code);
        let (rows, added, removed, too_large) = diff_rows(&self.report_input, &report.code);
        self.diff = rows;
        self.diff_added = added;
        self.diff_removed = removed;
        self.diff_too_large = too_large;
        self.verification = report.verification.clone();
        let status = report.status.as_str();
        self.status = match status {
            "verified" => "Reconstruction verified".into(),
            "rejected" => "Rejected - the faithful reprint is shown".into(),
            "error" => "Failed".into(),
            _ => "Reconstruction finished (unverified)".into(),
        };
        self.tone = match status {
            "verified" => super::state::Tone::Ok,
            "rejected" | "error" => super::state::Tone::Warn,
            _ => super::state::Tone::Idle,
        };
        let first = report
            .diagnostics
            .items
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_default();
        if status == "error" && !first.is_empty() {
            self.toast(first, true);
        }
        self.report = Some(report);
        self.save(true);
    }

    /// Apply a finished analysis.
    pub fn apply_analysis(&mut self, outcome: AnalysisOutcome) {
        let failed = !outcome.ok || outcome.report.as_ref().is_none_or(|r| !r.ok);
        let first = outcome
            .diagnostics
            .items
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_else(|| "the analyser could not process this input".into());
        self.analysis = Some(outcome);
        if failed {
            self.tab = Tab::Diagnostics;
            self.status = format!("Analysis failed - {first}");
            self.tone = super::state::Tone::Warn;
            self.toast(first, true);
        } else {
            self.tab = Tab::Analysis;
            self.status = "Analysis complete".into();
            self.tone = super::state::Tone::Ok;
        }
    }

    pub fn apply_verification(&mut self, result: Result<VerificationReport, CoreDiagnostics>) {
        match result {
            Ok(report) => {
                let verified = report.status == VerifyStatus::Verified;
                self.toast(
                    format!("Verification {}.", verify_name(report.status)),
                    !verified,
                );
                self.verification = Some(report);
                self.tab = Tab::Verify;
                self.status = format!(
                    "Verification {}.",
                    self.verification
                        .as_ref()
                        .map(|v| verify_name(v.status))
                        .unwrap_or("finished")
                );
                self.tone = if verified {
                    super::state::Tone::Ok
                } else {
                    super::state::Tone::Warn
                };
            }
            Err(bag) => {
                let message = bag
                    .items
                    .first()
                    .map(|d| d.message.clone())
                    .unwrap_or_else(|| "verification failed".into());
                self.status = format!("Verification failed - {message}");
                self.tone = super::state::Tone::Warn;
                self.toast(message, true);
            }
        }
    }

    pub fn apply_trace(&mut self, result: Result<SandboxReport, CoreDiagnostics>) {
        match result {
            Ok(report) => {
                // A sandbox report is also an outcome: an error, unsupported
                // operation, exceeded budget or timeout is a finished run that
                // did not complete, not a success.
                let ok = report.status == "completed" && report.error.is_none();
                self.status = if ok {
                    format!("Trace complete - {} steps", report.steps)
                } else {
                    format!("Trace {} - {} steps", report.status, report.steps)
                };
                self.tone = if ok {
                    super::state::Tone::Ok
                } else {
                    super::state::Tone::Warn
                };
                if !ok {
                    if let Some(error) = &report.error {
                        self.toast(error.clone(), true);
                    }
                }
                self.trace = Some(report);
                self.tab = Tab::Runtime;
            }
            Err(bag) => {
                let message = bag
                    .items
                    .first()
                    .map(|d| d.message.clone())
                    .unwrap_or_else(|| "the sandbox run failed".into());
                self.status = format!("Trace failed - {message}");
                self.tone = super::state::Tone::Warn;
                self.toast(message, true);
            }
        }
    }

    pub fn apply_rename(&mut self, result: Result<RenameOutcome, String>) {
        match result {
            Ok(outcome) => {
                self.rename_code.replace_text(outcome.code.clone());
                self.rename_spans = super::highlight::spans(&outcome.code);
                let (rows, added, removed, too_large) = diff_rows(&self.rename_base, &outcome.code);
                self.rename_diff = rows;
                self.rename_added = added;
                self.rename_removed = removed;
                self.rename_too_large = too_large;
                let unavailable = outcome.unavailable.clone();
                self.status = match &unavailable {
                    Some(reason) => format!("Renaming unavailable - {reason}"),
                    None => "Naming pass complete".into(),
                };
                self.tone = if unavailable.is_some() {
                    super::state::Tone::Warn
                } else {
                    super::state::Tone::Ok
                };
                if let Some(reason) = &unavailable {
                    self.toast(format!("Renaming was unavailable: {reason}"), true);
                }
                self.rename = Some(outcome);
                self.tab = Tab::Rename;
            }
            Err(error) => {
                self.status = format!("Renaming failed - {error}");
                self.tone = super::state::Tone::Warn;
                self.toast(error, true);
            }
        }
    }
}

/// The Result tab.
pub fn code_tab(s: &State, p: &Palette) -> El {
    if s.code_edit.text.is_empty() {
        return code_hero(s, p);
    }
    col().w_full().min_h(0.0).scroll_x().child(theme::code_view(
        &s.code_edit,
        s.code_spans.clone(),
        p,
    ))
}

/// The first-run state of the result pane: what to do next, with the two ways
/// to start a run. It fills the pane instead of leaving a dark void.
fn code_hero(s: &State, p: &Palette) -> El {
    let has_source = !s.source.text.is_empty();
    let (title, hint) = if s.running {
        (
            "Run in flight",
            "The result appears here as soon as the engine finishes this pass.",
        )
    } else if has_source {
        (
            "Ready to reconstruct",
            "Press Reconstruct. The engine proves every rewrite before it prints anything.",
        )
    } else {
        (
            "No reconstruction yet",
            "Open a Lua or Luau script, drop one on the window, or paste it into the input pane.",
        )
    };
    let mark = el()
        .w(56.0)
        .h(56.0)
        .center()
        .radius(15.0)
        .linear_gradient(std::f32::consts::PI, [(0.0, p.s3), (1.0, p.s1)])
        .border(1.0, p.hair2)
        .shadow(0.0, 22.0, Color::BLACK.alpha(0.5))
        .child(theme::icon(Icon::Code, 22.0, p.ink2));
    let reticle = theme::stage_reticle(p, 120.0, mark, s.running);
    let actions = if has_source {
        vec![
            theme::button_icon("hero-run", Icon::Bolt, "Reconstruct", true, p)
                .opacity(if s.running { 0.5 } else { 1.0 })
                .disabled(s.running)
                .on_press(super::engine::reconstruct),
        ]
    } else {
        vec![
            theme::ghost_icon_button("hero-open", Icon::Folder, "Open file", p)
                .on_press_tx(super::engine::open_file),
            theme::ghost_icon_button("hero-url", Icon::Globe, "Load URL", p).on_press_tx(
                |s: &mut State, tx: &mut rune::Tx| {
                    s.dialog = super::state::Dialog::Url;
                    tx.focus_when_shown("url-input", true);
                },
            ),
        ]
    };
    el().key("result-hero")
        .w_full()
        .h_full()
        .center()
        .child(theme::stage_field(p, s.running))
        .child(
            col()
                .items_center()
                .gap(9.0)
                .max_w(470.0)
                .padding(40.0)
                .child(reticle)
                .child(
                    text(title)
                        .font(styles::display_brand(23.0))
                        .color(p.ink)
                        .text_gradient(rune::Gradient::linear_deg(
                            180.0,
                            [(0.0, Color::WHITE), (0.52, p.ink), (1.0, p.ink2)],
                        ))
                        .pt(16.0),
                )
                .child(
                    text(hint)
                        .w(420.0)
                        .align(Align::Center)
                        .wrap()
                        .font(TextStyle::new(12.5, 400.0).lh(19.0))
                        .color(p.ink3),
                )
                .child(theme::pipeline(p).pt(10.0))
                .child(row().gap(6.0).pt(8.0).children(actions))
                .child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .pt(6.0)
                        .child(theme::kbd(p, "Ctrl + Enter"))
                        .child(
                            text("reconstruct")
                                .font(styles::mono(9.5))
                                .color(p.ink3),
                        )
                        .child(el().w(10.0))
                        .child(theme::kbd(p, "Ctrl + O"))
                        .child(text("open").font(styles::mono(9.5)).color(p.ink3)),
                ),
        )
}

/// The Diff tab.
pub fn diff_tab(s: &State, p: &Palette) -> El {
    if s.diff_too_large {
        return theme::empty(
            p,
            "Too large for a line diff",
            "The input and the output are too big to compare line by line.",
        );
    }
    if s.diff.is_empty() {
        return theme::empty(
            p,
            "No differences to show",
            "Reconstruct a script to compare it with the input.",
        );
    }
    let summary = row()
        .w_full()
        .padding(9.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border(1.0, p.hair)
        .fill(p.s1)
        .child(diff_stat(format!("+{} added", s.diff_added), p.ok))
        .child(diff_stat(
            format!("\u{2212}{} removed", s.diff_removed),
            p.red2,
        ))
        .child(
            text(format!(
                "{} unchanged",
                s.diff.len().saturating_sub(s.diff_added + s.diff_removed)
            ))
            .font(styles::mono(10.0))
            .color(p.ink3)
            .pl(4.0),
        );
    let mut rows = Vec::new();
    let mut index = 0;
    let lines = &s.diff;
    let cap = 4000;
    while index < lines.len() && rows.len() < cap {
        let line = &lines[index];
        if line.kind == DiffKind::Same {
            let mut end = index;
            while end < lines.len() && lines[end].kind == DiffKind::Same {
                end += 1;
            }
            let run = end - index;
            if run > 8 {
                rows.push(diff_row(p, &lines[index]));
                rows.push(diff_row(p, &lines[index + 1]));
                rows.push(gap_row(p, run - 4));
                rows.push(diff_row(p, &lines[end - 2]));
                rows.push(diff_row(p, &lines[end - 1]));
            } else {
                for line in &lines[index..end] {
                    rows.push(diff_row(p, line));
                }
            }
            index = end;
            continue;
        }
        rows.push(diff_row(p, line));
        index += 1;
    }
    if index < lines.len() {
        rows.push(
            text(format!("... {} more rows", lines.len() - index))
                .font(styles::small())
                .color(p.ink3)
                .padding(10.0),
        );
    }
    col().w_full().gap(0.0).child(summary).children(rows)
}

fn diff_stat(label: String, color: Color) -> El {
    el().h(22.0)
        .px(8.0)
        .center()
        .radius(5.0)
        .border(1.0, color.alpha(0.22))
        .fill(color.alpha(0.08))
        .child(text(label).font(styles::mono(10.0)).color(color))
}

fn diff_row(p: &Palette, line: &super::state::DiffLine) -> El {
    let (fill, sign, sign_color) = match line.kind {
        DiffKind::Same => (rune::Color::TRANSPARENT, " ", p.ink3),
        DiffKind::Add => (p.ok.alpha(0.07), "+", p.ok),
        DiffKind::Del => (p.red.alpha(0.09), "-", p.red2),
    };
    row()
        .w_full()
        .items_start()
        .fill(fill)
        .border_sides(
            [0.0, 0.0, 0.0, 3.0],
            if line.kind == DiffKind::Same {
                rune::Color::TRANSPARENT
            } else {
                sign_color
            },
        )
        .child(number_cell(p, line.old))
        .child(number_cell(p, line.new))
        .child(
            text(sign)
                .w(20.0)
                .font(styles::mono(11.5))
                .color(sign_color),
        )
        .child(
            text(if line.text.is_empty() {
                " ".to_string()
            } else {
                line.text.clone()
            })
            .grow(1.0)
            .min_w(0.0)
            .wrap_anywhere()
            .font(styles::mono(12.5))
            .color(if line.kind == DiffKind::Same {
                p.ink2
            } else {
                p.ink
            }),
        )
}

fn number_cell(p: &Palette, value: Option<usize>) -> El {
    text(value.map(|n| n.to_string()).unwrap_or_default())
        .w(46.0)
        .font(styles::mono(11.0))
        .color(p.ink3)
}

fn gap_row(p: &Palette, count: usize) -> El {
    row().w_full().padding(4.0).px(12.0).child(
        text(format!(
            "... {count} unchanged line{}",
            if count == 1 { "" } else { "s" }
        ))
        .font(styles::small())
        .color(p.ink3),
    )
}

/// The Diagnostics tab: the last report's or analysis's diagnostics.
pub fn diagnostics_tab(s: &State, p: &Palette) -> El {
    let bag = s
        .report
        .as_ref()
        .filter(|_| s.last_kind == RunKind::Reconstruct)
        .map(|report| &report.diagnostics)
        .or_else(|| s.analysis.as_ref().map(|outcome| &outcome.diagnostics));
    match bag {
        Some(bag) if !bag.items.is_empty() => diagnostics_list(p, bag),
        _ => theme::empty_icon(
            p,
            Icon::Info,
            "No diagnostics",
            "The engine reported nothing for this run.",
        ),
    }
}

/// The Analysis tab.
pub fn analysis_tab(s: &State, p: &Palette) -> El {
    if s.last_kind == RunKind::Analyze {
        if let Some(outcome) = &s.analysis {
            if let Some(report) = &outcome.report {
                return analysis_report(p, report);
            }
        }
        return theme::empty_icon(
            p,
            Icon::Graph,
            "No analysis yet",
            "Run Analyze or Reconstruct.",
        );
    }
    match &s.report {
        Some(report) => report_analysis(p, report),
        None => theme::empty_icon(
            p,
            Icon::Graph,
            "No analysis yet",
            "Run Analyze or Reconstruct.",
        ),
    }
}

/// Full analysis of a source text.
fn analysis_report(p: &Palette, report: &AnalysisReport) -> El {
    let m = &report.metrics;
    let tiles = vec![
        metric(p, "Functions", format::usz(report.functions.len())),
        metric(p, "Lines", format::num(m.lines)),
        metric(p, "Statements", format::num(m.statements)),
        metric(p, "Expressions", format::num(m.expressions)),
        metric(p, "Branches", format::num(m.branches)),
        metric(p, "Loops", format::num(m.loops)),
        metric(p, "Calls", format::num(m.calls)),
        metric(p, "Depth", format::num(m.max_depth as u64)),
        metric(p, "Cyclomatic", format::num(m.cyclomatic as u64)),
        metric(p, "Strings", format::usz(report.literals.distinct_strings)),
        metric(
            p,
            "Literal bytes",
            format::num(report.literals.string_bytes),
        ),
        metric(p, "Score", format!("{}/100", m.obfuscation_score)),
    ];
    let mut body = vec![metrics_row(p, tiles)];

    if !report.findings.is_empty() {
        body.push(theme::section(
            p,
            "Findings",
            report
                .findings
                .iter()
                .map(|item| {
                    finding(
                        p,
                        severity_name(item.severity),
                        &item.title,
                        &item.detail,
                        &format!("{} - line {}", item.kind, item.line),
                        item.evidence.clone(),
                    )
                })
                .collect(),
        ));
    }

    body.push(risk_section(p, &report.risk));

    if !report.functions.is_empty() {
        body.push(theme::section(
            p,
            "Functions",
            vec![theme::table(
                p,
                &[
                    ("Name", None, false),
                    ("Params", Some(60.0), true),
                    ("Stmts", Some(60.0), true),
                    ("Branches", Some(70.0), true),
                    ("Calls", Some(60.0), true),
                    ("Cyclomatic", Some(80.0), true),
                ],
                report
                    .functions
                    .iter()
                    .map(|f| {
                        vec![
                            f.name.clone(),
                            format!("{}{}", f.params, if f.vararg { "+" } else { "" }),
                            f.statements.to_string(),
                            f.branches.to_string(),
                            f.calls.to_string(),
                            f.cyclomatic.to_string(),
                        ]
                    })
                    .collect(),
            )],
        ));
    }

    if !report.calls.is_empty() {
        body.push(theme::section(
            p,
            "Call edges",
            vec![theme::table(
                p,
                &[
                    ("From", None, false),
                    ("To", None, false),
                    ("Via", Some(120.0), false),
                    ("Line", Some(60.0), true),
                ],
                report
                    .calls
                    .iter()
                    .take(250)
                    .map(|edge| {
                        vec![
                            edge.from_name.clone(),
                            edge.to.clone(),
                            edge.via.clone(),
                            edge.line.to_string(),
                        ]
                    })
                    .collect(),
            )],
        ));
        if report.calls.len() > 250 {
            body.push(
                text(format!(
                    "Showing the first 250 of {} call edges.",
                    report.calls.len()
                ))
                .font(styles::small())
                .color(p.ink3),
            );
        }
    }

    if !report.literals.strings.is_empty() {
        body.push(theme::section(
            p,
            "String literals",
            vec![theme::table(
                p,
                &[
                    ("Text", None, false),
                    ("Bytes", Some(60.0), true),
                    ("Uses", Some(60.0), true),
                    ("Entropy", Some(70.0), true),
                    ("Line", Some(60.0), true),
                ],
                report
                    .literals
                    .strings
                    .iter()
                    .take(200)
                    .map(|literal| {
                        vec![
                            format::truncate(&format::visible(&literal.text), 80),
                            literal.bytes.to_string(),
                            literal.count.to_string(),
                            format!("{:.2}", literal.entropy),
                            literal.line.to_string(),
                        ]
                    })
                    .collect(),
            )],
        ));
        if report.literals.strings.len() > 200 {
            body.push(
                text(format!(
                    "Showing the first 200 of {} string literals.",
                    report.literals.strings.len()
                ))
                .font(styles::small())
                .color(p.ink3),
            );
        }
    }

    if !report.globals.is_empty() {
        body.push(theme::section(
            p,
            "Globals",
            vec![theme::chips(p, report.globals.clone())],
        ));
    }

    if !report.notes.is_empty() {
        body.push(theme::section(
            p,
            "Notes",
            vec![theme::note_list(p, report.notes.clone())],
        ));
    }

    body.push(
        text(format!(
            "{} - {} lines - {} bytes",
            report.language, report.lines, report.bytes
        ))
        .font(styles::mono(11.0))
        .color(p.ink3),
    );

    col().w_full().padding(18.0).gap(24.0).children(body)
}

/// One row per literal load chunk, nested chunks included.
fn loaded_rows(rows: &mut Vec<Vec<String>>, chunks: &[baka_analysis::LoadedChunk], depth: usize) {
    for chunk in chunks {
        rows.push(vec![
            if depth == 0 { "load" } else { "nested load" }.to_string(),
            chunk.bytes.to_string(),
            if chunk.line > 0 {
                chunk.line.to_string()
            } else {
                "-".into()
            },
            format!("{}/100 ({})", chunk.score, risk_name(chunk.level)),
            chunk.capabilities.len().to_string(),
        ]);
        loaded_rows(rows, &chunk.loaded, depth + 1);
    }
}

/// Behaviour assessment of the analysed source.
fn risk_section(p: &Palette, risk: &baka_analysis::RiskReport) -> El {
    let level = risk_name(risk.level);
    let head = row()
        .w_full()
        .gap(16.0)
        .items_center()
        .child(
            el().w(74.0)
                .h(54.0)
                .center()
                .radius(10.0)
                .border(
                    1.0,
                    if matches!(risk.level, RiskLevel::High | RiskLevel::Critical) {
                        p.red2
                    } else {
                        p.hair2
                    },
                )
                .fill(
                    if matches!(risk.level, RiskLevel::High | RiskLevel::Critical) {
                        p.red.alpha(0.1)
                    } else {
                        p.s2
                    },
                )
                .child(
                    text(format!("{}/100", risk.score))
                        .font(styles::metric())
                        .color(p.ink),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(format!("{} capability risk", format::capitalize(level)))
                        .font(styles::body())
                        .color(p.ink),
                )
                .child(
                    text(format!(
                        "{} capability reference(s) - {} endpoint(s)",
                        risk.capabilities.len(),
                        risk.endpoints.len()
                    ))
                    .font(styles::small())
                    .color(p.ink2),
                ),
        );
    let mut children = vec![head];
    if !risk.summary.is_empty() {
        children.push(
            text(risk.summary.join(" "))
                .w_full()
                .wrap()
                .font(styles::small())
                .color(p.ink2),
        );
    }
    if !risk.capabilities.is_empty() {
        children.push(theme::table(
            p,
            &[
                ("Category", Some(110.0), false),
                ("API", None, false),
                ("Severity", Some(90.0), false),
                ("Line", Some(60.0), true),
                ("Uses", Some(60.0), true),
            ],
            risk.capabilities
                .iter()
                .map(|capability| {
                    vec![
                        match capability.category {
                            baka_analysis::Category::DynamicCode => "dynamic_code".to_string(),
                            baka_analysis::Category::AntiAnalysis => "anti_analysis".to_string(),
                            other => format!("{other:?}").to_lowercase(),
                        },
                        capability.api.clone(),
                        severity_name(capability.severity).to_string(),
                        capability.line.to_string(),
                        capability.count.to_string(),
                    ]
                })
                .collect(),
        ));
    }
    if !risk.endpoints.is_empty() {
        let shown: Vec<String> = risk
            .endpoints
            .iter()
            .take(40)
            .map(|endpoint| {
                format!(
                    "{} - {}{}",
                    endpoint.kind,
                    endpoint.value,
                    if endpoint.line > 0 {
                        format!(" - line {}", endpoint.line)
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        children.push(theme::chips(p, shown));
        if risk.endpoints.len() > 40 {
            children.push(
                text(format!(
                    "... and {} more endpoint(s).",
                    risk.endpoints.len() - 40
                ))
                .font(styles::small())
                .color(p.ink2),
            );
        }
    }
    if !risk.loaded.is_empty() {
        children.push(
            text("Literal load/loadstring chunks")
                .font(styles::small())
                .color(p.ink2),
        );
        children.push(theme::table(
            p,
            &[
                ("Chunk", None, false),
                ("Bytes", Some(70.0), true),
                ("Line", Some(60.0), true),
                ("Risk", Some(130.0), true),
                ("Capabilities", Some(90.0), true),
            ],
            {
                let mut rows = Vec::new();
                loaded_rows(&mut rows, &risk.loaded, 0);
                rows
            },
        ));
    }
    if !risk.notes.is_empty() {
        children.push(theme::note_list(p, risk.notes.clone()));
    }
    theme::section(p, "Behaviour", children)
}

/// Evidence attached to a reconstruction.
fn report_analysis(p: &Palette, report: &DeobfuscateReport) -> El {
    let mut body = Vec::new();
    if let Some(m) = &report.metrics_before {
        let mut tiles = vec![
            metric(p, "Functions", format::usz(m.functions.len())),
            metric(p, "Lines", format::num(m.lines)),
            metric(p, "Statements", format::num(m.statements)),
            metric(p, "Expressions", format::num(m.expressions)),
            metric(p, "Branches", format::num(m.branches)),
            metric(p, "Loops", format::num(m.loops)),
            metric(p, "Calls", format::num(m.calls)),
            metric(p, "Strings", format::num(m.string_literals)),
            metric(p, "Depth", format::num(m.max_depth as u64)),
            metric(p, "Cyclomatic", format::num(m.cyclomatic as u64)),
            metric(p, "Score", format!("{}/100", m.obfuscation_score)),
        ];
        if let Some(after) = &report.metrics_after {
            tiles.push(metric(p, "After", format!("{} stmts", after.statements)));
        }
        body.push(metrics_row(p, tiles));
    }

    let t = &report.transform;
    if t.total_changes > 0 {
        let mut pairs = vec![
            ("Changes", format::num(t.total_changes)),
            ("Rounds", format::num(t.rounds as u64)),
            ("Dispatchers", format::num(t.unflattened_dispatchers)),
            ("Decoded calls", format::num(t.evaluated_calls)),
            ("Inlined sites", format::num(t.inlined_sites)),
            ("Handler sites", format::num(t.handler_sites)),
            ("Removed statements", format::num(t.removed_statements)),
            ("Folded branches", format::num(t.folded_branches)),
            ("Substituted values", format::num(t.substituted_values)),
            ("Recovered blocks", format::num(t.recovered_blocks)),
            ("Folded table reads", format::num(t.folded_table_reads)),
            ("Unrolled loops", format::num(t.unrolled_loops)),
            ("Unrolled iterations", format::num(t.unrolled_iterations)),
        ];
        if t.lifted_vms > 0 {
            pairs.push(("Lifted VMs", format::num(t.lifted_vms)));
            pairs.push(("Lifted instructions", format::num(t.lifted_instructions)));
        }
        if t.evaluated_regions > 0 {
            pairs.push(("Folded regions", format::num(t.evaluated_regions)));
        }
        if t.evaluated_programs > 0 {
            pairs.push(("Evaluated programs", format::num(t.evaluated_programs)));
        }
        let mut children = vec![theme::kv(p, pairs)];
        if !t.passes.is_empty() {
            children.push(theme::chips(
                p,
                t.passes
                    .iter()
                    .map(|(kind, changes)| format!("{kind} x{changes}"))
                    .collect(),
            ));
        }
        body.push(theme::section(p, "Reconstruction", children));
    }

    let timings = &report.timings;
    body.push(theme::section(
        p,
        "Timings",
        vec![theme::kv(
            p,
            vec![
                ("Parse", format::ms(timings.parse_ms)),
                ("Analyze", format::ms(timings.analyze_ms)),
                ("Transform", format::ms(timings.transform_ms)),
                ("Codegen", format::ms(timings.codegen_ms)),
                ("Verify", format::ms(timings.verify_ms)),
                ("Total", format::ms(timings.total_ms)),
            ],
        )],
    ));

    if !report.findings.is_empty() {
        body.push(theme::section(
            p,
            "Findings",
            report
                .findings
                .iter()
                .map(|f| {
                    finding(
                        p,
                        severity_name(f.severity),
                        &f.title,
                        &f.detail,
                        &format!("{} - line {}", f.kind, f.line),
                        f.evidence.clone(),
                    )
                })
                .collect(),
        ));
    }

    if report.fallback_used {
        body.push(finding(
            p,
            "warning",
            "The faithful reprint was used",
            "At least one proven rewrite changed behaviour under verification, so that rewrite was rejected and the input was preserved.",
            "fallback",
            Vec::new(),
        ));
    }

    if !report.notes.is_empty() {
        body.push(theme::section(
            p,
            "Notes",
            vec![theme::note_list(p, report.notes.clone())],
        ));
    } else if report.metrics_before.is_none() && report.transform.total_changes == 0 {
        body.push(text("Initial analysis was disabled, so only the reconstruction evidence above is available.").font(styles::small()).color(p.ink3));
    }

    col().w_full().padding(18.0).gap(24.0).children(body)
}

/// The Verification tab.
pub fn verify_tab(s: &State, p: &Palette) -> El {
    let header = tab_header(
        p,
        "Verification",
        "Reparse, printer fixed point and sandboxed execution of the input and the output.",
        theme::button("verify-run", "Verify against input", false, p)
            .disabled(s.running || s.report.is_none())
            .on_press(super::engine::verify),
    );
    let Some(v) = &s.verification else {
        return col()
            .w_full()
            .padding(18.0)
            .gap(18.0)
            .child(header)
            .child(empty_hint(
                p,
                "No verification yet",
                "Run Verify against input, or reconstruct again with Verify enabled.",
            ));
    };
    let status = verify_name(v.status);
    let mut body = vec![
        row()
            .gap(10.0)
            .items_center()
            .child(theme::pill(p, status, status))
            .child(
                text(format::ms(v.elapsed_ms))
                    .font(styles::small())
                    .color(p.ink2),
            ),
        theme::kv(
            p,
            vec![
                ("Method", v.method.clone()),
                ("Scope", v.scope.clone()),
                ("Reparsed", if v.reparsed { "yes" } else { "no" }.into()),
                ("Re-lowered", if v.relowered { "yes" } else { "no" }.into()),
                (
                    "Printer fixed point",
                    if v.printer_fixed_point { "yes" } else { "no" }.into(),
                ),
                (
                    "Cases",
                    format!(
                        "{} matched - {} mismatched - {} inconclusive",
                        v.matched_cases, v.mismatched_cases, v.inconclusive_cases
                    ),
                ),
            ],
        ),
    ];
    if let Some(error) = &v.reparse_error {
        body.push(finding(
            p,
            "error",
            "Reparse error",
            error,
            "verify",
            Vec::new(),
        ));
    }
    if let Some(error) = &v.relower_error {
        body.push(finding(
            p,
            "error",
            "Relower error",
            error,
            "verify",
            Vec::new(),
        ));
    }
    if let Some(note) = &v.roundtrip_note {
        body.push(finding(p, "info", "Round trip", note, "verify", Vec::new()));
    }
    if !v.findings.is_empty() {
        body.push(theme::section(
            p,
            "Verification findings",
            v.findings
                .iter()
                .map(|f| finding(p, &f.severity, &f.kind, &f.message, "verify", Vec::new()))
                .collect(),
        ));
    }
    if !v.cases.is_empty() {
        body.push(theme::section(
            p,
            "Executed profiles",
            vec![theme::table(
                p,
                &[
                    ("Profile", Some(120.0), false),
                    ("Verdict", Some(100.0), false),
                    ("Original", Some(90.0), false),
                    ("Output", Some(90.0), false),
                    ("Detail", None, false),
                ],
                v.cases
                    .iter()
                    .map(|case| {
                        vec![
                            case.profile.clone(),
                            verdict_name(case.verdict).to_string(),
                            case.original.status.clone(),
                            case.transformed.status.clone(),
                            case.detail.clone().unwrap_or_default(),
                        ]
                    })
                    .collect(),
            )],
        ));
        body.push(theme::section(
            p,
            "Case evidence",
            v.cases
                .iter()
                .map(|case| {
                    col()
                        .w_full()
                        .gap(6.0)
                        .child(
                            text(format!(
                                "{}{} - {}{}",
                                case.profile,
                                if case.varargs.is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({})", case.varargs.join(", "))
                                },
                                verdict_name(case.verdict),
                                case.detail
                                    .as_deref()
                                    .map(|d| format!(" - {d}"))
                                    .unwrap_or_default()
                            ))
                            .font(styles::small())
                            .color(p.ink2),
                        )
                        .child(case_block(p, "Original", &case.original))
                        .child(case_block(p, "Output", &case.transformed))
                })
                .collect(),
        ));
    }
    col()
        .w_full()
        .padding(18.0)
        .gap(18.0)
        .child(header)
        .children(body)
}

fn case_block(p: &Palette, title: &str, outcome: &baka_verify::CaseOutcome) -> El {
    let mut pairs = vec![
        (
            "Status",
            if outcome.status.is_empty() {
                "-".into()
            } else {
                outcome.status.clone()
            },
        ),
        (
            "Returns",
            if outcome.returns.is_empty() {
                "-".into()
            } else {
                outcome.returns.join(" | ")
            },
        ),
        ("Steps", format::num(outcome.steps)),
    ];
    if !outcome.output.is_empty() {
        pairs.push(("Output", outcome.output.join(" | ")));
    }
    if let Some(error) = &outcome.error {
        pairs.push(("Error", error.clone()));
    }
    if !outcome.simulated.is_empty() {
        pairs.push(("Simulated", outcome.simulated.join(", ")));
    }
    if !outcome.unsupported.is_empty() {
        pairs.push(("Unsupported", outcome.unsupported.join(", ")));
    }
    col()
        .w_full()
        .gap(6.0)
        .child(
            text(title.to_uppercase())
                .font(styles::label())
                .color(p.ink3),
        )
        .child(theme::kv(p, pairs))
}

/// The Runtime tab.
pub fn runtime_tab(s: &State, p: &Palette) -> El {
    let header = tab_header(
        p,
        "Runtime",
        "Runs the input in the sandbox and records calls, globals, output and every text chunk passed to load or loadstring.",
        theme::button_icon("trace-run", Icon::Play, "Run with trace", false, p)
            .disabled(s.running)
            .on_press(super::engine::trace),
    );
    let controls = row()
        .w_full()
        .gap(18.0)
        .items_end()
        .child(theme::labelled(
            p,
            "Trace level",
            theme::segmented(
                "trace-level",
                vec![("Full", TraceSel::Full), ("Summary", TraceSel::Summary)],
                s.trace_level,
                p,
                |s, value| s.trace_level = value,
            ),
        ))
        .child(theme::labelled(
            p,
            "Event cap (64 - 2,000,000)",
            theme::field(
                "trace-cap",
                &s.trace_cap_text,
                "20000",
                styles::mono(11.5),
                true,
                p,
                |s: &mut State| {
                    s.sync_trace_cap();
                    s.save(false);
                    &mut s.trace_cap_text
                },
            )
            .w(150.0),
        ));
    let trace = s.trace.as_ref();
    let dynamic = s
        .report
        .as_ref()
        .map(|r| r.dynamic.as_slice())
        .unwrap_or_default();
    let trace_chunks = trace
        .and_then(|t| t.trace.as_ref())
        .map(|t| t.chunks.as_slice())
        .unwrap_or_default();
    if trace.is_none() && dynamic.is_empty() && trace_chunks.is_empty() {
        return col()
            .w_full()
            .padding(18.0)
            .gap(18.0)
            .child(header)
            .child(controls)
            .child(empty_hint(
                p,
                "No runtime log yet",
                "Run with trace here, or reconstruct a script that builds a chunk at runtime.",
            ));
    }
    let mut body = vec![header, controls];
    if let Some(report) = trace {
        let mut pairs = vec![
            ("Status", report.status.clone()),
            ("Steps", format::num(report.steps)),
            ("Elapsed", format::ms(report.elapsed_ms)),
        ];
        if !report.returns.is_empty() {
            pairs.push(("Returns", report.returns.join(", ")));
        }
        if let Some(t) = &report.trace {
            pairs.push((
                "Trace",
                format!(
                    "{} - {} events{}",
                    trace_name(t.level),
                    t.events.len(),
                    if t.truncated { " - capped" } else { "" }
                ),
            ));
            pairs.push((
                "Calls",
                format!(
                    "{} calls - {} stdlib",
                    t.counters.calls, t.counters.stdlib_calls
                ),
            ));
            pairs.push(("Return count", format::num(t.counters.returns)));
            pairs.push((
                "Globals",
                format!(
                    "{} reads - {} writes",
                    t.counters.global_reads, t.counters.global_writes
                ),
            ));
            pairs.push(("Table writes", format::num(t.counters.table_writes)));
            pairs.push(("Table nil reads", format::num(t.counters.table_reads)));
            pairs.push((
                "Allocated",
                format!(
                    "{} strings - {} tables - {} closures",
                    t.counters.strings, t.counters.tables, t.counters.closures
                ),
            ));
            pairs.push(("Errors", format::num(t.counters.errors)));
            pairs.push(("Yields", format::num(t.counters.yields)));
            pairs.push((
                "Chunks",
                format!(
                    "{}{}",
                    t.chunks.len(),
                    if t.chunks_truncated { " - capped" } else { "" }
                ),
            ));
        }
        body.push(theme::section(p, "Sandbox run", vec![theme::kv(p, pairs)]));
        if !report.notes.is_empty() {
            body.push(theme::section(
                p,
                "Sandbox notes",
                vec![theme::note_list(p, report.notes.clone())],
            ));
        }
        if !report.output.is_empty() {
            body.push(theme::section(
                p,
                "Output",
                vec![theme::code_block(p, &report.output.join("\n"))],
            ));
        }
        if let Some(error) = &report.error {
            let locator = report
                .error_line
                .map(|line| {
                    let column = report
                        .error_column
                        .map(|c| format!(", column {c}"))
                        .unwrap_or_default();
                    format!(" (line {line}{column})")
                })
                .unwrap_or_default();
            let mut children = vec![theme::code_block(p, &format!("{error}{locator}"))];
            if !report.traceback.is_empty() {
                children.push(theme::note_list(
                    p,
                    report
                        .traceback
                        .iter()
                        .map(|frame| format!("at {frame}"))
                        .collect(),
                ));
            }
            body.push(theme::section(p, "Error", children));
        }
        if !report.simulated.is_empty() {
            body.push(theme::section(
                p,
                "Simulated",
                vec![theme::note_list(p, report.simulated.clone())],
            ));
        }
        if let Some(t) = &report.trace {
            if !t.events.is_empty() {
                let start = t.events.len().saturating_sub(200);
                let rows = t
                    .events
                    .iter()
                    .skip(start)
                    .map(|event| {
                        vec![
                            event_name(event.kind),
                            if event.line > 0 {
                                event.line.to_string()
                            } else {
                                "-".into()
                            },
                            event
                                .depth
                                .map(|d| d.to_string())
                                .unwrap_or_else(|| "-".into()),
                            event.detail.clone(),
                        ]
                    })
                    .collect();
                let mut children = vec![theme::table(
                    p,
                    &[
                        ("Kind", Some(110.0), false),
                        ("Line", Some(60.0), true),
                        ("Depth", Some(60.0), true),
                        ("Detail", None, false),
                    ],
                    rows,
                )];
                if start > 0 {
                    children.push(text(format!("{start} earlier events not shown; the log keeps the events closest to the end of the run.")).font(styles::small()).color(p.ink3));
                }
                body.push(theme::section(p, "Environment events", children));
            }
        }
    }

    if !dynamic.is_empty() || !trace_chunks.is_empty() {
        let mut children = vec![text("Text passed to load or loadstring while the original ran in the sandbox. This is evidence; it is not part of the verified output.").font(styles::small()).color(p.ink3)];
        for (index, chunk) in dynamic.iter().enumerate() {
            children.push(chunk_card(
                p,
                &chunk.code,
                index + 1,
                format!(
                    "{} - {} lines - via {} - {}{}",
                    format::bytes(chunk.bytes as u64),
                    chunk.lines,
                    if chunk.via_load { "load" } else { "loadstring" },
                    if chunk.compiled {
                        "compiled"
                    } else {
                        "refused"
                    },
                    if chunk.truncated {
                        " - prefix only"
                    } else {
                        ""
                    }
                ),
            ));
        }
        for (index, chunk) in trace_chunks.iter().enumerate() {
            children.push(chunk_card(
                p,
                &chunk.text,
                dynamic.len() + index + 1,
                format!(
                    "{} - {} lines - via {} - {}{}",
                    format::bytes(chunk.bytes as u64),
                    chunk.lines,
                    if chunk.via_load { "load" } else { "loadstring" },
                    if chunk.compiled {
                        "compiled"
                    } else {
                        "refused"
                    },
                    if chunk.truncated {
                        " - prefix only"
                    } else {
                        ""
                    }
                ),
            ));
        }
        body.push(theme::section(p, "Chunks built at runtime", children));
    }
    col().w_full().padding(18.0).gap(24.0).children(body)
}

fn chunk_card(p: &Palette, code: &str, index: usize, meta: String) -> El {
    let stored = code.to_string();
    let use_code = stored.clone();
    col().w_full().gap(0.0).radius(10.0).border(1.0, p.hair).fill(p.s1)
        .child(
            row().w_full().padding(8.0).px(12.0).gap(10.0).items_center()
                .child(text(format!("Chunk {index}")).font(styles::button()).color(p.ink))
                .child(text(meta).grow(1.0).min_w(0.0).font(styles::small()).color(p.ink3))
                .child(
                    el().h(26.0).px(9.0).center().radius(6.0).fill(p.s2).border(1.0, p.hair2)
                        .hover(p.s3)
                        .on_press(move |s: &mut State| {
                            s.source.replace_text(use_code.clone());
                            s.filename.replace_text(format!("captured-{index}.lua"));
                            s.toast("Captured chunk loaded into the input. Reconstruct it like any script.", false);
                        })
                        .child(text("Use as input").font(styles::small()).color(p.ink)),
                ),
        )
        .child(
            text(stored).w_full().padding(12.0).nowrap()
                .font(styles::mono(11.5)).color(p.ink2),
        )
}

/// The Renamer tab.
pub fn rename_tab(s: &State, p: &Palette) -> El {
    let Some(outcome) = &s.rename else {
        return col().w_full().padding(18.0).gap(14.0)
            .child(
                row().w_full().gap(14.0).items_center().justify_between()
                    .child(
                        col().gap(3.0).grow(1.0).min_w(0.0)
                            .child(text("AI renamer").font(styles::label()).color(p.ink3))
                            .child(text("Readable names for obfuscated locals").font(styles::title()).color(p.ink))
                            .child(text("This step runs only when you press the button. Reconstruction never waits for it.").font(styles::small()).color(p.ink3)),
                    )
                    .child(rename_button(s, p)),
            )
            .child(theme::empty_icon(
        p,
        Icon::File,
        "No renaming yet",
        "Reconstruct a script, then rename its locals.",
    ));
    };
    let mut pills = vec![
        format!("Namer: {}", outcome.namer),
        format!("Renamed: {}", outcome.renamed.len()),
        format!("Kept: {}", outcome.skipped),
        format!("Time: {}", format::ms(outcome.elapsed_ms)),
    ];
    if let Some(model) = &outcome.model {
        pills.push(format!("Model: {model}"));
    }
    if let Some(device) = &outcome.device {
        pills.push(format!("Device: {device}"));
    }
    if let Some(reason) = &outcome.unavailable {
        pills.push(format!("Unavailable: {reason}"));
    }
    let changes = if outcome.renamed.is_empty() {
        vec![text(if outcome.unavailable.is_some() {
            "The namer did not run; every spelling was kept."
        } else {
            "The namer kept every spelling."
        })
        .font(styles::small())
        .color(p.ink2)]
    } else {
        vec![theme::chips(
            p,
            outcome
                .renamed
                .iter()
                .map(|hint| format!("{} -> {}", hint.from, hint.to))
                .collect(),
        )]
    };
    let mut diff_rows_view = Vec::new();
    if !s.rename_too_large {
        for line in s.rename_diff.iter().take(2000) {
            diff_rows_view.push(diff_row(p, line));
        }
    }
    col()
        .w_full()
        .padding(18.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .gap(14.0)
                .items_center()
                .justify_between()
                .child(
                    col()
                        .gap(3.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text("AI renamer").font(styles::label()).color(p.ink3))
                        .child(
                            text("Readable names for obfuscated locals")
                                .font(styles::title())
                                .color(p.ink),
                        ),
                )
                .child(rename_button(s, p)),
        )
        .child(theme::chips(p, pills))
        .children(changes)
        .child(theme::section(
            p,
            "Renamed result",
            vec![theme::code_view(&s.rename_code, s.rename_spans.clone(), p)],
        ))
        .child(theme::section(
            p,
            "Changes against the reconstruction",
            if s.rename_too_large {
                vec![theme::empty(
                    p,
                    "Too large for a line diff",
                    "The renamed output is too big to compare line by line.",
                )]
            } else if diff_rows_view.is_empty() {
                vec![theme::empty(
                    p,
                    "No naming changes",
                    "The namer kept every spelling.",
                )]
            } else {
                vec![col().w_full().children(diff_rows_view)]
            },
        ))
}

fn rename_button(s: &State, p: &Palette) -> El {
    let enabled = s.report.is_some() && !s.running;
    el().h(30.0)
        .px(12.0)
        .center()
        .radius(8.0)
        .fill(if enabled { p.s2 } else { p.s2.alpha(0.5) })
        .border(1.0, p.hair2)
        .hover(p.s3)
        .on_press(|s: &mut State| super::engine::rename(s))
        .child(
            text("Rename locals")
                .font(styles::button())
                .color(if enabled { p.ink } else { p.ink3 }),
        )
}
