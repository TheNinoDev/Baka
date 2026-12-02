//! Universal intermediate representation.
//!
//! BAKA lowers Lua and Luau into a structured, scope-resolved MIR. Control flow
//! stays structured (so reconstructed source remains readable) while binding
//! identities, literal values and expression shapes are explicit. A separate
//! control-flow graph is derived by `baka-analysis`.

pub mod lower;
pub mod luau_pow;
pub mod mir;
pub mod num;
pub mod stats;

pub use lower::{lower_chunk, lower_chunk_as};
pub use mir::*;
pub use num::*;
pub use stats::{ir_stats, IrStats};
