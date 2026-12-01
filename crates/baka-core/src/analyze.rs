//! Structural analysis reports.
//!
//! Everything here is derived from the MIR and the exact source text. No
//! heuristic result is presented as a fact about the program's behavior unless
//! the analysis actually established it.

use baka_analysis::{collect, detect, measure, Finding};
use baka_ir::{Expr, Literal, Module};
use baka_parser::SourceMap;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct FunctionSummary {
    pub id: u32,
    pub name: String,
    pub parent: Option<u32>,
    pub params: usize,
    pub vararg: bool,
    pub upvalues: usize,
    pub statements: u32,
    pub expressions: u32,
    pub branches: u32,
    pub loops: u32,
    pub calls: u32,
    pub cyclomatic: u32,
    pub origin: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CallEdge {
    pub from: u32,
    pub from_name: String,
    pub to: String,
    pub to_function: Option<u32>,
    pub via: String,
    pub line: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct StringLiteral {
    /// Lossy UTF-8 view, safe for JSON. Use the byte count for the real size.
    pub text: String,
    pub bytes: usize,
    pub count: u32,
    /// Line of the statement that contains the first occurrence.
    pub line: u32,
    pub printable: bool,
    /// Shannon entropy per byte, rounded to three decimals.
    pub entropy: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiteralInventory {
    pub strings: Vec<StringLiteral>,
    pub string_count: u64,
    pub string_bytes: u64,
    pub distinct_strings: usize,
    pub numbers: u64,
    pub booleans: u64,
    pub nils: u64,
    /// Strings omitted from the list because the inventory cap was reached.
    pub omitted: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct AnalysisReport {
    pub ok: bool,
    pub language: String,
    pub lines: u64,
    pub bytes: u64,
    pub functions: Vec<FunctionSummary>,
    pub calls: Vec<CallEdge>,
    pub globals: Vec<String>,
    pub literals: LiteralInventory,
    pub findings: Vec<Finding>,
    pub risk: baka_analysis::RiskReport,
    pub metrics: baka_analysis::ProgramMetrics,
    pub notes: Vec<String>,
}

const MAX_STRING_ENTRIES: usize = 400;

pub fn analyze(module: &Module, source: &str) -> AnalysisReport {
    let metrics = measure(module, source);
    let facts = collect(module);
    let map = SourceMap::new(source);

    let mut functions = Vec::with_capacity(module.functions.len());
    let mut calls = Vec::new();
    for f in &module.functions {
        let m = metrics.functions.iter().find(|m| m.id == f.id);
        let name = function_name(module, f.id);
        functions.push(FunctionSummary {
            id: f.id,
            name: name.clone(),
            parent: f.parent,
            params: f.params.len(),
            vararg: f.vararg,
            upvalues: f.upvalues.len(),
            statements: m.map(|m| m.statements).unwrap_or(0),
            expressions: m.map(|m| m.expressions).unwrap_or(0),
            branches: m.map(|m| m.branches).unwrap_or(0),
            loops: m.map(|m| m.loops).unwrap_or(0),
            calls: m.map(|m| m.calls).unwrap_or(0),
            cyclomatic: m.map(|m| m.cyclomatic).unwrap_or(1),
            origin: origin_label(&f.origin),
        });
        if let Some(ff) = facts.funcs.get(f.id as usize) {
            for site in &ff.calls {
                let (to, target, via) = match &site.target {
                    baka_analysis::CallTarget::Local(v) => {
                        let target = facts.closure_of_var.get(v).copied();
                        let label = match target {
                            Some(t) => function_name(module, t),
                            None => var_name(module, *v),
                        };
                        (label, target, "local".to_string())
                    }
                    baka_analysis::CallTarget::Global(g) => (g.clone(), None, "global".to_string()),
                    baka_analysis::CallTarget::Method(m) => (m.clone(), None, "method".to_string()),
                    baka_analysis::CallTarget::Unknown => ("?".to_string(), None, "dynamic".to_string()),
                };
                calls.push(CallEdge {
                    from: f.id,
                    from_name: name.clone(),
                    to,
                    to_function: target,
                    via,
                    line: site.line,
                });
            }
        }
    }

    let mut literals = LiteralInventory {
        strings: Vec::new(),
        string_count: 0,
        string_bytes: 0,
        distinct_strings: 0,
        numbers: 0,
        booleans: 0,
        nils: 0,
        omitted: 0,
    };
    let mut strings: BTreeMap<Vec<u8>, (u32, u32)> = BTreeMap::new();
    let mut notes = Vec::new();
    for f in &module.functions {
        visit_block(&f.body, &map, &mut strings, &mut literals);
    }
    literals.distinct_strings = strings.len();
    let mut entries: Vec<(&Vec<u8>, &(u32, u32))> = strings.iter().collect();
    // Largest and most repeated strings first: those are the payload carriers.
    entries.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(b.1 .0.cmp(&a.1 .0)));
    for (bytes, (count, line)) in entries {
        if literals.strings.len() >= MAX_STRING_ENTRIES {
            literals.omitted += 1;
            continue;
        }
        let printable = bytes.iter().all(|b| (0x20..0x7f).contains(b) || *b == b'\n' || *b == b'\t' || *b >= 0x80);
        literals.strings.push(StringLiteral {
            text: truncate_text(bytes, 512),
            bytes: bytes.len(),
            count: *count,
            line: *line,
            printable,
            entropy: entropy(bytes),
        });
    }
    if literals.omitted > 0 {
        notes.push(format!(
            "String inventory lists the {} largest literals; {} more were summarised only.",
            MAX_STRING_ENTRIES, literals.omitted
        ));
    }

    let findings = detect(module, source);
    let risk = baka_analysis::assess_with_source(module, source);
    let globals = module.globals.keys().cloned().collect();

    AnalysisReport {
        ok: true,
        language: module.language.as_str().to_string(),
        lines: source.lines().count() as u64,
        bytes: source.len() as u64,
        functions,
        calls,
        globals,
        literals,
        findings,
        risk,
        metrics,
        notes,
    }
}

pub fn function_name(module: &Module, id: u32) -> String {
    match &module.functions[id as usize].name {
        Some(n) => n.clone(),
        None => format!("anonymous#{id}"),
    }
}

fn var_name(module: &Module, v: u32) -> String {
    match module.vars.get(v as usize) {
        Some(var) => var.name.clone(),
        None => format!("var#{v}"),
    }
}

fn origin_label(origin: &baka_ir::FunctionOrigin) -> String {
    match origin {
        baka_ir::FunctionOrigin::Main => "main".into(),
        baka_ir::FunctionOrigin::Local => "local".into(),
        baka_ir::FunctionOrigin::Global => "global".into(),
        baka_ir::FunctionOrigin::Field => "field".into(),
        baka_ir::FunctionOrigin::Method => "method".into(),
        baka_ir::FunctionOrigin::Anonymous => "anonymous".into(),
        baka_ir::FunctionOrigin::Synthetic => "synthetic".into(),
    }
}

fn visit_block(
    block: &baka_ir::Block,
    map: &SourceMap,
    strings: &mut BTreeMap<Vec<u8>, (u32, u32)>,
    inv: &mut LiteralInventory,
) {
    for st in &block.stmts {
        let line = map.line_col(st.span.start).0;
        visit_stmt(&st.kind, line, map, strings, inv);
    }
}

fn visit_stmt(
    kind: &baka_ir::StmtKind,
    line: u32,
    map: &SourceMap,
    strings: &mut BTreeMap<Vec<u8>, (u32, u32)>,
    inv: &mut LiteralInventory,
) {
    use baka_ir::StmtKind::*;
    match kind {
        Local { values, .. } => {
            for e in values {
                visit_expr(e, line, strings, inv);
            }
        }
        Assign { targets, values } => {
            for t in targets {
                if let baka_ir::Place::Index { obj, key } = t {
                    visit_expr(obj, line, strings, inv);
                    visit_expr(key, line, strings, inv);
                }
            }
            for e in values {
                visit_expr(e, line, strings, inv);
            }
        }
        Expr(e) => visit_expr(e, line, strings, inv),
        Do(b) => visit_block(b, map, strings, inv),
        If { branches, else_block } => {
            for (cond, b) in branches {
                visit_expr(cond, line, strings, inv);
                visit_block(b, map, strings, inv);
            }
            if let Some(b) = else_block {
                visit_block(b, map, strings, inv);
            }
        }
        While { cond, body } => {
            visit_expr(cond, line, strings, inv);
            visit_block(body, map, strings, inv);
        }
        Repeat { body, cond } => {
            visit_block(body, map, strings, inv);
            visit_expr(cond, line, strings, inv);
        }
        NumericFor { start, limit, step, body, .. } => {
            visit_expr(start, line, strings, inv);
            visit_expr(limit, line, strings, inv);
            if let Some(s) = step {
                visit_expr(s, line, strings, inv);
            }
            visit_block(body, map, strings, inv);
        }
        GenericFor { exprs, body, .. } => {
            for e in exprs {
                visit_expr(e, line, strings, inv);
            }
            visit_block(body, map, strings, inv);
        }
        Return { values } => {
            for e in values {
                visit_expr(e, line, strings, inv);
            }
        }
        Break | Continue | Goto(_) | Label(_) | TypeAlias { .. } => {}
    }
}

fn visit_expr(e: &Expr, line: u32, strings: &mut BTreeMap<Vec<u8>, (u32, u32)>, inv: &mut LiteralInventory) {
    match e {
        Expr::Const(Literal::Str(s)) => {
            let entry = strings.entry(s.to_vec()).or_insert((0, line));
            entry.0 += 1;
            if entry.1 == 0 {
                entry.1 = line;
            }
            inv.string_count += 1;
            inv.string_bytes += s.len() as u64;
        }
        Expr::Const(Literal::Int(_)) | Expr::Const(Literal::Num(_)) => inv.numbers += 1,
        Expr::Const(Literal::Bool(_)) => inv.booleans += 1,
        Expr::Const(Literal::Nil) => inv.nils += 1,
        Expr::Call { func, args } => {
            visit_expr(func, line, strings, inv);
            for a in args {
                visit_expr(a, line, strings, inv);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            visit_expr(obj, line, strings, inv);
            for a in args {
                visit_expr(a, line, strings, inv);
            }
        }
        Expr::Index(a, b) => {
            visit_expr(a, line, strings, inv);
            visit_expr(b, line, strings, inv);
        }
        Expr::Binary { lhs, rhs, .. } => {
            visit_expr(lhs, line, strings, inv);
            visit_expr(rhs, line, strings, inv);
        }
        Expr::Unary { operand, .. } => visit_expr(operand, line, strings, inv),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => visit_expr(inner, line, strings, inv),
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    baka_ir::TableEntry::Value(x) => visit_expr(x, line, strings, inv),
                    baka_ir::TableEntry::Named { value, .. } => visit_expr(value, line, strings, inv),
                    baka_ir::TableEntry::Indexed { key, value } => {
                        visit_expr(key, line, strings, inv);
                        visit_expr(value, line, strings, inv);
                    }
                }
            }
        }
        Expr::IfExpr { cond, then_body, else_body } => {
            visit_expr(cond, line, strings, inv);
            visit_expr(then_body, line, strings, inv);
            visit_expr(else_body, line, strings, inv);
        }
        Expr::Interp(parts) => {
            for part in parts {
                if let baka_ir::InterpPartIr::Expr(x) = part {
                    visit_expr(x, line, strings, inv);
                }
            }
        }
        _ => {}
    }
}

fn truncate_text(bytes: &[u8], limit: usize) -> String {
    let lossy = String::from_utf8_lossy(bytes);
    if lossy.len() <= limit {
        return lossy.into_owned();
    }
    let mut cut = limit;
    while cut > 0 && !lossy.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}... ({} bytes)", &lossy[..cut], bytes.len())
}

fn entropy(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in bytes {
        counts[*b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut h = 0.0;
    for c in counts {
        if c > 0 {
            let p = c as f64 / len;
            h -= p * p.log2();
        }
    }
    (h * 1000.0).round() / 1000.0
}
