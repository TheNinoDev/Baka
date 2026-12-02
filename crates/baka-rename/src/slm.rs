//! Local small language model backend over llama.cpp.
//!
//! Runs a quantised GGUF file fully on the machine. By default every layer is
//! offloaded to the fastest accelerator llama.cpp finds (Metal, Vulkan, CUDA,
//! OpenCL, SYCL) and the CPU is only used as the fallback; `Device::Cpu`
//! forces the CPU path so the backend can be exercised on machines without an
//! accelerator.
//!
//! The model is asked one question per local, greedy, eight tokens at most. The
//! question runs through the model's own chat template with a short system
//! instruction and two worked examples, because a plain completion prompt makes
//! a small instruct model repeat the instruction or continue a code snippet
//! instead of answering. Each question describes what the local holds and how
//! it is used, so the model never sees the script as a whole. The caller
//! discards anything that is not a plausible identifier, so a poor answer can
//! only keep the original spelling.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Instant;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaChatTemplate, LlamaModel};

use crate::{Evidence, Namer};

/// System instruction. It fixes the answer shape: one lowercase snake_case
/// name, not a sentence and not a code snippet.
const SYSTEM: &str = "You name Lua variables. Reply with one lowercase snake_case name only.";

/// Worked examples. The answers teach the shape the caller expects: one
/// lowercase snake_case identifier, no quotes, no explanation.
const EXAMPLES: &[(&str, &str)] = &[
    (
        "A local holds the result of game:GetService(\"Players\").",
        "players_service",
    ),
    ("A local holds a character's Humanoid instance.", "humanoid"),
];

/// Longest description handed to the model, in bytes. The system instruction,
/// the examples and this description stay far below the 512-token context, so
/// nothing is truncated away from the front of the conversation.
const MAX_DESCRIPTION: usize = 240;

/// Context size. The conversation holds a few hundred tokens at most and the
/// answer is eight tokens, so 512 leaves comfortable headroom while keeping the
/// KV cache small enough to recreate per question.
const N_CTX: u32 = 512;

/// Which device the weights are placed on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// Prefer an accelerator (Metal, Vulkan, CUDA, OpenCL, SYCL); CPU only when none is present.
    #[default]
    Auto,
    /// Force the CPU path.
    Cpu,
    /// Force an accelerator; it is an error when none is present.
    Gpu,
}

impl Device {
    /// Parse a CLI value.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "cpu" => Some(Self::Cpu),
            "gpu" => Some(Self::Gpu),
            _ => None,
        }
    }
}

/// Configuration for [`SlmNamer::load`].
#[derive(Clone, Debug)]
pub struct SlmConfig {
    /// Path to the GGUF file.
    pub model: PathBuf,
    /// Device selection.
    pub device: Device,
    /// CPU threads used for prompt evaluation when (part of) the model is on the CPU.
    pub threads: usize,
}

impl SlmConfig {
    /// Configuration for a GGUF file, accelerator when available.
    pub fn new(model: impl Into<PathBuf>) -> Self {
        Self {
            model: model.into(),
            device: Device::Auto,
            threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
        }
    }
}

/// Extract the compiled-in model to a cache file and return its path.
///
/// `llama.cpp` loads from a path, so the embedded bytes are written once to a
/// per-user temporary directory. Later runs reuse the cached file when its size
/// matches. The cache is a model copy, not user data; deleting it is safe.
#[cfg(feature = "embedded-model")]
pub fn embedded_model_path() -> Result<PathBuf, String> {
    static MODEL: &[u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/smollm2-360m-instruct-q4_k_m.gguf"));
    const CACHE_ID: &str = "smollm2-360m-instruct-q4_k_m-v1";

    let directory = std::env::temp_dir().join("baka-naming-model");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("create {}: {error}", directory.display()))?;
    let target = directory.join(format!("{CACHE_ID}.gguf"));
    if let Ok(metadata) = std::fs::metadata(&target) {
        if metadata.is_file() && metadata.len() == MODEL.len() as u64 {
            return Ok(target);
        }
    }

    let temporary = directory.join(format!(
        "{CACHE_ID}-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    if let Err(error) = std::fs::write(&temporary, MODEL) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("write embedded model: {error}"));
    }
    if let Err(error) = std::fs::rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        // A concurrent run may have extracted the same model first.
        if target
            .metadata()
            .map(|m| m.is_file() && m.len() == MODEL.len() as u64)
            .unwrap_or(false)
        {
            return Ok(target);
        }
        return Err(format!(
            "place embedded model at {}: {error}",
            target.display()
        ));
    }
    Ok(target)
}

/// A loaded model. Loading is the expensive step; it happens once per run.
pub struct SlmNamer {
    backend: LlamaBackend,
    model: LlamaModel,
    template: LlamaChatTemplate,
    threads: i32,
    offload: bool,
    device_used: String,
}

impl std::fmt::Debug for SlmNamer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlmNamer")
            .field("device", &self.device_used)
            .finish()
    }
}

impl SlmNamer {
    /// Load the GGUF model and place it on the chosen device.
    pub fn load(config: &SlmConfig) -> Result<Self, String> {
        let start = Instant::now();
        // `llama_cpp_2::LlamaModel::load_from_file` asserts that the path
        // exists instead of returning an error, so validate it here: a missing
        // or mistyped `--slm-model` must be reported, never panic the process.
        if !config.model.is_file() {
            return Err(format!(
                "model file does not exist: {}",
                config.model.display()
            ));
        }
        let mut backend = LlamaBackend::init().map_err(|e| format!("llama.cpp init failed: {e}"))?;
        backend.void_logs();
        let devices = llama_cpp_2::list_llama_ggml_backend_devices();
        let gpu = devices.iter().find(|d| d.backend != "CPU");
        let (offload, device_used) = match config.device {
            Device::Cpu => (false, "cpu".to_string()),
            Device::Gpu => match gpu {
                Some(d) => (true, device_label(d)),
                None => return Err("no accelerator found; use --slm-device cpu".to_string()),
            },
            Device::Auto => match gpu {
                Some(d) => (true, device_label(d)),
                None => (false, "cpu".to_string()),
            },
        };
        let n_gpu_layers = if offload { u32::MAX } else { 0 };
        let model_params = LlamaModelParams::default()
            .with_n_gpu_layers(n_gpu_layers)
            .with_use_mmap(true);
        let model = LlamaModel::load_from_file(&backend, &config.model, &model_params)
            .map_err(|e| format!("loading {}: {e}", config.model.display()))?;
        let template = model
            .chat_template(None)
            .map_err(|e| format!("{} has no usable chat template: {e:?}", config.model.display()))?;
        let threads = i32::try_from(config.threads).unwrap_or(4).max(1);
        let this = Self {
            backend,
            model,
            template,
            threads,
            offload,
            device_used: device_used.clone(),
        };
        eprintln!(
            "slm: loaded {} on {device_used} in {:.1}s",
            config.model.display(),
            start.elapsed().as_secs_f64()
        );
        Ok(this)
    }

    /// Device the weights were placed on.
    pub fn device(&self) -> &str {
        &self.device_used
    }

    /// Conversation for one local: system instruction, worked examples, then
    /// the question about the local.
    fn conversation(description: &str) -> Vec<(&'static str, String)> {
        let mut messages: Vec<(&'static str, String)> =
            Vec::with_capacity(EXAMPLES.len() * 2 + 2);
        messages.push(("system", SYSTEM.to_string()));
        for (example, answer) in EXAMPLES {
            messages.push(("user", (*example).to_string()));
            messages.push(("assistant", (*answer).to_string()));
        }
        messages.push(("user", format!("A local {description}.")));
        messages
    }

    /// Ask one question and return the generated text.
    fn complete(&self, messages: &[(&str, String)], max_new: usize) -> Result<String, String> {
        let messages: Vec<LlamaChatMessage> = messages
            .iter()
            .map(|(role, content)| {
                LlamaChatMessage::new((*role).to_string(), content.clone())
                    .expect("roles and contents are NUL-free")
            })
            .collect();
        let prompt = self
            .model
            .apply_chat_template(&self.template, &messages, true)
            .map_err(|e| format!("chat template: {e:?}"))?;
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(N_CTX))
            .with_n_threads(self.threads)
            .with_n_threads_batch(self.threads)
            .with_offload_kqv(self.offload)
            .with_op_offload(self.offload);
        let mut ctx = self
            .model
            .new_context(&self.backend, params)
            .map_err(|e| format!("context: {e}"))?;
        let vocab = self.model.vocab();
        let mut tokens = vocab.tokenize(prompt.as_bytes(), true, false);
        let keep = (N_CTX as usize).saturating_sub(max_new + 8).max(1);
        if tokens.len() > keep {
            let cut = tokens.len() - keep;
            tokens.drain(..cut);
        }
        let n_prompt = tokens.len();
        let mut batch = LlamaBatch::new(keep.max(n_prompt), 1);
        for (i, t) in tokens.iter().enumerate() {
            let last = i + 1 == n_prompt;
            batch
                .add(*t, i as i32, &[0], last)
                .map_err(|e| format!("batch: {e}"))?;
        }
        ctx.decode(&mut batch).map_err(|e| format!("decode: {e}"))?;
        let mut out = Vec::new();
        let mut generated = 0i32;
        let mut started = false;
        for _ in 0..max_new {
            let token = ctx.token_data_array().sample_token_greedy();
            if vocab.is_eog(token) {
                break;
            }
            // `token_to_piece` is the detokenised byte sequence; the raw
            // vocabulary entry would carry byte-level BPE escapes.
            let piece = vocab.token_to_piece(token, true, None);
            batch.clear();
            batch
                .add(token, n_prompt as i32 + generated, &[0], true)
                .map_err(|e| format!("batch: {e}"))?;
            ctx.decode(&mut batch).map_err(|e| format!("decode: {e}"))?;
            generated += 1;
            let text = String::from_utf8_lossy(&piece);
            // The answer may open with a space; that is not the end.
            if text.trim().is_empty() && !started {
                continue;
            }
            if piece.windows(2).any(|w| w == b"<|") {
                break;
            }
            // The answer is one line: keep the first one and stop at the break.
            if text.contains('\n') {
                let line = text.split('\n').next().unwrap_or("").trim();
                if !line.is_empty() {
                    out.extend_from_slice(line.as_bytes());
                }
                break;
            }
            out.extend_from_slice(&piece);
            started = true;
        }
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }
}

/// Name of a llama.cpp backend device for the report.
fn device_label(d: &llama_cpp_2::LlamaBackendDevice) -> String {
    let what = d.description.trim();
    if what.is_empty() || what == "CPU" {
        d.backend.clone()
    } else {
        format!("{} ({what})", d.backend)
    }
}

/// Collapse whitespace so an expression fits on one line of the question, and
/// drop NUL so the chat message constructor cannot fail.
fn one_line(text: &str) -> String {
    text.split_whitespace()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace('\0', " ")
}

/// Describe what a local holds and how it is read, as one clause fragment.
///
/// The fragment is what the model is asked to name; it talks about the value
/// instead of pasting raw statements, because a code snippet makes a small
/// model continue the code instead of answering.
fn description(evidence: &Evidence) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(init) = evidence.initialised_from.first() {
        let init = one_line(init);
        if let Some(rest) = init.strip_prefix("in ") {
            parts.push(format!("iterates over {rest}"));
        } else {
            parts.push(format!("stores the result of {init}"));
        }
    }
    if let Some(value) = evidence.assigned_from.first() {
        parts.push(format!("is later assigned {}", one_line(value)));
    }
    if evidence.function.is_some() {
        parts.push("is a function".to_string());
    }
    for read in evidence.member_reads.iter().take(2) {
        parts.push(format!("reads {}", one_line(read)));
    }
    for call in evidence.method_calls.iter().take(1) {
        parts.push(format!("has {} called on it", one_line(call)));
    }
    if evidence.is_loop_var {
        parts.push("is a loop variable".to_string());
    }
    if evidence.is_param {
        parts.push("is a parameter".to_string());
    }
    if evidence.is_closure_capture {
        parts.push("is captured by a closure".to_string());
    }
    let mut text = parts.join(" and ");
    if text.is_empty() {
        let site = evidence.read_sites.first()?;
        text = format!("is used in {}", one_line(site));
    }
    if text.len() > MAX_DESCRIPTION {
        let mut cut = MAX_DESCRIPTION;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    Some(text)
}

/// Words that are never a useful name: template markers, English filler and
/// the vocabulary of the question itself.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "answer", "assistant", "called", "captured", "closure", "code", "empty",
    "end", "false", "function", "holds", "identifier", "im_end", "im_start", "local", "lua",
    "luau", "name", "new", "nil", "reads", "return", "snake", "snake_case", "stores", "system",
    "the", "then", "this", "true", "user", "value", "variable",
];

/// Reduce a completion to one snake_case identifier.
///
/// A small model sometimes answers with a code fragment (`local player`); the
/// declared name is taken from it. Otherwise the first word is taken,
/// punctuation is trimmed and CamelCase is folded into snake_case, so a
/// backticked or capitalised answer still yields a usable name. Anything that
/// is not a plausible identifier (question vocabulary, bare numbers, overlong
/// strings) is refused instead of being coerced: a refused suggestion keeps
/// the original spelling, which is always safe.
fn clean_name(answer: &str) -> Option<String> {
    let answer = match answer.split_once(char::is_whitespace) {
        Some((first, rest)) if first.eq_ignore_ascii_case("local") => rest,
        _ => answer,
    };
    let raw = answer
        .split_whitespace()
        .find(|t| t.chars().any(|c| c.is_ascii_alphabetic()))?;
    let raw = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    if raw.is_empty() {
        return None;
    }
    let mut name = String::with_capacity(raw.len() + 4);
    let mut prev_lower = false;
    for ch in raw.chars() {
        if ch.is_ascii_uppercase() {
            if prev_lower && !name.ends_with('_') {
                name.push('_');
            }
            name.push(ch.to_ascii_lowercase());
            prev_lower = false;
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            name.push(ch);
            prev_lower = true;
        } else if ch == '_' {
            if !name.is_empty() && !name.ends_with('_') {
                name.push('_');
            }
            prev_lower = false;
        } else {
            break;
        }
    }
    let name = name.trim_matches('_');
    if name.len() < 2 || name.len() > 40 {
        return None;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return None;
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) || STOPWORDS.contains(&name) {
        return None;
    }
    Some(name.to_string())
}

impl Namer for SlmNamer {
    fn suggest(&mut self, evidence: &Evidence) -> Option<String> {
        let description = description(evidence)?;
        let messages = Self::conversation(&description);
        let answer = self.complete(&messages, 8).ok()?;
        clean_name(&answer)
    }

    fn describe(&self) -> &'static str {
        "local model"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_name_accepts_identifiers_and_folds_camel_case() {
        assert_eq!(
            clean_name("players_service").as_deref(),
            Some("players_service")
        );
        assert_eq!(
            clean_name("`get_players_result`").as_deref(),
            Some("get_players_result")
        );
        assert_eq!(clean_name("LocalPlayer").as_deref(), Some("local_player"));
        assert_eq!(clean_name("GetName()").as_deref(), Some("get_name"));
        assert_eq!(
            clean_name("local player = player.LocalPlayer").as_deref(),
            Some("player")
        );
    }

    #[test]
    fn clean_name_refuses_noise() {
        assert_eq!(clean_name("0.35"), None);
        assert_eq!(clean_name("A good name would be `player`"), None);
        assert_eq!(clean_name("the"), None);
        assert_eq!(clean_name("local"), None);
        assert_eq!(clean_name("closure"), None);
        assert_eq!(clean_name("reads"), None);
        assert_eq!(clean_name(""), None);
    }

    #[test]
    fn description_names_the_value_and_its_uses() {
        let evidence = Evidence {
            initialised_from: vec!["game:GetService(\"Players\")".to_string()],
            member_reads: vec![".LocalPlayer".to_string()],
            ..Default::default()
        };
        let text = description(&evidence).expect("description");
        assert!(
            text.contains("stores the result of game:GetService(\"Players\")"),
            "{text}"
        );
        assert!(text.contains("reads .LocalPlayer"), "{text}");
    }

    #[test]
    fn conversation_ends_with_the_question() {
        let messages = SlmNamer::conversation("stores the result of 0.35");
        assert_eq!(messages.first().map(|m| m.0), Some("system"));
        let (role, question) = messages.last().expect("last message");
        assert_eq!(*role, "user");
        assert_eq!(question, "A local stores the result of 0.35.");
        assert_eq!(messages.len(), EXAMPLES.len() * 2 + 2);
    }

    #[test]
    fn one_line_collapses_whitespace_and_drops_nul() {
        assert_eq!(one_line(" a\n\tb  c\0d "), "a b c d");
    }
}
