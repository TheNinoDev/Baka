use serde::{Deserialize, Serialize};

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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TraceCounters {
    pub calls: u64,
    pub returns: u64,
    pub global_reads: u64,
    pub global_writes: u64,
    pub table_writes: u64,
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
    pub events: Vec<TraceEvent>,
    pub counters: TraceCounters,
    pub truncated: bool,
    #[serde(skip)]
    cap: usize,
}

impl Trace {
    pub fn new(level: TraceLevel, cap: usize) -> Trace {
        Trace { level, events: Vec::new(), counters: TraceCounters::default(), truncated: false, cap: cap.max(64) }
    }

    pub fn push(&mut self, kind: TraceKind, line: u32, detail: impl Into<String>, depth: Option<u32>) {
        match kind {
            TraceKind::Call => self.counters.calls += 1,
            TraceKind::Return => self.counters.returns += 1,
            TraceKind::GlobalRead => self.counters.global_reads += 1,
            TraceKind::GlobalWrite => self.counters.global_writes += 1,
            TraceKind::TableWrite => self.counters.table_writes += 1,
            TraceKind::Stdlib => self.counters.stdlib_calls += 1,
            TraceKind::Error => self.counters.errors += 1,
            TraceKind::Yield => self.counters.yields += 1,
            _ => {}
        }
        if self.level == TraceLevel::Full {
            if self.events.len() < self.cap {
                self.events.push(TraceEvent { kind, line, detail: detail.into(), depth });
            } else {
                self.truncated = true;
            }
        }
    }

    pub fn note_unsupported(&mut self, api: &str) {
        if self.level != TraceLevel::Off {
            self.counters.errors += 0;
            if self.events.len() < self.cap {
                self.events.push(TraceEvent {
                    kind: TraceKind::Unsupported,
                    line: 0,
                    detail: api.to_string(),
                    depth: None,
                });
            } else {
                self.truncated = true;
            }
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
