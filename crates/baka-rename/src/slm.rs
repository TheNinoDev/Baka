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

use std::io::Write;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Instant;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaChatTemplate, LlamaModel};

use crate::prompt::{clean_name, conversation, describe};
use crate::{Evidence, Namer};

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

    // Android cannot write to the process temporary directory, so the shell
    // points BAKA_MODEL_CACHE at the application cache before the first
    // rename request. The variable is optional everywhere else.
    let directory = std::env::var_os("BAKA_MODEL_CACHE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("baka-naming-model"));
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
    model_label: String,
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
        // or mistyped model file must be reported, never panic the process.
        if !config.model.is_file() {
            return Err(format!(
                "model file does not exist: {}",
                config.model.display()
            ));
        }
        let mut backend = LlamaBackend::init().map_err(|e| format!("llama.cpp init failed: {e}"))?;
        backend.void_logs();
        let devices = llama_cpp_2::list_llama_ggml_backend_devices();
        let gpu = pick_accelerator(&devices);
        let (offload, device_used) = match config.device {
            Device::Cpu => (false, "cpu".to_string()),
            Device::Gpu => match gpu {
                Some(d) => (true, device_label(d)),
                None => return Err("no Vulkan accelerator found; choose the CPU device in Settings → AI".to_string()),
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
            model_label: config.model.display().to_string(),
        };
        // The desktop window runs without a console, so stderr may be a closed
        // handle. A diagnostic line must never abort a rename; ignore write
        // errors instead of panicking through `eprintln!`.
        let _ = writeln!(
            std::io::stderr(),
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

/// Prefer a dedicated GPU over an integrated one, then the device with the most
/// free memory. Only real accelerator device types are considered; a backend
/// name alone (BLAS, RPC) is not proof of an accelerator.
fn pick_accelerator(
    devices: &[llama_cpp_2::LlamaBackendDevice],
) -> Option<&llama_cpp_2::LlamaBackendDevice> {
    use llama_cpp_2::LlamaBackendDeviceType;
    devices
        .iter()
        .filter(|d| {
            matches!(
                d.device_type,
                LlamaBackendDeviceType::Gpu
                    | LlamaBackendDeviceType::Accelerator
                    | LlamaBackendDeviceType::IntegratedGpu
            )
        })
        .max_by_key(|d| {
            let rank = match d.device_type {
                LlamaBackendDeviceType::Gpu => 2u8,
                LlamaBackendDeviceType::Accelerator => 1,
                _ => 0,
            };
            (rank, d.memory_free)
        })
}

impl Namer for SlmNamer {
    fn suggest(&mut self, evidence: &Evidence) -> Option<String> {
        let description = describe(evidence)?;
        let messages = conversation(&description);
        let answer = self.complete(&messages, 8).ok()?;
        clean_name(&answer)
    }

    fn describe(&self) -> &'static str {
        "local model"
    }

    fn model(&self) -> Option<String> {
        Some(self.model_label.clone())
    }

    fn device(&self) -> Option<String> {
        Some(self.device_used.clone())
    }
}
