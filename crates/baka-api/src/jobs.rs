//! Background job registry with incremental progress events.
//!
//! Jobs run on a fixed pool of engine workers instead of one thread per
//! request. The engine is synchronous and CPU bound, so a worker pool bounds
//! both peak CPU and peak memory: at most `WORKERS` jobs execute and at most
//! `MAX_PENDING` wait behind them. A submission beyond that is refused with
//! `429` instead of spawning unbounded threads.
//!
//! Each job keeps its full event list, which makes late SSE subscribers and
//! status polling see the same history.

use crate::{ApiError, CancelToken, OptionsRequest};
use baka_core::Progress;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Completed jobs kept for late status pollers and SSE subscribers.
const MAX_RETAINED_JOBS: usize = 32;
/// Engine workers. The engine is CPU bound; more workers than cores only
/// multiplies peak memory and does not improve throughput.
const WORKERS: usize = 2;
/// Jobs allowed to wait behind the workers. Together with `WORKERS` this bounds
/// the number of retained source texts and the size of the queue.
const MAX_PENDING: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    Deobfuscate,
    Analyze,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Deobfuscate => "deobfuscate",
            JobKind::Analyze => "analyze",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct JobRequest {
    pub kind: JobKind,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub options: OptionsRequest,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProgressEvent {
    pub stage: String,
    pub fraction: f32,
    pub detail: String,
}

impl From<&Progress> for ProgressEvent {
    fn from(p: &Progress) -> Self {
        Self {
            stage: p.stage.to_string(),
            fraction: p.fraction,
            detail: p.detail.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct JobSnapshot {
    pub id: String,
    pub kind: String,
    pub state: String,
    pub ok: Option<bool>,
    pub events: Vec<ProgressEvent>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub elapsed_ms: f64,
    pub filename: Option<String>,
}

struct Job {
    id: String,
    kind: JobKind,
    state: String,
    ok: Option<bool>,
    events: Vec<ProgressEvent>,
    result: Option<serde_json::Value>,
    error: Option<String>,
    filename: Option<String>,
    started: Instant,
    finished: Option<Instant>,
    /// Shared with the worker. Setting it stops the engine at the next stage
    /// boundary; the worker turns the result into a cancelled job.
    cancel: CancelToken,
}

impl Job {
    fn snapshot(&self) -> JobSnapshot {
        JobSnapshot {
            id: self.id.clone(),
            kind: self.kind.as_str().to_string(),
            state: self.state.clone(),
            ok: self.ok,
            events: self.events.clone(),
            result: self.result.clone(),
            error: self.error.clone(),
            elapsed_ms: self
                .finished
                .unwrap_or_else(Instant::now)
                .duration_since(self.started)
                .as_secs_f64()
                * 1000.0,
            filename: self.filename.clone(),
        }
    }

    fn active(&self) -> bool {
        self.state == "queued" || self.state == "running"
    }
}

struct Task {
    id: String,
    kind: JobKind,
    source: Option<String>,
    url: Option<String>,
    options: baka_core::EngineOptions,
    cancel: CancelToken,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, Job>,
    order: Vec<String>,
    sequence: u64,
}

impl Inner {
    fn active(&self) -> usize {
        self.jobs.values().filter(|j| j.active()).count()
    }
}

/// Cheap-to-clone shared registry.
#[derive(Clone)]
pub struct JobStore {
    inner: Arc<Mutex<Inner>>,
    tx: Sender<Task>,
    max_active: usize,
    workers: usize,
}

impl Default for JobStore {
    fn default() -> Self {
        Self::new()
    }
}

impl JobStore {
    pub fn new() -> Self {
        Self::with_workers(WORKERS)
    }

    /// Build a store with `workers` engine threads. Pending capacity is fixed
    /// so the queue cannot grow without bound.
    pub fn with_workers(workers: usize) -> Self {
        let workers = workers.clamp(1, 8);
        let inner = Arc::new(Mutex::new(Inner::default()));
        let (tx, rx) = mpsc::channel::<Task>();
        let rx = Arc::new(Mutex::new(rx));
        let mut running = 0usize;
        for index in 0..workers {
            let inner = inner.clone();
            let rx = rx.clone();
            if std::thread::Builder::new()
                .name(format!("baka-worker-{index}"))
                .spawn(move || worker_loop(inner, rx))
                .is_ok()
            {
                running += 1;
            }
        }
        // A store without a worker can never drain its queue, so it refuses
        // work instead of leaving jobs queued forever.
        Self {
            inner,
            tx,
            max_active: if running == 0 { 0 } else { running + MAX_PENDING },
            workers: running,
        }
    }

    pub fn create(
        &self,
        request: JobRequest,
        options: baka_core::EngineOptions,
    ) -> Result<String, ApiError> {
        match (&request.source, &request.url) {
            (None, None) => {
                return Err(ApiError::bad_request(
                    "request/source",
                    "either 'source' or 'url' is required",
                ))
            }
            (Some(_), Some(_)) => {
                return Err(ApiError::bad_request(
                    "request/ambiguous",
                    "supply either 'source' or 'url', not both",
                ))
            }
            _ => {}
        }
        if self.workers == 0 {
            return Err(ApiError::internal("no engine worker thread could be started"));
        }
        let cancel = CancelToken::new();
        let id = {
            let mut inner = self.inner.lock().map_err(|_| ApiError::internal("job store poisoned"))?;
            if inner.active() >= self.max_active {
                return Err(ApiError::new(
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    "server/busy",
                    format!(
                        "the engine already has {} active job(s); retry when they finish",
                        inner.active()
                    ),
                ));
            }
            inner.sequence += 1;
            let id = format!("job-{:06x}", inner.sequence);
            let job = Job {
                id: id.clone(),
                kind: request.kind,
                state: "queued".into(),
                ok: None,
                events: vec![ProgressEvent {
                    stage: "queued".to_string(),
                    fraction: 0.0,
                    detail: "waiting for a worker".into(),
                }],
                result: None,
                error: None,
                filename: request.filename.clone(),
                started: Instant::now(),
                finished: None,
                cancel: cancel.clone(),
            };
            inner.jobs.insert(id.clone(), job);
            inner.order.push(id.clone());
            prune(&mut inner);
            id
        };

        if self
            .tx
            .send(Task {
                id: id.clone(),
                kind: request.kind,
                source: request.source,
                url: request.url,
                options,
                cancel,
            })
            .is_err()
        {
            store_fail(&self.inner, &id, "internal/worker", "no engine worker accepted the job".into());
            return Err(ApiError::internal("could not hand the job to an engine worker"));
        }
        Ok(id)
    }

    pub fn snapshot(&self, id: &str) -> Option<JobSnapshot> {
        let inner = self.inner.lock().ok()?;
        inner.jobs.get(id).map(Job::snapshot)
    }

    /// Ask a queued or running job to stop.
    ///
    /// A queued job is finished immediately because no engine work has started.
    /// A running job observes the shared token at stage boundaries; the engine
    /// never aborts in the middle of a rewrite, so the response reports
    /// `cancelled` once that boundary is reached. Cancelling a finished job is
    /// a conflict instead of silently changing its recorded result.
    pub fn cancel(&self, id: &str) -> Result<JobSnapshot, ApiError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| ApiError::internal("job store poisoned"))?;
        let job = inner.jobs.get_mut(id).ok_or_else(|| {
            ApiError::not_found("job/unknown", format!("no job with id '{id}'"))
        })?;
        if !job.active() {
            return Err(ApiError::new(
                axum::http::StatusCode::CONFLICT,
                "job/finished",
                format!("job '{id}' already finished with state '{}'", job.state),
            ));
        }
        job.cancel.cancel();
        if job.state == "queued" {
            job.state = "cancelled".into();
            job.ok = Some(false);
            job.error = Some(
                "cancelled: the job was cancelled before an engine worker started it".into(),
            );
            job.finished = Some(Instant::now());
            job.events.push(ProgressEvent {
                stage: "cancelled".into(),
                fraction: 0.0,
                detail: "cancelled before it started".into(),
            });
        } else {
            job.events.push(ProgressEvent {
                stage: "cancel".into(),
                fraction: 0.0,
                detail: "cancellation requested; the current stage finishes first".into(),
            });
        }
        Ok(job.snapshot())
    }
}

fn worker_loop(inner: Arc<Mutex<Inner>>, rx: Arc<Mutex<Receiver<Task>>>) {
    loop {
        let task = match rx.lock() {
            Ok(guard) => match guard.recv() {
                Ok(task) => task,
                // Every sender is gone; the API is shutting down.
                Err(_) => return,
            },
            Err(_) => return,
        };
        let job_id = task.id.clone();
        if task.cancel.is_cancelled() {
            store_cancelled(
                &inner,
                &job_id,
                "cancelled before an engine worker started it",
            );
            continue;
        }
        if std::panic::catch_unwind(AssertUnwindSafe(|| run_job(&inner, task))).is_err() {
            store_fail(&inner, &job_id, "internal/panic", "the job worker panicked".into());
        }
    }
}

fn prune(inner: &mut Inner) {
    while inner.jobs.len() > MAX_RETAINED_JOBS {
        let victim = inner
            .order
            .iter()
            .find(|id| inner.jobs.get(*id).map(|j| !j.active()).unwrap_or(true))
            .cloned();
        match victim {
            Some(id) => {
                inner.order.retain(|candidate| candidate != &id);
                inner.jobs.remove(&id);
            }
            // Every retained job is still active; the active count is already
            // bounded by `max_active`, so this cannot grow without bound.
            None => break,
        }
    }
}

fn store_push(inner: &Mutex<Inner>, id: &str, event: ProgressEvent) {
    if let Ok(mut inner) = inner.lock() {
        if let Some(job) = inner.jobs.get_mut(id) {
            let duplicate = job
                .events
                .last()
                .map(|last| last.stage == event.stage && last.detail == event.detail)
                .unwrap_or(false);
            if !duplicate {
                job.events.push(event);
            }
        }
    }
}

fn store_begin(inner: &Mutex<Inner>, id: &str) {
    if let Ok(mut inner) = inner.lock() {
        if let Some(job) = inner.jobs.get_mut(id) {
            job.state = "running".into();
        }
    }
}

fn store_finish(inner: &Mutex<Inner>, id: &str, result: serde_json::Value) {
    let ok = result.get("ok").and_then(|v| v.as_bool());
    if let Ok(mut inner) = inner.lock() {
        if let Some(job) = inner.jobs.get_mut(id) {
            job.state = "done".into();
            job.ok = ok;
            job.result = Some(result);
            job.finished = Some(Instant::now());
        }
        prune(&mut inner);
    }
}

fn store_fail(inner: &Mutex<Inner>, id: &str, code: &str, message: String) {
    if let Ok(mut inner) = inner.lock() {
        if let Some(job) = inner.jobs.get_mut(id) {
            job.state = "error".into();
            job.ok = Some(false);
            job.error = Some(format!("{code}: {message}"));
            job.finished = Some(Instant::now());
        }
    }
}

/// Record a cancellation as its own state, not as an engine error: no result
/// exists, and the request did not fail because the script was invalid.
fn store_cancelled(inner: &Mutex<Inner>, id: &str, detail: &str) {
    if let Ok(mut inner) = inner.lock() {
        if let Some(job) = inner.jobs.get_mut(id) {
            // A cancellation requested after the engine already produced a
            // result must not erase that result.
            if job.state == "done" || job.state == "error" || job.state == "cancelled" {
                return;
            }
            job.state = "cancelled".into();
            job.ok = Some(false);
            job.error = Some(format!("cancelled: {detail}"));
            job.finished = Some(Instant::now());
            if job
                .events
                .last()
                .map(|event| event.stage != "cancelled")
                .unwrap_or(true)
            {
                job.events.push(ProgressEvent {
                    stage: "cancelled".into(),
                    fraction: 0.0,
                    detail: detail.to_string(),
                });
            }
        }
    }
}

fn run_job(inner: &Arc<Mutex<Inner>>, task: Task) {
    let Task { id, kind, source, url, options, cancel } = task;
    if cancel.is_cancelled() {
        store_cancelled(inner, &id, "cancelled before the engine started");
        return;
    }
    store_begin(inner, &id);
    store_push(
        inner,
        &id,
        ProgressEvent {
            stage: "start".to_string(),
            fraction: 0.02,
            detail: kind.as_str().to_string(),
        },
    );

    let text = match (source, url) {
        (Some(text), _) => text,
        (None, Some(url)) => {
            let config = baka_fetch::FetchConfig::default();
            match baka_fetch::fetch(&url, &config) {
                Ok(doc) => {
                    store_push(
                        inner,
                        &id,
                        ProgressEvent {
                            stage: "fetch".to_string(),
                            fraction: 0.08,
                            detail: format!("{} bytes from {}", doc.bytes, doc.final_url),
                        },
                    );
                    doc.source
                }
                Err(e) => {
                    store_fail(inner, &id, "fetch/failed", e.to_string());
                    return;
                }
            }
        }
        (None, None) => {
            store_fail(inner, &id, "request/source", "no source was supplied".into());
            return;
        }
    };

    if cancel.is_cancelled() {
        store_cancelled(inner, &id, "the job was cancelled before the engine started");
        return;
    }
    let progress_inner = inner.clone();
    let progress_id = id.clone();
    let worker_cancel = cancel.clone();
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| match kind {
        JobKind::Deobfuscate => {
            let report =
                baka_core::deobfuscate_with_cancel(&text, &options, &mut |p| {
                    store_push(&progress_inner, &progress_id, ProgressEvent::from(p));
                }, &worker_cancel);
            serde_json::to_value(&report)
        }
        JobKind::Analyze => {
            store_push(
                &progress_inner,
                &progress_id,
                ProgressEvent {
                    stage: "analyze".to_string(),
                    fraction: 0.4,
                    detail: "deriving facts".into(),
                },
            );
            let outcome = baka_core::analyze_source(&text, &options);
            serde_json::to_value(&outcome)
        }
    }));

    if cancel.is_cancelled() {
        store_cancelled(
            inner,
            &id,
            "the job was cancelled; the engine stopped at the next stage boundary",
        );
        return;
    }

    match outcome {
        Ok(Ok(value)) => store_finish(inner, &id, value),
        Ok(Err(e)) => store_fail(inner, &id, "internal/serialize", e.to_string()),
        Err(payload) => {
            let detail = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            store_fail(inner, &id, "internal/panic", detail);
        }
    }
}
