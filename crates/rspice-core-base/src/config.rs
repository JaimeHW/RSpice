//! Simulation configuration: what the engine was asked to do.
//!
//! `SimulationConfig` used to live in `engine`, which meant the circuit
//! store, the solver and the device models all had to reach *up* into the
//! orchestrator to read a tolerance or a dialect flag. Nothing about a
//! configuration struct requires the module that consumes it, so it sits
//! below everything that reads it and those references are downward.
//!
//! `NonlinearContinuationMode` came from `netlist::ast` for the same reason:
//! it is an `.OPTIONS` selector that configures a solve, not syntax the parser
//! produces for its own use.
//!
//! A setting whose meaning belongs to one subsystem is named here but defined
//! there — `IntegrationMethod` and `TransientLteReference` are the estimator's
//! own vocabulary, so they live in `numerics::integration` and this module
//! reaches down for them.
//!
//! Turning `.OPTIONS` text into one of these is a different job and stays in
//! `engine::config_resolver`, where the rest of elaboration lives.

use crate::Value;
use crate::numerics::integration::{
    TransientErrorControl, TransientLteReference, XYCE_DEFAULT_MIN_TIME_STEPS_BREAKPOINT,
    XYCE_DEFAULT_NLMAX, XYCE_DEFAULT_NLMIN,
};
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use thiserror::Error;

mod phase_timings;
pub use phase_timings::{PhaseTimingRecord, PhaseTimings};

/// A violated invariant in [`SimulationConfig`].
///
/// The fields are intentionally structured so service and language bindings
/// can report invalid configuration without parsing display strings.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum SimulationConfigError {
    /// A configured collection already exceeds its corresponding resource
    /// policy before simulation begins.
    #[error(transparent)]
    ResourceLimit(#[from] ResourceLimitError),
    /// A floating-point field did not satisfy its documented numeric domain.
    #[error("{field} must be {requirement}, got {value}")]
    InvalidValue {
        /// Configuration field name.
        field: &'static str,
        /// Rejected value.
        value: Value,
        /// Stable human-readable constraint.
        requirement: &'static str,
    },
    /// An iteration or similar count was zero.
    #[error("{field} must be greater than zero, got {value}")]
    InvalidCount {
        /// Configuration field name.
        field: &'static str,
        /// Rejected value.
        value: usize,
    },
    /// Xyce's nonlinear-iteration thresholds were reversed.
    #[error(
        "transient_timeint_nlmin ({nlmin}) must be less than or equal to transient_timeint_nlmax ({nlmax})"
    )]
    InvalidTransientIterationRange {
        /// Iteration count at or below which Xyce doubles the next step.
        nlmin: usize,
        /// Iteration count above which Xyce shrinks or reverses the step.
        nlmax: usize,
    },
    /// Xyce's transient integration-order bounds were reversed or unsupported.
    #[error(
        "transient_timeint_min_order ({min_order}) and transient_timeint_max_order ({max_order}) must each be 1 or 2, with MINORD <= MAXORD"
    )]
    InvalidTransientOrderRange {
        /// Minimum integration order.
        min_order: u8,
        /// Maximum integration order.
        max_order: u8,
    },
    /// The configured transient timestep bounds were reversed.
    #[error(
        "min_timestep ({min_timestep}) must be less than or equal to max_timestep ({max_timestep})"
    )]
    InvalidTimestepRange {
        /// Configured minimum timestep.
        min_timestep: Value,
        /// Configured maximum timestep.
        max_timestep: Value,
    },
    /// GMIN continuation was configured to move away from its target.
    #[error(
        "convergence_config.gmin_initial ({gmin_initial}) must be greater than or equal to convergence_config.gmin_target ({gmin_target})"
    )]
    InvalidGminRange {
        /// Starting conductance used by GMIN stepping.
        gmin_initial: Value,
        /// Final conductance target.
        gmin_target: Value,
    },
    /// The explicitly requested first transient step exceeds the hard maximum.
    #[error(
        "transient_initial_timestep ({initial_timestep}) must be less than or equal to max_timestep ({max_timestep})"
    )]
    InitialTimestepExceedsMaximum {
        /// Configured initial timestep.
        initial_timestep: Value,
        /// Configured maximum timestep.
        max_timestep: Value,
    },
    /// The XSPICE digital delay selector was outside its documented domain.
    #[error("digital_delay_type must be an integer from 0 through 3, got {0}")]
    InvalidDigitalDelayType(i64),
    /// A prescribed transient grid contained a non-finite or negative point.
    #[error("locked_time_grid[{index}] must be a finite, non-negative time, got {value}")]
    InvalidLockedTimeGridPoint {
        /// Zero-based point index.
        index: usize,
        /// Rejected time value.
        value: Value,
    },
    /// A prescribed transient grid was not strictly increasing.
    #[error(
        "locked_time_grid must be strictly increasing; point {index} ({value}) is not greater than point {previous_index} ({previous})"
    )]
    NonIncreasingLockedTimeGrid {
        /// Zero-based index of the rejected point.
        index: usize,
        /// Rejected time value.
        value: Value,
        /// Zero-based index of the preceding point.
        previous_index: usize,
        /// Preceding time value.
        previous: Value,
    },
}

// ============================================================================
// HDL runs
// ============================================================================

/// The analysis point an HDL output record belongs to.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum HdlPoint {
    Initialization,
    OperatingPoint,
    DcSweep { value: f64 },
    Transient { time: f64 },
}

/// The severity of an IEEE 1800-2017 section 20.10 severity task
/// (`$info`, `$warning`, `$error`, `$fatal`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum HdlSeverity {
    Info,
    Warning,
    Error,
    Fatal,
}

impl HdlSeverity {
    /// The word a rendering leads with.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Fatal => "Fatal",
        }
    }

    /// The task that reports at this severity, as it is written.
    pub const fn task(self) -> &'static str {
        match self {
            Self::Info => "$info",
            Self::Warning => "$warning",
            Self::Error => "$error",
            Self::Fatal => "$fatal",
        }
    }
}

/// Where an HDL output record goes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum HdlStream {
    /// `$display`, `$write`, `$strobe`, `$monitor` and their kin.
    Stdout,
    /// A write to the standard-error descriptor (`$fdisplay(32'h8000_0002,
    /// ...)`, IEEE 1364-2005 section 17.2.1); rendered on standard error.
    Stderr,
    /// A file a design opened (`$fdisplay`); written at commit.
    File { handle: u32, path: String },
    /// A severity task's message.
    Diagnostic { severity: HdlSeverity },
    /// `$finish(level)` or `$stop(level)` ended the run here; the text is empty
    /// and the origin names the call (IEEE 1364-2005 section 17.4).
    Finish { stop: bool, level: u8 },
}

/// The call an HDL output record came from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HdlOrigin {
    /// The hierarchical scope `%m` prints.
    pub scope: String,
    /// The source file the call was written in; empty when unknown.
    pub file: String,
    /// Its line, one-based; zero when unknown.
    pub line: u32,
    /// The deck card the call's module was written for, where RSpice wrote
    /// the module itself: a PSpice CONSTRAINT or PINDLY device. `file` and
    /// `line` are then the generated module's.
    #[serde(default)]
    pub card: Option<HdlCard>,
}

impl HdlOrigin {
    /// What a report of this call is called: a PSpice device's by what its
    /// check found, as "Setup time violated"; any other by its task, as
    /// "$warning".
    pub fn report_name(&self, severity: HdlSeverity) -> &'static str {
        match self.card.as_ref().and_then(|card| card.check) {
            Some(check) => check.headline(),
            None => severity.task(),
        }
    }
}

/// The deck card of a PSpice device whose checks or delays RSpice runs as a
/// module it wrote.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HdlCard {
    /// The device's name in the flattened deck, as `%m` prints it.
    pub device: String,
    /// The file that wrote the card; `None` for a deck read from memory.
    pub path: Option<String>,
    /// The card's line, one-based.
    pub line: u32,
    /// The device's check the report is from; `None` for a report no check
    /// made.
    #[serde(default)]
    pub check: Option<PspiceCheck>,
}

/// A check of a PSpice CONSTRAINT device, as a report states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PspiceCheck {
    /// SETUP_HOLD's setup time.
    Setup,
    /// SETUP_HOLD's hold time.
    Hold,
    /// SETUP_HOLD's release time.
    Release,
    /// WIDTH's minimum high or low time.
    Width,
    /// FREQ's minimum or maximum frequency.
    Frequency,
    /// A GENERAL condition.
    General,
}

impl PspiceCheck {
    const ALL: [Self; 6] = [
        Self::Setup,
        Self::Hold,
        Self::Release,
        Self::Width,
        Self::Frequency,
        Self::General,
    ];

    /// The letter that names the check at the head of a report of a module
    /// RSpice wrote, between two `\u{1}`.
    pub const fn letter(self) -> char {
        match self {
            Self::Setup => 's',
            Self::Hold => 'h',
            Self::Release => 'r',
            Self::Width => 'w',
            Self::Frequency => 'f',
            Self::General => 'g',
        }
    }

    /// The check [`Self::letter`] names.
    pub fn from_letter(letter: char) -> Option<Self> {
        Self::ALL.into_iter().find(|check| check.letter() == letter)
    }

    /// The rule a report is listed under: the CONSTRAINT section it is from.
    pub const fn rule(self) -> &'static str {
        match self {
            Self::Setup | Self::Hold | Self::Release => "PSPICE-SETUP-HOLD",
            Self::Width => "PSPICE-WIDTH",
            Self::Frequency => "PSPICE-FREQ",
            Self::General => "PSPICE-GENERAL",
        }
    }

    /// What a report found, in a few words.
    pub const fn headline(self) -> &'static str {
        match self {
            Self::Setup => "Setup time violated",
            Self::Hold => "Hold time violated",
            Self::Release => "Release time violated",
            Self::Width => "Minimum width violated",
            Self::Frequency => "Frequency out of range",
            Self::General => "Condition reported",
        }
    }
}

/// One accepted unit of HDL output.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HdlOutputRecord {
    pub point: HdlPoint,
    /// The design tick the call ran at.
    pub tick: u64,
    /// That tick in seconds.
    pub seconds: f64,
    pub stream: HdlStream,
    /// The formatted text, with the newline a `$display` appends.
    pub text: String,
    pub origin: HdlOrigin,
}

/// Receives HDL output as the run accepts it: a record produced by a trial
/// the solver later rejects is never delivered.
pub trait HdlOutputSink: Send + Sync + std::fmt::Debug {
    fn emit(&self, record: &HdlOutputRecord);
}

/// A sink that keeps the records, for a headless caller that reads them after
/// the run.
///
/// Bounded by text bytes. The record that would cross the bound is replaced
/// by one explicit truncation warning, and the output after it is dropped, so
/// an overflow is never silent and never unbounded. `$error` and `$fatal`
/// records outlast the bound, because they are the testbench's verdict: the
/// first 64 past it are kept whole and the rest are counted in one warning.
#[derive(Debug)]
pub struct HdlOutputCollector {
    limit: usize,
    state: std::sync::Mutex<HdlCollectorState>,
}

#[derive(Debug, Default)]
struct HdlCollectorState {
    records: Vec<HdlOutputRecord>,
    bytes: usize,
    truncated: bool,
    /// `$error` and `$fatal` records kept past the byte bound.
    errors_kept_past_bound: usize,
    /// The first error dropped past those, and how many were.
    dropped_errors: Option<(HdlOutputRecord, u64)>,
}

impl Default for HdlOutputCollector {
    fn default() -> Self {
        Self::bounded(Self::DEFAULT_MAX_BYTES)
    }
}

impl HdlOutputCollector {
    /// The default bound: 64 MiB of text.
    pub(crate) const DEFAULT_MAX_BYTES: usize = 64 << 20;
    /// How many `$error` and `$fatal` records past the byte bound are kept
    /// whole; later ones are only counted.
    const ERRORS_KEPT_PAST_BOUND: usize = 64;

    pub fn new() -> Self {
        Self::default()
    }

    /// A collector that keeps at most `max_bytes` of record text.
    pub(crate) fn bounded(max_bytes: usize) -> Self {
        Self {
            limit: max_bytes,
            state: Default::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HdlCollectorState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Take the records delivered so far, in delivery order. The byte bound
    /// covers the whole run; an overflow is marked by one truncation record,
    /// and errors dropped past it are counted in one record at the end.
    pub fn take(&self) -> Vec<HdlOutputRecord> {
        let mut state = self.state();
        if let Some((first, count)) = state.dropped_errors.take() {
            state.records.push(HdlOutputRecord {
                stream: HdlStream::Diagnostic {
                    severity: HdlSeverity::Warning,
                },
                text: if count == 1 {
                    "1 further error past the HDL output bound was dropped".to_owned()
                } else {
                    format!("{count} further errors past the HDL output bound were dropped")
                },
                ..first
            });
        }
        std::mem::take(&mut state.records)
    }
}

impl HdlOutputSink for HdlOutputCollector {
    fn emit(&self, record: &HdlOutputRecord) {
        let mut state = self.state();
        if !state.truncated {
            let bytes = state.bytes.saturating_add(record.text.len());
            if bytes <= self.limit {
                state.bytes = bytes;
                state.records.push(record.clone());
                return;
            }
            state.truncated = true;
            state.records.push(HdlOutputRecord {
                stream: HdlStream::Diagnostic {
                    severity: HdlSeverity::Warning,
                },
                text: format!(
                    "HDL output exceeded its {} byte bound here; later output other than errors was dropped",
                    self.limit
                ),
                ..record.clone()
            });
        }
        // A testbench whose transcript ran away still fails on its errors.
        if !matches!(
            record.stream,
            HdlStream::Diagnostic {
                severity: HdlSeverity::Error | HdlSeverity::Fatal
            }
        ) {
            return;
        }
        if state.errors_kept_past_bound < Self::ERRORS_KEPT_PAST_BOUND {
            state.errors_kept_past_bound += 1;
            state.records.push(record.clone());
        } else {
            state
                .dropped_errors
                .get_or_insert_with(|| (record.clone(), 0))
                .1 += 1;
        }
    }
}

/// Which value of a min:typ:max expression elaboration selects (IEEE
/// 1364-2005 section 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum HdlDelaySelect {
    Min,
    #[default]
    Typ,
    Max,
}

impl HdlDelaySelect {
    /// The spelling `.options hdl_delay_select` takes.
    #[doc(hidden)]
    pub fn parse(spelling: &str) -> Option<Self> {
        Some(match spelling.to_ascii_lowercase().as_str() {
            "min" => Self::Min,
            "typ" => Self::Typ,
            "max" => Self::Max,
            _ => return None,
        })
    }
}

/// Which tick an event crossing into the HDL from the XSPICE kernel wakes it
/// at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ForeignEventTick {
    /// The nearest tick, ties to the later: the rule Verilog-AMS LRM 2.4
    /// section 7.3.6.1 gives an analog event, so an XSPICE event and an A/D
    /// crossing at one instant reach the HDL at one tick.
    #[default]
    Nearest,
    /// The tick at or before the event, as ngspice-46's `d_cosim` delivers
    /// an input to Icarus: the shim advances the simulator by
    /// `(uint64_t)((vtime - vl_time) / tick_length)` ticks and only then
    /// writes the input (src/xspice/verilog/vpi.c, `next_advance_cb`).
    Floor,
}

/// Everything about a run that the HDL half of a design reads.
///
/// Every P2 option is here from the start, so a later lane changes behaviour
/// without changing configuration; an option whose behaviour has not arrived
/// is refused by [`SimulationConfig::validate`] when it is set away from its
/// default.
#[derive(Debug, Clone)]
pub struct HdlRunConfig {
    /// Receives accepted output records. `None` discards them.
    pub output: Option<std::sync::Arc<dyn HdlOutputSink>>,
    /// `$test$plusargs`/`$value$plusargs` sources, first match wins: the
    /// command line's `+name` tokens, then `.options hdl_plusargs`.
    pub plusargs: Vec<String>,
    /// `.options hdlseed`: the initial value of the design-global `$random`
    /// seed, and the root of every process's `$urandom` stream.
    pub seed: u32,
    /// The directory a relative HDL file path resolves against by default:
    /// the deck's own directory, supplied by the front end.
    pub deck_directory: Option<std::path::PathBuf>,
    /// `--hdl-run-dir` / `.options hdl_rundir`: an explicit run directory.
    pub run_directory: Option<std::path::PathBuf>,
    /// `--hdl-unrestricted-io`: let HDL writes leave the run directory.
    pub unrestricted_io: bool,
    /// `--hdl-delay-select` / `.options hdl_delay_select`.
    pub delay_select: HdlDelaySelect,
    /// How XSPICE events are delivered to the HDL time grid.
    pub foreign_event_tick: ForeignEventTick,
    /// `.options hdl_path_delays`: honour `specify` path delays.
    pub path_delays: bool,
    /// `.options hdl_timing_checks`: run `specify` timing checks.
    pub timing_checks: bool,
    /// `.options hdl_libmap`: a Verilog library map file.
    pub library_map: Option<std::path::PathBuf>,
    /// The run's record of the files its analyses opened for writing, so a
    /// later analysis appends where an earlier one wrote. The front end that
    /// starts a run makes one and gives it to every engine the run builds;
    /// `None` keeps one per engine, for the analyses that engine performs.
    pub run_files: Option<HdlRunFiles>,
}

/// The files a simulation run's analyses opened in a write mode that empties
/// them. LRM 2.4 section 9.5.1.1: "If a file is opened in a write mode in the
/// first analysis and reopened in that write mode in following analysis, then
/// content written from the following analyses shall be appended to the
/// content written during the previous analyses."
///
/// The run is what the user started: every analysis of a deck, every task of
/// a plan, every Run Set point, sweep coordinate and Monte Carlo trial. Each
/// analysis takes the next number from the record, and once an earlier
/// analysis has opened a path in a mode, every later open of that path in
/// that mode appends. Clones share one record; [`Default`] makes a new one.
///
/// It also records the files a deck's cards write whole, such as a `.WAVE`
/// file, so the last member of a sweep or Monte Carlo study keeps a file every
/// member names, however the members' solves interleave.
#[derive(Debug, Clone, Default)]
pub struct HdlRunFiles(std::sync::Arc<std::sync::Mutex<HdlRunFilesState>>);

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct HdlRunFilesState {
    /// How many analyses have taken a number.
    analyses: u64,
    /// Each path opened in a write mode that empties it: the mode's code, and
    /// the first analysis that opened it so.
    written: std::collections::BTreeMap<std::path::PathBuf, (u8, u64)>,
    /// Each file a deck's card wrote whole, and the member of the run's sweep
    /// or study that wrote it last.
    #[serde(default)]
    deck_files: std::collections::BTreeMap<std::path::PathBuf, u64>,
}

impl HdlRunFiles {
    fn state(&self) -> std::sync::MutexGuard<'_, HdlRunFilesState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The number of the run's next analysis: one past the analyses before it.
    #[doc(hidden)]
    pub fn next_analysis(&self) -> u64 {
        let mut state = self.state();
        state.analyses += 1;
        state.analyses
    }

    /// The analysis whose open of `path` in the mode coded `mode` the run
    /// counts as the first: `analysis` itself unless an earlier analysis
    /// opened the path in that mode. An open in another mode starts the path
    /// over.
    #[doc(hidden)]
    pub fn first_opened(&self, path: &std::path::Path, mode: u8, analysis: u64) -> u64 {
        let mut state = self.state();
        let first = state
            .written
            .entry(path.to_path_buf())
            .or_insert((mode, analysis));
        if first.0 != mode {
            *first = (mode, analysis);
        }
        first.1
    }

    /// Publish the file at `path` for the member `member` of the run's sweep
    /// or study, with `publish`, unless a later member has published it: a
    /// file every member names keeps the last member's, as LTspice keeps the
    /// last step's. The record is held while `publish` runs, so two members
    /// never publish one path at once. Returns whether it published.
    pub fn publish_deck_file<E>(
        &self,
        path: &std::path::Path,
        member: u64,
        publish: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut state = self.state();
        if state
            .deck_files
            .get(path)
            .is_some_and(|&last| last > member)
        {
            return Ok(false);
        }
        publish()?;
        state.deck_files.insert(path.to_path_buf(), member);
        Ok(true)
    }

    /// Take on what `other` recorded: a run's record after a task the
    /// browser worker ran on a copy of it.
    pub fn adopt(&self, other: &Self) {
        if !std::sync::Arc::ptr_eq(&self.0, &other.0) {
            let recorded = other.state().clone();
            *self.state() = recorded;
        }
    }
}

impl PartialEq for HdlRunFiles {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || {
            let mine = self.state().clone();
            mine == *other.state()
        }
    }
}

impl serde::Serialize for HdlRunFiles {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&*self.state(), serializer)
    }
}

impl<'de> serde::Deserialize<'de> for HdlRunFiles {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <HdlRunFilesState as serde::Deserialize>::deserialize(deserializer)
            .map(|state| Self(std::sync::Arc::new(std::sync::Mutex::new(state))))
    }
}

impl Default for HdlRunConfig {
    fn default() -> Self {
        Self {
            output: None,
            plusargs: Vec::new(),
            seed: 0,
            deck_directory: None,
            run_directory: None,
            unrestricted_io: false,
            delay_select: HdlDelaySelect::Typ,
            foreign_event_tick: ForeignEventTick::default(),
            path_delays: true,
            timing_checks: true,
            library_map: None,
            run_files: None,
        }
    }
}

/// Dialect-specific expression-function semantics, defined beside the
/// expression functions whose semantics it selects.
pub use rspice_veriloga_runtime::spice_expr::ExpressionDialect;

/// Broad SPICE compatibility policy for internal device-model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpiceDialect {
    /// Prefer RSpice's most accurate available evaluator per device.
    #[default]
    BestAvailable,
    /// Prefer ngspice-compatible evaluators where RSpice carries variants.
    Ngspice,
    /// Prefer Xyce-compatible evaluators where RSpice carries variants.
    Xyce,
}

/// Thermal and flicker equations for MOS levels 1, 2, 3 and 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MosNoiseModel {
    /// Use the model's NLEV selector, including NLEV=3 channel noise.
    #[default]
    Nlev,
    /// Xyce's fixed drain-current law, independent of NLEV.
    FixedCurrent,
}

/// Normalization for input-referred noise. Both choices keep the full AC
/// solution in the output and use the same device noise spectra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoiseReference {
    /// Transfer from a unit excitation at the named source alone.
    #[default]
    UnitSource,
    /// Use the actual differential AC output with all authored drives active.
    AcOutput,
}

/// Current and threshold equations of the classic level 1, 2 and 3 MOS models.
/// Geometry and model parameter spellings are resolved by the input reader.
/// Reference harnesses can explicitly request a different junction law.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClassicMosModel {
    /// Exponential reverse current and a limited forward slope, as measured
    /// on QSPICE. Use the common native channel shunt and level-2 cutoff.
    #[default]
    Native,
    /// SPICE3 reverse tails with the ngspice level-2 cutoff convention.
    Spice3,
    /// Linearize reverse junctions about zero bias.
    Xyce,
}

/// Thermal constants for archived native junction reference measurements.
/// This independent model control is never inferred from SPICE syntax.
/// Current SI values apply to ordinary simulation and Verilog-A built-ins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JunctionConstants {
    #[default]
    Si,
    Codata2014,
    Spice3,
}

/// Original name for the diode model's thermal constant selection.
pub use JunctionConstants as DiodeConstants;

impl JunctionConstants {
    #[must_use]
    pub const fn pair(self) -> crate::constants::PhysicalConstants {
        use crate::constants::PhysicalConstants;
        match self {
            Self::Si => PhysicalConstants::CODATA_2018,
            Self::Codata2014 => PhysicalConstants::NGSPICE_46,
            Self::Spice3 => PhysicalConstants::XYCE_7_10,
        }
    }
}

/// Transient phase operator for native Gummel–Poon TF/PTF models.
/// Public transient APIs accept finite, nonnegative nominal phase delays.
/// The selection is independent of the evaluator dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpTransientPhaseModel {
    /// Transport the complete nonlinear forward current by TF*PTF*pi/180.
    #[default]
    ExactDelay,
    /// Reproduce ngspice's two-history Weil update on the accepted time grid.
    NgspiceWeil,
}

/// Interpolation policy for lossless Xyce `TRA` delay history.
///
/// Modern Xyce detects derivative corners and replaces the three-point
/// quadratic with a guarded linear segment. Historical Xyce releases used the
/// quadratic unconditionally, and some archived certification waveforms retain
/// the resulting post-edge ringing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XyceTraInterpolation {
    /// Match current Xyce's derivative-change and flat-segment guards.
    #[default]
    DerivativeGuarded,
    /// Reproduce the unconditional quadratic interpolation used by legacy
    /// Xyce certification references.
    LegacyQuadratic,
}

impl SpiceDialect {
    /// Compatibility accessor. General device equations and Verilog-A
    /// thermal voltage use the SI pair under every input profile.
    #[must_use]
    pub const fn physical_constants(self) -> crate::constants::PhysicalConstants {
        crate::constants::PhysicalConstants::CODATA_2018
    }

    /// Compatibility accessor for the common solver default. For an explicit
    /// solver policy, use [`SimulationConfig::resolved_transient_trtol`].
    #[must_use]
    pub const fn default_trtol(self) -> Value {
        TimestepPolicy::Native.default_trtol()
    }

    /// Compatibility accessor. General device equations and Verilog-A
    /// thermal voltage use the SI pair under every input profile.
    #[must_use]
    pub const fn verilog_a_physical_constants(self) -> crate::constants::PhysicalConstants {
        crate::constants::PhysicalConstants::CODATA_2018
    }

    /// Default evaluator for `NJF`/`PJF LEVEL=2` under this dialect.
    pub fn default_jfet_level2_model(self) -> JfetLevel2Model {
        match self {
            Self::BestAvailable | Self::Ngspice => JfetLevel2Model::ParkerSkellern,
            Self::Xyce => JfetLevel2Model::XyceModifiedShockley,
        }
    }

    /// Compatibility accessor for the common solver's LTE reference.
    pub fn default_transient_lte_reference(self) -> TransientLteReference {
        TimestepPolicy::Native.default_lte_reference()
    }
}

/// Internal evaluator selection used for `NJF`/`PJF LEVEL=2` model cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JfetLevel2Model {
    /// Defer the concrete evaluator to [`SpiceDialect`].
    #[default]
    DialectDefault,
    /// ngspice JFET2 Parker-Skellern short-channel model.
    ParkerSkellern,
    /// Xyce modified-Shockley level-2 JFET model.
    XyceModifiedShockley,
}

/// Linear-system arithmetic and factorization. An explicit backend still wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixPolicy {
    Native,
    AmesosKlu,
}

/// Newton tests, step limiting and continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonlinearPolicy {
    Native,
    Ngspice,
    Xyce,
}

/// Time integration, local error control and scheduling of breakpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestepPolicy {
    Native,
    Ngspice,
    Xyce,
}

impl TimestepPolicy {
    #[must_use]
    pub const fn default_trtol(self) -> Value {
        match self {
            Self::Native => crate::constants::TRTOL,
            Self::Ngspice => 7.0,
            Self::Xyce => 1.0,
        }
    }

    #[must_use]
    pub const fn default_lte_reference(self) -> TransientLteReference {
        match self {
            Self::Xyce => TransientLteReference::PointGlobal,
            Self::Native | Self::Ngspice => TransientLteReference::PredictorLocal,
        }
    }
}

/// Periodic initialization and residual policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodicPolicy {
    Native,
    Xyce,
}

/// Numerical algorithms for one resolved experiment. Qualification runs can
/// vary one axis without changing the model, stimuli, capture or measurements.
/// The legacy profiles reproduce existing algorithms for comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericalPolicy {
    pub matrix: MatrixPolicy,
    pub nonlinear: NonlinearPolicy,
    pub timestep: TimestepPolicy,
    pub periodic: PeriodicPolicy,
}

impl NumericalPolicy {
    pub const NATIVE: Self = Self {
        matrix: MatrixPolicy::Native,
        nonlinear: NonlinearPolicy::Native,
        timestep: TimestepPolicy::Native,
        periodic: PeriodicPolicy::Native,
    };

    pub const NGSPICE: Self = Self {
        nonlinear: NonlinearPolicy::Ngspice,
        timestep: TimestepPolicy::Ngspice,
        ..Self::NATIVE
    };

    pub const XYCE: Self = Self {
        matrix: MatrixPolicy::AmesosKlu,
        nonlinear: NonlinearPolicy::Xyce,
        timestep: TimestepPolicy::Xyce,
        periodic: PeriodicPolicy::Xyce,
    };

    /// Historical dialect-to-algorithm mapping for qualification and
    /// compatibility with restart identities written before independent policies.
    #[must_use]
    pub const fn legacy(dialect: SpiceDialect) -> Self {
        match dialect {
            SpiceDialect::BestAvailable => Self::NATIVE,
            SpiceDialect::Ngspice => Self::NGSPICE,
            SpiceDialect::Xyce => Self::XYCE,
        }
    }
}

/// Simulation configuration
#[derive(Debug, Clone)]
pub struct SimulationConfig {
    /// Resource policy applied to parsing-adjacent validation, hierarchy
    /// expansion, circuit construction, analyses, and batch execution.
    pub resource_limits: ResourceLimits,
    /// Convergence tolerance for Newton-Raphson
    pub tolerance: Value,
    /// Maximum Newton-Raphson iterations
    pub max_iterations: usize,
    /// Maximum Newton-Raphson iterations per transient timestep.
    ///
    /// This is the transient-specific SPICE `ITL4` limit. It is intentionally
    /// separate from the DC operating-point iteration budget.
    pub transient_max_iterations: usize,
    /// Newton-Raphson iterations per DC-transfer point and per GMIN-stepping
    /// stage: SPICE's `ITL2`, 50 by default as in ngspice
    /// (`CKTdcTrcvMaxIter`).
    pub dc_transfer_max_iterations: usize,
    /// Preferred minimum timestep for transient analysis.
    ///
    /// The transient engine may temporarily shrink below this during nonlinear
    /// recovery, but will bias accepted smooth regions back above it.
    pub min_timestep: Value,
    /// Maximum timestep for transient analysis.
    ///
    /// The default [`crate::constants::MAX_TIMESTEP`] value is a compatibility
    /// sentinel meaning that no configuration-level hard cap was supplied.
    /// Callers still provide the analysis timestep through the transient API.
    pub max_timestep: Value,
    /// Optional explicit first transient timestep.
    ///
    /// When unset, the engine chooses its startup step from its normal
    /// compatibility policy. Xyce oracle runs set this from the `.TRAN`
    /// starting step because Xyce's time integrator uses that value directly
    /// for the first accepted transient point.
    pub transient_initial_timestep: Option<Value>,
    /// Temperature in Kelvin
    pub temperature: Value,
    /// Transient source/code-model ramping time in seconds. A value <= 0 disables it.
    pub ramptime: Value,
    /// Ngspice XSPICE digital delay policy:
    /// 0 = default transport, 1 = default inertial,
    /// 2 = force transport, 3 = force inertial.
    pub digital_delay_type: Option<i64>,
    /// Reproduce Xyce 7.10 T flip-flop sampling at the end of the accepted
    /// step. By default the clock samples T in crossing order, even with
    /// Xyce time control. Enable only to reproduce historical waveforms.
    pub xyce_tff_step_sampling: bool,
    /// Integration method for transient analysis. Trapezoidal by default,
    /// the default of ngspice, Xyce, HSPICE and Spectre; the trap/Gear-2
    /// switch is an explicit choice.
    pub integration_method: crate::numerics::integration::IntegrationMethod,
    /// Broad SPICE compatibility policy used by config resolution.
    pub spice_dialect: SpiceDialect,
    /// Explicit solver request. When omitted, all input profiles start
    /// from [`NumericalPolicy::NATIVE`] and honor the same controller options.
    pub numerical_policy: Option<NumericalPolicy>,
    /// Optional reproduction of archived diode data at a historical k/q.
    pub diode_constants: DiodeConstants,
    /// Optional reproduction of archived Gummel–Poon data at a historical k/q.
    /// Independent of both the input dialect and the diode model.
    pub gp_constants: JunctionConstants,
    /// Equation family for classic level 1 through 3 MOSFETs.
    pub classic_mos_model: ClassicMosModel,
    /// Gain used to normalize the output noise spectrum.
    pub noise_reference: NoiseReference,
    /// Classic MOS noise law used by ordinary, transient and periodic analyses.
    pub mos_noise_model: MosNoiseModel,
    /// Explicit GP transient phase law; independent of evaluator dialect.
    pub gp_transient_phase_model: GpTransientPhaseModel,
    /// Lossless transmission-line delay interpolation used in Xyce mode.
    /// Other dialects retain their native interpolation policy.
    pub xyce_tra_interpolation: XyceTraInterpolation,
    /// Internal evaluator used for `NJF`/`PJF LEVEL=2`.
    pub jfet_level2_model: JfetLevel2Model,
    /// Explicit real sparse-matrix backend. `None` preserves the compatibility
    /// environment selection used by command-line and embedded legacy callers.
    pub matrix_solver: Option<rspice_matrix::RealSolverBackend>,
    /// Relative threshold-pivoting tolerance used by Circuit LU.
    pub matrix_pivot_tolerance: Value,
    /// Absolute minimum pivot magnitude. Zero disables the threshold.
    pub matrix_absolute_pivot_tolerance: Value,
    /// Xyce BSIMSOI3 terminal-GMIN policy. When true, B3SOI devices receive
    /// `GMIN * 1e-6`; when false, they receive the full device GMIN.
    pub b3soi_gmin_scaling: bool,
    /// Xyce global nonlinear-device voltage-limiting policy. The default is
    /// enabled. RSpice currently implements the disabled policy for native
    /// legacy Gummel-Poon BJTs and rejects other nonlinear device families at
    /// circuit construction instead of silently retaining their limiters.
    pub device_voltage_limiting: bool,
    /// Ngspice `.OPTIONS RSHUNT`: resistance of a shunt resistor from every
    /// node to ground, raising the DC nodal conductance floor to `1/RSHUNT`.
    ///
    /// Unset means no shunt beyond the solver's own conditioning term. A set
    /// value is a deliberate topological statement by the deck author, so it
    /// also satisfies the operating point's DC-path requirement.
    pub rshunt: Option<Value>,
    /// Ngspice `.OPTIONS CSHUNT`: capacitance of a shunt capacitor from every
    /// electrical node to ground.
    ///
    /// Realized as real capacitors, one per node, exactly as ngspice does
    /// (`inppas4.c`). Unset means none.
    pub cshunt: Option<Value>,
    /// Explicit transient truncation tolerance factor (`TRTOL`) for
    /// charge-state timestep control. `None` uses the selected controller's default. See
    /// [`Self::resolved_transient_trtol`].
    pub transient_trtol: Option<Value>,
    /// Absolute flux-linkage tolerance at physical transient events, in
    /// weber-turns. Finite and positive; independent of charge tolerance and
    /// ordinary inductor timestep truncation. Defaults to 1e-24.
    pub transient_event_flux_abstol: Value,
    /// Explicit transient LTE relative tolerance. `None` uses Xyce's independent
    /// TIMEINT default in Xyce mode and voltage RELTOL in native/ngspice modes.
    pub transient_lte_reltol: Option<Value>,
    /// Explicit transient LTE absolute tolerance. `None` uses Xyce's independent
    /// TIMEINT default in Xyce mode and voltage ABSTOL in native/ngspice modes.
    pub transient_lte_abstol: Option<Value>,
    /// Explicit Xyce `TIMEINT DELMAX` ceiling. When present it is combined
    /// with `.TRAN DTMAX` by taking the tighter positive bound.
    pub transient_timeint_max_timestep: Option<Value>,
    /// Explicit Xyce `TIMEINT USEDEVICEMAX` policy. `None` uses Xyce 7.10's
    /// enabled default under the Xyce timestep controller.
    pub transient_use_device_max_timestep: Option<bool>,
    /// Xyce `TIMEINT ERROPTION` acceptance and resize policy.
    pub transient_error_control: TransientErrorControl,
    /// Explicit Xyce `MINTIMESTEPSBP`. `Some(0)` explicitly disables the
    /// ceiling, while `None` lets `ERROPTION=1` activate its default of ten.
    pub transient_min_steps_between_breakpoints: Option<usize>,
    /// Xyce `TIMEINT NLMIN` threshold.
    pub transient_timeint_nlmin: usize,
    /// Xyce `TIMEINT NLMAX` threshold.
    pub transient_timeint_nlmax: usize,
    /// Xyce `TIMEINT MINORD`, restricted to OneStep/Gear12 orders 1 and 2.
    pub transient_timeint_min_order: u8,
    /// Xyce `TIMEINT MAXORD`, restricted to OneStep/Gear12 orders 1 and 2.
    pub transient_timeint_max_order: u8,
    /// Xyce `TIMEINT TIMESTEPSREVERSAL` policy.
    pub transient_timesteps_reversal: bool,
    /// Explicit transient nonlinear-update relative tolerance. `None` uses
    /// Xyce's independent `NONLIN-TRAN RELTOL=1e-2` default in Xyce mode.
    /// Native/ngspice transient convergence retains its existing voltage
    /// tolerance policy.
    pub transient_nonlinear_reltol: Option<Value>,
    /// Explicit transient nonlinear-update absolute tolerance. `None` uses
    /// Xyce's independent `NONLIN-TRAN ABSTOL=1e-6` default in Xyce mode.
    /// Native/ngspice transient convergence retains its existing voltage
    /// tolerance policy.
    pub transient_nonlinear_abstol: Option<Value>,
    /// Explicit Xyce transient normalized-update threshold. `None` uses the
    /// Xyce 7.10 `NONLIN-TRAN DELTAXTOL=0.33` default.
    pub transient_nonlinear_deltaxtol: Option<Value>,
    /// Explicit Xyce transient raw nonlinear-residual threshold. `None` uses
    /// the Xyce 7.10 `NONLIN-TRAN RHSTOL=1e-2` default.
    pub transient_nonlinear_rhstol: Option<Value>,
    /// Explicit Xyce transient nonlinear iteration budget. `None` uses the
    /// Xyce 7.10 `NONLIN-TRAN MAXSTEP=20` default.
    pub transient_nonlinear_max_iterations: Option<usize>,
    /// Whether transient Newton acceptance additionally requires device-local
    /// convergence flags. `None` preserves the enabled runtime default used by
    /// Xyce 7.10's `NLParams` constructor and by native/ngspice operation.
    /// An explicit `Some(false)` represents
    /// `.OPTIONS NONLIN-TRAN ENFORCEDEVICECONV=0`.
    pub transient_enforce_device_convergence: Option<bool>,
    /// Explicit Xyce transient nonlinear solver selection. `None` preserves
    /// Xyce's default DampedNewton solver; `Some(true)` selects NOX.
    pub transient_nonlinear_nox: Option<bool>,
    /// Xyce `TIMEINT NLNEARCONV`. `None` keeps Xyce 7.10's default of 0,
    /// under which a near-converged transient Newton solve fails (`-3`);
    /// `Some(true)` makes it succeed (`+3`) and leaves the step to LTE control.
    pub transient_nonlinear_near_convergence: Option<bool>,
    /// Xyce `TIMEINT NLSMALLUPDATE`. `None` keeps Xyce 7.10's default of 1,
    /// under which a transient Newton solve stopped by a tiny update succeeds
    /// (`+4`); `Some(false)` makes it fail (`-4`).
    pub transient_nonlinear_small_update: Option<bool>,
    /// Reference magnitude policy for normalized transient LTE control.
    /// `None` selects the active [`TimestepPolicy`] default.
    pub transient_lte_reference: Option<TransientLteReference>,
    /// Xyce `NEWBPSTEPPING` policy.
    ///
    /// When false, the first integration step after a breakpoint remains an
    /// order-one restart step but bypasses LTE rejection. The Xyce 7.10
    /// default is true, which tests LTE at noninitial breakpoint restarts.
    pub transient_new_bp_stepping: bool,
    /// Largest nonlinear-device terminal-voltage change allowed per accepted
    /// transient step (volts); a transistor with a high voltage across it may
    /// change that voltage by a share of it instead. Signal-activity step control complementing the
    /// polynomial charge LTE; see `constants::DEVICE_ACTIVITY_STEP_BOUND`.
    pub transient_node_activity_bound: Value,
    /// Model evaluation bypass configuration for latent device optimization
    pub bypass_config: BypassConfig,
    /// Convergence configuration for DC operating point
    pub convergence_config: ConvergenceConfig,
    /// Grid-locked transient stepping: every strictly increasing configured
    /// time is visited exactly, and adaptive LTE rejection cannot insert
    /// points. Source breakpoints and pending XSPICE events may still split an
    /// interval when the supplied grid omitted a required event time; those
    /// accepted event points are recorded as well. Accepted-reference modes
    /// restart integration history at source breakpoints and continue LTE
    /// evaluation for integration-order selection, but the estimate cannot
    /// reject or resize a prescribed step. Newton convergence is the
    /// acceptance authority; a step
    /// that cannot converge on its imposed interval fails rather than
    /// convergence-substepping, because history-coupled devices
    /// (TXL/CPL/LTRA convolutions) sample accepted points. Built for oracle
    /// comparison: replaying a reference grid isolates physics parity from
    /// adaptive step-selection parity.
    ///
    /// Across a checkpoint resume the grid is filtered to the points after the
    /// checkpoint time, and the checkpoint time itself is the resumed run's
    /// first sample. For a point-for-point comparison against an unsegmented
    /// run, make the checkpoint time a grid point bit-exactly — build it from
    /// the same expression as the grid, because `1000.0 * 1e-9` and `1.0e-6`
    /// are different doubles. Otherwise the resumed run carries one extra
    /// sample at the seam and a partial first interval, and its samples are
    /// offset by one index from the unsegmented run's for the rest of the
    /// segment. Internal sub-step points between targets are the integrator's
    /// own business and are not reproducible across a resume; only the target
    /// samples are.
    pub locked_time_grid: Option<std::sync::Arc<Vec<Value>>>,
    /// Optional accepted-step history paired with `locked_time_grid`.
    ///
    /// When supplied with a reference result, these intervals are used as the
    /// integration coefficients during replay instead of reconstructing them
    /// by subtracting rounded absolute timestamps. The vectors must have the
    /// same length as the locked grid; callers that provide only a grid retain
    /// the normal timestamp-difference behavior.
    pub locked_time_step_sizes: Option<std::sync::Arc<Vec<Value>>>,
    /// The HDL half's run options and output receiver.
    pub hdl: HdlRunConfig,
    /// Where the engine records phase timings (`rspice run --timings`).
    /// `None`, the default, reads no clock for them.
    pub phase_timings: Option<std::sync::Arc<PhaseTimings>>,
}

impl SimulationConfig {
    /// Validate every engine-level configuration invariant.
    ///
    /// Frontends that accept configuration from files, users, or remote jobs
    /// should call this directly or construct the engine with
    /// `Engine::try_new` before starting simulation work.
    pub fn validate(&self) -> Result<(), SimulationConfigError> {
        validate_positive("tolerance", self.tolerance)?;
        validate_count("max_iterations", self.max_iterations)?;
        validate_count("transient_max_iterations", self.transient_max_iterations)?;
        validate_positive("min_timestep", self.min_timestep)?;
        validate_positive_or_unbounded("max_timestep", self.max_timestep)?;
        if self.min_timestep > self.max_timestep {
            return Err(SimulationConfigError::InvalidTimestepRange {
                min_timestep: self.min_timestep,
                max_timestep: self.max_timestep,
            });
        }
        if let Some(initial_timestep) = self.transient_initial_timestep {
            validate_positive("transient_initial_timestep", initial_timestep)?;
            if self.max_timestep != crate::constants::MAX_TIMESTEP
                && initial_timestep > self.max_timestep
            {
                return Err(SimulationConfigError::InitialTimestepExceedsMaximum {
                    initial_timestep,
                    max_timestep: self.max_timestep,
                });
            }
        }
        validate_positive("temperature", self.temperature)?;
        if !self.matrix_pivot_tolerance.is_finite()
            || self.matrix_pivot_tolerance <= 0.0
            || self.matrix_pivot_tolerance > 1.0
        {
            return Err(SimulationConfigError::InvalidValue {
                field: "matrix_pivot_tolerance",
                value: self.matrix_pivot_tolerance,
                requirement: "finite and in (0, 1]",
            });
        }
        if !self.matrix_absolute_pivot_tolerance.is_finite()
            || self.matrix_absolute_pivot_tolerance < 0.0
        {
            return Err(SimulationConfigError::InvalidValue {
                field: "matrix_absolute_pivot_tolerance",
                value: self.matrix_absolute_pivot_tolerance,
                requirement: "finite and non-negative",
            });
        }
        validate_finite("ramptime", self.ramptime)?;
        if let Some(rshunt) = self.rshunt {
            validate_positive("rshunt", rshunt)?;
            let conductance = 1.0 / rshunt;
            if !conductance.is_finite() || conductance <= 0.0 {
                return Err(SimulationConfigError::InvalidValue {
                    field: "rshunt",
                    value: rshunt,
                    requirement: "a positive finite resistance with a positive finite reciprocal",
                });
            }
        }
        if let Some(cshunt) = self.cshunt {
            validate_positive("cshunt", cshunt)?;
        }
        if let Some(delay_type) = self.digital_delay_type
            && !(0..=3).contains(&delay_type)
        {
            return Err(SimulationConfigError::InvalidDigitalDelayType(delay_type));
        }
        if let Some(trtol) = self.transient_trtol {
            validate_positive("transient_trtol", trtol)?;
        }
        validate_positive(
            "transient_event_flux_abstol",
            self.transient_event_flux_abstol,
        )?;
        validate_optional_positive("transient_lte_reltol", self.transient_lte_reltol)?;
        validate_optional_positive("transient_lte_abstol", self.transient_lte_abstol)?;
        validate_optional_positive(
            "transient_timeint_max_timestep",
            self.transient_timeint_max_timestep,
        )?;
        if self
            .transient_min_steps_between_breakpoints
            .is_some_and(|value| value > i32::MAX as usize)
        {
            return Err(SimulationConfigError::InvalidValue {
                field: "transient_min_steps_between_breakpoints",
                value: self
                    .transient_min_steps_between_breakpoints
                    .unwrap_or_default() as Value,
                requirement: "a non-negative signed 32-bit integer",
            });
        }
        if self.transient_timeint_nlmin > i32::MAX as usize
            || self.transient_timeint_nlmax > i32::MAX as usize
        {
            return Err(SimulationConfigError::InvalidValue {
                field: "transient_timeint_nlmin/nlmax",
                value: self
                    .transient_timeint_nlmin
                    .max(self.transient_timeint_nlmax) as Value,
                requirement: "non-negative signed 32-bit integers",
            });
        }
        if self.transient_timeint_nlmin > self.transient_timeint_nlmax {
            return Err(SimulationConfigError::InvalidTransientIterationRange {
                nlmin: self.transient_timeint_nlmin,
                nlmax: self.transient_timeint_nlmax,
            });
        }
        if !(1..=2).contains(&self.transient_timeint_min_order)
            || !(1..=2).contains(&self.transient_timeint_max_order)
            || self.transient_timeint_min_order > self.transient_timeint_max_order
        {
            return Err(SimulationConfigError::InvalidTransientOrderRange {
                min_order: self.transient_timeint_min_order,
                max_order: self.transient_timeint_max_order,
            });
        }
        validate_optional_positive(
            "transient_nonlinear_reltol",
            self.transient_nonlinear_reltol,
        )?;
        validate_optional_positive(
            "transient_nonlinear_abstol",
            self.transient_nonlinear_abstol,
        )?;
        validate_optional_positive(
            "transient_nonlinear_deltaxtol",
            self.transient_nonlinear_deltaxtol,
        )?;
        validate_optional_positive(
            "transient_nonlinear_rhstol",
            self.transient_nonlinear_rhstol,
        )?;
        validate_optional_count(
            "transient_nonlinear_max_iterations",
            self.transient_nonlinear_max_iterations,
        )?;
        validate_positive(
            "transient_node_activity_bound",
            self.transient_node_activity_bound,
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ParallelWorkers,
            1,
            self.resource_limits.max_parallel_workers,
        )?;

        self.convergence_config.validate()?;
        self.bypass_config.validate()?;
        if let Some(grid) = self.locked_time_grid.as_deref() {
            validate_locked_time_grid(grid)?;
            if let Some(step_sizes) = self.locked_time_step_sizes.as_deref() {
                if step_sizes.len() != grid.len() {
                    return Err(SimulationConfigError::InvalidValue {
                        field: "locked_time_step_sizes",
                        value: step_sizes.len() as Value,
                        requirement: "the same length as locked_time_grid",
                    });
                }
                for &step in step_sizes.iter() {
                    if !step.is_finite() || step < 0.0 {
                        return Err(SimulationConfigError::InvalidValue {
                            field: "locked_time_step_sizes",
                            value: step,
                            requirement: "finite and non-negative values",
                        });
                    }
                }
            }
        } else if self.locked_time_step_sizes.is_some() {
            return Err(SimulationConfigError::InvalidValue {
                field: "locked_time_step_sizes",
                value: 1.0,
                requirement: "requires locked_time_grid",
            });
        }
        Ok(())
    }

    /// Select a broad compatibility dialect and use its device defaults.
    pub fn with_spice_dialect(mut self, dialect: SpiceDialect) -> Self {
        self.spice_dialect = dialect;
        self.apply_spice_dialect();
        self
    }

    /// Choose solver algorithms before resolving deck and caller controls.
    /// Explicit tolerances and authored settings retain their precedence.
    #[must_use]
    pub fn with_numerical_policy(mut self, policy: NumericalPolicy) -> Self {
        self.numerical_policy = Some(policy);
        self
    }

    /// Algorithms independent of transient-only requests. In particular a
    /// NONLIN-TRAN request cannot alter an unrelated DC operating point.
    #[inline]
    #[must_use]
    pub const fn resolved_numerical_policy(&self) -> NumericalPolicy {
        match self.numerical_policy {
            Some(policy) => policy,
            None => NumericalPolicy::NATIVE,
        }
    }

    /// The requested algorithms after applying controller-specific options.
    /// Keep the request in `numerical_policy` so a caller can inspect which
    /// axes changed. Omission and an explicit native request are equivalent.
    #[inline]
    #[must_use]
    pub const fn resolved_transient_numerical_policy(&self) -> NumericalPolicy {
        let mut policy = self.resolved_numerical_policy();

        // Only OneStep implements iteration-based error control, the span
        // floor and Xyce's order/restart controls. Generic LTE tolerances,
        // DELMAX and USEDEVICEMAX never require changing integrators.
        if !matches!(policy.timestep, TimestepPolicy::Xyce)
            && (matches!(
                self.transient_error_control,
                TransientErrorControl::NonlinearIterations
            ) || matches!(self.transient_min_steps_between_breakpoints, Some(1..))
                || self.transient_timeint_min_order != 1
                || self.transient_timeint_max_order != 2
                || self.transient_timeint_nlmin != XYCE_DEFAULT_NLMIN
                || self.transient_timeint_nlmax != XYCE_DEFAULT_NLMAX
                || !self.transient_new_bp_stepping
                || self.transient_timesteps_reversal)
        {
            policy.timestep = TimestepPolicy::Xyce;
        }

        // Weighted full-vector corrections and the NOX status tests have
        // no native equivalent. MAXSTEP and device convergence are shared.
        if !matches!(policy.nonlinear, NonlinearPolicy::Xyce)
            && (self.transient_nonlinear_reltol.is_some()
                || self.transient_nonlinear_abstol.is_some()
                || self.transient_nonlinear_deltaxtol.is_some()
                || self.transient_nonlinear_rhstol.is_some()
                || self.transient_nonlinear_nox.is_some()
                || self.transient_nonlinear_near_convergence.is_some()
                || self.transient_nonlinear_small_update.is_some())
        {
            policy.nonlinear = NonlinearPolicy::Xyce;
        }
        policy
    }

    #[inline]
    fn positive_or(value: Value, fallback: Value) -> Value {
        if value.is_finite() && value > 0.0 {
            value
        } else {
            fallback
        }
    }

    /// Effective relative voltage tolerance.
    #[inline]
    #[must_use]
    pub fn resolved_voltage_reltol(&self) -> Value {
        Self::positive_or(self.convergence_config.voltage_reltol, 1e-3)
    }

    /// Effective absolute voltage tolerance in volts.
    #[inline]
    #[must_use]
    pub fn resolved_voltage_abstol(&self) -> Value {
        let configured = self.convergence_config.voltage_abstol;
        if configured.is_finite() && configured > 0.0 {
            configured
        } else {
            Self::positive_or(self.tolerance, 1e-6)
        }
    }

    /// Effective relative truncation error tolerance.
    #[inline]
    #[must_use]
    pub fn resolved_transient_lte_reltol(&self) -> Value {
        self.transient_lte_reltol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(
                || match self.resolved_transient_numerical_policy().timestep {
                    // Xyce's TIAParams constructor defaults TIMEINT RELTOL to
                    // 1e-3 when the netlist does not provide an explicit option.
                    // This is independent of the nonlinear-solver RELTOL and
                    // controls only local-truncation-error acceptance.
                    TimestepPolicy::Xyce => 1.0e-3,
                    TimestepPolicy::Native | TimestepPolicy::Ngspice => {
                        self.resolved_voltage_reltol()
                    }
                },
            )
    }

    /// Effective absolute truncation error tolerance.
    #[inline]
    #[must_use]
    pub fn resolved_transient_lte_abstol(&self) -> Value {
        self.transient_lte_abstol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(
                || match self.resolved_transient_numerical_policy().timestep {
                    TimestepPolicy::Xyce => 1.0e-6,
                    TimestepPolicy::Native | TimestepPolicy::Ngspice => {
                        self.resolved_voltage_abstol()
                    }
                },
            )
    }

    /// Effective transient relative Newton tolerance.
    #[inline]
    #[must_use]
    pub fn resolved_transient_nonlinear_reltol(&self) -> Value {
        self.transient_nonlinear_reltol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(
                || match self.resolved_transient_numerical_policy().nonlinear {
                    NonlinearPolicy::Xyce => 1.0e-2,
                    NonlinearPolicy::Native | NonlinearPolicy::Ngspice => {
                        self.resolved_voltage_reltol()
                    }
                },
            )
    }

    /// Effective transient absolute Newton tolerance.
    #[inline]
    #[must_use]
    pub fn resolved_transient_nonlinear_abstol(&self) -> Value {
        self.transient_nonlinear_abstol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(
                || match self.resolved_transient_numerical_policy().nonlinear {
                    NonlinearPolicy::Xyce => 1.0e-6,
                    NonlinearPolicy::Native | NonlinearPolicy::Ngspice => {
                        self.resolved_voltage_abstol()
                    }
                },
            )
    }

    #[inline]
    #[must_use]
    pub fn resolved_transient_lte_reference(&self) -> TransientLteReference {
        self.transient_lte_reference.unwrap_or_else(|| {
            self.resolved_transient_numerical_policy()
                .timestep
                .default_lte_reference()
        })
    }

    /// Effective Xyce minimum-step count for each breakpoint-to-breakpoint
    /// span. `ERROPTION=1` makes the metadata default of ten active only when
    /// the deck omitted `MINTIMESTEPSBP`; an authored zero disables it.
    pub fn effective_transient_min_steps_between_breakpoints(&self) -> Option<usize> {
        if self.resolved_transient_numerical_policy().timestep != TimestepPolicy::Xyce {
            return None;
        }
        match self.transient_min_steps_between_breakpoints {
            Some(0) => None,
            Some(steps) => Some(steps),
            None if self.transient_error_control == TransientErrorControl::NonlinearIterations => {
                Some(XYCE_DEFAULT_MIN_TIME_STEPS_BREAKPOINT)
            }
            None => None,
        }
    }

    /// Reset dialect-controlled device selections to follow the current dialect.
    pub fn apply_spice_dialect(&mut self) {
        self.jfet_level2_model = JfetLevel2Model::DialectDefault;
    }

    /// Minimum squared voltage gain for input-referred noise. Native
    /// calculations preserve physical gain, including transfer nulls.
    /// Compatibility runs use N_MINGAIN from ngspice-46 and Xyce 7.10.
    #[must_use]
    pub const fn resolved_noise_gain_squared_floor(&self) -> Value {
        match self.spice_dialect {
            SpiceDialect::BestAvailable => 0.0,
            _ => 1.0e-20,
        }
    }

    /// Resolve the concrete evaluator for `NJF`/`PJF LEVEL=2`.
    pub fn resolved_jfet_level2_model(&self) -> JfetLevel2Model {
        match self.jfet_level2_model {
            JfetLevel2Model::DialectDefault => self.spice_dialect.default_jfet_level2_model(),
            model => model,
        }
    }

    /// The requested truncation tolerance factor or the controller's default.
    /// Xyce's step controller always uses its own factor.
    #[must_use]
    pub fn resolved_transient_trtol(&self) -> Value {
        match (
            self.resolved_transient_numerical_policy().timestep,
            self.transient_trtol,
        ) {
            (TimestepPolicy::Native | TimestepPolicy::Ngspice, Some(trtol)) => trtol,
            (timestep, _) => timestep.default_trtol(),
        }
    }
}

/// Configuration for DC convergence algorithms
///
/// Controls which convergence aids are used when Newton-Raphson fails to converge
/// directly on difficult circuits. Methods are tried in order of increasing
/// computational cost.
#[derive(Debug, Clone)]
pub struct ConvergenceConfig {
    /// Explicit netlist-selected nonlinear continuation policy. `None` uses
    /// the frontend's normal convergence-aid sequence.
    pub nonlinear_continuation: Option<NonlinearContinuationMode>,
    /// Enable GMIN stepping (small conductances to ground)
    pub gmin_stepping: bool,
    /// Enable source stepping (ramp sources from 0 to 100%)
    pub source_stepping: bool,
    /// Enable pseudo-transient continuation
    pub pseudo_transient: bool,
    /// Enable arc-length continuation for non-monotonic curves
    pub arc_length: bool,
    /// Damping strategy for Newton iterations
    pub damping_strategy: DampingStrategy,
    /// Initial continuation GMIN value for stepping.
    pub gmin_initial: Value,
    /// Final global nodal diagonal floor used only for numerical conditioning.
    /// Zero explicitly disables this floor for idealized or equation-oracle
    /// simulations.
    pub gmin_target: Value,
    /// Final SPICE device-junction GMIN floor seen by compact models.
    /// Zero explicitly disables the device-junction floor, matching `.OPTIONS
    /// GMIN=0` semantics used by equation-oracle and idealized model decks.
    pub junction_gmin_target: Value,
    /// Relative voltage tolerance for Newton voltage convergence checks.
    pub voltage_reltol: Value,
    /// Absolute voltage tolerance for Newton voltage convergence checks.
    ///
    /// A non-positive value keeps legacy behavior and falls back to
    /// `SimulationConfig::tolerance`.
    pub voltage_abstol: Value,
    /// Absolute current tolerance for equation residual convergence checks.
    ///
    /// This is used when normalizing `A*x-b` residuals in Newton acceptance.
    /// A non-positive value falls back to a conservative 1e-12 default.
    pub current_abstol: Value,
    /// Absolute charge tolerance for transient truncation on charge-state devices.
    ///
    /// This mirrors SPICE `CHGTOL` semantics for compact models whose timestep
    /// control is driven by integrated charge states instead of node voltages.
    /// A non-positive value falls back to a conservative 1e-14 default.
    pub charge_abstol: Value,
    /// Relative tolerance for equation residual convergence checks.
    ///
    /// This controls normalized `A*x-b` acceptance independently from
    /// voltage-step convergence (`voltage_reltol`).
    pub residual_reltol: Value,
    /// Verbose convergence logging
    pub verbose: bool,
}

/// Damping strategy for Newton-Raphson iterations
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DampingStrategy {
    /// No damping (full Newton step)
    #[default]
    None,
    /// Backtracking line search (Armijo condition)
    LineSearch,
    /// Junction voltage limiting (SPICE-style)
    VoltageLimiting,
    /// Bank-Rose adaptive damping
    BankRose,
    /// Combined: voltage limiting + line search
    Combined,
}

impl Default for ConvergenceConfig {
    fn default() -> Self {
        Self {
            nonlinear_continuation: None,
            gmin_stepping: true,
            source_stepping: true,
            pseudo_transient: true,
            arc_length: false, // Only for difficult circuits
            damping_strategy: DampingStrategy::VoltageLimiting,
            gmin_initial: 1e-12,
            gmin_target: 1e-15,
            junction_gmin_target: crate::constants::GMIN,
            voltage_reltol: crate::constants::RELTOL,
            voltage_abstol: 0.0,
            current_abstol: crate::constants::ITOL,
            charge_abstol: crate::constants::CHGTOL,
            residual_reltol: crate::constants::RELTOL,
            verbose: false,
        }
    }
}

impl ConvergenceConfig {
    /// Validate the numerical invariants of the convergence policy.
    pub fn validate(&self) -> Result<(), SimulationConfigError> {
        validate_positive("convergence_config.gmin_initial", self.gmin_initial)?;
        validate_non_negative("convergence_config.gmin_target", self.gmin_target)?;
        if self.gmin_initial < self.gmin_target {
            return Err(SimulationConfigError::InvalidGminRange {
                gmin_initial: self.gmin_initial,
                gmin_target: self.gmin_target,
            });
        }
        validate_non_negative(
            "convergence_config.junction_gmin_target",
            self.junction_gmin_target,
        )?;
        validate_positive("convergence_config.voltage_reltol", self.voltage_reltol)?;
        validate_finite("convergence_config.voltage_abstol", self.voltage_abstol)?;
        validate_finite("convergence_config.current_abstol", self.current_abstol)?;
        validate_finite("convergence_config.charge_abstol", self.charge_abstol)?;
        validate_positive("convergence_config.residual_reltol", self.residual_reltol)?;
        Ok(())
    }

    /// Create a minimal config (direct Newton only)
    pub fn fast() -> Self {
        Self {
            gmin_stepping: false,
            source_stepping: false,
            pseudo_transient: false,
            arc_length: false,
            damping_strategy: DampingStrategy::None,
            ..Default::default()
        }
    }

    /// Create a robust config (all methods enabled)
    pub fn robust() -> Self {
        Self {
            gmin_stepping: true,
            source_stepping: true,
            pseudo_transient: true,
            arc_length: true,
            damping_strategy: DampingStrategy::Combined,
            verbose: false,
            ..Default::default()
        }
    }

    /// Enable verbose logging
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Set damping strategy
    pub fn with_damping(mut self, strategy: DampingStrategy) -> Self {
        self.damping_strategy = strategy;
        self
    }

    /// Set Newton voltage convergence tolerances.
    pub fn with_voltage_tolerances(mut self, reltol: Value, abstol: Value) -> Self {
        self.voltage_reltol = reltol;
        self.voltage_abstol = abstol;
        self
    }

    /// Set absolute current tolerance used for residual convergence checks.
    pub fn with_current_tolerance(mut self, abstol: Value) -> Self {
        self.current_abstol = abstol;
        self
    }

    /// Set relative residual tolerance used for equation residual checks.
    pub fn with_residual_reltol(mut self, reltol: Value) -> Self {
        self.residual_reltol = reltol;
        self
    }
}

/// Configuration for model evaluation bypass (latent device optimization)
#[derive(Debug, Clone)]
pub struct BypassConfig {
    /// Enable bypass optimization (default: false for stability)
    pub enabled: bool,
    /// Relative voltage tolerance for bypass detection
    pub reltol: Value,
    /// Absolute voltage tolerance for bypass detection  
    pub abstol: Value,
}

impl Default for BypassConfig {
    fn default() -> Self {
        Self {
            enabled: false,                   // Conservative default - must be explicitly enabled
            reltol: crate::constants::RELTOL, // 0.1% relative change threshold
            abstol: crate::constants::VNTOL,  // 1uV absolute change threshold
        }
    }
}

impl BypassConfig {
    /// Validate bypass thresholds even when bypass is currently disabled.
    pub fn validate(&self) -> Result<(), SimulationConfigError> {
        validate_non_negative("bypass_config.reltol", self.reltol)?;
        validate_non_negative("bypass_config.abstol", self.abstol)
    }

    /// Create bypass config with optimization enabled
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Default::default()
        }
    }
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            resource_limits: ResourceLimits::default(),
            tolerance: crate::constants::DEFAULT_TOLERANCE,
            max_iterations: crate::constants::MAX_NR_ITERATIONS,
            transient_max_iterations: crate::constants::MAX_TRANSIENT_NR_ITERATIONS,
            dc_transfer_max_iterations: 50,
            min_timestep: crate::constants::MIN_TIMESTEP,
            max_timestep: crate::constants::MAX_TIMESTEP,
            transient_initial_timestep: None,
            temperature: crate::constants::TEMP_REFERENCE,
            ramptime: 0.0,
            digital_delay_type: None,
            xyce_tff_step_sampling: false,
            integration_method: crate::numerics::integration::IntegrationMethod::Trapezoidal,
            spice_dialect: SpiceDialect::BestAvailable,
            numerical_policy: None,
            diode_constants: DiodeConstants::Si,
            gp_constants: JunctionConstants::Si,
            classic_mos_model: ClassicMosModel::Native,
            noise_reference: NoiseReference::UnitSource,
            mos_noise_model: MosNoiseModel::Nlev,
            gp_transient_phase_model: GpTransientPhaseModel::ExactDelay,
            xyce_tra_interpolation: XyceTraInterpolation::default(),
            jfet_level2_model: JfetLevel2Model::DialectDefault,
            matrix_solver: None,
            matrix_pivot_tolerance: 1.0e-3,
            matrix_absolute_pivot_tolerance: 0.0,
            b3soi_gmin_scaling: true,
            device_voltage_limiting: true,
            rshunt: None,
            cshunt: None,
            transient_trtol: None,
            transient_event_flux_abstol: crate::constants::EVENT_FLUX_ABSTOL,
            transient_lte_reltol: None,
            transient_lte_abstol: None,
            transient_timeint_max_timestep: None,
            transient_use_device_max_timestep: None,
            transient_error_control: TransientErrorControl::LocalTruncation,
            transient_min_steps_between_breakpoints: None,
            transient_timeint_nlmin: XYCE_DEFAULT_NLMIN,
            transient_timeint_nlmax: XYCE_DEFAULT_NLMAX,
            transient_timeint_min_order: 1,
            transient_timeint_max_order: 2,
            transient_timesteps_reversal: false,
            transient_nonlinear_reltol: None,
            transient_nonlinear_abstol: None,
            transient_nonlinear_deltaxtol: None,
            transient_nonlinear_rhstol: None,
            transient_nonlinear_max_iterations: None,
            transient_enforce_device_convergence: None,
            transient_nonlinear_nox: None,
            transient_nonlinear_near_convergence: None,
            transient_nonlinear_small_update: None,
            transient_lte_reference: None,
            transient_new_bp_stepping: true,
            transient_node_activity_bound: crate::constants::DEVICE_ACTIVITY_STEP_BOUND,
            bypass_config: BypassConfig::default(),
            convergence_config: ConvergenceConfig::default(),
            locked_time_grid: None,
            locked_time_step_sizes: None,
            hdl: HdlRunConfig::default(),
            phase_timings: None,
        }
    }
}

fn validate_count(field: &'static str, value: usize) -> Result<(), SimulationConfigError> {
    if value == 0 {
        Err(SimulationConfigError::InvalidCount { field, value })
    } else {
        Ok(())
    }
}

fn validate_finite(field: &'static str, value: Value) -> Result<(), SimulationConfigError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(SimulationConfigError::InvalidValue {
            field,
            value,
            requirement: "finite",
        })
    }
}

fn validate_positive(field: &'static str, value: Value) -> Result<(), SimulationConfigError> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(SimulationConfigError::InvalidValue {
            field,
            value,
            requirement: "a positive finite number",
        })
    }
}

fn validate_positive_or_unbounded(
    field: &'static str,
    value: Value,
) -> Result<(), SimulationConfigError> {
    if value == Value::INFINITY || (value.is_finite() && value > 0.0) {
        Ok(())
    } else {
        Err(SimulationConfigError::InvalidValue {
            field,
            value,
            requirement: "a positive finite number or +infinity for no hard cap",
        })
    }
}

fn validate_non_negative(field: &'static str, value: Value) -> Result<(), SimulationConfigError> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err(SimulationConfigError::InvalidValue {
            field,
            value,
            requirement: "a non-negative finite number",
        })
    }
}

fn validate_optional_positive(
    field: &'static str,
    value: Option<Value>,
) -> Result<(), SimulationConfigError> {
    value.map_or(Ok(()), |value| validate_positive(field, value))
}

fn validate_optional_count(
    field: &'static str,
    value: Option<usize>,
) -> Result<(), SimulationConfigError> {
    value.map_or(Ok(()), |value| validate_count(field, value))
}

fn validate_locked_time_grid(grid: &[Value]) -> Result<(), SimulationConfigError> {
    let mut previous = None;
    for (index, value) in grid.iter().copied().enumerate() {
        if !value.is_finite() || value < 0.0 {
            return Err(SimulationConfigError::InvalidLockedTimeGridPoint { index, value });
        }
        if let Some((previous_index, previous)) = previous
            && value <= previous
        {
            return Err(SimulationConfigError::NonIncreasingLockedTimeGrid {
                index,
                value,
                previous_index,
                previous,
            });
        }
        previous = Some((index, value));
    }
    Ok(())
}

/// `.OPTIONS NONLIN CONTINUATION=...`.
///
/// The variants preserve the canonical Xyce selectors so configuration
/// resolution never silently turns an unsupported continuation algorithm into
/// a different solve. Execution sites must explicitly match the modes they
/// implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonlinearContinuationMode {
    Standard,
    Natural,
    Mosfet,
    Gmin,
    PseudoTransient,
    SimultaneousSourceStep,
    SequentialSourceStep,
}

impl NonlinearContinuationMode {
    /// Canonical numeric selector accepted by Xyce 7.10.
    pub fn xyce_selector(self) -> i64 {
        match self {
            Self::Standard => 0,
            Self::Natural => 1,
            Self::Mosfet => 2,
            Self::Gmin => 3,
            Self::PseudoTransient => 9,
            Self::SimultaneousSourceStep => 34,
            Self::SequentialSourceStep => 35,
        }
    }

    pub fn from_xyce_selector(selector: i64) -> Option<Self> {
        match selector {
            0 => Some(Self::Standard),
            1 => Some(Self::Natural),
            2 => Some(Self::Mosfet),
            3 => Some(Self::Gmin),
            9 => Some(Self::PseudoTransient),
            34 => Some(Self::SimultaneousSourceStep),
            35 => Some(Self::SequentialSourceStep),
            _ => None,
        }
    }
}

#[cfg(test)]
mod dialect_constants_tests {
    use super::SpiceDialect;
    use crate::constants::PhysicalConstants;

    #[test]
    fn general_device_and_verilog_a_constants_are_invariant() {
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            assert_eq!(dialect.physical_constants(), PhysicalConstants::CODATA_2018);
            assert_eq!(
                dialect.verilog_a_physical_constants(),
                PhysicalConstants::CODATA_2018
            );
        }
    }
}

#[cfg(test)]
mod timeint_config_tests {
    use super::*;

    #[test]
    fn timeint_integer_domains_and_order_bounds_validate_fail_closed() {
        let valid = SimulationConfig {
            transient_min_steps_between_breakpoints: Some(0),
            transient_timeint_nlmin: i32::MAX as usize,
            transient_timeint_nlmax: i32::MAX as usize,
            transient_timeint_min_order: 2,
            transient_timeint_max_order: 2,
            ..Default::default()
        };
        valid
            .validate()
            .expect("zero disable and i32::MAX are supported");

        for invalid in [
            SimulationConfig {
                transient_min_steps_between_breakpoints: Some(i32::MAX as usize + 1),
                ..Default::default()
            },
            SimulationConfig {
                transient_timeint_nlmax: i32::MAX as usize + 1,
                ..Default::default()
            },
            SimulationConfig {
                transient_timeint_nlmin: 9,
                transient_timeint_nlmax: 8,
                ..Default::default()
            },
            SimulationConfig {
                transient_timeint_min_order: 0,
                ..Default::default()
            },
            SimulationConfig {
                transient_timeint_min_order: 2,
                transient_timeint_max_order: 1,
                ..Default::default()
            },
        ] {
            invalid
                .validate()
                .expect_err("invalid TIMEINT config must fail closed");
        }
    }

    fn hdl_record(text: &str) -> HdlOutputRecord {
        HdlOutputRecord {
            point: HdlPoint::Transient { time: 1e-9 },
            tick: 1,
            seconds: 1e-9,
            stream: HdlStream::Stdout,
            text: text.into(),
            origin: HdlOrigin {
                scope: "tb".into(),
                file: "tb.v".into(),
                line: 3,
                card: None,
            },
        }
    }

    /// Headless output is bounded, and the overflow is
    /// one explicit record rather than silence.
    #[test]
    fn the_hdl_collector_bounds_its_text_with_one_truncation_record() {
        // The first two records are exactly nine bytes.
        let collector = HdlOutputCollector::bounded(9);
        for text in ["abcd\n", "efg\n", "hij\n", "klm\n"] {
            collector.emit(&hdl_record(text));
        }
        let records = collector.take();
        let texts: Vec<_> = records.iter().map(|record| record.text.as_str()).collect();
        assert_eq!(texts[..2], ["abcd\n", "efg\n"]);
        assert_eq!(records.len(), 3);
        assert_eq!(
            records[2].stream,
            HdlStream::Diagnostic {
                severity: HdlSeverity::Warning
            }
        );
        assert!(records[2].text.contains("9 byte bound"));
        // Everything after the bound is dropped, not only the crossing record.
        collector.emit(&hdl_record("n\n"));
        assert!(collector.take().is_empty());
        assert_eq!(
            HdlOutputCollector::new().limit,
            HdlOutputCollector::DEFAULT_MAX_BYTES
        );
    }

    /// A testbench that reports an error after a runaway transcript still
    /// fails: its `$error` records outlast the text bound, the first ones
    /// whole and the rest counted.
    #[test]
    fn the_hdl_collector_keeps_errors_past_its_bound() {
        let error = |text: &str| HdlOutputRecord {
            stream: HdlStream::Diagnostic {
                severity: HdlSeverity::Error,
            },
            ..hdl_record(text)
        };
        let is_error = |record: &HdlOutputRecord| {
            record.stream
                == HdlStream::Diagnostic {
                    severity: HdlSeverity::Error,
                }
        };
        let collector = HdlOutputCollector::bounded(9);
        collector.emit(&hdl_record("abcdefgh\n"));
        // The record that crosses the bound is itself an error.
        collector.emit(&error("first\n"));
        collector.emit(&hdl_record("runaway\n"));
        for _ in 0..HdlOutputCollector::ERRORS_KEPT_PAST_BOUND + 2 {
            collector.emit(&error("again\n"));
        }

        let records = collector.take();
        assert_eq!(records[0].text, "abcdefgh\n");
        assert!(records[1].text.contains("9 byte bound"), "{:?}", records[1]);
        assert_eq!(records[2].text, "first\n");
        assert!(records.iter().all(|record| record.text != "runaway\n"));
        assert_eq!(
            records.iter().filter(|record| is_error(record)).count(),
            HdlOutputCollector::ERRORS_KEPT_PAST_BOUND
        );
        let count = records.last().expect("the dropped errors are counted");
        assert_eq!(
            count.stream,
            HdlStream::Diagnostic {
                severity: HdlSeverity::Warning
            }
        );
        assert_eq!(
            count.text,
            "3 further errors past the HDL output bound were dropped"
        );

        // A later take counts only what was dropped since.
        collector.emit(&error("late\n"));
        let records = collector.take();
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(
            records[0].text,
            "1 further error past the HDL output bound was dropped"
        );
    }
}
