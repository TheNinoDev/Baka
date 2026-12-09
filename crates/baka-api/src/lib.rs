//! Headless HTTP API for the BAKA engine.
//!
//! The same JSON contract backs the CLI, the desktop workspace and any
//! integration. Long jobs run on worker threads and report progress through a
//! server-sent-event stream, so the interface stays responsive while a large
//! script is being reconstructed.

mod jobs;
#[cfg(feature = "slm")]
mod rename;
mod share;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use baka_core::{CancelToken, EngineOptions, Progress};
use baka_fetch::{FetchConfig, FetchError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use jobs::{JobRequest, JobStore};

#[cfg(feature = "dev")]
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");
#[cfg(not(feature = "dev"))]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_BIND: &str = "127.0.0.1:8787";

/// The app is installed as a package, not started from a replaceable
/// executable, so the in-app self-update routes are refused and the workspace
/// hides their controls. The value is a compile-time constant.
const PACKAGED_BUILD: bool = cfg!(any(target_os = "android", target_os = "ios"));

/// How many synchronous engine requests may run at once. Each one is a CPU
/// bound blocking task with a step budget, so an unbounded number of concurrent
/// requests would exhaust both the blocking pool and memory. Jobs have their
/// own, smaller worker pool.
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 4;

/// Wall-clock limit for one synchronous engine request. The engine is bounded
/// by its step budget as well, but a caller must never wait forever: a request
/// that exceeds the limit receives `504 server/timeout` and a cooperative run
/// is asked to stop at its next stage boundary.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

/// Window operations the desktop shell provides to the workspace.
///
/// The workspace is also served by the headless API, so the desktop window is
/// optional: without a host the window routes report a browser session and the
/// chrome hides its window controls. Implementations must be safe to call from
/// a request worker thread.
pub trait WindowHost: Send + Sync {
    fn minimize(&self);
    fn toggle_maximize(&self);
    fn is_maximized(&self) -> bool;
    fn close(&self);
    fn start_drag(&self);
    /// Native GGUF picker. `None` when the platform has no picker or the user
    /// cancelled; the selected path must still name a `.gguf` file.
    fn pick_gguf(&self) -> Option<String> {
        None
    }
    /// Open an `https` link in the system browser. The caller has already
    /// restricted the host (see `external_url_allowed`); an implementation
    /// returns `false` when no browser could be started.
    fn open_external(&self, _url: &str) -> bool {
        false
    }
}

#[derive(Clone)]
pub struct AppState {
    started: Instant,
    jobs: JobStore,
    requests: Arc<AtomicU64>,
    engine: Arc<Semaphore>,
    window: Option<Arc<dyn WindowHost>>,
    /// When set, every API route except health requires this bearer token.
    token: Option<Arc<str>>,
    /// `None` waits indefinitely; the CLI disables the limit with
    /// `--timeout-seconds 0`.
    request_timeout: Option<Duration>,
}

impl AppState {
    pub fn new() -> Self {
        Self::with_concurrency(DEFAULT_MAX_CONCURRENT_REQUESTS)
    }

    /// Build state with a fixed engine concurrency. A value of zero rejects
    /// every engine request with `429`; it exists for tests and for
    /// embeddings that run the engine elsewhere.
    pub fn with_concurrency(max_concurrent: usize) -> Self {
        Self {
            started: Instant::now(),
            jobs: JobStore::new(),
            requests: Arc::new(AtomicU64::new(0)),
            engine: Arc::new(Semaphore::new(max_concurrent)),
            window: None,
            token: None,
            request_timeout: Some(DEFAULT_REQUEST_TIMEOUT),
        }
    }

    /// Attach the native window once it exists.
    pub fn with_window(mut self, window: Arc<dyn WindowHost>) -> Self {
        self.window = Some(window);
        self
    }

    /// Require `Authorization: Bearer <token>` on every API route except
    /// `/health`. An empty or whitespace-only token disables authentication,
    /// so a missing environment variable cannot silently lock out the caller
    /// with an unusable empty secret.
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty())
            .map(Arc::from);
        self
    }

    /// Override the server-side wall-clock limit for one engine request.
    pub fn with_request_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Reserve one engine slot without waiting. Refusing with `429` is better
    /// than queueing an unbounded number of blocking tasks.
    fn engine_permit(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.engine.clone().try_acquire_owned().map_err(|_| {
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "server/busy",
                "the engine is busy with the maximum number of concurrent requests; retry shortly",
            )
        })
    }

    /// Wait for one blocking engine task under the server wall-clock limit.
    ///
    /// The semaphore permit is owned by the worker closure, not by this
    /// future: a timed-out response therefore cannot free a slot while the
    /// engine is still using it. `cancel` is signalled on timeout so a
    /// cooperative run stops at its next stage boundary.
    async fn join_engine<T: Send + 'static>(
        &self,
        handle: tokio::task::JoinHandle<T>,
        cancel: Option<&CancelToken>,
        label: &str,
    ) -> Result<T, ApiError> {
        let Some(limit) = self.request_timeout else {
            return handle
                .await
                .map_err(|error| ApiError::internal(format!("{label} worker failed: {error}")));
        };
        let timeout_error = |cancel: Option<&CancelToken>| {
            if let Some(cancel) = cancel {
                cancel.cancel();
                return ApiError::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "server/timeout",
                    format!(
                        "the request exceeded the server limit of {} s and was cancelled at the next stage boundary",
                        limit.as_secs_f64()
                    ),
                );
            }
            ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "server/timeout",
                format!(
                    "the request exceeded the server limit of {} s; the engine stage that already started may still finish",
                    limit.as_secs_f64()
                ),
            )
        };
        // Tokio polls the worker before the deadline, so a zero limit could
        // still return the result of a worker that happened to finish first.
        // A zero limit means no time at all, so report the timeout directly.
        if limit.is_zero() {
            return Err(timeout_error(cancel));
        }
        match tokio::time::timeout(limit, handle).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                Err(ApiError::internal(format!("{label} worker failed: {error}")))
            }
            Err(_) => Err(timeout_error(cancel)),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

/// Compare two secrets without an early exit on the first differing byte.
/// Length is not secret: the expected token's length is a server property.
fn token_matches(supplied: &[u8], expected: &[u8]) -> bool {
    if supplied.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in supplied.iter().zip(expected) {
        difference |= left ^ right;
    }
    difference == 0
}

fn unauthorized(code: &str, message: &str) -> Response {
    let mut response = ApiError::new(StatusCode::UNAUTHORIZED, code, message).into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// Bearer-token gate for the API router. `/health` stays open so a supervisor
/// can probe liveness without a secret; every other route, including unknown
/// ones, needs the token when one is configured.
async fn require_token(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(expected) = state.token.as_deref() else {
        return next.run(request).await;
    };
    let path = request.uri().path();
    if path == "/health" || path == "/api/v1/health" {
        return next.run(request).await;
    }
    let supplied = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, token) = value.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| token.trim().as_bytes())
        });
    // Decide before moving the request into the inner service: the byte slice
    // borrows the header map, so the borrow must end here.
    let denial = match supplied {
        Some(token) if token_matches(token, expected.as_bytes()) => None,
        Some(_) => Some((
            "auth/invalid",
            "the bearer token does not match the server token",
        )),
        None => Some((
            "auth/required",
            "this server requires 'Authorization: Bearer <token>'",
        )),
    };
    match denial {
        None => next.run(request).await,
        Some((code, message)) => unauthorized(code, message),
    }
}

/// Build the complete router, including the embedded workspace.
pub fn router() -> Router {
    let state = AppState::new();
    router_with_state(state)
}

pub fn router_with_state(state: AppState) -> Router {
    let auth = state.clone();
    let api = Router::new()
        .route("/health", get(health))
        .route("/capabilities", get(capabilities))
        .route("/update", get(update_check))
        .route("/update/apply", post(update_apply))
        .route("/deobfuscate", post(deobfuscate))
        .route("/analyze", post(analyze))
        .route("/verify", post(verify))
        .route("/run", post(run))
        .route("/fetch", post(fetch_url))
        .route("/window", get(window_state))
        .route("/window/minimize", post(window_minimize))
        .route("/window/maximize", post(window_toggle_maximize))
        .route("/window/close", post(window_close))
        .route("/window/drag", post(window_drag))
        .route("/window/pick-model", post(window_pick_model))
        .route("/window/open", post(window_open))
        .route("/share", post(share_paste))
        .route("/jobs", post(create_job))
        .route("/jobs/{id}", get(job_status))
        .route("/jobs/{id}/events", get(job_events))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024));

    #[cfg(feature = "slm")]
    let api = api
        .route("/rename", post(rename_source))
        .route("/rename/models", post(rename_models));

    // The gate is applied last so it covers every API route, including the
    // optional Renamer routes added above and the JSON 404 fallback.
    let api = api.layer(axum::middleware::from_fn_with_state(auth, require_token));

    Router::new()
        .nest("/api/v1", api)
        .route("/", get(index))
        .route("/{*path}", get(asset))
        .with_state(state)
}

/// Serve the API until the future is cancelled.
pub async fn serve(addr: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    serve_with(addr, || {}).await
}

/// Serve the API and call `on_ready` once the listener is bound.
///
/// The CLI confirms a self-update from that callback, so the previous image is
/// kept until the replacement can actually accept connections.
pub async fn serve_with(
    addr: &str,
    on_ready: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    serve_with_state(addr, AppState::new(), on_ready).await
}

/// Serve with caller-provided state, such as a token or a request timeout.
pub async fn serve_with_state(
    addr: &str,
    state: AppState,
    on_ready: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_listener_with_state(listener, state, on_ready).await
}

/// Bind on a caller-chosen listener, useful for tests with an ephemeral port.
pub async fn serve_listener(
    listener: tokio::net::TcpListener,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    serve_listener_with(listener, || {}).await
}

/// Serve on an already bound listener and call `on_ready` before serving.
pub async fn serve_listener_with(
    listener: tokio::net::TcpListener,
    on_ready: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    serve_listener_with_state(listener, AppState::new(), on_ready).await
}

/// Serve on an already bound listener with caller-provided state.
///
/// The desktop shell uses this to attach its window controls. The state owns
/// the job store and the engine concurrency limit, so callers should build it
/// once per server.
pub async fn serve_listener_with_state(
    listener: tokio::net::TcpListener,
    state: AppState,
    on_ready: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let local = listener.local_addr()?;
    eprintln!("BAKA listening on http://{local}");
    on_ready();
    // Connect info is required by the update endpoint: it checks the peer
    // address, not just a client-supplied Host header.
    axum::serve(
        listener,
        router_with_state(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

async fn api_not_found() -> ApiError {
    ApiError::not_found("api/unknown", "no such API endpoint")
}

async fn index() -> Response {
    asset_response(&baka_ui::INDEX)
}

async fn asset(Path(path): Path<String>) -> Response {
    if path.starts_with("api/") {
        return ApiError::not_found("api/unknown", "no such API endpoint").into_response();
    }
    match baka_ui::find(&path) {
        Some(asset) => asset_response(asset),
        // Single-page application: unknown paths render the workspace.
        None => asset_response(&baka_ui::INDEX),
    }
}

fn asset_response(asset: &baka_ui::Asset) -> Response {
    let mut response = Body::from(Bytes::from_static(asset.body)).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(asset.mime));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    // The workspace displays untrusted scripts. Lock the document down: no
    // external resources, no framing, no inline script and no referrer leaks.
    response.headers_mut().insert(
        header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response.headers_mut().insert(
        header::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    response
}

// -- shared request types ----------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct OptionsRequest {
    pub mode: Option<String>,
    pub dialect: Option<String>,
    pub verify: Option<bool>,
    pub differential: Option<bool>,
    pub analysis: Option<bool>,
    pub indent: Option<usize>,
    pub blank_lines: Option<bool>,
    /// Keep Luau type annotations in the emitted source.
    pub emit_types: Option<bool>,
    pub max_rounds: Option<u32>,
    pub evaluate_calls: Option<bool>,
    pub inline: Option<bool>,
    pub unroll: Option<bool>,
    pub handler_summary: Option<bool>,
    pub whole_program: Option<bool>,
    pub closed_region: Option<bool>,
    pub fallback_on_mismatch: Option<bool>,
    pub compare_profiles: Option<usize>,
    pub max_steps: Option<u64>,
    /// Wall-clock limit in milliseconds for one differential verification run.
    pub verify_case_ms: Option<u64>,
    /// `off`, `summary` or `full`; applies to `/run` only.
    pub trace: Option<String>,
    /// Maximum number of trace events kept.
    pub trace_cap: Option<usize>,
    /// Run the dynamic loader probe during reconstruction.
    pub dynamic: Option<bool>,
    /// Reconstruct captured loaded code this many levels deep (0-4). Zero
    /// reports the captured text as evidence only.
    pub dynamic_depth: Option<u32>,
    /// `game.PlaceId` in the probe and verification sandbox.
    pub place_id: Option<i64>,
    /// `game.GameId` in the probe and verification sandbox.
    pub game_id: Option<i64>,
}

impl OptionsRequest {
    pub fn to_engine(&self) -> Result<EngineOptions, ApiError> {
        let mut options = EngineOptions::default();
        if let Some(mode) = &self.mode {
            options.output_mode = match mode.to_ascii_lowercase().as_str() {
                "faithful" => baka_codegen::OutputMode::Faithful,
                "clean" => baka_codegen::OutputMode::Clean,
                "aggressive" => baka_codegen::OutputMode::Aggressive,
                "analysis" => baka_codegen::OutputMode::Analysis,
                other => {
                    return Err(ApiError::bad_request(
                        "options/mode",
                        format!("unknown output mode '{other}'"),
                    ))
                }
            };
        }
        if let Some(dialect) = &self.dialect {
            options.dialect = match dialect.to_ascii_lowercase().as_str() {
                "match-input" | "match" | "auto" => baka_codegen::Dialect::MatchInput,
                "lua" => baka_codegen::Dialect::Lua,
                "luau" => baka_codegen::Dialect::Luau,
                other => {
                    return Err(ApiError::bad_request(
                        "options/dialect",
                        format!("unknown dialect '{other}'"),
                    ))
                }
            };
        }
        if let Some(v) = self.verify {
            options.verify = v;
        }
        if let Some(v) = self.differential {
            options.differential = v;
        }
        if let Some(v) = self.analysis {
            options.analysis = v;
        }
        if let Some(v) = self.indent {
            if !(1..=8).contains(&v) {
                return Err(ApiError::bad_request("options/indent", "indent must be between 1 and 8"));
            }
            options.indent = v;
        }
        if let Some(v) = self.blank_lines {
            options.blank_lines = v;
        }
        if let Some(v) = self.emit_types {
            options.emit_types = v;
        }
        if let Some(v) = self.max_rounds {
            options.transform.max_rounds = v.clamp(1, 64);
        }
        if let Some(v) = self.evaluate_calls {
            options.transform.evaluate_calls = v;
        }
        if let Some(v) = self.inline {
            options.transform.inlining = v;
        }
        if let Some(v) = self.unroll {
            options.transform.unroll = v;
        }
        if let Some(v) = self.handler_summary {
            options.transform.handler_summary = v;
        }
        if let Some(v) = self.whole_program {
            options.transform.whole_program = v;
        }
        if let Some(v) = self.closed_region {
            options.transform.closed_region = v;
        }
        if let Some(v) = self.fallback_on_mismatch {
            options.fallback_on_mismatch = v;
        }
        if let Some(v) = self.compare_profiles {
            options.compare_profiles = v.clamp(1, 16);
        }
        if let Some(v) = self.max_steps {
            options.max_steps = v.clamp(1_000, 500_000_000);
        }
        if let Some(v) = self.verify_case_ms {
            options.verify_case_ms = v.clamp(100, 60_000);
        }
        if let Some(v) = &self.trace {
            options.trace = match v.to_ascii_lowercase().as_str() {
                "off" => baka_runtime::TraceLevel::Off,
                "summary" => baka_runtime::TraceLevel::Summary,
                "full" => baka_runtime::TraceLevel::Full,
                other => {
                    return Err(ApiError::bad_request(
                        "options/trace",
                        format!("unknown trace level '{other}'"),
                    ))
                }
            };
        }
        if let Some(v) = self.trace_cap {
            options.trace_cap = v.clamp(64, 2_000_000);
        }
        if let Some(v) = self.dynamic {
            options.dynamic = v;
        }
        if let Some(v) = self.dynamic_depth {
            options.dynamic_depth = v.min(baka_core::MAX_DYNAMIC_RECOVERY_DEPTH);
        }
        if let Some(v) = self.place_id {
            options.place_id = v.max(0);
        }
        if let Some(v) = self.game_id {
            options.game_id = v.max(0);
        }
        Ok(options)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SourceRequest {
    pub source: Option<String>,
    pub url: Option<String>,
    pub filename: Option<String>,
    pub options: OptionsRequest,
}

impl SourceRequest {
    /// Resolve the source text, fetching a URL off the async reactor.
    pub async fn resolve(&self) -> Result<String, ApiError> {
        if self.source.is_some() && self.url.is_some() {
            return Err(ApiError::bad_request(
                "request/ambiguous",
                "supply either 'source' or 'url', not both",
            ));
        }
        if let Some(source) = &self.source {
            return Ok(source.clone());
        }
        if let Some(url) = &self.url {
            let url = url.clone();
            let doc = tokio::task::spawn_blocking(move || baka_fetch::fetch(&url, &FetchConfig::default()))
                .await
                .map_err(|e| ApiError::internal(format!("fetch task failed: {e}")))?
                .map_err(ApiError::from_fetch)?;
            return Ok(doc.source);
        }
        Err(ApiError::bad_request("request/source", "either 'source' or 'url' is required"))
    }
}

// -- handlers ----------------------------------------------------------------

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "status": "ok",
        "version": VERSION,
        "engine": "baka",
        "uptime_ms": state.started.elapsed().as_millis() as u64,
        "requests": state.requests.load(Ordering::Relaxed),
        "auth_required": state.token.is_some(),
        "request_timeout_ms": state.request_timeout.map(|limit| limit.as_millis() as u64),
        "features": {
            "renamer": cfg!(any(feature = "slm-embedded", feature = "slm-embedded-cpu")),
            "desktop": state.window.is_some(),
            "mobile": PACKAGED_BUILD,
        },
    }))
}

async fn capabilities() -> Json<serde_json::Value> {
    Json(json!({
        "version": VERSION,
        "formats": baka_core::capabilities::FORMATS,
        "capabilities": baka_core::capabilities::matrix(),
        "notes": baka_core::capabilities::honesty_notes(),
        "limits": {
            "max_source_bytes": 32 * 1024 * 1024,
            "max_request_bytes": 64 * 1024 * 1024,
            "max_fetch_bytes": 8 * 1024 * 1024,
        }
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UpdateQuery {
    /// Ignore the on-disk cache and ask GitHub now. Accepts `1`, `true` or
    /// `yes`, because the workspace and hand-written requests spell it
    /// differently.
    force: Option<String>,
}

async fn update_check(
    Query(query): Query<UpdateQuery>,
) -> Result<Json<baka_update::UpdateStatus>, ApiError> {
    if PACKAGED_BUILD {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "update/unsupported",
            "mobile builds are updated by installing a newer app package",
        ));
    }
    let force = query
        .force
        .as_deref()
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if !force && std::env::var_os("BAKA_NO_UPDATE_CHECK").is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "update/disabled",
            "automatic update checks are disabled by BAKA_NO_UPDATE_CHECK",
        ));
    }
    let status = tokio::task::spawn_blocking(move || {
        if force {
            baka_update::check_with(VERSION, Duration::from_secs(20))
        } else {
            baka_update::check_cached_with(
                VERSION,
                baka_update::CACHE_TTL,
                baka_update::NOTICE_TIMEOUT,
            )
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("update worker failed: {e}")))?
    .map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "update/unavailable",
            e.to_string(),
        )
    })?;
    Ok(Json(status))
}

/// Serialises installs within this server process. The install itself also
/// takes an on-disk lock, so a concurrent `BAKA update` in a terminal cannot
/// swap the same image.
static UPDATE_APPLYING: AtomicBool = AtomicBool::new(false);

struct UpdateGuard;

impl Drop for UpdateGuard {
    fn drop(&mut self) {
        UPDATE_APPLYING.store(false, Ordering::SeqCst);
    }
}

/// Extract the host from an `authority` (`host`, `host:port`, `[v6]:port`).
fn authority_host(authority: &str) -> Option<&str> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        return Some(&rest[..end]);
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// A Host header is accepted for loopback names, loopback IP literals, and
/// explicit host names from `BAKA_ALLOWED_HOST`.
///
/// This is what stops DNS rebinding: after a hostile name resolves to
/// 127.0.0.1 the browser still sends `Host: hostile.test`, and no CORS
/// preflight is involved because the page believes it is same-origin.
fn host_is_allowed(authority: &str) -> bool {
    let Some(host) = authority_host(authority) else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
    {
        return true;
    }
    std::env::var("BAKA_ALLOWED_HOST")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|allowed| !allowed.is_empty())
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
}

fn origin_matches(origin: &str, host_header: &str) -> bool {
    let Some((_, authority)) = origin.split_once("://") else {
        return false;
    };
    let authority = authority.split('/').next().unwrap_or(authority);
    authority.eq_ignore_ascii_case(host_header.trim())
}

async fn update_apply(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    if PACKAGED_BUILD {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "update/unsupported",
            "mobile builds are updated by installing a newer app package",
        ));
    }
    // A loopback Host header is not proof that the caller is local: any LAN
    // client can write it. The peer address is the actual boundary, and it
    // keeps `BAKA serve --bind 0.0.0.0:PORT` from accepting remote installs.
    if !peer.ip().is_loopback() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "update/forbidden-peer",
            "update installation is restricted to a loopback client",
        ));
    }
    // The endpoint replaces the running binary, so it is restricted to the
    // local machine and to same-origin callers. Browsers always send `Host`;
    // a request without one is refused rather than guessed at.
    let host_header = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    if !host_is_allowed(host_header) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "update/forbidden-host",
            "update installation is restricted to localhost, IP literals, or BAKA_ALLOWED_HOST",
        ));
    }
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !origin_matches(origin, host_header) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "update/forbidden-origin",
                "the Origin header does not match the requested host",
            ));
        }
    }

    // The endpoint changes the running binary, so it accepts only a JSON
    // request. A cross-origin HTML form cannot set that content type without a
    // CORS preflight, which this server never grants.
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
        .unwrap_or(false);
    if !is_json {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "update/unsupported-media-type",
            "send Content-Type: application/json",
        ));
    }
    if UPDATE_APPLYING.swap(true, Ordering::SeqCst) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "update/in-progress",
            "another update is already being installed",
        ));
    }

    // Everything network-bound or blocking runs in one closure that owns the
    // guard: `spawn_blocking` is not cancelled when the client disconnects, so
    // releasing the flag in the async handler would allow a second install
    // while the first one is still writing files.
    let worker = tokio::task::spawn_blocking(move || {
        let _guard = UpdateGuard;
        // A cached answer is good enough for a prompt but never for installing
        // a release that may have been withdrawn.
        let status = baka_update::check(VERSION).map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                "update/unavailable",
                e.to_string(),
            )
        })?;
        if !status.available {
            return Err((
                StatusCode::CONFLICT,
                "update/up-to-date",
                "the running version is already the latest release".to_string(),
            ));
        }
        let installed = baka_update::install(&status).map_err(|e| match &e {
            baka_update::UpdateError::Busy { .. } => (
                StatusCode::CONFLICT,
                "update/in-progress",
                e.to_string(),
            ),
            baka_update::UpdateError::DevelopmentBuild => (
                StatusCode::CONFLICT,
                "update/development-build",
                e.to_string(),
            ),
            baka_update::UpdateError::AiBuild => (
                StatusCode::CONFLICT,
                "update/ai-build",
                e.to_string(),
            ),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "update/install-failed",
                e.to_string(),
            ),
        })?;
        let args = baka_update::restart_arguments();
        baka_update::restart(&args).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "update/restart-failed",
                e.to_string(),
            )
        })?;
        Ok::<String, (StatusCode, &'static str, String)>(installed)
    });

    // The exit must not depend on this handler surviving a client disconnect:
    // axum cancels the future, but `spawn_blocking` keeps installing. This
    // watcher belongs to the server, sees the committed restart flag, and
    // exits even when nobody is waiting for the response any more.
    tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            if baka_update::install_committed() {
                tokio::time::sleep(Duration::from_millis(600)).await;
                std::process::exit(0);
            }
            if !UPDATE_APPLYING.load(Ordering::SeqCst) || Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });

    let worker = match worker.await {
        Ok(result) => result,
        Err(e) => {
            // A panic or a cancelled worker may have dropped the guard before
            // it ran; never leave the process-wide flag stuck.
            UPDATE_APPLYING.store(false, Ordering::SeqCst);
            return Err(ApiError::internal(format!("update worker failed: {e}")));
        }
    }
    .map_err(|(status, code, message)| ApiError::new(status, code, message))?;

    Ok(Json(json!({
        "installed": worker,
        "restarting": true,
    })))
}

async fn deobfuscate(
    State(state): State<AppState>,
    Json(request): Json<SourceRequest>,
) -> Result<Json<baka_core::DeobfuscateReport>, ApiError> {
    state.requests.fetch_add(1, Ordering::Relaxed);
    let options = request.options.to_engine()?;
    let source = request.resolve().await?;
    let permit = state.engine_permit()?;
    let cancel = CancelToken::new();
    let worker_cancel = cancel.clone();
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        baka_core::deobfuscate_with_cancel(&source, &options, &mut |_| {}, &worker_cancel)
    });
    let report = state.join_engine(handle, Some(&cancel), "deobfuscation").await?;
    Ok(Json(report))
}

async fn analyze(
    State(state): State<AppState>,
    Json(request): Json<SourceRequest>,
) -> Result<Json<baka_core::AnalysisOutcome>, ApiError> {
    state.requests.fetch_add(1, Ordering::Relaxed);
    let options = request.options.to_engine()?;
    let source = request.resolve().await?;
    let permit = state.engine_permit()?;
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        baka_core::analyze_source(&source, &options)
    });
    let outcome = state.join_engine(handle, None, "analysis").await?;
    Ok(Json(outcome))
}

#[derive(Clone, Debug, Deserialize)]
pub struct VerifyRequest {
    pub original: String,
    pub generated: String,
    #[serde(default)]
    pub options: OptionsRequest,
}

async fn verify(
    State(state): State<AppState>,
    Json(request): Json<VerifyRequest>,
) -> Result<Json<baka_verify::VerificationReport>, ApiError> {
    let options = request.options.to_engine()?;
    let original = request.original;
    let generated = request.generated;
    let permit = state.engine_permit()?;
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        baka_core::verify_sources(&original, &generated, &options)
    });
    state
        .join_engine(handle, None, "verification")
        .await?
        .map(Json)
        .map_err(ApiError::from_bag)
}

async fn run(
    State(state): State<AppState>,
    Json(request): Json<SourceRequest>,
) -> Result<Json<baka_core::SandboxReport>, ApiError> {
    state.requests.fetch_add(1, Ordering::Relaxed);
    let options = request.options.to_engine()?;
    let source = request.resolve().await?;
    let permit = state.engine_permit()?;
    let handle = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        baka_core::run_sandboxed(&source, &options)
    });
    state
        .join_engine(handle, None, "sandbox")
        .await?
        .map(Json)
        .map_err(ApiError::from_bag)
}

#[derive(Clone, Debug, Deserialize)]
pub struct FetchRequest {
    pub url: String,
}

async fn fetch_url(Json(request): Json<FetchRequest>) -> Result<Json<baka_fetch::FetchedDocument>, ApiError> {
    let url = request.url;
    tokio::task::spawn_blocking(move || baka_fetch::fetch(&url, &FetchConfig::default()))
        .await
        .map_err(|e| ApiError::internal(format!("fetch task failed: {e}")))?
        .map(Json)
        .map_err(ApiError::from_fetch)
}

// -- window chrome -----------------------------------------------------------

async fn window_state(State(state): State<AppState>) -> Json<serde_json::Value> {
    match &state.window {
        Some(window) => Json(json!({
            "desktop": true,
            "maximized": window.is_maximized(),
        })),
        None => Json(json!({ "desktop": false, "maximized": false })),
    }
}

fn window_host(state: &AppState) -> Result<Arc<dyn WindowHost>, ApiError> {
    state.window.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "window/unavailable",
            "this workspace is not running in the desktop window",
        )
    })
}

async fn window_minimize(State(state): State<AppState>) -> Result<StatusCode, ApiError> {
    window_host(&state)?.minimize();
    Ok(StatusCode::NO_CONTENT)
}

async fn window_toggle_maximize(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let window = window_host(&state)?;
    window.toggle_maximize();
    Ok(Json(json!({ "maximized": window.is_maximized() })))
}

async fn window_close(State(state): State<AppState>) -> Result<StatusCode, ApiError> {
    window_host(&state)?.close();
    Ok(StatusCode::NO_CONTENT)
}

async fn window_drag(State(state): State<AppState>) -> Result<StatusCode, ApiError> {
    window_host(&state)?.start_drag();
    Ok(StatusCode::NO_CONTENT)
}

async fn window_pick_model(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let window = window_host(&state)?;
    let path = tokio::task::spawn_blocking(move || window.pick_gguf())
        .await
        .map_err(|e| ApiError::internal(format!("file dialog failed: {e}")))?;
    Ok(Json(json!({ "path": path })))
}

#[derive(Debug, Deserialize)]
struct OpenExternalRequest {
    url: String,
}

/// Only links this workspace itself builds may reach the system browser. The
/// API is reachable from the loopback interface, so this is also the boundary
/// that keeps a local caller from turning it into a generic URL launcher.
fn external_url_allowed(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    match url.host_str() {
        Some("github.com") => url.path().starts_with("/TheNinoDev/Baka/issues/"),
        Some("pastefy.app") => pastefy_path_allowed(url.path()),
        _ => false,
    }
}

/// A paste link is `/<id>` or `/<id>/raw`; the identifier is what pastefy.app
/// returns, so anything else is not a link this workspace built.
fn pastefy_path_allowed(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let mut parts = rest.split('/');
    let Some(id) = parts.next() else {
        return false;
    };
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return false;
    }
    matches!(
        (parts.next(), parts.next()),
        (None, None) | (Some("raw"), None)
    )
}

async fn window_open(
    State(state): State<AppState>,
    Json(request): Json<OpenExternalRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !external_url_allowed(&request.url) {
        return Err(ApiError::bad_request(
            "window/url",
            "only a GitHub issue link or a pastefy.app paste can be opened",
        ));
    }
    let opened = window_host(&state)?.open_external(&request.url);
    if !opened {
        return Err(ApiError::internal(
            "the desktop shell could not start the system browser",
        ));
    }
    Ok(Json(json!({ "opened": true })))
}

#[derive(Debug, Deserialize)]
struct ShareRequest {
    content: String,
    #[serde(default)]
    title: String,
}

async fn share_paste(
    Json(request): Json<ShareRequest>,
) -> Result<Json<share::SharedPaste>, ApiError> {
    if request.content.trim().is_empty() {
        return Err(ApiError::bad_request(
            "share/content",
            "there is nothing to upload",
        ));
    }
    if request.content.len() > share::MAX_PASTE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "share/content",
            format!(
                "the text is {} bytes; the upload limit is {} bytes",
                request.content.len(),
                share::MAX_PASTE_BYTES
            ),
        ));
    }
    let title = request.title;
    let content = request.content;
    tokio::task::spawn_blocking(move || share::create(&title, &content))
        .await
        .map_err(|e| ApiError::internal(format!("share task failed: {e}")))?
        .map(Json)
        .map_err(|message| ApiError::new(StatusCode::BAD_GATEWAY, "share/upload", message))
}

// -- explicit AI renaming ----------------------------------------------------

#[cfg(feature = "slm")]
#[derive(Clone, Debug, Deserialize)]
pub struct RenameRequest {
    /// Reconstructed source. Renaming never re-runs reconstruction.
    pub source: String,
    #[serde(default)]
    pub provider: rename::RenameProvider,
}

#[cfg(feature = "slm")]
async fn rename_source(
    State(state): State<AppState>,
    Json(request): Json<RenameRequest>,
) -> Result<Json<baka_core::RenameOutcome>, ApiError> {
    state.requests.fetch_add(1, Ordering::Relaxed);
    if request.source.len() > 32 * 1024 * 1024 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "rename/source",
            "the source exceeds the 32 MiB engine limit",
        ));
    }
    let _permit = state.engine_permit()?;
    let outcome = tokio::task::spawn_blocking(move || {
        let mut namer = rename::build_namer(&request.provider)?;
        baka_core::rename_source(&request.source, namer.as_mut())
            .map_err(|message| ApiError::bad_request("rename/source", message))
    })
    .await
    .map_err(|e| ApiError::internal(format!("rename worker failed: {e}")))??;
    Ok(Json(outcome))
}

#[cfg(feature = "slm")]
async fn rename_models(
    Json(provider): Json<rename::RenameProvider>,
) -> Result<Json<rename::ModelSelection>, ApiError> {
    let selection = tokio::task::spawn_blocking(move || rename::select_models(&provider))
        .await
        .map_err(|e| ApiError::internal(format!("model lookup failed: {e}")))??;
    Ok(Json(selection))
}

async fn create_job(
    State(state): State<AppState>,
    Json(request): Json<JobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    state.requests.fetch_add(1, Ordering::Relaxed);
    let options = request.options.to_engine()?;
    let id = state.jobs.create(request, options)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id, "state": "queued" }))))
}

async fn job_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<jobs::JobSnapshot>, ApiError> {
    state
        .jobs
        .snapshot(&id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("job/unknown", format!("no job with id '{id}'")))
}

async fn cancel_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<jobs::JobSnapshot>, ApiError> {
    state.jobs.cancel(&id).map(Json)
}

async fn job_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<axum::response::sse::Sse<impl futures_core::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>>, ApiError> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use tokio_stream::wrappers::ReceiverStream;
    use tokio_stream::StreamExt;

    let store = state.jobs.clone();
    if store.snapshot(&id).is_none() {
        return Err(ApiError::not_found("job/unknown", format!("no job with id '{id}'")));
    }
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move {
        let mut sent = 0usize;
        loop {
            let snapshot = match store.snapshot(&id) {
                Some(s) => s,
                None => break,
            };
            if snapshot.events.len() > sent {
                for event in &snapshot.events[sent..] {
                    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
                    if tx.send(Ok(Event::default().event("progress").data(payload))).await.is_err() {
                        return;
                    }
                }
                sent = snapshot.events.len();
            }
            if snapshot.state != "queued" && snapshot.state != "running" {
                let payload = serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".into());
                let name = match snapshot.state.as_str() {
                    "done" => "result",
                    "cancelled" => "cancelled",
                    _ => "failed",
                };
                let _ = tx.send(Ok(Event::default().event(name).data(payload))).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    });
    let stream = ReceiverStream::new(rx).map(|event| event);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

// -- errors ------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct ApiErrorBody {
    pub error: ApiErrorDetail,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApiErrorDetail {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: ApiErrorBody,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: ApiErrorBody {
                error: ApiErrorDetail {
                    code: code.to_string(),
                    message: message.into(),
                    status: Some(status.as_u16()),
                    details: None,
                },
            },
        }
    }

    pub fn bad_request(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn not_found(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal/error", message)
    }

    pub fn from_fetch(err: FetchError) -> Self {
        let code = match &err {
            FetchError::InvalidUrl { .. } => "fetch/invalid-url",
            FetchError::UnsupportedScheme { .. } => "fetch/unsupported-scheme",
            FetchError::BlockedHost { .. } => "fetch/blocked-host",
            FetchError::TooLarge { .. } => "fetch/too-large",
            FetchError::TooManyRedirects { .. } => "fetch/too-many-redirects",
            FetchError::Http { .. } => "fetch/http-error",
            FetchError::Network { .. } => "fetch/network",
            FetchError::Decode { .. } => "fetch/decode",
        };
        Self::bad_request(code, err.to_string())
    }

    pub fn from_bag(bag: baka_diagnostics::DiagnosticBag) -> Self {
        let message = if let Some(first) = bag.items.first() {
            first.message.clone()
        } else {
            "the input could not be processed".into()
        };
        let mut error = Self::bad_request("engine/input", message);
        error.body.error.details = serde_json::to_value(&bag).ok();
        error
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

/// Read a raw body for tooling that posts plain Lua instead of JSON.
pub async fn body_text(body: Bytes) -> String {
    String::from_utf8_lossy(&body).into_owned()
}

#[allow(dead_code)]
fn progress_label(p: &Progress) -> String {
    format!("{} ({:.0}%)", p.stage, p.fraction * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_hosts_are_loopback_only() {
        assert!(host_is_allowed("localhost"));
        assert!(host_is_allowed("LOCALHOST:8787"));
        assert!(host_is_allowed("127.0.0.1:8787"));
        assert!(host_is_allowed("[::1]:8787"));
        assert!(!host_is_allowed("192.168.1.10:8787"));
        assert!(!host_is_allowed("10.0.0.1"));
        assert!(!host_is_allowed("evil.test:8787"));
        assert!(!host_is_allowed(""));
    }

    #[test]
    fn authority_host_handles_names_and_ipv6() {
        assert_eq!(authority_host("example.test:80"), Some("example.test"));
        assert_eq!(authority_host("[::1]:8787"), Some("::1"));
        assert_eq!(authority_host("[::1]"), Some("::1"));
        assert_eq!(authority_host("127.0.0.1"), Some("127.0.0.1"));
        assert_eq!(authority_host(""), None);
    }

    #[test]
    fn emit_types_and_blank_lines_are_applied() {
        let request: OptionsRequest = serde_json::from_value(serde_json::json!({
            "emit_types": false,
            "blank_lines": false
        }))
        .unwrap();
        let options = request.to_engine().unwrap();
        assert!(!options.emit_types);
        assert!(!options.blank_lines);
    }

    #[test]
    fn verify_case_budget_is_clamped_and_applied() {
        let request: OptionsRequest = serde_json::from_value(serde_json::json!({
            "verify_case_ms": 900_000u64
        }))
        .unwrap();
        let options = request.to_engine().unwrap();
        assert_eq!(options.verify_case_ms, 60_000);

        let request: OptionsRequest = serde_json::from_value(serde_json::json!({
            "verify_case_ms": 10u64
        }))
        .unwrap();
        let options = request.to_engine().unwrap();
        assert_eq!(options.verify_case_ms, 100);
    }

    #[test]
    fn loaded_code_depth_and_environment_identity_are_applied() {
        let request: OptionsRequest = serde_json::from_value(serde_json::json!({
            "dynamic_depth": 2,
            "place_id": 1234567890,
            "game_id": 987654321
        }))
        .unwrap();
        let options = request.to_engine().unwrap();
        assert_eq!(options.dynamic_depth, 2);
        assert_eq!(options.place_id, 1_234_567_890);
        assert_eq!(options.game_id, 987_654_321);

        let request: OptionsRequest = serde_json::from_value(serde_json::json!({
            "dynamic_depth": 99,
            "place_id": -5,
            "game_id": -1
        }))
        .unwrap();
        let options = request.to_engine().unwrap();
        assert_eq!(options.dynamic_depth, baka_core::MAX_DYNAMIC_RECOVERY_DEPTH);
        assert_eq!(options.place_id, 0);
        assert_eq!(options.game_id, 0);
    }

    #[test]
    fn only_workspace_links_can_be_opened_externally() {
        assert!(external_url_allowed(
            "https://github.com/TheNinoDev/Baka/issues/new?template=obfuscation.yml&version=0.16.0"
        ));
        assert!(external_url_allowed("https://pastefy.app/TV2oNfpq"));
        assert!(external_url_allowed("https://pastefy.app/TV2oNfpq/raw"));
        assert!(!external_url_allowed("https://pastefy.app/TV2oNfpq/raw/extra"));
        assert!(!external_url_allowed("https://pastefy.app/api/v2/paste"));
        assert!(!external_url_allowed("https://pastefy.app/"));
        assert!(!external_url_allowed("http://github.com/TheNinoDev/Baka/issues/new"));
        assert!(!external_url_allowed("https://github.com/other/repo/issues/new"));
        assert!(!external_url_allowed("https://github.com/TheNinoDev/Baka"));
        assert!(!external_url_allowed("https://evil.test/TheNinoDev/Baka/issues/new"));
        assert!(!external_url_allowed("https://pastefy.app.evil.test/TV2oNfpq"));
        assert!(!external_url_allowed("https://user:pass@pastefy.app/TV2oNfpq"));
        assert!(!external_url_allowed("https://pastefy.app:8443/TV2oNfpq"));
        assert!(!external_url_allowed("file:///C:/Windows/System32"));
        assert!(!external_url_allowed(""));
    }
}
