//! Whole-program constant evaluation.
//!
//! Some obfuscated payloads are pure computations: they build strings from
//! byte arrays, run a small decoder loop and return a value, without reading
//! any host state. When the whole module is provably closed (no unknown
//! globals, no global or library writes, no nondeterminism and no varargs),
//! running it in the sandbox and replacing the main chunk with the returned
//! literals and its printed output is a semantics-preserving simplification.
//! An output line is replayed with a literal print call only when it is
//! deterministic text: address-like and diagnostics-like renderings refuse.
//!
//! Everything else is left untouched. The pass is not a symbolic proof; it is
//! a witness obtained from the same deterministic sandbox the verifier uses,
//! and the normal differential verification still has to confirm the result.
//! The single run is bounded by the caller's step budget, so a full engine
//! request can raise it to evaluate a heavier closed program while a
//! structural-only transform keeps the conservative default.

use crate::evalcalls::{
    has_banned_call_with, module_mutates_library, ABORT_GLOBALS, ALLOWED_GLOBALS,
};
use crate::library::LibraryKnowledge;
use baka_ir::*;
use baka_runtime::{RunStatus, RuntimeConfig, TraceLevel};

const MAX_RESULT_BYTES: usize = 1024 * 1024;
/// Whole-program replay refuses more output than this. The runtime also stops
/// recording at the line limit, so reaching it is treated as truncation.
const MAX_OUTPUT_LINES: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub struct ProgramStats {
    pub programs: u64,
}

pub fn run(module: &mut Module, max_steps: u64) -> ProgramStats {
    let mut stats = ProgramStats::default();
    // A recognised `pairs` reduction is order-independent either because an
    // integer accumulator certifies its fold or because every iteration of a
    // construction loop writes a distinct key of a fresh table with a value
    // that depends only on the entry. Watch the final fold cell and read its
    // runtime type as the certificate; a build needs no runtime value because
    // its content is the same in every order. The purity probe runs on a clone
    // whose sanctioned reduction loops are marked, so `pairs` itself stays
    // banned everywhere else.
    let defs = crate::library::collect_definitions(module);
    let captured = crate::reduction::captured(module);
    let shapes = crate::reduction::program_shapes(module, &defs);
    let (pure, reductions) = if shapes.is_empty() {
        (pure_program(module), Vec::new())
    } else {
        // Escape scan: a clone with every recognised iterator expression
        // cleared first, so the sanctioned `pairs(t)` argument is not counted
        // as an escape. A subject that is only ever indexed cannot be given a
        // metatable by helper code.
        let subjects: std::collections::BTreeSet<VarId> = shapes
            .iter()
            .filter_map(|shape| shape.reduction.subject())
            .collect();
        let mut scan = module.clone();
        let scan_main = scan.main as usize;
        crate::reduction::neutralize_program_all(
            &mut scan.functions[scan_main].body,
            &captured,
            &defs,
        );
        let escaped = crate::reduction::escaped_subjects(
            &scan.functions[scan_main].body,
            &subjects,
        );
        let reductions: Vec<_> = shapes
            .into_iter()
            .filter(|shape| match shape.reduction.subject() {
                Some(subject) => !escaped.contains(&subject),
                None => true,
            })
            .collect();
        let sanctioned: std::collections::BTreeMap<usize, (Option<VarId>, VarId)> = reductions
            .iter()
            .map(|shape| (shape.index, shape.reduction.key()))
            .collect();
        let mut probe = module.clone();
        let probe_main = probe.main as usize;
        crate::reduction::neutralize_program_sanctioned(
            &mut probe.functions[probe_main].body,
            &sanctioned,
            &captured,
            &defs,
        );
        (pure_program(&probe), reductions)
    };
    if !pure {
        return stats;
    }
    let config = RuntimeConfig {
        max_steps: max_steps.max(1),
        trace: TraceLevel::Off,
        capture_output: true,
        print_limit: MAX_OUTPUT_LINES,
        roblox: false,
        watch: reductions
            .iter()
            .filter_map(|entry| match entry.reduction {
                crate::reduction::LoopReduction::Fold(fold) => Some(fold.accumulator),
                crate::reduction::LoopReduction::Build(_) => None,
            })
            .collect(),
        // Every string conversion in the run must observe a primitive value.
        // A default rendering would embed an allocation address, so it aborts
        // the run instead of producing text that is not portable.
        stable_strings: true,
        ..Default::default()
    };
    let result = baka_runtime::execute_module(module, "", &config);
    if result.status != RunStatus::Completed
        || !result.unsupported.is_empty()
        || !result.simulated.is_empty()
    {
        return stats;
    }
    if !crate::reduction::certified_program(
        &result.watched,
        &result.watched_monotone,
        &reductions,
    ) {
        return stats;
    }
    let mut values = Vec::new();
    let mut bytes = 0usize;
    let mut seen_tables = std::collections::BTreeSet::new();
    for value in &result.returns {
        // Primitives become literals and flat tables become constructors.
        // Tables, functions, threads and userdata have no general literal MIR
        // representation; a nested, shared or cyclic table is refused because
        // the replay cannot preserve its geometry or identity.
        let Some(expr) = crate::region::value_expr(value, &mut seen_tables, &mut bytes) else {
            return stats;
        };
        if bytes > MAX_RESULT_BYTES {
            return stats;
        }
        values.push(expr);
    }
    let output = match replayable_output(&result.output) {
        Some(lines) => lines,
        None => return stats,
    };
    if values.is_empty() && output.is_empty() {
        return stats;
    }
    // Do not replace a compact loop with a hundred print statements. Replay is
    // for programs whose structure is larger than their observable output, not
    // for turning ordinary output loops inside out.
    if output.len() > expression_count(module) {
        return stats;
    }
    let main = module.main as usize;
    let span = module.functions[main]
        .body
        .stmts
        .first()
        .map(|s| s.span)
        .unwrap_or_default();
    if body_is_replay_of(&module.functions[main].body, &output, &values) {
        return stats;
    }
    module.functions[main].body = replay_body(&output, &values, span);
    stats.programs = 1;
    stats
}

/// Rough IR size of every function, used only as an anti-bloat guard for
/// output replay. A program built from a small loop has few expressions and
/// must not expand into one print per line.
pub(crate) fn expression_count(module: &Module) -> usize {
    let mut count = 0;
    for function in &module.functions {
        baka_analysis::walk::each_block_expr(&function.body, &mut |_| count += 1);
    }
    count
}

/// Output that can be reproduced with literal print calls. Object identity
/// renderings depend on allocation order, and diagnostics-like renderings on a
/// previous sandbox event, so both are never replayed. A literal hex payload
/// such as "0x41" is stable text and stays replayable.
pub(crate) fn looks_like_identity(line: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "table: 0x",
        "function: 0x",
        "buffer: 0x",
        "userdata: 0x",
        "thread: 0x",
    ];
    PREFIXES.iter().any(|prefix| line.contains(prefix))
}
pub(crate) fn replayable_output(lines: &[String]) -> Option<Vec<&[u8]>> {
    let mut bytes = 0usize;
    for line in lines {
        bytes += line.len();
        if bytes > MAX_OUTPUT_BYTES || line.contains('\0') || line.contains('\u{FFFD}') {
            return None;
        }
        if looks_like_identity(line) || line.contains("[warn]") || line.contains("[task error]") {
            return None;
        }
    }
    Some(lines.iter().map(|s| s.as_bytes()).collect())
}

fn replay_body(output: &[&[u8]], values: &[Expr], span: baka_parser::Span) -> Block {
    let mut stmts = Vec::with_capacity(output.len() + 1);
    for line in output {
        stmts.push(Statement::new(
            StmtKind::Expr(Expr::Call {
                func: Box::new(Expr::Global("print".into())),
                args: vec![Expr::Const(Literal::Str(line.to_vec()))],
            }),
            span,
        ));
    }
    if !values.is_empty() {
        stmts.push(Statement::new(
            StmtKind::Return { values: values.to_vec() },
            span,
        ));
    }
    Block::new(stmts)
}

fn body_is_replay_of(body: &Block, output: &[&[u8]], values: &[Expr]) -> bool {
    let expected = output.len() + usize::from(!values.is_empty());
    if body.stmts.len() != expected {
        return false;
    }
    for (stmt, line) in body.stmts.iter().zip(output) {
        let StmtKind::Expr(Expr::Call { func, args }) = &stmt.kind else {
            return false;
        };
        if !matches!(func.as_ref(), Expr::Global(g) if g == "print") || args.len() != 1 {
            return false;
        }
        match &args[0] {
            Expr::Const(Literal::Str(bytes)) if bytes.as_slice() == *line => {}
            _ => return false,
        }
    }
    if !values.is_empty() {
        let Some(last) = body.stmts.last() else {
            return false;
        };
        let StmtKind::Return { values: replay } = &last.kind else {
            return false;
        };
        if replay.len() != values.len() {
            return false;
        }
        // The IR expressions built by `replay_body` carry no spans, and the
        // check is only a fixed-point guard, so structural rendering is exact.
        if !replay
            .iter()
            .zip(values)
            .all(|(actual, expected)| format!("{actual:?}") == format!("{expected:?}"))
        {
            return false;
        }
    }
    true
}

/// A closed program only reads deterministic library globals, never writes a
/// global or a library, never takes varargs and never emits output.
pub(crate) fn pure_program(module: &Module) -> bool {
    pure_module(module, 0, true)
}

/// Prove that a module only performs deterministic, closed computation.
///
/// The outer flag distinguishes the host chunk from chunks created by load.
/// The host chunk must not read varargs because a later caller could supply
/// them; a loaded chunk receives its arguments explicitly from the code under
/// analysis.
fn pure_module(module: &Module, depth: u32, outer: bool) -> bool {
    // Bounded nesting keeps a pathological loader chain from recursing forever.
    if depth > 8 {
        return false;
    }
    // A chunk that assigns the implicit `_ENV` upvalue can route unqualified
    // names through the new table. `_ENV = _ENV` in particular keeps the real
    // global table, so a later `x = 1` would be a global write that the replay
    // erases. Proving which table reaches the cell at every point is a dataflow
    // question this pass does not answer; decline instead of guessing.
    if module.env.is_some() {
        return false;
    }
    let libs = LibraryKnowledge::analyze(module);
    if !libs.pristine || !libs.environment_plain {
        return false;
    }
    if module_mutates_library(module) {
        return false;
    }
    for function in &module.functions {
        // A body the reachability proof marks dead never runs, so a global it
        // reads, a loader it calls or an ordered iteration it performs is not
        // an observation the replay has to keep. Leaving the proof unchanged
        // for live bodies keeps the certificate conservative.
        if libs.dead.contains(&function.id) {
            continue;
        }
        let mut ok = true;
        let mut load_globals = 0usize;
        let mut load_calls = 0usize;
        let mut sources: Vec<Vec<u8>> = Vec::new();
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            if !ok {
                return;
            }
            match e {
                Expr::Vararg => {
                    // Only the host chunk is called by a caller that could
                    // supply different arguments. Helpers receive explicit
                    // arguments from code that this pass evaluates.
                    if outer && function.id == module.main {
                        ok = false;
                    }
                }
                Expr::Global(g) => {
                    if g == "load" || g == "loadstring" {
                        // Counted here and matched against direct calls below.
                        // A loader kept in a variable could run code this pass
                        // cannot inspect.
                        load_globals += 1;
                    } else if (g == "_G" || g == "getfenv") && libs.root_env {
                        // The certificate proves the module only reads the
                        // stock environment through this name, so the closed
                        // chunk can execute the read during replay.
                    } else if !ALLOWED_GLOBALS.contains(&g.as_str())
                        && !ABORT_GLOBALS.contains(&g.as_str())
                        // Direct print is an observation that whole-program
                        // replay reproduces exactly; every other global must
                        // be in the deterministic library set.
                        && g != "print"
                    {
                        ok = false;
                    }
                }
                // A loader reached through the global table or an alias is the
                // same dynamic chunk as the direct name. A local alias would
                // also make the reference and call counts disagree, but the
                // explicit refusal keeps `_G.load` from slipping through the
                // direct-global scan.
                _ if !matches!(e, Expr::Global(_))
                    && crate::library::path_with(&libs.aliases, e)
                        .is_some_and(|path| {
                            path.len() == 1
                                && matches!(path[0].as_str(), "load" | "loadstring")
                        }) =>
                {
                    ok = false;
                }
                // `_G.name` reads the same binding as the bare global `name`
                // (`getfenv().name` and an alias of either included). The
                // certificate only proves the table is the stock environment,
                // not what an arbitrary key holds, so replay applies the same
                // allowlist it applies to a free name. A non-string key names
                // host state this pass cannot know.
                Expr::Index(obj, key)
                    if crate::library::path_with(&libs.aliases, obj)
                        .is_some_and(|path| path.len() == 1 && path[0] == "_G") =>
                {
                    let name = match key.as_ref() {
                        Expr::Const(Literal::Str(bytes)) => {
                            String::from_utf8_lossy(bytes).into_owned()
                        }
                        _ => {
                            ok = false;
                            return;
                        }
                    };
                    let stock = ((name == "_G" || name == "getfenv") && libs.root_env)
                        || ALLOWED_GLOBALS.contains(&name.as_str())
                        || ABORT_GLOBALS.contains(&name.as_str())
                        || name == "print";
                    if !stock {
                        ok = false;
                    }
                }
                Expr::Call { func, args } => {
                    if let Expr::Global(g) = func.as_ref() {
                        if g == "load" || g == "loadstring" {
                            load_calls += 1;
                            match literal_load_source(g, args) {
                                Some(source) => sources.push(source),
                                None => ok = false,
                            }
                        }
                    }
                }
                Expr::MethodCall { method, .. } => {
                    let name = String::from_utf8_lossy(method);
                    // `format` is refused by the banned-call scan unless the
                    // caller proves stable strings by executing with the
                    // certificate; `dump` always exposes bytecode internals.
                    if name == "dump" {
                        ok = false;
                    }
                }
                _ => {}
            }
        });
        if !ok || has_banned_call_with(&function.body, &libs.aliases, true) {
            return false;
        }
        if load_globals != load_calls {
            return false;
        }
        for source in sources {
            let text = match std::str::from_utf8(&source) {
                Ok(t) => t,
                Err(_) => return false,
            };
            let chunk = match baka_parser::parse(text) {
                Ok(c) => c,
                Err(_) => return false,
            };
            let nested = match baka_ir::lower_chunk(&chunk) {
                Ok(m) => m,
                Err(_) => return false,
            };
            if !pure_module(&nested, depth + 1, false) {
                return false;
            }
        }
        baka_analysis::walk::each_block(&function.body, &mut |block| {
            for st in &block.stmts {
                match &st.kind {
                    StmtKind::Assign { targets, .. } => {
                        if targets.iter().any(|t| matches!(t, Place::Global(_))) {
                            ok = false;
                        }
                    }
                    // Iterating a table directly or through an unknown
                    // iterator exposes Lua's unspecified order, which the
                    // sandbox happens to make deterministic but real hosts do
                    // not. ipairs is order-defined and remains allowed.
                    StmtKind::GenericFor { exprs, .. } => {
                        if !portable_generic_for(exprs, &libs) {
                            ok = false;
                        }
                    }
                    _ => {}
                }
            }
        });
        if !ok {
            return false;
        }
    }
    true
}

/// Generic-for loops whose iteration order is defined by the language.
pub(crate) fn portable_generic_for(exprs: &[Expr], libs: &LibraryKnowledge) -> bool {
    // An empty iterator list is the internal marker set by
    // `reduction::neutralize_program_all` and
    // `reduction::neutralize_program_sanctioned` for a loop whose
    // order-dependence was already proven away. Parsed source can never
    // produce it.
    if exprs.is_empty() {
        return true;
    }
    let [Expr::Call { func, args }] = exprs else {
        return false;
    };
    if matches!(func.as_ref(), Expr::Global(name) if name == "ipairs") {
        return true;
    }
    // utf8.codes walks a string left to right and reports the byte offset and
    // code point of every character. That order is defined by the encoding,
    // not by table hash order, so a loop over it folds portably. Resolving the
    // path through the library knowledge also covers a single-definition
    // alias and refuses an overwritten utf8 member.
    args.len() == 1
        && matches!(
            libs.path_of(func),
            Some(path) if path.len() == 2 && path[0] == "utf8" && path[1] == "codes"
        )
}

/// The literal source of a load or loadstring call, or None when the call
/// cannot be modelled faithfully by the sandbox.
pub(crate) fn literal_load_source(which: &str, args: &[Expr]) -> Option<Vec<u8>> {
    let source = match args.first() {
        Some(Expr::Const(Literal::Str(s))) => s.clone(),
        _ => return None,
    };
    if which == "load" {
        match args.get(2) {
            None => {}
            Some(Expr::Const(Literal::Nil)) => {}
            Some(Expr::Const(Literal::Str(mode))) => {
                if !mode.contains(&b't') {
                    return None;
                }
            }
            _ => return None,
        }
        // A custom environment changes which globals the chunk sees.
        if args.len() > 3 {
            return None;
        }
    }
    Some(source)
}
