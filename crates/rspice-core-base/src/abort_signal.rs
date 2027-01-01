//! Abort Signal for Long-Running Simulations
//!
//! This module provides a cooperative cancellation mechanism for simulations.
//! Commercial SPICE simulators like Cadence Spectre support simulation abort
//! to allow users to stop long-running analyses without killing the process.
//!
//! # Architecture
//!
//! The [`AbortSignal`] trait provides a clean abstraction that:
//! - Keeps the engine independent of UI threading primitives
//! - Enables easy testing with mock abort signals
//! - Allows different abort implementations (atomic, channel-based, etc.)
//!
//! # Bounded-polling policy
//!
//! Cancellation latency is a contract, not a best effort: a caller that
//! requests a stop must observe it within a bounded amount of solver work,
//! whatever the deck does. Every long-running loop therefore polls on a fixed
//! stride rather than at whatever boundary happened to be convenient:
//!
//! - Natural per-point boundaries — each frequency, sweep point, Monte Carlo
//!   trial, `.STEP`/`.TEMP` coordinate, transform bin, or serialized record —
//!   are polled every iteration or on a small fixed stride.
//! - Inner Newton-Raphson iterations *are* polled, every
//!   `ABORT_CHECK_INTERVAL` (16) iterations, and so is the transient
//!   step-attempt loop. A stiff deck can spend minutes inside one timepoint's
//!   Newton solve; leaving that loop unpolled made the observable latency
//!   unbounded, which is why the older "never poll inside Newton" rule was
//!   removed.
//! - Nothing polls per residual evaluation or per matrix entry. The stride is
//!   chosen so the check is far cheaper than the work between two checks
//!   while still bounding latency by a countable number of iterations.
//!
//! [`CountingAbort`] exists to hold this
//! to an exact number: a test sets a poll threshold, runs the analysis, and
//! asserts both that the analysis stopped and at which poll it did so.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod model_control;
#[doc(hidden)]
pub use model_control::ModelRunSignal;
pub use model_control::{
    ModelFinish, ModelFinishPoint, ModelFinishSource, ModelFinishTask, ModelRunControl,
    SimulationOutcome,
};

//=============================================================================
// TransientSample - the observation payload
//=============================================================================

/// One digital net's committed value, as the XSPICE event code that encodes it.
///
/// The code is what `xspice::digital::DigitalValue::event_code` produces:
/// 0..=11 are the level (0, 1, X) within a strength band, in the order strong,
/// resistive, high-Z, undetermined; 12 is the disconnected state. It is the
/// encoding every consumer downstream of this hook already speaks — the result
/// document tags event points with it, the GUI's worker contract carries it,
/// and the evidence type it lands in bounds itself by the same 12.
///
/// The hook publishes the code rather than the four-state value because this
/// module is a layer-0 leaf: the abort layer sits below the analyses, so it may
/// not name a type owned by the XSPICE subsystem nine layers above it. A `u8`
/// with a documented encoding is the part of that type this boundary needs, and
/// the newtype is what keeps it from being read as a level, an index, or a
/// count at the call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct DigitalEventCode(pub u8);

/// One digital bus, as the live sample hook publishes it.
///
/// A bus records nothing of its own: it says which of the nodes in
/// `digital_values` belong together, in which order. The members are
/// [`crate::NodeId`]s rather than names for the same reason `digital_values`
/// is keyed by one — this module is a layer-0 leaf, the ids are what the
/// sample already carries, and `node_names[node_id - 1]` resolves either.
///
/// `members` is in *declaration* order: the declared MSB first, the declared
/// LSB last, whichever way `msb`/`lsb` run. Reading the bus at the reported
/// time means taking each member's value out of `digital_values` in that
/// order; a member absent from `digital_values` has not been observed yet.
///
/// The bounds are `i64` because a declared range may run either way and may be
/// negative. This type carries no rendering: a consumer that wants
/// `name[msb:lsb]` builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransientDigitalBus {
    /// Bus name, without any range suffix.
    pub name: String,
    /// Declared most significant index.
    pub msb: i64,
    /// Declared least significant index.
    pub lsb: i64,
    /// Member node ids in declaration order, declared MSB first.
    pub members: Vec<crate::NodeId>,
    /// The numeric interpretation declared for these bits, if any.
    pub coding: crate::event_net::WordCoding,
    /// Declared packed fields and enum encodings over the original member bits.
    pub layout: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
}

/// An accepted event change on its own physical time axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransientEventChange {
    pub time: crate::Value,
    pub node: crate::NodeId,
    pub value: TransientEventValue,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransientEventValue {
    Digital(DigitalEventCode),
    Real(crate::Value),
}

/// One accepted transient sample, borrowed from the running analysis.
///
/// The analog half is the row the engine just wrote to its result sink: the
/// saved node voltages and branch currents of this point, gathered into a
/// buffer the engine reuses. A hook sees the point being accepted, never the
/// whole waveform; a consumer that wants history keeps its own.
///
/// This is a view, not a copy. The engine names it instead of handing over its
/// own result type both because the abort layer sits below the analyses and
/// because borrowing is what keeps the hook inert: a non-interactive run pays
/// no allocation to report a sample nobody reads.
///
/// # Resolving an event node's name
///
/// The event slices are keyed by [`crate::NodeId`], the netlist node number,
/// where ground is zero and never appears. `node_names` is the whole node
/// table, so `node_names[node_id - 1]` is the name of the node an event value
/// belongs to — the same arithmetic the result recorder does on its way into
/// `digital_traces`. No second table and no lookup allocation is needed.
#[derive(Debug, Clone, Copy)]
pub struct TransientSample<'a> {
    /// Newly retained event points, including changes between analog samples.
    /// `Some` is authoritative, even when empty. It respects output retention;
    /// `None` denotes a legacy endpoint-only producer. Rejected trials never
    /// appear here. The first sample contains the retained initial values.
    pub event_changes: Option<&'a [TransientEventChange]>,
    /// The accepted time of this sample.
    pub time: crate::Value,
    /// The time of this run segment's first accepted sample.
    pub start: crate::Value,
    /// Accepted samples this run segment has recorded, this one included.
    pub points: usize,
    /// The whole node table: `node_names[i]` is node index `i`, node `i + 1`.
    pub node_names: &'a [String],
    /// The whole branch table, indexed like [`TransientRow::current_branches`].
    pub branch_names: &'a [String],
    /// This sample's saved analog values. A node or branch output retention
    /// left out has no value here.
    pub row: TransientRow<'a>,
    /// Cumulative accepted current-impulse histories for this run segment.
    /// Consumers can track per-owner suffixes to publish only new events.
    /// Charge values are in coulombs and never form part of `branch_currents`.
    /// `None` means unavailable/unrecorded history; a resume does not replay past events.
    /// Coverage belongs to individual traces, not to the optional section.
    pub current_impulses: Option<&'a [crate::CurrentImpulseTrace]>,
    /// Accepted singular voltage observations, independent of finite samples.
    pub voltage_impulses: Option<&'a [crate::VoltageImpulseTrace]>,
    /// Committed digital event state at this accepted time, as
    /// [`DigitalEventCode`]s sorted by node id.
    ///
    /// This is the whole committed event state, not a delta: every digital
    /// node the deck has carries its current value at every accepted point.
    /// The value is final for this time — the engine records the same one into
    /// `digital_traces` — so a live consumer never has to wait for a later
    /// step to learn what happened at this one.
    ///
    /// Empty when the deck has no digital event nodes, and empty for every
    /// point of a run whose `.OPTIONS`/`.CONTROL` turned event tracing off.
    ///
    /// Unlike the waveform columns above, this is not filtered by output
    /// retention: a node that `.SAVE` excluded from `digital_traces` is still
    /// reported here. A consumer that wants trace parity filters by name.
    pub digital_values: &'a [(crate::NodeId, DigitalEventCode)],
    /// Buses declared over the nodes in `digital_values`, in declaration
    /// order.
    ///
    /// This is run-constant: a bus is a declaration, not a sample, so the same
    /// table is reported at every accepted point of a run and a consumer that
    /// reads it once need not read it again. It is not filtered by output
    /// retention, for the same reason `digital_values` is not.
    ///
    /// Empty when the elaborated run declares no digital bus.
    pub digital_buses: &'a [TransientDigitalBus],
    /// Committed real-valued event values at this accepted time, sorted by
    /// node id.
    ///
    /// The real event nets carry the same guarantees as `digital_values`:
    /// whole committed state, final for this time, unfiltered by retention,
    /// empty when the deck has no real event nodes or event tracing is off.
    pub real_values: &'a [(crate::NodeId, crate::Value)],
}

/// The saved analog values of one accepted transient sample: the row the
/// engine writes to its result sink.
///
/// A row is the saved node voltages in node order, then the saved branch
/// currents in branch order. `voltage_nodes` and `current_branches` say which
/// node and branch each value belongs to; both are run-constant and ascending.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransientRow<'a> {
    /// Saved voltages, then saved currents.
    pub values: &'a [crate::Value],
    /// The node index (`node_names` position) of each of the first
    /// `voltage_nodes.len()` values.
    pub voltage_nodes: &'a [usize],
    /// The branch index (`branch_names` position) of each value after them.
    pub current_branches: &'a [usize],
}

impl<'a> TransientRow<'a> {
    /// Each saved node voltage, as (node index, volts), in node order.
    pub fn node_voltages(&self) -> impl Iterator<Item = (usize, crate::Value)> + 'a {
        self.voltage_nodes
            .iter()
            .copied()
            .zip(self.values.iter().copied())
    }

    /// Each saved branch current, as (branch index, amperes), in branch order.
    pub fn branch_currents(&self) -> impl Iterator<Item = (usize, crate::Value)> + 'a {
        let currents = self.values.get(self.voltage_nodes.len()..).unwrap_or(&[]);
        self.current_branches
            .iter()
            .copied()
            .zip(currents.iter().copied())
    }

    /// The voltage of node index `node`, when the run saves it.
    pub fn node_voltage(&self, node: usize) -> Option<crate::Value> {
        let slot = self.voltage_nodes.binary_search(&node).ok()?;
        self.values.get(slot).copied()
    }

    /// The current of branch index `branch`, when the run saves it.
    pub fn branch_current(&self, branch: usize) -> Option<crate::Value> {
        let slot = self.current_branches.binary_search(&branch).ok()?;
        self.values.get(self.voltage_nodes.len() + slot).copied()
    }
}

//=============================================================================
// AbortReason - why a signal fired
//=============================================================================

/// Why an [`AbortSignal`] is aborted.
///
/// The distinction is not cosmetic: a cancelled run is one an operator stopped
/// and may simply restart, while an expired budget is a workload that needs a
/// larger budget or a smaller deck. Frontends map the two to different exit
/// codes, exception classes, and wire failure codes.
///
/// The reason is not published as its own wire string: it selects which
/// `SimulationError` variant a stop becomes, and that error's code
/// and category are what every surface reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbortReason {
    /// A caller asked the run to stop.
    Cancelled,
    /// A wall-clock or deadline budget expired.
    TimeLimit,
}

impl AbortReason {
    /// What a stop becomes for this reason: `cancelled` when a caller asked
    /// the run to stop, `time_limit` when its budget expired.
    ///
    /// The match is here, beside the enum, because it is exhaustive only
    /// here: a reason added later fails to compile until this names it, and
    /// then every caller until it says what that reason becomes.
    #[doc(hidden)]
    pub fn select<T>(self, cancelled: T, time_limit: T) -> T {
        match self {
            Self::Cancelled => cancelled,
            Self::TimeLimit => time_limit,
        }
    }
}

/// The stage a run has reached, as the engine reports it on entering it, for a host to say what
/// the run is doing while it waits: flattening a hierarchy and building a million devices take
/// long enough to need naming before the first solve reports any progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnginePhase {
    /// Expanding subcircuit instances into the devices they hold.
    Flattening,
    /// Building the circuit of `devices` flattened devices.
    Preparing { devices: usize },
    /// Solving the DC operating point.
    OperatingPoint,
    /// The requested analysis itself: entered once the circuit is built, and again once an
    /// analysis that solves an operating point first has solved it (a transient's stepping, whose
    /// progress the engine then reports).
    Analysis,
    /// Gathering the results once the analysis has run to its end: what a host reads back of
    /// what the run stored, its measurements and its spectra.
    Finishing,
    /// `done` of the `trials` trials of a Monte Carlo study are solved: said at its start and
    /// again after each trial, whose own stages are not reported.
    Trials { done: usize, trials: usize },
}

//=============================================================================
// AbortSignal Trait
//=============================================================================

/// Trait for checking abort signals during long-running simulation operations.
///
/// This abstraction allows the simulation engine to be:
/// - Testable without threading dependencies
/// - Flexible in abort mechanism (atomic, channel, mock, etc.)
/// - Independent of the UI layer
///
/// # Implementors
///
/// - [`NoAbort`]: Never aborts (for tests and non-cancellable runs)
/// - [`AtomicAbort`]: Atomic bool-based abort (for thread-safe UI integration)
/// - [`ImmediateAbort`]: Always aborts (for testing abort paths)
pub trait AbortSignal: Send + Sync {
    /// Model completion belongs to the current run, independently of user
    /// cancellation. Wrappers must forward this borrowed scope when present.
    fn model_control(&self) -> Option<&ModelRunControl> {
        None
    }

    /// Check if an abort has been requested.
    ///
    /// Returns `true` if the simulation should stop immediately.
    /// Implementations must be thread-safe and lock-free for performance.
    fn is_aborted(&self) -> bool;

    /// Why this signal aborts.
    ///
    /// The engine's inner loops raise a reason-free stop because they cannot
    /// know whether the flag was set by an operator or by an expired budget.
    /// Only the signal's owner knows, so a deadline-backed implementation
    /// overrides this and the surface that owns the signal re-labels the
    /// error once at its boundary. The default is caller cancellation, which
    /// is what an interactive stop flag means.
    fn abort_reason(&self) -> AbortReason {
        AbortReason::Cancelled
    }

    /// Observe analysis progress as a completed fraction in `[0, 1]`.
    ///
    /// The engine reports at the same low cadence it polls for aborts, so
    /// implementations may update UI state directly. The default ignores
    /// progress, keeping existing implementors unchanged.
    fn observe_progress(&self, _fraction: f64) {}

    /// Observe the run entering `phase`. The default ignores it, as it does progress.
    fn observe_phase(&self, _phase: EnginePhase) {}

    /// Observe one fully accepted transient sample.
    ///
    /// This hook runs once per accepted time point, after everything that
    /// point contributes — waveform columns and committed event state alike —
    /// has been recorded into the analysis result. Rejected Newton or timestep
    /// attempts never cross this boundary. The default is intentionally inert
    /// so non-interactive engine users pay no allocation or transport cost.
    fn observe_transient_sample(&self, _sample: TransientSample<'_>) {}

    /// Whether [`observe_transient_sample`](Self::observe_transient_sample) does anything here.
    ///
    /// The engine asks once a run, and puts no samples together for a signal that says it
    /// ignores them: on a small circuit that is a noticeable part of a step. Wrappers must
    /// forward the question with the hook.
    fn observes_transient_samples(&self) -> bool {
        true
    }
}

//=============================================================================
// NoAbort - Default No-Op Implementation
//=============================================================================

/// A no-op abort signal that never aborts.
///
/// Use this for:
/// - Unit tests that don't need abort functionality
/// - Non-interactive batch simulations
/// - Backward compatibility with existing engine APIs
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAbort;

impl AbortSignal for NoAbort {
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        false
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }
}

//=============================================================================
// ImmediateAbort - Test Helper
//=============================================================================

/// An abort signal that always returns true.
///
/// Useful for testing that abort paths are correctly implemented.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImmediateAbort;

impl AbortSignal for ImmediateAbort {
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        true
    }
}

//=============================================================================
// AtomicAbort - Thread-Safe Implementation
//=============================================================================

/// Thread-safe abort signal using atomic operations.
///
/// This is the primary implementation for UI integration where the abort
/// flag is set from a UI thread and checked from a simulation thread.
#[derive(Debug, Default)]
pub struct AtomicAbort {
    aborted: AtomicBool,
}

impl AtomicAbort {
    /// Create a new abort signal in the non-aborted state.
    #[inline]
    pub fn new() -> Self {
        Self {
            aborted: AtomicBool::new(false),
        }
    }

    /// Request abort of the simulation.
    ///
    /// This is typically called from the UI thread when the user clicks stop.
    /// Uses `SeqCst` ordering for maximum visibility across threads.
    #[inline]
    pub fn set(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    /// Clear the abort flag.
    ///
    /// Call this before starting a new simulation to reset state.
    #[inline]
    pub fn clear(&self) {
        self.aborted.store(false, Ordering::SeqCst);
    }
}

impl AbortSignal for AtomicAbort {
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }
}

/// Share one flag across threads without borrowing it.
impl AbortSignal for Arc<AtomicAbort> {
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }
}

/// Drive aborts from a plain `std` atomic a frontend already owns.
impl AbortSignal for Arc<AtomicBool> {
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        self.load(Ordering::SeqCst)
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }
}

/// Forward through a borrow so `&dyn AbortSignal` satisfies the trait too.
impl<T: AbortSignal + ?Sized> AbortSignal for &T {
    fn model_control(&self) -> Option<&ModelRunControl> {
        (*self).model_control()
    }
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        (*self).is_aborted()
    }

    fn abort_reason(&self) -> AbortReason {
        (*self).abort_reason()
    }

    fn observe_progress(&self, fraction: f64) {
        (*self).observe_progress(fraction);
    }

    fn observe_phase(&self, phase: EnginePhase) {
        (*self).observe_phase(phase);
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        (*self).observe_transient_sample(sample);
    }

    fn observes_transient_samples(&self) -> bool {
        (*self).observes_transient_samples()
    }
}

/// Accept an owned, type-erased signal.
impl AbortSignal for Box<dyn AbortSignal + '_> {
    fn model_control(&self) -> Option<&ModelRunControl> {
        self.as_ref().model_control()
    }
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        self.as_ref().is_aborted()
    }

    fn abort_reason(&self) -> AbortReason {
        self.as_ref().abort_reason()
    }

    fn observe_progress(&self, fraction: f64) {
        self.as_ref().observe_progress(fraction);
    }

    fn observe_phase(&self, phase: EnginePhase) {
        self.as_ref().observe_phase(phase);
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        self.as_ref().observe_transient_sample(sample);
    }

    fn observes_transient_samples(&self) -> bool {
        self.as_ref().observes_transient_samples()
    }
}

/// Accept a shared, type-erased signal.
impl AbortSignal for Arc<dyn AbortSignal + '_> {
    fn model_control(&self) -> Option<&ModelRunControl> {
        self.as_ref().model_control()
    }
    #[inline(always)]
    fn is_aborted(&self) -> bool {
        self.as_ref().is_aborted()
    }

    fn abort_reason(&self) -> AbortReason {
        self.as_ref().abort_reason()
    }

    fn observe_progress(&self, fraction: f64) {
        self.as_ref().observe_progress(fraction);
    }

    fn observe_phase(&self, phase: EnginePhase) {
        self.as_ref().observe_phase(phase);
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        self.as_ref().observe_transient_sample(sample);
    }

    fn observes_transient_samples(&self) -> bool {
        self.as_ref().observes_transient_samples()
    }
}

//=============================================================================
// CountingAbort - Test Helper for Verification
//=============================================================================

/// An abort signal that counts check invocations before aborting.
///
/// The first `threshold` polls report "keep going"; poll number
/// `threshold + 1` is the first that reports an abort. That makes the
/// iteration bound of an analysis exactly measurable: run it under a
/// `CountingAbort`, then assert both that it stopped and that
/// [`count`](Self::count) equals the poll at which it should have noticed.
/// A run that keeps working past its cancellation shows up as a poll count
/// larger than `threshold + 1`; one that never polls at all shows up as
/// `threshold`-or-fewer polls with a successful result.
#[derive(Debug)]
pub struct CountingAbort {
    /// Number of checks answered "not aborted" before the first abort.
    threshold: usize,
    /// Number of checks performed so far.
    count: std::sync::atomic::AtomicUsize,
}

impl CountingAbort {
    /// Create a counting abort whose `threshold + 1`-th poll is the first to
    /// report an abort.
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold,
            count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Total number of polls performed so far.
    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// The exact one-based poll index at which cancellation was first
    /// reported, or `None` when the signal never reached its threshold.
    ///
    /// With a threshold of `n`, an analysis that stops the instant it is told
    /// to leaves `count() == n + 1`, so `observed_at() == Some(n + 1)` and
    /// `polls_after_abort` is zero.
    pub fn observed_at(&self) -> Option<usize> {
        (self.count() > self.threshold).then_some(self.threshold + 1)
    }

    /// Number of polls performed after cancellation was first reported.
    ///
    /// Zero means the analysis returned without polling again, which is the
    /// contract every bounded loop is held to.
    #[cfg(any(test, feature = "test-support"))]
    pub fn polls_after_abort(&self) -> usize {
        self.count().saturating_sub(self.threshold + 1)
    }
}

impl AbortSignal for CountingAbort {
    fn is_aborted(&self) -> bool {
        let previous = self.count.fetch_add(1, Ordering::SeqCst);
        previous >= self.threshold
    }
}

//=============================================================================
// AbortReader - cancellable, optionally capped stream reads
//=============================================================================

/// Wraps a [`Read`] so a cancellation request interrupts a long read, with an
/// optional hard cap on how many bytes may be produced.
///
/// Reading a model library, a Verilog-A source tree, or a cache record is
/// unbounded work driven by authored input, so it has to observe cancellation
/// like any solver loop. It cannot use the solver's stride: one `read` call
/// can be arbitrarily slow, so this polls once per call, which is the finest
/// boundary a reader has.
///
/// A cancelled read and a read that would exceed `byte_cap` fail with
/// [`io::ErrorKind::Other`]. Both are indistinguishable from an ordinary I/O
/// failure once a decoder such as `serde_json` has wrapped them, so callers
/// that need to tell the two apart — and tell either apart from malformed
/// content — inspect [`was_cancelled`](Self::was_cancelled) and
/// [`exceeded_cap`](Self::exceeded_cap) afterwards.
///
/// Cancellation deliberately does not use [`io::ErrorKind::Interrupted`]:
/// standard readers retry that kind, including `Read::bytes` used by JSON
/// decoders. A persistent cancellation would otherwise spin forever.
/// Higher-level APIs may translate `was_cancelled()` back to their own
/// cancellation error after the stream operation returns.
/// Once cancelled or over its cap, the reader rejects subsequent nonempty
/// reads without consuming more input or polling the signal again.
pub struct AbortReader<'a, R> {
    inner: R,
    abort: &'a dyn AbortSignal,
    message: &'static str,
    byte_cap: Option<usize>,
    bytes_read: usize,
    cancelled: bool,
    exceeded: bool,
}

impl<'a, R> AbortReader<'a, R> {
    /// Poll `abort` before each read, with no byte cap of this reader's own.
    ///
    /// Use this when an outer helper already enforces the size limit.
    pub fn new(inner: R, abort: &'a dyn AbortSignal, message: &'static str) -> Self {
        Self {
            inner,
            abort,
            message,
            byte_cap: None,
            bytes_read: 0,
            cancelled: false,
            exceeded: false,
        }
    }

    /// Poll `abort` before each read and refuse to produce more than
    /// `byte_cap` bytes.
    ///
    /// A stream that ends exactly at the cap succeeds; one byte more fails.
    pub fn with_byte_cap(
        inner: R,
        abort: &'a dyn AbortSignal,
        message: &'static str,
        byte_cap: usize,
    ) -> Self {
        Self {
            byte_cap: Some(byte_cap),
            ..Self::new(inner, abort, message)
        }
    }

    /// Whether a read failed because cancellation was requested.
    pub const fn was_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Whether a read failed because the byte cap would have been exceeded.
    pub const fn exceeded_cap(&self) -> bool {
        self.exceeded
    }

    /// Bytes handed to the caller so far, saturating at [`usize::MAX`].
    pub const fn bytes_read(&self) -> usize {
        self.bytes_read
    }
}

impl<R: Read> Read for AbortReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.cancelled || (!self.exceeded && self.abort.is_aborted()) {
            self.cancelled = true;
            return Err(io::Error::other(self.message));
        }
        let Some(cap) = self.byte_cap else {
            let read = self.inner.read(buffer)?;
            self.bytes_read = self.bytes_read.saturating_add(read);
            return Ok(read);
        };

        let remaining = cap.saturating_sub(self.bytes_read);
        if remaining == 0 {
            // Distinguish "the stream ended exactly at the cap" from "the
            // stream is longer than the cap" by asking for one more byte.
            let mut probe = [0_u8; 1];
            if !self.exceeded && self.inner.read(&mut probe)? == 0 {
                return Ok(0);
            }
            self.exceeded = true;
            return Err(io::Error::other(format!(
                "{} exceeds the {cap} byte read limit",
                self.message
            )));
        }

        let readable = remaining.min(buffer.len());
        let read = self.inner.read(&mut buffer[..readable])?;
        self.bytes_read = self.bytes_read.saturating_add(read);
        Ok(read)
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_abort_reports_the_exact_poll_that_first_cancelled() {
        let abort = CountingAbort::new(3);
        assert_eq!(abort.observed_at(), None);
        for expected in 1..=3 {
            assert!(!abort.is_aborted());
            assert_eq!(abort.count(), expected);
            assert_eq!(abort.observed_at(), None);
        }
        assert!(abort.is_aborted());
        assert_eq!(abort.observed_at(), Some(4));
        assert_eq!(abort.polls_after_abort(), 0);

        assert!(abort.is_aborted());
        assert_eq!(abort.polls_after_abort(), 1);
    }

    #[test]
    fn counting_abort_with_zero_threshold_cancels_on_its_first_poll() {
        let abort = CountingAbort::new(0);
        assert!(abort.is_aborted());
        assert_eq!(abort.observed_at(), Some(1));
        assert_eq!(abort.polls_after_abort(), 0);
    }

    #[test]
    fn abort_reader_passes_bytes_through_until_cancellation() {
        let abort = CountingAbort::new(1);
        let mut reader = AbortReader::new(&b"abcdef"[..], &abort, "test stream");
        let mut first = [0_u8; 3];
        assert_eq!(reader.read(&mut first).expect("first read"), 3);
        assert_eq!(&first, b"abc");

        let error = reader
            .read(&mut first)
            .expect_err("the second read is cancelled");
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(reader.was_cancelled());
        assert!(!reader.exceeded_cap());
    }

    #[test]
    fn abort_reader_byte_cap_accepts_the_boundary_and_refuses_one_more() {
        let exact = CountingAbort::new(usize::MAX);
        let mut reader = AbortReader::with_byte_cap(&b"abcd"[..], &exact, "test stream", 4);
        let mut sink = Vec::new();
        reader
            .read_to_end(&mut sink)
            .expect("stream ends at the cap");
        assert_eq!(sink, b"abcd");
        assert_eq!(reader.bytes_read(), 4);
        assert!(!reader.exceeded_cap());

        let over = CountingAbort::new(usize::MAX);
        let mut reader = AbortReader::with_byte_cap(&b"abcde"[..], &over, "test stream", 4);
        let mut sink = Vec::new();
        let error = reader
            .read_to_end(&mut sink)
            .expect_err("one byte past the cap fails");
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(reader.exceeded_cap());
        assert!(!reader.was_cancelled());
    }

    #[test]
    fn abort_reader_reports_cancellation_before_the_cap() {
        let abort = ImmediateAbort;
        let mut reader = AbortReader::with_byte_cap(&b"abcd"[..], &abort, "test stream", 1);
        let mut sink = [0_u8; 4];
        let error = reader
            .read(&mut sink)
            .expect_err("cancellation precedes the cap");
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(reader.was_cancelled());
        assert!(!reader.exceeded_cap());
        assert_eq!(reader.bytes_read(), 0);
    }
}
