//! Background engine work.
//!
//! Every long call runs on a Rune task thread and reports back through
//! `AppHandle::update`, which applies the result on the UI thread. A run
//! captures the sequence number it started with; a result from an older run
//! (cancelled, superseded) is dropped instead of overwriting newer evidence.

use std::path::PathBuf;

use baka_core::CancelToken;
use baka_fetch::FetchedDocument;
use baka_update::UpdateStatus;
use rune::{FileDialogOptions, Tx};

use super::state::{ProgressView, RunKind, State, Tab, Tone};
use super::theme::Palette;

/// A successful upload to pastefy.app.
pub struct SharedPaste {
    pub url: String,
    pub raw_url: String,
}

/// Start a worker thread whose result reaches the UI through an update
/// closure. A thread that cannot start must end the run and say so; leaving
/// the workspace "running" forever would strand every control.
fn start(s: &mut State, name: &str, what: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = rune::task::spawn(name, work) {
        s.end_run();
        s.status = format!("{what} failed - the worker thread could not start");
        s.tone = Tone::Warn;
        s.toast(format!("Could not start a worker thread: {error}"), true);
    }
}

/// Reconstruct the editor text.
pub fn reconstruct(s: &mut State) {
    if s.running {
        return;
    }
    let source = s.source_text();
    if source.trim().is_empty() {
        s.toast("Paste a script first.", true);
        return;
    }
    s.report_input = source.clone();
    s.trace = None;
    let options = s.options.engine();
    let cancel = CancelToken::new();
    s.cancel = Some(cancel.clone());
    let seq = s.begin_run("Reconstructing");
    s.last_kind = RunKind::Reconstruct;
    s.tab = Tab::Code;
    s.save(true);
    let handle = s.handle();
    let progress = handle.clone();
    let done = handle.clone();
    start(s, "baka reconstruct", "Reconstruction", move || {
        let report = baka_core::deobfuscate_with_cancel(
            &source,
            &options,
            &mut |p: &baka_core::Progress| {
                let view = ProgressView {
                    fraction: p.fraction,
                    stage: p.stage.to_string(),
                    detail: p.detail.clone(),
                };
                progress.update(move |s, _| {
                    // A cancelled or superseded run must not overwrite the
                    // status of the run the user is actually watching.
                    if s.seq != seq {
                        return;
                    }
                    s.progress = Some(view);
                    s.status = format!(
                        "{}",
                        s.progress
                            .as_ref()
                            .map(|p| p.stage.clone())
                            .unwrap_or_default()
                    );
                });
            },
            &cancel,
        );
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_report(report);
        });
    });
}

/// Analyze the editor text without rewriting it.
pub fn analyze(s: &mut State) {
    if s.running {
        return;
    }
    let source = s.source_text();
    if source.trim().is_empty() {
        s.toast("Paste a script first.", true);
        return;
    }
    s.report_input = source.clone();
    let options = s.options.engine();
    let seq = s.begin_run("Analyzing");
    s.last_kind = RunKind::Analyze;
    s.save(true);
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka analyze", "Analysis", move || {
        let outcome = baka_core::analyze_source(&source, &options);
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_analysis(outcome);
        });
    });
}

/// Verify the current reconstruction against the input it was built from.
pub fn verify(s: &mut State) {
    if s.running {
        return;
    }
    let Some(report) = s.report.clone() else {
        s.toast("Reconstruct a script first.", true);
        return;
    };
    let original = s.report_input.clone();
    if original.is_empty() {
        s.toast(
            "The input this output was built from is no longer available.",
            true,
        );
        return;
    }
    let mut options = s.options.engine();
    // An explicit verification always runs the strongest check available.
    options.verify = true;
    options.differential = true;
    let generated = report.code.clone();
    let seq = s.begin_run("Verifying");
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka verify", "Verification", move || {
        let result = baka_core::verify_sources(&original, &generated, &options);
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_verification(result);
        });
    });
}

/// Run the input in the sandbox with the environment log on.
pub fn trace(s: &mut State) {
    if s.running {
        return;
    }
    let source = s.source_text();
    if source.trim().is_empty() {
        s.toast("Paste a script first.", true);
        return;
    }
    let options = s.options.trace_engine(s.trace_level, s.trace_cap as usize);
    let seq = s.begin_run("Tracing");
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka trace", "Trace", move || {
        let result = baka_core::run_sandboxed(&source, &options);
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_trace(result);
        });
    });
}

/// Run the explicit naming pass on the current reconstruction.
pub fn rename(s: &mut State) {
    if s.running {
        return;
    }
    let Some(report) = s.report.clone() else {
        s.toast("Reconstruct a script first, then rename its locals.", true);
        return;
    };
    let source = s.report_input.clone();
    if source.is_empty() {
        s.toast(
            "The input this output was built from is no longer available.",
            true,
        );
        return;
    }
    let model = s.model_path.text.trim().to_string();
    let device = match s.ai_device {
        1 => "cpu",
        2 => "gpu",
        _ => "auto",
    }
    .to_string();
    let threads = (s.ai_threads > 0).then_some(s.ai_threads as usize);
    let provider = s.ai_provider;
    s.rename_base = report.code.clone();
    let seq = s.begin_run("Renaming locals");
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka rename", "Renaming", move || {
        let result = (|| {
            let path = if provider == super::state::AiProvider::Gguf && !model.is_empty() {
                Some(PathBuf::from(&model))
            } else {
                None
            };
            let mut namer = baka_core::local_namer(path.as_deref(), &device, threads)?;
            baka_core::rename_source(&source, namer.as_mut())
        })();
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_rename(result);
        });
    });
}

/// Open a Lua/Luau file through the native dialog.
pub fn open_file(_s: &mut State, tx: &mut Tx) {
    tx.open_file(
        FileDialogOptions {
            title: "Open a Lua or Luau file".into(),
            filters: vec![(
                "Lua and Luau".into(),
                vec!["lua".into(), "luau".into(), "txt".into()],
            )],
            ..FileDialogOptions::default()
        },
        |s: &mut State, result, _tx| {
            if let Ok(Some(path)) = result {
                s.load_file(&path);
            }
        },
    );
}

/// Save the reconstruction through the native dialog.
pub fn save_output(s: &mut State, tx: &mut Tx) {
    let Some(report) = s.report.clone() else {
        s.toast("Nothing to save yet.", true);
        return;
    };
    if report.code.is_empty() {
        s.toast("Nothing to save yet.", true);
        return;
    }
    let extension = if report.output_dialect == "luau" {
        "luau"
    } else {
        "lua"
    };
    let name = format!(
        "{}.recovered.{extension}",
        base_filename(&s.filename_text())
    );
    let text = report.code;
    tx.save_file(
        FileDialogOptions {
            title: "Save the reconstruction".into(),
            file_name: Some(name),
            ..FileDialogOptions::default()
        },
        move |s: &mut State, result, _tx| {
            if let Ok(Some(path)) = result {
                match std::fs::write(&path, &text) {
                    Ok(()) => s.toast(format!("Saved {}", path.display()), false),
                    Err(error) => s.toast(format!("Could not save: {error}"), true),
                }
            }
        },
    );
}

/// Save the raw JSON of the last report or analysis.
pub fn save_json(s: &mut State, tx: &mut Tx) {
    let payload = if s.last_kind == RunKind::Analyze {
        s.analysis
            .as_ref()
            .map(|outcome| serde_json::to_string_pretty(outcome).unwrap_or_else(|_| "{}".into()))
    } else {
        s.report
            .as_ref()
            .map(|report| serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".into()))
    };
    let Some(payload) = payload else {
        s.toast("Nothing to export yet.", true);
        return;
    };
    let suffix = if s.last_kind == RunKind::Analyze {
        "analysis"
    } else {
        "report"
    };
    let name = format!("{}.{suffix}.json", base_filename(&s.filename_text()));
    tx.save_file(
        FileDialogOptions {
            title: "Save the JSON report".into(),
            file_name: Some(name),
            ..FileDialogOptions::default()
        },
        move |s: &mut State, result, _tx| {
            if let Ok(Some(path)) = result {
                match std::fs::write(&path, &payload) {
                    Ok(()) => s.toast(format!("Saved {}", path.display()), false),
                    Err(error) => s.toast(format!("Could not save: {error}"), true),
                }
            }
        },
    );
}

fn base_filename(name: &str) -> String {
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    if stem.is_empty() {
        "recovered".into()
    } else {
        stem.to_string()
    }
}

/// Pull the first URL out of pasted text, adding https:// to a bare domain.
pub fn extract_url(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    for token in text.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return token
                .trim_matches(|c: char| {
                    c == '<' || c == '(' || c == '"' || c == '\'' || c == '\u{60}'
                })
                .trim_end_matches(|c: char| {
                    matches!(
                        c,
                        '.' | ',' | ';' | ':' | '!' | '?' | '>' | ')' | '"' | '\'' | '\u{60}'
                    )
                })
                .to_string();
        }
    }
    let candidate = text.split_whitespace().next().unwrap_or(text);
    let candidate = candidate
        .trim_matches(|c: char| c == '<' || c == '(' || c == '"' || c == '\'' || c == '\u{60}');
    if candidate.contains('.') && !candidate.contains(char::is_whitespace) {
        return format!("https://{candidate}");
    }
    text.to_string()
}

/// Fetch a URL into the editor.
pub fn fetch_url(s: &mut State) {
    if s.running {
        return;
    }
    let url = extract_url(&s.url_input.text);
    if url.is_empty() {
        s.toast("Paste a URL first.", true);
        return;
    }
    let seq = s.begin_run("Fetching");
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka fetch", "Fetch", move || {
        let result = baka_fetch::fetch(&url, &baka_fetch::FetchConfig::default());
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_fetch(result);
        });
    });
}

/// Upload the visible input as an unlisted paste.
pub fn share_input(s: &mut State) {
    let text = s.source_text();
    let title = format!("BAKA input - {}", s.filename_text());
    share(s, text, title);
}

/// Upload the reconstruction as an unlisted paste.
pub fn share_output(s: &mut State) {
    let Some(report) = &s.report else {
        s.toast("Nothing to upload yet.", true);
        return;
    };
    let text = report.code.clone();
    let title = format!("BAKA output - {}", base_filename(&s.filename_text()));
    share(s, text, title);
}

fn share(s: &mut State, text: String, title: String) {
    if text.trim().is_empty() {
        s.toast("There is nothing to upload.", true);
        return;
    }
    if s.running {
        return;
    }
    let seq = s.begin_run("Uploading to pastefy.app");
    let handle = s.handle();
    let done = handle.clone();
    start(s, "baka share", "Upload", move || {
        let result = pastefy::create(&title, &text);
        done.update(move |s, _| {
            if s.seq != seq {
                return;
            }
            s.end_run();
            s.apply_share(result);
        });
    });
}

/// Check GitHub for a newer release.
pub fn check_update(s: &mut State) {
    if s.update_busy {
        return;
    }
    let current = env!("CARGO_PKG_VERSION").to_string();
    s.update_busy = true;
    s.update_line = "Checking for updates...".into();
    let handle = s.handle();
    let done = handle.clone();
    if let Err(error) = rune::task::spawn("baka update check", move || {
        let result = baka_update::check(&current);
        done.update(move |s, _| {
            s.update_busy = false;
            apply_update_check(s, result);
        });
    }) {
        s.update_busy = false;
        s.update_line = format!("Could not check for updates: {error}");
        s.toast(format!("Could not start the update check: {error}"), true);
    }
}

/// Download and install the available update.
pub fn install_update(s: &mut State) {
    if s.update_busy {
        return;
    }
    let Some(status) = s.update.clone() else {
        s.toast("Check for updates first.", true);
        return;
    };
    if !status.available {
        s.toast("BAKA is already up to date.", false);
        return;
    }
    s.update_busy = true;
    s.update_line = format!(
        "Downloading BAKA {} and verifying its SHA-256...",
        status.latest
    );
    let handle = s.handle();
    let done = handle.clone();
    if let Err(error) = rune::task::spawn("baka update install", move || {
        let result = baka_update::install(&status);
        done.update(move |s, _| {
            s.update_busy = false;
            match result {
                Ok(installed) => {
                    s.update_line = format!("Installed {installed}. Restart BAKA to use it.");
                    s.toast("Update installed. Restart BAKA.", false);
                }
                Err(error) => {
                    s.update_line = format!("Update failed: {error}");
                    s.toast(format!("Update failed: {error}"), true);
                }
            }
        });
    }) {
        s.update_busy = false;
        s.update_line = format!("Update failed: {error}");
        s.toast(format!("Could not start the update: {error}"), true);
    }
}

fn apply_update_check(s: &mut State, result: Result<UpdateStatus, baka_update::UpdateError>) {
    match result {
        Ok(status) => {
            if status.available {
                s.update_line = format!(
                    "BAKA {} is available (you have {}).",
                    status.latest, status.current
                );
            } else {
                s.update_line = format!("Up to date with release {}.", status.latest);
            }
            s.update = Some(status);
        }
        Err(error) => {
            s.update = None;
            s.update_line = format!("Could not check for updates: {error}");
        }
    }
}

impl State {
    fn apply_fetch(&mut self, result: Result<FetchedDocument, baka_fetch::FetchError>) {
        match result {
            Ok(document) => {
                self.source.replace_text(document.source.clone());
                if let Some(name) = document.final_url.rsplit('/').find(|part| !part.is_empty()) {
                    self.filename.replace_text(name.to_string());
                }
                let meta = format!(
                    "{} - {} - {} - sha256 {}{}",
                    document.status,
                    document
                        .content_type
                        .clone()
                        .unwrap_or_else(|| "unknown type".into()),
                    super::format::bytes(document.bytes as u64),
                    &document.sha256[..document.sha256.len().min(16)],
                    if document.redirects.is_empty() {
                        String::new()
                    } else {
                        format!(" - {} redirect(s)", document.redirects.len())
                    }
                );
                self.toast(format!("Fetched {meta}"), false);
                self.dialog = super::state::Dialog::None;
                self.url_input.replace_text("");
                self.save(true);
            }
            Err(error) => self.toast(format!("{error}"), true),
        }
    }

    fn apply_share(&mut self, result: Result<SharedPaste, String>) {
        match result {
            Ok(paste) => {
                self.share_url.replace_text(paste.url.clone());
                self.dialog = super::state::Dialog::Share;
                self.toast("Uploaded to pastefy.app.", false);
                let _ = paste.raw_url;
            }
            Err(error) => self.toast(error, true),
        }
    }
}

/// Upload `content` to pastefy.app as an unlisted paste.
pub fn upload(title: &str, content: &str) -> Result<SharedPaste, String> {
    pastefy::create(title, content)
}

/// The fixed-endpoint pastefy.app client (the same request the workspace's
/// share helper sends).
mod pastefy {
    use super::SharedPaste;
    use std::io::Read;
    use std::time::Duration;

    const ENDPOINT: &str = "https://pastefy.app/api/v2/paste";
    const MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

    #[derive(serde::Serialize)]
    struct CreateRequest<'a> {
        title: &'a str,
        content: &'a str,
        visibility: &'a str,
        #[serde(rename = "type")]
        kind: &'a str,
    }

    #[derive(serde::Deserialize)]
    struct CreateResponse {
        #[serde(default)]
        success: bool,
        #[serde(default)]
        paste: Option<Paste>,
        #[serde(default)]
        exception: Option<String>,
    }

    #[derive(serde::Deserialize)]
    struct Paste {
        #[serde(default)]
        id: String,
        #[serde(default)]
        encrypted: bool,
    }

    pub fn create(title: &str, content: &str) -> Result<SharedPaste, String> {
        if content.trim().is_empty() {
            return Err("there is nothing to upload".into());
        }
        if content.len() > MAX_PASTE_BYTES {
            return Err(format!(
                "the text is {} bytes; the upload limit is {} bytes",
                content.len(),
                MAX_PASTE_BYTES
            ));
        }
        let title: String = title
            .chars()
            .take(200)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let title = title.trim();
        let title = if title.is_empty() {
            "BAKA paste"
        } else {
            title
        };
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("could not start the upload: {e}"))?;
        let response = client
            .post(ENDPOINT)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&CreateRequest {
                title,
                content,
                visibility: "UNLISTED",
                kind: "PASTE",
            })
            .send()
            .map_err(|e| format!("pastefy.app could not be reached: {e}"))?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .take(256 * 1024)
            .read_to_end(&mut body)
            .map_err(|e| format!("the pastefy.app response could not be read: {e}"))?;
        let parsed: CreateResponse = serde_json::from_slice(&body).unwrap_or(CreateResponse {
            success: false,
            paste: None,
            exception: None,
        });
        if status != 200 || !parsed.success {
            let detail = parsed
                .exception
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(format!("pastefy.app refused the upload ({detail})"));
        }
        let paste = parsed
            .paste
            .ok_or_else(|| "pastefy.app returned no paste".to_string())?;
        if paste.encrypted {
            return Err("pastefy.app encrypted the paste unexpectedly".into());
        }
        let id = paste.id.trim().to_string();
        if id.is_empty()
            || id.len() > 64
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("pastefy.app returned an invalid paste identifier".into());
        }
        Ok(SharedPaste {
            url: format!("https://pastefy.app/{id}"),
            raw_url: format!("https://pastefy.app/{id}/raw"),
        })
    }
}

/// A dropped file becomes the editor text.
pub fn dropped(s: &mut State, paths: Vec<PathBuf>) {
    if let Some(path) = paths.first() {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size > 32 * 1024 * 1024 {
            s.toast(
                "That file is larger than the engine's 32 MB input limit.",
                true,
            );
            return;
        }
        s.load_file(path);
    }
}

/// Kept for the window controls: the palette is not needed off the UI thread,
/// but the signature keeps the call sites symmetric.
pub fn _unused(_p: &Palette) {}
