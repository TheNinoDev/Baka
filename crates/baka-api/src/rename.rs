//! Explicit AI naming providers.
//!
//! Naming is not part of reconstruction. The workspace calls this module only
//! when the user presses the Renamer button, and the request contains the
//! provider the user configured. Local providers never leave the machine. A
//! hosted provider receives the same short evidence clause that a local model
//! receives: one local at a time, never the script as a whole, never a file
//! path and never previous answers. Keys are supplied per request from the
//! workspace settings and are never written by the engine.

use std::time::Duration;

use baka_rename::{describe, clean_name, conversation, Evidence, Namer};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ApiError;

/// Endpoint used when the provider is GROQ.
const GROQ_CHAT: &str = "https://api.groq.com/openai/v1/chat/completions";
const GROQ_MODELS: &str = "https://api.groq.com/openai/v1/models";
/// Endpoint used when the provider is OpenRouter.
const OPENROUTER_CHAT: &str = "https://openrouter.ai/api/v1/chat/completions";
const OPENROUTER_MODELS: &str = "https://openrouter.ai/api/v1/models";
/// The free router that OpenRouter keeps pointed at the currently fastest
/// available free model. It is preferred over pinning one free model.
const OPENROUTER_FREE: &str = "openrouter/free";

/// Provider settings sent with one explicit rename request.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RenameProvider {
    /// `local`, `local-gguf`, `groq`, `openrouter` or `custom`.
    pub kind: String,
    /// GGUF path for a local model, or the model id for a hosted provider.
    pub model: Option<String>,
    /// OpenAI-compatible chat completions endpoint for `custom`.
    pub endpoint: Option<String>,
    /// Key for a hosted provider. Sent only to that provider.
    pub key: Option<String>,
    /// Extra request headers for `custom`, one `Name: value` per line.
    pub headers: Option<String>,
    /// `auto`, `cpu` or `gpu` for a local model.
    pub device: Option<String>,
    /// CPU threads for a local model.
    pub threads: Option<usize>,
}

impl RenameProvider {
    fn kind(&self) -> &str {
        let kind = self.kind.trim();
        if kind.is_empty() {
            "local"
        } else {
            kind
        }
    }

    fn key(&self) -> Option<&str> {
        self.key.as_deref().map(str::trim).filter(|key| !key.is_empty())
    }

    fn model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
    }
}

/// A model reported by a hosted provider.
#[derive(Clone, Debug, serde::Serialize)]
pub struct RemoteModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
}

/// Result of asking a hosted provider which model would be used.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ModelSelection {
    pub provider: String,
    pub selected: String,
    pub models: Vec<RemoteModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Build the namer for one explicit rename request.
///
/// The caller runs this on a blocking worker: constructing a local model or
/// asking a hosted provider for its model list both take real time.
pub fn build_namer(provider: &RenameProvider) -> Result<Box<dyn Namer>, ApiError> {
    match provider.kind() {
        "local" | "local-embedded" | "embedded" => {
            let device = provider.device.as_deref().unwrap_or("auto");
            baka_core::local_namer(None, device, provider.threads).map_err(|message| {
                ApiError::new(
                    axum::http::StatusCode::CONFLICT,
                    "rename/local-unavailable",
                    message,
                )
            })
        }
        "local-gguf" | "gguf" => {
            let Some(model) = provider.model() else {
                return Err(ApiError::bad_request(
                    "rename/model",
                    "a local GGUF provider needs a model path",
                ));
            };
            let path = std::path::Path::new(model);
            let is_gguf = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.eq_ignore_ascii_case("gguf"))
                .unwrap_or(false);
            if !is_gguf {
                return Err(ApiError::bad_request(
                    "rename/model",
                    "a local naming model must be a .gguf file",
                ));
            }
            let device = provider.device.as_deref().unwrap_or("auto");
            baka_core::local_namer(Some(path), device, provider.threads).map_err(|message| {
                ApiError::new(
                    axum::http::StatusCode::CONFLICT,
                    "rename/local-unavailable",
                    message,
                )
            })
        }
        "groq" => HttpNamer::new(RemoteKind::Groq, provider),
        "openrouter" => HttpNamer::new(RemoteKind::OpenRouter, provider),
        "custom" => HttpNamer::new(RemoteKind::Custom, provider),
        other => Err(ApiError::bad_request(
            "rename/provider",
            format!("unknown naming provider '{other}'"),
        )),
    }
}

/// Ask a hosted provider which model would be selected, without naming.
pub fn select_models(provider: &RenameProvider) -> Result<ModelSelection, ApiError> {
    match provider.kind() {
        "groq" => select(RemoteKind::Groq, provider),
        "openrouter" => select(RemoteKind::OpenRouter, provider),
        "custom" => {
            let endpoint = provider.endpoint.as_deref().unwrap_or("").trim();
            if endpoint.is_empty() {
                return Err(ApiError::bad_request(
                    "rename/endpoint",
                    "a custom provider needs an endpoint",
                ));
            }
            Ok(ModelSelection {
                provider: "custom".into(),
                selected: provider.model().unwrap_or("").to_string(),
                models: Vec::new(),
                note: Some("Custom providers choose their own models.".into()),
            })
        }
        "local" | "local-embedded" | "embedded" => Ok(ModelSelection {
            provider: "local".into(),
            selected: provider.model().unwrap_or("").to_string(),
            models: Vec::new(),
            note: Some("The local provider uses the embedded model or the selected GGUF file.".into()),
        }),
        "local-gguf" | "gguf" => Ok(ModelSelection {
            provider: "local-gguf".into(),
            selected: provider.model().unwrap_or("").to_string(),
            models: Vec::new(),
            note: None,
        }),
        other => Err(ApiError::bad_request(
            "rename/provider",
            format!("unknown naming provider '{other}'"),
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteKind {
    Groq,
    OpenRouter,
    Custom,
}

impl RemoteKind {
    fn label(self) -> &'static str {
        match self {
            RemoteKind::Groq => "GROQ",
            RemoteKind::OpenRouter => "OpenRouter",
            RemoteKind::Custom => "custom endpoint",
        }
    }
}

/// Namer that asks one OpenAI-compatible chat endpoint per local.
struct HttpNamer {
    kind: RemoteKind,
    client: reqwest::blocking::Client,
    endpoint: String,
    key: Option<String>,
    headers: Vec<(String, String)>,
    model: String,
    error: Option<String>,
}

impl HttpNamer {
    fn new(kind: RemoteKind, provider: &RenameProvider) -> Result<Box<dyn Namer>, ApiError> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| ApiError::internal(format!("http client: {e}")))?;
        let (endpoint, model) = if kind == RemoteKind::Custom {
            let endpoint = provider.endpoint.as_deref().unwrap_or("").trim().to_string();
            if endpoint.is_empty() {
                return Err(ApiError::bad_request(
                    "rename/endpoint",
                    "a custom provider needs an endpoint",
                ));
            }
            if !endpoint.starts_with("https://") && !endpoint.starts_with("http://localhost") {
                return Err(ApiError::bad_request(
                    "rename/endpoint",
                    "the endpoint must use https:// (http://localhost is allowed)",
                ));
            }
            let model = provider.model().unwrap_or("").to_string();
            if model.is_empty() {
                return Err(ApiError::bad_request(
                    "rename/model",
                    "a custom provider needs a model id",
                ));
            }
            (endpoint, model)
        } else {
            let label = kind.label();
            let key = provider.key().ok_or_else(|| {
                ApiError::bad_request(
                    "rename/key",
                    format!("{label} needs an API key; add one in Settings → AI"),
                )
            })?;
            let model = match provider.model() {
                Some(model) => model.to_string(),
                None => pick_model(kind, &client, Some(key))?,
            };
            let endpoint = match kind {
                RemoteKind::Groq => GROQ_CHAT,
                RemoteKind::OpenRouter => OPENROUTER_CHAT,
                RemoteKind::Custom => unreachable!(),
            };
            (endpoint.to_string(), model)
        };
        let headers = match kind {
            RemoteKind::Custom => parse_headers(provider.headers.as_deref())?,
            _ => Vec::new(),
        };
        Ok(Box::new(Self {
            kind,
            client,
            endpoint,
            key: provider.key().map(str::to_string),
            headers,
            model,
            error: None,
        }))
    }

    fn complete(&mut self, messages: &[(&str, String)]) -> Result<String, String> {
        let messages: Vec<Value> = messages
            .iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect();
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "max_tokens": 64,
            "temperature": 0,
        });
        if self.kind == RemoteKind::OpenRouter {
            // Ask the router for the fastest provider and suppress reasoning
            // so a reasoning model cannot spend the whole token budget before
            // it writes an answer.
            body["provider"] = json!({ "sort": "latency" });
            body["reasoning"] = json!({ "enabled": false });
        }
        let mut request = self
            .client
            .post(&self.endpoint)
            .header("Content-Type", "application/json");
        if let Some(key) = &self.key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        if self.kind == RemoteKind::OpenRouter {
            request = request
                .header("HTTP-Referer", "https://github.com/TheNinoDev/Baka")
                .header("X-Title", "BAKA");
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let response = request
            .json(&body)
            .send()
            .map_err(|e| format!("request to {}: {e}", self.endpoint))?;
        let status = response.status();
        let text = response.text().map_err(|e| format!("read response: {e}"))?;
        if !status.is_success() {
            let excerpt: String = text.chars().take(400).collect();
            return Err(format!("{} returned HTTP {status}: {excerpt}", self.kind.label()));
        }
        let payload: Value =
            serde_json::from_str(&text).map_err(|e| format!("decode response: {e}"))?;
        let content = payload
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"));
        match content {
            Some(Value::String(text)) => Ok(text.trim().to_string()),
            Some(Value::Array(parts)) => {
                let text = parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" ");
                if text.trim().is_empty() {
                    return Err(format!("{} returned an empty message", self.kind.label()));
                }
                Ok(text.trim().to_string())
            }
            _ => Err(format!(
                "{} returned no message content; the selected model may not be a chat model",
                self.kind.label()
            )),
        }
    }
}

impl Namer for HttpNamer {
    fn suggest(&mut self, evidence: &Evidence) -> Option<String> {
        let description = describe(evidence)?;
        let messages = conversation(&description);
        match self.complete(&messages) {
            Ok(answer) => clean_name(&answer),
            Err(error) => {
                if self.error.is_none() {
                    self.error = Some(error);
                }
                None
            }
        }
    }

    fn describe(&self) -> &'static str {
        self.kind.label()
    }

    fn model(&self) -> Option<String> {
        Some(self.model.clone())
    }

    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

/// Parse `Name: value` header lines for a custom provider.
fn parse_headers(raw: Option<&str>) -> Result<Vec<(String, String)>, ApiError> {
    let mut headers = Vec::new();
    for line in raw.unwrap_or("").lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ApiError::bad_request(
                "rename/headers",
                format!("header line '{line}' is not in 'Name: value' form"),
            ));
        };
        let name = name.trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(ApiError::bad_request(
                "rename/headers",
                format!("invalid header name '{name}'"),
            ));
        }
        headers.push((name.to_string(), value.trim().to_string()));
    }
    Ok(headers)
}

fn select(kind: RemoteKind, provider: &RenameProvider) -> Result<ModelSelection, ApiError> {
    let label = kind.label();
    let key = provider.key().ok_or_else(|| {
        ApiError::bad_request(
            "rename/key",
            format!("{label} needs an API key; add one in Settings → AI"),
        )
    })?;
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| ApiError::internal(format!("http client: {e}")))?;
    let models = fetch_models(kind, &client, key)?;
    let selected = match provider.model() {
        Some(model) => model.to_string(),
        None => pick_from(kind, &models).ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "rename/models",
                format!("{label} reported no usable chat model"),
            )
        })?,
    };
    Ok(ModelSelection {
        provider: kind.label().to_ascii_lowercase(),
        selected,
        models,
        note: match kind {
            RemoteKind::Groq => Some("Fastest usable model on the current key.".into()),
            RemoteKind::OpenRouter => Some(
                "Free router: OpenRouter picks the current free model with the lowest latency."
                    .into(),
            ),
            RemoteKind::Custom => None,
        },
    })
}

fn pick_model(
    kind: RemoteKind,
    client: &reqwest::blocking::Client,
    key: Option<&str>,
) -> Result<String, ApiError> {
    let key = key.ok_or_else(|| {
        ApiError::bad_request("rename/key", format!("{} needs an API key", kind.label()))
    })?;
    let models = fetch_models(kind, client, key)?;
    pick_from(kind, &models).ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            "rename/models",
            format!("{} reported no usable chat model", kind.label()),
        )
    })
}

fn fetch_models(
    kind: RemoteKind,
    client: &reqwest::blocking::Client,
    key: &str,
) -> Result<Vec<RemoteModel>, ApiError> {
    let url = match kind {
        RemoteKind::Groq => GROQ_MODELS,
        RemoteKind::OpenRouter => OPENROUTER_MODELS,
        RemoteKind::Custom => {
            return Err(ApiError::bad_request(
                "rename/models",
                "a custom provider does not expose a model list",
            ))
        }
    };
    let response = client
        .get(url)
        .header("Authorization", format!("Bearer {key}"))
        .send()
        .map_err(|e| {
            ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "rename/models",
                format!("{} models request failed: {e}", kind.label()),
            )
        })?;
    let status = response.status();
    let text = response.text().map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            "rename/models",
            format!("{} models response: {e}", kind.label()),
        )
    })?;
    if !status.is_success() {
        let excerpt: String = text.chars().take(300).collect();
        return Err(ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            "rename/models",
            format!("{} models request returned HTTP {status}: {excerpt}", kind.label()),
        ));
    }
    let payload: Value = serde_json::from_str(&text).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            "rename/models",
            format!("{} models response is not JSON: {e}", kind.label()),
        )
    })?;
    let data = payload
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "rename/models",
                format!("{} models response has no data array", kind.label()),
            )
        })?;
    let mut models = Vec::new();
    for entry in data {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if entry.get("active").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if !is_chat_model(kind, entry, id) {
            continue;
        }
        let context = entry
            .get("context_window")
            .and_then(Value::as_u64)
            .or_else(|| entry.get("context_length").and_then(Value::as_u64));
        let name = entry.get("name").and_then(Value::as_str).map(str::to_string);
        models.push(RemoteModel {
            id: id.to_string(),
            name,
            context,
        });
    }
    Ok(models)
}

fn is_chat_model(kind: RemoteKind, entry: &Value, id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    const REJECTED: &[&str] = &[
        "whisper",
        "guard",
        "orpheus",
        "tts",
        "embed",
        "moderation",
        "rerank",
        "safeguard",
    ];
    if REJECTED.iter().any(|word| lower.contains(word)) {
        return false;
    }
    match kind {
        RemoteKind::OpenRouter => {
            let free = entry
                .get("pricing")
                .map(|pricing| {
                    pricing.get("prompt").and_then(Value::as_str) == Some("0")
                        && pricing.get("completion").and_then(Value::as_str) == Some("0")
                })
                .unwrap_or(false);
            if !free {
                return false;
            }
            let text = entry
                .get("architecture")
                .and_then(|architecture| architecture.get("output_modalities"))
                .and_then(Value::as_array)
                .map(|modalities| modalities.iter().any(|m| m.as_str() == Some("text")))
                .unwrap_or(true);
            text
        }
        _ => true,
    }
}

fn pick_from(kind: RemoteKind, models: &[RemoteModel]) -> Option<String> {
    match kind {
        RemoteKind::OpenRouter => {
            if models.iter().any(|model| model.id == OPENROUTER_FREE) {
                return Some(OPENROUTER_FREE.to_string());
            }
            models
                .iter()
                .max_by_key(|model| model.context.unwrap_or(0))
                .map(|model| model.id.clone())
        }
        _ => {
            // A short list of fast, instruction-following chat models. The
            // provider's own list decides which of them currently exists; no
            // model is requested just because it was once published.
            const PREFERRED: &[&str] = &[
                "qwen/qwen3.8-27b",
                "allam-2-7b",
                "openai/gpt-oss-20b",
                "openai/gpt-oss-120b",
                "llama-3.1-8b-instant",
                "llama-3.3-70b-versatile",
            ];
            for id in PREFERRED {
                if models.iter().any(|model| model.id == *id) {
                    return Some((*id).to_string());
                }
            }
            models
                .iter()
                .min_by_key(|model| model.context.unwrap_or(u64::MAX))
                .map(|model| model.id.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_lines_are_parsed_and_validated() {
        let headers = parse_headers(Some("X-Title: BAKA\nAuthorization: Bearer x")).unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[0].0, "X-Title");
        assert!(parse_headers(Some("no colon")).is_err());
        assert!(parse_headers(Some("bad name: x")).is_err());
    }

    #[test]
    fn openrouter_prefers_the_free_router() {
        let models = vec![
            RemoteModel {
                id: "some/free".into(),
                name: None,
                context: Some(1000),
            },
            RemoteModel {
                id: OPENROUTER_FREE.into(),
                name: None,
                context: Some(10),
            },
        ];
        assert_eq!(pick_from(RemoteKind::OpenRouter, &models).as_deref(), Some(OPENROUTER_FREE));
    }

    #[test]
    fn groq_prefers_a_known_fast_chat_model() {
        let models = vec![
            RemoteModel {
                id: "openai/gpt-oss-120b".into(),
                name: None,
                context: Some(131072),
            },
            RemoteModel {
                id: "allam-2-7b".into(),
                name: None,
                context: Some(4096),
            },
        ];
        assert_eq!(pick_from(RemoteKind::Groq, &models).as_deref(), Some("allam-2-7b"));
    }
}
