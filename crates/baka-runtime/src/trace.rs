use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TraceLevel {
    Off,
    Summary,
    Full,
}

impl Default for TraceLevel {
    fn default() -> Self {
        TraceLevel::Summary
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceKind {
    Call,
    Return,
    GlobalRead,
    GlobalWrite,
    TableWrite,
    /// A source-level table read that produced nil. A nil field that is then
    /// indexed is how a VM reaches a missing class through a copied
    /// environment table, so the log names the key instead of only the type.
    TableRead,
    Stdlib,
    Error,
    Unsupported,
    Yield,
    Resume,
    Signal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraceEvent {
    pub kind: TraceKind,
    pub line: u32,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/// A text chunk the program built and passed to `load`/`loadstring` while it
/// ran. This is the dynamic counterpart of static recovery: the script itself
/// produced this source, so it is evidence about behaviour and never a rewrite
/// input. Long chunks are kept as a truncated prefix with `truncated` set.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapturedChunk {
    /// Byte length of the original chunk source.
    pub bytes: usize,
    /// Number of lines in the original chunk source.
    pub lines: usize,
    /// Loaded through `load` (true) or `loadstring` (false).
    pub via_load: bool,
    /// The chunk parsed and lowered in the sandbox.
    pub compiled: bool,
    /// First bytes of the chunk, at most the per-chunk cap.
    pub text: String,
    /// The text above is a prefix of a longer chunk.
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TraceCounters {
    pub calls: u64,
    pub returns: u64,
    pub global_reads: u64,
    pub global_writes: u64,
    pub table_writes: u64,
    pub table_reads: u64,
    pub stdlib_calls: u64,
    pub errors: u64,
    pub yields: u64,
    pub strings: u64,
    pub tables: u64,
    pub closures: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trace {
    pub level: TraceLevel,
    /// The most recent events when `cap` is exceeded, oldest first. A failed
    /// run is diagnosed from the events just before the failure, so dropping
    /// the newest ones would hide the cause of a crash in a long run.
    pub events: VecDeque<TraceEvent>,
    pub counters: TraceCounters,
    pub truncated: bool,
    /// Text chunks the program built and loaded while it ran.
    #[serde(default)]
    pub chunks: Vec<CapturedChunk>,
    /// Set when more chunks were produced than the capture cap allows.
    #[serde(default)]
    pub chunks_truncated: bool,
    #[serde(skip)]
    cap: usize,
}

impl Trace {
    /// Most chunks one run records.
    const CHUNK_LIMIT: usize = 32;
    /// Most bytes kept from one chunk.
    const CHUNK_BYTES: usize = 64 * 1024;

    pub fn new(level: TraceLevel, cap: usize) -> Trace {
        Trace {
            level,
            events: VecDeque::new(),
            counters: TraceCounters::default(),
            truncated: false,
            chunks: Vec::new(),
            chunks_truncated: false,
            cap: cap.max(64),
        }
    }

    /// Record a chunk passed to `load`/`loadstring` while tracing is on.
    pub fn capture_chunk(&mut self, text: &str, via_load: bool, compiled: bool) {
        if self.level == TraceLevel::Off {
            return;
        }
        if self.chunks.len() >= Self::CHUNK_LIMIT {
            self.chunks_truncated = true;
            return;
        }
        let bytes = text.len();
        let truncated = bytes > Self::CHUNK_BYTES;
        let mut end = bytes.min(Self::CHUNK_BYTES);
        if truncated {
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
        }
        let prefix = &text[..end];
        self.chunks.push(CapturedChunk {
            bytes,
            lines: text.lines().count(),
            via_load,
            compiled,
            text: prefix.to_string(),
            truncated,
        });
    }

    pub fn push(&mut self, kind: TraceKind, line: u32, detail: impl Into<String>, depth: Option<u32>) {
        match kind {
            TraceKind::Call => self.counters.calls += 1,
            TraceKind::Return => self.counters.returns += 1,
            TraceKind::GlobalRead => self.counters.global_reads += 1,
            TraceKind::GlobalWrite => self.counters.global_writes += 1,
            TraceKind::TableWrite => self.counters.table_writes += 1,
            TraceKind::TableRead => self.counters.table_reads += 1,
            TraceKind::Stdlib => self.counters.stdlib_calls += 1,
            TraceKind::Error => self.counters.errors += 1,
            TraceKind::Yield => self.counters.yields += 1,
            _ => {}
        }
        if self.level == TraceLevel::Full {
            self.record(TraceEvent { kind, line, detail: detail.into(), depth });
        }
    }

    fn record(&mut self, event: TraceEvent) {
        if self.events.len() >= self.cap {
            self.events.pop_front();
            self.truncated = true;
        }
        self.events.push_back(event);
    }

    pub fn note_unsupported(&mut self, api: &str) {
        if self.level != TraceLevel::Off {
            self.counters.errors += 0;
            self.record(TraceEvent {
                kind: TraceKind::Unsupported,
                line: 0,
                detail: api.to_string(),
                depth: None,
            });
        }
    }

    pub fn unsupported_apis(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .events
            .iter()
            .filter(|e| e.kind == TraceKind::Unsupported)
            .map(|e| e.detail.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_most_recent_events() {
        let mut trace = Trace::new(TraceLevel::Full, 64);
        for i in 0..70 {
            trace.push(TraceKind::Call, i, format!("event {i}"), None);
        }
        assert_eq!(trace.events.len(), 64);
        assert_eq!(trace.events[0].detail, "event 6");
        assert_eq!(trace.events[63].detail, "event 69");
        assert!(trace.truncated);
        assert_eq!(trace.counters.calls, 70);
    }
}
