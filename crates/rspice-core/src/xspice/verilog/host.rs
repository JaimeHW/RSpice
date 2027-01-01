//! Hosting a compiled digital plan on the event kernel.
//!
//! [`DigitalSignalStore`] is the memory of a running design and the canonical
//! IR's interpreter is its arithmetic. This is the part that decides *when*
//! anything runs: which process is resumed, in what order, and at what time.
//!
//! # What the kernel supplies and what this supplies
//!
//! [`EventScheduler`] owns time and ordering. Everything this host wants to
//! happen — a process starting, a process resuming after a `#delay`, a process
//! woken by a signal it waits on — is scheduled as one kernel event in
//! [`SchedulerRegion::Active`], so the order two activations run in is the
//! kernel's `(tick, region, sequence)` total order and not this module's
//! opinion, not a hash iteration, and not the order a `Vec` happened to be
//! built in.
//!
//! What the kernel deliberately does not own is IEEE 1364-2005 section 11's
//! *later* regions. A nonblocking update is not an event with a target and a
//! value the kernel could deliver; it is a write the interpreter already
//! evaluated. Timed captures are held by due tick, with one stable kernel
//! wakeup identity; when due, they join the store's region queue. The
//! stratification after the active region is [`DigitalHost::promote_region`]'s, and the kernel
//! sees one region.
//!
//! # A delta cycle is one pass of this loop
//!
//! [`DigitalHost::settle`] repeats: drain every activation the kernel has at
//! this tick, run each one, subscribe or reschedule whatever it suspended on,
//! and look again. When nothing is left it promotes the earliest non-empty
//! later region and looks again. Each repetition is marked with
//! [`EventScheduler::note_delta_cycle`]: one call per settle iteration, so the
//! count measures how deep the settling is rather than how many processes the
//! design has.
//!
//! The settling is unbounded, as IEEE 1364-2005 has it. A combinational loop —
//! `assign a = ~a;` is the smallest — is refused as
//! [`SchedulerError::Oscillation`] naming the processes that kept firing once
//! the step is proven to repeat a state (`host/repetition.rs`); any other step
//! that never settles is ended by the run's Stop or time limit.
//!
//! # Time
//!
//! One tick is the compiled plan's finest elaborated precision. Delay operands
//! already contain integer design ticks after module-local rounding. The same
//! precision maps digital events to analog breakpoints.
//!
//! # Waking a process
//!
//! Sensitivity is an index from net to waiting process, rebuilt as processes
//! suspend and resume — the same shape [`crate::circuit::xspice_dispatch`]
//! uses for the settle loop, and for the same reason: a design where one net
//! moves must not cost a pass over every process. Indices within one net's
//! list are kept ascending so that the subset a dispatch visits is always a
//! subsequence of the full pass.
//!
//! Whether a change *means* anything to a waiting process is not decided here.
//! [`any_term_is_satisfied`] is the canonical IR's, because table 5-2's edge
//! classification is a semantic rule of the standard rather than a scheduling
//! policy, and a second copy of it here could disagree with the interpreter's.

#[cfg(test)]
mod analog_sample_tests;
mod charge;
#[doc(hidden)]
pub mod checkpoint;
mod checks;
mod coupled;
mod delays;
#[cfg(test)]
mod delta_tests;
mod image;
mod oscillation;
mod paths;
mod properties;
mod repetition;
mod sdf;
mod threads;
use super::paged::Paged;
pub(crate) use coupled::DeferredHost;
use coupled::ExchangeHost;
use coupled::NoActiveParticipant;
#[doc(hidden)]
pub use coupled::{DigitalActiveExchange, DigitalActiveParticipant};
pub(crate) use oscillation::{function_writes, process_label, process_reads, process_writes};
use repetition::{REPETITION_SUSPICION, RepetitionSearch};

use rspice_veriloga::canonical_ir::digital_value::DigitalEventCount;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    sync::Arc,
};

use rspice_veriloga::canonical_ir::VectorBounds;
use rspice_veriloga::canonical_ir::cfg::DigitalDisableTarget;
use rspice_veriloga::canonical_ir::digital::DigitalSystemCallId;
use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalProcessKind, DigitalSchedulingRegion, DigitalSensitivityOrigin,
    DigitalSensitivityTerm, DigitalSignal,
};
use rspice_veriloga::canonical_ir::digital_eval::{
    DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalEvalError, DigitalEvalScratch,
    DigitalFunctionOutcome, DigitalProcessOutcome, DigitalRealDrive, DigitalResumeState,
    DigitalScalar, DigitalTaskOutcome, DigitalWaitRequest, any_real_term_is_satisfied,
    any_term_is_satisfied, apply_deferred as apply_deferred_update,
};
#[cfg(not(digital_kernels))]
use rspice_veriloga::canonical_ir::digital_eval::{
    resume_in as resume_process, start_in as start_process,
};
use rspice_veriloga::canonical_ir::digital_evaluator::DigitalEvaluatorScratch;
use rspice_veriloga::canonical_ir::digital_progress::{DigitalProgress, blocks_without_progress};
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;
use rspice_veriloga::canonical_ir::ids::{DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId};
#[cfg(digital_kernels)]
use rspice_veriloga::digital_jit::{DigitalKernelScratch, DigitalProgram};

/// `#0` resumptions of one time step after which the host asks whether a
/// thread can still let time advance, and again at every doubling.
///
/// The question has an exact answer, so this only decides when to ask: late
/// enough that a legal step stepping through `#0` waits never pays for it, and
/// early enough that a loop of nothing but `#0` waits is refused in a fraction
/// of a second.
const ZERO_DELAY_SUSPICION: u32 = 1 << 16;

use super::effects::{CallOrigin, HdlEffects, HdlEffectsConfig, MonitorTask};

use super::store::{
    DigitalSignalStore, EventCapture, ExternalBitDriverId, ReadyUpdate, SignalTransition,
    StoreError, TransitionValues, signal_name,
};
use crate::xspice::EventValue;
use crate::xspice::digital::DigitalValue;
use crate::xspice::event_scheduler::{
    EventScheduler, EventTarget, Instant, SchedulerError, SchedulerLimits, SchedulerRegion,
    TargetId, TimeResolution,
};

/// Why a digital run stopped.
///
/// Every variant is a refusal. A construct this host cannot execute is named
/// here rather than approximated, because a digital simulator that guesses
/// produces a plausible waveform and no way to tell it is wrong.
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalRunError {
    /// An enrolled event participant could not complete shared execution.
    ExternalExecution {
        /// The participant's concrete failure or a connection protocol error.
        detail: String,
    },
    /// A configured source, dependency, or expansion limit was reached.
    SourceLimit {
        limit: rspice_veriloga::preprocessor::SourceResourceLimit,
        path: Option<std::path::PathBuf>,
    },
    /// The front end could not compile the source.
    Compile {
        /// What the compiler reported.
        detail: String,
    },
    /// The module compiled, but has no digital content to run.
    NoDigitalContent {
        /// The module that was compiled.
        module: String,
    },
    /// The module has an analog block as well as digital processes.
    ///
    /// The vector-only [`super::run_digital_verilog`] call has no analog node
    /// mapping or Newton callbacks. Mixed modules execute through
    /// [`super::MixedSignalHost`]; this variant prevents accidentally using
    /// the digital-only convenience API for one.
    MixedSignalModule {
        /// The module that was compiled.
        module: String,
        /// How many analog equations it carries.
        equations: usize,
    },
    /// The event kernel refused, most often because a tick did not settle.
    Scheduler(SchedulerError),
    /// The process interpreter refused.
    Evaluation {
        /// Which process was running.
        process: String,
        /// What the interpreter reported.
        error: DigitalEvalError,
    },
    /// A stimulus tried to drive a net the design itself drives.
    StimulusOnDrivenNet {
        /// The net.
        name: String,
        /// How many drivers the design has on it.
        drivers: usize,
    },
    /// A stimulus offered a value at a width the design did not declare.
    StimulusWidth {
        /// The port.
        name: String,
        /// Width the design declares.
        declared: u32,
        /// Width the stimulus offered.
        offered: u32,
    },
    /// A stimulus offered a value in the wrong domain for the port.
    ///
    /// Verilog-AMS LRM 2.4 section 3.7 makes a `wreal` carry a real and a
    /// `wire` carry bits, and converts between them only through the explicit
    /// `$realtobits`/`$bitstoreal`. A harness that offers the wrong one is
    /// refused rather than converted for, so a stimulus that has drifted away
    /// from the design says so instead of running.
    StimulusValueDomain {
        /// The port.
        name: String,
        /// Whether the *design* declares the port real.
        port_is_real: bool,
    },
    /// A vector column that is not a real number, for a real-valued port.
    RealSpelling {
        /// The port the column drives.
        port: String,
        /// What the column said.
        spelling: String,
    },
    /// A vector column that is not a four-state spelling.
    VectorSpelling {
        /// The port the column drives.
        port: String,
        /// What the column said.
        spelling: String,
    },
    /// A vector column of the wrong width for its port.
    VectorWidth {
        /// The port the column drives.
        port: String,
        /// Width the stimulus declares for the port.
        declared: u32,
        /// Width the column spells.
        offered: u32,
    },
    /// A `#delay` whose operand evaluated negative. There is no time before
    /// the suspension to resume at, and clamping it to zero would silently
    /// turn a bug into a delta cycle.
    NegativeDelay {
        /// Which process asked.
        process: String,
        /// The delay it asked for, in design ticks.
        delay: i64,
    },
    /// A process finished when its own graph says it cannot.
    ///
    /// IEEE 1364-2005 section 9.9.2 spells an `always` process's restart as a
    /// back edge, so its function has no `Return` to reach. Reaching one means
    /// the lowering and this host disagree about the graph.
    UnexpectedCompletion {
        /// Which process.
        process: String,
    },
    /// A thread can only ever wait on `#0` from where it stands, on every
    /// path. IEEE 1364-2005 section 9.7.7 resumes a `#0` in the same time
    /// step, so the step never ends and simulation time never advances.
    ZeroDelayForever {
        /// Which process.
        process: String,
        /// The tick it holds open.
        tick: u64,
        /// The step's `#0` resumptions when the loop was found.
        resumptions: u32,
    },
    /// The design names no signal by this name.
    UnknownSignal {
        /// The name that was asked for.
        name: String,
    },
    /// The run needed more ticks than 64-bit simulation time has.
    TickOverflow,
    /// A delay that ends past the last tick of 64-bit simulation time.
    ///
    /// Verilog keeps simulation time as a 64-bit count of the design's
    /// precision (IEEE 1364-2005 section 17.7.1), so a delay whose end does
    /// not fit has no time to fire at: wrapping would fire it in the past, as
    /// Icarus Verilog does, and saturating would fire it at a time it did not
    /// ask for.
    DelayPastTimeRange {
        /// What asked for the delay: a process, or the drive of a net.
        what: String,
        /// The tick it asked at.
        tick: u64,
        /// The delay, in design ticks.
        delay: u64,
    },
    /// The logical event-order counter cannot represent another operation.
    EventSequenceOverflow,
    /// A stimulus names a different module than the design was compiled for.
    ///
    /// Only reachable through [`super::CompiledDigitalDesign::run`], because
    /// [`super::run_digital_verilog`] compiles the module its own stimulus
    /// names. A compiled design outlives the stimulus that produced it, so the
    /// two can drift apart; running one against the other would produce a trace
    /// of the wrong design, and every port name the stimulus uses might well
    /// resolve in it.
    StimulusModule {
        /// The module the design was compiled from.
        compiled: String,
        /// The module the stimulus asked for.
        requested: String,
    },
    /// A well-formed request this build deliberately refuses, such as a
    /// testbench option this build does not implement. Typed, with a token.
    Unsupported(Box<crate::UnsupportedCapabilityError>),
}

/// A process or observer evaluation failure, as the host reports it.
fn evaluation_error(process: String, error: DigitalEvalError) -> DigitalRunError {
    DigitalRunError::Evaluation { process, error }
}

impl fmt::Display for DigitalRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(refusal) => refusal.fmt(f),
            Self::ExternalExecution { detail } => {
                write!(f, "shared digital execution failed: {detail}")
            }
            Self::SourceLimit { limit, .. } => write!(f, "{limit}"),
            Self::Compile { detail } => write!(f, "the digital source did not compile: {detail}"),
            Self::NoDigitalContent { module } => write!(
                f,
                "module `{module}` declares no digital nets, processes or drivers"
            ),
            Self::MixedSignalModule { module, equations } => write!(
                f,
                "module `{module}` has {equations} analog equation(s) as well as digital \
                 processes; run it through MixedSignalHost so its equations are stamped during \
                 transient Newton evaluation"
            ),
            Self::Scheduler(error) => write!(f, "{error}"),
            Self::Evaluation { process, error } => {
                write!(f, "process {process} could not run: {error}")
            }
            Self::StimulusOnDrivenNet { name, drivers } => write!(
                f,
                "`{name}` is driven by {drivers} driver(s) inside the design, so a stimulus \
                 cannot drive it too"
            ),
            Self::StimulusWidth {
                name,
                declared,
                offered,
            } => write!(
                f,
                "`{name}` is declared {declared} bit(s) wide but the stimulus offered \
                 {offered} bit(s)"
            ),
            Self::StimulusValueDomain { name, port_is_real } => {
                if *port_is_real {
                    write!(
                        f,
                        "`{name}` is a real-valued (`wreal`) port and the stimulus offered a \
                         four-state value; Verilog-AMS LRM 2.4 section 3.7 makes it carry a real"
                    )
                } else {
                    write!(
                        f,
                        "`{name}` is a four-state port and the stimulus offered a real value"
                    )
                }
            }
            Self::RealSpelling { port, spelling } => write!(
                f,
                "the column driving `{port}` reads `{spelling}`, which is not a real number"
            ),
            Self::VectorSpelling { port, spelling } => write!(
                f,
                "the column driving `{port}` reads `{spelling}`, which is not a four-state \
                 spelling of 0, 1, x and z"
            ),
            Self::VectorWidth {
                port,
                declared,
                offered,
            } => write!(
                f,
                "the column driving `{port}` spells {offered} bit(s) for a {declared}-bit port"
            ),
            Self::NegativeDelay { process, delay } => write!(
                f,
                "process {process} asked to resume {delay} design ticks after it suspended, \
                 which is before it suspended"
            ),
            Self::UnexpectedCompletion { process } => write!(
                f,
                "process {process} returned, but IEEE 1364-2005 section 9.9.2 makes it restart; \
                 its lowered graph should carry a back edge rather than a return"
            ),
            Self::ZeroDelayForever {
                process,
                tick,
                resumptions,
            } => write!(
                f,
                "process {process} is in a loop whose only timing control on any path is `#0`, \
                 which resumes in the same time step (IEEE 1364-2005 section 9.7.7), so \
                 simulation time can never advance past tick {tick} ({resumptions} zero-delay \
                 resumptions at that tick)"
            ),
            Self::UnknownSignal { name } => {
                write!(f, "the compiled design declares no signal named `{name}`")
            }
            Self::EventSequenceOverflow => write!(f, "digital event ordering sequence exhausted"),
            Self::TickOverflow => write!(f, "the run reached a time past 64-bit simulation time"),
            Self::DelayPastTimeRange { what, tick, delay } => write!(
                f,
                "{what} asked at tick {tick} for a delay of {delay} ticks, which ends past tick \
                 {}, the last of 64-bit simulation time",
                u64::MAX
            ),
            Self::StimulusModule {
                compiled,
                requested,
            } => write!(
                f,
                "the design was compiled from module `{compiled}` and the stimulus asks for \
                 `{requested}`; compile the module the stimulus names rather than running it \
                 against another"
            ),
        }
    }
}

impl std::error::Error for DigitalRunError {}

impl From<SchedulerError> for DigitalRunError {
    fn from(error: SchedulerError) -> Self {
        Self::Scheduler(error)
    }
}

impl From<StoreError> for DigitalRunError {
    fn from(error: StoreError) -> Self {
        // Flattened rather than nested so the public error carries no
        // crate-private type, and so a caller reading a refusal sees one
        // vocabulary rather than two.
        match error {
            StoreError::LinkedNetRequiresDriver { name } => Self::Compile {
                detail: format!(
                    "external drive of linked event net {name} requires a declared driver identity"
                ),
            },
            StoreError::UndeclaredSignal(signal) => Self::UnknownSignal {
                name: format!("signal#{}", usize::from(signal)),
            },
            StoreError::ExternallyDrivenNetHasDrivers { name, drivers, .. } => {
                Self::StimulusOnDrivenNet { name, drivers }
            }
            StoreError::WidthMismatch {
                name,
                declared,
                offered,
                ..
            } => Self::StimulusWidth {
                name,
                declared,
                offered,
            },
            StoreError::RealPortDrivenWithBits { name, .. } => Self::StimulusValueDomain {
                name,
                port_is_real: true,
            },
            StoreError::FourStatePortDrivenWithAReal { name, .. } => Self::StimulusValueDomain {
                name,
                port_is_real: false,
            },
        }
    }
}

/// Where a process is, between runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcessStatus {
    /// An activation is queued in the kernel, at this tick or a later one.
    Queued,
    /// Dormant until normal simulation termination, with no queued event.
    AwaitingFinal,
    /// Suspended on an event control, subscribed to every signal its terms
    /// name.
    AwaitingEvent(Vec<DigitalSensitivityTerm>),
    AwaitingExpression(u64),
    /// Paused within an expression until the circuit evaluates its producer.
    AwaitingAnalog(DigitalAnalogProbeId),
    /// Waiting in the inactive region for the active region to drain (`#0`).
    Inactive,
    /// At a `join`, waiting for its forked children to end (IEEE 1364-2005
    /// section 9.8.2).
    AwaitingJoin,
    /// Reached `Return`. An `initial` process ends here and never runs again.
    Finished,
}

/// One thread's schedule state: a process's own thread, or a child a `fork`
/// started. Process threads occupy the first slots, in
/// process order; children take the lowest free slot after them.
#[derive(Debug, Clone)]
struct ProcessSlot {
    /// The plan process whose code the thread runs.
    process: usize,
    /// The thread that forked this one; `None` for a process's own thread.
    parent: Option<usize>,
    /// Children still running that this thread waits for at its join.
    children: u32,
    status: ProcessStatus,
    /// How to enter the process next time. `None` enters at the entry block,
    /// which is what a process that has never run does.
    resume: Option<DigitalResumeState>,
    /// The store sequence at which this wait was armed. Procedural waits
    /// exclude preceding writes, including the process's own blocking writes.
    /// Continuous drivers remain sensitive to their own resolved net changes.
    wait_after_sequence: u64,
    remaining_events: DigitalEventCount,
    /// Membership in the pending analog Active wave. Cleared on drain,
    /// before a process can rearm, and always false at checkpoint boundaries.
    analog_queued: bool,
}

#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
struct SingleWakes {
    /// Sensitivity candidates inspected by either dispatch path, even on a missed edge.
    inspected: u64,
    dispatched: u64,
    #[cfg(digital_kernels)]
    copies: u64,
}

impl ProcessSlot {
    /// A process's own thread, queued to start at its entry block.
    fn start(process: usize) -> Self {
        Self {
            process,
            parent: None,
            children: 0,
            status: ProcessStatus::Queued,
            resume: None,
            wait_after_sequence: 0,
            remaining_events: DigitalEventCount::one(),
            analog_queued: false,
        }
    }
}

/// Name the tick an oscillating instant sits on, for the sentence the
/// diagnostic renders.
///
/// The kernel declares no grid, so it reports the instant and leaves the tick
/// unnamed; the host is what knows the design's precision. An instant with no
/// tick on that grid keeps `None`, and the sentence then names its seconds.
fn name_oscillating_tick(resolution: TimeResolution, error: SchedulerError) -> SchedulerError {
    match error {
        SchedulerError::Oscillation(mut diagnostic) => {
            diagnostic.tick = diagnostic.at.tick(resolution).ok();
            SchedulerError::Oscillation(diagnostic)
        }
        other => other,
    }
}

/// A compiled digital plan, running.
///
/// `Clone` is written out in `image.rs`, so a trial image can be refilled.
#[doc(hidden)]
pub struct DigitalHost {
    /// Failed settlement cannot become an accepted restart boundary.
    checkpoint_failed: bool,
    plan: Arc<CanonicalDigitalPlan>,
    store: DigitalSignalStore,
    scheduler: EventScheduler,
    /// The design's declared precision: the grid this host's ticks are on.
    ///
    /// It lives here rather than in the kernel because the kernel is keyed on
    /// an exact [`Instant`] and declares no grid at all. This host is the seam
    /// between the two — a tick goes in as [`Instant::from_tick`] and comes
    /// back as [`Instant::tick`] — and the round trip is exact, so every
    /// tick this host puts in is the tick it gets out.
    resolution: TimeResolution,
    /// One stable wakeup identity, with captured payloads owned by their due tick.
    /// No process slot or driver identity is allocated per delayed assignment.
    nba_target: TargetId,
    /// Pending `trireg` charge decays under their own stable wakeup;
    /// `None` for a design without a `trireg` that decays.
    charge: Option<charge::ChargeTimers>,
    /// Pending updates of delayed drivers and nets under their own stable
    /// wakeup; `None` for a design with no delay on either.
    pending: Option<delays::PendingDrives>,
    /// The timing checks (IEEE 1364-2005 section 15); `None` for a design
    /// with none, or a run that leaves them out.
    checks: Option<checks::TimingChecks>,
    properties: Option<Box<properties::Properties>>,
    /// Absent until a successful `$sdf_annotate`. Forks share the overlays.
    annotations: Option<Arc<sdf::State>>,
    /// The wakeup at the earliest deadline of the timer-based `$timeskew`
    /// and `$fullskew` checks; `None` for a design with none.
    check_timer: Option<TargetId>,
    /// What the run leaves out of the design's `specify` blocks.
    drops: delays::Drops,
    external_targets: Vec<TargetId>,
    external_real_targets: Vec<TargetId>,
    elaboration_closed: bool,
    delayed_updates: BTreeMap<u64, Vec<ReadyUpdate>>,
    event_updates: BTreeMap<u64, EventCapture>,
    expression_updates: BTreeMap<u64, DigitalDeferredUpdate>,
    expression_processes: BTreeMap<u64, usize>,
    event_waiters: Paged<BTreeSet<u64>>,
    event_candidates: Vec<u64>,
    slots: Paged<ProcessSlot>,
    /// Child slots whose thread has ended, reused lowest first so that slot
    /// numbers, and with them same-tick order, are deterministic.
    free_threads: BTreeSet<usize>,
    /// What the thread just run disabled, for [`Self::run_process`] to carry
    /// out before running it on.
    disabling: Option<DigitalDisableTarget>,
    /// Threads a `disable` unwound or ended after their activation was
    /// drained into the batch being run: that activation is stale, and the
    /// batch skips it. Empty outside a batch, so never in a checkpoint.
    withdrawn: BTreeSet<usize>,
    /// Net to waiting-process index, ascending within each net.
    waiters: Paged<Vec<usize>>,
    /// Processes deferred to the inactive region, in the order they deferred.
    inactive: Vec<usize>,
    /// Read barriers in encounter order, serviced before later HDL regions.
    analog_waiters: Vec<usize>,
    /// Ready activations caused by an analog event. Its reported tick may be
    /// ahead of physical analog time; unrelated timers at that tick stay queued.
    analog_ready: Option<Vec<TargetId>>,
    /// Physical time for causal analog activations whose reporting tick differs.
    ///
    /// This is what a process woken by the publication reads as `$abstime`, so
    /// it is the instant the *event* happened — the interpolated threshold
    /// crossing for an A/D transition, not the endpoint of the analog step
    /// that discovered it.
    analog_activation_seconds: Option<f64>,
    /// The analog candidate instant the continuous half is being evaluated at,
    /// which is what an external Active participant is handed.
    ///
    /// Separate from [`Self::analog_activation_seconds`] because the two are
    /// different quantities whenever an event is interior to an analog step: a
    /// crossing has an exact sub-step instant, while the analog solution — and
    /// so an XSPICE wave assembled against it — exists only at the candidate
    /// endpoint, and cannot be rewound inside one step. They are equal for
    /// every publication dated at the endpoint itself.
    analog_exchange_seconds: Option<f64>,
    /// The kernel's id for each process's driver, interned once at
    /// construction. The [`EventTarget`] behind it — the strings an
    /// oscillation diagnostic prints — stays in the kernel, and an activation
    /// never touches it.
    targets: Vec<TargetId>,
    /// The process each interned driver belongs to, which is what a drained
    /// activation names.
    process_of_target: Vec<usize>,
    /// The drivers one drain of the kernel reported, reused across delta
    /// cycles so that settling a tick does not allocate per pass.
    fired: Vec<TargetId>,
    /// The transitions one dispatch round consumed, reused for the reason
    /// `fired` is: a drain that handed back a fresh `Vec` allocated one per
    /// round, and a round happens whenever anything moves.
    drained: Vec<SignalTransition>,
    /// The interpreter's working set — its value table, its edge arguments,
    /// its concatenation operands, and the two lists a suspension hands out.
    ///
    /// Owned by the host rather than by an activation, because an activation
    /// is where the cost was: a five-instruction process that runs a million
    /// times asked the allocator for the same five buffers a million times.
    /// Nothing of one activation reaches the next through it — the interpreter
    /// clears the value table at every entry, which is the execution
    /// contract's "a `Wait` resumes as a `Jump`".
    scratch: DigitalEvalScratch,
    /// The plan's processes, tasks and functions compiled to machine code —
    /// what every activation runs — or why they could not be, which
    /// [`Self::prepare_start`] refuses with before anything runs.
    #[cfg(digital_kernels)]
    program: Result<Arc<DigitalProgram>, String>,
    /// The compiled path's working set: storage, as [`Self::scratch`] is.
    #[cfg(digital_kernels)]
    kernels: DigitalKernelScratch,
    /// The monitor region's working set: storage, as [`Self::scratch`] is.
    monitor_scratch: DigitalEvaluatorScratch,
    /// System-task output, randomness, the monitor region and the finish
    /// request. Part of the host so a rejected trial's clone restore takes
    /// all of it back with everything else.
    effects: HdlEffects,
    /// Start processes, and wake a change's waiters, in reverse declaration
    /// order: the racy-test classifier's schedule.
    reverse_active: bool,
    /// Disable the fast paths with None and count their wakes otherwise.
    #[cfg(test)]
    single_wakes: Option<SingleWakes>,
    /// Start time zero in Icarus Verilog's three steps; see
    /// [`Self::prepare_start`]. Set for a discrete testbench.
    staged_start: bool,
    /// The processes waiting for the continuous assignments to settle before
    /// they start; see [`Self::prepare_start`]. Empty outside the first
    /// settle.
    deferred_start: Vec<usize>,
    /// Hold the monitor region until time leaves its tick; see
    /// [`Self::hold_monitor_region`].
    holds_monitor_region: bool,
}

/// The interpreter's view of a running host: the signal store, plus the
/// effects a system call reaches. Every store method is the store's own.
struct HostEnvironment<'a> {
    properties: Option<&'a properties::Properties>,
    timing: sdf::Runtime<'a>,
    store: &'a mut DigitalSignalStore,
    effects: &'a mut HdlEffects,
    plan: &'a CanonicalDigitalPlan,
    origin: CallOrigin,
    /// Only branches of a fork in an automatic activation have a shared
    /// bottom frame. Its owner remains suspended at the join.
    fork_frame: Option<(usize, &'a mut DigitalResumeState)>,
}

fn warn_real_contention(
    plan: &CanonicalDigitalPlan,
    store: &DigitalSignalStore,
    effects: &mut HdlEffects,
    signal: DigitalSignalId,
) {
    let name = &plan.signals[usize::from(signal)].name;
    effects.warn_unsited(
        store.read_clock(),
        &format!("wreal4state '{name}' has multiple non-Z drivers"),
    );
}

impl DigitalEnvironment for HostEnvironment<'_> {
    fn stage_static_initializers(&self) -> bool {
        true
    }

    fn write_fork_slot(
        &mut self,
        slot: u32,
        value: &rspice_veriloga::canonical_ir::digital_eval::DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        if let Some((owner, frame)) = &mut self.fork_frame {
            frame.write_fork_slot(slot, value)?;
            self.store.observe_fork_slot(*owner, slot, value)?;
        }
        Ok(())
    }
    fn read_clock(&self) -> Option<rspice_veriloga::canonical_ir::DigitalClock> {
        self.store.read_clock()
    }
    fn clocking_triggered(&self, signal: DigitalSignalId) -> bool {
        let Some(clock) = self.store.read_clock() else {
            return false;
        };
        self.properties
            .is_some_and(|p| p.clocking_triggered(signal, clock))
    }
    fn driver_query(
        &self,
        port: DigitalSignalId,
        query: rspice_veriloga::canonical_ir::DigitalDriverQuery,
        index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        self.store.driver_query(port, query, index)
    }
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        self.store.read_signal(signal)
    }
    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        self.store.write_signal(signal, value);
    }
    fn defer_update(&mut self, update: DigitalDeferredUpdate) {
        self.store.defer_update(update);
    }
    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64) {
        self.store.write_real_signal(signal, value);
    }
    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        self.store.read_real_signal(signal)
    }
    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_potential(probe)
    }
    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_flow(probe)
    }
    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_variable(probe)
    }
    fn drive_real_signal(&mut self, drive: DigitalRealDrive) {
        let signal = drive.driver.signal;
        if self.store.drive_real_and_check(drive) {
            warn_real_contention(self.plan, self.store, self.effects, signal);
        }
    }
    fn drive_signal(&mut self, drive: DigitalDrive) {
        self.store.drive_signal(drive);
    }
    fn system_task(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        let clock = self.store.read_clock();
        if let Some(call) = self.plan.system_calls.get(site.index())
            && call.kind
                == rspice_veriloga::canonical_ir::digital::DigitalSystemCallKind::SdfAnnotate
        {
            self.timing
                .annotate(self.plan, self.effects, call, args, clock)
                .map_err(|detail| DigitalEvalError::SystemCallFailed { site, detail })?;
            return Ok(DigitalTaskOutcome::CONTINUE);
        }
        let outcome =
            self.effects
                .system_task(self.plan, site, args, clock, self.origin, self.store);
        if self.effects.observes_changes() {
            self.store.queue_every_change();
        }
        outcome
    }
    fn system_function(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        let clock = self.store.read_clock();
        let process: Option<DigitalProcessId> = match self.origin {
            CallOrigin::Process(process, _) => Some(process),
            CallOrigin::Observer => None,
        };
        let outcome = self
            .effects
            .system_function(self.plan, site, args, process, clock, self.store);
        if self.effects.observes_changes() {
            self.store.queue_every_change();
        }
        outcome
    }
    fn procedural_override(
        &mut self,
        site: rspice_veriloga::canonical_ir::digital::DigitalOverrideId,
    ) -> Result<(), DigitalEvalError> {
        self.store.apply_override(site)
    }
}

impl DigitalHost {
    /// Build a host for one plan at one time resolution.
    ///
    /// Nothing runs yet: [`Self::start`] is what places every process's first
    /// activation at tick zero.
    pub(crate) fn new(
        plan: &CanonicalDigitalPlan,
        resolution: TimeResolution,
        limits: SchedulerLimits,
    ) -> Self {
        Self::from_plan(Arc::new(plan.clone()), resolution, limits)
    }

    /// Build a host over a plan that is already shared.
    ///
    /// The seam a compile-once caller needs. [`Self::new`] deep-copies the plan
    /// so that a caller holding a borrow does not have to give it up; a caller
    /// that compiled once and runs many times has nothing to copy, because the
    /// plan is immutable for the whole of a host's life — every field this
    /// builds is per-run state, and the `Arc` is only ever read through.
    ///
    /// So two hosts over one plan share the compiled design and share no
    /// running state, which is exactly the property
    /// [`super::CompiledDigitalDesign::run`] rests on.
    #[doc(hidden)]
    pub fn from_plan(
        plan: Arc<CanonicalDigitalPlan>,
        resolution: TimeResolution,
        limits: SchedulerLimits,
    ) -> Self {
        let mut scheduler = EventScheduler::new(limits);
        // Interned in process order, once, so that queueing an activation is
        // an index rather than two `String` allocations and a string-keyed map
        // probe. The reverse map is what a drained driver is turned back into
        // a process by; it is built rather than assumed so that the identity
        // survives a kernel that interns anything else first.
        let mut targets = Vec::with_capacity(plan.processes.len());
        let mut process_of_target = vec![0usize; plan.processes.len()];
        for (index, process) in plan.processes.iter().enumerate() {
            let id = scheduler.intern_target(EventTarget {
                node_id: index,
                port_name: driven_signal_name(&plan, index),
                driver_index: 0,
                instance: format!("{}#{}", process.kind.keyword(), usize::from(process.id)),
            });
            process_of_target[usize::from(id)] = index;
            targets.push(id);
        }
        let nba_target = scheduler.intern_target(EventTarget {
            node_id: usize::MAX,
            port_name: "nonblocking updates".to_string(),
            driver_index: 0,
            instance: "NBA".to_string(),
        });
        let charge = charge::ChargeTimers::for_plan(&plan, &mut scheduler);
        let pending = delays::PendingDrives::for_plan(&plan, &mut scheduler);
        let checks = checks::TimingChecks::for_plan(&plan);
        let check_timer = checks::TimingChecks::timer_for_plan(&plan, &mut scheduler);
        let mut host = Self {
            checkpoint_failed: false,
            nba_target,
            charge,
            pending,
            checks,
            properties: None,
            annotations: None,
            check_timer,
            drops: delays::Drops::default(),
            external_targets: Vec::new(),
            external_real_targets: Vec::new(),
            elaboration_closed: false,
            delayed_updates: BTreeMap::new(),
            event_updates: BTreeMap::new(),
            expression_updates: BTreeMap::new(),
            expression_processes: BTreeMap::new(),
            event_waiters: vec![BTreeSet::new(); plan.signals.len()].into(),
            event_candidates: Vec::new(),
            store: DigitalSignalStore::from_plan(Arc::clone(&plan)),
            scheduler,
            resolution,
            slots: (0..plan.processes.len()).map(ProcessSlot::start).collect(),
            free_threads: BTreeSet::new(),
            disabling: None,
            withdrawn: BTreeSet::new(),
            waiters: vec![Vec::new(); plan.signals.len()].into(),
            inactive: Vec::new(),
            analog_ready: None,
            analog_waiters: Vec::new(),
            analog_activation_seconds: None,
            analog_exchange_seconds: None,
            targets,
            process_of_target,
            fired: Vec::new(),
            drained: Vec::new(),
            scratch: DigitalEvalScratch::new(),
            #[cfg(digital_kernels)]
            program: rspice_veriloga::digital_jit::compile(&plan).map_err(|error| {
                format!("its processes could not be compiled to machine code: {error}")
            }),
            #[cfg(digital_kernels)]
            kernels: DigitalKernelScratch::new(),
            monitor_scratch: DigitalEvaluatorScratch::default(),
            effects: HdlEffects::new(&plan),
            reverse_active: false,
            #[cfg(test)]
            single_wakes: Some(SingleWakes::default()),
            staged_start: false,
            deferred_start: Vec::new(),
            holds_monitor_region: false,
            plan,
        };
        host.properties = properties::Properties::for_plan(&host.plan);
        if let Some(properties) = &host.properties {
            properties.watch(&mut host.store)
        }
        host.sync_change_observers();
        host
    }

    /// Have the store queue every change once anything reads the changes of
    /// any signal: a monitor, a dump or a traced variable, a module path or
    /// a timing check. Asked wherever one can appear outside a system call;
    /// a system call asks the same of its effects itself.
    ///
    /// A design that can start a monitor or a dump queues every change from
    /// the start: one started partway through an activation reads that
    /// activation's earlier changes too.
    fn sync_change_observers(&mut self) {
        use rspice_veriloga::canonical_ir::digital::DigitalSystemCallKind as Kind;
        let paths = self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.paths.is_some());
        let monitors_or_dumps = !self.plan.observers.is_empty()
            || self
                .plan
                .system_calls
                .iter()
                .any(|call| matches!(call.kind, Kind::Dumpvars | Kind::Dumpon | Kind::Dumpall));
        if paths || monitors_or_dumps || self.checks.is_some() || self.effects.observes_changes() {
            self.store.queue_every_change();
        }
    }

    /// Print `$strobe` and `$monitor` once per tick, when time leaves it,
    /// rather than at the end of every settle.
    ///
    /// A mixed run settles one tick more than once: the operating point
    /// settles time zero again after the `initial` blocks have, and several
    /// analog points can share a tick. IEEE 1364-2005 sections 17.1.2 and
    /// 17.1.3 print at the end of the time step, which is the last of those
    /// settles, so the region waits for the next tick, the accepted
    /// operating point, the run's end or the design's `$finish`.
    pub(crate) fn hold_monitor_region(&mut self) {
        self.holds_monitor_region = true;
    }

    /// Start time zero in Icarus Verilog's three steps (see
    /// [`Self::prepare_start`]) rather than every process in the first delta.
    /// A staged start also gives a driven net an unknown value until its
    /// first driver runs ([`DigitalSignalStore::start_driven_nets_unknown`]).
    pub(crate) fn set_staged_start(&mut self, staged: bool) {
        self.staged_start = staged;
        if staged {
            self.store.start_driven_nets_unknown();
        }
    }

    /// Select the reverse same-tick start order.
    pub(crate) fn set_reverse_active(&mut self, reverse: bool) {
        self.reverse_active = reverse;
    }

    /// Install the run's HDL options (plusargs, `hdlseed`) before the design
    /// starts. A fresh copy of this host keeps them.
    pub(crate) fn configure_effects(&mut self, config: HdlEffectsConfig) {
        self.effects.configure(config);
    }

    pub(super) fn capture_vcd(&mut self) -> Result<(), DigitalRunError> {
        self.effects
            .capture_vcd(&self.plan)
            .map_err(|detail| DigitalRunError::Compile { detail })?;
        // The dump starts watching once time zero has settled, and reads every
        // change from then on.
        self.store.queue_every_change();
        Ok(())
    }

    /// The run's file options, which the analog instances beside the
    /// design share.
    pub(crate) fn hdl_file_options(&self) -> &super::effects::files::HdlFileOptions {
        self.effects.file_options()
    }

    /// Take the output records the design produced since the last release.
    pub(crate) fn drain_hdl_output(&mut self) -> Vec<super::effects::HdlOutputRecord> {
        self.effects.drain_journal()
    }

    pub(crate) fn has_hdl_output(&self) -> bool {
        self.effects.has_journal()
    }

    /// IEEE 1800-2017 section 9.2.3. Run in stable linked order, without
    /// dispatching any events generated by these zero-time activations.
    pub(crate) fn run_final_processes(
        &mut self,
        tick: u64,
        seconds: f64,
    ) -> Result<(), DigitalRunError> {
        if self
            .hdl_finish()
            .is_some_and(|f| f.kind != super::effects::HdlFinishKind::Finish)
            || !self.finals_pending()
        {
            return Ok(());
        }
        // A $finish issued by a final block terminates the sequence even
        // if a previous $finish was what started finalization.
        let original_finish = self.effects.finish.take();
        let saved_seconds = self.analog_activation_seconds.replace(seconds);
        let mut result = Ok(());
        for index in 0..self.plan.processes.len() {
            if self.slots[index].status != ProcessStatus::AwaitingFinal {
                continue;
            }
            if result.is_err() || self.hdl_finish().is_some() {
                self.slots[index].status = ProcessStatus::Finished;
                continue;
            }
            result = self.run_process(index, tick);
            if result.is_ok() && self.slots[index].status != ProcessStatus::Finished {
                result = Err(DigitalRunError::Compile {
                    detail: format!(
                        "`final` procedure {} attempted to suspend",
                        self.describe(index)
                    ),
                });
            }
        }
        self.analog_activation_seconds = saved_seconds;
        if self.effects.finish.is_none() {
            self.effects.finish = original_finish;
        }
        self.effects.publish_violations(
            &self.plan,
            Some(rspice_veriloga::canonical_ir::DigitalClock {
                tick,
                absolute_seconds: seconds,
            }),
        );
        result
    }

    pub(super) fn finals_pending(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.status == ProcessStatus::AwaitingFinal)
    }

    /// Finalize outputs once the last time point has been accepted.
    pub(crate) fn end_hdl_run(&mut self, tick: u64, seconds: f64) {
        let clock = rspice_veriloga::canonical_ir::DigitalClock {
            tick,
            absolute_seconds: seconds,
        };
        if let Some(properties) = &mut self.properties {
            properties.finish(&self.plan, &mut self.effects, clock);
        }
        self.effects.report_coverage(&self.plan, Some(clock));
        self.effects.dump_run_end(&self.plan, Some(clock));
    }

    /// Whether [`Self::end_hdl_run`] has any work to do.
    pub(crate) fn needs_hdl_run_end(&self) -> bool {
        self.properties.is_some()
            || self.effects.coverage_pending()
            || self.effects.dump_open_at_run_end()
            || self.finals_pending()
    }

    /// Checkpointed segments close their own dump but leave final blocks
    /// and coverage reports for the terminal segment.
    pub(crate) fn close_segment_dump(&mut self, tick: u64, seconds: f64) {
        self.effects.dump_run_end(
            &self.plan,
            Some(rspice_veriloga::canonical_ir::DigitalClock {
                tick,
                absolute_seconds: seconds,
            }),
        );
    }

    /// Whether a monitor region waits for time to leave its tick; see
    /// [`Self::hold_monitor_region`].
    pub(crate) fn monitor_region_held(&self) -> bool {
        self.effects.monitor_region_pending()
    }

    /// Print a held monitor region at the tick it belongs to: the accepted
    /// operating point, or the run's end, closes that tick.
    pub(crate) fn release_monitor_region(&mut self) -> Result<(), DigitalRunError> {
        if self.effects.monitor_region_pending() {
            self.run_monitor_region()?;
        }
        Ok(())
    }

    /// Time is moving to `tick`: a monitor region held at the tick it leaves
    /// prints first, at that tick's clock and before anything at `tick`
    /// writes a signal it reads.
    fn leave_held_tick(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        if self.holds_monitor_region
            && self.effects.monitor_region_pending()
            && self
                .store
                .read_clock()
                .is_some_and(|clock| clock.tick != tick)
        {
            self.run_monitor_region()?;
        }
        Ok(())
    }

    /// The `$finish`, `$stop` or `$fatal` the design executed, if any.
    pub(crate) fn hdl_finish(&self) -> Option<&super::effects::HdlFinishRequest> {
        self.effects.finish()
    }

    /// How many writes from outside the design the store has taken; see
    /// `DigitalSignalStore::external_writes`.
    pub(crate) fn external_writes(&self) -> u64 {
        self.store.external_writes()
    }

    /// Whether a net an event participant observes has changed since the
    /// participant last took the changes.
    pub(crate) fn has_external_changes(&self) -> bool {
        self.store.has_external_changes()
    }

    /// Forget the changes no participant took. For a copy of the host that no
    /// participant will ever read, run ahead of the analog clock.
    pub(crate) fn discard_external_changes(&mut self) {
        if self.store.has_external_changes() {
            self.store.take_external_changes();
        }
    }

    /// Severity-task counts over the run.
    pub(crate) fn hdl_severities(&self) -> super::effects::SeverityCounts {
        self.effects.severities()
    }

    pub(super) fn property_reports(&self) -> Vec<super::HdlPropertyReport> {
        let mut reports = self
            .properties
            .as_ref()
            .map_or_else(Vec::new, |properties| properties.reports(&self.plan));
        self.effects
            .append_immediate_reports(&self.plan, &mut reports);
        reports
    }

    /// Whether time may advance past `tick`: not once the design has
    /// finished at an earlier tick (IEEE 1364-2005 section 17.4.1). The tick
    /// it finished at still completes every region.
    fn finished_before(&self, tick: u64) -> bool {
        self.effects
            .finish()
            .is_some_and(|finish| tick > finish.tick)
    }

    pub(crate) fn scheduler_limits(&self) -> SchedulerLimits {
        self.scheduler.limits()
    }

    /// The instant one of this host's ticks names, exactly, for every 64-bit
    /// tick.
    ///
    /// Every tick reaching the kernel goes through here, and every instant
    /// coming back out goes through [`Self::tick_of`]. The pair is the whole
    /// seam between the design's declared grid and the kernel's exact key.
    fn instant_of(&self, tick: u64) -> Instant {
        Instant::from_tick(tick, self.resolution)
    }

    /// The tick an instant this host scheduled is on.
    ///
    /// Exact rather than approximate: `tick(from_tick(T)) == T` for every
    /// 64-bit tick, including ticks that share one double of seconds, which
    /// is what lets this host keep speaking in ticks while the kernel orders
    /// instants.
    fn tick_of(&self, at: Instant) -> Result<u64, DigitalRunError> {
        at.tick(self.resolution).map_err(DigitalRunError::from)
    }

    #[doc(hidden)]
    pub fn connect_bits(
        &mut self,
        nets: &[Vec<super::store::DigitalBitConnection>],
    ) -> Result<(), DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        self.store
            .connect_bits(nets)
            .map_err(|detail| DigitalRunError::Compile { detail })
    }

    /// Give the connect modules whose signals are `owned` their drivers'
    /// view; see `DigitalSignalStore::enable_driver_access`.
    pub(crate) fn enable_driver_access(
        &mut self,
        owned: &[DigitalSignalId],
    ) -> Result<(), DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        self.store
            .enable_driver_access(owned)
            .map_err(|detail| DigitalRunError::Compile { detail })
    }

    /// Segregate the connected nets a bidirectional connect module's digital
    /// port joins: `members` are that port's bits.
    #[doc(hidden)]
    pub fn segregate_bits(
        &mut self,
        members: &[super::store::DigitalBitConnection],
    ) -> Result<(), DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        self.store
            .segregate_bits(members)
            .map_err(|detail| DigitalRunError::Compile { detail })
    }

    #[doc(hidden)]
    pub fn connected_value(&self, net: usize) -> Option<DigitalValue> {
        self.store.connected_value(net)
    }

    pub(crate) fn boundary_drive(
        &self,
        signal: DigitalSignalId,
        bit: u32,
    ) -> Option<super::store::BitDrive> {
        self.store.boundary_drive(signal, bit)
    }

    /// What a converter on the event net `net` converts; see
    /// `DigitalSignalStore::connected_drive`.
    pub(crate) fn connected_drive(
        &self,
        net: usize,
        excluded: &[super::store::ExternalBitDriverId],
    ) -> Option<super::store::BitDrive> {
        self.store.connected_drive(net, excluded)
    }

    pub(crate) fn plan(&self) -> &Arc<CanonicalDigitalPlan> {
        &self.plan
    }

    /// A fresh run sharing the immutable design and retaining scheduler limits.
    #[doc(hidden)]
    pub fn fresh(&self) -> Self {
        let mut fresh = Self::from_plan(
            Arc::clone(&self.plan),
            self.resolution,
            self.scheduler.limits(),
        );
        fresh.effects = HdlEffects::fresh(&self.plan, &self.effects);
        fresh.sync_change_observers();
        fresh.store.inherit_bit_connections(&self.store);
        fresh.store.inherit_analog_variable_inputs(&self.store);
        for (_, target) in fresh.store.external_sources() {
            fresh
                .external_targets
                .push(fresh.scheduler.intern_target(target.clone()));
        }
        for (_, target) in fresh.store.external_real_sources() {
            fresh
                .external_real_targets
                .push(fresh.scheduler.intern_target(target.clone()));
        }
        if self.drops != delays::Drops::default() {
            fresh.drops = self.drops;
            fresh.apply_drops();
        }
        fresh.holds_monitor_region = self.holds_monitor_region;
        fresh
    }

    /// The signal a name refers to.
    #[doc(hidden)]
    pub fn signal(&self, name: &str) -> Result<DigitalSignalId, DigitalRunError> {
        self.plan
            .signals
            .iter()
            .find(|signal| signal.name == name)
            .map(|signal| signal.id)
            .ok_or_else(|| DigitalRunError::UnknownSignal {
                name: name.to_string(),
            })
    }

    /// The value a signal holds right now.
    #[doc(hidden)]
    pub fn read(&self, signal: DigitalSignalId) -> Option<&FourStateValue> {
        self.store.value(signal)
    }

    /// The value a real net holds right now.
    #[doc(hidden)]
    pub fn read_real(&self, signal: DigitalSignalId) -> Option<f64> {
        self.store.real_value(signal)
    }

    /// Digital edges analog event controls wait on; see
    /// `mixed/digital_edges.rs`.
    pub(crate) fn analog_edges(&self) -> &super::mixed::digital_edges::AnalogEdgeLatch {
        self.store.analog_edges()
    }

    pub(crate) fn analog_edges_mut(&mut self) -> &mut super::mixed::digital_edges::AnalogEdgeLatch {
        self.store.analog_edges_mut()
    }

    /// The changes of the signals enrolled instances read; see
    /// `store/linked.rs`.
    pub(crate) fn linked_changes(&self) -> &super::store::LinkedChanges {
        self.store.linked_changes()
    }

    pub(crate) fn linked_changes_mut(&mut self) -> &mut super::store::LinkedChanges {
        self.store.linked_changes_mut()
    }

    pub(crate) fn checkpoint_other_drivers(
        &self,
        driver: ExternalBitDriverId,
    ) -> Option<DigitalValue> {
        self.store.other_driver_value(driver)
    }

    #[doc(hidden)]
    pub fn external_contributions(&self) -> impl Iterator<Item = (&EventTarget, EventValue)> + '_ {
        self.store
            .external_bit_contributions()
            .map(|(target, value)| (target, EventValue::Digital(value)))
            .chain(
                self.store
                    .external_real_contributions()
                    .map(|(target, value)| (target, EventValue::Real(value))),
            )
    }

    /// The range a signal's bits are named over, from the plan.
    ///
    /// Asked when something has to *say* which bit it means. A bridge holds the
    /// position it reads, and a `[7:4]` net's position 3 is the bit its module
    /// calls 7; naming it 3 would name a bit the author cannot find.
    pub(crate) fn declared_range(&self, signal: DigitalSignalId) -> VectorBounds {
        self.plan
            .signal(signal)
            .map_or(VectorBounds::SCALAR, DigitalSignal::declared_range)
    }

    /// Whether the compiled design declares this signal real.
    ///
    /// The *design* is the authority on a port's value domain, not the
    /// stimulus: the net-type keyword its author wrote is what decides, and a
    /// harness that disagrees is refused rather than believed.
    pub(crate) fn is_real(&self, signal: DigitalSignalId) -> bool {
        self.store.is_real(signal)
    }

    /// Earliest scheduled activation, used by the analog transient driver as
    /// an exact breakpoint.
    pub(crate) fn next_tick(&self) -> Option<u64> {
        self.scheduler
            .next_instant()
            .and_then(|at| self.tick_of(at).ok())
            .filter(|tick| !self.finished_before(*tick))
    }

    /// [`Self::next_tick`], with the process whose activation it is.
    ///
    /// The process is itself optional: the kernel also holds the host's
    /// nonblocking-update wakeup and any external bit driver, and neither
    /// belongs to a process of the design. A caller that wants to *name* the
    /// module behind a tick gets `None` for those rather than a process index
    /// that happens to sit at the same interned slot.
    pub(crate) fn next_tick_process(&self) -> Option<(u64, Option<usize>)> {
        let (at, target) = self.scheduler.next_instant_target()?;
        let tick = self.tick_of(at).ok()?;
        if self.finished_before(tick) {
            return None;
        }
        Some((
            tick,
            self.process_of_target
                .get(usize::from(target))
                .and_then(|slot| self.slots.get(*slot))
                .map(|slot| slot.process),
        ))
    }

    /// Queue every process's first activation at tick zero and settle it.
    ///
    /// IEEE 1364-2005 section 9.9 starts every `always` and `initial` process
    /// at the beginning of simulation, and section 6.1 makes a continuous
    /// assignment a driver that is active from then too — which is why the
    /// lowering puts a `ContinuousAssign`'s evaluation in its entry block and
    /// the suspension after it. See [`Self::prepare_start`] for the order
    /// the three kinds start in.
    pub(crate) fn start(&mut self) -> Result<(), DigitalRunError> {
        self.require_standalone_execution()?;
        self.prepare_start()?;
        self.settle(0)
    }

    fn run_declaration(&mut self, index: usize) -> Result<(), DigitalRunError> {
        self.run_activation(index, 0)?;
        if self.hdl_finish().is_some() {
            return Ok(());
        }
        if self.slots[index].status != ProcessStatus::Finished {
            return Err(DigitalRunError::Compile {
                detail: format!(
                    "{} suspended during static initialization",
                    self.describe(index)
                ),
            });
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn prepare_start(&mut self) -> Result<(), DigitalRunError> {
        #[cfg(digital_kernels)]
        if let Err(detail) = &self.program {
            return Err(DigitalRunError::Compile {
                detail: detail.clone(),
            });
        }
        // Empty and initially undriven nets have already been resolved.
        // Surface a failed activation before running any initial block.
        self.check_evaluation_failures()?;
        self.elaboration_closed = true;
        if let Some(port) = self.store.unwatched_driver_update() {
            return Err(DigitalRunError::Compile {
                detail: format!(
                    "`driver_update` on port `{port}` has no net to watch: the connect module \
                     reads the drivers of a mixed net, and its port joins none"
                ),
            });
        }
        self.effects.report_elaboration(&self.plan);
        if self.checks.is_some() {
            for warning in checks::TimingChecks::start_warnings(&self.plan) {
                self.effects.warn_unsited(None, &warning);
            }
        }
        // A discrete testbench starts an instance's children before its own
        // processes, as Icarus Verilog elaborates them (the plan's start
        // order); a mixed module starts in process order. The reverse order,
        // which looks for a result that depends on the start order, is the
        // process order reversed: children before parents as well, every
        // other order turned round.
        let mut order: Vec<usize> = if self.staged_start
            && !self.reverse_active
            && self.plan.start_order.len() == self.slots.len()
        {
            self.plan
                .start_order
                .iter()
                .map(|&process| usize::from(process))
                .collect()
        } else {
            (0..self.slots.len()).collect()
        };
        if self.reverse_active {
            order.reverse();
        }
        // Package state belongs to the compilation unit. Its selected
        // initializer runs once, before any instance reads it at startup.
        for i in 0..self.plan.package_variables.len() {
            if let Some(id) = self.plan.package_variables[i].initializer {
                self.run_declaration(usize::from(id))?;
                if self.hdl_finish().is_some() {
                    return Ok(());
                }
            }
        }
        // Module declaration assignments see the fresh store,
        // before sensitivity registration or any other startup work. Their
        // finished slots must never enter a time-zero active queue.
        for &index in &order {
            if self.plan.processes[self.slots[index].process].kind
                != DigitalProcessKind::StaticInitializer
                || self.slots[index].status == ProcessStatus::Finished
            {
                continue;
            }
            self.run_declaration(index)?;
            if self.hdl_finish().is_some() {
                return Ok(());
            }
        }
        // IEEE 1800-2017 6.21. Initialize static declarations even in
        // final procedures before any initial or always body can write.
        // The retained frames enter the ordinary scheduling order below.
        for &index in &order {
            if let Some(resume) = self.plan.processes[self.slots[index].process].startup_resume() {
                self.run_activation(index, 0)?;
                // A function called here can end the run before reaching Startup.
                if self.hdl_finish().is_some() {
                    return Ok(());
                }
                if self.slots[index].resume.as_ref().map(|state| state.block()) != Some(resume) {
                    return Err(DigitalRunError::Compile {
                        detail: format!(
                            "static initialization of {} did not reach its procedure body",
                            self.describe(index)
                        ),
                    });
                }
            }
        }
        // IEEE 1800-2017 9.2.2.2: the guaranteed activation of a
        // combinational or latch procedure follows the starts of initial
        // and ordinary always blocks. In both startup modes an edge
        // listener can therefore observe the very first output transition.
        let mut implicit = Vec::new();
        order.retain(|&index| {
            let process = &self.plan.processes[self.slots[index].process];
            if process.kind == DigitalProcessKind::StaticInitializer {
                return false;
            }
            if process.kind == DigitalProcessKind::Final {
                self.slots[index].status = ProcessStatus::AwaitingFinal;
                return false;
            }
            let late = process.static_sensitivity.as_ref().is_some_and(|list| {
                matches!(
                    list.origin,
                    DigitalSensitivityOrigin::AlwaysComb | DigitalSensitivityOrigin::AlwaysLatch
                )
            });
            if late {
                implicit.push(index);
            }
            !late
        });
        // Time zero starts in three steps, as Icarus Verilog starts it (IEEE
        // 1364-2005 section 11.4 leaves the order open, and this is the order
        // the oracle's gold files record). Every `always` that opens with a
        // level-sensitive event control — `@*`, `@(a or b)`, combinational
        // logic — starts first and parks there. The continuous assignments
        // start next, and their first values wake the processes parked on
        // them. Every other process — the `initial` blocks, an edge-triggered
        // `always` and one that opens with a statement — starts in
        // declaration order once that has settled, so a net that a constant
        // or another net drives already holds its value when such a block
        // first reads it, and a register whose reset an `initial` block raises
        // at time zero has seen no edge. Each step keeps the start order, so a
        // child's edge-triggered `always` waits before its parent's `initial`
        // raises that reset (ivtest pr596).
        // Only a discrete testbench starts in three steps. A mixed module
        // starts every process in the first delta: its coordinator drives the
        // first settle through the analog trial, and its time-zero analog
        // sample barrier is built on a single start.
        if !self.staged_start {
            for index in order.into_iter().chain(implicit) {
                self.queue(index, 0)?;
            }
            return Ok(());
        }
        let parks = |host: &Self, index: usize| {
            let process = &host.plan.processes[host.slots[index].process];
            process.kind == DigitalProcessKind::Always
                && process
                    .static_sensitivity
                    .as_ref()
                    .is_some_and(|list| list.terms.iter().all(|term| term.edge.is_none()))
        };
        let assigns = |host: &Self, index: usize| {
            host.plan.processes[host.slots[index].process].kind
                == DigitalProcessKind::ContinuousAssign
        };
        for &index in &order {
            if parks(self, index) {
                self.queue(index, 0)?;
            }
        }
        for &index in &order {
            if assigns(self, index) {
                self.queue(index, 0)?;
            }
        }
        self.deferred_start = order
            .into_iter()
            .filter(|&index| !parks(self, index) && !assigns(self, index))
            .chain(implicit)
            .collect();
        Ok(())
    }

    /// Write a signal from outside the design and settle the consequences.
    #[doc(hidden)]
    pub fn force(
        &mut self,
        signal: DigitalSignalId,
        value: FourStateValue,
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        self.force_many(&[(signal, value)], tick)
    }

    /// Publish a set of co-timed external drives as one event boundary.
    ///
    /// All values enter the store before sensitivity is dispatched. This is
    /// essential for a bank of inputs sampled from one converged Newton
    /// solution: no process may observe a half-updated bank.
    ///
    /// Every drive is checked before any is published, so a bank containing
    /// one unacceptable drive publishes none of it. This used to be done by
    /// deep-copying the whole running host on the way in and restoring it on
    /// the way out of a refusal — a copy of the plan handle, the store, the
    /// scheduler, every process slot and the whole sensitivity index, paid on
    /// every publish so that the rare refusal had somewhere to go back to.
    /// [`DigitalSignalStore::check_force`] answers the same question without
    /// writing, and the refusals it can return are the only ones `force` has.
    pub(crate) fn force_many(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        self.prepare_forces(drives, tick)?;
        self.settle(tick)
    }

    pub(crate) fn check_forces(
        &self,
        drives: &[(DigitalSignalId, FourStateValue)],
    ) -> Result<(), DigitalRunError> {
        self.require_standalone_execution()?;
        for (signal, value) in drives {
            self.store.check_force(*signal, value, &self.plan)?;
        }
        Ok(())
    }

    /// Publish a co-timed input bank and enqueue its consequences. A mixed
    /// trial may need its candidate solution before those processes can run.
    pub(crate) fn prepare_forces(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        self.require_standalone_execution()?;
        self.check_forces(drives)?;
        self.set_event_clock(tick, None)?;
        for (signal, value) in drives {
            self.store.force(*signal, value.clone(), &self.plan)?;
        }
        self.dispatch(tick)?;
        Ok(())
    }

    /// Publish an analog-caused bank whose event instant *is* the analog
    /// candidate instant — [`Self::force_many_from_analog_at`] with the same
    /// value passed twice.
    ///
    /// Its one production caller is the causal lane in `mixed/shared.rs`,
    /// which hands the HDL a wake from the other event kernel at the trial's
    /// own endpoint: that event happened there, so there is no interior
    /// instant to carry apart from the candidate.
    #[doc(hidden)]
    pub fn force_many_from_analog_with(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
        physical_seconds: f64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        self.force_many_from_analog_at(
            drives,
            tick,
            physical_seconds,
            physical_seconds,
            participant,
        )
    }

    /// Publish an analog-caused bank and settle only the zero-delay causal
    /// consequences of it. Positive delays are still scheduled relative to
    /// `tick`, but are consumed only when analog time reaches their tick.
    ///
    /// The event instant and the analog candidate instant are two arguments
    /// because they are two quantities.
    ///
    /// `clock_seconds` is when the event happened, and is what every process
    /// this publication wakes reads as `$abstime`. `candidate_seconds` is the
    /// analog timepoint the continuous half has a solution at, and is what an
    /// external Active participant assembles its wave against. A crossing
    /// interior to an analog step separates the two: the digital world learns
    /// the exact instant, while the analog world still only knows the
    /// endpoint. Pass the same value twice for a publication dated at the
    /// endpoint, which is what [`Self::force_many_from_analog_with`] does.
    pub(crate) fn force_many_from_analog_at(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        tick: u64,
        clock_seconds: f64,
        candidate_seconds: f64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        self.force_group_from_analog_at(
            drives,
            &[],
            tick,
            clock_seconds,
            candidate_seconds,
            participant,
        )
    }

    /// Publish every variable driven by the same analog update before
    /// waking readers. A reader can observe a real and a word together.
    pub(super) fn force_group_from_analog_at(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
        reals: &[(DigitalSignalId, f64)],
        tick: u64,
        clock_seconds: f64,
        candidate_seconds: f64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        for (signal, value) in drives {
            self.store.check_force(*signal, value, &self.plan)?;
        }
        for (signal, _) in reals {
            self.store.check_force_real(*signal, &self.plan)?;
        }
        self.set_event_clock(tick, Some(clock_seconds))?;
        for (signal, value) in drives {
            self.store.force(*signal, value.clone(), &self.plan)?;
        }
        for (signal, value) in reals {
            self.store.force_real(*signal, *value, &self.plan)?;
        }
        self.analog_ready = Some(Vec::new());
        self.analog_activation_seconds = Some(clock_seconds);
        self.analog_exchange_seconds = Some(candidate_seconds);
        let result = self
            .dispatch(tick)
            .and_then(|()| self.settle_with(tick, participant));
        self.end_endpoint_settle();
        result
    }

    /// Whether an endpoint settle at `tick` that publishes no analog bank finds
    /// nothing of this host's own to do: no process due or deferred, no analog
    /// waiter, no later region holding work, nothing to dispatch and nothing
    /// for the dump to record.
    ///
    /// What such a settle can still change is what its participant's Active
    /// wave writes, and the event clock it opens; see
    /// [`Self::begin_endpoint_settle`].
    pub(crate) fn endpoint_settle_is_idle(&self, tick: u64) -> bool {
        self.elaboration_closed
            && !self.finished_before(tick)
            && self.analog_ready.is_none()
            && self.deferred_start.is_empty()
            && self.analog_waiters.is_empty()
            && self.inactive.is_empty()
            && !self.effects.monitor_region_pending()
            && self.effects.end_of_step_is_idle()
            && self.store.dispatch_is_idle()
    }

    /// The writes an endpoint settle that publishes no analog bank makes before
    /// its participant's first Active wave, made as
    /// [`Self::force_many_from_analog_at`] and [`Self::settle_with`] make them
    /// on an idle host: the probe bank, the event clock at `seconds`, and the
    /// Active-lane markers. The dispatch between them has nothing to do.
    pub(crate) fn begin_endpoint_settle(
        &mut self,
        tick: u64,
        seconds: f64,
        probes: &[Option<f64>],
    ) {
        debug_assert!(self.endpoint_settle_is_idle(tick));
        self.store.sample_analog_probes(probes);
        self.store
            .set_activation_clock(rspice_veriloga::canonical_ir::DigitalClock {
                tick,
                absolute_seconds: seconds,
            });
        self.analog_ready = Some(Vec::new());
        self.analog_activation_seconds = Some(seconds);
        self.analog_exchange_seconds = Some(seconds);
    }

    /// Finish an endpoint settle begun by [`Self::begin_endpoint_settle`] whose
    /// first Active wave already ran, returning `more`: the rest of the
    /// settle, its error reporting and its closing writes, exactly as
    /// [`Self::force_many_from_analog_with`] makes them.
    pub(crate) fn resume_endpoint_settle(
        &mut self,
        tick: u64,
        more: bool,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        let mut fired = std::mem::take(&mut self.fired);
        fired.clear();
        let outcome = self.settle_into(tick, &mut fired, participant, Some(more));
        fired.clear();
        self.fired = fired;
        self.checkpoint_failed |= outcome.is_err();
        let result = outcome.map_err(|error| self.explain_oscillation(error));
        self.end_endpoint_settle();
        result
    }

    /// Report an error the first Active wave of an endpoint settle begun by
    /// [`Self::begin_endpoint_settle`] raised, as the settle reports one.
    pub(crate) fn fail_endpoint_settle(&mut self, error: DigitalRunError) -> DigitalRunError {
        self.checkpoint_failed = true;
        let error = self.explain_oscillation(error);
        self.end_endpoint_settle();
        error
    }

    fn end_endpoint_settle(&mut self) {
        // A failed settle may leave an undrained wave.
        if let Some(ready) = self.analog_ready.take() {
            for target in ready {
                self.slots[self.process_of_target[usize::from(target)]].analog_queued = false;
            }
        }
        self.analog_activation_seconds = None;
        self.analog_exchange_seconds = None;
    }

    /// Publish one converged analog solution's probe values into the store.
    ///
    /// Call this immediately before anything that can run a process, so that
    /// every process activated by what follows reads the same analog
    /// solution — Verilog-AMS LRM 2.4 section 7.3.6.3 fixes a probe's value by
    /// the *time* the expression is evaluated, and a bank refreshed halfway
    /// through a settle would give two processes in one slot two answers.
    pub(crate) fn sample_analog_probes(&mut self, values: &[Option<f64>]) {
        self.store.sample_analog_probes(values);
    }

    /// Whether [`Self::sample_analog_probes`] with `values` changes nothing.
    pub(crate) fn analog_samples_match(&self, values: &[Option<f64>]) -> bool {
        self.store.analog_samples_match(values)
    }

    /// Write the event clock an endpoint settle left outside the image.
    pub(crate) fn adopt_event_clock(&mut self, clock: rspice_veriloga::canonical_ir::DigitalClock) {
        self.store.set_activation_clock(clock);
    }

    /// Write a real net from outside the design and settle the consequences.
    pub(crate) fn force_real(
        &mut self,
        signal: DigitalSignalId,
        value: f64,
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        self.require_standalone_execution()?;
        self.store.check_force_real(signal, &self.plan)?;
        self.set_event_clock(tick, None)?;
        self.store.force_real(signal, value, &self.plan)?;
        self.dispatch(tick)?;
        self.settle(tick)
    }

    /// Run every event dated at or before `tick`.
    ///
    /// Ticks with nothing scheduled cost nothing: the kernel jumps to the next
    /// tick that has an event rather than stepping through empty ones.
    pub(crate) fn advance_to(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        self.require_standalone_execution()?;
        self.advance_to_with(tick, &mut NoActiveParticipant)
    }

    #[doc(hidden)]
    pub fn advance_to_with(
        &mut self,
        tick: u64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        let bound = self.instant_of(tick);
        while let Some(next) = self.scheduler.next_instant() {
            if next > bound || participant.analog_feedback_pending() {
                break;
            }
            let next = self.tick_of(next)?;
            // A finished design does not advance (IEEE 1364-2005 section
            // 17.4.1); its pending work stays queued and unreported.
            if self.finished_before(next) {
                break;
            }
            self.settle_with(next, participant)?;
        }
        Ok(())
    }

    /// Iterate one tick's slot until it is quiet.
    fn settle(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        self.settle_with(tick, &mut NoActiveParticipant)
    }

    #[doc(hidden)]
    pub fn settle_with(
        &mut self,
        tick: u64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
    ) -> Result<(), DigitalRunError> {
        self.elaboration_closed = true;
        if self.finished_before(tick) {
            return Ok(());
        }
        // Taken out of `self` so that running a process — which needs the
        // whole host — cannot hold a borrow of the drain buffer, and put back
        // on the way out so the next tick reuses its capacity.
        let mut fired = std::mem::take(&mut self.fired);
        let outcome = self.settle_into(tick, &mut fired, participant, None);
        fired.clear();
        self.fired = fired;
        self.checkpoint_failed |= outcome.is_err();
        outcome.map_err(|error| self.explain_oscillation(error))
    }

    /// `resumed` carries what the participant returned when the first pass's
    /// Active wave already ran outside this call; see
    /// [`Self::resume_endpoint_settle`].
    fn settle_into(
        &mut self,
        tick: u64,
        fired: &mut Vec<TargetId>,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
        mut resumed: Option<bool>,
    ) -> Result<(), DigitalRunError> {
        self.leave_held_tick(tick)?;
        let bound = self.instant_of(tick);
        let resolution = self.resolution;
        let mut search = RepetitionSearch::default();
        let mut returns = VecDeque::new();
        let mut triggered = Vec::new();
        loop {
            // The participant's own time base, not the event clock's: it is
            // assembling a continuous candidate, and the only instant it has a
            // solution for is the analog endpoint.
            let physical_seconds = self.analog_exchange_seconds.unwrap_or(bound.seconds());
            let more = match resumed.take() {
                Some(more) => more,
                None => self.settle_wave(tick, bound, fired, participant, physical_seconds)?,
            };
            self.dispatch(tick)?;
            let active = match &self.analog_ready {
                Some(ready) => !ready.is_empty(),
                None => self
                    .scheduler
                    .next_instant()
                    .is_some_and(|next| next <= bound),
            };
            if fired.is_empty() && !more && !active {
                if !self.deferred_start.is_empty() {
                    // The continuous assignments have settled: the
                    // remaining processes start now.
                    for index in std::mem::take(&mut self.deferred_start) {
                        self.queue(index, tick)?;
                    }
                } else if !self.analog_waiters.is_empty() {
                    participant.sample_analog(&mut DigitalActiveExchange {
                        host: ExchangeHost::Owned(self),
                        tick,
                        physical_seconds,
                    })?;
                    self.resume_analog_waiters(tick)?;
                } else if self.return_analog_events(
                    tick,
                    physical_seconds,
                    participant,
                    &mut triggered,
                    &mut returns,
                )? {
                    // Subscribers and any further blocking feedback are
                    // ordinary Active work, subject to the same delta limit.
                    self.dispatch(tick)?;
                } else if participant.analog_feedback_pending() {
                    // An interpolated Active edge needs a fresh analog
                    // solution. This trial will roll back. Running #0 or
                    // NBA without the return could even invent a loop.
                    return Ok(());
                } else if !self.promote_region(tick, bound)? {
                    // Every region of the step has drained: the value change
                    // dump records what the step left (IEEE 1364-2005 section
                    // 18.1).
                    let clock = self.store.read_clock();
                    self.effects.end_of_step(&self.plan, &self.store, clock);
                    return Ok(());
                }
            }

            // One call per settle iteration, which is the reading
            // `note_delta_cycle` documents: the count measures the depth of
            // the settling, not the size of the design.
            self.scheduler
                .note_delta_cycle(bound)
                .map_err(|error| name_oscillating_tick(resolution, error))?;
            if self.scheduler.slot_delta_cycles() >= REPETITION_SUSPICION
                && let Some(period) = search.observe(
                    self,
                    bound,
                    // Both reported Active work and queued analog returns
                    // can wake subscribers from outside the host image.
                    more || !returns.is_empty() || participant.holds_hidden_step_state(),
                )
            {
                // A thread that can only ever wait on `#0` again is the more
                // exact reason, when it is the one. Wherever in the cycle the
                // repeat was found, such a thread is either waiting in the
                // inactive region or due to run.
                let mut due = Vec::new();
                self.scheduler.due_events_into(bound, &mut due);
                let due_threads = due.iter().filter_map(|event| {
                    let target = event.target();
                    let index = *self.process_of_target.get(usize::from(target))?;
                    (self.targets.get(index) == Some(&target)).then_some(index)
                });
                self.refuse_zero_delay_loop(
                    tick,
                    self.scheduler.slot_zero_delays(),
                    self.inactive.iter().copied().chain(due_threads),
                )?;
                let error = self.scheduler.repeated_state(bound, period);
                return Err(name_oscillating_tick(resolution, error).into());
            }
        }
    }

    /// One pass's due work and the participant's Active wave: everything a
    /// settle pass does before it dispatches what the wave changed. Returns
    /// whether the participant has more to do.
    fn settle_wave(
        &mut self,
        tick: u64,
        bound: Instant,
        fired: &mut Vec<TargetId>,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
        physical_seconds: f64,
    ) -> Result<bool, DigitalRunError> {
        let resolution = self.resolution;
        fired.clear();
        if let Some(ready) = self.analog_ready.as_mut() {
            fired.append(ready);
            for &target in fired.iter() {
                self.slots[self.process_of_target[usize::from(target)]].analog_queued = false;
            }
            for target in fired.iter() {
                self.scheduler
                    .note_external_activation(bound, *target)
                    .map_err(|error| name_oscillating_tick(resolution, error))?;
            }
        } else {
            self.scheduler
                .run_due_event_targets(bound, fired)
                .map_err(|error| name_oscillating_tick(resolution, error))?;
        }

        if !fired.is_empty() {
            // Read rather than drained: the buffer belongs to the caller,
            // which is what lets it be reused across delta cycles, and it
            // is reachable from neither `self` nor the kernel while a
            // process runs.
            for target in fired.iter() {
                if *target == self.nba_target {
                    while self
                        .delayed_updates
                        .first_key_value()
                        .is_some_and(|(due, _)| *due <= tick)
                    {
                        let (_, updates) = self.delayed_updates.pop_first().unwrap();
                        for capture in updates {
                            if let Some(properties) = &mut self.properties
                                && let Some(index) =
                                    properties.output_index(capture.update.target.signal)
                            {
                                self.scheduler
                                    .note_external_activation(bound, self.nba_target)
                                    .map_err(|error| name_oscillating_tick(resolution, error))?;
                                properties.drive(index, capture.update, &self.store)?;
                            } else {
                                self.store.release_delayed_update(capture);
                            }
                        }
                    }
                    continue;
                }
                if self
                    .charge
                    .as_ref()
                    .is_some_and(|timers| timers.target == *target)
                {
                    self.fire_charge(tick)?;
                    continue;
                }
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.target == *target)
                {
                    self.fire_pending_drives(tick)?;
                    continue;
                }
                if self.check_timer == Some(*target) {
                    self.fire_check_timers(tick)?;
                    continue;
                }
                let index = self.process_of_target[usize::from(*target)];
                if self.withdrawn.remove(&index) {
                    continue;
                }
                self.run_process(index, tick)?;
                self.dispatch(tick)?;
            }
            self.withdrawn.clear();
        }

        // External Active work and its HDL consequences must quiet before
        // inactive or nonblocking work may advance. A participant returns
        // after one wave, so feedback through HDL can interrupt its settle.
        self.set_event_clock(tick, None)?;
        participant.settle_active(&mut DigitalActiveExchange {
            host: ExchangeHost::Owned(self),
            tick,
            physical_seconds,
        })
    }

    /// An explicit analog edge is a synchronization point in the current
    /// Active region. Return one assignment at a time so a subscriber can
    /// re-arm between occurrences. Finish this group before sampling an
    /// edge that a subscriber itself raised.
    fn return_analog_events(
        &mut self,
        tick: u64,
        physical_seconds: f64,
        participant: &mut (impl DigitalActiveParticipant + ?Sized),
        triggered: &mut Vec<usize>,
        returns: &mut VecDeque<Vec<(DigitalSignalId, FourStateValue)>>,
    ) -> Result<bool, DigitalRunError> {
        if returns.is_empty() {
            triggered.clear();
            super::mixed::digital_edges::AnalogEdgeLatch::finish_active(
                &mut self.store,
                tick,
                triggered,
            );
            if triggered.is_empty() {
                return Ok(false);
            }
            participant.return_explicit_events(
                &DigitalActiveExchange {
                    host: ExchangeHost::Owned(self),
                    tick,
                    physical_seconds,
                },
                triggered,
                returns,
            )?;
        }
        let Some(group) = returns.pop_front() else {
            return Ok(false);
        };
        self.store.clear_analog_variables();
        DigitalActiveExchange {
            host: ExchangeHost::Owned(self),
            tick,
            physical_seconds,
        }
        .force_signals(&group)?;
        Ok(true)
    }

    /// Promote the earliest non-empty region after the active one.
    ///
    /// Returns whether anything moved. Regions are walked in
    /// [`DigitalSchedulingRegion::ORDERED`] order and only the first non-empty
    /// one is promoted, so a nonblocking update scheduled by an inactive-region
    /// process still lands after every process in the slot has run.
    fn promote_region(&mut self, tick: u64, at: Instant) -> Result<bool, DigitalRunError> {
        self.set_event_clock(tick, None)?;
        for region in DigitalSchedulingRegion::ORDERED {
            let mut promoted = false;

            if region == DigitalSchedulingRegion::Inactive && !self.inactive.is_empty() {
                // Work a `#0` deferred resumes: what follows is progress the
                // design asked for, not events waking each other.
                let resumptions = self.scheduler.note_zero_delay();
                if resumptions >= ZERO_DELAY_SUSPICION && resumptions.is_power_of_two() {
                    self.refuse_zero_delay_loop(tick, resumptions, self.inactive.iter().copied())?;
                }
                for index in std::mem::take(&mut self.inactive) {
                    self.queue_ready(index, tick)?;
                }
                promoted = true;
            }

            if region == DigitalSchedulingRegion::Monitor {
                self.effects
                    .publish_observed(&self.plan, self.store.read_clock());
            }
            // Observed and Reactive occur after the last NBA and before
            // postponed observers. A reactive write starts another active
            // pass while preserving the original preponed sample.
            if region == DigitalSchedulingRegion::Monitor
                && let Some(properties) = &mut self.properties
                && !properties.idle()
            {
                if properties.observe(
                    &self.plan,
                    &mut self.store,
                    &mut self.effects,
                    &mut self.monitor_scratch,
                )? {
                    self.dispatch(tick)?;
                    return Ok(true);
                }
                if properties.publish_drives(&mut self.store) {
                    self.queue_delayed(tick, None)?;
                    self.dispatch(tick)?;
                    return Ok(true);
                }
            }
            // IEEE 1364-2005 sections 17.1.2 and 17.1.3: `$strobe` and
            // `$monitor` print after the other regions have drained. A held
            // region waits for time to leave the tick or the design to finish.
            if region == DigitalSchedulingRegion::Monitor
                && self.effects.monitor_region_pending()
                && !(self.holds_monitor_region
                    && (self.effects.finish().is_none() || self.needs_analog_observation()))
            {
                self.run_monitor_region()?;
                promoted = true;
            }

            // Applied in the order they were evaluated, which is what makes two
            // nonblocking writes to different bits of one signal in one slot
            // both survive: `apply_deferred` resolves the target now, against
            // whatever the signal holds at this moment.
            let resolution = self.resolution;
            if self.store.apply_deferred_in(region, |store, update| {
                self.scheduler
                    .note_external_activation(at, self.nba_target)
                    .map_err(|error| name_oscillating_tick(resolution, error))?;
                if let Some(properties) = &mut self.properties
                    && let Some(index) = properties.output_index(update.target.signal)
                {
                    return properties.drive(index, update, store);
                }
                apply_deferred_update(&self.plan, store, &update).map_err(|error| {
                    DigitalRunError::Evaluation {
                        process: format!("a {} update", region.name()),
                        error,
                    }
                })
            })? {
                self.dispatch(tick)?;
                promoted = true;
            }

            if promoted {
                #[cfg(test)]
                super::mixed::trace::record(tick, || format!("promoted {}", region.name()));
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Run the monitor region's queue in the order it was scheduled.
    fn run_monitor_region(&mut self) -> Result<(), DigitalRunError> {
        self.effects
            .publish_violations(&self.plan, self.store.read_clock());
        let tasks = self.effects.take_monitor_region();
        self.run_monitor_tasks(tasks)
    }

    pub(super) fn needs_analog_observation(&self) -> bool {
        self.effects.needs_analog_observation(&self.plan)
    }

    /// A deferred argument function cannot suspend for a process sampling
    /// barrier. Give it this point's complete bank and restore the process
    /// bank and activation clock even if the observer reports an error.
    pub(super) fn observe_analog_point(
        &mut self,
        samples: &mut Vec<Option<f64>>,
        tick: u64,
        absolute_seconds: f64,
        accepted_point: bool,
    ) -> Result<(), DigitalRunError> {
        let tasks = self
            .effects
            .take_analog_observers(&self.plan, accepted_point);
        let mut clock = Some(rspice_veriloga::canonical_ir::DigitalClock {
            tick,
            absolute_seconds,
        });
        self.store.swap_observation(samples, &mut clock);
        let result = self.run_monitor_tasks(tasks);
        self.store.swap_observation(samples, &mut clock);
        result
    }

    fn run_monitor_tasks(&mut self, tasks: Vec<MonitorTask>) -> Result<(), DigitalRunError> {
        if tasks.is_empty() {
            return Ok(());
        }
        let evaluator = self.store.evaluator().clone();
        for task in tasks {
            let Some(observer) = self.effects.observer_for(task) else {
                continue;
            };
            let mut environment = HostEnvironment {
                properties: self.properties.as_deref(),
                timing: sdf::Runtime {
                    state: &mut self.annotations,
                    pending: &mut self.pending,
                    checks: &mut self.checks,
                    drops: self.drops,
                },
                store: &mut self.store,
                effects: &mut self.effects,
                plan: &self.plan,
                origin: CallOrigin::Observer,
                fork_frame: None,
            };
            evaluator
                .run_observer(
                    &self.plan,
                    observer as usize,
                    &mut environment,
                    &mut self.monitor_scratch,
                )
                .map_err(|error| evaluation_error("the monitor region".into(), error))?;
        }
        Ok(())
    }

    pub(crate) fn configure_traces(
        &mut self,
        sources: &[(usize, super::store::TraceSource)],
        retained: Arc<[bool]>,
    ) {
        self.store.configure_traces(sources, retained);
    }

    pub(crate) fn drain_traces(&mut self, changes: &mut crate::xspice::event_trace::EventChanges) {
        self.store.drain_traces(changes);
    }

    pub(crate) fn has_traces(&self) -> bool {
        self.store.has_traces()
    }

    /// Publish these variables as traces, through the observer the value
    /// change dump uses.
    pub(crate) fn trace_variables(&mut self, vars: Vec<super::effects::dump::TracedVariable>) {
        self.effects.trace_variables(vars);
        self.sync_change_observers();
    }

    /// Whether a traced variable has a publication or a marked change.
    pub(crate) fn has_variable_traces(&self) -> bool {
        !self.effects.traced_variables().is_drained()
    }

    pub(crate) fn drain_variable_traces(
        &mut self,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        self.effects.drain_variable_traces(points);
    }

    /// Every traced variable's value at the accepted `time`.
    pub(crate) fn variable_snapshot(
        &self,
        time: f64,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        self.effects
            .traced_variables()
            .snapshot(time, &self.store, points);
    }

    fn set_event_clock(
        &mut self,
        tick: u64,
        physical_seconds: Option<f64>,
    ) -> Result<(), DigitalRunError> {
        self.leave_held_tick(tick)?;
        let absolute_seconds = match physical_seconds.or(self.analog_activation_seconds) {
            Some(seconds) => seconds,
            None => self.instant_of(tick).seconds(),
        };
        self.store
            .set_activation_clock(rspice_veriloga::canonical_ir::DigitalClock {
                tick,
                absolute_seconds,
            });
        Ok(())
    }

    /// Run one thread from wherever it stopped, and record where it stops
    /// next. A thread that reaches `disable` goes on once the kernel has
    /// carried it out, without yielding (IEEE 1364-2005 section 10.3).
    fn run_process(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        #[cfg(test)]
        super::mixed::trace::record(tick, || {
            let process = self.slots[index].process;
            format!(
                "Active process={process} source={:?} statement={:?} resume={:?}",
                self.plan.processes[process].origin,
                self.plan.processes[process].span,
                self.slots[index]
                    .resume
                    .as_ref()
                    .map(|resume| (resume.block(), resume.analog_instruction()))
            )
        });
        let mut rounds: u64 = 0;
        loop {
            self.run_activation(index, tick)?;
            let Some(target) = self.disabling.take() else {
                return Ok(());
            };
            // A thread that disables without end is ended as a loop without
            // end is: by the run's Stop or time limit.
            rounds += 1;
            if rounds.is_multiple_of(u64::from(
                rspice_veriloga_runtime::loop_abort::POLL_INTERVAL,
            )) && rspice_veriloga_runtime::loop_abort::aborted()
            {
                return Err(evaluation_error(
                    self.describe(index),
                    DigitalEvalError::Aborted,
                ));
            }
            if !self.disable(index, target, tick)? {
                return Ok(());
            }
        }
    }

    /// The first thread whose active frame was entered by a task call.
    /// Nested forks outside another call share that same activation.
    fn activation_owner(&self, mut index: usize) -> usize {
        while let Some(parent) = self.slots[index].parent
            && self.slots[index]
                .resume
                .as_ref()
                .is_some_and(|frame| frame.callers().is_empty())
        {
            index = parent;
        }
        index
    }

    fn bind_wait_frame(&mut self, index: usize, token: u64) {
        let owner = self.activation_owner(index);
        if let Some(frame) = &self.slots[owner].resume {
            self.store.bind_wait_frame(token, owner, frame.slots());
        }
    }

    fn run_activation(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        self.set_event_clock(tick, None)?;
        // The plan, the store and the scratch are three different fields, so
        // an activation borrows all three at once and pays for none of them:
        // the process is read straight out of `self.plan` rather than through
        // a refcount bump on a cloned handle, and the scratch is lent rather
        // than moved out of `self` and back. Both detours existed to keep the
        // three borrows apart on one `self`, which a field-wise borrow does
        // for free. What they replaced is still the point: a whole
        // `CfgFunction` — blocks, instructions, values, params — plus the
        // static sensitivity list, copied and dropped per activation.
        let Some(process) = self.plan.processes.get(self.slots[index].process) else {
            return Ok(());
        };
        self.store
            .queue_activation(process.kind == DigitalProcessKind::ContinuousAssign);
        // A compiled whole-wire copy always suspends at the same empty frame.
        // Keep it in the slot and still perform the drive, capture handling
        // and sensitivity registration in the ordinary Active wave.
        #[cfg(digital_kernels)]
        {
            #[cfg(test)]
            let enabled = self.single_wakes.is_some();
            #[cfg(not(test))]
            let enabled = true;
            if enabled
                && process.kind == DigitalProcessKind::ContinuousAssign
                && self.slots[index].parent.is_none()
                && let Some(state) = &self.slots[index].resume
                && let Ok(program) = &self.program
                && let Some(terms) = program
                    .try_resume_copy(
                        &self.plan,
                        process,
                        state,
                        &mut self.store,
                        &mut self.kernels,
                    )
                    .map_err(|error| evaluation_error(self.describe(index), error))?
            {
                #[cfg(test)]
                {
                    self.single_wakes.as_mut().unwrap().copies += 1;
                }
                self.finish_activation(index, tick)?;
                return self.wait_on_event(
                    index,
                    tick,
                    DigitalProcessKind::ContinuousAssign,
                    DigitalEventCount::one(),
                    terms,
                );
            }
        }
        // Hand the previous suspension's argument allocation to the next one.
        let mut resume = self.slots[index].resume.take();
        let mut fork_frame = None;
        if let Some(parent) = self.slots[index].parent {
            let owner = self.activation_owner(parent);
            if let Some(frame) = self.slots[owner].resume.as_mut()
                && !frame.slots().is_empty()
                && let Some(state) = &mut resume
            {
                state
                    .refresh_fork_frame(frame)
                    .map_err(|error| evaluation_error(format!("fork branch {index}"), error))?;
                fork_frame = Some((owner, frame));
            }
        }
        let mut environment = HostEnvironment {
            properties: self.properties.as_deref(),
            fork_frame,
            timing: sdf::Runtime {
                state: &mut self.annotations,
                pending: &mut self.pending,
                checks: &mut self.checks,
                drops: self.drops,
            },
            store: &mut self.store,
            effects: &mut self.effects,
            plan: &self.plan,
            origin: CallOrigin::Process(process.id, index),
        };
        #[cfg(digital_kernels)]
        let outcome = match &self.program {
            Ok(program) => match resume {
                Some(state) => program.resume(
                    &self.plan,
                    process,
                    state,
                    &mut environment,
                    &mut self.kernels,
                    None,
                ),
                None => program.start(
                    &self.plan,
                    process,
                    &mut environment,
                    &mut self.kernels,
                    None,
                ),
            },
            Err(detail) => {
                return Err(DigitalRunError::Compile {
                    detail: detail.clone(),
                });
            }
        };
        #[cfg(not(digital_kernels))]
        let outcome = match resume {
            Some(state) => resume_process(
                &self.plan,
                process,
                state,
                &mut environment,
                &mut self.scratch,
                None,
            ),
            None => start_process(
                &self.plan,
                process,
                &mut environment,
                &mut self.scratch,
                None,
            ),
        };
        let outcome = outcome.map_err(|error| evaluation_error(self.describe(index), error))?;

        let process_kind = process.kind;
        self.finish_activation(index, tick)?;

        match outcome {
            // A forked child that ends, by its branch's end or by a halt.
            DigitalProcessOutcome::Finished | DigitalProcessOutcome::Halted(_)
                if self.slots[index].parent.is_some() =>
            {
                self.end_child(index, tick)
            }
            DigitalProcessOutcome::Disabling(disable) => {
                let (target, resume) = disable.into_parts();
                self.slots[index].resume = Some(resume);
                self.disabling = Some(target);
                Ok(())
            }
            DigitalProcessOutcome::Forked(fork) => {
                let (branches, join) = fork.into_parts();
                self.slots[index].resume = Some(join);
                self.slots[index].status = ProcessStatus::AwaitingJoin;
                self.slots[index].children = branches.len() as u32;
                if branches.is_empty() {
                    return self.queue(index, tick);
                }
                // Section 9.8.2: every branch starts now, in source order.
                for branch in branches {
                    let child = self.spawn(index, branch);
                    self.queue(child, tick)?;
                }
                Ok(())
            }
            DigitalProcessOutcome::Finished => {
                // An `always` process that returns is a lowering bug: section
                // 9.9.2 makes it restart, spelled as a back edge, so its graph
                // has no `Return` to reach.
                //
                // A continuous assignment that returns is not. `assign y =
                // 1'b0;` has an empty read set, so the lowering gives it no
                // list to wait on and lets it return — its value cannot change,
                // and a driver woken for it would have nothing to do. The graph
                // decides, and the host does not overrule it.
                if process_kind == DigitalProcessKind::Always {
                    return Err(DigitalRunError::UnexpectedCompletion {
                        process: self.describe(index),
                    });
                }
                self.slots[index].status = ProcessStatus::Finished;
                Ok(())
            }
            // `$finish`, `$stop` or `$fatal` ended this thread where it stood
            // (IEEE 1364-2005 section 17.4.1). The rest of the time step
            // still runs; the host refuses to advance past it.
            DigitalProcessOutcome::Halted(_) => {
                self.slots[index].status = ProcessStatus::Finished;
                Ok(())
            }
            DigitalProcessOutcome::Suspended(suspension) => {
                let (wait, resume) = suspension.into_parts();
                self.slots[index].resume = Some(resume);
                let (remaining, wait) = match wait {
                    DigitalWaitRequest::Repeated { count, event } => (count, *event),
                    wait => (DigitalEventCount::one(), wait),
                };
                match wait {
                    DigitalWaitRequest::Startup => Ok(()),
                    DigitalWaitRequest::AnalogSample(probe) => {
                        self.slots[index].status = ProcessStatus::AwaitingAnalog(probe);
                        self.analog_waiters.push(index);
                        Ok(())
                    }
                    DigitalWaitRequest::Repeated { .. } => {
                        unreachable!("interpreter emits a single repeat control")
                    }
                    DigitalWaitRequest::Expressions(wait) => {
                        #[cfg(test)]
                        for &signal in wait.dependencies() {
                            super::mixed::trace::record(tick, || {
                                let process = &self.plan.processes[self.slots[index].process];
                                let signal = &self.plan.signals[usize::from(signal)];
                                format!(
                                    "Active dependency={} reason=expression process={index} source={:?} declaration={:?}",
                                    signal.name, process.origin, signal.span
                                )
                            });
                        }
                        let token = self.store.register_expression_wait(wait, remaining);
                        self.bind_wait_frame(index, token);
                        self.expression_processes.insert(token, index);
                        self.slots[index].status = ProcessStatus::AwaitingExpression(token);
                        Ok(())
                    }
                    DigitalWaitRequest::Event(terms) => {
                        self.wait_on_event(index, tick, process_kind, remaining, terms)
                    }
                    DigitalWaitRequest::Delay(delay) => {
                        if delay == 0 {
                            // IEEE 1364-2005 section 9.7.7: `#0` defers to the
                            // inactive region of the *same* time slot, which is
                            // not the active region and not the next tick.
                            self.slots[index].status = ProcessStatus::Inactive;
                            self.inactive.push(index);
                            return Ok(());
                        }
                        // A delay past the run's stop waits beyond it, and
                        // the rest of the design keeps running; one past the
                        // last 64-bit tick has no time to resume at.
                        let target = tick.checked_add(delay).ok_or_else(|| {
                            DigitalRunError::DelayPastTimeRange {
                                what: format!("process {}", self.describe(index)),
                                tick,
                                delay,
                            }
                        })?;
                        self.queue(index, target)
                    }
                }
            }
        }
    }

    fn finish_activation(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        self.store
            .current_sequence()
            .ok_or(DigitalRunError::EventSequenceOverflow)?;
        self.check_evaluation_failures()?;
        if !self.store.has_activation_captures() {
            return Ok(());
        }
        self.expression_updates
            .extend(self.store.take_expression_captures());
        for capture in self.store.take_event_captures() {
            for term in &capture.terms {
                if self.event_waiters[usize::from(term.signal)].insert(capture.sequence) {
                    self.store.watch(term.signal);
                }
            }
            self.event_updates.insert(capture.sequence, capture);
        }

        self.queue_delayed(tick, Some(index))
    }

    fn queue_delayed(&mut self, tick: u64, process: Option<usize>) -> Result<(), DigitalRunError> {
        // Capture requests were emitted at their statement, and retain that
        // order even if the process has completed or now suspends elsewhere.
        for capture in self.store.take_delayed_updates() {
            let Some(DigitalWaitRequest::Delay(delay)) = capture.update.wait else {
                unreachable!("timed capture")
            };
            let due =
                tick.checked_add(delay)
                    .ok_or_else(|| DigitalRunError::DelayPastTimeRange {
                        what: process.map_or_else(
                            || "clocking output".into(),
                            |index| format!("process {}", self.describe(index)),
                        ),
                        tick,
                        delay,
                    })?;
            if !self.delayed_updates.contains_key(&due) {
                let at = self.instant_of(due);
                self.scheduler.schedule_id_at(
                    at,
                    SchedulerRegion::Active,
                    self.nba_target,
                    EventValue::Digital(DigitalValue::default()),
                )?;
            }
            self.delayed_updates.entry(due).or_default().push(capture);
        }
        Ok(())
    }

    fn wait_on_event(
        &mut self,
        index: usize,
        _tick: u64,
        process_kind: DigitalProcessKind,
        remaining: DigitalEventCount,
        terms: Vec<DigitalSensitivityTerm>,
    ) -> Result<(), DigitalRunError> {
        #[cfg(test)]
        for term in &terms {
            super::mixed::trace::record(_tick, || {
                let process = &self.plan.processes[self.slots[index].process];
                let signal = &self.plan.signals[usize::from(term.signal)];
                let origin = process
                    .static_sensitivity
                    .as_ref()
                    .filter(|s| s.terms == terms)
                    .map(|s| &s.origin);
                let reason = match origin {
                    Some(DigitalSensitivityOrigin::Explicit) => "explicit",
                    Some(DigitalSensitivityOrigin::Implicit) => "wildcard",
                    Some(DigitalSensitivityOrigin::AlwaysComb) => "always_comb",
                    Some(DigitalSensitivityOrigin::AlwaysLatch) => "always_latch",
                    Some(DigitalSensitivityOrigin::AlwaysFf) => "always_ff",
                    None => "procedural wait",
                };
                format!(
                    "Active dependency={} reason={reason} edge={:?} process={index} source={:?} declaration={:?}",
                    signal.name, term.edge, process.origin, signal.span
                )
            });
        }
        self.slots[index].remaining_events = remaining;
        // Every procedural event control starts waiting when
        // execution reaches it, including the back edge of an
        // always block. Its preceding blocking writes cannot
        // wake it again. NBA writes happen after this barrier
        // and can trigger the re-armed process normally.
        // Continuous assignments are active drivers: their own
        // net updates must still propagate through feedback.
        let barrier = if process_kind == DigitalProcessKind::ContinuousAssign {
            0
        } else {
            self.store
                .current_sequence()
                .ok_or(DigitalRunError::EventSequenceOverflow)?
        };
        self.slots[index].wait_after_sequence = barrier;
        self.subscribe(index, &terms);
        self.slots[index].status = ProcessStatus::AwaitingEvent(terms);
        Ok(())
    }

    /// Wake every process a value change satisfies.
    ///
    /// Transitions are consumed oldest first, and every change is offered to
    /// every process waiting on that net: a blocking write that moves a signal
    /// twice inside one process is two events, and a process watching for an
    /// edge sees both.
    fn dispatch(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        if let Some(outcome) = self.dispatch_single(tick) {
            self.checkpoint_failed |= outcome.is_err();
            return outcome;
        }
        // Taken out of `self` for the duration of the round, so that waking a
        // process — which needs the whole host — cannot hold a borrow of the
        // buffer, and put back with its capacity for the next round.
        let mut drained = std::mem::take(&mut self.drained);
        let outcome = self.dispatch_into(tick, &mut drained);
        drained.clear();
        self.drained = drained;
        self.checkpoint_failed |= outcome.is_err();
        outcome
    }

    /// A change with a single subscriber needs no batch or waiter-list
    /// compaction. It still queues an ordinary activation in the next wave.
    /// Return None before consuming anything if another consumer might run.
    fn dispatch_single(&mut self, tick: u64) -> Option<Result<(), DigitalRunError>> {
        #[cfg(test)]
        self.single_wakes?;
        if !self.store.only_changes_pending() {
            return None;
        }
        let change = match self.store.pending_changes() {
            [] => return Some(Ok(())),
            [change] => change,
            _ => return None,
        };
        let signal = change.signal;
        let net = usize::from(signal);
        if self.pending.is_some()
            || self.checks.is_some()
            || self.properties.is_some()
            || self.effects.observes_changes()
            || !change.expressions.is_empty()
            || !self.event_waiters[net].is_empty()
        {
            return None;
        }
        let waiter = match self.waiters[net].as_slice() {
            [] => None,
            &[index]
                if matches!(&self.slots[index].status, ProcessStatus::AwaitingEvent(terms)
                if terms.len() == 1 && terms[0].signal == signal) =>
            {
                Some(index)
            }
            _ => return None,
        };
        #[cfg(test)]
        self.trace_transition(tick, change);
        #[cfg(test)]
        if waiter.is_some() {
            self.single_wakes.as_mut().unwrap().inspected += 1;
        }
        let ready = waiter.filter(|&index| {
            change.sequence > self.slots[index].wait_after_sequence
                && self.wait_satisfied(index, change)
        });
        self.store.consume_single_change();
        if let Some(index) = ready
            && self.slots[index].remaining_events.consume()
        {
            #[cfg(test)]
            {
                self.single_wakes.as_mut().unwrap().dispatched += 1;
            }
            self.release_subscription(index, |_, list| list.clear());
            self.store.unwatch(signal, 1);
            return Some(self.queue_event_resume(index, tick));
        }
        Some(Ok(()))
    }

    #[cfg(test)]
    fn trace_transition(&self, tick: u64, transition: &SignalTransition) {
        super::mixed::trace::record(tick, || {
            format!(
                "trigger {} {transition:?} source={:?}",
                self.plan.signals[usize::from(transition.signal)].name,
                self.plan.signals[usize::from(transition.signal)].span
            )
        });
    }

    fn dispatch_into(
        &mut self,
        tick: u64,
        drained: &mut Vec<SignalTransition>,
    ) -> Result<(), DigitalRunError> {
        loop {
            self.store
                .current_sequence()
                .ok_or(DigitalRunError::EventSequenceOverflow)?;
            self.check_evaluation_failures()?;
            // A changed operand of a `force` or procedural `assign` updates
            // its target before the round's changes are dispatched.
            self.store.settle_overrides().map_err(|error| {
                evaluation_error("a procedural continuous assignment".into(), error)
            })?;
            // A `trireg` bit its drivers let go of starts its charge decay,
            // and one they take back cancels it (IEEE 1364-2005 section
            // 7.14.2).
            self.schedule_charge_changes(tick)?;
            // A delayed driver's or net's new value goes to its pending slot
            // (IEEE 1364-2005 sections 6.1.3 and 7.14).
            self.schedule_pending_drives(tick)?;
            self.store.drain_transitions_into(drained);
            let mut local = self.store.take_frame_wakes().into_iter().peekable();
            if drained.is_empty() && local.peek().is_none() {
                // Asked once more on the way out: the settling above can
                // fail while producing no transition at all -- a resolution
                // function that answers the value its net already holds, and
                // fails -- and a failure left in the store would then be
                // reported against whatever ran next, or not at all.
                return self.check_evaluation_failures();
            }
            // A module path's source changing (IEEE 1364-2005 section 14).
            self.note_path_changes(drained, tick);
            // A timing check's events (IEEE 1364-2005 section 15).
            self.note_timing_checks(drained, tick)?;
            if let Some(properties) = &mut self.properties {
                let clock = self
                    .store
                    .read_clock()
                    .filter(|now| now.tick == tick)
                    .unwrap_or_else(|| rspice_veriloga::canonical_ir::DigitalClock {
                        tick,
                        absolute_seconds: Instant::from_tick(tick, self.resolution).seconds(),
                    });
                properties.changed(&self.plan, clock, drained, &self.store)?;
            }
            let observed = self.effects.observes_changes();
            if observed {
                self.effects
                    .observe_monitors(&self.plan, &self.store, drained);
            }
            // Multi-net sensitivity lists can share their other nets too.
            // Compact each of those once after this batch, before any process
            // can run and resubscribe. A queued slot no longer satisfies a wait.
            let mut other_nets = BTreeSet::new();
            for (position, transition) in drained.iter().enumerate() {
                #[cfg(test)]
                self.trace_transition(tick, transition);
                while let Some((_, token)) = local.next_if(|(after, _)| *after == position) {
                    if let Some(index) = self.expression_processes.remove(&token) {
                        self.queue_event_resume(index, tick)?;
                    }
                }
                // IEEE 1364-2005 sections 17.1.3, 17.2.2 and 18.1: a change of
                // a `$monitor`'s or `$fmonitor`'s operand prints it at the end
                // of the step, and a dumped variable's is recorded.
                if observed {
                    self.effects.note_change(&self.plan, transition.signal);
                }
                for token in &transition.expressions {
                    if let Some(update) = self.expression_updates.remove(token) {
                        self.store.release_expression_capture(*token, update);
                    } else if let Some(index) = self.expression_processes.remove(token) {
                        debug_assert_eq!(
                            self.slots[index].status,
                            ProcessStatus::AwaitingExpression(*token)
                        );
                        self.queue_event_resume(index, tick)?;
                    }
                }
                self.dispatch_event_captures(transition);
                let net = usize::from(transition.signal);
                let count = self.waiters[net].len();
                let mut woke = false;
                for offset in 0..count {
                    let position = if self.reverse_active {
                        count - 1 - offset
                    } else {
                        offset
                    };
                    let index = self.waiters[net][position];
                    #[cfg(test)]
                    if let Some(stats) = &mut self.single_wakes {
                        stats.inspected += 1;
                    }
                    if transition.sequence <= self.slots[index].wait_after_sequence
                        || !self.wait_satisfied(index, transition)
                        || !self.slots[index].remaining_events.consume()
                    {
                        continue;
                    }
                    self.release_subscription(index, |other, _| {
                        if other != net {
                            other_nets.insert(other);
                        }
                    });
                    self.queue_event_resume(index, tick)?;
                    woke = true;
                }
                if woke {
                    self.compact_waiters(net);
                    other_nets.remove(&net);
                }
            }
            for net in other_nets {
                self.compact_waiters(net);
            }
            for (_, token) in local {
                if let Some(index) = self.expression_processes.remove(&token) {
                    self.queue_event_resume(index, tick)?;
                }
            }
        }
    }

    /// Whether a change satisfies a waiting process's event control.
    fn wait_satisfied(&self, index: usize, transition: &SignalTransition) -> bool {
        match (&self.slots[index].status, &transition.values) {
            (
                ProcessStatus::AwaitingEvent(terms),
                TransitionValues::FourState { previous, next },
            ) => any_term_is_satisfied(terms, transition.signal, previous, next),
            (ProcessStatus::AwaitingEvent(terms), TransitionValues::Real { previous, next }) => {
                // A continuous RHS can observe every stored bit change, e.g.
                // $realtobits(-0.0), even when a numeric @(x) would not wake.
                self.plan.processes[self.slots[index].process].kind
                    == DigitalProcessKind::ContinuousAssign
                    || any_real_term_is_satisfied(terms, transition.signal, *previous, *next)
            }
            _ => false,
        }
    }

    /// Raise whatever an evaluation left behind: a resolution function that
    /// failed, then an event expression that did. Both are run failures, and
    /// both are recorded rather than returned where they happen, because the
    /// code that meets them is settling a net or testing an expression and
    /// has no error to give back.
    fn check_evaluation_failures(&mut self) -> Result<(), DigitalRunError> {
        if let Some((name, error)) = self.store.take_resolver_failure() {
            return Err(DigitalRunError::Evaluation {
                process: format!("the resolution function `{name}` of a nettype"),
                error,
            });
        }
        if let Some((index, error)) = self.store.take_expression_error() {
            return Err(DigitalRunError::Evaluation {
                process: self.describe(index),
                error,
            });
        }
        Ok(())
    }

    /// Only captures subscribed to the changed signal are visited. A capture
    /// sees changes after registration, including later writes in its creator's
    /// current activation; earlier transitions in the same batch are excluded.
    fn dispatch_event_captures(&mut self, transition: &SignalTransition) {
        let mut candidates = std::mem::take(&mut self.event_candidates);
        candidates.extend(
            self.event_waiters[usize::from(transition.signal)]
                .range(..transition.sequence)
                .copied(),
        );
        for id in &candidates {
            let capture = self
                .event_updates
                .get_mut(id)
                .expect("indexed event capture");
            let satisfied = match &transition.values {
                TransitionValues::FourState { previous, next } => {
                    any_term_is_satisfied(&capture.terms, transition.signal, previous, next)
                }
                TransitionValues::Real { previous, next } => {
                    any_real_term_is_satisfied(&capture.terms, transition.signal, *previous, *next)
                }
            };
            if satisfied && capture.remaining.consume() {
                let capture = self.event_updates.remove(id).unwrap();
                for term in &capture.terms {
                    if self.event_waiters[usize::from(term.signal)].remove(id) {
                        self.store.unwatch(term.signal, 1);
                    }
                }
                self.store.release_event_capture(capture);
            }
        }
        candidates.clear();
        self.event_candidates = candidates;
    }

    /// Place one activation for a process in the kernel.
    ///
    /// Scheduled as a superseding event so that a process which two changes
    /// make ready in one delta wakes once, which is what a sensitivity list
    /// means: the process runs because something it waits on moved, not once
    /// per thing that moved. Supersession is per driver and a process is its
    /// own driver, so this never touches another process's activation.
    fn queue(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        self.queue_thread(index, tick)
    }

    /// Start a forked child of `parent` at `start`, in the lowest free slot.
    fn spawn(&mut self, parent: usize, start: DigitalResumeState) -> usize {
        let process = self.slots[parent].process;
        let slot = ProcessSlot {
            parent: Some(parent),
            resume: Some(start),
            ..ProcessSlot::start(process)
        };
        if let Some(index) = self.free_threads.pop_first() {
            self.effects.detach_violations(index);
            self.slots[index] = slot;
            return index;
        }
        let index = self.slots.len();
        self.intern_thread_target(process, index);
        self.slots.push(slot);
        index
    }

    /// Give the forked thread in slot `index`, the next new slot, its kernel
    /// target. Slots keep their target once freed, so a restore re-interns
    /// every child slot's target in slot order and gets the same identities.
    fn intern_thread_target(&mut self, process: usize, index: usize) {
        let plan_process = &self.plan.processes[process];
        let id = self.scheduler.intern_target(EventTarget {
            node_id: index,
            port_name: driven_signal_name(&self.plan, process),
            driver_index: 0,
            instance: format!(
                "{}#{} thread {index}",
                plan_process.kind.keyword(),
                usize::from(plan_process.id)
            ),
        });
        if self.process_of_target.len() <= usize::from(id) {
            self.process_of_target
                .resize(usize::from(id) + 1, usize::MAX);
        }
        self.process_of_target[usize::from(id)] = index;
        self.targets.push(id);
    }

    /// A forked child ended: free its slot, and resume its parent at the join
    /// once the last child has ended (section 9.8.2).
    fn end_child(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        let parent = self.slots[index].parent.take();
        self.slots[index].status = ProcessStatus::Finished;
        self.slots[index].resume = None;
        self.free_threads.insert(index);
        let Some(parent) = parent else {
            return Ok(());
        };
        let waiting = &mut self.slots[parent].children;
        *waiting = waiting.saturating_sub(1);
        if *waiting == 0 && self.slots[parent].status == ProcessStatus::AwaitingJoin {
            self.queue(parent, tick)?;
        }
        Ok(())
    }

    fn queue_thread(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        if matches!(self.slots[index].status, ProcessStatus::Finished) {
            return Ok(());
        }
        self.slots[index].status = ProcessStatus::Queued;
        let at = self.instant_of(tick);
        self.scheduler.schedule_id_superseding_at(
            at,
            SchedulerRegion::Active,
            self.targets[index],
            EventValue::Digital(DigitalValue::default()),
        );
        Ok(())
    }

    /// Only an event or wait resumption flushes a process's pending
    /// violations. A #0 delay, fork join or analog sample is not one.
    fn queue_event_resume(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        self.effects.flush_violations(index);
        self.queue_ready(index, tick)
    }

    fn queue_ready(&mut self, index: usize, tick: u64) -> Result<(), DigitalRunError> {
        if let Some(ready) = self.analog_ready.as_mut() {
            let slot = &mut self.slots[index];
            slot.status = ProcessStatus::Queued;
            if !slot.analog_queued {
                slot.analog_queued = true;
                ready.push(self.targets[index]);
            }
            Ok(())
        } else {
            self.queue(index, tick)
        }
    }

    /// Subscribe a process to every net its sensitivity list names.
    fn subscribe(&mut self, index: usize, terms: &[DigitalSensitivityTerm]) {
        for term in terms {
            let net = usize::from(term.signal);
            let Some(list) = self.waiters.get_mut(net) else {
                continue;
            };
            if let Err(position) = list.binary_search(&index) {
                list.insert(position, index);
                self.store.watch(term.signal);
            }
        }
    }

    /// Preserve subscription order, including when the reverse scheduler
    /// visited the slots from the tail.
    fn compact_waiters(&mut self, net: usize) {
        let list = &mut self.waiters[net];
        let before = list.len();
        list.retain(|&index| matches!(self.slots[index].status, ProcessStatus::AwaitingEvent(_)));
        let left = before - list.len();
        self.store.unwatch(DigitalSignalId::from(net), left);
    }

    /// A disable outside dispatch removes a single subscription immediately.
    fn unsubscribe(&mut self, index: usize) {
        let mut left = Vec::new();
        self.release_subscription(index, |net, list| {
            if let Ok(position) = list.binary_search(&index) {
                list.remove(position);
                left.push(net);
            }
        });
        for net in left {
            self.store.unwatch(DigitalSignalId::from(net), 1);
        }
    }

    /// Detach a slot, returning its terms to interpreter scratch. Dispatch
    /// batches list edits so waking N subscribers does not shift N tails.
    fn release_subscription(
        &mut self,
        index: usize,
        mut detach: impl FnMut(usize, &mut Vec<usize>),
    ) {
        if !matches!(self.slots[index].status, ProcessStatus::AwaitingEvent(_)) {
            return;
        }
        let ProcessStatus::AwaitingEvent(terms) =
            std::mem::replace(&mut self.slots[index].status, ProcessStatus::Queued)
        else {
            unreachable!("the status was just matched as awaiting an event");
        };
        for term in &terms {
            let net = usize::from(term.signal);
            let Some(list) = self.waiters.get_mut(net) else {
                continue;
            };
            detach(net, list);
        }
        #[cfg(digital_kernels)]
        self.kernels.recycle_terms(terms);
        #[cfg(not(digital_kernels))]
        self.scratch.recycle_terms(terms);
    }

    /// Refuse the step if one of `threads`, each about to run in it, can only
    /// ever wait on `#0` again: it holds the time step open forever. The
    /// graph says so as soon as the step looks suspicious.
    fn refuse_zero_delay_loop(
        &self,
        tick: u64,
        resumptions: u32,
        threads: impl IntoIterator<Item = usize>,
    ) -> Result<(), DigitalRunError> {
        for index in threads {
            let Some(slot) = self.slots.get(index) else {
                continue;
            };
            let (Some(resume), Some(process)) =
                (&slot.resume, self.plan.processes.get(slot.process))
            else {
                continue;
            };
            let function = match resume.routine() {
                Some(routine) => match self.plan.routine(routine) {
                    Some(routine) => &routine.function,
                    None => continue,
                },
                None => &process.function,
            };
            let trapped = blocks_without_progress(function, DigitalProgress::AdvancesTime);
            if trapped
                .get(usize::from(resume.block()))
                .copied()
                .unwrap_or(false)
            {
                return Err(DigitalRunError::ZeroDelayForever {
                    process: self.describe(index),
                    tick,
                    resumptions,
                });
            }
        }
        Ok(())
    }

    /// A process, as a diagnostic names it: its keyword and ordinal, its kind
    /// and the file and line it was written on ([`process_label`]).
    fn describe(&self, index: usize) -> String {
        let process = self.slots.get(index).map_or(index, |slot| slot.process);
        self.plan
            .processes
            .get(process)
            .map(|process| process_label(process, usize::from(process.id)))
            .unwrap_or_else(|| format!("#{index}"))
    }
}

/// The name an oscillation diagnostic should print for one process.
///
/// A continuous assignment is named by the net it drives, which is what an
/// author looking at `assign a = ~a;` needs to see. A procedural process has no
/// single driven net, so it is named by its kind.
fn driven_signal_name(plan: &CanonicalDigitalPlan, index: usize) -> String {
    let Some(process) = plan.processes.get(index) else {
        return "process".to_string();
    };
    if process.kind != DigitalProcessKind::ContinuousAssign {
        return "process".to_string();
    }
    plan.drivers
        .iter()
        .find(|driver| driver.process == process.id)
        .map(|driver| signal_name(plan, driver.id.signal))
        .unwrap_or_else(|| "process".to_string())
}
