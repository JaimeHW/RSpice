//! Architecture-neutral JIT lowering and optimization pipeline.
//!
//! Every executable backend consumes these exact plans. Target backends may
//! choose different ABIs, instruction encodings, and publication mechanisms,
//! but they must not maintain independent semantic lowering implementations.

#[path = "../native/assignment.rs"]
pub(crate) mod assignment;
#[path = "../native/cfg_lanes.rs"]
pub(crate) mod cfg_lanes;
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
mod cfg_observation;
pub(crate) mod cfg_plan_builder;
pub(crate) mod cfg_prelude;
#[path = "../native/cfg_program.rs"]
pub(crate) mod cfg_program;
mod cfg_task_dispatch;
pub(crate) mod coverage;
pub(crate) mod current_dependencies;
pub(crate) mod digital;
#[path = "../native/error.rs"]
mod error;
#[path = "../native/expr.rs"]
pub(crate) mod expr;
#[path = "../native/model_plan.rs"]
pub(crate) mod model_plan;
pub(crate) mod noise_metadata;
pub(crate) mod plan_builder;
#[path = "../native/plan_program.rs"]
pub(crate) mod plan_program;
pub mod spice;
#[path = "../native/ssa.rs"]
pub(crate) mod ssa;
pub(crate) mod tangent_products;
#[path = "../native/value_cache.rs"]
pub(crate) mod value_cache;

pub use error::{JitError, JitResult};
