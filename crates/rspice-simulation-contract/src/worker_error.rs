//! Portable worker failure report. The application maps execution errors at the boundary.

use rspice_results::convergence_attribution::ConvergenceAttribution;
use rspice_results::validation::ResultSchemaMismatch;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorkerSimulationError {
    ParseError(String),
    BehavioralReference {
        owner_name: String,
        canonical_owner_name: String,
        dependency_name: String,
        canonical_dependency_name: String,
        reason: String,
        location: Option<String>,
    },
    CircuitError(String),
    /// A Verilog-A or mixed elaboration refusal, still typed on the far side
    /// of the browser worker boundary: a schematic on this side has the same
    /// right to mark the instance the engine named.
    Elaboration {
        instance: Option<String>,
        module: Option<String>,
        kind: String,
        location: Option<String>,
        message: String,
    },
    /// A capability refusal, typed across the worker boundary for the same
    /// reason as [`Self::Elaboration`]: the schematic on this side marks the
    /// instance and names the analysis that declined.
    UnsupportedCapability {
        capability: String,
        analysis_kind: Option<String>,
        instance: Option<String>,
        module: Option<String>,
        message: String,
    },
    SolverError(String),
    RequestedSignalUnavailable {
        signal: String,
        analysis: String,
        coordinate: Option<String>,
    },
    ResultSchemaMismatch(Box<ResultSchemaMismatch>),
    ConvergenceFailed {
        iterations: usize,
        message: String,
    },
    /// A failure the engine attributed to named design objects. The objects
    /// cross the worker boundary with the error because a browser run's
    /// schematic is on this side of it and has the same right to mark them.
    Attributed {
        message: String,
        attribution: ConvergenceAttribution,
    },
    Aborted,
    AlreadyRunning,
    ThreadPanic,
    InvalidConfig(String),
    /// A failure with the stages it passed through, both halves kept across
    /// the worker boundary: the account a log keeps and the sentence a
    /// person reads.
    Staged {
        account: String,
        sentence: String,
    },
    UnsupportedOutcome(String),
    ResourceLimit {
        resource: String,
        requested: usize,
        limit: usize,
    },
    ResourceFailure(crate::resource_failure::ResourceFailure),
    /// The browser's engine stopped before it answered: it crashed, or its
    /// worker could not be started or could not take the request. Nothing in
    /// the design is at fault. The text is what the browser reported.
    EngineStopped(String),
    /// The run's results could not be kept: the storage holding its results store filled or
    /// could not be written. Nothing in the design is at fault.
    ResultStorage(crate::result_storage::ResultStorageFailure),
}
