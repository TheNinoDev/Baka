//! Behavioral risk assessment of a lowered program.
//!
//! The assessment answers one question: what can this script *do*? It resolves
//! API reference paths on the MIR (os.execute, HttpService:PostAsync, ...) and
//! classifies them into capability categories. It never looks at file names,
//! hashes, identifiers or obfuscator signatures, so the result is a statement
//! about the program's behaviour and not about its provenance.
//!
//! The numeric score describes capability breadth, not malicious intent. A
//! script that touches the network is not automatically hostile, and a script
//! that scores 0 can still be malicious through an API the analysis does not
//! model.
//!
//! # Line numbers
//!
//! Module stores byte spans but not the source text. assess therefore reports
//! line 0 for every reference; assess_with_source takes the original text and
//! reports real 1-based lines. Both produce the same capabilities, endpoints,
//! score, level, summary and notes apart from the line fields.

use crate::detect::Severity;
use crate::facts::{self, ModuleFacts};
use baka_ir::*;
use baka_parser::SourceMap;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    None,
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Network,
    Filesystem,
    Process,
    DynamicCode,
    Environment,
    Roblox,
    AntiAnalysis,
}

impl Category {
    /// Categories in scoring order. Summary sentences use the same order.
    const ORDER: [Category; 7] = [
        Category::Process,
        Category::Network,
        Category::Filesystem,
        Category::DynamicCode,
        Category::Environment,
        Category::Roblox,
        Category::AntiAnalysis,
    ];

    fn weight(self) -> u32 {
        match self {
            Category::Process => 30,
            Category::Network => 25,
            Category::Filesystem => 15,
            Category::DynamicCode => 15,
            Category::Environment => 10,
            Category::Roblox => 10,
            Category::AntiAnalysis => 5,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CapabilityUse {
    pub category: Category,
    /// Canonical resolved path, for example os.execute or HttpService:PostAsync.
    pub api: String,
    pub severity: Severity,
    /// 1-based line of the first reference, or 0 without source text.
    pub line: u32,
    /// Number of references; identical (api, line) pairs count once.
    pub count: u32,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Endpoint {
    /// "url" or "webhook".
    pub kind: String,
    /// The literal value, truncated to 200 bytes on a character boundary.
    pub value: String,
    pub line: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct RiskReport {
    /// 0..=100. Capability breadth, not a probability of malice.
    pub score: u8,
    pub level: RiskLevel,
    /// Sorted by severity descending, then API path, then line.
    pub capabilities: Vec<CapabilityUse>,
    /// Sorted by line, then value, deduplicated by value.
    pub endpoints: Vec<Endpoint>,
    /// One sentence per present category plus the endpoint count.
    pub summary: Vec<String>,
    /// Honest limits of the assessment.
    pub notes: Vec<String>,
    /// Literal chunks passed to `load`/`loadstring`, assessed separately.
    /// Line numbers inside a chunk are relative to the chunk text.
    pub loaded: Vec<LoadedChunk>,
}

/// A literal `load`/`loadstring` payload that was parsed and assessed.
#[derive(Clone, Debug, Serialize)]
pub struct LoadedChunk {
    /// 1-based line of the load call in the outer source, or 0 without source.
    pub line: u32,
    /// Size of the chunk text in bytes.
    pub bytes: usize,
    pub score: u8,
    pub level: RiskLevel,
    pub capabilities: Vec<CapabilityUse>,
    pub endpoints: Vec<Endpoint>,
    /// Chunks loaded by this chunk.
    pub loaded: Vec<LoadedChunk>,
}

/// Locals whose single definition is one string literal. A `load` of such a
/// binding is as literal as `load("...")`: no assignment can replace the value
/// and no closure can capture a write. The map is only a reading aid; the load
/// itself is still assessed as runtime-built code because the binding could be
/// observed through a debug hook in a way the analysis does not model.
fn string_locals(module: &Module, facts: &ModuleFacts) -> BTreeMap<VarId, Vec<u8>> {
    let defs = crate::facts::collect_defs(module);
    let mut found = BTreeMap::new();
    for (var, writes) in defs {
        let Some(vf) = facts.vars.get(var as usize) else {
            continue;
        };
        if vf.defs != 1 || vf.is_param || vf.captured || vf.captured_write {
            continue;
        }
        let [Some(Expr::Const(Literal::Str(bytes)))] = writes.as_slice() else {
            continue;
        };
        found.insert(var, bytes.clone());
    }
    found
}

/// Bounds for following literal load chunks.
struct LoadBudget {
    chunks: usize,
    bytes: usize,
    depth: usize,
}

impl Default for LoadBudget {
    fn default() -> Self {
        LoadBudget {
            chunks: 8,
            bytes: 256 * 1024,
            depth: 3,
        }
    }
}

/// Assess a module without source text. Line fields are 0 because the module
/// does not retain newline positions; use assess_with_source for real lines.
pub fn assess(module: &Module) -> RiskReport {
    run(module, None)
}

/// Assess a module with its original source text, resolving 1-based lines.
pub fn assess_with_source(module: &Module, source: &str) -> RiskReport {
    run(module, Some(source))
}

fn run(module: &Module, source: Option<&str>) -> RiskReport {
    let mut budget = LoadBudget::default();
    run_with_budget(module, source, &mut budget)
}

fn run_with_budget(module: &Module, source: Option<&str>, budget: &mut LoadBudget) -> RiskReport {
    let facts = facts::collect(module);
    let aliases = resolve_aliases(module, &facts);
    let literal_vars = string_locals(module, &facts);
    let map = source.map(SourceMap::new);
    let mut scan = Scan {
        lines: map.as_ref(),
        hits: Vec::new(),
        endpoints: Vec::new(),
        uses_load: false,
        payloads: Vec::new(),
        literal_vars,
    };
    for function in &module.functions {
        scan.block(&function.body, &aliases);
    }
    let payloads = std::mem::take(&mut scan.payloads);
    let mut report = build(scan, source.is_some());

    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (bytes, line) in payloads {
        if budget.chunks == 0 || budget.depth == 0 || bytes.len() > budget.bytes {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes.clone()) else {
            continue;
        };
        if !seen.insert(text.clone()) {
            continue;
        }
        let Ok(chunk) = baka_parser::parse(&text) else {
            continue;
        };
        let Ok(nested_module) = baka_ir::lower_chunk(&chunk) else {
            continue;
        };
        budget.chunks -= 1;
        budget.bytes -= bytes.len();
        budget.depth -= 1;
        let nested = run_with_budget(&nested_module, Some(&text), budget);
        budget.depth += 1;
        report.loaded.push(LoadedChunk {
            line,
            bytes: bytes.len(),
            score: nested.score,
            level: nested.level,
            capabilities: nested.capabilities,
            endpoints: nested.endpoints,
            loaded: nested.loaded,
        });
    }
    if !report.loaded.is_empty() {
        let capabilities: usize = report.loaded.iter().map(count_loaded).sum();
        report.notes.push(format!(
            "{} literal chunk(s) passed to load or loadstring were assessed separately; their {} capability reference(s) are listed under 'loaded'.",
            report.loaded.len(),
            capabilities
        ));
    }
    report
}

fn count_loaded(chunk: &LoadedChunk) -> usize {
    chunk.capabilities.len() + chunk.loaded.iter().map(count_loaded).sum::<usize>()
}

#[derive(Clone)]
struct Hit {
    category: Category,
    api: String,
    severity: Severity,
    line: Option<u32>,
    detail: &'static str,
}

struct Scan<'a> {
    lines: Option<&'a SourceMap>,
    hits: Vec<Hit>,
    endpoints: Vec<(String, String, u32)>,
    uses_load: bool,
    /// Literal chunk text and the line of the load call that passes it.
    payloads: Vec<(Vec<u8>, u32)>,
    /// Locals whose only definition is a single string literal.
    literal_vars: BTreeMap<VarId, Vec<u8>>,
}

impl<'a> Scan<'a> {
    /// The literal text behind an expression, following a stable string local.
    fn literal_text(&self, expr: &Expr) -> Option<Vec<u8>> {
        match expr {
            Expr::Const(Literal::Str(bytes)) => Some(bytes.clone()),
            Expr::Var(var) => self.literal_vars.get(var).cloned(),
            _ => None,
        }
    }

    fn line(&self, span: baka_parser::Span) -> Option<u32> {
        self.lines.map(|map| map.line_col(span.start).0)
    }

    fn hit(
        &mut self,
        category: Category,
        api: impl Into<String>,
        severity: Severity,
        line: Option<u32>,
        detail: &'static str,
    ) {
        self.hits.push(Hit {
            category,
            api: api.into(),
            severity,
            line,
            detail,
        });
    }

    fn block(&mut self, block: &Block, aliases: &BTreeMap<VarId, String>) {
        for st in &block.stmts {
            let line = self.line(st.span);
            match &st.kind {
                StmtKind::Local { values, .. } => {
                    for e in values {
                        self.expr(e, line, aliases);
                    }
                }
                StmtKind::Assign { targets, values } => {
                    for t in targets {
                        if let Place::Index { obj, key } = t {
                            self.expr(obj, line, aliases);
                            self.expr(key, line, aliases);
                        }
                    }
                    for e in values {
                        self.expr(e, line, aliases);
                    }
                }
                StmtKind::Expr(e) => self.expr(e, line, aliases),
                StmtKind::Do(b) => self.block(b, aliases),
                StmtKind::If {
                    branches,
                    else_block,
                } => {
                    for (cond, b) in branches {
                        self.expr(cond, line, aliases);
                        self.block(b, aliases);
                    }
                    if let Some(b) = else_block {
                        self.block(b, aliases);
                    }
                }
                StmtKind::While { cond, body } => {
                    self.expr(cond, line, aliases);
                    self.block(body, aliases);
                }
                StmtKind::Repeat { body, cond } => {
                    self.block(body, aliases);
                    self.expr(cond, line, aliases);
                }
                StmtKind::NumericFor {
                    start,
                    limit,
                    step,
                    body,
                    ..
                } => {
                    self.expr(start, line, aliases);
                    self.expr(limit, line, aliases);
                    if let Some(step) = step {
                        self.expr(step, line, aliases);
                    }
                    self.block(body, aliases);
                }
                StmtKind::GenericFor { exprs, body, .. } => {
                    for e in exprs {
                        self.expr(e, line, aliases);
                    }
                    self.block(body, aliases);
                }
                StmtKind::Return { values } => {
                    for e in values {
                        self.expr(e, line, aliases);
                    }
                }
                StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Goto(_)
                | StmtKind::Label(_)
                | StmtKind::TypeAlias { .. } => {}
            }
        }
    }

    fn expr(&mut self, e: &Expr, line: Option<u32>, aliases: &BTreeMap<VarId, String>) {
        crate::walk::each_expr(e, &mut |x| self.visit(x, line, aliases));
    }

    fn visit(&mut self, e: &Expr, line: Option<u32>, aliases: &BTreeMap<VarId, String>) {
        match e {
            Expr::Global(g) if g == "_G" => {
                self.hit(
                    Category::Environment,
                    "_G",
                    Severity::Low,
                    line,
                    DETAIL_GLOBAL_TABLE,
                );
            }
            Expr::Global(g) if g == "load" || g == "loadstring" => self.uses_load = true,
            Expr::Const(Literal::Str(bytes)) => {
                if let Some(found) = endpoint(bytes) {
                    let (kind, value) = found;
                    self.endpoints.push((kind, value, line.unwrap_or(0)));
                }
            }
            Expr::Call { func, args } => {
                if let Some(path) = resolve_path(func, aliases) {
                    if path == "load" || path == "loadstring" {
                        if let Some(bytes) = args.first().and_then(|arg| self.literal_text(arg)) {
                            self.payloads.push((bytes, line.unwrap_or(0)));
                        }
                    }
                    self.call(&path, args, line, aliases);
                }
                self.referenced_args(args, line, aliases);
            }
            Expr::MethodCall { obj, method, args } => {
                let method = String::from_utf8_lossy(method).into_owned();
                if let Some(service) = service_constructor(obj, &method, args, aliases) {
                    self.service(&service, line);
                } else if let Some(base) = resolve_path(obj, aliases) {
                    self.call(&format!("{base}:{method}"), args, line, aliases);
                }
                self.referenced_args(args, line, aliases);
            }
            Expr::Table(entries) => self.table_values(entries, line, aliases),
            _ => {}
        }
    }

    /// A capability stored as a table value is reachable through the table
    /// later, so a literal dispatch table must not hide it. The Luraph-style
    /// VM keeps 'setfenv', 'getfenv' and the rest of its host surface in the
    /// table it dispatches through; classifying only calls and arguments
    /// reported none of those capabilities. A path that is merely tested
    /// ('if os.execute then') is still not a use.
    fn table_values(
        &mut self,
        entries: &[TableEntry],
        line: Option<u32>,
        aliases: &BTreeMap<VarId, String>,
    ) {
        for entry in entries {
            let value = match entry {
                TableEntry::Value(value)
                | TableEntry::Named { value, .. }
                | TableEntry::Indexed { value, .. } => value,
            };
            if let Some(path) = resolve_path(value, aliases) {
                self.call(&path, &[], line, aliases);
            }
        }
    }
}

const DETAIL_GLOBAL_TABLE: &str = "Reads or writes the global table.";

impl<'a> Scan<'a> {
    /// A capability passed to another function is still a capability the
    /// program can reach: `pcall(os.execute, ...)` runs the shell even though
    /// the call site names `pcall`. Only a resolved path counts, so a plain
    /// value or an unresolved expression is not reported.
    fn referenced_args(
        &mut self,
        args: &[Expr],
        line: Option<u32>,
        aliases: &BTreeMap<VarId, String>,
    ) {
        for arg in args {
            let Some(path) = resolve_path(arg, aliases) else {
                continue;
            };
            self.call(&path, &[], line, aliases);
        }
    }

    fn call(
        &mut self,
        path: &str,
        args: &[Expr],
        line: Option<u32>,
        aliases: &BTreeMap<VarId, String>,
    ) {
        match path {
            "os.execute" => {
                self.hit(
                    Category::Process,
                    path,
                    Severity::High,
                    line,
                    "Runs commands through the operating system shell.",
                );
                return;
            }
            "io.popen" => {
                self.hit(
                    Category::Process,
                    path,
                    Severity::High,
                    line,
                    "Starts a shell command and reads its output.",
                );
                return;
            }
            "io.open" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::High,
                    line,
                    "Opens a file for reading, writing or appending.",
                );
                return;
            }
            "io.lines" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::Medium,
                    line,
                    "Iterates over the lines of a file.",
                );
                return;
            }
            "io.input" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::Medium,
                    line,
                    "Redirects or reads the default input file.",
                );
                return;
            }
            "io.output" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::High,
                    line,
                    "Redirects the default output file.",
                );
                return;
            }
            "io.read" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::Low,
                    line,
                    "Reads from the default input file.",
                );
                return;
            }
            "io.write" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::High,
                    line,
                    "Writes to the default output file.",
                );
                return;
            }
            "io.tmpfile" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::Medium,
                    line,
                    "Creates or opens a temporary file.",
                );
                return;
            }
            "os.remove" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::High,
                    line,
                    "Deletes a file.",
                );
                return;
            }
            "os.rename" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::High,
                    line,
                    "Renames or moves a file.",
                );
                return;
            }
            "os.tmpname" => {
                self.hit(
                    Category::Filesystem,
                    path,
                    Severity::Low,
                    line,
                    "Generates a temporary file name.",
                );
                return;
            }
            "load" | "loadstring" => {
                self.hit(
                    Category::DynamicCode,
                    path,
                    Severity::High,
                    line,
                    "Compiles a string as a chunk at runtime.",
                );
                return;
            }
            "loadfile" => {
                self.hit(
                    Category::DynamicCode,
                    path,
                    Severity::High,
                    line,
                    "Loads a file as Lua code.",
                );
                return;
            }
            "dofile" => {
                self.hit(
                    Category::DynamicCode,
                    path,
                    Severity::High,
                    line,
                    "Executes a Lua file at runtime.",
                );
                return;
            }
            "require" => {
                self.hit(
                    Category::DynamicCode,
                    path,
                    Severity::Medium,
                    line,
                    "Loads a module at runtime.",
                );
                return;
            }
            "getfenv" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::Low,
                    line,
                    "Reads a function's environment table.",
                );
                return;
            }
            "setfenv" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::High,
                    line,
                    "Replaces a function's environment table.",
                );
                return;
            }
            "debug.setupvalue" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::High,
                    line,
                    "Writes an upvalue of a function.",
                );
                return;
            }
            "debug.setlocal" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::High,
                    line,
                    "Writes a local variable of a running function.",
                );
                return;
            }
            "debug.upvaluejoin" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::High,
                    line,
                    "Makes one function share another function's upvalue.",
                );
                return;
            }
            "debug.setmetatable" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::Medium,
                    line,
                    "Replaces a value's metatable.",
                );
                return;
            }
            "debug.setuservalue" => {
                self.hit(
                    Category::Environment,
                    path,
                    Severity::Medium,
                    line,
                    "Writes the user value of a userdata.",
                );
                return;
            }
            "debug.getinfo" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Medium,
                    line,
                    "Reads call-stack or function metadata.",
                );
                return;
            }
            "debug.info" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Medium,
                    line,
                    "Reads call-stack or function metadata.",
                );
                return;
            }
            "debug.sethook" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::High,
                    line,
                    "Installs a debug hook that observes execution.",
                );
                return;
            }
            "debug.gethook" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Medium,
                    line,
                    "Reads the installed debug hook.",
                );
                return;
            }
            "debug.getupvalue" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Medium,
                    line,
                    "Reads an upvalue of a function.",
                );
                return;
            }
            "debug.getregistry" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Medium,
                    line,
                    "Reads the debug registry.",
                );
                return;
            }
            "debug.traceback" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Low,
                    line,
                    "Builds a stack trace.",
                );
                return;
            }
            "debug.getmetatable" => {
                self.hit(
                    Category::AntiAnalysis,
                    path,
                    Severity::Low,
                    line,
                    "Reads a value's metatable.",
                );
                return;
            }
            "http.request" | "http.get" | "http.post" => {
                self.hit(
                    Category::Network,
                    path,
                    Severity::High,
                    line,
                    "Sends an HTTP request through a socket library.",
                );
                return;
            }
            "request" | "http_request" | "syn.request" | "performHttpRequest" => {
                self.hit(
                    Category::Network,
                    path,
                    Severity::High,
                    line,
                    "Executes an HTTP request through an injected executor.",
                );
                return;
            }
            "fetch" => {
                self.hit(
                    Category::Network,
                    path,
                    Severity::High,
                    line,
                    "Fetches a remote resource.",
                );
                return;
            }
            "WebSocket.connect" => {
                self.hit(
                    Category::Network,
                    path,
                    Severity::High,
                    line,
                    "Opens a WebSocket connection.",
                );
                return;
            }
            "rawset" => {
                let target = args.first().and_then(|e| resolve_path(e, aliases));
                if target.as_deref() == Some("_G") {
                    self.hit(
                        Category::Environment,
                        path,
                        Severity::High,
                        line,
                        "Writes a global, bypassing the global table's metatable.",
                    );
                }
                return;
            }
            "Instance.new" => {
                if let Some(class) = str_arg(args, 0) {
                    if class == "RemoteEvent" || class == "RemoteFunction" {
                        let api = format!("Instance.new(\"{class}\")");
                        self.hit(Category::Roblox, api, Severity::Medium, line, "Creates a Roblox RemoteEvent or RemoteFunction for client-server messaging.");
                    }
                }
                return;
            }
            _ => {}
        }

        if path == "socket" || path.starts_with("socket.") {
            self.hit(
                Category::Network,
                path,
                Severity::High,
                line,
                "Opens or uses a raw network socket.",
            );
            return;
        }
        if path.starts_with("WebSocket.") {
            self.hit(
                Category::Network,
                path,
                Severity::High,
                line,
                "Uses a WebSocket connection.",
            );
            return;
        }
        if let Some((service, method)) = path.split_once(':') {
            match service {
                "HttpService" => {
                    if matches!(method, "GetAsync" | "PostAsync" | "RequestAsync") {
                        self.hit(
                            Category::Network,
                            path,
                            Severity::High,
                            line,
                            "Sends an HTTP request through the Roblox HttpService.",
                        );
                    }
                    self.hit(
                        Category::Roblox,
                        service,
                        Severity::Medium,
                        line,
                        "Uses the Roblox HttpService.",
                    );
                    return;
                }
                "DataStoreService" => {
                    self.hit(
                        Category::Roblox,
                        path,
                        Severity::High,
                        line,
                        "Reads or writes Roblox persistent data storage.",
                    );
                    return;
                }
                "MarketplaceService" => {
                    self.hit(
                        Category::Roblox,
                        path,
                        Severity::High,
                        line,
                        "Uses Roblox commerce and purchase APIs.",
                    );
                    return;
                }
                _ => {}
            }
        }
    }

    fn service(&mut self, service: &str, line: Option<u32>) {
        let (severity, detail) = match service {
            "HttpService" => (Severity::Medium, "Uses the Roblox HttpService."),
            "DataStoreService" => (Severity::High, "Accesses Roblox persistent data storage."),
            "MarketplaceService" => (
                Severity::High,
                "Accesses Roblox commerce and purchase APIs.",
            ),
            _ => (Severity::Low, "Acquires a Roblox service."),
        };
        self.hit(Category::Roblox, service, severity, line, detail);
    }
}

/// One alias binding and the shape that carries it.
struct AliasCandidate {
    value: Expr,
    /// The binding is declared bare and stored once in the following
    /// statements, so the facts count the declaration as a second definition.
    deferred: bool,
}

/// Collect the bindings whose visible value is exactly one expression.
///
/// Two shapes count: a declaration with the expression as its initialiser, and
/// a bare declaration followed by a single unconditional store in the same
/// block. The second is the shape that hides the target from a name-based
/// reader: `local run` then `run = os.execute`. The store is only accepted
/// when nothing between the declaration and it can read or write the binding,
/// so every read the alias covers happens after the store.
fn resolve_aliases(module: &Module, facts: &ModuleFacts) -> BTreeMap<VarId, String> {
    let mut candidates: BTreeMap<VarId, AliasCandidate> = BTreeMap::new();
    for function in &module.functions {
        // A label can be reached from anywhere in the body, so a store that
        // looks like it dominates every read may not.
        if facts::has_goto(&function.body) {
            continue;
        }
        crate::walk::each_block(&function.body, &mut |block| {
            for (index, st) in block.stmts.iter().enumerate() {
                let StmtKind::Local { vars, values } = &st.kind else {
                    continue;
                };
                for (slot, var) in vars.iter().enumerate() {
                    if let Some(value) = values.get(slot) {
                        if vars.len() == 1 && values.len() == 1 {
                            candidates.insert(
                                *var,
                                AliasCandidate { value: value.clone(), deferred: false },
                            );
                        }
                        continue;
                    }
                    // A later target of a declaration that does have values
                    // may receive a multiple return, so only a fully bare
                    // declaration is the deferred shape.
                    if values.is_empty() {
                        if let Some(value) = deferred_alias_value(block, index, *var) {
                            candidates.insert(
                                *var,
                                AliasCandidate { value, deferred: true },
                            );
                        }
                    }
                }
            }
        });
    }
    let eligible: Vec<(VarId, Expr)> = candidates
        .into_iter()
        .filter(|(var, candidate)| {
            let Some(vf) = facts.vars.get(*var as usize) else {
                return false;
            };
            if vf.captured || vf.captured_write {
                return false;
            }
            if !candidate.deferred {
                // An initialiser is the only write; a loop only re-runs it.
                return vf.defs == 1;
            }
            // A deferred store is the declaration's nil write plus one store.
            // A loop body is refused: the store would run once per lap, which
            // the single-store shape does not model.
            !vf.assigned_in_loop && vf.defs == 2
        })
        .map(|(var, candidate)| (var, candidate.value))
        .collect();
    let mut resolved: BTreeMap<VarId, String> = BTreeMap::new();
    loop {
        let mut changed = false;
        for (var, expr) in &eligible {
            if resolved.contains_key(var) {
                continue;
            }
            if let Some(path) = resolve_path(expr, &resolved) {
                resolved.insert(*var, path);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    resolved
}

/// The stored value of a bare declaration followed by one assignment.
///
/// `local run` followed by `run = os.execute` is the same alias as
/// `local run = os.execute`, but the declaration writes nil first. The store
/// is only accepted while every statement between it and the declaration is
/// another assignment that neither reads nor writes the binding: then the
/// store runs unconditionally before any read the alias would cover.
fn deferred_alias_value(block: &Block, decl: usize, var: VarId) -> Option<Expr> {
    for later in &block.stmts[decl + 1..] {
        let StmtKind::Assign { targets, values } = &later.kind else {
            return None;
        };
        let mut stored = None;
        for (slot, target) in targets.iter().enumerate() {
            match target {
                Place::Var(w) if *w == var => {
                    if stored.is_some() {
                        return None;
                    }
                    stored = Some(values.get(slot)?.clone());
                }
                Place::Var(_) | Place::Global(_) => {}
                Place::Index { obj, key } => {
                    if facts::mentions_var(obj, var) || facts::mentions_var(key, var) {
                        return None;
                    }
                }
            }
        }
        if values.iter().any(|value| facts::mentions_var(value, var)) {
            return None;
        }
        if let Some(value) = stored {
            return Some(value);
        }
    }
    None
}

/// Resolve an expression to a dotted API path. Only globals, single-assignment
/// aliases and string-key indexing participate; everything else is unknown.
fn resolve_path(expr: &Expr, aliases: &BTreeMap<VarId, String>) -> Option<String> {
    match expr {
        Expr::Global(name) => Some(name.clone()),
        Expr::Var(id) => aliases.get(id).cloned(),
        Expr::Index(obj, key) => {
            let key = match key.as_ref() {
                Expr::Const(Literal::Str(bytes)) => bytes,
                _ => return None,
            };
            let base = resolve_path(obj, aliases)?;
            Some(format!("{base}.{}", String::from_utf8_lossy(key)))
        }
        Expr::Truncate(inner) => resolve_path(inner, aliases),
        Expr::TypeAssert(inner, _) => resolve_path(inner, aliases),
        Expr::MethodCall { obj, method, args } => {
            let method = String::from_utf8_lossy(method);
            service_constructor(obj, &method, args, aliases)
        }
        _ => None,
    }
}

/// Recognize game:GetService("X"), Game:GetService("X") and
/// workspace:GetService("X") as a reference to the service X.
fn service_constructor(
    expr: &Expr,
    method: &str,
    args: &[Expr],
    aliases: &BTreeMap<VarId, String>,
) -> Option<String> {
    if method != "GetService" {
        return None;
    }
    let base = resolve_path(expr, aliases)?;
    if !matches!(base.as_str(), "game" | "Game" | "workspace" | "Workspace") {
        return None;
    }
    str_arg(args, 0)
}

fn str_arg(args: &[Expr], index: usize) -> Option<String> {
    let bytes = args.get(index)?.as_const()?.as_str()?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn endpoint(bytes: &[u8]) -> Option<(String, String)> {
    let text = String::from_utf8_lossy(bytes);
    let lower = text.to_ascii_lowercase();
    let kind = if lower.contains("discord.com/api/webhooks")
        || lower.contains("discordapp.com/api/webhooks")
    {
        "webhook"
    } else if lower.contains("http://") || lower.contains("https://") {
        "url"
    } else {
        return None;
    };
    Some((kind.to_string(), truncate(&text, 200)))
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn build(scan: Scan, source: bool) -> RiskReport {
    let Scan {
        hits,
        endpoints: raw_endpoints,
        uses_load,
        ..
    } = scan;
    let mut combined: BTreeMap<(Category, String), CapabilityUse> = BTreeMap::new();
    let mut seen_lines: BTreeMap<(Category, String), BTreeSet<u32>> = BTreeMap::new();
    for hit in hits {
        let key = (hit.category, hit.api);
        let seen = seen_lines.entry(key.clone()).or_default();
        let entry = combined
            .entry(key.clone())
            .or_insert_with(|| CapabilityUse {
                category: hit.category,
                api: key.1.clone(),
                severity: hit.severity,
                line: hit.line.unwrap_or(0),
                count: 0,
                detail: hit.detail.to_string(),
            });
        if hit.severity > entry.severity {
            entry.severity = hit.severity;
            entry.detail = hit.detail.to_string();
        }
        match hit.line {
            Some(line) => {
                if entry.line == 0 || line < entry.line {
                    entry.line = line;
                }
                if seen.insert(line) {
                    entry.count = entry.count.saturating_add(1);
                }
            }
            None => entry.count = entry.count.saturating_add(1),
        }
    }
    let mut capabilities: Vec<CapabilityUse> = combined.into_values().collect();
    capabilities.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.api.cmp(&b.api))
            .then_with(|| a.line.cmp(&b.line))
    });

    let mut by_value: BTreeMap<String, (u32, String)> = BTreeMap::new();
    for (kind, value, line) in raw_endpoints {
        match by_value.get(&value) {
            Some((existing, _)) if *existing <= line => {}
            _ => {
                by_value.insert(value, (line, kind));
            }
        }
    }
    let mut endpoints: Vec<Endpoint> = by_value
        .into_iter()
        .map(|(value, (line, kind))| Endpoint { kind, value, line })
        .collect();
    endpoints.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.value.cmp(&b.value)));

    let present: BTreeSet<Category> = capabilities.iter().map(|c| c.category).collect();
    let mut score: u32 = present.iter().map(|c| c.weight()).sum();
    if present.contains(&Category::Network) && endpoints.iter().any(|e| e.kind == "webhook") {
        score += 15;
    }
    let score = score.min(100) as u8;
    let level = match score {
        0 => RiskLevel::None,
        1..=24 => RiskLevel::Low,
        25..=49 => RiskLevel::Medium,
        50..=74 => RiskLevel::High,
        _ => RiskLevel::Critical,
    };

    let mut summary = Vec::new();
    for category in Category::ORDER {
        if !present.contains(&category) {
            continue;
        }
        let api = capabilities
            .iter()
            .find(|c| c.category == category)
            .map(|c| c.api.as_str())
            .unwrap_or("");
        summary.push(sentence(category, api));
    }
    if !endpoints.is_empty() {
        summary.push(format!(
            "References {} external endpoint(s).",
            endpoints.len()
        ));
    }

    let mut notes = vec![
        "Capabilities are inferred from resolved API references in the input. A target computed at runtime, or code fetched at runtime, cannot be classified statically.".to_string(),
        "A resolved API path counts as a capability both when it is called and when it is passed to another function, such as pcall(os.execute, ...).".to_string(),
        "The score measures capability breadth, not malicious intent.".to_string(),
        "Endpoints are read from individual string literals; a URL assembled by concatenation is reported as its literal fragments.".to_string(),
        "Only single-assignment locals are followed; values passed through parameters, table fields or return values are not resolved.".to_string(),
    ];
    if uses_load {
        notes.push(
            "Only literal chunk text passed to load or loadstring is followed; a chunk built at runtime, read from a reader function or fetched from the network stays unknown."
                .to_string(),
        );
    }
    if !source {
        notes.push("Source text was not supplied, so line numbers are 0; use assess_with_source to resolve them.".to_string());
    }

    RiskReport {
        score,
        level,
        capabilities,
        endpoints,
        summary,
        notes,
        loaded: Vec::new(),
    }
}

fn sentence(category: Category, api: &str) -> String {
    match category {
        Category::Process => format!("Can execute shell commands ({api})."),
        Category::Filesystem => format!("Can read or write files ({api})."),
        Category::DynamicCode => format!("Can load and execute code at runtime ({api})."),
        Category::Network => format!("Can contact the network ({api})."),
        Category::Environment => format!("Can inspect or modify its environment ({api})."),
        Category::Roblox => {
            if api.starts_with("DataStoreService") {
                format!("Uses Roblox persistence services ({api}).")
            } else if api.starts_with("MarketplaceService") {
                format!("Uses Roblox commerce APIs ({api}).")
            } else {
                format!("Uses Roblox services ({api}).")
            }
        }
        Category::AntiAnalysis => format!("Probes the debug interface ({api})."),
    }
}
