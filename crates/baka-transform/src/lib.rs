//! Semantics-preserving transformation pipeline.
//!
//! The pipeline is a fixpoint loop over small, individually verifiable passes:
//! constant propagation and folding, structural simplification, inlining of
//! single-return helpers, dead-code elimination and flattened-dispatch
//! reconstruction. Every pass preserves evaluation order and refuses to rewrite
//! anything whose semantics it cannot establish from the MIR alone.
//!
//! The driver reports how many changes each pass made so callers can show real
//! work instead of a progress animation.

pub mod const_eval;
pub mod library;
pub mod constprop;
pub mod dce;
pub mod evalcalls;
pub mod inline;
pub mod simplify;
pub mod region;
pub mod program;
pub mod root_env;
mod reach;
pub mod reduction;
pub mod tables;
pub mod tableflow;
pub mod unflatten;
pub mod unroll;
pub mod vm_handler;
pub mod vm_lift;

use baka_ir::Module;
use serde::Serialize;

/// Functions reachable from the main chunk through closure values. A body can
/// only be entered by an Expr::Closure created in another reachable body, so
/// dead helpers left behind by a structural rewrite are not reachable.
pub(crate) fn reachable_functions(module: &Module) -> Vec<bool> {
    let mut seen = vec![false; module.functions.len()];
    let mut stack = vec![module.main];
    if let Some(slot) = seen.get_mut(module.main as usize) {
        *slot = true;
    }
    while let Some(fid) = stack.pop() {
        let Some(function) = module.functions.get(fid as usize) else {
            continue;
        };
        baka_analysis::walk::each_block_expr(&function.body, &mut |e| {
            if let baka_ir::Expr::Closure(child) = e {
                let index = *child as usize;
                if let Some(slot) = seen.get_mut(index) {
                    if !*slot {
                        *slot = true;
                        stack.push(*child);
                    }
                }
            }
        });
    }
    seen
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PassKind {
    Unflatten,
    ConstantPropagation,
    Simplification,
    Inlining,
    Unrolling,
    DeadCode,
}

impl PassKind {
    pub fn label(self) -> &'static str {
        match self {
            PassKind::Unflatten => "control-flow reconstruction",
            PassKind::ConstantPropagation => "constant propagation",
            PassKind::Simplification => "structural simplification",
            PassKind::Inlining => "inlining",
            PassKind::Unrolling => "bounded loop unrolling",
            PassKind::DeadCode => "dead-code elimination",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PassReport {
    pub kind: String,
    pub changes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TransformReport {
    pub rounds: u32,
    pub passes: Vec<PassReport>,
    pub total_changes: u64,
    pub unflattened_dispatchers: u64,
    pub recovered_blocks: u64,
    pub inlined_sites: u64,
    pub removed_statements: u64,
    pub folded_branches: u64,
    pub substituted_values: u64,
    pub evaluated_calls: u64,
    pub folded_table_reads: u64,
    pub evaluated_programs: u64,
    pub evaluated_regions: u64,
    pub unrolled_loops: u64,
    pub unrolled_iterations: u64,
    pub handler_sites: u64,
    pub lifted_vms: u64,
    pub lifted_instructions: u64,
}

#[derive(Clone, Debug)]
pub struct TransformConfig {
    /// Maximum number of fixpoint rounds. A round applies every enabled pass.
    pub max_rounds: u32,
    pub constant_propagation: bool,
    pub evaluate_calls: bool,
    pub simplification: bool,
    pub inlining: bool,
    pub dead_code: bool,
    pub unflatten: bool,
    /// Fold reads of single-assignment literal tables.
    pub table_constants: bool,
    /// Expand calls to closures stored in a provably stable literal table.
    pub handler_summary: bool,
    /// Unroll short numeric loops whose bounds are literal integers.
    pub unroll: bool,
    /// Specialise a bounded bytecode dispatch loop over a literal instruction
    /// stream into the straight-line arms it actually executes.
    pub vm_lift: bool,
    /// Evaluate a fully closed, pure main chunk to its returned literals.
    pub whole_program: bool,
    /// Step budget for one whole-chunk evaluation run. A full engine request
    /// overrides this with `EngineOptions::max_steps`, the request's sandbox
    /// budget; the structural passes keep a conservative default.
    pub whole_program_steps: u64,
    /// Step budget for one closed-region probe. A full engine request
    /// overrides this with `EngineOptions::max_steps` for the same reason.
    pub closed_region_steps: u64,
    /// Evaluate every closed, deterministic region of the main chunk and
    /// replace it by the literal values of the locals that outlive it.
    pub closed_region: bool,
    /// Stop as soon as a full round makes no changes.
    pub stop_on_fixpoint: bool,
}

impl Default for TransformConfig {
    fn default() -> Self {
        Self {
            max_rounds: 16,
            constant_propagation: true,
            evaluate_calls: true,
            simplification: true,
            inlining: true,
            dead_code: true,
            unflatten: true,
            table_constants: true,
            handler_summary: true,
            unroll: true,
            vm_lift: true,
            whole_program: true,
            whole_program_steps: 2_000_000,
            closed_region: true,
            closed_region_steps: 2_000_000,
            stop_on_fixpoint: true,
        }
    }
}

fn record(report: &mut TransformReport, phase: &mut u64, kind: &str, changes: u64) {
    if changes == 0 {
        return;
    }
    report.passes.push(PassReport { kind: kind.to_string(), changes });
    *phase = phase.saturating_add(changes);
}

pub fn transform(module: &mut Module, config: &TransformConfig) -> TransformReport {
    let mut report = TransformReport::default();
    // A fully closed chunk belongs to whole-program evaluation, which reports
    // the computed return values directly and replays output with a strict
    // provenance check. Claiming it here would also hide every structural pass
    // behind one sandbox run, so its counters and its benchmark would be
    // meaningless. Purity is decided once, before any rewrite: a chunk that is
    // closed at entry stays with whole-program evaluation, and one that is not
    // may still become closed after a region fold, which whole-program then
    // handles with its own provenance checks.
    let region_allowed = config.closed_region && !program::pure_program(module);
    for round in 0..config.max_rounds.max(1) {
        report.rounds = round + 1;
        let mut phase = 0u64;

        // A bounded bytecode loop and a literal dispatcher can have the same
        // shape: a counter tested against a literal and advanced per arm. The
        // lifter proves the decoded stream and copies only the executed arms,
        // while the dispatcher trace keeps every branch of the loop. Give the
        // narrower, stronger proof the first refusal and let unflatten handle
        // what the lifter cannot certify.
        if config.vm_lift {
            let s = vm_lift::run(module);
            report.lifted_vms += s.loops;
            report.lifted_instructions += s.instructions;
            record(&mut report, &mut phase, "vm_lift", s.loops);
        }
        if config.unflatten {
            let s = unflatten::run(module);
            if s.dispatchers > 0 {
                report.unflattened_dispatchers += s.dispatchers;
                report.recovered_blocks += s.blocks_recovered;
            }
            record(&mut report, &mut phase, "unflatten", s.dispatchers);
        }
        if config.handler_summary {
            let s = vm_handler::run(module);
            report.handler_sites += s.sites;
            record(&mut report, &mut phase, "handler_summary", s.sites);
        }
        // Region evaluation runs before the structural passes: it is the only
        // pass that can execute a loop written directly in the main chunk, and
        // the passes then simplify the literal locals it leaves behind.
        if config.closed_region {
            let s = region::run(module, region_allowed, config.closed_region_steps);
            report.evaluated_regions += s.regions;
            record(&mut report, &mut phase, "closed_region", s.regions);
        }
        if config.constant_propagation {
            let mut p = constprop::Propagator::new(module);
            let changes = p.run();
            report.substituted_values += changes;
            record(&mut report, &mut phase, "constant_propagation", changes);
        }
        if config.table_constants {
            let s = tables::run(module);
            report.folded_table_reads += s.folded_reads;
            let changes = s.folded_reads + s.materialized;
            record(&mut report, &mut phase, "table_constants", changes);
        }
        if config.unroll {
            let s = unroll::run(module);
            if s.loops > 0 {
                report.unrolled_loops += s.loops;
                report.unrolled_iterations += s.iterations;
            }
            record(&mut report, &mut phase, "unroll", s.loops);
        }
        if config.table_constants {
            let s = tableflow::run(module);
            let changes = s.folded_reads + s.folded_calls;
            report.folded_table_reads += changes;
            record(&mut report, &mut phase, "table_flow", changes);
        }
        if config.evaluate_calls {
            let s = evalcalls::run(module);
            report.evaluated_calls += s.evaluated;
            record(&mut report, &mut phase, "evaluate_calls", s.evaluated);
        }
        if config.simplification {
            let s = simplify::run(module);
            report.folded_branches += s.branches;
            report.removed_statements += s.statements;
            let changes = s.branches + s.statements + s.expressions;
            record(&mut report, &mut phase, "simplify", changes);
        }
        if config.inlining {
            let s = inline::run(module);
            report.inlined_sites += s.sites;
            record(&mut report, &mut phase, "inline", s.sites);
        }
        if config.dead_code {
            let s = dce::run(module);
            let changes = s.unreachable + s.unused_locals + s.unused_assignments + s.pure_statements;
            report.removed_statements += changes;
            record(&mut report, &mut phase, "dead_code", changes);
        }

        report.total_changes += phase;
        if phase == 0 && config.stop_on_fixpoint {
            break;
        }
    }
    // Whole-program evaluation runs once, after the structural passes have
    // reached a fixpoint. It executes one whole-chunk probe bounded by the
    // configured budget, so it must not run in every round.
    if config.whole_program {
        let s = program::run(module, config.whole_program_steps);
        if s.programs > 0 {
            report.evaluated_programs += s.programs;
            let mut phase = 0u64;
            record(&mut report, &mut phase, "whole_program", s.programs);
            report.total_changes += phase;
        }
    }
    report
}

/// Convenience wrapper that runs the default pipeline.
pub fn deobfuscate(module: &mut Module) -> TransformReport {
    transform(module, &TransformConfig::default())
}
