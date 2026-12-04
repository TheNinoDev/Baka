//! Heuristic detection of constructs that commonly appear in obfuscated Lua.
//!
//! These findings describe what the program *does* structurally. They are not
//! obfuscator fingerprints, and they never change the reconstruction result on
//! their own: they explain why a program scored as suspicious and point the
//! user at the constructs the transform pipeline can recover.

use baka_ir::*;
use baka_parser::{BinOp, SourceMap, Span};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    /// Stable machine-readable identifier.
    pub kind: String,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub line: u32,
    pub evidence: Vec<String>,
}

impl Finding {
    fn new(kind: &str, severity: Severity, title: &str, detail: String, line: u32) -> Self {
        Self {
            kind: kind.to_string(),
            severity,
            title: title.to_string(),
            detail,
            line,
            evidence: Vec::new(),
        }
    }
}

pub fn detect(module: &Module, source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    // Every statement asks for its line. Counting newlines from the start of the
    // source for each of them is quadratic: a single-line three-megabyte payload
    // scans gigabytes. The map is built once and answered by binary search.
    let lines = SourceMap::new(source);
    let line_of = |span: Span| lines.line_col(span.start).0;
    let mut dynamic: BTreeSet<String> = BTreeSet::new();
    let mut debug: BTreeSet<String> = BTreeSet::new();
    let mut encoded: Vec<(u32, Vec<u8>, String)> = Vec::new();
    let mut pools: Vec<(usize, u32)> = Vec::new();
    let mut decoder_loops: Vec<(u32, BTreeSet<String>, usize)> = Vec::new();
    let mut opaque: Vec<(u32, String)> = Vec::new();
    let mut flatten: Vec<(u32, usize, usize)> = Vec::new();

    for f in &module.functions {
        scan_block(
            &f.body,
            &lines,
            &mut dynamic,
            &mut debug,
            &mut encoded,
            &mut pools,
            &mut decoder_loops,
            &mut opaque,
            &mut flatten,
        );
    }

    if !dynamic.is_empty() {
        let mut f = Finding::new(
            "dynamic-code",
            Severity::High,
            "Dynamic code loading",
            format!(
                "The program references {} API(s) that execute source or switch environments at runtime. Reconstruction must model these calls rather than merely rename them.",
                dynamic.len()
            ),
            0,
        );
        f.evidence = dynamic.iter().cloned().collect();
        findings.push(f);
    }
    if !debug.is_empty() {
        let mut f = Finding::new(
            "debug-introspection",
            Severity::Medium,
            "Debug library introspection",
            "The program inspects its own environment or call stack, which is commonly used to detect analysis.".into(),
            0,
        );
        f.evidence = debug.iter().cloned().collect();
        findings.push(f);
    }
    if !encoded.is_empty() {
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, s, kind) in &encoded {
            *kinds.entry(kind.as_str()).or_default() += 1;
            let _ = s;
        }
        let mut f = Finding::new(
            "encoded-payload",
            Severity::High,
            "Encoded payload data",
            format!(
                "{} long string literal(s) look like encoded data. The constant evaluator will try to resolve purely computed decoding expressions.",
                encoded.len()
            ),
            line_of(module.functions[module.main as usize].span),
        );
        f.evidence = kinds
            .iter()
            .map(|(k, n)| format!("{n} x {k}"))
            .collect();
        findings.push(f);
    }
    if !pools.is_empty() {
        for (count, line) in pools.iter().take(8) {
            findings.push(Finding::new(
                "constant-pool",
                Severity::Medium,
                "Large constant table",
                format!("A table literal holds {count} constant entries. Large pools are typical of bytecode and lookup-table obfuscation."),
                *line,
            ));
        }
    }
    for (line, names, count) in &decoder_loops {
        let mut f = Finding::new(
            "decoder-loop",
            Severity::High,
            "Decoding loop",
            format!(
                "A loop combines {} string/bit operations over {count} call site(s). This is the usual shape of an inline decoder.",
                names.len()
            ),
            *line,
        );
        f.evidence = names.iter().cloned().collect();
        findings.push(f);
    }
    // One physical line can hold dozens of flattened branches. Reporting the
    // same provable condition once per branch floods the analysis of a
    // single-line payload; group equal verdicts on the same line and keep the
    // occurrence count as evidence.
    let mut opaque_groups: BTreeMap<(u32, String), usize> = BTreeMap::new();
    for (line, desc) in &opaque {
        *opaque_groups.entry((*line, desc.clone())).or_default() += 1;
    }
    for ((line, desc), count) in opaque_groups {
        let detail = if count == 1 {
            format!("A branch condition is provably {desc}, so one path is dead code that the pipeline can remove.")
        } else {
            format!("{count} branch conditions are provably {desc}; each removes one dead path.")
        };
        let mut finding = Finding::new(
            "opaque-predicate",
            Severity::Medium,
            "Constant or tautological branch",
            detail,
            line,
        );
        if count > 1 {
            finding.evidence.push(format!("{count} occurrences on line {line}"));
        }
        findings.push(finding);
    }
    for (line, branches, assignments) in &flatten {
        findings.push(Finding::new(
            "flattened-dispatch",
            Severity::High,
            "Flattened control flow",
            format!(
                "A loop dispatches between {branches} state branches with {assignments} state assignment(s). This is control-flow flattening; the unflattening pass attempts to recover the original block order."
            ),
            *line,
        ));
    }
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.line.cmp(&b.line)));
    findings
}

struct Scan<'a> {
    lines: &'a SourceMap,
    cur_line: u32,
    dynamic: &'a mut BTreeSet<String>,
    debug: &'a mut BTreeSet<String>,
    encoded: &'a mut Vec<(u32, Vec<u8>, String)>,
    pools: &'a mut Vec<(usize, u32)>,
    decoder_loops: &'a mut Vec<(u32, BTreeSet<String>, usize)>,
    opaque: &'a mut Vec<(u32, String)>,
    flatten: &'a mut Vec<(u32, usize, usize)>,
    /// Span starts of dispatch `if` chains already reported as a loop. Without
    /// this the same construct would produce one finding for the loop and one
    /// for its inner conditional.
    reported: BTreeSet<u32>,
}

fn scan_block<'a>(block: &'a Block, lines: &'a SourceMap, dynamic: &'a mut BTreeSet<String>, debug: &'a mut BTreeSet<String>, encoded: &'a mut Vec<(u32, Vec<u8>, String)>, pools: &'a mut Vec<(usize, u32)>, decoder_loops: &'a mut Vec<(u32, BTreeSet<String>, usize)>, opaque: &'a mut Vec<(u32, String)>, flatten: &'a mut Vec<(u32, usize, usize)>) {
    let mut scan = Scan { lines, cur_line: 0, dynamic, debug, encoded, pools, decoder_loops, opaque, flatten, reported: BTreeSet::new() };
    scan.visit_block(block, 0);
}

impl<'a> Scan<'a> {
    fn line(&self, span: Span) -> u32 {
        self.lines.line_col(span.start).0
    }

    fn visit_block(&mut self, b: &Block, depth: u32) {
        let _ = depth;
        for st in &b.stmts {
            self.stmt(st);
        }
    }

    fn stmt(&mut self, st: &Statement) {
        self.cur_line = self.line(st.span);
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    self.expr(e);
                }
            }
            StmtKind::Assign { targets, values } => {
                for e in values {
                    self.expr(e);
                }
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        self.expr(obj);
                        self.expr(key);
                    }
                }
            }
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Do(b) => self.visit_block(b, 0),
            StmtKind::If { branches, else_block } => {
                for (cond, b) in branches {
                    self.expr(cond);
                    if let Some(desc) = constant_condition(cond) {
                        self.opaque.push((self.line(st.span), desc));
                    }
                    self.visit_block(b, 0);
                }
                if let Some(b) = else_block {
                    self.visit_block(b, 0);
                }
                if !self.reported.contains(&(st.span.start as usize as u32)) {
                    if let Some((branches, assignments)) = flattened_if(branches) {
                        if branches >= 3 {
                            self.flatten
                                .push((self.line(st.span), branches, assignments));
                        }
                    }
                }
            }
            StmtKind::While { cond, body } => {
                self.expr(cond);
                if is_true(cond) {
                    if let Some((if_start, branches, assignments)) = dispatch_chain(body) {
                        self.reported.insert(if_start);
                        self.flatten.push((self.line(st.span), branches, assignments));
                    }
                } else if let Some(desc) = constant_condition(cond) {
                    self.opaque.push((self.line(st.span), desc));
                }
                let names = decoder_features(body);
                if names.len() >= 2 {
                    let count = names.len();
                    self.decoder_loops.push((self.line(st.span), names, count));
                }
                self.visit_block(body, 0);
            }
            StmtKind::Repeat { body, cond } => {
                let names = decoder_features(body);
                if names.len() >= 2 {
                    let count = names.len();
                    self.decoder_loops.push((self.line(st.span), names, count));
                }
                self.visit_block(body, 0);
                self.expr(cond);
                if let Some(desc) = constant_condition(cond) {
                    self.opaque.push((self.line(st.span), desc));
                }
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                self.expr(start);
                self.expr(limit);
                if let Some(s) = step {
                    self.expr(s);
                }
                let names = decoder_features(body);
                if names.len() >= 2 {
                    let count = names.len();
                    self.decoder_loops.push((self.line(st.span), names, count));
                }
                self.visit_block(body, 0);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    self.expr(e);
                }
                let names = decoder_features(body);
                if names.len() >= 2 {
                    let count = names.len();
                    self.decoder_loops.push((self.line(st.span), names, count));
                }
                self.visit_block(body, 0);
            }
            StmtKind::Return { values } => {
                for e in values {
                    self.expr(e);
                }
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Const(Literal::Str(s)) => {
                if s.len() >= 64 {
                    if let Some(kind) = encoded_kind(s) {
                        self.encoded.push((self.cur_line, s.clone(), kind.to_string()));
                    }
                }
            }
            Expr::Global(g) => {
                if matches!(
                    g.as_str(),
                    "load" | "loadstring" | "loadfile" | "dofile" | "getfenv" | "setfenv" | "newproxy"
                ) {
                    self.dynamic.insert(g.clone());
                }
            }
            // The visitor below catches Index(Global("debug"), ...) directly.
            Expr::Table(entries) => {
                if entries.len() >= 24
                    && entries.iter().all(|entry| match entry {
                        TableEntry::Value(v) => v.is_literal(),
                        TableEntry::Named { value, .. } => value.is_literal(),
                        TableEntry::Indexed { .. } => false,
                    })
                {
                    self.pools.push((entries.len(), self.cur_line));
                }
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) => self.expr(v),
                        TableEntry::Named { value, .. } => self.expr(value),
                        TableEntry::Indexed { key, value } => {
                            self.expr(key);
                            self.expr(value);
                        }
                    }
                }
            }
            Expr::Index(obj, key) => {
                if let (Expr::Global(g), Expr::Const(Literal::Str(m))) = (obj.as_ref(), key.as_ref()) {
                    if g == "debug" {
                        self.debug.insert(format!("debug.{}", String::from_utf8_lossy(m)));
                    }
                }
                self.expr(obj);
                self.expr(key);
            }
            Expr::Call { func, args } => {
                if let Expr::Global(g) = func.as_ref() {
                    if matches!(g.as_str(), "load" | "loadstring" | "dofile") {
                        self.dynamic.insert(g.clone());
                    }
                }
                self.expr(func);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::MethodCall { obj, method, args } => {
                let m = String::from_utf8_lossy(method);
                if m == "debug" {
                    self.debug.insert("debug".into());
                }
                self.expr(obj);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::Unary { operand, .. } => self.expr(operand),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => self.expr(inner),
            Expr::IfExpr { cond, then_body, else_body } => {
                self.expr(cond);
                self.expr(then_body);
                self.expr(else_body);
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPartIr::Expr(x) = p {
                        self.expr(x);
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_true(e: &Expr) -> bool {
    matches!(e, Expr::Const(Literal::Bool(true)))
}

fn constant_condition(e: &Expr) -> Option<String> {
    match e {
        Expr::Const(l) => Some(if l.truthy() { "always true".into() } else { "always false".into() }),
        Expr::Binary { op, lhs, rhs } if same_expr(lhs, rhs) => match op {
            BinOp::Eq | BinOp::Le | BinOp::Ge => Some("always true".into()),
            BinOp::Ne | BinOp::Lt | BinOp::Gt => Some("always false".into()),
            _ => None,
        },
        Expr::Binary { op: BinOp::And, lhs, rhs } => {
            if lhs.is_literal() && rhs.is_literal() {
                Some(format!("always {}", lhs.as_const().unwrap().truthy() && rhs.as_const().unwrap().truthy()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Var(x), Expr::Var(y)) => x == y,
        (Expr::Global(x), Expr::Global(y)) => x == y,
        (Expr::Const(x), Expr::Const(y)) => x.key_bits() == y.key_bits(),
        _ => false,
    }
}

/// A state expression a dispatcher tests against integer or string keys.
#[derive(Clone, PartialEq, Eq)]
enum StateKey {
    Var(VarId),
    Cell(VarId, LiteralKey),
}

#[derive(Clone, PartialEq, Eq)]
enum LiteralKey {
    Int(i64),
    Str(Vec<u8>),
}

fn literal_key(e: &Expr) -> Option<LiteralKey> {
    match e.as_literal()? {
        Literal::Int(i) => Some(LiteralKey::Int(i)),
        Literal::Num(n) if n.is_finite() && n.fract() == 0.0 => {
            Some(LiteralKey::Int(n as i64))
        }
        Literal::Str(s) => Some(LiteralKey::Str(s)),
        _ => None,
    }
}

fn state_key(e: &Expr) -> Option<StateKey> {
    match e {
        Expr::Var(v) => Some(StateKey::Var(*v)),
        Expr::Index(obj, key) => match obj.as_ref() {
            Expr::Var(v) => Some(StateKey::Cell(*v, literal_key(key)?)),
            _ => None,
        },
        _ => None,
    }
}

fn condition_state_key(cond: &Expr) -> Option<StateKey> {
    match cond {
        Expr::Binary { op: BinOp::Eq, lhs, rhs } => {
            if lhs.is_literal() {
                state_key(rhs)
            } else if rhs.is_literal() {
                state_key(lhs)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn count_var_writes(body: &Block, var: VarId) -> usize {
    body.stmts
        .iter()
        .filter(|st| {
            matches!(&st.kind, StmtKind::Assign { targets, .. }
                if targets.iter().any(|t| matches!(t, Place::Var(x) if *x == var)))
        })
        .count()
}

fn count_cell_writes(body: &Block, table: VarId, key: &LiteralKey) -> usize {
    body.stmts
        .iter()
        .filter(|st| {
            matches!(&st.kind, StmtKind::Assign { targets, .. }
                if targets.iter().any(|t| match t {
                    Place::Index { obj, key: k } =>
                        obj.as_var() == Some(table) && literal_key(k).as_ref() == Some(key),
                    _ => false,
                }))
        })
        .count()
}

fn flattened_if(branches: &[(Expr, Block)]) -> Option<(usize, usize)> {
    let mut state: Option<StateKey> = None;
    let mut assignments = 0;
    for (cond, body) in branches {
        let key = condition_state_key(cond)?;
        if let Some(prev) = &state {
            if *prev != key {
                return None;
            }
        } else {
            state = Some(key.clone());
        }
        assignments += match &key {
            StateKey::Var(v) => count_var_writes(body, *v),
            StateKey::Cell(t, k) => count_cell_writes(body, *t, k),
        };
    }
    Some((branches.len(), assignments))
}

/// A dispatcher whose state cell is read into a snapshot local once per
/// iteration: a local bound to an index expression, followed by equality tests
/// on that local.
fn snapshot_dispatch(branches: &[(Expr, Block)], snapshot: VarId) -> Option<(usize, usize)> {
    let mut assignments = 0;
    for (cond, body) in branches {
        match condition_state_key(cond)? {
            StateKey::Var(v) if v == snapshot => {}
            _ => return None,
        }
        // The snapshot is only ever equal to a branch key; the branch writes
        // the cell it was read from. Detection does not need to prove that the
        // cell is the same one, but it does require a state-shaped write.
        assignments += body
            .stmts
            .iter()
            .filter(|st| {
                matches!(&st.kind, StmtKind::Assign { targets, .. }
                    if targets.iter().any(|t| matches!(t, Place::Index { .. })))
            })
            .count();
    }
    Some((branches.len(), assignments))
}

fn dispatch_chain(body: &Block) -> Option<(u32, usize, usize)> {
    let mut snapshot: Option<VarId> = None;
    for (index, st) in body.stmts.iter().enumerate() {
        if let StmtKind::Local { vars, values } = &st.kind {
            snapshot = match (vars.as_slice(), values.as_slice()) {
                ([var], [Expr::Index(obj, _)]) if obj.as_var().is_some() => Some(*var),
                _ => None,
            };
        }
        if let StmtKind::If { branches, .. } = &st.kind {
            let prev_is_snapshot = index > 0
                && matches!(&body.stmts[index - 1].kind, StmtKind::Local { vars, .. }
                    if vars.len() == 1 && Some(vars[0]) == snapshot);
            if let (true, Some(state)) = (prev_is_snapshot, snapshot) {
                if let Some((count, assignments)) = snapshot_dispatch(branches, state) {
                    if count >= 3 && assignments > 0 {
                        return Some((st.span.start as u32, count, assignments));
                    }
                }
            }
            if let Some((count, assignments)) = flattened_if(branches) {
                if count >= 3 && assignments > 0 {
                    return Some((st.span.start as u32, count, assignments));
                }
            }
        }
    }
    None
}

const DECODER_OPS: &[&str] = &[
    "byte", "char", "sub", "rep", "reverse", "gsub", "format", "concat", "bxor", "band", "bor",
    "lshift", "rshift", "extract", "unpack", "pack", "insert",
];

fn decoder_features(block: &Block) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    fn expr(e: &Expr, names: &mut BTreeSet<String>) {
        match e {
            Expr::MethodCall { obj, method, args } => {
                let m = String::from_utf8_lossy(method).into_owned();
                if DECODER_OPS.contains(&m.as_str()) {
                    names.insert(m);
                }
                expr(obj, names);
                for a in args {
                    expr(a, names);
                }
            }
            Expr::Call { func, args } => {
                if let Expr::Index(obj, key) = func.as_ref() {
                    if let Expr::Const(Literal::Str(m)) = key.as_ref() {
                        let m = String::from_utf8_lossy(m).into_owned();
                        if DECODER_OPS.contains(&m.as_str()) {
                            names.insert(m);
                        }
                    }
                    expr(obj, names);
                }
                expr(func, names);
                for a in args {
                    expr(a, names);
                }
            }
            Expr::Index(a, b) => {
                expr(a, names);
                expr(b, names);
            }
            Expr::Binary { lhs, rhs, .. } => {
                expr(lhs, names);
                expr(rhs, names);
            }
            Expr::Unary { operand, .. } => expr(operand, names),
            Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr(inner, names),
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) | TableEntry::Named { value: v, .. } => expr(v, names),
                        TableEntry::Indexed { key, value } => {
                            expr(key, names);
                            expr(value, names);
                        }
                    }
                }
            }
            Expr::IfExpr { cond, then_body, else_body } => {
                expr(cond, names);
                expr(then_body, names);
                expr(else_body, names);
            }
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPartIr::Expr(x) = p {
                        expr(x, names);
                    }
                }
            }
            _ => {}
        }
    }
    fn stmt(st: &Statement, names: &mut BTreeSet<String>) {
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    expr(e, names);
                }
            }
            StmtKind::Assign { targets, values, .. } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        expr(obj, names);
                        expr(key, names);
                    }
                }
                for e in values {
                    expr(e, names);
                }
            }
            StmtKind::Expr(e) => expr(e, names),
            StmtKind::Do(b) => visit_block(b, names),
            StmtKind::If { branches, else_block } => {
                for (c, b) in branches {
                    expr(c, names);
                    visit_block(b, names);
                }
                if let Some(b) = else_block {
                    visit_block(b, names);
                }
            }
            StmtKind::While { cond, body } => {
                expr(cond, names);
                visit_block(body, names);
            }
            StmtKind::Repeat { body, cond } => {
                visit_block(body, names);
                expr(cond, names);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                expr(start, names);
                expr(limit, names);
                if let Some(s) = step {
                    expr(s, names);
                }
                visit_block(body, names);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    expr(e, names);
                }
                visit_block(body, names);
            }
            StmtKind::Return { values } => {
                for e in values {
                    expr(e, names);
                }
            }
            _ => {}
        }
    }
    fn visit_block(b: &Block, names: &mut BTreeSet<String>) {
        for st in &b.stmts {
            stmt(st, names);
        }
    }
    visit_block(block, &mut names);
    names
}

fn encoded_kind(s: &[u8]) -> Option<&'static str> {
    if s.len() < 32 {
        return None;
    }
    let printable = s.iter().filter(|b| (0x20..=0x7e).contains(*b) || **b == b'\n' || **b == b'\r' || **b == b'\t').count();
    if printable * 10 < s.len() * 8 {
        return Some("binary");
    }
    let base64 = s
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'/' | b'=' | b'-' | b'_'));
    if base64 && s.iter().any(|b| b.is_ascii_uppercase()) && s.iter().any(|b| b.is_ascii_lowercase()) {
        return Some("base64-like");
    }
    let hex = s.iter().all(|b| b.is_ascii_hexdigit());
    if hex {
        return Some("hex");
    }
    let escaped = s.iter().filter(|b| **b == b'\\' || **b == b'x').count();
    if escaped * 5 > s.len() && printable == s.len() {
        return Some("escaped");
    }
    if entropy(s) > 5.4 {
        return Some("high-entropy");
    }
    None
}

fn entropy(s: &[u8]) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in s {
        counts[*b as usize] += 1;
    }
    let len = s.len() as f64;
    let mut e = 0.0;
    for c in counts {
        if c > 0 {
            let p = c as f64 / len;
            e -= p * p.log2();
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(src: &str) -> Vec<Finding> {
        let chunk = baka_parser::parse(src).expect("parse");
        let module = baka_ir::lower_chunk(&chunk).expect("lower");
        detect(&module, src)
    }

    fn dispatches(src: &str) -> usize {
        findings(src)
            .iter()
            .filter(|f| f.kind == "flattened-dispatch")
            .count()
    }

    #[test]
    fn detects_a_scalar_dispatcher() {
        let src = r#"local pc = 1
local out = ""
while true do
  if pc == 1 then out = out .. "a" pc = 2
  elseif pc == 2 then out = out .. "b" pc = 3
  elseif pc == 3 then break end
end
return out"#;
        assert_eq!(dispatches(src), 1);
    }

    #[test]
    fn detects_a_direct_table_dispatcher() {
        let src = r#"local pc = { 1 }
local out = ""
while true do
  if pc[1] == 1 then out = out .. "a" pc[1] = 2
  elseif pc[1] == 2 then out = out .. "b" pc[1] = 3
  elseif pc[1] == 3 then break end
end
return out"#;
        assert_eq!(dispatches(src), 1);
    }

    #[test]
    fn detects_a_snapshot_table_dispatcher() {
        let src = r#"local pc = { 1 }
local out = ""
while true do
  local s = pc[1]
  if s == 1 then out = out .. "a" pc[1] = 2
  elseif s == 2 then out = out .. "b" pc[1] = 3
  elseif s == 3 then break end
end
return out"#;
        assert_eq!(dispatches(src), 1);
    }

    #[test]
    fn equal_opaque_verdicts_on_one_line_are_aggregated() {
        // A single-line payload can hold dozens of provable branches. One
        // finding per branch buries every other finding; the count is kept.
        let src = "local x = 1; if x == x then x = 2 end; if x == x then x = 3 end\nreturn x\n";
        let opaque: Vec<Finding> = findings(src)
            .into_iter()
            .filter(|f| f.kind == "opaque-predicate")
            .collect();
        assert_eq!(opaque.len(), 1, "{opaque:#?}");
        assert!(opaque[0].detail.contains("2 branch conditions"), "{}", opaque[0].detail);
        assert!(
            opaque[0].evidence.iter().any(|e| e == "2 occurrences on line 1"),
            "{:?}",
            opaque[0].evidence
        );
    }
}
