//! Immutable simulation preparation and one-use dispatch authorization.
//!
//! The engine never receives live editor state. A controller first resolves
//! every execution input into a [`PreparedRunSnapshot`], then consumes the
//! snapshot's generation-bound permit immediately before dispatch.

mod authorization;
mod deck_outputs;
pub use deck_outputs::DeckOutputs;
mod headless;
mod headless_tasks;
mod permit;
mod resource_policy;
pub use resource_policy::execution_resource_policy_blocker;
pub use snapshot::run_set_machine;
pub mod preparation;
#[cfg(test)]
mod qpss_artifact_tests;
pub mod run_memory;
mod snapshot;
mod source_lines;
pub use source_lines::TaskSourceLocator;
pub(crate) use source_lines::included_line_map;
mod task_preparation;

pub use crate::preparation::{PreparationError, PreparationStage, PreparationSubject};
pub use authorization::PreparedRunAuthorization;
pub use headless::{
    HeadlessPreparationError, HeadlessRunInput, HeadlessSourceResolver, prepare_headless_run,
};
pub use headless_tasks::HeadlessTaskRequest;
pub(crate) use headless_tasks::small_signal_state_keyword;
pub use snapshot::PreparedRunMetadata;
pub(crate) use snapshot::bound_cards::BoundStateReader;
pub use snapshot::{
    AuthorizedRunDispatch, AuthorizedTaskDispatch, DeckBuildProgress, DeckConverters, EngineCheck,
    EngineRefusal, EngineRefusalKind, ExecutionTargetCapabilities, PSS_SPECTRUM_ROLE,
    PreparationProgress, PreparedRunSnapshot, PreparedTask, RefusedTask, ResolvedTaskDispatch,
    SavePolicy, TouchstoneExportPolicy, pool_words, result_source_domain,
};
pub(crate) use snapshot::{
    CornerVerilogARuntimes, ModelSourceIdentity, PreparedRunSet, RunSourceReceipt, RunnerParts,
    SnapshotParts, TaskSourcePolicy,
};
pub(crate) use task_preparation::{attach_saved_output_contracts, prepare_manual_tasks};

pub use task_preparation::prepare_plan_tasks;

/// What the execution target will do with a multi-point run: the target's own
/// name, and how many of its tasks run at once.
///
/// A declared space immediately raises "how long will that take", and the
/// honest answer is a property of the target rather than of the plan. It is
/// read here rather than restated on a form, so a surface can never quote a
/// concurrency the dispatcher does not have.
#[must_use]
pub fn execution_target_parallelism() -> (&'static str, u64) {
    let capabilities = ExecutionTargetCapabilities::current();
    (capabilities.label(), capabilities.max_parallel_tasks)
}

/// The deck line a parse failure named, where it named one.
///
/// Read out of the error's own fields, never out of its prose. A preflight
/// blocker that offers to open the netlist at a line has to be sure the line
/// came from the parser rather than from a sentence that happened to contain
/// a number.
pub fn parse_error_line(error: &rspice_core::netlist::ParseError) -> Option<usize> {
    use rspice_core::netlist::ParseError;
    match error {
        ParseError::Syntax { line, .. } => Some(*line),
        ParseError::DuplicateName { duplicate_line, .. } => Some(*duplicate_line),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SimulationRunIntent {
    #[default]
    SimulateRunSet,
    ManualDeck,
}
