//! Shared simulation error types for analyses and engine orchestration.
//!
//! # The taxonomy
//!
//! [`SimulationError`] is the one typed failure channel the engine offers its
//! frontends. Every variant answers [`SimulationError::descriptor`] with a
//! stable [`SimulationErrorCode`] and a coarser [`SimulationErrorCategory`],
//! and the categories are the contract a CLI exit code, a WASM error object,
//! or an engine-adapter wire code is derived from.
//! A frontend that branches on the display message is reading the wrong thing.
//!
//! The categories separate failures that call for different operator action:
//! invalid authored input, a well-formed construct this build deliberately
//! does not execute, an internal materialization mismatch, an unavailable
//! requested signal, a result-schema mismatch, an exceeded resource budget,
//! cancellation, an expired time budget, an incompatible persisted artifact,
//! and a failed output commit.

use thiserror::Error;

use crate::abort_signal::AbortSignal;
use crate::identity::{AnalysisInstanceId, AnalysisKind, RunCoordinateId};
use crate::netlist::NetlistSourceLocation;
use crate::resource::ResourceLimitError;
use crate::solver::SolverError;

// Each is defined below the layers that name it, so they need not reach up
// into `analysis`: the capability refusal in `capability`, beneath the
// configuration and XSPICE code that raise one, and the convergence aid in
// `notice`, beside the notice a run raises when an aid succeeds, beneath the
// device models that record notices.
pub use crate::{capability::UnsupportedCapabilityError, notice::ContinuationAid};

/// Stable machine-readable code for a simulation failure.
///
/// Display messages are intended for people and may gain additional context.
/// Service and language-binding integrations should branch on this code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SimulationErrorCode {
    /// Normal model completion reached an API that cannot return an absent result.
    ModelFinished,
    /// The supplied [`crate::config::SimulationConfig`] violates an invariant.
    InvalidConfiguration,
    /// A configured resource budget was exceeded.
    ResourceLimit,
    /// The allocator refused storage after resource-policy admission.
    AllocationFailed,
    /// Circuit construction or device evaluation failed.
    CircuitError,
    /// A finite parameter value violates a declared numerical domain.
    ParameterDomain,
    /// A behavioral expression names an invalid node or branch-current operand.
    BehavioralReferenceError,
    /// The numerical solver failed.
    SolverError,
    /// A netlist-dependent simulation operation failed.
    NetlistError,
    /// The authored construct is well formed, but this build does not execute
    /// it.
    UnsupportedCapability,
    /// A materialized run disagrees with the deck plan that produced it.
    MaterializationMismatch,
    /// An authored output symbol is valid, but the selected analysis result
    /// cannot supply it.
    RequestedSignalUnavailable,
    /// An analysis result's signal names and numeric payload disagree with
    /// the schema promised by that result type.
    ResultSchemaMismatch,
    /// A persisted artifact was written by an incompatible format version.
    PersistenceIncompatible,
    /// A completed artifact could not be published to its destination.
    OutputCommitFailed,
    /// An iterative analysis exhausted its convergence strategy.
    ConvergenceError,
    /// The caller cancelled the operation.
    Aborted,
    /// A wall-clock or deadline budget expired before the operation finished.
    TimeLimitExceeded,
}

impl SimulationErrorCode {
    /// Stable snake-case representation used by API and report payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelFinished => "model_finished",
            Self::InvalidConfiguration => "invalid_configuration",
            Self::ResourceLimit => "resource_limit",
            Self::AllocationFailed => "allocation_failed",
            Self::CircuitError => "circuit_error",
            Self::ParameterDomain => "parameter_domain",
            Self::BehavioralReferenceError => "behavioral_reference_error",
            Self::SolverError => "solver_error",
            Self::NetlistError => "netlist_error",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::MaterializationMismatch => "materialization_mismatch",
            Self::RequestedSignalUnavailable => "requested_signal_unavailable",
            Self::ResultSchemaMismatch => "result_schema_mismatch",
            Self::PersistenceIncompatible => "persistence_incompatible",
            Self::OutputCommitFailed => "output_commit_failed",
            Self::ConvergenceError => "convergence_error",
            Self::Aborted => "aborted",
            Self::TimeLimitExceeded => "time_limit_exceeded",
        }
    }
}

impl std::fmt::Display for SimulationErrorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Stable high-level category for a simulation failure.
///
/// Categories, not variants, are what a frontend maps to an exit code, an
/// exception class, or a wire failure code. Two variants share a category
/// exactly when a caller would take the same action for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SimulationErrorCategory {
    /// Normal model-requested termination, not a failure or user cancellation.
    ModelControl,
    /// Invalid engine configuration.
    Configuration,
    /// Invalid authored netlist input.
    Netlist,
    /// Well-formed authored input this build deliberately does not execute.
    Capability,
    /// A materialized run does not match the plan that produced it.
    Materialization,
    /// A configured resource budget was exceeded or memory allocation failed.
    ResourceLimit,
    /// Circuit construction or device evaluation failed.
    Simulation,
    /// The numerical solver failed.
    Solver,
    /// An iterative analysis did not converge.
    Convergence,
    /// A valid authored output symbol is absent from the produced result.
    SignalUnavailable,
    /// A produced result violates its own published schema.
    ResultSchema,
    /// A persisted artifact cannot be read by this build.
    Persistence,
    /// A completed artifact could not be published.
    OutputCommit,
    /// The caller cancelled the run.
    Cancellation,
    /// A time budget expired.
    Timeout,
}

impl SimulationErrorCategory {
    /// Stable snake-case representation used by API and report payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelControl => "model_control",
            Self::Configuration => "configuration",
            Self::Netlist => "netlist",
            Self::Capability => "capability",
            Self::Materialization => "materialization",
            Self::ResourceLimit => "resource_limit",
            Self::Simulation => "simulation",
            Self::Solver => "solver",
            Self::Convergence => "convergence",
            Self::SignalUnavailable => "signal_unavailable",
            Self::ResultSchema => "result_schema",
            Self::Persistence => "persistence",
            Self::OutputCommit => "output_commit",
            Self::Cancellation => "cancellation",
            Self::Timeout => "timeout",
        }
    }

    /// Every failure category, in declaration order. `ModelControl` is a
    /// normal model-requested termination, not a failure, so it is left out.
    ///
    /// Frontends use this to prove their category-keyed tables are total
    /// rather than discovering a gap when a new category first fires.
    pub const ALL: &'static [Self] = &[
        Self::Configuration,
        Self::Netlist,
        Self::Capability,
        Self::Materialization,
        Self::ResourceLimit,
        Self::Simulation,
        Self::Solver,
        Self::Convergence,
        Self::SignalUnavailable,
        Self::ResultSchema,
        Self::Persistence,
        Self::OutputCommit,
        Self::Cancellation,
        Self::Timeout,
    ];
}

impl std::fmt::Display for SimulationErrorCategory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Portable metadata for a [`SimulationError`].
///
/// `retryable` is deliberately conservative: it is true only when a fresh
/// request context may safely retry the same workload without changing the
/// netlist or configuration. Deterministic numerical and resource failures are
/// false to prevent automatic retry storms.
///
/// `analysis` and `coordinate` are the typed identities the failure belongs
/// to, so a frontend never has to recover them by parsing a label. Both are
/// `None` when the failure happened outside any one analysis instance or
/// sweep point. The source span is not here because it is not `Copy`; read it
/// with [`SimulationError::source_location`].
///
/// `analysis_kind` is the kind of analysis the failure belongs to. It is the
/// kind of `analysis` when the failure names a card, and otherwise the kind a
/// capability refusal recorded: an engine refusal site knows which analysis
/// it is running, not which card ordinal asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SimulationErrorDescriptor {
    pub code: SimulationErrorCode,
    pub category: SimulationErrorCategory,
    pub retryable: bool,
    pub iterations: Option<usize>,
    pub resource_limit: Option<ResourceLimitError>,
    pub analysis: Option<AnalysisInstanceId>,
    pub analysis_kind: Option<AnalysisKind>,
    pub coordinate: Option<RunCoordinateId>,
}

/// Which step of binding a deck instance to a Verilog-A or Verilog-AMS master
/// failed.
///
/// One kind per *action a person takes next*, which is why the set is this
/// coarse and not one per message: a workbench decides between "find the
/// file", "fix the name", "fix the value on this instance", "rewire this
/// port", "write connect rules", "fix the model source", and "report a bug",
/// and nothing finer changes what it shows. The message still carries the
/// specifics; the kind is what a UI, an exit code or a regression suite
/// branches on, so none of them has to match prose.
///
/// Two distinctions the Verilog-AMS vocabulary makes are deliberately *not*
/// here. A value of the wrong type and a value outside its admitted range are
/// one [`Self::ParameterValue`], because the edit is the same and because the
/// compiled model's own runtime collapses them before the engine sees them. A
/// port declared with a discipline this route cannot bridge and a port wired
/// to a net that cannot carry it are one [`Self::PortDiscipline`], because
/// both are answered at the same terminal on the same symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElaborationErrorKind {
    /// The Verilog-A source, one of its dependencies, or a registered sealed
    /// runtime could not be read as a stable snapshot.
    MissingSource,
    /// Nothing in the design provides the master the instance names.
    UnknownModule,
    /// The name resolves, but not to exactly one module this route may use.
    ModuleNotSelected,
    /// The master declares no parameter by that name.
    ParameterUnknown,
    /// The master declares the parameter and will not take this value.
    ParameterValue,
    /// The instance does not connect the nets the master's ports need.
    PortCount,
    /// A port cannot be bridged as it is declared, or as it is connected.
    PortDiscipline,
    /// Verilog-AMS clause 7 connect-rule selection or delegation refused.
    ConnectRule,
    /// The Verilog-A compiler declined to produce an artifact for this source.
    CompileRefusal,
    /// A compiled or cached artifact failed its own integrity contract.
    CacheCorrupt,
    /// An unknown the instance brings into the circuit — an internal node or a
    /// branch current — would take a net name that is already in use. The deck
    /// author fixes it by renaming one of the two.
    NameCollision,
    /// A binding step the engine expected to succeed did not. Not the deck's
    /// fault, and the only kind that is a defect report rather than an edit.
    Internal,
}

impl ElaborationErrorKind {
    /// Stable snake-case token used by API, wire and report payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingSource => "missing_source",
            Self::UnknownModule => "unknown_module",
            Self::ModuleNotSelected => "module_not_selected",
            Self::ParameterUnknown => "parameter_unknown",
            Self::ParameterValue => "parameter_value",
            Self::PortCount => "port_count",
            Self::PortDiscipline => "port_discipline",
            Self::ConnectRule => "connect_rule",
            Self::CompileRefusal => "compile_refusal",
            Self::CacheCorrupt => "cache_corrupt",
            Self::NameCollision => "name_collision",
            Self::Internal => "internal",
        }
    }

    /// The clause rendered between the subject and the detail.
    const fn sentence(self) -> &'static str {
        match self {
            Self::MissingSource => "the Verilog-A source could not be read",
            Self::UnknownModule => "no Verilog-A module answers to that name",
            Self::ModuleNotSelected => "the module selection does not name one module",
            Self::ParameterUnknown => "the master declares no such parameter",
            Self::ParameterValue => "the parameter value is not one the master accepts",
            Self::PortCount => "the instance does not connect the nets the master declares",
            Self::PortDiscipline => "a port cannot be bridged as it is declared or connected",
            Self::ConnectRule => "the connect rules do not settle this boundary",
            Self::CompileRefusal => "the Verilog-A compiler refused this source",
            Self::CacheCorrupt => "a compiled Verilog-A artifact failed its integrity contract",
            Self::NameCollision => "an unknown this instance brings in takes a name already in use",
            Self::Internal => "the engine could not complete this binding",
        }
    }

    /// The shared taxonomy entry this kind reports as.
    ///
    /// Every authored-input kind is a netlist failure, which is what it always
    /// should have been: an X-card connecting the wrong number of nets is the
    /// deck being wrong, and reporting it as a simulation failure sent the CLI
    /// to the wrong exit code and a frontend to the wrong presentation. Only
    /// the two kinds nothing in the deck can fix stay simulation failures.
    const fn descriptor_parts(self) -> (SimulationErrorCode, SimulationErrorCategory) {
        match self {
            Self::MissingSource
            | Self::UnknownModule
            | Self::ModuleNotSelected
            | Self::ParameterUnknown
            | Self::ParameterValue
            | Self::PortCount
            | Self::PortDiscipline
            | Self::ConnectRule
            | Self::NameCollision
            | Self::CompileRefusal => (
                SimulationErrorCode::NetlistError,
                SimulationErrorCategory::Netlist,
            ),
            Self::CacheCorrupt | Self::Internal => (
                SimulationErrorCode::CircuitError,
                SimulationErrorCategory::Simulation,
            ),
        }
    }
}

impl std::fmt::Display for ElaborationErrorKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A refusal raised while elaborating a deck against a Verilog-A or mixed
/// Verilog-AMS master.
///
/// The seam between a `.VERILOGA` source and an X-card used to report about
/// forty distinct formatted strings through two untyped [`SimulationError`]
/// variants, chosen by which one each site happened to reach for. A frontend
/// could tell a missing file from a mis-wired port only by matching prose, and
/// the two variants disagreed about the same class of failure — a wrong
/// terminal count was a circuit error while an unreadable source was a netlist
/// error, so the CLI gave them different exit codes.
///
/// This is that seam's one report. `instance` is the deck's own name for the
/// X-card, which is what places the failure on a schematic; `module` is the
/// master it names or the source it came from; `kind` is what a consumer
/// branches on; `detail` is the sentence the site already wrote, unchanged
/// except where it merely repeated the subject.
///
/// `span` is present when the engine genuinely knows where to point, which
/// includes original Verilog-A compiler locations. An instance-side refusal
/// with no narrower place names the card that wrote the instance, which the
/// flattener files for every instance it leaves to the builder; an instance
/// it has no card for reports `None` rather than inventing one. Line `0` in a
/// source span means "this file", the same convention the output projection
/// already uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElaborationError {
    /// Deck name of the instance being bound, when one instance owns the
    /// failure. `None` for a design-level refusal, such as selecting the
    /// deck's connect rules, which happens before any instance is reached.
    pub instance: Option<String>,
    /// The master the instance names, or the source being elaborated.
    pub module: Option<String>,
    /// What kind of binding step failed.
    pub kind: ElaborationErrorKind,
    /// Where the offending construct was authored, when the engine knows.
    pub span: Option<NetlistSourceLocation>,
    /// The site's own explanation, naming the specifics the kind does not.
    pub detail: String,
    #[cfg(feature = "veriloga")]
    compiler_diagnostics: Vec<rspice_veriloga::SourceCompileDiagnostic>,
}

impl ElaborationError {
    /// Construct a refusal independently of the engine's selected features.
    pub fn new(kind: ElaborationErrorKind, detail: impl Into<String>) -> Self {
        Self {
            instance: None,
            module: None,
            kind,
            span: None,
            detail: detail.into(),
            #[cfg(feature = "veriloga")]
            compiler_diagnostics: Vec::new(),
        }
    }

    #[must_use]
    pub fn instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = Some(instance.into());
        self
    }

    #[must_use]
    pub fn module(mut self, module: impl Into<String>) -> Self {
        self.module = Some(module.into());
        self
    }

    /// Point at where the offending construct was authored.
    ///
    /// An instance-side refusal need not call this: elaboration points one
    /// that names no place at the card that wrote the instance.
    #[must_use]
    pub fn at(mut self, span: NetlistSourceLocation) -> Self {
        self.span = Some(span);
        self
    }

    /// Point at a whole Verilog-A source file when no narrower span is known.
    #[must_use]
    pub fn in_source(self, path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        let display = path.display().to_string();
        self.at(NetlistSourceLocation::in_file(path, 0))
            .module_if_unset(display)
    }

    fn module_if_unset(mut self, module: String) -> Self {
        if self.module.is_none() {
            self.module = Some(module);
        }
        self
    }

    /// Individual compiler findings resolved against original source files.
    #[cfg(feature = "veriloga")]
    pub fn compiler_diagnostics(&self) -> &[rspice_veriloga::SourceCompileDiagnostic] {
        &self.compiler_diagnostics
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn with_compiler_diagnostics(
        mut self,
        diagnostics: Vec<rspice_veriloga::SourceCompileDiagnostic>,
    ) -> Self {
        if let Some(primary) = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.path.is_some())
        {
            self.span = Some(NetlistSourceLocation::in_file(
                primary.path.as_ref().expect("located diagnostic"),
                primary.line.unwrap_or(0),
            ));
        }
        self.compiler_diagnostics = diagnostics;
        self
    }
}

impl std::fmt::Display for ElaborationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Elaboration error")?;
        if let Some(span) = &self.span {
            write!(formatter, " at {span}")?;
        }
        formatter.write_str(": ")?;
        match (&self.instance, &self.module) {
            (Some(instance), Some(module)) => {
                write!(formatter, "instance '{instance}' (module '{module}'): ")?;
            }
            (Some(instance), None) => write!(formatter, "instance '{instance}': ")?,
            (None, Some(module)) => write!(formatter, "module '{module}': ")?,
            (None, None) => {}
        }
        write!(formatter, "{}: {}", self.kind.sentence(), self.detail)?;
        #[cfg(feature = "veriloga")]
        for diagnostic in &self.compiler_diagnostics {
            write!(formatter, "\n{diagnostic}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ElaborationError {}

/// A materialized run that disagrees with the deck plan that produced it.
///
/// Every variant is an internal consistency failure, not an authored one: the
/// plan and the checked materializer are two derivations of the same deck and
/// one of them is wrong. They are typed rather than collapsed into a message
/// because the coordinate and the analysis identities are what a bug report
/// needs, and because the deck materializer used to own a second, parallel
/// error enum that wrapped [`SimulationError`] from the outside. Wrapping now
/// runs one way: mismatches are `SimulationError`s.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MaterializationMismatchError {
    #[error(
        "DeckPlan axes or ordered analysis identities do not match the supplied netlist's canonical plan"
    )]
    PlanNetlist,

    #[error(
        "DeckPlan has {planned} run axes, but its netlist exposes {materialized} materializer dimensions"
    )]
    AxisMaterializer { planned: usize, materialized: usize },

    #[error("DeckPlan has {planned} coordinates, but its checked materializer has {materialized}")]
    CoordinateCardinality { planned: usize, materialized: usize },

    #[error("run coordinate index {index} is outside {coordinate_count} planned coordinates")]
    CoordinateIndex {
        index: usize,
        coordinate_count: usize,
    },

    #[error("checked materializer selected different values for coordinate {coordinate}")]
    CoordinateIdentity { coordinate: RunCoordinateId },

    #[error(
        "materialized analysis identity changed at coordinate {coordinate}: expected {expected:?}, got {actual:?}; the authored physical-analysis and post-processing card set must be unconditional across every coordinate"
    )]
    AnalysisIdentity {
        coordinate: RunCoordinateId,
        expected: Vec<AnalysisKind>,
        actual: Vec<AnalysisKind>,
    },
}

impl MaterializationMismatchError {
    /// The run coordinate the mismatch was detected at, when it names one.
    pub const fn coordinate(&self) -> Option<RunCoordinateId> {
        match self {
            Self::CoordinateIdentity { coordinate } | Self::AnalysisIdentity { coordinate, .. } => {
                Some(*coordinate)
            }
            Self::PlanNetlist
            | Self::AxisMaterializer { .. }
            | Self::CoordinateCardinality { .. }
            | Self::CoordinateIndex { .. } => None,
        }
    }
}

/// A persisted artifact this build cannot read.
///
/// Kept separate from a corrupt or truncated artifact: a version mismatch is
/// a compatibility boundary an operator resolves by using the matching build,
/// not by repairing the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistenceIncompatibleError {
    /// Persisted artifact family, e.g. `"transient checkpoint"`.
    pub format: &'static str,
    /// Version read from the artifact, when the header was legible.
    pub found_version: Option<u32>,
    /// Versions this build accepts, e.g. `"1..=17"`.
    pub supported: String,
    /// Extra context, such as the containing envelope or the path.
    pub detail: Option<String>,
}

impl PersistenceIncompatibleError {
    pub fn new(
        format: &'static str,
        found_version: Option<u32>,
        supported: impl Into<String>,
    ) -> Self {
        Self {
            format,
            found_version,
            supported: supported.into(),
            detail: None,
        }
    }
}

impl std::fmt::Display for PersistenceIncompatibleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.found_version {
            Some(version) => write!(
                formatter,
                "{} format version {version} is not readable by this build (supported: {})",
                self.format, self.supported
            )?,
            None => write!(
                formatter,
                "{} format version is unreadable by this build (supported: {})",
                self.format, self.supported
            )?,
        }
        if let Some(detail) = &self.detail {
            write!(formatter, ": {detail}")?;
        }
        Ok(())
    }
}

impl std::error::Error for PersistenceIncompatibleError {}

/// Phase of transactional artifact publication that failed.
///
/// Mirrors the phases of [`rspice_output::AtomicArtifactError`] without
/// re-exporting its writer-generic type through the engine's error surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCommitPhase {
    /// The staging file could not be created.
    Prepare,
    /// Content could not be written into the staging file.
    Write,
    /// The staged bytes could not be flushed or synchronized.
    Flush,
    /// The destination entry could not be replaced.
    ///
    /// `destination_intact` is true when the previous artifact survived
    /// byte-identical, which is the difference between "nothing was published"
    /// and "a replacement landed but its durability is unproven".
    Commit { destination_intact: bool },
}

impl OutputCommitPhase {
    /// Stable snake-case representation used by API and report payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Write => "write",
            Self::Flush => "flush",
            Self::Commit { .. } => "commit",
        }
    }
}

/// A completed artifact that could not be published to its destination.
///
/// Distinct from an ordinary I/O error: the run produced correct results and
/// only their publication failed, so the operator's next step is a filesystem
/// or permission fix rather than a change to the deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputCommitError {
    /// Destination the transaction was publishing to.
    pub path: std::path::PathBuf,
    /// Publication phase that failed.
    pub phase: OutputCommitPhase,
    /// Underlying failure text.
    pub detail: String,
}

impl OutputCommitError {
    pub fn new(
        path: impl Into<std::path::PathBuf>,
        phase: OutputCommitPhase,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            phase,
            detail: detail.into(),
        }
    }

    /// Classify a failure reported by the shared transactional writer.
    pub fn from_atomic<E>(
        path: impl Into<std::path::PathBuf>,
        error: &rspice_output::AtomicArtifactError<E>,
    ) -> Self
    where
        E: std::error::Error + 'static,
    {
        use rspice_output::AtomicArtifactError as Atomic;
        let phase = match error {
            Atomic::Prepare(_) => OutputCommitPhase::Prepare,
            Atomic::Write(_) => OutputCommitPhase::Write,
            Atomic::Flush { .. } => OutputCommitPhase::Flush,
            Atomic::Commit {
                destination_state, ..
            } => OutputCommitPhase::Commit {
                destination_intact: matches!(
                    destination_state,
                    rspice_output::DestinationState::Unchanged
                ),
            },
        };
        Self::new(path, phase, error.to_string())
    }
}

impl std::fmt::Display for OutputCommitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "output commit failed during {} for '{}': {}",
            self.phase.as_str(),
            self.path.display(),
            self.detail
        )
    }
}

impl std::error::Error for OutputCommitError {}

/// A well-formed authored output symbol that is absent from one analysis
/// result.
///
/// The original spelling is retained verbatim so frontends never have to
/// reverse a canonicalized registry name to identify the failing request.
/// `analysis` is a typed identity; `analysis_label` and `coordinate_label`
/// exist only so the human-facing message can name the analysis the way the
/// deck did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedSignalUnavailableError {
    pub signal: String,
    pub analysis: Option<AnalysisInstanceId>,
    pub analysis_label: String,
    pub coordinate_label: Option<String>,
}

impl RequestedSignalUnavailableError {
    pub fn new(
        signal: impl Into<String>,
        analysis_label: impl Into<String>,
        coordinate_label: Option<String>,
    ) -> Self {
        Self {
            signal: signal.into(),
            analysis: None,
            analysis_label: analysis_label.into(),
            coordinate_label,
        }
    }

    #[must_use]
    pub fn with_analysis(mut self, analysis: AnalysisInstanceId) -> Self {
        self.analysis = Some(analysis);
        self
    }
}

impl std::fmt::Display for RequestedSignalUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "requested signal '{}' is unavailable for {} analysis",
            self.signal, self.analysis_label
        )?;
        if let Some(coordinate) = &self.coordinate_label {
            write!(formatter, " at {coordinate}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RequestedSignalUnavailableError {}

/// An internally produced analysis result whose signal registry and numeric
/// payload do not satisfy the result type's public schema.
///
/// Names are retained in their original order because ordering is part of the
/// result contract. The optional coordinate identifies the particular sweep,
/// frequency, time, or other analysis point at which the mismatch occurred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultSchemaMismatchError {
    pub analysis: Option<AnalysisInstanceId>,
    pub analysis_label: String,
    pub coordinate_label: Option<String>,
    pub signal_family: String,
    pub expected_names: Vec<String>,
    pub actual_names: Vec<String>,
    pub expected_value_count: usize,
    pub actual_value_count: usize,
}

impl ResultSchemaMismatchError {
    pub fn new(
        analysis_label: impl Into<String>,
        coordinate_label: Option<String>,
        signal_family: impl Into<String>,
        expected_names: Vec<String>,
        actual_names: Vec<String>,
        expected_value_count: usize,
        actual_value_count: usize,
    ) -> Self {
        Self {
            analysis: None,
            analysis_label: analysis_label.into(),
            coordinate_label,
            signal_family: signal_family.into(),
            expected_names,
            actual_names,
            expected_value_count,
            actual_value_count,
        }
    }

    #[must_use]
    pub fn with_analysis(mut self, analysis: AnalysisInstanceId) -> Self {
        self.analysis = Some(analysis);
        self
    }
}

impl std::fmt::Display for ResultSchemaMismatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "result schema mismatch for {} analysis",
            self.analysis_label
        )?;
        if let Some(coordinate) = &self.coordinate_label {
            write!(formatter, " at {coordinate}")?;
        }
        write!(
            formatter,
            " in {}: expected names {:?} with {} value(s), got names {:?} with {} value(s)",
            self.signal_family,
            self.expected_names,
            self.expected_value_count,
            self.actual_names,
            self.actual_value_count
        )
    }
}

impl std::error::Error for ResultSchemaMismatchError {}

/// The stage a convergence aid could not solve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContinuationStage {
    /// A stage of the aid's own schedule, at this value of its parameter:
    /// siemens for GMIN stepping, a fraction of full strength for source and
    /// gate-generation stepping, seconds for a pseudo-transient timestep.
    /// The last stage of GMIN, source and gate-generation stepping is the
    /// circuit itself.
    Step(crate::Value),
    /// The closing Newton solve of the unmodified circuit, started from the
    /// last stage the aid solved.
    UnmodifiedCircuit,
}

/// An operating-point convergence aid that did not reach the circuit's own
/// operating point.
///
/// Every stage an aid solves before its last belongs to a deformed circuit:
/// nodes shunted to ground, sources at a fraction of their value, a
/// pseudo-capacitance anchoring each unknown. Such a stage is never an
/// answer. An aid answers only with the unmodified circuit's solution at the
/// final GMIN floor and full source strength, converged and certified by the
/// residual test a direct solve faces, and reports this failure otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct ContinuationFailure {
    /// The aid that stopped.
    pub aid: ContinuationAid,
    /// The last stage it solved, in its parameter; `None` when it solved
    /// none.
    pub reached: Option<crate::Value>,
    /// The stage it could not solve.
    pub unsolved: ContinuationStage,
    /// Newton iterations the aid spent; linear solves for a linear circuit.
    pub iterations: usize,
    /// What the solver reported at the unsolved stage, when it said more
    /// than that the stage did not converge.
    pub cause: Option<String>,
}

impl std::fmt::Display for ContinuationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.aid)?;
        match self.reached {
            Some(value) => write!(formatter, " stopped at {}", self.aid.stage(value))?,
            None => formatter.write_str(" stopped before its first stage")?,
        }
        match self.unsolved {
            ContinuationStage::Step(value) => write!(
                formatter,
                "; the stage at {} did not solve",
                self.aid.stage(value)
            )?,
            ContinuationStage::UnmodifiedCircuit => formatter.write_str(
                "; the closing Newton solve of the unmodified circuit did not converge",
            )?,
        }
        if let Some(cause) = &self.cause {
            write!(formatter, " ({cause})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ContinuationFailure {}

/// Simulation errors
#[derive(Debug, Error)]
pub enum SimulationError {
    /// Internal completion propagation and compatibility for result-only APIs.
    /// A run under its own model-run scope translates this into successful
    /// normal finish.
    #[error("{0}")]
    ModelFinished(Box<crate::ModelFinish>),
    #[error("Invalid simulation configuration: {0}")]
    Configuration(#[source] crate::config::SimulationConfigError),

    #[error(transparent)]
    ResourceLimit(#[from] crate::resource::ResourceLimitError),

    /// A per-device resource limit, with the elaborated instance identity.
    #[error("Device '{instance}': {source}")]
    DeviceResourceLimit {
        instance: String,
        #[source]
        source: crate::resource::ResourceLimitError,
    },

    /// Storage could not be reserved. This is distinct from exceeding a
    /// configured policy: changing the circuit or convergence tolerances does
    /// not remedy an allocator refusal. `bytes` is the size of the storage
    /// the run asked for, so the user can tell a machine that is a little
    /// short from a request no machine could meet. Reporting it requires no
    /// allocation.
    #[error("Unable to allocate {object}: {bytes} bytes were needed: {source}")]
    Allocation {
        object: &'static str,
        bytes: usize,
        #[source]
        source: std::collections::TryReserveError,
    },

    #[error("Circuit error: {0}")]
    Circuit(String),

    /// A device could not evaluate finitely at the trial point a Newton loop
    /// handed it.
    ///
    /// Separate from [`Self::Circuit`] because the solver acts on it
    /// differently — the iterate is rejected and the step cut or the sources
    /// stepped — while a frontend does not: the descriptor, the category and
    /// the retryable flag are a circuit error's, and the display message is
    /// the device's own diagnostic verbatim.
    ///
    /// It does not leave the engine. Every analysis entry point turns it back
    /// into [`Self::Circuit`] through
    /// [`Self::into_exhausted_circuit_error`] once no retry remains, so a
    /// frontend sees one spelling of a circuit error, with the
    /// "Circuit error: " prefix the transparent variant would otherwise drop.
    #[error(transparent)]
    NonFiniteTrial(Box<crate::device::NonFiniteTrialError>),

    /// A finite parameter or resolved physical quantity violates a numerical
    /// constraint. Unlike an evaluation/convergence failure, this establishes
    /// that the trial point is outside the model's admitted parameter domain.
    /// Do not use this for arithmetic overflow, missing input, or solver errors.
    #[error("Parameter domain error: {0}")]
    ParameterDomain(String),

    #[error(transparent)]
    BehavioralReference(Box<crate::device::BehavioralReferenceError>),

    #[error(transparent)]
    UnsupportedCapability(Box<UnsupportedCapabilityError>),

    /// Binding a deck instance to a Verilog-A or mixed Verilog-AMS master
    /// failed.
    ///
    /// The whole `.VERILOGA`/X-card seam reports through this one variant so
    /// a consumer reads [`ElaborationErrorKind`] instead of matching prose,
    /// and so one class of failure cannot be a circuit error at one site and
    /// a netlist error at the next. Its descriptor is the kind's, so the exit
    /// code follows the classification rather than the variant.
    #[error(transparent)]
    Elaboration(Box<ElaborationError>),

    #[error(transparent)]
    MaterializationMismatch(Box<MaterializationMismatchError>),

    #[error("Solver error: {0}")]
    Solver(#[from] crate::solver::SolverError),

    #[error("Netlist error: {0}")]
    Netlist(String),

    /// Invalid RF port declarations, retained for typed frontend diagnostics.
    #[error("RF port error: {0}")]
    RfPort(Box<super::s_param::PortError>),

    #[error(transparent)]
    RequestedSignalUnavailable(Box<RequestedSignalUnavailableError>),

    #[error(transparent)]
    ResultSchemaMismatch(Box<ResultSchemaMismatchError>),

    #[error(transparent)]
    PersistenceIncompatible(Box<PersistenceIncompatibleError>),

    #[error(transparent)]
    OutputCommitFailed(Box<OutputCommitError>),

    /// The result sink the run wrote its accepted points through refused one:
    /// its storage or memory ran out, or a write failed. The points it
    /// accepted before stay where it wrote them.
    #[error("Writing the results stopped: {0}")]
    ResultSink(crate::result_sink::SinkStop),

    #[error("Convergence failed after {0} iterations")]
    ConvergenceFailed(usize),

    /// An operating-point convergence aid stopped short of the circuit's own
    /// operating point. It names the aid and the stage it could not solve;
    /// it is a convergence failure to every frontend.
    #[error("Convergence failed: {0}")]
    ContinuationFailed(Box<ContinuationFailure>),

    /// A convergence failure at a mixed analog/digital boundary, with what
    /// the boundary shows about it: the digital edge the failed step
    /// followed and the converter that turned it into a step, or the nets
    /// that switched in the rejected solves. `context` begins with an
    /// operating-point aid's own account when one stopped short. A transient
    /// step that ran out of retries carries here, too, the non-finite device
    /// trial an earlier attempt at the same timepoint rejected. It is a
    /// convergence failure to every frontend.
    #[error("Convergence failed after {iterations} iterations: {context}")]
    MixedConvergenceFailed { iterations: usize, context: String },

    #[error("Simulation aborted by user")]
    Aborted,

    #[error("Simulation stopped: the run's time budget expired")]
    TimeLimitExceeded,
}

impl From<RequestedSignalUnavailableError> for SimulationError {
    fn from(error: RequestedSignalUnavailableError) -> Self {
        Self::RequestedSignalUnavailable(Box::new(error))
    }
}

impl From<super::s_param::PortError> for SimulationError {
    fn from(error: super::s_param::PortError) -> Self {
        match error {
            super::s_param::PortError::Aborted => Self::Aborted,
            super::s_param::PortError::ResourceLimit(error) => Self::ResourceLimit(error),
            other => Self::RfPort(Box::new(other)),
        }
    }
}

impl From<crate::device::behavioral::BehavioralBreakpointError> for SimulationError {
    fn from(error: crate::device::behavioral::BehavioralBreakpointError) -> Self {
        use crate::device::behavioral::BehavioralBreakpointError;
        match error {
            BehavioralBreakpointError::Aborted => Self::Aborted,
            BehavioralBreakpointError::Resource(error) => Self::ResourceLimit(error),
            BehavioralBreakpointError::Allocation { bytes, source } => Self::Allocation {
                object: "behavioral source-event schedule",
                bytes,
                source,
            },
            other => Self::Circuit(other.to_string()),
        }
    }
}

impl From<ResultSchemaMismatchError> for SimulationError {
    fn from(error: ResultSchemaMismatchError) -> Self {
        Self::ResultSchemaMismatch(Box::new(error))
    }
}

impl From<UnsupportedCapabilityError> for SimulationError {
    fn from(error: UnsupportedCapabilityError) -> Self {
        Self::UnsupportedCapability(Box::new(error))
    }
}

impl From<ContinuationFailure> for SimulationError {
    fn from(error: ContinuationFailure) -> Self {
        Self::ContinuationFailed(Box::new(error))
    }
}

impl From<crate::config::SimulationConfigError> for SimulationError {
    fn from(error: crate::config::SimulationConfigError) -> Self {
        Self::Configuration(error)
    }
}

/// The one conversion the Verilog-A and mixed elaboration seam reports
/// through. Every site on that seam builds an [`ElaborationError`] and lets
/// `?` apply this, so the rendered prefix, the descriptor and the source span
/// are decided once rather than at forty call sites.
impl From<ElaborationError> for SimulationError {
    fn from(error: ElaborationError) -> Self {
        Self::Elaboration(Box::new(error))
    }
}

impl From<MaterializationMismatchError> for SimulationError {
    fn from(error: MaterializationMismatchError) -> Self {
        Self::MaterializationMismatch(Box::new(error))
    }
}

impl From<PersistenceIncompatibleError> for SimulationError {
    fn from(error: PersistenceIncompatibleError) -> Self {
        Self::PersistenceIncompatible(Box::new(error))
    }
}

impl From<OutputCommitError> for SimulationError {
    fn from(error: OutputCommitError) -> Self {
        Self::OutputCommitFailed(Box::new(error))
    }
}

impl From<crate::circuit::CircuitError> for SimulationError {
    fn from(error: crate::circuit::CircuitError) -> Self {
        match error {
            crate::circuit::CircuitError::BehavioralReference(error) => {
                Self::BehavioralReference(error)
            }
            error => Self::Circuit(error.to_string()),
        }
    }
}

/// The device layer cannot name this type, so the conversion lives here.
///
/// `device` is ranked below `engine`, which means the generated Verilog-A
/// adapter returns its own [`BuiltinInstantiationError`] and the engine widens
/// it at the boundary. Reading down is what the layer order permits; the
/// reverse is what `tests/contracts/module_layering.rs` rejects.
///
/// [`BuiltinInstantiationError`]: crate::device::veriloga_builtins::BuiltinInstantiationError
#[cfg(feature = "veriloga-builtins-base")]
impl From<crate::device::veriloga_builtins::BuiltinInstantiationError> for SimulationError {
    fn from(error: crate::device::veriloga_builtins::BuiltinInstantiationError) -> Self {
        Self::Circuit(error.0)
    }
}

/// Every stamping route reports a rejectable iterate through the same type.
///
/// A [`crate::device::StampError::Structural`] is an ordinary circuit error
/// and keeps that variant, so the only thing this widening adds is the
/// classification the Newton loops read.
impl From<crate::device::StampError> for SimulationError {
    fn from(error: crate::device::StampError) -> Self {
        match error {
            crate::device::StampError::NonFiniteTrial(trial) => Self::NonFiniteTrial(trial),
            crate::device::StampError::Structural(message) => Self::Circuit(message),
            crate::device::StampError::Aborted => Self::Aborted,
        }
    }
}

/// A container whose failed reservation can name the bytes it asked for.
pub(crate) trait ReservedBytes {
    /// The bytes the container holds once it has room for `additional` more
    /// elements: the least a reservation of `additional` asks the allocator
    /// for.
    fn bytes_to_hold(&self, additional: usize) -> usize;
}

impl<T> ReservedBytes for Vec<T> {
    fn bytes_to_hold(&self, additional: usize) -> usize {
        self.len()
            .saturating_add(additional)
            .saturating_mul(std::mem::size_of::<T>())
    }
}

impl<T> ReservedBytes for std::collections::VecDeque<T> {
    fn bytes_to_hold(&self, additional: usize) -> usize {
        self.len()
            .saturating_add(additional)
            .saturating_mul(std::mem::size_of::<T>())
    }
}

impl ReservedBytes for String {
    fn bytes_to_hold(&self, additional: usize) -> usize {
        self.len().saturating_add(additional)
    }
}

impl<C: ReservedBytes + ?Sized> ReservedBytes for &mut C {
    fn bytes_to_hold(&self, additional: usize) -> usize {
        (**self).bytes_to_hold(additional)
    }
}

impl SimulationError {
    /// This error with what it says of the deck passed through `say`.
    pub(crate) fn saying(self, say: impl Fn(String) -> String) -> Self {
        match self {
            Self::Circuit(text) => Self::Circuit(say(text)),
            Self::ParameterDomain(text) => Self::ParameterDomain(say(text)),
            Self::Netlist(text) => Self::Netlist(say(text)),
            Self::UnsupportedCapability(mut error) => {
                error.detail = say(std::mem::take(&mut error.detail));
                error.module = error.module.take().map(&say);
                error.suggestion = error.suggestion.take().map(&say);
                Self::UnsupportedCapability(error)
            }
            Self::Elaboration(mut error) => {
                error.detail = say(std::mem::take(&mut error.detail));
                error.module = error.module.take().map(&say);
                Self::Elaboration(error)
            }
            other => other,
        }
    }

    /// The typed failure of `container.try_reserve(additional)` (or its
    /// `_exact` form), naming the bytes the container needed.
    pub(crate) fn reserve_failed<C: ReservedBytes + ?Sized>(
        container: &C,
        additional: usize,
        object: &'static str,
        source: std::collections::TryReserveError,
    ) -> Self {
        Self::Allocation {
            object,
            bytes: container.bytes_to_hold(additional),
            source,
        }
    }

    /// The diagnostic of a device evaluation a Newton loop may reject as a
    /// failed iterate, or `None` when the failure has to end the run.
    ///
    /// A rejecting loop is expected to keep the returned detail and hand it
    /// back when its retry budget is exhausted: the instance, the operator and
    /// the terminal voltages that produced the non-finite result are the whole
    /// diagnostic value of the failure.
    pub(crate) fn nonfinite_trial_detail(&self) -> Option<&str> {
        self.nonfinite_trial().map(|trial| trial.detail.as_str())
    }

    /// The typed rejectable failure itself, for a loop that has to carry it
    /// across a boundary rather than only read it.
    pub(crate) fn nonfinite_trial(&self) -> Option<&crate::device::NonFiniteTrialError> {
        match self {
            Self::NonFiniteTrial(trial) => Some(&**trial),
            _ => None,
        }
    }

    /// The same failure as an analysis reports it once no retry remains.
    ///
    /// [`Self::NonFiniteTrial`] is a message to the solver: this iterate may
    /// be thrown away. Everything that can act on it — the transient timestep
    /// cut, the DC source/pseudo-transient/gmin ladder, the gmin rescue —
    /// lives below the analysis entry points, so a failure that reaches one of
    /// those has already been retried as far as the engine knows how.
    /// Reporting it as anything but a circuit error would promise a frontend a
    /// retry nobody is going to make, and would drop the "Circuit error: "
    /// prefix that the transparent variant has no room for.
    ///
    /// Applied at the DC operating point, the DC sweep, the bias seed every
    /// small-signal analysis takes from a DC solve, and the transient run —
    /// which needs it for its startup solve, a phase that ends before the
    /// Newton loop's own exhaustion wording can apply.
    pub(crate) fn into_exhausted_circuit_error(self) -> Self {
        match self {
            Self::NonFiniteTrial(trial) => Self::Circuit(trial.detail),
            other => other,
        }
    }

    /// The engine's own words for this failure, without the label of the
    /// category it falls in.
    ///
    /// The display leads with that label ("Circuit error: ", "Solver error: ")
    /// so a log keeps the classification for whoever diagnoses the run. A
    /// person told what is wrong has no use for it, and a frontend that adds
    /// its own stage in front would bury the words under several labels.
    pub fn sentence(&self) -> String {
        match self {
            Self::Configuration(error) => error.to_string(),
            Self::Circuit(message) | Self::ParameterDomain(message) | Self::Netlist(message) => {
                message.clone()
            }
            Self::Solver(error) => error.to_string(),
            Self::RfPort(error) => error.to_string(),
            other => other.to_string(),
        }
    }

    /// Return stable metadata without requiring consumers to parse the display
    /// message or duplicate knowledge of nested error variants.
    pub fn descriptor(&self) -> SimulationErrorDescriptor {
        let (code, category, retryable) = match self {
            Self::ModelFinished(_) => (
                SimulationErrorCode::ModelFinished,
                SimulationErrorCategory::ModelControl,
                false,
            ),
            Self::Configuration(crate::config::SimulationConfigError::ResourceLimit(_))
            | Self::ResourceLimit(_)
            | Self::DeviceResourceLimit { .. } => (
                SimulationErrorCode::ResourceLimit,
                SimulationErrorCategory::ResourceLimit,
                false,
            ),
            Self::Allocation { .. } => (
                SimulationErrorCode::AllocationFailed,
                SimulationErrorCategory::ResourceLimit,
                false,
            ),
            Self::Configuration(_) => (
                SimulationErrorCode::InvalidConfiguration,
                SimulationErrorCategory::Configuration,
                false,
            ),
            // A rejectable trial is a circuit error to everyone outside the
            // Newton loops: same code, same category, same retryable answer.
            Self::Circuit(_) | Self::NonFiniteTrial(_) => (
                SimulationErrorCode::CircuitError,
                SimulationErrorCategory::Simulation,
                false,
            ),
            Self::ParameterDomain(_) => (
                SimulationErrorCode::ParameterDomain,
                SimulationErrorCategory::Simulation,
                false,
            ),
            Self::BehavioralReference(_) => (
                SimulationErrorCode::BehavioralReferenceError,
                SimulationErrorCategory::Simulation,
                false,
            ),
            Self::UnsupportedCapability(_) => (
                SimulationErrorCode::UnsupportedCapability,
                SimulationErrorCategory::Capability,
                false,
            ),
            // The kind decides, not the variant: an elaboration refusal a deck
            // edit fixes is a netlist failure and one nothing in the deck can
            // fix is a simulation failure, and both spellings arrive here.
            Self::Elaboration(error) => {
                let (code, category) = error.kind.descriptor_parts();
                (code, category, false)
            }
            Self::MaterializationMismatch(_) => (
                SimulationErrorCode::MaterializationMismatch,
                SimulationErrorCategory::Materialization,
                false,
            ),
            Self::Solver(_) => (
                SimulationErrorCode::SolverError,
                SimulationErrorCategory::Solver,
                false,
            ),
            Self::Netlist(_) | Self::RfPort(_) => (
                SimulationErrorCode::NetlistError,
                SimulationErrorCategory::Netlist,
                false,
            ),
            Self::RequestedSignalUnavailable(_) => (
                SimulationErrorCode::RequestedSignalUnavailable,
                SimulationErrorCategory::SignalUnavailable,
                false,
            ),
            Self::ResultSchemaMismatch(_) => (
                SimulationErrorCode::ResultSchemaMismatch,
                SimulationErrorCategory::ResultSchema,
                false,
            ),
            Self::PersistenceIncompatible(_) => (
                SimulationErrorCode::PersistenceIncompatible,
                SimulationErrorCategory::Persistence,
                false,
            ),
            Self::OutputCommitFailed(_) | Self::ResultSink(crate::result_sink::SinkStop::Io(_)) => {
                (
                    SimulationErrorCode::OutputCommitFailed,
                    SimulationErrorCategory::OutputCommit,
                    false,
                )
            }
            Self::ResultSink(
                crate::result_sink::SinkStop::DiskFull { .. }
                | crate::result_sink::SinkStop::StorageBudget { .. },
            ) => (
                SimulationErrorCode::ResourceLimit,
                SimulationErrorCategory::ResourceLimit,
                false,
            ),
            Self::ResultSink(crate::result_sink::SinkStop::MemoryFull { .. }) => (
                SimulationErrorCode::AllocationFailed,
                SimulationErrorCategory::ResourceLimit,
                false,
            ),
            Self::ConvergenceFailed(_)
            | Self::ContinuationFailed(_)
            | Self::MixedConvergenceFailed { .. } => (
                SimulationErrorCode::ConvergenceError,
                SimulationErrorCategory::Convergence,
                false,
            ),
            Self::Aborted => (
                SimulationErrorCode::Aborted,
                SimulationErrorCategory::Cancellation,
                true,
            ),
            Self::TimeLimitExceeded => (
                SimulationErrorCode::TimeLimitExceeded,
                SimulationErrorCategory::Timeout,
                true,
            ),
        };

        SimulationErrorDescriptor {
            code,
            category,
            retryable,
            iterations: match self {
                Self::ConvergenceFailed(iterations)
                | Self::Solver(SolverError::ConvergenceFailed(iterations))
                | Self::MixedConvergenceFailed { iterations, .. } => Some(*iterations),
                Self::ContinuationFailed(failure) => Some(failure.iterations),
                _ => None,
            },
            resource_limit: match self {
                Self::Configuration(crate::config::SimulationConfigError::ResourceLimit(error))
                | Self::ResourceLimit(error)
                | Self::DeviceResourceLimit { source: error, .. } => Some(*error),
                _ => None,
            },
            analysis: self.analysis_instance(),
            analysis_kind: self
                .analysis_instance()
                .map(AnalysisInstanceId::kind)
                .or(match self {
                    Self::UnsupportedCapability(error) => error.analysis_kind,
                    _ => None,
                }),
            coordinate: self.run_coordinate(),
        }
    }

    /// The deck instance this failure belongs to, when it names one.
    ///
    /// The instance is what places a failure on a schematic, and three
    /// failure families know it: a Verilog-A or mixed elaboration refusal, a
    /// behavioral source with an invalid reference, and a capability refusal
    /// whose site recorded the instance it declined for.
    pub fn instance_name(&self) -> Option<&str> {
        match self {
            Self::Elaboration(error) => error.instance.as_deref(),
            Self::BehavioralReference(error) => Some(error.owner_name.as_str()),
            Self::UnsupportedCapability(error) => error.instance.as_deref(),
            _ => None,
        }
    }

    /// Typed analysis instance this failure belongs to, when it names one.
    pub fn analysis_instance(&self) -> Option<AnalysisInstanceId> {
        match self {
            Self::UnsupportedCapability(error) => error.analysis,
            Self::RequestedSignalUnavailable(error) => error.analysis,
            Self::ResultSchemaMismatch(error) => error.analysis,
            _ => None,
        }
    }

    /// Typed run coordinate this failure belongs to, when it names one.
    pub fn run_coordinate(&self) -> Option<RunCoordinateId> {
        match self {
            Self::MaterializationMismatch(error) => error.coordinate(),
            _ => None,
        }
    }

    /// Netlist location that authored the offending construct, when known.
    pub fn source_location(&self) -> Option<&NetlistSourceLocation> {
        match self {
            Self::UnsupportedCapability(error) => error.location.as_ref(),
            Self::Elaboration(error) => error.span.as_ref(),
            _ => None,
        }
    }

    /// Whether this failure is a cooperative stop rather than a defect.
    ///
    /// Both a caller cancellation and an expired time budget answer true: they
    /// share the "the run did not finish, and nothing is wrong with the deck"
    /// contract that every propagation site cares about.
    pub(crate) const fn is_stopped(&self) -> bool {
        matches!(self, Self::Aborted | Self::TimeLimitExceeded)
    }

    /// Whether this is a convergence failure that a mixed boundary's context
    /// can be added to.
    pub(crate) const fn is_convergence_failure(&self) -> bool {
        matches!(
            self,
            Self::ConvergenceFailed(_)
                | Self::ContinuationFailed(_)
                | Self::MixedConvergenceFailed { .. }
        )
    }

    /// This convergence failure with `detail` added to what it says, still a
    /// convergence failure with its own iteration count; an operating-point
    /// aid's account leads the context. Any other error is unchanged.
    #[must_use]
    pub(crate) fn with_convergence_context(self, detail: &str) -> Self {
        match self {
            Self::ConvergenceFailed(iterations) => Self::MixedConvergenceFailed {
                iterations,
                context: detail.to_owned(),
            },
            Self::ContinuationFailed(failure) => Self::MixedConvergenceFailed {
                iterations: failure.iterations,
                context: format!("{failure}; {detail}"),
            },
            Self::MixedConvergenceFailed {
                iterations,
                context,
            } => Self::MixedConvergenceFailed {
                iterations,
                context: format!("{context}; {detail}"),
            },
            other => other,
        }
    }

    /// The typed stop error for whichever reason `abort` recorded.
    ///
    /// Core's inner loops raise the reason-free [`Self::Aborted`] because they
    /// cannot know why the flag is set. The surface that owns the signal can,
    /// so it re-labels once at its boundary rather than every check guessing.
    pub(crate) fn from_abort(abort: &dyn AbortSignal) -> Self {
        abort
            .abort_reason()
            .select(Self::Aborted, Self::TimeLimitExceeded)
    }

    /// Re-label a propagated stop with the reason its signal recorded.
    ///
    /// Non-stop errors pass through untouched, so a frontend can apply this to
    /// every error crossing its boundary without inspecting it first.
    #[must_use]
    pub fn with_abort_reason(self, abort: &dyn AbortSignal) -> Self {
        if self.is_stopped() {
            Self::from_abort(abort)
        } else {
            self
        }
    }

    /// Construct a typed capability refusal for a well-formed authored
    /// construct this build does not execute.
    pub fn unsupported_capability(capability: &'static str, detail: impl Into<String>) -> Self {
        UnsupportedCapabilityError::new(capability, detail).into()
    }

    /// Construct a typed missing-output error while retaining the authored
    /// signal spelling and optional analysis coordinate.
    pub fn requested_signal_unavailable(
        signal: impl Into<String>,
        analysis_label: impl Into<String>,
        coordinate_label: Option<String>,
    ) -> Self {
        RequestedSignalUnavailableError::new(signal, analysis_label, coordinate_label).into()
    }

    /// Construct a typed result-schema error while retaining both ordered
    /// signal registries and their associated payload cardinalities.
    pub fn result_schema_mismatch(
        analysis_label: impl Into<String>,
        coordinate_label: Option<String>,
        signal_family: impl Into<String>,
        expected_names: Vec<String>,
        actual_names: Vec<String>,
        expected_value_count: usize,
        actual_value_count: usize,
    ) -> Self {
        ResultSchemaMismatchError::new(
            analysis_label,
            coordinate_label,
            signal_family,
            expected_names,
            actual_names,
            expected_value_count,
            actual_value_count,
        )
        .into()
    }
}

impl From<crate::netlist::OutputScheduleError> for SimulationError {
    fn from(error: crate::netlist::OutputScheduleError) -> Self {
        match error {
            crate::netlist::OutputScheduleError::Invalid(message) => Self::Circuit(message),
            crate::netlist::OutputScheduleError::ResourceLimit(error) => Self::ResourceLimit(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::AbortReason;

    #[test]
    fn unavailable_signal_descriptor_and_message_preserve_authored_symbol() {
        let error = SimulationError::requested_signal_unavailable(
            "@Mdriver[Id]",
            "DC",
            Some("sweep point 3 (7.0000000000000000e-1)".to_string()),
        );
        assert_eq!(
            error.to_string(),
            "requested signal '@Mdriver[Id]' is unavailable for DC analysis at sweep point 3 (7.0000000000000000e-1)"
        );
        let descriptor = error.descriptor();
        assert_eq!(
            descriptor.code,
            SimulationErrorCode::RequestedSignalUnavailable
        );
        assert_eq!(
            descriptor.category,
            SimulationErrorCategory::SignalUnavailable
        );
        assert!(!descriptor.retryable);
        let SimulationError::RequestedSignalUnavailable(detail) = error else {
            panic!("typed unavailable-signal variant was lost");
        };
        assert_eq!(detail.signal, "@Mdriver[Id]");
        assert_eq!(detail.analysis_label, "DC");
    }

    #[test]
    fn capability_refusals_publish_the_token_analysis_and_source_span() {
        let location = NetlistSourceLocation::in_file("decks/rf.cir", 42);
        let error = SimulationError::from(
            UnsupportedCapabilityError::new(
                "analysis.hb.device",
                "device 'Q1' has no harmonic-balance stamp",
            )
            .with_analysis(AnalysisInstanceId::new(AnalysisKind::HarmonicBalance, 1))
            .at(location.clone()),
        );

        let descriptor = error.descriptor();
        assert_eq!(descriptor.code, SimulationErrorCode::UnsupportedCapability);
        assert_eq!(descriptor.category, SimulationErrorCategory::Capability);
        assert_eq!(
            descriptor.analysis.map(|id| id.tag()).as_deref(),
            Some("hb-002")
        );
        assert_eq!(error.source_location(), Some(&location));
        assert!(
            error
                .to_string()
                .contains("unsupported capability [analysis.hb.device] in hb-002"),
            "message must carry the token and the analysis: {error}"
        );
    }

    #[test]
    fn capability_refusals_publish_their_analysis_kind_instance_and_module() {
        let error = SimulationError::from(
            UnsupportedCapabilityError::new(
                "analysis.tran.noise.shaped_process",
                "transient noise cannot render process 'b' of 'x1' (module 'shaped')",
            )
            .for_analysis_kind(AnalysisKind::Tran)
            .for_instance("x1")
            .for_module("shaped"),
        );

        let descriptor = error.descriptor();
        assert_eq!(descriptor.code, SimulationErrorCode::UnsupportedCapability);
        assert_eq!(descriptor.analysis, None);
        assert_eq!(
            descriptor.analysis_kind,
            Some(AnalysisKind::Tran),
            "a refusal without a card still reports the kind it recorded"
        );
        assert_eq!(error.instance_name(), Some("x1"));
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("typed capability variant was lost");
        };
        assert_eq!(refusal.module.as_deref(), Some("shaped"));
        assert_eq!(
            error.to_string(),
            "unsupported capability [analysis.tran.noise.shaped_process] in tran for 'x1': \
             transient noise cannot render process 'b' of 'x1' (module 'shaped')"
        );

        // A card identity wins over a recorded kind, both in the descriptor
        // and in the rendered message.
        let carded = SimulationError::from(
            UnsupportedCapabilityError::new("analysis.pss.device", "detail")
                .with_analysis(AnalysisInstanceId::new(AnalysisKind::Pss, 0))
                .for_analysis_kind(AnalysisKind::Tran),
        );
        assert_eq!(carded.descriptor().analysis_kind, Some(AnalysisKind::Pss));
        assert_eq!(
            carded.to_string(),
            "unsupported capability [analysis.pss.device] in pss-001: detail"
        );
        assert_eq!(carded.instance_name(), None);
    }

    #[test]
    fn instance_name_covers_every_family_that_knows_its_instance() {
        let elaboration = SimulationError::from(
            ElaborationError::new(ElaborationErrorKind::PortCount, "two nets for three ports")
                .instance("X7")
                .module("amp"),
        );
        assert_eq!(elaboration.instance_name(), Some("X7"));

        let behavioral = SimulationError::BehavioralReference(Box::new(
            crate::device::BehavioralReferenceError {
                owner_name: "B1".to_string(),
                canonical_owner_name: "b1".to_string(),
                dependency_name: "nowhere".to_string(),
                canonical_dependency_name: "nowhere".to_string(),
                reason: crate::device::BehavioralReferenceReason::UnknownNode,
            },
        ));
        assert_eq!(behavioral.instance_name(), Some("B1"));

        assert_eq!(
            SimulationError::unsupported_capability("analysis.hb.device", "detail").instance_name(),
            None
        );
        assert_eq!(
            SimulationError::Circuit("no instance".to_string()).instance_name(),
            None
        );
    }

    #[test]
    fn stop_errors_are_relabelled_from_the_signal_that_owns_the_reason() {
        struct Deadline;
        impl AbortSignal for Deadline {
            fn is_aborted(&self) -> bool {
                true
            }
            fn abort_reason(&self) -> AbortReason {
                AbortReason::TimeLimit
            }
        }

        let relabelled = SimulationError::Aborted.with_abort_reason(&Deadline);
        assert_eq!(
            relabelled.descriptor().code,
            SimulationErrorCode::TimeLimitExceeded
        );
        assert_eq!(
            relabelled.descriptor().category,
            SimulationErrorCategory::Timeout
        );
        assert!(relabelled.descriptor().retryable);

        let untouched = SimulationError::ConvergenceFailed(4).with_abort_reason(&Deadline);
        assert_eq!(
            untouched.descriptor().code,
            SimulationErrorCode::ConvergenceError
        );

        let cancelled = SimulationError::TimeLimitExceeded
            .with_abort_reason(&crate::abort_signal::ImmediateAbort);
        assert_eq!(cancelled.descriptor().code, SimulationErrorCode::Aborted);
    }

    #[test]
    fn materialization_mismatches_carry_their_coordinate() {
        let coordinate = RunCoordinateId::from_parts([7; 16], 0);
        let error =
            SimulationError::from(MaterializationMismatchError::CoordinateIdentity { coordinate });
        assert_eq!(
            error.descriptor().category,
            SimulationErrorCategory::Materialization
        );
        assert_eq!(error.run_coordinate(), Some(coordinate));
    }

    #[test]
    fn a_widened_string_stamping_failure_is_not_a_rejectable_trial() {
        let error = crate::device::StampError::from("no such branch".to_string());
        assert!(
            SimulationError::from(error)
                .nonfinite_trial_detail()
                .is_none()
        );
    }

    #[test]
    fn a_widened_nonfinite_trial_keeps_its_whole_diagnostic() {
        let error =
            crate::device::StampError::nonfinite_trial("x1", "Verilog-A device 'x1' ... [p=-1.0]");
        assert_eq!(
            SimulationError::from(error).nonfinite_trial_detail(),
            Some("Verilog-A device 'x1' ... [p=-1.0]")
        );
    }
}
