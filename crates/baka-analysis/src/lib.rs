//! Semantic analysis for BAKA.
//!
//! The analysis layer is deliberately independent of the runtime: it derives
//! binding facts, structural metrics, suspicious-pattern findings and a
//! behavioral risk assessment from the structured MIR. Transform passes
//! consume these facts so a decision like "this local is never reassigned" is
//! made once and consistently. The risk assessment resolves API reference
//! paths to classify what a script can do (network, filesystem, processes,
//! dynamic code, environment mutation, Roblox services, debug probes); it is a
//! capability inventory, not an obfuscator fingerprint and not a verdict.

pub mod detect;
pub mod facts;
pub mod metrics;
pub mod risk;
pub mod walk;

pub use detect::{detect, Finding, Severity};
pub use facts::{
    collect, CallSite, CallTarget, FuncFacts, ModuleFacts, VarFacts,
};
pub use metrics::{measure, FuncMetrics, ProgramMetrics};
pub use risk::{
    assess, assess_with_source, CapabilityUse, Category, Endpoint, LoadedChunk, RiskLevel,
    RiskReport,
};
pub use walk::{each_block, each_block_expr, each_block_mut, each_expr, each_expr_mut,
    each_stmt_expr_mut};
