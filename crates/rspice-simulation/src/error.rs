//! Runner errors, and cooperative abort.
//!
//! Every runner polls the abort signal between stages rather than only at
//! the end, so cancelling a long analysis takes effect promptly instead of
//! at the next natural boundary.

use rspice_core::abort_signal::AbortSignal;
use rspice_results::convergence_attribution::ConvergenceAttribution;
use rspice_results::validation::ResultSchemaMismatch;
pub use rspice_simulation_contract::resource_failure::ResourceFailure;
pub use rspice_simulation_contract::result_storage::ResultStorageFailure;
use rspice_simulation_contract::worker_error::WorkerSimulationError;

/// A node or device that a behavioral expression names and the circuit does
/// not bind.
#[derive(Debug, Clone, PartialEq)]
pub struct UnboundReference {
    pub owner_name: String,
    pub canonical_owner_name: String,
    pub dependency_name: String,
    pub canonical_dependency_name: String,
    pub reason: String,
    /// The file and line of the source's card, as
    /// [`SimulationError::Elaboration`] gives an instance's.
    pub location: Option<String>,
}

/// Errors that can occur during simulation
#[derive(Debug, Clone, PartialEq)]
pub enum SimulationError {
    /// A device policy or allocator refusal, preserving the core classification.
    ResourceFailure(ResourceFailure),
    /// Netlist parsing error
    ParseError(String),

    /// A node or device referenced by a behavioral expression could not be bound.
    BehavioralReference(Box<UnboundReference>),

    /// Circuit building error
    CircuitError(String),

    /// Binding an instance to a Verilog-A or mixed Verilog-AMS master failed.
    ///
    /// Kept apart from [`Self::ParseError`] and [`Self::CircuitError`] — which
    /// is where the whole `.VERILOGA` seam used to land, split between them by
    /// whichever untyped engine variant each site happened to reach for —
    /// because the workbench acts on this one: `instance` names the symbol to
    /// mark on the schematic, `module` the master to open, `location` the
    /// source file to show, and `kind` decides between "the file is missing",
    /// "the name is wrong", "this value is wrong", "this port is wrong", and
    /// "this is ours to fix" without reading a word of the message.
    Elaboration {
        /// Deck name of the instance, when one instance owns the failure.
        instance: Option<String>,
        /// The master or source the failure is about.
        module: Option<String>,
        /// Stable token from `rspice_core::ElaborationErrorKind::as_str`.
        kind: String,
        /// File and line the engine could point at, rendered as it renders it.
        location: Option<String>,
        /// The engine's full sentence, which is what a person reads.
        message: String,
    },

    /// A well-formed deck this build deliberately declines to run.
    ///
    /// The typed form of the engine's capability refusal: `capability` is the
    /// stable token automation branches on, `analysis_kind` the analysis tag
    /// (`"ac"`, `"pss"`) that declined, and `instance` and `module` the deck
    /// instance and master it declined for, so the workbench can mark the
    /// symbol and name the analysis without reading the sentence.
    UnsupportedCapability {
        /// Stable dotted token from `rspice_core::UnsupportedCapabilityError`.
        capability: String,
        /// Tag of the analysis kind that refused, when the engine knew it.
        analysis_kind: Option<String>,
        /// Deck name of the refused instance, when one instance owns it.
        instance: Option<String>,
        /// The module or model the refused instance is built from.
        module: Option<String>,
        /// The engine's full sentence, which is what a person reads.
        message: String,
    },

    /// Solver error
    SolverError(String),

    /// A well-formed output request the finished analysis does not carry.
    ///
    /// The signal is the spelling that was authored, not the registry's
    /// canonical form: what a person has to fix is the request they wrote,
    /// and naming it back to them in another spelling would not identify it.
    RequestedSignalUnavailable {
        signal: String,
        analysis: String,
        coordinate: Option<String>,
    },

    /// A result whose signal registry and numeric payload disagree with the
    /// schema its own result type promises.
    ///
    /// Nothing in the design is at fault and no edit fixes it, so the detail
    /// exists to be reported rather than acted on. Boxed because the payload
    /// is wider than every other variant and this enum is the error half of
    /// `Result` throughout the crate.
    ResultSchemaMismatch(Box<ResultSchemaMismatch>),

    /// Convergence failure
    ConvergenceFailed { iterations: usize, message: String },

    /// A failure the engine could attribute to named design objects.
    ///
    /// `message` is the exact text the unattributed variant would have
    /// displayed, so nothing a person reads changes when the engine gains
    /// the ability to name the objects behind it. The attribution is the
    /// addition, and it is what lets a schematic mark them.
    Attributed {
        message: String,
        attribution: ConvergenceAttribution,
    },

    /// Simulation was aborted
    Aborted,

    /// A simulation is already running
    AlreadyRunning,

    /// Thread panicked
    ThreadPanic,

    /// The browser's engine stopped before it answered: it crashed, or its
    /// worker could not be started or could not take the request.
    ///
    /// Kept apart from [`Self::InvalidConfig`], where it used to land, because
    /// nothing in the design or its setup is at fault and a reader told so
    /// would go looking for a mistake that is not there. The text is what the
    /// browser reported.
    EngineStopped(String),

    /// A request the runner refused, or a failure a service reported in its
    /// own words.
    InvalidConfig(String),

    /// A failure a service reported with the stage it failed in.
    ///
    /// Kept apart from [`Self::InvalidConfig`], where it used to land as one
    /// string, because it has two readers. A log keeps `account`: the
    /// engine's words, after the stage that says where the run failed when
    /// one does ("it could not run the PSS it needs: ..."), which is what
    /// whoever diagnoses the run needs. A person reads `sentence`: the
    /// engine's words alone, with any remedy after them.
    Staged { account: String, sentence: String },

    /// An engine outcome the result-only runner cannot represent.
    UnsupportedOutcome(String),

    /// A configurable production resource budget was exceeded.
    ResourceLimit {
        resource: String,
        requested: usize,
        limit: usize,
    },

    /// The run's results could not be kept: the storage holding its results store filled or
    /// could not be written.
    ///
    /// Kept apart from [`Self::CircuitError`], where a results store's failure used to land, for
    /// the reason [`Self::EngineStopped`] is: nothing in the design is at fault, and a reader told
    /// it was would look there for a mistake that is not there.
    ResultStorage(ResultStorageFailure),
}

impl std::fmt::Display for SimulationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ResourceFailure(error) => std::fmt::Display::fmt(error, f),
            // The words alone, without the label of the category they fall
            // in: a run's log reads "<analysis> failed: <words>", and the
            // category is the variant, for whatever acts on it.
            SimulationError::ParseError(msg)
            | SimulationError::CircuitError(msg)
            | SimulationError::SolverError(msg)
            | SimulationError::InvalidConfig(msg) => f.write_str(msg),
            SimulationError::BehavioralReference(unbound) => {
                let UnboundReference {
                    canonical_owner_name,
                    canonical_dependency_name,
                    reason,
                    location,
                    ..
                } = &**unbound;
                if let Some(location) = location {
                    write!(f, "{location}: ")?;
                }
                write!(
                    f,
                    "Device instance {canonical_owner_name}: Problem with value for \
                     {canonical_dependency_name} in {canonical_owner_name} ({reason})"
                )
            }
            // The engine's own rendering, verbatim: it already leads with the
            // span, the instance and the master, so re-labelling it here would
            // only push that identification further from the reader.
            SimulationError::Elaboration { message, .. } => write!(f, "{message}"),
            // The core text, verbatim: it already carries the token, the
            // analysis and the instance.
            SimulationError::UnsupportedCapability { message, .. } => write!(f, "{message}"),
            SimulationError::RequestedSignalUnavailable {
                signal,
                analysis,
                coordinate,
            } => {
                write!(
                    f,
                    "Requested signal '{signal}' is unavailable for {analysis} analysis"
                )?;
                match coordinate {
                    Some(coordinate) => write!(f, " at {coordinate}"),
                    None => Ok(()),
                }
            }
            SimulationError::ResultSchemaMismatch(mismatch) => write!(f, "{mismatch}"),
            SimulationError::ConvergenceFailed {
                iterations,
                message,
            } => {
                write!(
                    f,
                    "Convergence failed after {} iterations: {}",
                    iterations, message
                )
            }
            SimulationError::Attributed { message, .. } => write!(f, "{message}"),
            SimulationError::Aborted => write!(f, "Simulation aborted"),
            SimulationError::AlreadyRunning => write!(f, "A simulation is already running"),
            SimulationError::ThreadPanic => write!(f, "Simulation thread panicked"),
            SimulationError::EngineStopped(msg) => {
                write!(f, "The simulation engine stopped unexpectedly: {msg}")
            }
            // The stage that says where the run failed, when one does, then
            // the engine's words.
            SimulationError::Staged { account, .. } => f.write_str(account),
            SimulationError::UnsupportedOutcome(msg) => {
                write!(f, "Unsupported simulation outcome: {msg}")
            }
            SimulationError::ResourceLimit {
                resource,
                requested,
                limit,
            } => write!(
                f,
                "Resource limit exceeded for {resource}: requested {requested}, limit {limit}"
            ),
            SimulationError::ResultStorage(failure) => std::fmt::Display::fmt(failure, f),
        }
    }
}

impl SimulationError {
    /// Translate a core failure, retaining matching convergence attribution.
    ///
    /// When the engine could name the circuit objects behind this failure,
    /// the translation keeps the prose and adds them. The engine records an
    /// attribution wherever a solve gives up, and a later convergence aid may
    /// still rescue that solve, so the recorded attribution is used only when
    /// it says it belongs to the error actually being translated.
    pub fn from_engine(engine: &rspice_core::Engine, err: rspice_core::SimulationError) -> Self {
        let attribution = Self::engine_attribution_for(engine, &err);
        let translated = SimulationError::from(err);
        match attribution {
            Some(attribution) => SimulationError::Attributed {
                message: translated.to_string(),
                attribution,
            },
            None => translated,
        }
    }

    /// The engine's attribution for `err`, if it recorded one for this error.
    ///
    /// The analyses run against engines resolved from `engine`, which
    /// share its metrics, so the supplied engine is where the record
    /// lands whichever entry point produced the failure.
    fn engine_attribution_for(
        engine: &rspice_core::Engine,
        err: &rspice_core::SimulationError,
    ) -> Option<ConvergenceAttribution> {
        let rendered = err.to_string();
        let diagnostic = engine.convergence_quality().failure_diagnostic?;
        diagnostic
            .describes(&rendered)
            .then(|| rspice_results::convergence_attribution::from_core(&diagnostic))
    }

    /// What a person reads of this failure: the engine's sentence, starting
    /// with a capital and ending with a full stop, without the stage it
    /// failed in. The display keeps the stage, for a log.
    ///
    /// An attributed failure reads as the engine rendered it: the objects it
    /// names are matched against those words wherever the failure is shown.
    #[must_use]
    pub fn sentence(&self) -> String {
        let words = match self {
            Self::Staged { sentence, .. } => sentence.as_str(),
            Self::ParseError(message)
            | Self::CircuitError(message)
            | Self::SolverError(message)
            | Self::InvalidConfig(message) => message.as_str(),
            Self::UnsupportedCapability {
                capability,
                message,
                ..
            } => refusal_in_sentences(capability, message).unwrap_or(message),
            Self::BehavioralReference(unbound) => {
                let said = unbound_reference(
                    &unbound.owner_name,
                    &unbound.dependency_name,
                    &unbound.reason,
                );
                return match &unbound.location {
                    Some(location) => as_sentence(&format!("{location}: {said}")),
                    None => said,
                };
            }
            other => return as_sentence(&other.to_string()),
        };
        as_sentence(words)
    }

    /// The design objects the engine named for this failure, if it named any.
    ///
    /// One reader of the [`Self::Attributed`] payload, so the console anchor
    /// and any later marker are looking at the same answer rather than each
    /// re-matching the variant.
    #[must_use]
    pub fn attribution(&self) -> Option<&ConvergenceAttribution> {
        match self {
            Self::Attributed { attribution, .. } => Some(attribution),
            _ => None,
        }
    }
}

impl std::error::Error for SimulationError {}

/// `words` as a sentence: a capital first letter and a closing full stop.
fn as_sentence(words: &str) -> String {
    let words = words.trim();
    let mut chars = words.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut sentence: String = first.to_uppercase().chain(chars).collect();
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    sentence
}

/// What a person reads when the formula of `owner` reads `named`, which the
/// circuit does not have or cannot give it.
fn unbound_reference(owner: &str, named: &str, reason: &str) -> String {
    use rspice_core::device::BehavioralReferenceReason as Reason;
    if reason == Reason::UnknownNode.as_str() {
        format!("{owner} reads the voltage of {named}, but there is no net {named}.")
    } else if reason == Reason::UnknownDevice.as_str() {
        format!("{owner} reads the current of {named}, but there is no {named}.")
    } else {
        format!(
            "{owner} reads the current of {named}, which a formula cannot read. Put a voltage \
             source of 0 V in series with {named} and read the current of that source."
        )
    }
}

/// A refusal's reason, when the engine wrote it as whole sentences: the
/// words after the token and the analysis and instance the display names
/// before them, for a log.
fn refusal_in_sentences<'a>(capability: &str, message: &'a str) -> Option<&'a str> {
    let (_, rest) = message.split_once(&format!("[{capability}]"))?;
    let (_, reason) = rest.split_once(": ")?;
    (reason.starts_with(char::is_uppercase) && reason.ends_with('.')).then_some(reason)
}

impl From<rspice_core::SimulationError> for SimulationError {
    fn from(err: rspice_core::SimulationError) -> Self {
        match err {
            error @ rspice_core::SimulationError::Allocation { .. } => {
                ServiceRunError::from(error).into()
            }
            // Result-only entry points cannot represent completion before a
            // numerical result exists. Keep the model diagnostic and identify
            // the runner limitation rather than blaming the circuit or solver.
            rspice_core::SimulationError::ModelFinished(finish) => {
                SimulationError::UnsupportedOutcome(format!(
                    "the UI result runner cannot represent model-requested completion: {finish}"
                ))
            }
            rspice_core::SimulationError::Configuration(
                rspice_core::SimulationConfigError::ResourceLimit(error),
            )
            | rspice_core::SimulationError::ResourceLimit(error) => {
                SimulationError::ResourceLimit {
                    resource: error.resource.as_str().to_string(),
                    requested: error.requested,
                    limit: error.limit,
                }
            }
            rspice_core::SimulationError::Configuration(error) => {
                SimulationError::InvalidConfig(error.to_string())
            }
            rspice_core::SimulationError::BehavioralReference(error) => {
                SimulationError::BehavioralReference(Box::new(UnboundReference {
                    owner_name: error.owner_name,
                    canonical_owner_name: error.canonical_owner_name,
                    dependency_name: error.dependency_name,
                    canonical_dependency_name: error.canonical_dependency_name,
                    reason: error.reason.as_str().to_string(),
                    location: error.card.map(|card| card.to_string()),
                }))
            }
            rspice_core::SimulationError::Circuit(msg) => SimulationError::CircuitError(msg),
            // The one place the Verilog-A and mixed elaboration seam is
            // classified. It used to arrive here as `Circuit` or `Netlist`
            // depending on which untyped variant each of some forty sites
            // reached for, so a missing `.va` and a mis-wired discrete port
            // were the same thing to this bridge and a wrong terminal count
            // and an unreadable source were different things. The kind is now
            // the engine's answer and this carries it through unchanged; the
            // message is the engine's own rendering, which already names the
            // instance, the master and the source span.
            rspice_core::SimulationError::Elaboration(error) => {
                let message = error.to_string();
                let rspice_core::ElaborationError {
                    instance,
                    module,
                    kind,
                    span,
                    ..
                } = *error;
                SimulationError::Elaboration {
                    instance,
                    module,
                    kind: kind.as_str().to_owned(),
                    location: span.map(|span| span.to_string()),
                    message,
                }
            }
            // A device that could not evaluate finitely at a trial iterate is
            // a circuit error to the UI: the classification exists for the
            // solver's retry ladder, and by the time a run ends the engine has
            // no retries left. Its display is the device's own diagnostic.
            rspice_core::SimulationError::NonFiniteTrial(error) => {
                SimulationError::CircuitError(error.to_string())
            }
            rspice_core::SimulationError::Solver(solver_err) => {
                SimulationError::SolverError(solver_err.to_string())
            }
            rspice_core::SimulationError::Netlist(msg) => SimulationError::ParseError(msg),
            rspice_core::SimulationError::RfPort(error) => {
                SimulationError::ParseError(error.to_string())
            }
            rspice_core::SimulationError::RequestedSignalUnavailable(error) => {
                let error = *error;
                SimulationError::RequestedSignalUnavailable {
                    signal: error.signal,
                    analysis: error.analysis_label,
                    coordinate: error.coordinate_label,
                }
            }
            rspice_core::SimulationError::ResultSchemaMismatch(error) => {
                let error = *error;
                SimulationError::ResultSchemaMismatch(Box::new(ResultSchemaMismatch {
                    analysis: error.analysis_label,
                    coordinate: error.coordinate_label,
                    signal_family: error.signal_family,
                    expected_names: error.expected_names,
                    actual_names: error.actual_names,
                    expected_value_count: error.expected_value_count,
                    actual_value_count: error.actual_value_count,
                }))
            }
            rspice_core::SimulationError::ConvergenceFailed(iterations) => {
                SimulationError::ConvergenceFailed {
                    iterations,
                    message: "Newton-Raphson iteration limit exceeded".to_string(),
                }
            }
            rspice_core::SimulationError::ContinuationFailed(failure) => {
                SimulationError::ConvergenceFailed {
                    iterations: failure.iterations,
                    message: failure.to_string(),
                }
            }
            rspice_core::SimulationError::MixedConvergenceFailed {
                iterations,
                context,
            } => SimulationError::ConvergenceFailed {
                iterations,
                message: context,
            },
            rspice_core::SimulationError::Aborted => SimulationError::Aborted,
            // An expired time budget is a stop, not a failed circuit; the UI
            // treats it exactly as it treats a user cancellation until it
            // grows a distinct presentation for it.
            rspice_core::SimulationError::TimeLimitExceeded => SimulationError::Aborted,
            rspice_core::SimulationError::UnsupportedCapability(refusal) => {
                CapabilityRefusal::from(*refusal).into()
            }
            // Categories this bridge has no dedicated presentation for yet.
            // They keep their full message, which already names the
            // coordinate or the artifact that failed.
            rspice_core::SimulationError::ResultSink(stop) => {
                SimulationError::ResultStorage(ResultStorageFailure::from_sink_stop(stop, None))
            }
            other @ (rspice_core::SimulationError::ParameterDomain(_)
            | rspice_core::SimulationError::MaterializationMismatch(_)
            | rspice_core::SimulationError::PersistenceIncompatible(_)
            | rspice_core::SimulationError::OutputCommitFailed(_)) => {
                SimulationError::CircuitError(other.to_string())
            }
        }
    }
}

impl From<SimulationError> for WorkerSimulationError {
    fn from(value: SimulationError) -> Self {
        match value {
            SimulationError::ResourceFailure(error) => Self::ResourceFailure(error),
            SimulationError::ParseError(message) => Self::ParseError(message),
            SimulationError::BehavioralReference(unbound) => {
                let UnboundReference {
                    owner_name,
                    canonical_owner_name,
                    dependency_name,
                    canonical_dependency_name,
                    reason,
                    location,
                } = *unbound;
                Self::BehavioralReference {
                    owner_name,
                    canonical_owner_name,
                    dependency_name,
                    canonical_dependency_name,
                    reason,
                    location,
                }
            }
            SimulationError::CircuitError(message) => Self::CircuitError(message),
            SimulationError::Elaboration {
                instance,
                module,
                kind,
                location,
                message,
            } => Self::Elaboration {
                instance,
                module,
                kind,
                location,
                message,
            },
            SimulationError::UnsupportedCapability {
                capability,
                analysis_kind,
                instance,
                module,
                message,
            } => Self::UnsupportedCapability {
                capability,
                analysis_kind,
                instance,
                module,
                message,
            },
            SimulationError::SolverError(message) => Self::SolverError(message),
            SimulationError::RequestedSignalUnavailable {
                signal,
                analysis,
                coordinate,
            } => Self::RequestedSignalUnavailable {
                signal,
                analysis,
                coordinate,
            },
            SimulationError::ResultSchemaMismatch(mismatch) => Self::ResultSchemaMismatch(mismatch),
            SimulationError::ConvergenceFailed {
                iterations,
                message,
            } => Self::ConvergenceFailed {
                iterations,
                message,
            },
            SimulationError::Attributed {
                message,
                attribution,
            } => Self::Attributed {
                message,
                attribution,
            },
            SimulationError::Aborted => Self::Aborted,
            SimulationError::AlreadyRunning => Self::AlreadyRunning,
            SimulationError::ThreadPanic => Self::ThreadPanic,
            SimulationError::EngineStopped(message) => Self::EngineStopped(message),
            SimulationError::InvalidConfig(message) => Self::InvalidConfig(message),
            SimulationError::Staged { account, sentence } => Self::Staged { account, sentence },
            SimulationError::UnsupportedOutcome(message) => Self::UnsupportedOutcome(message),
            SimulationError::ResourceLimit {
                resource,
                requested,
                limit,
            } => Self::ResourceLimit {
                resource,
                requested,
                limit,
            },
            SimulationError::ResultStorage(failure) => Self::ResultStorage(failure),
        }
    }
}

impl From<WorkerSimulationError> for SimulationError {
    fn from(value: WorkerSimulationError) -> Self {
        match value {
            WorkerSimulationError::ResourceFailure(error) => Self::ResourceFailure(error),
            WorkerSimulationError::ParseError(message) => Self::ParseError(message),
            WorkerSimulationError::BehavioralReference {
                owner_name,
                canonical_owner_name,
                dependency_name,
                canonical_dependency_name,
                reason,
                location,
            } => Self::BehavioralReference(Box::new(UnboundReference {
                owner_name,
                canonical_owner_name,
                dependency_name,
                canonical_dependency_name,
                reason,
                location,
            })),
            WorkerSimulationError::CircuitError(message) => Self::CircuitError(message),
            WorkerSimulationError::Elaboration {
                instance,
                module,
                kind,
                location,
                message,
            } => Self::Elaboration {
                instance,
                module,
                kind,
                location,
                message,
            },
            WorkerSimulationError::UnsupportedCapability {
                capability,
                analysis_kind,
                instance,
                module,
                message,
            } => Self::UnsupportedCapability {
                capability,
                analysis_kind,
                instance,
                module,
                message,
            },
            WorkerSimulationError::SolverError(message) => Self::SolverError(message),
            WorkerSimulationError::RequestedSignalUnavailable {
                signal,
                analysis,
                coordinate,
            } => Self::RequestedSignalUnavailable {
                signal,
                analysis,
                coordinate,
            },
            WorkerSimulationError::ResultSchemaMismatch(mismatch) => {
                Self::ResultSchemaMismatch(mismatch)
            }
            WorkerSimulationError::ConvergenceFailed {
                iterations,
                message,
            } => Self::ConvergenceFailed {
                iterations,
                message,
            },
            WorkerSimulationError::Attributed {
                message,
                attribution,
            } => Self::Attributed {
                message,
                attribution,
            },
            WorkerSimulationError::Aborted => Self::Aborted,
            WorkerSimulationError::AlreadyRunning => Self::AlreadyRunning,
            WorkerSimulationError::ThreadPanic => Self::ThreadPanic,
            WorkerSimulationError::EngineStopped(message) => Self::EngineStopped(message),
            WorkerSimulationError::InvalidConfig(message) => Self::InvalidConfig(message),
            WorkerSimulationError::Staged { account, sentence } => {
                Self::Staged { account, sentence }
            }
            WorkerSimulationError::UnsupportedOutcome(message) => Self::UnsupportedOutcome(message),
            WorkerSimulationError::ResourceLimit {
                resource,
                requested,
                limit,
            } => Self::ResourceLimit {
                resource,
                requested,
                limit,
            },
            WorkerSimulationError::ResultStorage(failure) => Self::ResultStorage(failure),
        }
    }
}

/// Typed error returned by cancellable simulation-service APIs.
///
/// Legacy synchronous APIs continue to expose `String` for compatibility,
/// but production execution uses this type so cancellation and resource
/// exhaustion can never be mistaken for configuration or solver failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceRunError {
    #[error(transparent)]
    ResourceFailure(#[from] ResourceFailure),
    /// Cooperative cancellation was requested.
    #[error("Simulation aborted")]
    Aborted,
    /// A configurable production resource budget was exceeded.
    #[error(transparent)]
    ResourceLimit(#[from] rspice_core::ResourceLimitError),
    /// The engine deliberately declined the analysis. Kept typed through the
    /// service layers, and never prefixed with a stage context, so the
    /// runner reports the refusal's own identity rather than prose.
    #[error("{}", .0.message)]
    UnsupportedCapability(Box<CapabilityRefusal>),
    /// The engine refused to bind the deck. Kept typed, and unprefixed, for
    /// the same reason: the runner reports the refusal's kind, instance and
    /// card rather than a stage's prose around them.
    #[error("{0}")]
    Elaboration(Box<rspice_core::ElaborationError>),
    /// Validation, parsing, circuit, or solver failure.
    #[error("{0}")]
    Failure(String),
    /// A failure with the stage it failed in: `account` holds the stage that
    /// says where, when one does, in front of the engine's words, which a log
    /// keeps, and `sentence` the words alone, which a person reads.
    #[error("{account}")]
    Staged { account: String, sentence: String },
}

/// A capability refusal's identity as every runner error carries it: the
/// engine's token, the tag of the analysis kind that refused, the deck
/// instance and module it refused, and the engine's own sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityRefusal {
    pub capability: String,
    pub analysis_kind: Option<String>,
    pub instance: Option<String>,
    pub module: Option<String>,
    pub message: String,
}

impl From<rspice_core::UnsupportedCapabilityError> for CapabilityRefusal {
    fn from(refusal: rspice_core::UnsupportedCapabilityError) -> Self {
        let message = refusal.to_string();
        // The descriptor's rule: the card's kind when the refusal names a
        // card, else the kind the refusal site recorded.
        let analysis_kind = refusal
            .analysis
            .map(|analysis| analysis.kind())
            .or(refusal.analysis_kind)
            .map(|kind| kind.tag().to_owned());
        Self {
            capability: refusal.capability.to_owned(),
            analysis_kind,
            instance: refusal.instance,
            module: refusal.module,
            message,
        }
    }
}

impl From<CapabilityRefusal> for SimulationError {
    fn from(refusal: CapabilityRefusal) -> Self {
        let CapabilityRefusal {
            capability,
            analysis_kind,
            instance,
            module,
            message,
        } = refusal;
        Self::UnsupportedCapability {
            capability,
            analysis_kind,
            instance,
            module,
            message,
        }
    }
}

/// Result type for cancellable simulation-service APIs.
pub type ServiceRunResult<T> = Result<T, ServiceRunError>;

impl ServiceRunError {
    /// Preserve typed cancellation and resource failures while saying where
    /// an ordinary core error happened.
    ///
    /// `stage` is a clause that reads after "<analysis> failed: " in the
    /// run's log, such as "it could not run the PSS it needs". A failure in
    /// the analysis's own solve has no stage worth naming: the log already
    /// names the analysis, so it converts with `From` instead.
    pub fn from_core(stage: &str, error: rspice_core::SimulationError) -> Self {
        Self::from(error).with_context(stage)
    }

    /// Create a typed resource-limit error without relying on display-string
    /// parsing in UI-owned expansion code.
    pub fn resource_limit(
        resource: rspice_core::ResourceKind,
        requested: usize,
        limit: usize,
    ) -> Self {
        Self::ResourceLimit(rspice_core::ResourceLimitError {
            resource,
            requested,
            limit,
        })
    }

    /// Add context to ordinary failures while preserving cancellation and
    /// structured resource-limit errors.
    fn with_context(self, context: &str) -> Self {
        match self {
            Self::Failure(message) => Self::Staged {
                account: format!("{context}: {message}"),
                sentence: message,
            },
            Self::Staged { account, sentence } => Self::Staged {
                account: format!("{context}: {account}"),
                sentence,
            },
            other => other,
        }
    }

    /// An ordinary failure with its words rewritten by `words`, in the
    /// account a log keeps and the sentence a person reads alike: a remedy
    /// said after the engine's sentence, say. Cancellation, limits and the
    /// engine's typed refusals are returned as they are.
    #[must_use]
    pub fn reworded(self, words: impl Fn(&str) -> String) -> Self {
        match self {
            Self::Failure(message) => Self::Failure(words(&message)),
            Self::Staged { account, sentence } => Self::Staged {
                account: words(&account),
                sentence: words(&sentence),
            },
            other => other,
        }
    }

    #[inline]
    pub fn is_aborted(&self) -> bool {
        matches!(self, Self::Aborted)
    }
}

impl From<rspice_core::SimulationError> for ServiceRunError {
    fn from(error: rspice_core::SimulationError) -> Self {
        match error {
            rspice_core::SimulationError::Allocation {
                object,
                bytes,
                source,
            } => Self::ResourceFailure(ResourceFailure::Allocation {
                object: object.into(),
                bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
                detail: source.to_string(),
            }),
            rspice_core::SimulationError::Aborted => Self::Aborted,
            rspice_core::SimulationError::Configuration(
                rspice_core::SimulationConfigError::ResourceLimit(error),
            )
            | rspice_core::SimulationError::ResourceLimit(error) => Self::ResourceLimit(error),
            rspice_core::SimulationError::UnsupportedCapability(refusal) => {
                Self::UnsupportedCapability(Box::new(CapabilityRefusal::from(*refusal)))
            }
            rspice_core::SimulationError::Elaboration(refusal) => Self::Elaboration(refusal),
            // The engine's words without the label of the category they fall
            // in ("Circuit error: "), which says nothing a person can act on;
            // a stage, when a service names one, goes in front.
            other => {
                let words = other.sentence();
                Self::Staged {
                    account: words.clone(),
                    sentence: words,
                }
            }
        }
    }
}

impl From<rspice_core::netlist::OutputScheduleError> for ServiceRunError {
    fn from(error: rspice_core::netlist::OutputScheduleError) -> Self {
        match error {
            rspice_core::netlist::OutputScheduleError::Invalid(message) => Self::Failure(message),
            rspice_core::netlist::OutputScheduleError::ResourceLimit(error) => {
                Self::ResourceLimit(error)
            }
        }
    }
}

impl From<String> for ServiceRunError {
    fn from(error: String) -> Self {
        Self::Failure(error)
    }
}

impl From<&str> for ServiceRunError {
    fn from(error: &str) -> Self {
        Self::Failure(error.to_string())
    }
}

#[inline]
pub fn ensure_not_aborted(abort: &dyn AbortSignal) -> ServiceRunResult<()> {
    if abort.is_aborted() {
        Err(ServiceRunError::Aborted)
    } else {
        Ok(())
    }
}

/// Execute an abort-aware service without degrading its typed cancellation
/// into an invalid-configuration message.
pub fn run_abort_aware_service<T, F>(abort: &dyn AbortSignal, run: F) -> Result<T, SimulationError>
where
    F: FnOnce() -> ServiceRunResult<T>,
{
    ensure_not_aborted(abort).map_err(SimulationError::from)?;
    let result = run();
    ensure_not_aborted(abort).map_err(SimulationError::from)?;
    result.map_err(SimulationError::from)
}

impl From<ServiceRunError> for SimulationError {
    fn from(error: ServiceRunError) -> Self {
        match error {
            ServiceRunError::ResourceFailure(error) => Self::ResourceFailure(error),
            ServiceRunError::Aborted => SimulationError::Aborted,
            ServiceRunError::ResourceLimit(error) => SimulationError::ResourceLimit {
                resource: error.resource.as_str().to_string(),
                requested: error.requested,
                limit: error.limit,
            },
            ServiceRunError::UnsupportedCapability(refusal) => (*refusal).into(),
            ServiceRunError::Elaboration(refusal) => {
                rspice_core::SimulationError::Elaboration(refusal).into()
            }
            ServiceRunError::Failure(message) => SimulationError::InvalidConfig(message),
            ServiceRunError::Staged { account, sentence } => {
                SimulationError::Staged { account, sentence }
            }
        }
    }
}

/// Poll cancellation at a bounded cadence inside large scalar loops.
///
/// Callers retain explicit entry/exit and outer-stage checks. This helper
/// bounds cancellation latency without paying for a virtual/atomic poll on
/// every copied or transformed sample.
#[inline]
pub fn poll_periodically(abort: &dyn AbortSignal, index: usize) -> ServiceRunResult<()> {
    const POLL_STRIDE: usize = 64;
    if index.is_multiple_of(POLL_STRIDE) {
        ensure_not_aborted(abort)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allocation_failure_survives_service_and_worker_round_trips() {
        for route in 0..3 {
            let error = rspice_core::SimulationError::Allocation {
                object: "transfer buffer",
                bytes: 4096,
                source: Vec::<u8>::new().try_reserve(usize::MAX).unwrap_err(),
            };
            let message = error.to_string();
            let descriptor = error.descriptor();
            let converted = match route {
                0 => SimulationError::from(error),
                1 => SimulationError::from(ServiceRunError::from(error)),
                _ => SimulationError::from(ServiceRunError::from_core(
                    "it could not run its transient",
                    error,
                )),
            };
            let SimulationError::ResourceFailure(ref failure) = converted else {
                panic!("resource classification lost");
            };
            let ResourceFailure::Allocation { bytes, .. } = failure;
            assert_eq!(*bytes, 4096);
            assert_eq!(failure.code(), descriptor.code.as_str());
            assert_eq!(converted.to_string(), message);
            let wire = WorkerSimulationError::from(converted.clone());
            let json = serde_json::to_string(&wire).unwrap();
            let restored: WorkerSimulationError = serde_json::from_str(&json).unwrap();
            assert_eq!(SimulationError::from(restored), converted);
        }
    }

    #[test]
    fn core_abort_remains_typed() {
        assert_eq!(
            ServiceRunError::from_core(
                "it could not run its transient",
                rspice_core::SimulationError::Aborted
            ),
            ServiceRunError::Aborted
        );
        assert_eq!(
            ServiceRunError::from(rspice_core::SimulationError::Aborted),
            ServiceRunError::Aborted
        );
    }

    /// The stage stays in the account a log keeps, and the sentence a
    /// person reads is the engine's words alone. Neither carries the label
    /// of the engine's category.
    #[test]
    fn non_abort_core_error_keeps_context() {
        let error = ServiceRunError::from_core(
            "it could not run the PSS it needs",
            rspice_core::SimulationError::Circuit("invalid circuit".to_string()),
        );

        assert_eq!(
            error,
            ServiceRunError::Staged {
                account: "it could not run the PSS it needs: invalid circuit".to_owned(),
                sentence: "invalid circuit".to_owned(),
            }
        );
        let error = SimulationError::from(error);
        assert_eq!(
            error.to_string(),
            "it could not run the PSS it needs: invalid circuit"
        );
        assert_eq!(error.sentence(), "Invalid circuit.");

        let unstaged = SimulationError::from(ServiceRunError::from(
            rspice_core::SimulationError::Netlist("unterminated .subckt".to_string()),
        ));
        assert_eq!(unstaged.to_string(), "unterminated .subckt");
    }

    /// A refusal the engine wrote as whole sentences reads as those
    /// sentences; the token and the analysis and instance it names stay in
    /// the display, for a log. A terse refusal keeps them where it is read.
    #[test]
    fn a_refusal_in_sentences_is_read_without_its_token() {
        let refusal = |detail: &str| {
            SimulationError::from(rspice_core::SimulationError::UnsupportedCapability(
                Box::new(
                    rspice_core::UnsupportedCapabilityError::new(
                        "analysis.pss.driven_source_waveform",
                        detail,
                    )
                    .for_analysis_kind(rspice_core::identity::AnalysisKind::Pss)
                    .for_instance("VREF"),
                ),
            ))
        };
        let sentences =
            refusal("PSS cannot find a steady state: source 'VREF' does not repeat. Raise tstab.");
        assert_eq!(
            sentences.sentence(),
            "PSS cannot find a steady state: source 'VREF' does not repeat. Raise tstab."
        );
        assert!(
            sentences
                .to_string()
                .contains("[analysis.pss.driven_source_waveform]")
        );
        assert_eq!(
            refusal("source waveform not periodic").sentence(),
            "Unsupported capability [analysis.pss.driven_source_waveform] in pss for 'VREF': \
             source waveform not periodic."
        );
    }

    /// A remedy said after a staged failure reaches the log and the person
    /// alike; a sentence that closes itself is not closed twice.
    #[test]
    fn a_reworded_failure_rewrites_its_account_and_its_sentence() {
        let error = ServiceRunError::from_core(
            "it could not check its tone sources",
            rspice_core::SimulationError::Netlist("no tone source.".to_string()),
        )
        .reworded(|words| format!("{words} Add one."));
        let error = SimulationError::from(error);
        assert_eq!(
            error.to_string(),
            "it could not check its tone sources: no tone source. Add one."
        );
        assert_eq!(error.sentence(), "No tone source. Add one.");
        assert_eq!(
            SimulationError::from(ServiceRunError::Aborted.reworded(|_| String::new())),
            SimulationError::Aborted,
            "a cancellation is not reworded"
        );
    }

    #[test]
    fn core_resource_limit_remains_structured() {
        let core_error = rspice_core::ResourceLimitError {
            resource: rspice_core::ResourceKind::BatchRuns,
            requested: 11,
            limit: 10,
        };

        assert_eq!(
            ServiceRunError::from_core(
                "it could not run its transient",
                rspice_core::SimulationError::ResourceLimit(core_error),
            ),
            ServiceRunError::ResourceLimit(core_error)
        );
        assert_eq!(
            ServiceRunError::ResourceLimit(core_error).with_context("ignored context"),
            ServiceRunError::ResourceLimit(core_error)
        );
    }

    #[test]
    fn model_finish_reports_the_runner_limitation_across_the_worker_boundary() {
        use rspice_simulation_contract::worker_error::WorkerSimulationError;
        let finish = rspice_core::ModelFinish {
            instance: "X1".to_owned(),
            model: "startup".to_owned(),
            site: 7,
            point: rspice_core::ModelFinishPoint::Initialization,
            diagnostic_level: 1,
            task: rspice_core::ModelFinishTask::Finish,
            source: None,
            message: None,
        };
        let detail = finish.to_string();
        let translated = SimulationError::from(rspice_core::SimulationError::ModelFinished(
            Box::new(finish),
        ));
        assert!(matches!(translated, SimulationError::UnsupportedOutcome(_)));
        assert!(translated.to_string().contains(&detail));
        let wire = serde_json::to_string(&WorkerSimulationError::from(translated.clone())).unwrap();
        let decoded: WorkerSimulationError = serde_json::from_str(&wire).unwrap();
        assert_eq!(SimulationError::from(decoded), translated);
    }

    /// The classification a workbench acts on comes off the kind, not the
    /// prose, and survives the browser worker boundary.
    ///
    /// Both halves matter. Before this, a missing `.va` reached the UI as a
    /// `ParseError` and a mis-wired discrete port as a `CircuitError` purely
    /// because the engine sites had picked different untyped variants, so
    /// nothing downstream could tell "find the file" from "rewire the pin"
    /// without matching text.
    #[test]
    fn elaboration_refusals_reach_the_ui_as_their_kind_and_named_objects() {
        use rspice_simulation_contract::worker_error::WorkerSimulationError;

        let core_error = rspice_core::SimulationError::from(
            rspice_core::ElaborationError::new(
                rspice_core::ElaborationErrorKind::PortDiscipline,
                "connects discrete port 'q' to ground; a boundary net carries a logic value \
                     and ground is the voltage reference, not a net"
                    .to_owned(),
            )
            .instance("x1".to_owned())
            .module("clock_divider".to_owned()),
        );
        let rendered = core_error.to_string();
        let translated = SimulationError::from(core_error);

        let SimulationError::Elaboration {
            instance,
            module,
            kind,
            location,
            message,
        } = &translated
        else {
            panic!("an elaboration refusal must not collapse into prose: {translated}");
        };
        assert_eq!(instance.as_deref(), Some("x1"));
        assert_eq!(module.as_deref(), Some("clock_divider"));
        assert_eq!(kind, "port_discipline");
        assert_eq!(*location, None);
        assert_eq!(message, &rendered);
        assert_eq!(translated.to_string(), rendered);

        let wire = serde_json::to_string(&WorkerSimulationError::from(translated.clone())).unwrap();
        let decoded: WorkerSimulationError = serde_json::from_str(&wire).unwrap();
        assert_eq!(SimulationError::from(decoded), translated);
    }

    /// A source-side refusal carries the file the workbench should open, and
    /// is classified as a missing source rather than as a broken circuit.
    #[test]
    fn a_missing_verilog_a_source_is_classified_and_located() {
        let translated = SimulationError::from(rspice_core::SimulationError::from(
            rspice_core::ElaborationError::new(
                rspice_core::ElaborationErrorKind::MissingSource,
                "this source does not exist or is unreadable".to_owned(),
            )
            .module("counter.va".to_owned())
            .at(rspice_core::netlist::NetlistSourceLocation::in_file(
                "counter.va",
                0,
            )),
        ));
        let SimulationError::Elaboration {
            instance,
            kind,
            location,
            ..
        } = &translated
        else {
            panic!("expected a typed elaboration refusal: {translated}");
        };
        assert_eq!(*instance, None, "no instance owns a missing source");
        assert_eq!(kind, "missing_source");
        assert_eq!(location.as_deref(), Some("counter.va:0"));
    }

    #[test]
    fn behavioral_reference_error_preserves_typed_fields() {
        let core_error = rspice_core::SimulationError::BehavioralReference(Box::new(
            rspice_core::device::BehavioralReferenceError {
                card: Some(Box::new(
                    rspice_core::netlist::NetlistSourceLocation::in_memory(4),
                )),
                owner_name: "b2".to_string(),
                canonical_owner_name: "B2".to_string(),
                dependency_name: "b1".to_string(),
                canonical_dependency_name: "B1".to_string(),
                reason:
                    rspice_core::device::BehavioralReferenceReason::LeadCurrentNotSolutionVariable,
            },
        ));
        let translated = SimulationError::from(core_error);

        assert_eq!(
            translated,
            SimulationError::BehavioralReference(Box::new(UnboundReference {
                owner_name: "b2".to_string(),
                canonical_owner_name: "B2".to_string(),
                dependency_name: "b1".to_string(),
                canonical_dependency_name: "B1".to_string(),
                reason: "lead_current_not_solution_variable".to_string(),
                location: Some("line 4".to_string()),
            }))
        );
        assert_eq!(
            translated.to_string(),
            "line 4: Device instance B2: Problem with value for B1 in B2 \
             (lead_current_not_solution_variable)"
        );
    }

    /// A formula that reads something the circuit does not have is said in
    /// the reader's words, with the names as they are written.
    #[test]
    fn a_formula_that_reads_what_is_not_there_names_it() {
        for (reason, sentence) in [
            (
                "unknown_device",
                "B1 reads the current of V1, but there is no V1.",
            ),
            (
                "unknown_node",
                "B1 reads the voltage of V1, but there is no net V1.",
            ),
        ] {
            let error = SimulationError::BehavioralReference(Box::new(UnboundReference {
                owner_name: "B1".to_owned(),
                canonical_owner_name: "B1".to_owned(),
                dependency_name: "V1".to_owned(),
                canonical_dependency_name: "V1".to_owned(),
                reason: reason.to_owned(),
                location: None,
            }));
            assert_eq!(error.sentence(), sentence);
        }
    }

    #[test]
    fn an_unavailable_output_request_keeps_its_authored_spelling() {
        let core_error = rspice_core::SimulationError::requested_signal_unavailable(
            "@Mdriver[Id]",
            "DC",
            Some("v1 = 1".to_string()),
        );

        let translated = SimulationError::from(core_error);

        assert_eq!(
            translated,
            SimulationError::RequestedSignalUnavailable {
                signal: "@Mdriver[Id]".to_string(),
                analysis: "DC".to_string(),
                coordinate: Some("v1 = 1".to_string()),
            },
            "the request a person has to fix must survive translation verbatim"
        );
        assert_eq!(
            translated.to_string(),
            "Requested signal '@Mdriver[Id]' is unavailable for DC analysis at v1 = 1"
        );
    }

    #[test]
    fn a_result_that_fails_its_own_schema_reports_both_registries() {
        let core_error = rspice_core::SimulationError::result_schema_mismatch(
            "TRAN",
            None,
            "node voltages",
            vec!["V(in)".to_string(), "V(out)".to_string()],
            vec!["V(in)".to_string()],
            2,
            1,
        );

        let translated = SimulationError::from(core_error);

        let SimulationError::ResultSchemaMismatch(mismatch) = &translated else {
            panic!("expected a schema mismatch, got {translated:?}");
        };
        assert_eq!(mismatch.expected_names, ["V(in)", "V(out)"]);
        assert_eq!(mismatch.actual_names, ["V(in)"]);
        assert_eq!(
            (mismatch.expected_value_count, mismatch.actual_value_count),
            (2, 1)
        );
        assert_eq!(
            translated.to_string(),
            "Result schema mismatch for TRAN analysis in node voltages: \
             expected names [\"V(in)\", \"V(out)\"] with 2 value(s), \
             got names [\"V(in)\"] with 1 value(s)"
        );
    }
}
