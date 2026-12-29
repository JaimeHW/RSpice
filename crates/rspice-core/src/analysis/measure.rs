//! Measurement Engine for SPICE .MEAS statements
//!
//! Provides automated measurement extraction from simulation results including:
//! - Rise/fall time measurements
//! - Delay measurements (TRIG/TARG)
//! - Min/Max/Peak-to-peak values
//! - Average and RMS calculations
//! - FIND...WHEN conditional measurements
//!
//! # Example
//! ```ignore
//! .MEAS TRAN delay TRIG V(in) VAL=0.5 RISE=1 TARG V(out) VAL=0.5 RISE=1
//! .MEAS TRAN rise_time TRIG V(out) VAL=0.1 RISE=1 TARG V(out) VAL=0.9 RISE=1
//! .MEAS TRAN vmax MAX V(out)
//! .MEAS TRAN vpp PP V(out)
//! .MEAS TRAN vavg AVG V(out)
//! ```

use super::measure_signals::MeasureParameters;
use crate::Value;
use crate::netlist::canonical_symbol;
use crate::netlist::measure::OnOffStatistic;
use crate::netlist::measure::XYCE_DEFAULT_MEASURE_MINVAL;
use rspice_veriloga_runtime::arithmetic::ScaledValue;
use std::collections::HashMap;

pub(crate) mod continuous;
pub(crate) mod events;
mod fourier;
mod spectrum;
pub(crate) mod stream;

pub use continuous::stream::TranContinuousStream;
pub use stream::TranMeasureStream;

/// The waveform a `.MEASURE` statement is evaluated over: the independent axis
/// it walks, the dependent signals it can name, and the index at which each
/// stepped segment begins. Every evaluator needs the axis and the signals
/// together -- a value without its coordinate is not a measurement -- and the
/// ones that resolve `AT`/`WHEN` need the segment boundaries with them.
/// The part of the axis a measurement is allowed to look at: the `FROM`/`TO`
/// bounds, the `TD` delay before the search may begin, and the `MINVAL`
/// magnitude below which a crossing is treated as noise rather than an event.
/// Xyce resolves an event against all four together, so a helper handed three
/// of them would be searching a window nobody described.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MeasureWindow {
    pub(crate) from: Option<Value>,
    pub(crate) to: Option<Value>,
    pub(crate) td: Option<Value>,
    pub(crate) minval: Value,
}

/// Where a `FIND`/`DERIV` statement is evaluated: an explicit `AT` coordinate,
/// or the first point at which a `WHEN` condition holds. Exactly one of the
/// two is authored, and the resolver needs to see which.
#[derive(Clone, Copy)]
struct MeasureLocator<'a> {
    at: Option<Value>,
    when: Option<&'a WhenCondition>,
}

/// The reference an `ERROR` measurement compares against: the file to read,
/// the norm to apply, and which of its columns carry the independent and
/// dependent values.
#[derive(Clone, Copy)]
struct FileErrorReference<'a> {
    file: &'a str,
    reference_data: Option<&'a str>,
    norm: FileErrorNorm,
    independent_column: Option<isize>,
    dependent_column: usize,
}

/// Which extremum a `MIN`/`MAX` statement reports, over which part of the axis.
#[derive(Clone, Copy)]
struct ExtremaRequest {
    from: Option<Value>,
    to: Option<Value>,
    output: ExtremaOutput,
    is_max: bool,
    crossing: Option<RiseFallCrossTracker>,
}

/// A Xyce RISE, FALL or CROSS window on a MAX, MIN or PP measure, fed the
/// value at each step of the measure's time window in turn
/// (Extrema::updateTran, N_IO_MeasureExtrema.C:109-162;
/// Base::withinRiseFallCrossWindow, N_IO_MeasureBase.C:774-864).
///
/// The first step seeds the previous value, so a DC offset is no rise.
/// Without RFC_LEVEL a rise or fall begins where the signal turns; with it,
/// where the signal crosses the level, and CROSS always counts crossings of
/// the level (0 by default). LAST restarts the window at each new one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RiseFallCrossTracker {
    occurrence: EventOccurrence,
    level: Option<Value>,
    previous: Option<Value>,
    rising: bool,
    falling: bool,
    rises: isize,
    falls: isize,
    crosses: isize,
}

impl RiseFallCrossTracker {
    pub(crate) fn of(crossing: Option<EventOccurrence>, level: Option<Value>) -> Option<Self> {
        crossing.map(|occurrence| Self {
            occurrence,
            level,
            previous: None,
            rising: false,
            falling: false,
            rises: 0,
            falls: 0,
            crosses: 0,
        })
    }

    /// Whether the step of `value` is in the window: `None` when it is
    /// not, and `Some(true)` when it opens a new LAST window, which
    /// discards the steps before it.
    pub(crate) fn step(&mut self, value: Value) -> Option<bool> {
        let level = self.level.unwrap_or(0.0);
        let last = self.previous.replace(value).unwrap_or(value);
        let (mut new_rise, mut new_fall) = (false, false);
        if self.level.is_some() {
            if value - level >= 0.0 && last - level < 0.0 {
                self.rises += 1;
                new_rise = true;
            } else if value - level <= 0.0 && last - level > 0.0 {
                self.falls += 1;
                new_fall = true;
            }
        } else {
            if value > last && !self.rising {
                (self.rising, self.falling) = (true, false);
                self.rises += 1;
                new_rise = true;
            }
            if value < last && !self.falling {
                (self.rising, self.falling) = (false, true);
                self.falls += 1;
                new_fall = true;
            }
        }
        let new_cross = (value - level <= 0.0 && last - level > 0.0)
            || (value - level >= 0.0 && last - level < 0.0);
        if new_cross {
            self.crosses += 1;
        }
        let (count, opened) = match self.occurrence.edge {
            EdgeType::Rise => (self.rises, new_rise),
            EdgeType::Fall => (self.falls, new_fall),
            EdgeType::Cross => (self.crosses, new_cross),
        };
        let number = self.occurrence.number;
        ((number < 0 && count > 0) || number == count).then_some(number < 0 && opened)
    }

    /// The steps of the window, in order, or why there are none: as Xyce
    /// reports it, what the signal did in the time window instead.
    fn select(
        mut self,
        samples: impl Iterator<Item = (Value, Value)>,
    ) -> Result<Vec<(Value, Value)>, String> {
        let mut window = Vec::new();
        for (axis, value) in samples {
            if let Some(restart) = self.step(value) {
                if restart {
                    window.clear();
                }
                window.push((axis, value));
            }
        }
        if !window.is_empty() {
            return Ok(window);
        }
        Err(self.absent())
    }

    /// Why a window holds no step: as Xyce reports it, what the signal did in the time window
    /// instead.
    pub(crate) fn absent(&self) -> String {
        let edge = match self.occurrence.edge {
            EdgeType::Rise => "RISE",
            EdgeType::Fall => "FALL",
            EdgeType::Cross => "CROSS",
        };
        let requested = match self.occurrence.number {
            number if number < 0 => edge.to_string(),
            number => format!("{edge}={number}"),
        };
        format!(
            "no {requested} in the window, which has {} rises, {} falls and {} crossings",
            self.rises, self.falls, self.crosses
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MeasureData<'a, 'b> {
    pub(crate) axis: &'a [Value],
    pub(crate) signals: &'a HashMap<String, &'b [Value]>,
    pub(crate) segment_starts: &'a [usize],
}

/// Continuous delay pairs belong to one traversal of the inner axis.
/// Keep original row indices so expressions and sampled signals stay aligned.
fn delay_ranges(data: MeasureData<'_, '_>) -> impl Iterator<Item = std::ops::Range<usize>> {
    data.segment_starts
        .iter()
        .copied()
        .chain(std::iter::once(data.axis.len()))
        .scan(0, |start, end| Some(std::mem::replace(start, end)..end))
}

// The statement types describe a parsed `.MEAS` card, so they live with the
// rest of the deck syntax in `netlist::measure`. They are re-exported here
// because this is where callers expect to find them, and because the engine
// below is the only thing that gives them meaning.
pub use crate::netlist::measure::{
    EdgeType, ErrorFunctionNorm, EventOccurrence, ExtremaOutput, FileErrorNorm, MeasureExpression,
    MeasureOperand, MeasurePrintPolicy, MeasureStatement, MeasureType, TrigSpec, TriggerEvent,
    WhenCondition,
};

//=============================================================================
// Measurement Engine
//=============================================================================

/// Result of a measurement
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureResult {
    /// Measurement name
    pub name: String,
    /// Numeric payload, when the measurement produced one. A failed GOAL/TOL
    /// or FAILVALUE check retains its numeric payload; inspect [`Self::passed`]
    /// and [`Self::error`] for the measurement outcome.
    pub value: Option<Value>,
    /// Exact dependent scalar produced by the measurement before an output
    /// projection such as Xyce `MIN/MAX OUTPUT=TIME|FREQ|SV` replaces the
    /// published value with an independent-axis location. For ordinary
    /// measurements this is identical to [`Self::value`].
    pub raw_value: Option<Value>,
    /// Error message if failed
    pub error: Option<String>,
    /// Whether the measurement produced a value and every authored GOAL/TOL
    /// and FAILVALUE verification contract passed.
    pub passed: bool,
    /// The declared goal, when the statement carried one.
    pub expected: Option<Value>,
    /// The effective tolerance applied to the goal check.
    pub tolerance: Option<Value>,
    /// Authored Xyce `FAILVALUE` threshold, when present.
    pub failure_limit: Option<Value>,
    /// Whether `abs(raw_value) >= failure_limit`. This remains independently
    /// observable when another contract (for example `GOAL/TOL`) also fails.
    pub failure_limit_exceeded: bool,
    /// Independent-axis location associated with a point or extrema result.
    ///
    /// Xyce reports this metadata alongside scalar `AT`, `WHEN`, `MIN`, and
    /// `MAX` measurements. Keeping it typed prevents output adapters and
    /// regression oracles from reverse-engineering the event from a value.
    pub event_axis: Option<Value>,
    /// Physical units from the producer. Absent on historical/untyped results.
    pub units: Option<super::MeasurementUnits>,
}

impl MeasureResult {
    /// Convert only the published value; authored GOAL/TOL and FAILVALUE
    /// contracts remain in their original units. Historical metadata absence
    /// retains its numeric interpretation; an explicit unknown unit refuses
    /// a requested conversion.
    pub fn value_in_unit(&self, requested: &str) -> Result<Option<Value>, String> {
        match (&self.units, self.value) {
            (Some(units), Some(value)) if !requested.trim().is_empty() => {
                units.value.convert_value(value, requested).map(Some)
            }
            _ => Ok(self.value),
        }
    }

    pub fn success(name: &str, value: Value) -> Self {
        Self {
            name: name.to_string(),
            value: Some(value),
            raw_value: Some(value),
            error: None,
            passed: true,
            expected: None,
            tolerance: None,
            failure_limit: None,
            failure_limit_exceeded: false,
            event_axis: None,
            units: None,
        }
    }

    pub fn failed(name: &str, error: &str) -> Self {
        Self {
            name: name.to_string(),
            value: None,
            raw_value: None,
            error: Some(error.to_string()),
            passed: false,
            expected: None,
            tolerance: None,
            failure_limit: None,
            failure_limit_exceeded: false,
            event_axis: None,
            units: None,
        }
    }

    /// Build a failed scalar result while retaining every verification
    /// contract authored on the originating statement.
    ///
    /// Evaluation failures have no raw value, so they cannot exceed a
    /// `FAILVALUE` threshold. The authored threshold and GOAL/TOL metadata
    /// remain observable, and the original evaluation error keeps priority.
    pub(super) fn failed_for_statement(statement: &MeasureStatement, error: &str) -> Self {
        Self::failed(&statement.name, error).check_contract(statement)
    }

    fn with_event_axis(mut self, event_axis: Value) -> Self {
        self.event_axis = Some(event_axis);
        self
    }

    fn with_output_projection(mut self, value: Value) -> Self {
        self.value = Some(value);
        self
    }

    /// Apply a statement's verification contracts to a computed result.
    pub(super) fn check_contract(mut self, statement: &MeasureStatement) -> Self {
        // A failed spectral ratio cannot become an available value through
        // a default, GOAL or FAILVALUE. Other analyses also represent valid
        // extended-real quantities, e.g. the dB level of a grounded node.
        if matches!(
            statement.measure_type,
            MeasureType::Fourier { .. } | MeasureType::FftMetric { .. }
        ) && self.raw_value.is_some_and(|raw| !raw.is_finite())
        {
            self = Self::failed(&statement.name, "spectral ratio is non-finite");
        }
        if let Some(raw_value) = self.raw_value
            && statement.fail_value.is_some()
            && !raw_value.is_finite()
        {
            self.passed = false;
            self.error
                .get_or_insert_with(|| format!("measurement raw value is non-finite: {raw_value}"));
        }

        if let Some(goal) = statement.goal {
            if !goal.is_finite() {
                self.passed = false;
                self.error
                    .get_or_insert_with(|| format!("GOAL must be finite, got {goal}"));
                self.expected = Some(goal);
                self.tolerance = statement.tolerance;
            } else {
                let tolerance = statement
                    .tolerance
                    .unwrap_or_else(|| (goal.abs() * 0.01).max(1e-12));
                self.expected = Some(goal);
                self.tolerance = Some(tolerance);
                if !tolerance.is_finite() || tolerance < 0.0 {
                    self.passed = false;
                    self.error.get_or_insert_with(|| {
                        format!("TOL must be a finite non-negative value, got {tolerance}")
                    });
                } else if let Some(value) = self.value {
                    if value.is_nan() {
                        self.passed = false;
                        self.error
                            .get_or_insert_with(|| "measurement value is NaN".to_string());
                    } else if (value - goal).abs() > tolerance {
                        self.passed = false;
                        self.error.get_or_insert_with(|| {
                            format!(
                                "value {value:e} misses GOAL {goal:e} (tolerance {tolerance:e})"
                            )
                        });
                    }
                }
            }
        }

        self.failure_limit = statement.fail_value;
        if let (Some(value), Some(limit)) = (self.raw_value, statement.fail_value) {
            self.failure_limit_exceeded = value.abs() >= limit;
            if self.failure_limit_exceeded {
                self.passed = false;
                self.error.get_or_insert_with(|| {
                    format!("measurement magnitude {value:e} meets or exceeds FAILVALUE {limit:e}")
                });
            }
        }
        self
    }
}

/// One row produced by an Xyce continuous point-event measurement.
///
/// `value` is the value written to the measurement's output column.  Point
/// measurements retain their interpolated independent-axis location in
/// `event_axis`; delay measurements instead retain the independently matched
/// trigger and target locations.  Keeping this provenance avoids forcing
/// output adapters to reverse-engineer event locations from a scalar value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuousMeasureVerificationFailure {
    /// A FAILVALUE comparison cannot classify a NaN or infinity as passing.
    NonFiniteRawValue,
    /// A malformed programmatic threshold must not silently disable checking.
    NonFiniteFailureLimit,
    /// The inclusive `abs(raw_value) >= FAILVALUE` contract was met.
    FailureLimitExceeded,
}

/// Typed independent-axis provenance for one continuous measurement row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContinuousMeasureCoordinate {
    Point {
        axis: Value,
    },
    Delay {
        trigger_axis: Value,
        target_axis: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContinuousMeasureRecord {
    /// Published record value.
    pub value: Value,
    /// Exact dependent value to which verification contracts apply. This is
    /// additive to `value` so future output projections cannot accidentally
    /// verify an independent-axis coordinate instead.
    pub raw_value: Value,
    pub event_axis: Option<Value>,
    pub trigger_axis: Option<Value>,
    pub target_axis: Option<Value>,
    /// Authored Xyce FAILVALUE threshold for this row.
    pub failure_limit: Option<Value>,
    /// Exact inclusive comparator verdict.
    pub failure_limit_exceeded: bool,
    /// Per-record verification outcome.
    pub passed: bool,
    /// Typed reason for a failed per-record verification contract.
    pub verification_failure: Option<ContinuousMeasureVerificationFailure>,
}

impl ContinuousMeasureRecord {
    fn point(value: Value, event_axis: Value) -> Self {
        Self {
            value,
            raw_value: value,
            event_axis: Some(event_axis),
            trigger_axis: None,
            target_axis: None,
            failure_limit: None,
            failure_limit_exceeded: false,
            passed: true,
            verification_failure: None,
        }
    }

    fn delay(trigger_axis: Value, target_axis: Value) -> Self {
        Self {
            value: target_axis - trigger_axis,
            raw_value: target_axis - trigger_axis,
            event_axis: None,
            trigger_axis: Some(trigger_axis),
            target_axis: Some(target_axis),
            failure_limit: None,
            failure_limit_exceeded: false,
            passed: true,
            verification_failure: None,
        }
    }

    fn check_fail_value(mut self, failure_limit: Option<Value>) -> Self {
        self.failure_limit = failure_limit;
        let Some(limit) = failure_limit else {
            return self;
        };
        self.verification_failure = if !self.raw_value.is_finite() {
            Some(ContinuousMeasureVerificationFailure::NonFiniteRawValue)
        } else if !limit.is_finite() {
            Some(ContinuousMeasureVerificationFailure::NonFiniteFailureLimit)
        } else {
            self.failure_limit_exceeded = self.raw_value.abs() >= limit;
            self.failure_limit_exceeded
                .then_some(ContinuousMeasureVerificationFailure::FailureLimitExceeded)
        };
        self.passed = self.verification_failure.is_none();
        self
    }

    /// Independent-axis coordinate retained for this row.
    pub fn coordinate(&self) -> Option<ContinuousMeasureCoordinate> {
        match (self.event_axis, self.trigger_axis, self.target_axis) {
            (Some(axis), None, None) => Some(ContinuousMeasureCoordinate::Point { axis }),
            (None, Some(trigger_axis), Some(target_axis)) => {
                Some(ContinuousMeasureCoordinate::Delay {
                    trigger_axis,
                    target_axis,
                })
            }
            _ => None,
        }
    }

    /// Stable human-readable verification diagnostic for reporting adapters.
    pub fn verification_failure_message(&self) -> Option<String> {
        match self.verification_failure? {
            ContinuousMeasureVerificationFailure::NonFiniteRawValue => Some(format!(
                "continuous measurement raw value is non-finite: {}",
                self.raw_value
            )),
            ContinuousMeasureVerificationFailure::NonFiniteFailureLimit => Some(format!(
                "continuous measurement FAILVALUE must be finite, got {}",
                self.failure_limit.unwrap_or(Value::NAN)
            )),
            ContinuousMeasureVerificationFailure::FailureLimitExceeded => Some(format!(
                "continuous measurement magnitude {:e} meets or exceeds FAILVALUE {:e}",
                self.raw_value,
                self.failure_limit.unwrap_or(Value::NAN)
            )),
        }
    }
}

/// Vector-valued result of a `*_CONT` point-event measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct ContinuousMeasureResult {
    pub name: String,
    pub records: Vec<ContinuousMeasureRecord>,
    pub failure: Option<String>,
    /// Xyce retains a successfully located TRIG or TARG endpoint even when
    /// its counterpart is absent and the delay measure is FAILED.
    pub failure_metadata: Option<ContinuousMeasureFailureMetadata>,
}

/// How a continuous measurement's per-record verdicts become one verdict for
/// the stream.
///
/// The rule is part of the result, not of whatever renders it: CSV, JSON,
/// JUnit and TAP all report the same policy beside the same records, and none
/// of them decides what an aggregate means. Its `Display` form is the stable
/// identifier those formats write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContinuousMeasureAggregatePolicy {
    /// Evaluation must succeed and every retained record must pass its own
    /// verification contract.
    #[default]
    AllRecordsMustPass,
}

impl std::fmt::Display for ContinuousMeasureAggregatePolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AllRecordsMustPass => formatter.write_str("all_records_must_pass"),
        }
    }
}

/// Partial event provenance retained for a failed continuous delay measure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContinuousMeasureFailureMetadata {
    pub trigger_axis: Option<Value>,
    pub target_axis: Option<Value>,
}

impl ContinuousMeasureResult {
    fn failed(name: &str, failure: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            records: Vec::new(),
            failure: Some(failure.into()),
            failure_metadata: None,
        }
    }

    fn failed_delay(
        name: &str,
        trigger_axis: Option<Value>,
        target_axis: Option<Value>,
        failure: impl Into<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            records: Vec::new(),
            failure: Some(failure.into()),
            failure_metadata: Some(ContinuousMeasureFailureMetadata {
                trigger_axis,
                target_axis,
            }),
        }
    }

    /// The rule [`Self::passed`] applies, which every report format names
    /// beside the stream's records.
    pub const fn aggregate_policy(&self) -> ContinuousMeasureAggregatePolicy {
        ContinuousMeasureAggregatePolicy::AllRecordsMustPass
    }

    /// Apply [`Self::aggregate_policy`]: evaluation must succeed and every
    /// emitted record must pass its own verification contract. Failed records
    /// remain present.
    pub fn passed(&self) -> bool {
        self.failure.is_none()
            && !self.records.is_empty()
            && self.records.iter().all(|record| record.passed)
    }

    /// Validate the mutually exclusive success/failure representation and
    /// the structural validity of published records. Numeric fields retain
    /// IEEE extended-real values, including NaN, to distinguish a computed
    /// undefined result from an event that was never found.
    pub fn validate_invariants(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() {
            return Err("continuous measurement name is empty");
        }
        match self.failure.as_ref() {
            Some(failure) => {
                if failure.trim().is_empty() {
                    return Err("continuous measurement failure reason is empty");
                }
                if !self.records.is_empty() {
                    return Err("failed continuous measurement contains successful records");
                }
            }
            None => {
                if self.records.is_empty() {
                    return Err("successful continuous measurement contains no records");
                }
                if self.failure_metadata.is_some() {
                    return Err("successful continuous measurement contains failure metadata");
                }
                for record in &self.records {
                    if record.coordinate().is_none() {
                        return Err(
                            "continuous measurement record has invalid coordinate metadata",
                        );
                    }
                    let expected_failure = match record.failure_limit {
                        None => None,
                        Some(_) if !record.raw_value.is_finite() => {
                            Some(ContinuousMeasureVerificationFailure::NonFiniteRawValue)
                        }
                        Some(limit) if !limit.is_finite() => {
                            Some(ContinuousMeasureVerificationFailure::NonFiniteFailureLimit)
                        }
                        Some(limit) if record.raw_value.abs() >= limit => {
                            Some(ContinuousMeasureVerificationFailure::FailureLimitExceeded)
                        }
                        Some(_) => None,
                    };
                    if record.verification_failure != expected_failure {
                        return Err(
                            "continuous measurement typed verification failure is inconsistent",
                        );
                    }
                    if record.passed != expected_failure.is_none() {
                        return Err("continuous measurement record verdict is inconsistent");
                    }
                    if record.failure_limit_exceeded
                        != matches!(
                            expected_failure,
                            Some(ContinuousMeasureVerificationFailure::FailureLimitExceeded)
                        )
                    {
                        return Err("continuous measurement FAILVALUE verdict is inconsistent");
                    }
                }
            }
        }
        Ok(())
    }
}

//=============================================================================
// Measurement Engine
//=============================================================================

/// Normalize a serialized measurement signal name under SPICE's
/// case-insensitive hierarchy namespace.
pub fn canonical_measure_signal_name(name: &str) -> String {
    canonical_symbol(
        &name
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>(),
    )
}

/// A finite right-hand limit paired with a published (incoming) branch
/// observation. Its time is the accepted row's exact physical time.
pub(crate) const OUTGOING_PREFIX: &str = "\0RSPICE_MEASURE_OUTGOING\0";

pub(crate) fn outgoing_name(signal: &str) -> String {
    // Keep the exact spelling just like the incoming index. A voltage
    // named R1.P and device power R1:P can coexist. The canonical index
    // already normalizes unambiguous hierarchy separators.
    format!("{OUTGOING_PREFIX}{}", signal.to_ascii_uppercase())
}

/// Resolve a signal under SPICE's case-insensitive hierarchy namespace.
/// Distinct columns that collapse under case/separator/whitespace
/// normalization fail closed instead of depending on `HashMap` iteration.
/// Look up an explicit device observable first. Only a missing current
/// parameter falls back to the device's two-terminal branch.
pub(crate) fn branch_current_parameter(name: &str) -> Option<&str> {
    let (device, parameter) = crate::naming::device_value_name(name)?;
    parameter.eq_ignore_ascii_case("I").then_some(device)
}

fn lookup_signal<'a>(signals: &HashMap<String, &'a [Value]>, name: &str) -> Option<&'a [Value]> {
    // An exact key represents the execution adapter's authoritative physical
    // spelling and preserves the long-standing solution-node-first contract.
    // Alias projection performs its own ambiguity check before this layer.
    if let Some(signal) = signals.get(name) {
        return Some(*signal);
    }
    if let Some(signal) = signals.get(&canonical_measure_signal_index_key(name)) {
        return Some(*signal);
    }
    // Several signals share that name once its separators are read alike: the
    // node `X1.gm` and the variable `X1:gm`. The one with this separator, in
    // any case, answers if there is one.
    let mut spelled = signals
        .iter()
        .filter(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, waveform)| *waveform);
    let Some(first) = spelled.next() else {
        let device = branch_current_parameter(name)?;
        return lookup_signal(signals, &format!("I({device})"));
    };
    spelled
        .all(|other| std::ptr::eq(first, other))
        .then_some(first)
}

const CANONICAL_MEASURE_SIGNAL_INDEX_PREFIX: &str = "\0RSPICE_MEASURE_CANONICAL\0";

fn canonical_measure_signal_index_key(name: &str) -> String {
    format!(
        "{CANONICAL_MEASURE_SIGNAL_INDEX_PREFIX}{}",
        canonical_measure_signal_name(name)
    )
}

/// Clone one adapter-owned signal view and add an internal O(1) canonical
/// lookup namespace. Exact authored keys remain authoritative; ambiguous
/// normalized spellings deliberately receive no index entry.
fn index_measure_signals<'a>(
    signals: &HashMap<String, &'a [Value]>,
) -> HashMap<String, &'a [Value]> {
    // NoAbort cannot return the only error produced by this indexing helper.
    index_measure_signals_with_abort(signals, &crate::abort_signal::NoAbort)
        .expect("NoAbort never cancels signal indexing")
}

fn index_measure_signals_with_abort<'a>(
    signals: &HashMap<String, &'a [Value]>,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<HashMap<String, &'a [Value]>, crate::SimulationError> {
    let mut indexed = HashMap::new();
    let mut canonical = HashMap::<String, (&'a [Value], bool)>::with_capacity(signals.len());
    for (index, (name, waveform)) in signals.iter().enumerate() {
        continuous::poll(abort, index)?;
        indexed.insert(name.clone(), *waveform);
        if name.starts_with(CANONICAL_MEASURE_SIGNAL_INDEX_PREFIX) {
            continue;
        }
        canonical
            .entry(canonical_measure_signal_name(name))
            .and_modify(|(existing, ambiguous)| {
                if existing.len() != waveform.len()
                    || !std::ptr::eq(existing.as_ptr(), waveform.as_ptr())
                {
                    *ambiguous = true;
                }
            })
            .or_insert((*waveform, false));
    }
    for (index, (name, (waveform, ambiguous))) in canonical.into_iter().enumerate() {
        continuous::poll(abort, index)?;
        if !ambiguous {
            indexed.insert(
                format!("{CANONICAL_MEASURE_SIGNAL_INDEX_PREFIX}{name}"),
                waveform,
            );
        }
    }
    Ok(indexed)
}

fn strictly_monotonic_direction(axis: &[Value]) -> Result<bool, String> {
    if axis.is_empty() {
        return Err("non-DC ERROR simulation axis is empty".to_string());
    }
    if axis.len() == 1 {
        return Ok(true);
    }
    let ascending = axis[1] > axis[0];
    if axis[1] == axis[0]
        || axis.windows(2).any(|window| {
            if ascending {
                window[1] <= window[0]
            } else {
                window[1] >= window[0]
            }
        })
    {
        return Err("non-DC ERROR simulation axis must be strictly monotonic".to_string());
    }
    Ok(ascending)
}

/// The reference axis and values a non-DC file-backed ERROR compares with: the
/// `INDEPVARCOL` and `DEPVARCOL` columns of its file, the axis non-negative and
/// never falling.
pub(super) fn file_error_reference_columns(
    file: &str,
    reference_data: Option<&str>,
    independent_column: Option<isize>,
    dependent_column: usize,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let Some(independent_column) = independent_column else {
        return Err("non-DC ERROR requires a non-negative INDEPVARCOL".to_string());
    };
    let Ok(independent_column) = usize::try_from(independent_column) else {
        return Err("non-DC ERROR requires a non-negative INDEPVARCOL".to_string());
    };
    if independent_column == dependent_column {
        return Err("non-DC ERROR requires different INDEPVARCOL and DEPVARCOL values".to_string());
    }
    let comparison = match super::measure_file::read_error_comparison_columns(
        file,
        reference_data,
        Some(independent_column),
        dependent_column,
    ) {
        Ok(columns) => columns,
        Err(error) => {
            return Err(format!(
                "could not load ERROR comparison file '{file}': {error}"
            ));
        }
    };
    let reference_axis = comparison
        .independent
        .expect("requested ERROR independent column must be returned");
    if reference_axis.first().is_some_and(|value| *value < 0.0)
        || reference_axis
            .windows(2)
            .any(|window| window[1] < window[0])
    {
        return Err(
            "non-DC ERROR comparison axis must be monotonically increasing and non-negative"
                .to_string(),
        );
    }
    Ok((reference_axis, comparison.dependent))
}

/// A non-DC file-backed ERROR's norm: the simulated waveform's Akima
/// interpolant at each reference axis value against the reference there.
pub(super) fn file_error_interpolated(
    axis: &[Value],
    signal: &[Value],
    reference_axis: &[Value],
    reference: &[Value],
    norm: FileErrorNorm,
) -> Result<Value, String> {
    let interpolator = AkimaInterpolator::new(axis, signal)?;
    let mut norms = FileErrorNorms::default();
    for (&reference_axis_value, &reference) in reference_axis.iter().zip(reference) {
        norms.push(interpolator.evaluate(reference_axis_value), reference);
    }
    Ok(norms.value(norm))
}

/// The L1, L2 and infinity norms of a file-backed ERROR's differences, one
/// pair at a time in the reference's order.
#[derive(Default)]
pub(super) struct FileErrorNorms {
    l1: Value,
    l1_compensation: Value,
    l2: Value,
    infinity: Value,
}

impl FileErrorNorms {
    #[inline]
    pub(super) fn push(&mut self, simulated: Value, reference: Value) {
        let difference = simulated - reference;
        let magnitude = difference.abs();
        self.infinity = self.infinity.max(magnitude);
        // Neumaier-compensated L1 and hypot-folded L2 preserve useful
        // precision and avoid intermediate square overflow/underflow.
        let next_l1 = self.l1 + magnitude;
        if self.l1.abs() >= magnitude {
            self.l1_compensation += (self.l1 - next_l1) + magnitude;
        } else {
            self.l1_compensation += (magnitude - next_l1) + self.l1;
        }
        self.l1 = next_l1;
        self.l2 = self.l2.hypot(difference);
    }

    pub(super) fn value(&self, norm: FileErrorNorm) -> Value {
        match norm {
            FileErrorNorm::Infinity => self.infinity,
            FileErrorNorm::L1 => self.l1 + self.l1_compensation,
            FileErrorNorm::L2 => self.l2,
        }
    }
}

/// The two slopes Akima extrapolates past an end of the data from the
/// nearest data slope and the next one in: one interval out, then two.
#[inline]
pub(super) fn akima_end_slopes(nearest: Value, next: Value) -> (Value, Value) {
    (2.0 * nearest - next, 3.0 * nearest - 2.0 * next)
}

/// Akima's derivative at a point from the four slopes around it, the two
/// below it first.
#[inline]
pub(super) fn akima_derivative(slopes: [Value; 4]) -> Value {
    let upper_weight = (slopes[3] - slopes[2]).abs();
    let lower_weight = (slopes[1] - slopes[0]).abs();
    if upper_weight + lower_weight == 0.0 {
        0.5 * (slopes[1] + slopes[2])
    } else {
        (upper_weight * slopes[1] + lower_weight * slopes[2]) / (upper_weight + lower_weight)
    }
}

/// The cubic's coefficients over an interval `dx` wide with data slope
/// `slope` and Akima derivatives `start` and `end` at its ends.
#[inline]
pub(super) fn akima_coefficients(slope: Value, dx: Value, start: Value, end: Value) -> [Value; 3] {
    [
        start,
        (3.0 * slope - 2.0 * start - end) / dx,
        (start + end - 2.0 * slope) / (dx * dx),
    ]
}

/// The cubic of an interval starting at `value`, `delta` along it.
#[inline]
pub(super) fn akima_cubic(value: Value, coefficients: [Value; 3], delta: Value) -> Value {
    let [p1, p2, p3] = coefficients;
    value + delta * (p1 + delta * (p2 + p3 * delta))
}

struct AkimaInterpolator {
    axis: Vec<Value>,
    signal: Vec<Value>,
    p1: Vec<Value>,
    p2: Vec<Value>,
    p3: Vec<Value>,
}

impl AkimaInterpolator {
    fn new(axis: &[Value], signal: &[Value]) -> Result<Self, String> {
        let ascending = strictly_monotonic_direction(axis)?;
        let mut axis = axis.to_vec();
        let mut signal = signal.to_vec();
        if !ascending {
            axis.reverse();
            signal.reverse();
        }
        let size = axis.len();
        let mut slopes = vec![0.0; size + 3];
        for index in 0..size.saturating_sub(1) {
            slopes[index + 2] = accepted_row_secant_slope(
                axis[index],
                signal[index],
                axis[index + 1],
                signal[index + 1],
            );
        }
        (slopes[1], slopes[0]) = akima_end_slopes(slopes[2], slopes[3]);
        (slopes[size + 1], slopes[size + 2]) = akima_end_slopes(slopes[size], slopes[size - 1]);

        let derivatives = (0..size)
            .map(|index| {
                akima_derivative([
                    slopes[index],
                    slopes[index + 1],
                    slopes[index + 2],
                    slopes[index + 3],
                ])
            })
            .collect::<Vec<_>>();
        let mut p1 = vec![0.0; size];
        let mut p2 = vec![0.0; size];
        let mut p3 = vec![0.0; size];
        for index in 0..size.saturating_sub(1) {
            let dx = axis[index + 1] - axis[index];
            [p1[index], p2[index], p3[index]] = akima_coefficients(
                slopes[index + 2],
                dx,
                derivatives[index],
                derivatives[index + 1],
            );
        }
        Ok(Self {
            axis,
            signal,
            p1,
            p2,
            p3,
        })
    }

    fn evaluate(&self, target: Value) -> Value {
        if self.axis.len() == 1 {
            return self.signal[0];
        }
        let mut lower = 0usize;
        let mut upper = self.axis.len() - 1;
        while upper > lower + 1 {
            let middle = (upper + lower) >> 1;
            if self.axis[middle] > target {
                upper = middle;
            } else {
                lower = middle;
            }
        }
        let delta = target - self.axis[lower];
        akima_cubic(
            self.signal[lower],
            [self.p1[lower], self.p2[lower], self.p3[lower]],
            delta,
        )
    }
}

/// Engine for processing .MEAS statements on simulation results
pub struct MeasureEngine {
    /// Registered measurements
    measurements: Vec<MeasureStatement>,
    /// Xyce compatibility switch for the legacy non-continuous TRAN
    /// RiseFallDelay implementation. Modern TrigTarg remains mandatory for
    /// every other analysis and for all continuous measurement modes.
    use_legacy_tran_trig_targ: bool,
    /// The `D()`/`E()` operands of a transient run's cards, read as step
    /// functions on the run's exact event instants.
    events: Option<std::sync::Arc<events::EventOperands>>,
    /// The statements a streamed evaluation plans or has read, in place of evaluating them
    /// over the slices (see [`stream`]).
    streamed: Option<std::sync::Arc<stream::StreamedStatements>>,
}

impl MeasureEngine {
    pub fn new() -> Self {
        Self {
            measurements: Vec::new(),
            use_legacy_tran_trig_targ: false,
            events: None,
            streamed: None,
        }
    }

    pub(crate) fn set_streamed(
        &mut self,
        streamed: Option<std::sync::Arc<stream::StreamedStatements>>,
    ) {
        self.streamed = streamed;
    }

    pub(crate) fn set_use_legacy_tran_trig_targ(&mut self, enabled: bool) {
        self.use_legacy_tran_trig_targ = enabled;
    }

    pub(crate) fn set_event_operands(
        &mut self,
        events: Option<std::sync::Arc<events::EventOperands>>,
    ) {
        self.events = events;
    }

    /// Add a measurement to be evaluated
    pub fn add(&mut self, measurement: MeasureStatement) {
        self.measurements.push(measurement);
    }

    /// Evaluate all measurements against simulation data
    ///
    /// # Arguments
    /// * `time` - Time points array
    /// * `signals` - Map of signal name to waveform data
    ///
    /// # Returns
    /// Vector of measurement results
    pub fn evaluate(
        &self,
        axis: &[Value],
        signals: &HashMap<String, &[Value]>,
    ) -> Vec<MeasureResult> {
        self.evaluate_with_segment_starts(MeasureData {
            axis,
            signals,
            segment_starts: &[],
        })
    }

    /// Evaluate the raw scalar cached by a file-backed ERROR getter.
    ///
    /// Xyce freezes that getter on its first read, including an IEEE NaN
    /// produced by the norm. Keep the raw scalar inside the declaration-
    /// ordered runtime so dependent measures and the terminal result retain
    /// the same computed numeric payload.
    pub(crate) fn evaluate_file_error_prefix_raw(
        statement: &MeasureStatement,
        data: MeasureData<'_, '_>,
    ) -> Result<Value, String> {
        let MeasureData { axis, signals, .. } = data;
        let MeasureType::FileError {
            signal,
            file,
            norm,
            independent_column,
            dependent_column,
        } = &statement.measure_type
        else {
            return Err("raw file ERROR evaluation requires a FileError statement".to_string());
        };
        let engine = Self::new();
        let signals = index_measure_signals(signals);
        engine.file_error_value(
            &statement.analysis,
            signal,
            FileErrorReference {
                file: file.path(),
                reference_data: file.contents(),
                norm: *norm,
                independent_column: *independent_column,
                dependent_column: *dependent_column,
            },
            MeasureData {
                axis,
                signals: &signals,
                segment_starts: &[],
            },
        )
    }

    /// Evaluate measurements while treating selected sample indices as the
    /// start of a new accepted-point segment. This is required for nested DC
    /// sweeps: the primary sweep restarts for every secondary value, and the
    /// synthetic jump between cycles is not a physical interpolation interval.
    pub(crate) fn evaluate_with_segment_starts(
        &self,
        data: MeasureData<'_, '_>,
    ) -> Vec<MeasureResult> {
        self.evaluate_with_segment_starts_and_context(
            data,
            (&crate::netlist::ParamContext::new()).into(),
            &crate::abort_signal::NoAbort,
        )
        .unwrap_or_else(|error| self.fail_all(&error.to_string()))
    }

    pub(crate) fn evaluate_with_segment_starts_and_context(
        &self,
        data: MeasureData<'_, '_>,
        params: MeasureParameters<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<MeasureResult>, crate::SimulationError> {
        let MeasureData {
            axis: time,
            signals,
            segment_starts,
        } = data;
        self.evaluate_with_signal_maps(time, &[signals], segment_starts, params, abort)
    }

    /// Evaluate each statement against its own signal view. Continuous Xyce
    /// equation measures update in netlist order, so a point-event statement
    /// can legitimately observe a different equation trace depending on its
    /// position relative to the equation statement. Statements may share one
    /// view.
    pub(crate) fn evaluate_with_segment_starts_and_signal_maps_and_context(
        &self,
        time: &[Value],
        signal_maps: &[&HashMap<String, &[Value]>],
        segment_starts: &[usize],
        params: MeasureParameters<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<MeasureResult>, crate::SimulationError> {
        self.evaluate_with_signal_maps(time, signal_maps, segment_starts, params, abort)
    }

    fn evaluate_with_signal_maps(
        &self,
        time: &[Value],
        signal_maps: &[&HashMap<String, &[Value]>],
        segment_starts: &[usize],
        params: MeasureParameters<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<MeasureResult>, crate::SimulationError> {
        continuous::poll(abort, 0)?;
        if self.measurements.is_empty() {
            return Ok(Vec::new());
        }
        if signal_maps.len() != 1 && signal_maps.len() != self.measurements.len() {
            return Ok(self.fail_all("measurement signal-map count does not match statement count"));
        }
        if time.is_empty() {
            return Ok(self.fail_all("measurement axis is empty"));
        }
        if let Some(index) = time.iter().position(|value| !value.is_finite()) {
            return Ok(self.fail_all(&format!(
                "measurement axis contains non-finite sample at index {index}"
            )));
        }
        // Statements that share one view are checked and indexed once.
        let mut distinct_maps: Vec<&HashMap<String, &[Value]>> = Vec::new();
        let mut view_of_statement = Vec::with_capacity(signal_maps.len());
        let mut view_of_map = HashMap::<*const HashMap<String, &[Value]>, usize>::new();
        for &signals in signal_maps {
            let view = *view_of_map
                .entry(std::ptr::from_ref(signals))
                .or_insert_with(|| {
                    distinct_maps.push(signals);
                    distinct_maps.len() - 1
                });
            view_of_statement.push(view);
        }
        if let Some((name, signal)) = distinct_maps
            .iter()
            .flat_map(|signals| signals.iter())
            .find(|(_, signal)| signal.len() != time.len())
        {
            return Ok(self.fail_all(&format!(
                "signal '{name}' has {} samples but measurement axis has {}",
                signal.len(),
                time.len()
            )));
        }
        if segment_starts.iter().enumerate().any(|(index, start)| {
            *start == 0 || *start >= time.len() || index > 0 && *start <= segment_starts[index - 1]
        }) {
            return Ok(self.fail_all("measurement segment starts are invalid or unordered"));
        }
        let indexed_signal_maps = distinct_maps
            .iter()
            .map(|signals| index_measure_signals_with_abort(signals, abort))
            .collect::<Result<Vec<_>, _>>()?;
        let signal_maps = view_of_statement
            .iter()
            .map(|&view| &indexed_signal_maps[view])
            .collect::<Vec<_>>();

        // Expression measures (PARAM='...') read other results by name, so
        // they evaluate in a second pass over the directly computed set —
        // and in statement order, so a PARAM may reference an earlier PARAM.
        let mut results: Vec<MeasureResult> = Vec::with_capacity(self.measurements.len());
        for (index, m) in self.measurements.iter().enumerate() {
            continuous::poll(abort, 0)?;
            let result = match &m.measure_type {
                MeasureType::Param { .. } | MeasureType::Equation { .. } => {
                    MeasureResult::failed_for_statement(m, "PARAM expression not yet evaluated")
                }
                _ => {
                    let signals = if signal_maps.len() == 1 {
                        signal_maps[0]
                    } else {
                        signal_maps[index]
                    };
                    let data = MeasureData {
                        axis: time,
                        signals,
                        segment_starts,
                    };
                    match self.streamed.as_deref() {
                        Some(stream::StreamedStatements::Plan(planned)) => {
                            // A FIND at an earlier result is planned as written; its pass reads
                            // that result once the earlier statement's pass is over.
                            let spec = stream::plan(self, m, data);
                            if let Some(slot) = planned
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get_mut(index)
                            {
                                *slot = spec;
                            }
                            MeasureResult::failed_for_statement(m, "planned for streaming")
                        }
                        Some(stream::StreamedStatements::Chunk(reads)) => {
                            stream::read_chunk(reads, index, data);
                            MeasureResult::failed_for_statement(m, "read for streaming")
                        }
                        streamed => match with_earlier_results(m, &results) {
                            Ok(statement) => match streamed {
                                Some(stream::StreamedStatements::Results { streamed, .. }) => {
                                    match streamed.get(index) {
                                        Some(Some(result)) => {
                                            result.clone().check_contract(&statement)
                                        }
                                        _ => self.evaluate_one(&statement, data),
                                    }
                                }
                                _ => self.evaluate_one(&statement, data),
                            },
                            Err(error) => MeasureResult::failed_for_statement(m, &error),
                        },
                    }
                }
            };
            results.push(result);
        }
        for (idx, m) in self.measurements.iter().enumerate() {
            continuous::poll(abort, idx)?;
            if let MeasureType::Param { expression } = &m.measure_type {
                results[idx] = self
                    .eval_param(&m.name, expression, &results, params, time.len() - 1, abort)?
                    .check_contract(m);
            }
        }
        let statements = self.measurements.iter().collect::<Vec<_>>();
        super::measure_units::annotate(&statements, &mut results, None, &HashMap::new());
        Ok(results)
    }

    /// Evaluate `.MEASURE FFT` statements: each statistic reads the last
    /// `.FFT` of its output, and a PARAM or EQN then reads the results
    /// before it by name, once, as Xyce evaluates them after the spectra
    /// (N_IO_MeasureManager.C:486-525).
    pub(crate) fn evaluate_spectra(
        &self,
        spectra: &[crate::analysis::transient::TransientFftResult],
        params: MeasureParameters<'_>,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Vec<MeasureResult>, crate::SimulationError> {
        let mut spectra = spectrum::Spectra::new(spectra);
        let mut results = self
            .measurements
            .iter()
            .map(|m| match &m.measure_type {
                MeasureType::Param { .. } | MeasureType::Equation { .. } => {
                    MeasureResult::failed_for_statement(m, "PARAM expression not yet evaluated")
                }
                _ => spectra.evaluate(m).check_contract(m),
            })
            .collect::<Vec<_>>();
        for (idx, m) in self.measurements.iter().enumerate() {
            continuous::poll(abort, idx)?;
            if let MeasureType::Param { expression } | MeasureType::Equation { expression, .. } =
                &m.measure_type
            {
                results[idx] = self
                    .eval_param(&m.name, expression, &results, params, 0, abort)?
                    .check_contract(m);
            }
        }
        let statements = self.measurements.iter().collect::<Vec<_>>();
        super::measure_units::annotate(&statements, &mut results, None, &HashMap::new());
        Ok(results)
    }

    fn fail_all(&self, reason: &str) -> Vec<MeasureResult> {
        self.measurements
            .iter()
            .map(|measurement| MeasureResult::failed_for_statement(measurement, reason))
            .collect()
    }

    fn evaluate_one(
        &self,
        measurement: &MeasureStatement,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        events::evaluate(
            measurement,
            data,
            self.events.as_deref(),
            self.use_legacy_tran_trig_targ,
        )
        .unwrap_or_else(|| self.evaluate_kind(measurement, data))
        .check_contract(measurement)
    }

    fn evaluate_kind(
        &self,
        measurement: &MeasureStatement,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        match &measurement.measure_type {
            MeasureType::Delay {
                trig,
                targ,
                from,
                to,
                minval,
            } => self.eval_delay(
                &measurement.name,
                &measurement.analysis,
                trig,
                targ,
                MeasureWindow {
                    from: *from,
                    to: *to,
                    td: None,
                    minval: *minval,
                },
                data,
            ),
            MeasureType::Derivative {
                signal,
                at,
                when,
                from,
                to,
                td,
                minval,
            } => self.eval_derivative(
                &measurement.name,
                &measurement.analysis,
                signal,
                MeasureLocator {
                    at: *at,
                    when: when.as_ref(),
                },
                MeasureWindow {
                    from: *from,
                    to: *to,
                    td: *td,
                    minval: *minval,
                },
                data,
            ),
            MeasureType::Param { .. } => MeasureResult::failed(
                &measurement.name,
                "PARAM measures evaluate after the directly computed set",
            ),
            MeasureType::Equation { .. } => MeasureResult::failed(
                &measurement.name,
                "continuous equation measures evaluate on the analysis-point stream",
            ),
            MeasureType::ErrorFunction {
                measured,
                comparison,
                norm,
                from,
                to,
                minval,
                ymin,
                ymax,
                ..
            } => self.eval_error_function(
                &measurement.name,
                &measurement.analysis,
                measured,
                comparison,
                *norm,
                MeasureWindow {
                    from: *from,
                    to: *to,
                    td: None,
                    minval: *minval,
                },
                *ymin,
                *ymax,
                data,
            ),
            MeasureType::FileError {
                signal,
                file,
                norm,
                independent_column,
                dependent_column,
            } => self.eval_file_error(
                &measurement.name,
                &measurement.analysis,
                signal,
                FileErrorReference {
                    file: file.path(),
                    reference_data: file.contents(),
                    norm: *norm,
                    independent_column: *independent_column,
                    dependent_column: *dependent_column,
                },
                data,
            ),
            MeasureType::Min {
                signal,
                from,
                to,
                td,
                output,
                crossing,
                rfc_level,
            } => Self::eval_min_max(
                measurement,
                signal,
                ExtremaRequest {
                    from: delayed_window_start(*from, *td, data.axis),
                    to: *to,
                    output: *output,
                    is_max: false,
                    crossing: RiseFallCrossTracker::of(*crossing, *rfc_level),
                },
                data,
            ),
            MeasureType::Max {
                signal,
                from,
                to,
                td,
                output,
                crossing,
                rfc_level,
            } => Self::eval_min_max(
                measurement,
                signal,
                ExtremaRequest {
                    from: delayed_window_start(*from, *td, data.axis),
                    to: *to,
                    output: *output,
                    is_max: true,
                    crossing: RiseFallCrossTracker::of(*crossing, *rfc_level),
                },
                data,
            ),
            MeasureType::PeakToPeak {
                signal,
                from,
                to,
                td,
                crossing,
                rfc_level,
            } => Self::eval_pp(
                measurement,
                signal,
                delayed_window_start(*from, *td, data.axis),
                *to,
                RiseFallCrossTracker::of(*crossing, *rfc_level),
                data,
            ),
            MeasureType::Avg {
                signal,
                from,
                to,
                td,
            } => self.eval_mean(
                Accumulation::Average,
                &measurement.name,
                signal,
                delayed_window_start(*from, *td, data.axis),
                *to,
                data,
            ),
            MeasureType::Rms {
                signal,
                from,
                to,
                td,
            } => self.eval_mean(
                Accumulation::RootMeanSquare,
                &measurement.name,
                signal,
                delayed_window_start(*from, *td, data.axis),
                *to,
                data,
            ),
            MeasureType::Find {
                signal,
                at,
                when,
                from,
                to,
                td,
                minval,
            } => self.eval_find(
                &measurement.name,
                &measurement.analysis,
                signal,
                MeasureLocator {
                    at: *at,
                    when: when.as_ref(),
                },
                MeasureWindow {
                    from: *from,
                    to: *to,
                    td: *td,
                    minval: *minval,
                },
                data,
            ),
            MeasureType::When {
                condition,
                from,
                to,
                td,
                minval,
            } => self.eval_when(
                &measurement.name,
                &measurement.analysis,
                condition,
                MeasureWindow {
                    from: *from,
                    to: *to,
                    td: *td,
                    minval: *minval,
                },
                data,
            ),
            MeasureType::Integ {
                signal,
                from,
                to,
                td,
            } => self.eval_integ(
                &measurement.name,
                &measurement.analysis,
                signal,
                delayed_window_start(*from, *td, data.axis),
                *to,
                data,
            ),
            MeasureType::FftMetric { .. } => MeasureResult::failed(
                &measurement.name,
                "ENOB, SFDR, SNR, SNDR and THD read a .FFT spectrum, as .MEASURE FFT",
            ),
            MeasureType::Fourier {
                signal,
                at,
                num_freq,
                grid_size,
                from,
                to,
                td,
                minval,
            } => {
                if !measurement.analysis.eq_ignore_ascii_case("TRAN") {
                    return MeasureResult::failed(&measurement.name, "FOUR measures a transient");
                }
                let Some(values) = lookup_signal(data.signals, signal) else {
                    return MeasureResult::failed(
                        &measurement.name,
                        &format!("Signal '{signal}' not found"),
                    );
                };
                let (time, values): (Vec<Value>, Vec<Value>) = data
                    .axis
                    .iter()
                    .zip(values)
                    .filter(|(time, _)| xyce_window_accepts(**time, *from, *to, *td, *minval))
                    .map(|(time, value)| (*time, *value))
                    .unzip();
                match fourier::xyce_total_harmonic_distortion(
                    &time, &values, *at, *num_freq, *grid_size,
                ) {
                    Ok(thd) => MeasureResult::success(&measurement.name, thd),
                    Err(error) => MeasureResult::failed(&measurement.name, error),
                }
            }
            MeasureType::OnOff {
                statistic,
                signal,
                from,
                to,
                td,
                on,
                off,
                minval,
            } => {
                if !measurement.analysis.eq_ignore_ascii_case("TRAN") {
                    return MeasureResult::failed(
                        &measurement.name,
                        "DUTY, ON_TIME, OFF_TIME and FREQ measure a transient",
                    );
                }
                let Some(values) = lookup_signal(data.signals, signal) else {
                    return MeasureResult::failed(
                        &measurement.name,
                        &format!("Signal '{signal}' not found"),
                    );
                };
                let mut accumulator = OnOffAccumulator::default();
                for (time, value) in data.axis.iter().zip(values) {
                    if xyce_window_accepts(*time, *from, *to, *td, *minval) {
                        accumulator.push(*time, *value, *on, *off, *minval);
                    }
                }
                match accumulator
                    .result(*statistic)
                    .filter(|value| value.is_finite())
                {
                    Some(value) => MeasureResult::success(&measurement.name, value),
                    None => MeasureResult::failed(&measurement.name, "Empty range"),
                }
            }
        }
    }

    fn eval_file_error(
        &self,
        name: &str,
        analysis: &str,
        signal_name: &str,
        reference: FileErrorReference<'_>,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        match self.file_error_value(analysis, signal_name, reference, data) {
            Ok(value) => MeasureResult::success(name, value),
            Err(error) => MeasureResult::failed(name, &error),
        }
    }

    fn file_error_value(
        &self,
        analysis: &str,
        signal_name: &str,
        reference: FileErrorReference<'_>,
        data: MeasureData<'_, '_>,
    ) -> Result<Value, String> {
        let FileErrorReference {
            file,
            reference_data,
            norm,
            independent_column,
            dependent_column,
        } = reference;
        let MeasureData { axis, signals, .. } = data;
        if !matches!(
            analysis.to_ascii_uppercase().as_str(),
            "DC" | "TRAN" | "AC" | "NOISE"
        ) {
            return Err(
                "file-backed ERROR is supported only for DC, TRAN, AC, and NOISE analyses"
                    .to_string(),
            );
        }
        let Some(signal) = lookup_signal(signals, signal_name) else {
            return Err(format!("Signal '{signal_name}' not found"));
        };
        if !analysis.eq_ignore_ascii_case("DC") {
            let (reference_axis, reference) = file_error_reference_columns(
                file,
                reference_data,
                independent_column,
                dependent_column,
            )?;
            return file_error_interpolated(axis, signal, &reference_axis, &reference, norm);
        }
        let comparison = match super::measure_file::read_error_comparison_column(
            file,
            reference_data,
            dependent_column,
        ) {
            Ok(values) => values,
            Err(error) => {
                return Err(format!(
                    "could not load ERROR comparison file '{file}': {error}"
                ));
            }
        };
        if signal.len() < comparison.len() {
            return Err(format!(
                "ERROR comparison has {} rows but the simulation produced only {} accepted points",
                comparison.len(),
                signal.len()
            ));
        }
        let mut norms = FileErrorNorms::default();
        for (&simulated, reference) in signal.iter().zip(comparison) {
            norms.push(simulated, reference);
        }
        Ok(norms.value(norm))
    }

    fn eval_delay(
        &self,
        name: &str,
        analysis: &str,
        trig: &TrigSpec,
        targ: &TrigSpec,
        window: MeasureWindow,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureWindow {
            from, to, minval, ..
        } = window;
        let legacy = analysis.eq_ignore_ascii_case("TRAN")
            && (self.use_legacy_tran_trig_targ
                || trig.frac_max.is_some()
                || targ.frac_max.is_some());
        if !legacy && (trig.frac_max.is_some() || targ.frac_max.is_some()) {
            return MeasureResult::failed(
                name,
                "FRAC_MAX is supported only by scalar TRAN TRIG/TARG",
            );
        }
        if legacy && matches!(&targ.event, TriggerEvent::At(_)) {
            return MeasureResult::failed(name, "AT keyword not allowed in legacy TARG block");
        }
        // RiseFallDelay has one Base::td_ measurement window. Since the TARG
        // block is parsed last, its TD wins when present and the resulting
        // window gates both clause histories. TrigTarg retains separate TRIG
        // and inherited TARG windows.
        let legacy_td = targ.td.or(trig.td);
        let trigger_td = if legacy { legacy_td } else { trig.td };
        let target_td = if legacy {
            legacy_td
        } else {
            targ.td.or(trig.td)
        };
        if legacy && (trig.frac_max.is_some() || targ.frac_max.is_some()) {
            return match eval_legacy_frac_delay(
                trig,
                targ,
                legacy_td,
                MeasureWindow {
                    from,
                    to,
                    td: None,
                    minval,
                },
                data,
            ) {
                Ok(Some((trigger, target))) => MeasureResult::success(name, target - trigger),
                Ok(None) => MeasureResult::failed(name, "Trigger or target condition not found"),
                Err(error) => MeasureResult::failed(name, &error),
            };
        }
        // Scalar DC counts each clause over the entire sweep, even when
        // the selected trigger and target fall in different inner sweeps.
        let t_trig = match delay_clause_event(
            trig,
            MeasureWindow {
                from,
                to,
                td: trigger_td,
                minval,
            },
            data,
            legacy,
            None,
        ) {
            Ok(Some(value)) => value,
            Ok(None) => return MeasureResult::failed(name, "Trigger condition not found"),
            Err(error) => return MeasureResult::failed(name, &error),
        };
        let t_targ = match delay_clause_event(
            targ,
            MeasureWindow {
                from,
                to,
                td: target_td,
                minval,
            },
            data,
            legacy,
            legacy.then_some(t_trig),
        ) {
            Ok(Some(value)) => value,
            Ok(None) => return MeasureResult::failed(name, "Target condition not found"),
            Err(error) => return MeasureResult::failed(name, &error),
        };

        MeasureResult::success(name, t_targ - t_trig)
    }

    fn measurement_window_bounds(
        time: &[Value],
        from: Option<Value>,
        to: Option<Value>,
    ) -> (Value, Value) {
        let ascending = time
            .windows(2)
            .find_map(|pair| (pair[0] != pair[1]).then_some(pair[1] > pair[0]))
            .unwrap_or(true);
        Self::window_bounds(ascending, from, to)
    }

    /// The `[lower, upper]` window `FROM` and `TO` name on an axis that runs up when
    /// `ascending`: a missing end is open on its own side.
    fn window_bounds(ascending: bool, from: Option<Value>, to: Option<Value>) -> (Value, Value) {
        match (from, to) {
            (Some(from), Some(to)) => (from, to),
            (Some(from), None) if ascending => (from, Value::INFINITY),
            (Some(from), None) => (Value::NEG_INFINITY, from),
            (None, Some(to)) if ascending => (Value::NEG_INFINITY, to),
            (None, Some(to)) => (to, Value::INFINITY),
            (None, None) => (Value::NEG_INFINITY, Value::INFINITY),
        }
    }

    fn axis_in_measurement_window(axis: Value, lower: Value, upper: Value) -> bool {
        Self::axis_in_measurement_window_with_minval(
            axis,
            lower,
            upper,
            XYCE_DEFAULT_MEASURE_MINVAL,
        )
    }

    fn axis_in_measurement_window_with_minval(
        axis: Value,
        lower: Value,
        upper: Value,
        minval: Value,
    ) -> bool {
        let lower_tolerance = if lower.is_finite() {
            lower.abs() * minval
        } else {
            0.0
        };
        let upper_tolerance = if upper.is_finite() {
            upper.abs() * minval
        } else {
            0.0
        };
        axis >= lower - lower_tolerance && axis <= upper + upper_tolerance
    }

    fn point_measurement_window_bounds(
        axis: &[Value],
        analysis: &str,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
    ) -> (Value, Value) {
        let (mut lower, upper) = Self::measurement_window_bounds(axis, from, to);
        if matches!(analysis.to_ascii_uppercase().as_str(), "TRAN" | "TRAN_CONT")
            && let Some(td) = td
        {
            lower = lower.max(td);
        }
        (lower, upper)
    }

    fn eval_min_max(
        measurement: &MeasureStatement,
        signal_name: &str,
        request: ExtremaRequest,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let name = measurement.name.as_str();
        let ExtremaRequest {
            from,
            to,
            output,
            is_max,
            crossing,
        } = request;
        let MeasureData {
            axis: time,
            signals,
            ..
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };

        let (lower, upper) = Self::measurement_window_bounds(time, from, to);
        let samples = time
            .iter()
            .copied()
            .zip(signal.iter().copied())
            .filter(|&(axis, _)| Self::axis_in_measurement_window(axis, lower, upper));
        let window = match crossing.map(|crossing| crossing.select(samples.clone())) {
            Some(Ok(window)) => window,
            Some(Err(absent)) => return MeasureResult::failed(name, &absent),
            None => samples
                .chain(Self::extrema_window_ends(
                    measurement,
                    time,
                    signal,
                    lower,
                    upper,
                ))
                .collect(),
        };
        let mut selected: Option<(Value, Value)> = None;
        for (axis, value) in window {
            let replaces = selected.is_none_or(|(_, selected_value)| {
                if is_max {
                    value > selected_value
                } else {
                    value < selected_value
                }
            });
            if replaces {
                selected = Some((axis, value));
            }
        }
        let Some((selected_axis, selected_value)) = selected else {
            return MeasureResult::failed(name, "Empty range");
        };
        let mut result = MeasureResult::success(name, selected_value);
        if output == ExtremaOutput::IndependentAxis {
            result = result.with_output_projection(selected_axis);
        }
        result.with_event_axis(selected_axis)
    }

    /// The interpolated `(axis, value)` at each finite window end that falls
    /// strictly between two samples of a monotonic axis, when the statement
    /// includes interpolated endpoints. A nested DC sweep's
    /// repeating axis has no single place for an end, so it adds none.
    fn extrema_window_ends(
        measurement: &MeasureStatement,
        axis: &[Value],
        signal: &[Value],
        lower: Value,
        upper: Value,
    ) -> Vec<(Value, Value)> {
        // A reversed window selects nothing, interpolated or not.
        if !measurement.interpolate_extrema_window_ends || lower > upper {
            return Vec::new();
        }
        let ascending = axis.windows(2).all(|pair| pair[0] <= pair[1]);
        if !ascending && !axis.windows(2).all(|pair| pair[0] >= pair[1]) {
            return Vec::new();
        }
        let mut ends = Vec::new();
        for bound in [lower, upper] {
            if !bound.is_finite() || ends.iter().any(|&(end, _)| end == bound) {
                continue;
            }
            let end = axis.windows(2).zip(signal.windows(2)).find_map(|(x, y)| {
                let inside = if ascending {
                    x[0] < bound && bound < x[1]
                } else {
                    x[1] < bound && bound < x[0]
                };
                inside.then(|| (bound, interpolate_sample(x[0], y[0], x[1], y[1], bound)))
            });
            ends.extend(end);
        }
        ends
    }

    fn eval_pp(
        measurement: &MeasureStatement,
        signal_name: &str,
        from: Option<Value>,
        to: Option<Value>,
        crossing: Option<RiseFallCrossTracker>,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let name = measurement.name.as_str();
        let MeasureData {
            axis: time,
            signals,
            ..
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };

        let (lower, upper) = Self::measurement_window_bounds(time, from, to);
        let samples = time
            .iter()
            .copied()
            .zip(signal.iter().copied())
            .filter(|&(axis, _)| Self::axis_in_measurement_window(axis, lower, upper));
        let window = match crossing.map(|crossing| crossing.select(samples.clone())) {
            Some(Ok(window)) => window,
            Some(Err(absent)) => return MeasureResult::failed(name, &absent),
            None => samples
                .chain(Self::extrema_window_ends(
                    measurement,
                    time,
                    signal,
                    lower,
                    upper,
                ))
                .collect(),
        };
        let mut selected: Option<(Value, Value)> = None;
        for (_, value) in window {
            match &mut selected {
                None => selected = Some((value, value)),
                Some((minimum, maximum)) => {
                    if value < *minimum {
                        *minimum = value;
                    }
                    if value > *maximum {
                        *maximum = value;
                    }
                }
            }
        }
        let Some((min_val, max_val)) = selected else {
            return MeasureResult::failed(name, "Empty range");
        };

        MeasureResult::success(name, max_val - min_val)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_error_function(
        &self,
        name: &str,
        analysis: &str,
        measured_name: &str,
        comparison_name: &str,
        norm: ErrorFunctionNorm,
        window: MeasureWindow,
        ymin: Value,
        ymax: Value,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureWindow {
            from, to, minval, ..
        } = window;
        let MeasureData { axis, signals, .. } = data;
        if !minval.is_finite() || !ymin.is_finite() || !ymax.is_finite() {
            return MeasureResult::failed(name, "ERR limits must be finite");
        }
        let Some(measured) = lookup_signal(signals, measured_name) else {
            return MeasureResult::failed(name, &format!("Signal '{measured_name}' not found"));
        };
        let Some(comparison) = lookup_signal(signals, comparison_name) else {
            return MeasureResult::failed(name, &format!("Signal '{comparison_name}' not found"));
        };
        let (lower, upper) = if analysis.eq_ignore_ascii_case("DC") {
            match (from, to) {
                (Some(from), Some(to)) => (from.min(to), from.max(to)),
                _ => Self::measurement_window_bounds(axis, from, to),
            }
        } else {
            Self::measurement_window_bounds(axis, from, to)
        };
        let mut accumulator = ErrorFunctionAccumulator::new(norm, lower, upper, minval, ymin, ymax);
        for ((&axis_value, &measured_value), &comparison_value) in
            axis.iter().zip(measured).zip(comparison)
        {
            accumulator.push(axis_value, measured_value, comparison_value);
        }
        accumulator.result(name)
    }

    fn eval_mean(
        &self,
        mode: Accumulation,
        name: &str,
        signal_name: &str,
        from: Option<Value>,
        to: Option<Value>,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureData {
            axis: time,
            signals,
            ..
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };

        let ascending = time
            .first()
            .zip(time.last())
            .is_none_or(|(first, last)| last >= first);
        let (lower, upper) = Self::window_bounds(ascending, from, to);
        if lower > upper {
            return MeasureResult::failed(name, "Empty range");
        }
        let window = windowed_trapezoid(
            time,
            signal,
            lookup_signal(signals, &outgoing_name(signal_name)),
            lower,
            upper,
            data.segment_starts,
            mode,
        );
        match window.and_then(|window| window.value(mode, 1.0)) {
            Some(value) => MeasureResult::success(name, value),
            None => MeasureResult::failed(name, "Empty range"),
        }
    }

    /// Segment slope of the interpolating polyline at the requested time —
    /// the same piecewise-linear data model every other measure uses.
    #[allow(clippy::too_many_arguments)]
    fn eval_derivative(
        &self,
        name: &str,
        analysis: &str,
        signal_name: &str,
        locator: MeasureLocator<'_>,
        window: MeasureWindow,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureLocator { at, when } = locator;
        let MeasureWindow {
            from,
            to,
            td,
            minval,
        } = window;
        let MeasureData {
            axis: time,
            signals,
            segment_starts,
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };
        if time.len() < 2 {
            return MeasureResult::failed(name, "Not enough points for a derivative");
        }
        let (lower, upper) = Self::point_measurement_window_bounds(time, analysis, from, to, td);

        if let Some(target) = at {
            if !Self::axis_in_measurement_window_with_minval(target, lower, upper, minval) {
                return MeasureResult::failed(name, "AT point is outside the measurement window")
                    .with_event_axis(target);
            }
            return match derivative_at_accepted_points(time, signal, target, minval, segment_starts)
            {
                Ok(Some(slope)) => MeasureResult::success(name, slope).with_event_axis(target),
                Ok(None) => MeasureResult::failed(name, "Time point not in simulation range")
                    .with_event_axis(target),
                Err(error) => MeasureResult::failed(name, error).with_event_axis(target),
            };
        }

        let Some(condition) = when else {
            return MeasureResult::failed(name, "DERIV requires AT=time or WHEN signal=value");
        };
        match first_measure_condition_event(condition, minval, data, lower, upper, segment_starts) {
            Ok(Some((segment, _, event_axis, _))) => {
                return measurement_segment_slope(name, time, signal, segment)
                    .with_event_axis(event_axis);
            }
            Err(error) => return MeasureResult::failed(name, &error),
            Ok(None) => {}
        }
        MeasureResult::failed(name, "WHEN condition never met in the measurement window")
    }

    /// Evaluate a PARAM expression against the named results computed so far.
    fn eval_param(
        &self,
        name: &str,
        expression: &MeasureExpression,
        prior: &[MeasureResult],
        params: MeasureParameters<'_>,
        row: usize,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<MeasureResult, crate::SimulationError> {
        use crate::netlist::expr::{
            ExpressionEvaluationError, ParseExpressionWithAbortError, PreparedExpression,
        };
        let mut ctx = params.base.clone();
        for (index, result) in prior.iter().enumerate() {
            continuous::poll(abort, index)?;
            if let Some(value) = result.raw_value {
                ctx.set(&result.name, value);
            }
        }
        let parsed = match ctx.parse_output_operand_with_abort(&expression.text, abort) {
            Ok(parsed) => parsed,
            Err(ParseExpressionWithAbortError::Aborted) => {
                return Err(crate::SimulationError::Aborted);
            }
            Err(ParseExpressionWithAbortError::Parse(err)) => {
                return Ok(MeasureResult::failed(
                    name,
                    &format!("PARAM expression failed: {err}"),
                ));
            }
        };
        let value = PreparedExpression::compile_with_abort(&parsed, &ctx, abort).and_then(
            |mut prepared| {
                prepared.evaluate_with_abort(
                    &ctx,
                    &mut |name| {
                        // Named measurement results retain precedence over deck parameters.
                        if prior.iter().any(|result| {
                            result.name.eq_ignore_ascii_case(name) && result.raw_value.is_some()
                        }) {
                            return Ok(None);
                        }
                        params
                            .rows
                            .map_or(Ok(None), |parameters| parameters.resolve(name, row))
                            .map_err(crate::netlist::expr::ExprError::InvalidArgument)
                    },
                    abort,
                )
            },
        );
        match value {
            Ok(value) => {
                let xyce =
                    params.base.expression_dialect() == crate::config::ExpressionDialect::Xyce;
                let value = if xyce && expression.is_expression() {
                    crate::netlist::expr::normalize_xyce_expression_result(value)
                } else {
                    value
                };
                if !xyce {
                    if value.re.is_nan() || value.im.is_nan() {
                        return Ok(MeasureResult::failed(
                            name,
                            &format!(
                                "PARAM expression produced NaN ({} {:+}j)",
                                value.re, value.im
                            ),
                        ));
                    }
                    let imag_tolerance = if value.re.is_finite() {
                        1.0e-15 * value.re.abs().max(1.0)
                    } else {
                        0.0
                    };
                    if value.im.abs() > imag_tolerance {
                        return Ok(MeasureResult::failed(
                            name,
                            &format!(
                                "PARAM expression produced complex value ({} {:+}j); scalar measurement results must be real",
                                value.re, value.im
                            ),
                        ));
                    }
                }
                // MeasureBase applies fixNan/fixInf to both components at an
                // authored ExpressionOp root, then exposes the real output.
                // Typed raw MeasureOp references deliberately bypass that
                // normalization and retain their IEEE real projection.
                Ok(MeasureResult::success(name, value.re))
            }
            Err(ExpressionEvaluationError::Aborted) => Err(crate::SimulationError::Aborted),
            Err(ExpressionEvaluationError::Expression(err)) => Ok(MeasureResult::failed(
                name,
                &format!("PARAM expression failed: {err}"),
            )),
        }
    }

    fn eval_find(
        &self,
        name: &str,
        analysis: &str,
        signal_name: &str,
        locator: MeasureLocator<'_>,
        window: MeasureWindow,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureLocator { at, when } = locator;
        let MeasureWindow {
            from,
            to,
            td,
            minval,
        } = window;
        let MeasureData {
            axis: time,
            signals,
            segment_starts,
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };

        let (lower, upper) = Self::point_measurement_window_bounds(time, analysis, from, to, td);
        if let Some(t_at) = at {
            // FIND ... AT=time
            if !Self::axis_in_measurement_window_with_minval(t_at, lower, upper, minval) {
                return MeasureResult::failed(name, "AT point is outside the measurement window")
                    .with_event_axis(t_at);
            }
            match find_at_accepted_points(time, signal, t_at, minval, segment_starts) {
                Ok(Some(value)) => {
                    return MeasureResult::success(name, value).with_event_axis(t_at);
                }
                Err(error) => return MeasureResult::failed(name, error).with_event_axis(t_at),
                Ok(None) => {}
            }
            return MeasureResult::failed(name, "Time point not in simulation range")
                .with_event_axis(t_at);
        }

        if let Some(condition) = when {
            match first_measure_condition_event(
                condition,
                minval,
                data,
                lower,
                upper,
                segment_starts,
            ) {
                Ok(Some((segment, fraction, event_axis, current_within_minval))) => {
                    // Xyce's FIND-WHEN uses the current accepted-row value
                    // when that row is already inside the MINVAL equality
                    // band. Only a strict interval crossing interpolates.
                    let value = if current_within_minval {
                        signal[segment + 1]
                    } else {
                        interpolate_extended_real(signal[segment], signal[segment + 1], fraction)
                    };
                    return MeasureResult::success(name, value).with_event_axis(event_axis);
                }
                Err(error) => return MeasureResult::failed(name, &error),
                Ok(None) => {}
            }
            return MeasureResult::failed(
                name,
                "WHEN condition not found in the measurement window",
            );
        }

        MeasureResult::failed(name, "FIND requires AT= or WHEN condition")
    }

    fn eval_when(
        &self,
        name: &str,
        analysis: &str,
        condition: &WhenCondition,
        window: MeasureWindow,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureWindow {
            from,
            to,
            td,
            minval,
        } = window;
        let MeasureData {
            axis: time,
            segment_starts,
            ..
        } = data;
        let (lower, upper) = Self::point_measurement_window_bounds(time, analysis, from, to, td);
        match first_measure_condition_event(condition, minval, data, lower, upper, segment_starts) {
            Ok(Some((_, _, axis, _))) => MeasureResult::success(name, axis).with_event_axis(axis),
            Ok(None) => {
                MeasureResult::failed(name, "WHEN condition not found in the measurement window")
            }
            Err(error) => MeasureResult::failed(name, &error),
        }
    }

    fn eval_integ(
        &self,
        name: &str,
        analysis: &str,
        signal_name: &str,
        from: Option<Value>,
        to: Option<Value>,
        data: MeasureData<'_, '_>,
    ) -> MeasureResult {
        let MeasureData {
            axis: time,
            signals,
            ..
        } = data;
        let signal = match lookup_signal(signals, signal_name) {
            Some(s) => s,
            None => {
                return MeasureResult::failed(name, &format!("Signal '{}' not found", signal_name));
            }
        };
        if !analysis.eq_ignore_ascii_case("DC")
            && matches!((from, to), (Some(from), Some(to)) if from > to)
        {
            return MeasureResult::failed(name, "Empty range");
        }

        let sweep_direction = time
            .first()
            .zip(time.last())
            .map_or(1.0, |(first, last)| Value::signum(last - first));
        let (lower, upper, direction) = match (from, to) {
            (Some(from), Some(to)) => (from.min(to), from.max(to), Value::signum(to - from)),
            (Some(from), None) if sweep_direction >= 0.0 => {
                (from, Value::INFINITY, sweep_direction)
            }
            (Some(from), None) => (Value::NEG_INFINITY, from, sweep_direction),
            (None, Some(to)) if sweep_direction >= 0.0 => {
                (Value::NEG_INFINITY, to, sweep_direction)
            }
            (None, Some(to)) => (to, Value::INFINITY, sweep_direction),
            (None, None) => (Value::NEG_INFINITY, Value::INFINITY, sweep_direction),
        };
        match windowed_trapezoid(
            time,
            signal,
            lookup_signal(signals, &outgoing_name(signal_name)),
            lower,
            upper,
            data.segment_starts,
            Accumulation::Integral,
        ) {
            Some(window) => {
                MeasureResult::success(name, window.total().multiply_binary64(direction))
            }
            None => MeasureResult::failed(name, "Empty range"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Accumulation {
    Average,
    RootMeanSquare,
    Integral,
}

/// A finite RMS or average can have an unrepresentable numerator. Keep
/// the exponent through squaring, interval weighting and normalization in
/// every consumer, including live results and held event signals.
#[derive(Clone, Copy)]
pub(crate) struct WindowedIntegral {
    integral: ScaledValue,
    tail: ScaledValue,
    width: ScaledValue,
}

impl Default for WindowedIntegral {
    fn default() -> Self {
        Self {
            integral: ScaledValue::new(0.0),
            tail: ScaledValue::new(0.0),
            width: ScaledValue::new(0.0),
        }
    }
}

impl WindowedIntegral {
    pub(crate) fn has_width(&self) -> bool {
        !self.width.is_zero()
    }

    fn total(&self) -> ScaledValue {
        self.integral.plus(self.tail)
    }

    pub(crate) fn value(&self, mode: Accumulation, direction: Value) -> Option<Value> {
        match mode {
            Accumulation::Integral => Some(self.total().multiply_binary64(direction)),
            _ if !self.has_width() => None,
            Accumulation::Average => Some(self.total().divide(self.width).binary64()),
            Accumulation::RootMeanSquare => Some(self.total().divide(self.width).sqrt().binary64()),
        }
    }

    /// Keep the low part when signed areas or impulse charges cancel.
    fn accumulate(&mut self, term: ScaledValue) {
        let sum = self.integral.plus(term);
        if sum.is_finite() {
            let b = sum.plus(self.integral.negated());
            let a = sum.plus(b.negated());
            self.tail = self
                .tail
                .plus(self.integral.plus(a.negated()).plus(term.plus(b.negated())));
        }
        self.integral = sum;
    }

    pub(crate) fn with_charge(mut self, charge: Value, correction: Value) -> Self {
        self.accumulate(ScaledValue::new(charge));
        self.accumulate(ScaledValue::new(correction));
        self
    }

    fn add(&mut self, mode: Accumulation, left: Value, right: Value, width: ScaledValue) {
        let sample = |v| {
            let v = ScaledValue::new(v);
            if mode == Accumulation::RootMeanSquare {
                v.multiply(v)
            } else {
                v
            }
        };
        let mean = if left == right {
            sample(left)
        } else {
            sample(left)
                .plus(sample(right))
                .multiply(ScaledValue::new(0.5))
        };
        self.accumulate(mean.multiply(width));
        self.width = self.width.plus(width);
    }

    /// Integrate only the part of the interval inside the window. At a
    /// breakpoint leave on the outgoing value and arrive on the incoming one.
    pub(crate) fn add_clipped(
        &mut self,
        mode: Accumulation,
        (x0, y0): (Value, Value),
        (x1, y1): (Value, Value),
        lower: Value,
        upper: Value,
    ) -> bool {
        let start = x0.min(x1).max(lower);
        let end = x0.max(x1).min(upper);
        if start >= end || start.is_nan() || end.is_nan() {
            return false;
        }
        let at = |x: Value| {
            if x == x0 {
                return y0;
            }
            if x == x1 {
                return y1;
            }
            interpolate_sample(x0, y0, x1, y1, x)
        };
        self.add(mode, at(start), at(end), scaled_difference(end, start));
        true
    }
}

/// Trapezoid integral of the signal or its square over the axis window
/// `[lower, upper]`, with the piecewise-linear signal interpolated where the
/// window edges cut an interval, so a window need not land on samples.
/// Pairs that straddle a sweep-segment start are skipped: the jump back to
/// the start of the next inner DC pass is not part of the waveform. `None`
/// means the window reaches neither a sample nor an interval.
fn windowed_trapezoid(
    axis: &[Value],
    signal: &[Value],
    outgoing: Option<&[Value]>,
    lower: Value,
    upper: Value,
    segment_starts: &[usize],
    mode: Accumulation,
) -> Option<WindowedIntegral> {
    let lower_tolerance = if lower.is_finite() {
        lower.abs() * 1.0e-12
    } else {
        0.0
    };
    let upper_tolerance = if upper.is_finite() {
        upper.abs() * 1.0e-12
    } else {
        0.0
    };
    let mut reached = axis
        .iter()
        .any(|&x| x >= lower - lower_tolerance && x <= upper + upper_tolerance);
    let mut window = WindowedIntegral::default();
    let outgoing = outgoing.unwrap_or(signal);
    let count = axis.len().min(signal.len()).min(outgoing.len());
    for index in 1..count {
        if segment_starts.binary_search(&index).is_err() {
            reached |= window.add_clipped(
                mode,
                (axis[index - 1], outgoing[index - 1]),
                (axis[index], signal[index]),
                lower,
                upper,
            );
        }
    }
    reached.then_some(window)
}

#[derive(Clone, Copy)]
enum ResolvedMeasureOperand<'a> {
    Constant(Value),
    Waveform(&'a [Value]),
}

impl ResolvedMeasureOperand<'_> {
    fn value_at(self, index: usize) -> Option<Value> {
        match self {
            Self::Constant(value) => Some(value),
            Self::Waveform(values) => values.get(index).copied(),
        }
    }
}

fn resolve_measure_operand<'a>(
    operand: &MeasureOperand,
    signals: &HashMap<String, &'a [Value]>,
) -> Result<ResolvedMeasureOperand<'a>, String> {
    match operand {
        MeasureOperand::Constant(value) => Ok(ResolvedMeasureOperand::Constant(*value)),
        MeasureOperand::Waveform(name) => lookup_signal(signals, name)
            .map(ResolvedMeasureOperand::Waveform)
            .ok_or_else(|| format!("When signal '{name}' not found")),
        MeasureOperand::Result(name) => Err(unresolved_result_operand(name)),
    }
}

pub(crate) fn unresolved_result_operand(name: &str) -> String {
    format!("measurement '{name}' is read only as an AT point of a FIND or DERIV")
}

/// A FIND or DERIV placed at an earlier measurement's result reads that
/// result once the earlier cards have been evaluated, in card order.
fn with_earlier_results<'a>(
    statement: &'a MeasureStatement,
    earlier: &[MeasureResult],
) -> Result<std::borrow::Cow<'a, MeasureStatement>, String> {
    let (MeasureType::Find {
        when: Some(condition),
        ..
    }
    | MeasureType::Derivative {
        when: Some(condition),
        ..
    }) = &statement.measure_type
    else {
        return Ok(std::borrow::Cow::Borrowed(statement));
    };
    let MeasureOperand::Result(name) = &condition.right else {
        return Ok(std::borrow::Cow::Borrowed(statement));
    };
    let result = earlier
        .iter()
        .rev()
        .find(|result| result.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("AT names '{name}', which is not an earlier measurement"))?;
    let value = result
        .value
        .ok_or_else(|| format!("measurement '{name}', which AT names, has no result"))?;
    let mut resolved = statement.clone();
    if let MeasureType::Find {
        when: Some(condition),
        ..
    }
    | MeasureType::Derivative {
        when: Some(condition),
        ..
    } = &mut resolved.measure_type
    {
        condition.right = MeasureOperand::Constant(value);
    }
    Ok(std::borrow::Cow::Owned(resolved))
}

fn delay_clause_event(
    clause: &TrigSpec,
    window: MeasureWindow,
    data: MeasureData<'_, '_>,
    legacy: bool,
    after: Option<Value>,
) -> Result<Option<Value>, String> {
    let MeasureWindow {
        td: effective_td,
        minval,
        ..
    } = window;
    let MeasureData {
        axis,
        signals,
        segment_starts,
    } = data;
    match &clause.event {
        TriggerEvent::At(target) => {
            if !target.is_finite() {
                return Ok(None);
            }
            if legacy {
                Ok(axis.iter().copied().find(|sample| {
                    legacy_delay_accepts_sample(
                        *sample,
                        effective_td,
                        MeasureWindow { td: None, ..window },
                    ) && *sample >= *target
                }))
            } else {
                Ok(delay_at_is_reached(axis, *target, segment_starts, minval).then_some(*target))
            }
        }
        TriggerEvent::When(condition) => {
            let left = lookup_signal(signals, &condition.left)
                .ok_or_else(|| format!("When signal '{}' not found", condition.left))?;
            let right = resolve_measure_operand(&condition.right, signals)?;
            let mut tracker = if legacy {
                DelayConditionTracker::new_legacy(
                    condition.occurrence.edge,
                    condition.occurrence.number,
                    clause.occurrence_explicit,
                    minval,
                )
            } else {
                DelayConditionTracker::new(
                    condition.occurrence.edge,
                    condition.occurrence.number,
                    clause.occurrence_explicit,
                    minval,
                )
            };
            let mut events = Vec::new();
            let mut restarts = segment_starts.iter().copied().peekable();
            for row in 0..axis.len() {
                if restarts.next_if_eq(&row).is_some() {
                    tracker.reset_segment();
                }
                if legacy
                    && !legacy_delay_accepts_sample(
                        axis[row],
                        effective_td,
                        MeasureWindow { td: None, ..window },
                    )
                {
                    continue;
                }
                let Some(right_value) = right.value_at(row) else {
                    return Ok(None);
                };
                if let Some(event_axis) = tracker.update_with_td(
                    axis[row],
                    left[row],
                    right_value,
                    (!legacy).then_some(effective_td).flatten(),
                ) && after.is_none_or(|trigger| axis[row] > trigger)
                {
                    events.push(event_axis);
                }
            }
            Ok(if condition.occurrence.number < 0 && !legacy {
                let distance = condition.occurrence.number.unsigned_abs();
                events.iter().rev().nth(distance - 1).copied()
            } else if condition.occurrence.number < 0 {
                // RiseFallDelay interprets every negative RFC value as LAST.
                events.last().copied()
            } else {
                events.first().copied()
            })
        }
    }
}

fn resolve_legacy_frac_clause<'a>(
    clause: &TrigSpec,
    signals: &HashMap<String, &'a [Value]>,
) -> Result<(Option<&'a [Value]>, ResolvedMeasureOperand<'a>), String> {
    match &clause.event {
        TriggerEvent::At(_) => Ok((None, ResolvedMeasureOperand::Constant(0.0))),
        TriggerEvent::When(condition) => {
            let left = lookup_signal(signals, &condition.left)
                .ok_or_else(|| format!("When signal '{}' not found", condition.left))?;
            Ok((
                Some(left),
                resolve_measure_operand(&condition.right, signals)?,
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_legacy_frac_delay(
    trig: &TrigSpec,
    targ: &TrigSpec,
    td: Option<Value>,
    window: MeasureWindow,
    data: MeasureData<'_, '_>,
) -> Result<Option<(Value, Value)>, String> {
    let MeasureData { axis, signals, .. } = data;
    let (trigger_signal, trigger_target) = resolve_legacy_frac_clause(trig, signals)?;
    let (Some(target_signal), target_target) = resolve_legacy_frac_clause(targ, signals)? else {
        return Ok(None);
    };
    let mut tracker = LegacyFracDelayTracker::new(trig, targ, window.minval);
    let mut result = None;
    for row in 0..axis.len() {
        if !legacy_delay_accepts_sample(axis[row], td, MeasureWindow { td: None, ..window }) {
            continue;
        }
        let trigger_value = trigger_signal.map_or(0.0, |signal| signal[row]);
        let Some(trigger_target) = trigger_target.value_at(row) else {
            return Ok(None);
        };
        let Some(target_target) = target_target.value_at(row) else {
            return Ok(None);
        };
        result = tracker.update(
            axis[row],
            trigger_value,
            trigger_target,
            target_signal[row],
            target_target,
        );
    }
    Ok(result)
}

/// Stateful detector for Xyce TRIG/TARG delay clauses.
///
/// Xyce 7.10 has two deliberately different implementations. Modern
/// `TrigTarg` is the default and uses moving-target interpolation. Legacy
/// `RiseFallDelay` is selected only for non-continuous TRAN by USE_LTTM (or
/// FRAC_MAX) and retains the older sign-history/equality-on-departure rules.
#[derive(Debug, Clone)]
pub(crate) struct DelayConditionTracker {
    mode: DelayTrackerMode,
    edge: EdgeType,
    number: isize,
    occurrence_explicit: bool,
    minval: Value,
    actual_count: usize,
    previous: Option<(Value, Value, Value)>,
    continuous: bool,
    legacy_negative_search_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelayTrackerMode {
    Modern,
    Legacy,
}

/// Streaming state for Xyce's legacy `RiseFallDelay` FRAC_MAX path.
///
/// Unlike an ordinary WHEN target, FRAC_MAX is revised whenever a larger
/// in-window maximum is observed.  Xyce consequently retains the accepted
/// waveform history and replays it from the last useful bracket.  Keeping the
/// same state machine here makes batch and live measurement consumers share
/// one implementation and avoids an end-of-run approximation.
#[derive(Debug, Clone)]
pub(crate) struct LegacyFracDelayTracker {
    trigger: LegacyFracClauseTracker,
    target: LegacyFracClauseTracker,
    minval: Value,
    initialized: bool,
    previous_trigger: Value,
    previous_target: Value,
}

#[derive(Debug, Clone)]
struct LegacyFracClauseTracker {
    at: Option<Value>,
    edge: EdgeType,
    number: isize,
    occurrence_explicit: bool,
    frac_max: Option<Value>,
    history: Vec<(Value, Value)>,
    maximum: Value,
    result_index: usize,
    found: Option<Value>,
    output_target: Value,
    target_changed: bool,
    actual_rise: usize,
    actual_fall: usize,
    actual_cross: usize,
    is_rising: bool,
    is_falling: bool,
    last_output: Value,
}

impl LegacyFracClauseTracker {
    fn new(clause: &TrigSpec) -> Self {
        let (at, edge, number) = match &clause.event {
            TriggerEvent::At(at) => (Some(*at), EdgeType::Cross, 1),
            TriggerEvent::When(condition) => {
                (None, condition.occurrence.edge, condition.occurrence.number)
            }
        };
        Self {
            at,
            edge,
            number,
            occurrence_explicit: clause.occurrence_explicit,
            frac_max: clause.frac_max,
            history: Vec::new(),
            maximum: 0.0,
            result_index: 0,
            found: None,
            output_target: 0.0,
            target_changed: false,
            actual_rise: 0,
            actual_fall: 0,
            actual_cross: 0,
            is_rising: false,
            is_falling: false,
            last_output: 0.0,
        }
    }

    fn variable_history(&self) -> bool {
        self.frac_max.is_some() && self.at.is_none()
    }

    fn within_rfc_window(&self) -> bool {
        if !self.occurrence_explicit {
            return true;
        }
        let actual = match self.edge {
            EdgeType::Rise => self.actual_rise,
            EdgeType::Fall => self.actual_fall,
            EdgeType::Cross => self.actual_cross,
        };
        self.number < 0 || actual == self.number as usize
    }

    fn variable_history_changed(&self, value: Value, minval: Value) -> bool {
        self.variable_history()
            && self
                .history
                .last()
                .is_none_or(|(_, previous)| (previous - value).abs() > minval)
    }

    fn record_before_count(
        &mut self,
        axis: Value,
        value: Value,
        previous_value: Value,
        record_data: bool,
    ) {
        if self.variable_history() {
            if record_data && self.within_rfc_window() {
                self.history.push((axis, value));
                if value > self.maximum || previous_value > self.maximum {
                    // Preserve C++ comparison/selection behavior exactly:
                    // unlike f64::max, a NaN previous sample is selected when
                    // the current sample alone makes the outer condition true.
                    self.maximum = if value >= previous_value {
                        value
                    } else {
                        previous_value
                    };
                    self.target_changed = true;
                }
            }
        } else if self.at.is_none() {
            self.history.push((axis, value));
            if self.history.len() > 2 {
                self.history.remove(0);
            }
            self.result_index = 0;
        }
    }

    /// Update legacy RFC counters and report a newly entered requested window
    /// for the non-FRAC LAST reopen/close rule.
    fn update_rfc_counts(&mut self, value: Value, target: Value) -> bool {
        if !self.occurrence_explicit {
            return false;
        }
        let mut new_rise = false;
        let mut new_fall = false;
        if self.frac_max.is_some() {
            if value > self.last_output && !self.is_rising {
                self.is_rising = true;
                self.is_falling = false;
                self.actual_rise += 1;
            }
            if value < self.last_output && !self.is_falling {
                self.is_rising = false;
                self.is_falling = true;
                self.actual_fall += 1;
            }
        } else {
            if value - target >= 0.0 && self.last_output - target < 0.0 {
                self.actual_rise += 1;
                new_rise = true;
            } else if value - target <= 0.0 && self.last_output - target > 0.0 {
                self.actual_fall += 1;
                new_fall = true;
            }
        }
        let cross_target = if self.frac_max.is_some() { 0.0 } else { target };
        let current = value - cross_target;
        let previous = self.last_output - cross_target;
        let crossed = current <= 0.0 && previous > 0.0 || current >= 0.0 && previous < 0.0;
        if crossed {
            self.actual_cross += 1;
        }
        self.last_output = value;
        self.number < 0
            && self.frac_max.is_none()
            && match self.edge {
                EdgeType::Rise => new_rise,
                EdgeType::Fall => new_fall,
                EdgeType::Cross => crossed,
            }
    }

    fn refresh_target(&mut self, authored_target: Value) {
        if let Some(frac_max) = self.frac_max {
            if self.target_changed {
                self.output_target = frac_max * self.maximum;
            }
        } else {
            // Legacy moving-RHS syntax uses the current RHS as a fixed level
            // while searching the retained dependent-variable bracket.
            self.output_target = authored_target;
        }
    }

    fn search_history(&mut self, minval: Value, after: Option<Value>) -> Option<Value> {
        if self.history.len() < 2 {
            return self.found;
        }
        for index in self.result_index..self.history.len() - 1 {
            let (axis, value) = self.history[index];
            let (next_axis, next_value) = self.history[index + 1];
            if after.is_some_and(|trigger| next_axis <= trigger) {
                continue;
            }
            let difference = value - self.output_target;
            let next_difference = next_value - self.output_target;
            if (difference < 0.0) != (next_difference < 0.0) {
                if (next_value - value).abs() < minval {
                    // RiseFallDelay updates an already-found dynamic result to
                    // the left bracket, but deliberately does not turn this
                    // near-flat first crossing into a found result.
                    if self.found.is_some() {
                        self.found = Some(axis);
                    }
                } else {
                    self.found = Some(interpolate_sample(
                        value,
                        axis,
                        next_value,
                        next_axis,
                        self.output_target,
                    ));
                }
                self.target_changed = false;
                self.result_index = index;
                break;
            }
            if difference.abs() < minval && next_difference.abs() >= minval {
                self.found = Some(axis);
            }
        }
        self.found
    }

    fn prune_consumed_history(&mut self) {
        // Match Xyce's bounded-history maintenance. Retain the bracket at the
        // consumed index so a revised FRAC_MAX target can resume from it.
        const PRUNING_THRESHOLD: usize = 1000;
        if self.variable_history() && self.result_index > PRUNING_THRESHOLD {
            self.history.drain(..self.result_index);
            self.result_index = 0;
        }
    }
}

impl LegacyFracDelayTracker {
    pub(crate) fn new(trigger: &TrigSpec, target: &TrigSpec, minval: Value) -> Self {
        Self {
            trigger: LegacyFracClauseTracker::new(trigger),
            target: LegacyFracClauseTracker::new(target),
            minval,
            initialized: false,
            previous_trigger: 0.0,
            previous_target: 0.0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        axis: Value,
        trigger_value: Value,
        trigger_target: Value,
        target_value: Value,
        target_target: Value,
    ) -> Option<(Value, Value)> {
        if !self.initialized {
            self.trigger.last_output = trigger_value;
            self.target.last_output = target_value;
            self.initialized = true;
        }

        let record_data = self
            .trigger
            .variable_history_changed(trigger_value, self.minval)
            || self
                .target
                .variable_history_changed(target_value, self.minval);
        self.trigger
            .record_before_count(axis, trigger_value, self.previous_trigger, record_data);
        self.target
            .record_before_count(axis, target_value, self.previous_target, record_data);

        self.trigger.refresh_target(trigger_target);
        let new_trigger_window = self
            .trigger
            .update_rfc_counts(trigger_value, self.trigger.output_target);
        if new_trigger_window {
            self.trigger.found = None;
            self.target.found = None;
        }
        let new_target_window = self
            .target
            .update_rfc_counts(target_value, self.target.output_target);
        if new_target_window {
            self.target.found = None;
        }

        if let Some(at) = self.trigger.at {
            if self.trigger.found.is_none() && axis >= at {
                self.trigger.found = Some(axis);
            }
        } else if (self.trigger.found.is_none() || self.trigger.target_changed)
            && self.trigger.within_rfc_window()
        {
            let old_trigger = self.trigger.found;
            self.trigger.search_history(self.minval, None);
            if self.trigger.found != old_trigger
                && self
                    .trigger
                    .found
                    .zip(self.target.found)
                    .is_some_and(|(trigger, target)| target < trigger)
            {
                self.target.found = None;
            }
        }

        self.target.refresh_target(target_target);
        if let Some(trigger) = self.trigger.found
            && (self.target.found.is_none()
                || self.target.target_changed
                || self.target.found.is_some_and(|target| target < trigger))
            && self.target.within_rfc_window()
        {
            self.target.search_history(self.minval, Some(trigger));
        }

        self.trigger.prune_consumed_history();
        self.target.prune_consumed_history();

        self.previous_trigger = trigger_value;
        self.previous_target = target_value;
        self.trigger.found.zip(self.target.found)
    }
}

impl DelayConditionTracker {
    pub(crate) fn new(
        edge: EdgeType,
        number: isize,
        occurrence_explicit: bool,
        minval: Value,
    ) -> Self {
        Self {
            mode: DelayTrackerMode::Modern,
            edge,
            number,
            occurrence_explicit,
            minval,
            actual_count: 0,
            previous: None,
            continuous: false,
            legacy_negative_search_open: true,
        }
    }

    pub(crate) fn new_legacy(
        edge: EdgeType,
        number: isize,
        occurrence_explicit: bool,
        minval: Value,
    ) -> Self {
        let mut tracker = Self::new(edge, number, occurrence_explicit, minval);
        tracker.mode = DelayTrackerMode::Legacy;
        tracker
    }

    pub(crate) fn new_continuous(
        edge: EdgeType,
        number: isize,
        occurrence_explicit: bool,
        minval: Value,
    ) -> Self {
        let mut tracker = Self::new(edge, number, occurrence_explicit, minval);
        tracker.continuous = true;
        tracker
    }

    /// A DC restart breaks interpolation but preserves the scalar event
    /// count. The live .PRINT path also retains its selected endpoints.
    pub(crate) fn reset_segment(&mut self) {
        self.previous = None;
    }

    pub(crate) fn minval(&self) -> Value {
        self.minval
    }

    pub(crate) fn update_with_td(
        &mut self,
        axis: Value,
        value: Value,
        target: Value,
        td: Option<Value>,
    ) -> Option<Value> {
        let previous = self.previous.replace((axis, value, target));
        let (previous_axis, previous_value, previous_target) = previous?;
        match self.mode {
            DelayTrackerMode::Modern => self.update_modern(
                previous_axis,
                previous_value,
                previous_target,
                axis,
                value,
                target,
                td,
            ),
            DelayTrackerMode::Legacy => {
                self.update_legacy(previous_axis, previous_value, axis, value, target)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_modern(
        &mut self,
        previous_axis: Value,
        previous_value: Value,
        previous_target: Value,
        axis: Value,
        value: Value,
        target: Value,
        td: Option<Value>,
    ) -> Option<Value> {
        // The edge is the step of value - target, as for WHEN.
        let (edge_previous, edge_current) =
            condition_edge_samples(previous_value, value, previous_target, target);
        if edge_current == edge_previous {
            return None;
        }
        let previous_difference = previous_value - previous_target;
        let current_difference = value - target;
        let found = current_difference.abs() < self.minval
            || previous_difference < 0.0 && current_difference > 0.0
            || previous_difference > 0.0 && current_difference < 0.0;
        if !found {
            return None;
        }

        // Solve for the intersection on this interval. Forming global
        // intercepts loses a small time offset or overflows at a large bias.
        let fraction = crossing_fraction(previous_value, value, previous_target, target);
        let event_axis = interpolate_extended_real(previous_axis, axis, fraction);
        if !delay_td_accepts_modern_event(event_axis, td, self.minval) {
            return None;
        }

        let rise = edge_current > edge_previous;
        let fall = edge_current < edge_previous;
        let requested = !self.occurrence_explicit
            || match self.edge {
                EdgeType::Rise => rise,
                EdgeType::Fall => fall,
                EdgeType::Cross => true,
            };
        if !requested {
            return None;
        }
        self.actual_count += 1;
        if self.number > 0
            && if self.continuous {
                self.actual_count < self.number as usize
            } else {
                self.actual_count != self.number as usize
            }
        {
            return None;
        }
        Some(event_axis)
    }

    fn update_legacy(
        &mut self,
        previous_axis: Value,
        previous_value: Value,
        axis: Value,
        value: Value,
        target: Value,
    ) -> Option<Value> {
        let previous_difference = previous_value - target;
        let current_difference = value - target;

        if self.occurrence_explicit {
            let rise = current_difference >= 0.0 && previous_difference < 0.0;
            let fall = current_difference <= 0.0 && previous_difference > 0.0;
            let crossed = rise || fall;
            let requested_window = match self.edge {
                EdgeType::Rise => rise,
                EdgeType::Fall => fall,
                EdgeType::Cross => crossed,
            };
            self.actual_count += usize::from(requested_window);
            if self.number < 0 {
                if requested_window {
                    self.legacy_negative_search_open = true;
                }
                if !self.legacy_negative_search_open {
                    return None;
                }
            }
            if self.number >= 0
                && if self.continuous {
                    self.actual_count < self.number as usize
                } else {
                    self.actual_count != self.number as usize
                }
            {
                return None;
            }
        }

        let previous_negative = previous_difference < 0.0;
        let current_negative = current_difference < 0.0;
        if previous_negative != current_negative {
            if (value - previous_value).abs() < self.minval {
                // Xyce avoids dividing here but does not mark the clause as
                // found in this branch.
                return None;
            }
            let event = Some(interpolate_sample(
                previous_value,
                previous_axis,
                value,
                axis,
                target,
            ));
            if self.occurrence_explicit && self.number < 0 {
                self.legacy_negative_search_open = false;
            }
            return event;
        }
        if previous_difference.abs() < self.minval && current_difference.abs() >= self.minval {
            if self.occurrence_explicit && self.number < 0 {
                self.legacy_negative_search_open = false;
            }
            return Some(previous_axis);
        }
        None
    }
}

fn delay_at_is_reached(
    axis: &[Value],
    target: Value,
    segment_starts: &[usize],
    minval: Value,
) -> bool {
    let Some((&minimum, &maximum)) = axis
        .iter()
        .min_by(|left, right| left.total_cmp(right))
        .zip(axis.iter().max_by(|left, right| left.total_cmp(right)))
    else {
        return false;
    };
    if target < minimum || target > maximum {
        return false;
    }
    let ascending = axis
        .windows(2)
        .enumerate()
        .find_map(|(segment, pair)| {
            (segment_starts.binary_search(&(segment + 1)).is_err() && pair[0] != pair[1])
                .then_some(pair[1] > pair[0])
        })
        .unwrap_or(true);
    axis.iter().any(|sample| {
        if ascending {
            sample - minval >= target
        } else {
            sample - minval <= target
        }
    })
}

/// Whether Xyce counts an accepted step at `time` in a measure's window:
/// before `TD` or `FROM` or after `TO`, each relaxed by MINVAL, it does not
/// (Base::withinTimeWindow, N_IO_MeasureBase.C:668-677).
pub(crate) fn xyce_window_accepts(
    time: Value,
    from: Option<Value>,
    to: Option<Value>,
    td: Option<Value>,
    minval: Value,
) -> bool {
    !(td.is_some_and(|td| time < td * (1.0 - minval))
        || from.is_some_and(|from| time < from * (1.0 - minval))
        || to.is_some_and(|to| time > to * (1.0 + minval)))
}

/// Xyce's `DUTY`, `ON_TIME`, `OFF_TIME` and `FREQ` statistics, fed one
/// accepted step at a time as TranStats::updateTran feeds them
/// (N_IO_MeasureTranStats.C:90-115). Each step after the first adds the time
/// since the step before it, judged by the value at the new step.
#[derive(Debug, Clone, Default)]
pub(crate) struct OnOffAccumulator {
    last: Option<(Value, Value)>,
    in_on_state: bool,
    duty_on_time: Value,
    window: Value,
    on_time: Value,
    off_time: Value,
    on_cycles: u64,
    off_cycles: u64,
    rising: u64,
    falling: u64,
}

impl OnOffAccumulator {
    pub(crate) fn push(&mut self, time: Value, value: Value, on: Value, off: Value, minval: Value) {
        if let Some((last_time, last_value)) = self.last {
            let step = time - last_time;
            self.window += step;
            // Duty::updateMeasureVars: on above ON, or still on above OFF.
            if value + minval > on || (self.in_on_state && value + minval > off) {
                self.duty_on_time += step;
                self.in_on_state = true;
            } else {
                self.in_on_state = false;
            }
            // OnTime::updateMeasureVars and OffTime::updateMeasureVars.
            if value + minval >= on {
                self.on_time += step;
                if last_value < on {
                    self.on_cycles += 1;
                }
            }
            if value - minval <= off {
                self.off_time += step;
                if last_value > off {
                    self.off_cycles += 1;
                }
            }
            // Frequency::updateMeasureVars.
            if value + minval > on && last_value < on {
                self.rising += 1;
            }
            if value - minval < off && last_value > off {
                self.falling += 1;
            }
        }
        self.last = Some((time, value));
    }

    /// The statistic so far; `None` until a step has been seen.
    pub(crate) fn result(&self, statistic: OnOffStatistic) -> Option<Value> {
        self.last?;
        let per_cycle = |time: Value, cycles: u64| {
            if cycles > 0 {
                time / cycles as Value
            } else {
                time
            }
        };
        Some(match statistic {
            OnOffStatistic::Duty => self.duty_on_time / self.window,
            OnOffStatistic::OnTime => per_cycle(self.on_time, self.on_cycles),
            OnOffStatistic::OffTime => per_cycle(self.off_time, self.off_cycles),
            OnOffStatistic::Frequency => 0.5 * (self.rising + self.falling) as Value / self.window,
        })
    }
}

/// The window start a Xyce `TD` gives a range or extrema measure: the first
/// accepted step at or after `TD`, so the window opens on a sample and
/// nothing is interpolated there (N_IO_MeasureBase.C:668-677, with Xyce's
/// default MINVAL of 1e-12 as the relative tolerance). A later `FROM` still
/// opens the window where it is.
pub(crate) fn delayed_window_start(
    from: Option<Value>,
    td: Option<Value>,
    axis: &[Value],
) -> Option<Value> {
    let Some(td) = td else {
        return from;
    };
    let start = axis
        .iter()
        .copied()
        .find(|time| delay_td_accepts_sample(*time, Some(td), 1.0e-12))
        .unwrap_or(td);
    Some(from.map_or(start, |from| from.max(start)))
}

pub(crate) fn delay_td_accepts_sample(axis: Value, td: Option<Value>, minval: Value) -> bool {
    td.is_none_or(|td| axis.partial_cmp(&(td * (1.0 - minval))) != Some(std::cmp::Ordering::Less))
}

pub(crate) fn legacy_delay_accepts_sample(
    axis: Value,
    td: Option<Value>,
    window: MeasureWindow,
) -> bool {
    let MeasureWindow {
        from, to, minval, ..
    } = window;
    delay_td_accepts_sample(axis, td, minval)
        && from.is_none_or(|from| {
            axis.partial_cmp(&(from * (1.0 - minval))) != Some(std::cmp::Ordering::Less)
        })
        && to.is_none_or(|to| {
            axis.partial_cmp(&(to * (1.0 + minval))) != Some(std::cmp::Ordering::Greater)
        })
}

fn delay_td_accepts_modern_event(axis: Value, td: Option<Value>, minval: Value) -> bool {
    td.is_none_or(|td| axis > td * (1.0 - minval))
}

/// Xyce's `ERR`, `ERR1` and `ERR2` over the accepted points, one at a time
/// (`ErrorFunctions::updateTran` and `Err1`/`Err2::updateErrVars`,
/// N_IO_MeasureErrorFunctions.C): each point in the axis window whose measured
/// magnitude lies within `[YMIN, YMAX]` adds its error relative to
/// `max(|measured|, MINVAL)`.
pub(super) struct ErrorFunctionAccumulator {
    norm: ErrorFunctionNorm,
    lower: Value,
    upper: Value,
    minval: Value,
    ymin: Value,
    ymax: Value,
    sum: Value,
    count: usize,
    window_active: bool,
}

impl ErrorFunctionAccumulator {
    pub(super) fn new(
        norm: ErrorFunctionNorm,
        lower: Value,
        upper: Value,
        minval: Value,
        ymin: Value,
        ymax: Value,
    ) -> Self {
        Self {
            norm,
            lower,
            upper,
            minval,
            ymin,
            ymax,
            sum: 0.0,
            count: 0,
            window_active: false,
        }
    }

    #[inline]
    pub(super) fn push(&mut self, axis: Value, measured: Value, comparison: Value) {
        if !axis_in_error_window(axis, self.lower, self.upper, self.minval) {
            return;
        }
        self.window_active = true;
        let magnitude = measured.abs();
        let ymin_tolerance = self.ymin.abs() * 1.0e-12;
        let ymax_tolerance = self.ymax.abs() * 1.0e-12;
        if !(magnitude >= self.ymin - ymin_tolerance && magnitude <= self.ymax + ymax_tolerance) {
            return;
        }
        let denominator = magnitude.max(self.minval);
        let relative_error = (measured - comparison) / denominator;
        self.sum += match self.norm {
            ErrorFunctionNorm::RootMeanSquare => relative_error * relative_error,
            ErrorFunctionNorm::MeanAbsolute => relative_error.abs(),
        };
        self.count += 1;
    }

    pub(super) fn result(&self, name: &str) -> MeasureResult {
        if self.count == 0 {
            return if self.window_active {
                // Xyce initializes ERR on entry to the axis window, then its
                // zero-sample getter computes 0/0. Preserve that computed NaN
                // distinctly from a window that was never entered.
                MeasureResult::success(name, Value::NAN)
            } else {
                MeasureResult::failed(name, "ERR window contains no points")
            };
        }
        let mean = self.sum / self.count as Value;
        let result = match self.norm {
            ErrorFunctionNorm::RootMeanSquare => mean.sqrt(),
            ErrorFunctionNorm::MeanAbsolute => mean,
        };
        MeasureResult::success(name, result)
    }
}

fn axis_in_error_window(axis: Value, lower: Value, upper: Value, minval: Value) -> bool {
    let lower_tolerance = if lower.is_finite() {
        (lower * minval).abs()
    } else {
        0.0
    };
    let upper_tolerance = if upper.is_finite() {
        (upper * minval).abs()
    } else {
        0.0
    };
    axis >= lower - lower_tolerance && axis <= upper + upper_tolerance
}

fn first_measure_condition_event(
    condition: &WhenCondition,
    minval: Value,
    data: MeasureData<'_, '_>,
    lower: Value,
    upper: Value,
    segment_starts: &[usize],
) -> Result<Option<MeasureEvent>, String> {
    let MeasureData { axis, signals, .. } = data;
    let left = lookup_signal(signals, &condition.left)
        .ok_or_else(|| format!("When signal '{}' not found", condition.left))?;
    let right = resolve_measure_operand(&condition.right, signals)?;
    let candidates =
        measurement_condition_candidates(left, right, axis.len(), segment_starts, minval);
    Ok(select_measure_condition_occurrence(
        candidates.filter_map(|(segment, crossing)| {
            let event_axis =
                interpolate_extended_real(axis[segment], axis[segment + 1], crossing.fraction);
            point_event_axis_in_window(event_axis, lower, upper, minval).then_some((
                segment,
                crossing.fraction,
                event_axis,
                crossing.current_within_minval,
                crossing.direction,
            ))
        }),
        condition.occurrence.edge,
        condition.occurrence.number,
    ))
}

type MeasureEvent = (usize, Value, Value, bool);

pub(crate) fn point_event_axis_in_window(
    axis: Value,
    lower: Value,
    upper: Value,
    minval: Value,
) -> bool {
    let lower_tolerance = if lower.is_finite() {
        (lower * minval).abs()
    } else {
        0.0
    };
    let upper_tolerance = if upper.is_finite() {
        (upper * minval).abs()
    } else {
        0.0
    };
    // Xyce's window routines reject only an affirmative out-of-window
    // comparison. IEEE NaN therefore remains in-window and is retained as a
    // computed event location by both raw getters and terminal results.
    !(axis < lower - lower_tolerance || axis > upper + upper_tolerance)
}

type MeasureConditionCandidate = (usize, Value, Value, bool, MeasureConditionDirection);

fn select_measure_condition_occurrence(
    events: impl DoubleEndedIterator<Item = MeasureConditionCandidate>,
    edge: EdgeType,
    number: isize,
) -> Option<MeasureEvent> {
    if number < 0 {
        // A negative occurrence selects exactly one event from the end. Walk
        // backward instead of retaining all prior candidates to index them.
        let offset = number.checked_abs()? as usize - 1;
        return events
            .rev()
            .filter(|event| edge_matches_measure_condition(edge, event.4))
            .nth(offset)
            .map(|event| (event.0, event.1, event.2, event.3));
    }
    let requested = number.max(1) as usize;
    let mut count = 0usize;
    for event in events {
        count += match edge {
            EdgeType::Cross => 1,
            EdgeType::Rise => usize::from(event.4 == MeasureConditionDirection::Rise),
            // updateRFCcountForWhen increments FALL through an `else` when
            // the current sample is not greater than the prior sample. This
            // includes an indeterminate NaN comparison, even though the same
            // candidate cannot satisfy withinRFCWindowForWhen's strict `<`.
            EdgeType::Fall => usize::from(event.4 != MeasureConditionDirection::Rise),
        };
        if count >= requested && edge_matches_measure_condition(edge, event.4) {
            return Some((event.0, event.1, event.2, event.3));
        }
    }
    None
}

/// The edge of a `WHEN left=right` event: the step of left - right (see
/// [`condition_edge_samples`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeasureConditionDirection {
    Rise,
    Fall,
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MeasureConditionCrossing {
    pub(crate) fraction: Value,
    pub(crate) current_within_minval: bool,
    pub(crate) direction: MeasureConditionDirection,
}

fn measurement_condition_candidates<'a>(
    left: &'a [Value],
    right: ResolvedMeasureOperand<'a>,
    point_count: usize,
    segment_starts: &'a [usize],
    minval: Value,
) -> impl DoubleEndedIterator<Item = (usize, MeasureConditionCrossing)> + 'a {
    let right_aligned = match right {
        ResolvedMeasureOperand::Constant(_) => true,
        ResolvedMeasureOperand::Waveform(values) => values.len() >= point_count,
    };
    let segment_count =
        if left.len() == point_count && right_aligned && minval.is_finite() && minval >= 0.0 {
            point_count.saturating_sub(1)
        } else {
            0
        };
    // Candidate discovery must remain lazy: scalar and reverse-indexed
    // requests can finish without allocating or visiting the other crossings.
    (0..segment_count).filter_map(move |segment| {
        if segment_starts.binary_search(&(segment + 1)).is_ok() {
            return None;
        }
        let left_previous = left[segment];
        let left_current = left[segment + 1];
        let right_previous = right.value_at(segment)?;
        let right_current = right.value_at(segment + 1)?;
        measure_condition_crossing(
            left_previous,
            left_current,
            right_previous,
            right_current,
            minval,
        )
        .map(|crossing| (segment, crossing))
    })
}

#[cfg(test)]
fn measurement_condition_crossings(
    left: &[Value],
    right: ResolvedMeasureOperand<'_>,
    point_count: usize,
    segment_starts: &[usize],
    edge: EdgeType,
    minval: Value,
) -> Vec<(usize, Value)> {
    measurement_condition_candidates(left, right, point_count, segment_starts, minval)
        .filter(|(_, crossing)| edge_matches_measure_condition(edge, crossing.direction))
        .map(|(segment, crossing)| (segment, crossing.fraction))
        .collect()
}

pub(crate) fn measure_condition_crossing(
    left_previous: Value,
    left_current: Value,
    right_previous: Value,
    right_current: Value,
    minval: Value,
) -> Option<MeasureConditionCrossing> {
    if !minval.is_finite() || minval < 0.0 {
        return None;
    }
    let (edge_previous, edge_current) =
        condition_edge_samples(left_previous, left_current, right_previous, right_current);
    if edge_current == edge_previous {
        return None;
    }
    let previous_difference = left_previous - right_previous;
    let current_difference = left_current - right_current;
    let previous_equal = previous_difference.abs() < minval;
    let current_equal = current_difference.abs() < minval;
    // Entering Xyce's MINVAL equality band is the crossing. Normalize that
    // state before the next strict-sign test so leaving the band cannot emit
    // the same physical root a second time.
    let strict_crossing = !previous_equal
        && ((previous_difference < 0.0 && current_difference > 0.0)
            || (previous_difference > 0.0 && current_difference < 0.0));
    if !current_equal && !strict_crossing {
        return None;
    }
    let direction = if edge_current > edge_previous {
        MeasureConditionDirection::Rise
    } else if edge_current < edge_previous {
        MeasureConditionDirection::Fall
    } else {
        // IEEE comparisons with a NaN endpoint are both false. Xyce still
        // accepts current-point MINVAL equality for default CROSS, increments
        // its fall counter through the updateRFC `else`, but does not select
        // the event for an authored RISE or FALL qualifier.
        MeasureConditionDirection::Indeterminate
    };

    let fraction = crossing_fraction(left_previous, left_current, right_previous, right_current);
    // Xyce preserves the raw interpolated instant. In particular, a prior
    // NaN followed by current-point MINVAL equality produces a NaN instant
    // that passes its negative-form window checks and participates in RFC
    // occurrence counting.
    Some(MeasureConditionCrossing {
        fraction,
        current_within_minval: current_equal,
        direction,
    })
}

/// Keep the scale until the division if either the separation of two
/// signals or the change in separation exceeds binary64 range.
fn crossing_fraction(left0: Value, left1: Value, right0: Value, right1: Value) -> Value {
    let a = left0 - right0;
    let b = left1 - right1;
    if a == 0.0 && b == 0.0 {
        // Parallel, identical moving operands are equal at the current point.
        return 1.0;
    }
    let delta = b - a;
    if delta.is_finite() || ![left0, left1, right0, right1].iter().all(|x| x.is_finite()) {
        return -a / delta;
    }
    let minus_a = scaled_difference(right0, left0);
    minus_a
        .divide(scaled_difference(left1, right1).plus(minus_a))
        .binary64()
}

/// The two samples whose step is a `WHEN left=right` or `TRIG left=right`
/// event's edge: those of left - right, so a right operand that crosses a
/// constant left one is an event, and the event rises when left - right
/// does. ngspice (com_measure2.c:563-582) and LTspice count edges this way.
/// Xyce alone counts the left operand's own slope and passes over a
/// constant left operand (N_IO_MeasureWhenAT.C:178, 222-256;
/// N_IO_MeasureTrigTarg.C:723, 876-879), so RSpice follows the others in
/// every dialect. Against a constant right operand the left samples stand
/// for the difference, so that subtracting the level cannot round two
/// distinct samples into one.
fn condition_edge_samples(
    left_previous: Value,
    left_current: Value,
    right_previous: Value,
    right_current: Value,
) -> (Value, Value) {
    if right_previous == right_current {
        (left_previous, left_current)
    } else {
        (left_previous - right_previous, left_current - right_current)
    }
}

fn edge_matches_measure_condition(edge: EdgeType, direction: MeasureConditionDirection) -> bool {
    match edge {
        EdgeType::Rise => direction == MeasureConditionDirection::Rise,
        EdgeType::Fall => direction == MeasureConditionDirection::Fall,
        EdgeType::Cross => true,
    }
}

fn measurement_segment_slope(
    name: &str,
    axis: &[Value],
    signal: &[Value],
    segment: usize,
) -> MeasureResult {
    MeasureResult::success(
        name,
        accepted_row_secant_slope(
            axis[segment],
            signal[segment],
            axis[segment + 1],
            signal[segment + 1],
        ),
    )
}

pub(crate) fn accepted_row_secant_slope(
    previous_axis: Value,
    previous_signal: Value,
    current_axis: Value,
    current_signal: Value,
) -> Value {
    difference_ratio(current_signal, previous_signal, current_axis, previous_axis)
}

fn difference_ratio(a: Value, b: Value, c: Value, d: Value) -> Value {
    let dy = a - b;
    let dx = c - d;
    if (dx.is_finite() && dy.is_finite()) || ![a, b, c, d].iter().all(|x| x.is_finite()) {
        return dy / dx;
    }
    scaled_difference(a, b)
        .divide(scaled_difference(c, d))
        .binary64()
}

fn scaled_difference(a: Value, b: Value) -> ScaledValue {
    ScaledValue::new(a).plus(ScaledValue::new(-b))
}

pub(super) fn interpolate_sample(x0: Value, y0: Value, x1: Value, y1: Value, x: Value) -> Value {
    let fraction = difference_ratio(x, x0, x1, x0);
    interpolate_extended_real(y0, y1, fraction)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum AcceptedRowAtMatch {
    Current,
    PreviousSegment { fraction: Value },
}

/// Classify one accepted row using Xyce's shared `AT=` rule.
///
/// The current endpoint has priority because FIND snaps to its exact dependent
/// value while DERIV uses the accepted row's backward secant. Otherwise, a
/// strict bracket or a previous endpoint inside the authored `MINVAL` band
/// qualifies the row. Passing `None` at a DC rollover prevents a cross-segment
/// bracket while still permitting a current-endpoint match.
pub(crate) fn accepted_row_at_match(
    previous_axis: Option<Value>,
    current_axis: Value,
    target: Value,
    minval: Value,
) -> Option<AcceptedRowAtMatch> {
    if !target.is_finite() || !minval.is_finite() || minval < 0.0 {
        return None;
    }
    if !current_axis.is_finite() {
        return None;
    }
    let current_difference = current_axis - target;
    if current_difference.abs() < minval {
        return Some(AcceptedRowAtMatch::Current);
    }

    let previous_axis = previous_axis?;
    if !previous_axis.is_finite() {
        return None;
    }
    let previous_difference = previous_axis - target;
    let strictly_bracketed = (previous_difference < 0.0 && current_difference > 0.0)
        || (previous_difference > 0.0 && current_difference < 0.0);
    if !strictly_bracketed && previous_difference.abs() >= minval {
        return None;
    }

    if current_axis == previous_axis {
        return None;
    }
    let fraction = difference_ratio(target, previous_axis, current_axis, previous_axis);
    if !fraction.is_finite() {
        return None;
    }
    Some(AcceptedRowAtMatch::PreviousSegment { fraction })
}

fn find_at_accepted_row(
    previous: Option<(Value, Value)>,
    current: (Value, Value),
    target: Value,
    minval: Value,
) -> Result<Option<Value>, &'static str> {
    let Some(relation) =
        accepted_row_at_match(previous.map(|(axis, _)| axis), current.0, target, minval)
    else {
        return Ok(None);
    };
    let value = match relation {
        AcceptedRowAtMatch::Current => current.1,
        AcceptedRowAtMatch::PreviousSegment { fraction } => {
            let Some((_, previous_signal)) = previous else {
                return Ok(None);
            };
            interpolate_extended_real(previous_signal, current.1, fraction)
        }
    };
    Ok(Some(value))
}

fn find_at_accepted_points(
    axis: &[Value],
    signal: &[Value],
    target: Value,
    minval: Value,
    segment_starts: &[usize],
) -> Result<Option<Value>, &'static str> {
    if axis.len() != signal.len() || axis.is_empty() {
        return Ok(None);
    }
    for row in 0..axis.len() {
        let starts_segment = row == 0 || segment_starts.binary_search(&row).is_ok();
        let previous = (!starts_segment).then(|| (axis[row - 1], signal[row - 1]));
        if let Some(value) =
            find_at_accepted_row(previous, (axis[row], signal[row]), target, minval)?
        {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn derivative_at_accepted_points(
    axis: &[Value],
    signal: &[Value],
    target: Value,
    minval: Value,
    segment_starts: &[usize],
) -> Result<Option<Value>, &'static str> {
    if axis.len() != signal.len() || axis.len() < 2 {
        return Ok(None);
    }
    // Xyce initializes state at the first global row but does not evaluate a
    // DERIV AT there. Later DC rollovers remain eligible after resetting the
    // previous state to the current accepted row, which correctly classifies
    // their self-secants as undefined.
    for row in 1..axis.len() {
        let starts_segment = segment_starts.binary_search(&row).is_ok();
        let previous_axis = (!starts_segment).then_some(axis[row - 1]);
        if accepted_row_at_match(previous_axis, axis[row], target, minval).is_none() {
            continue;
        }
        let previous_row = if starts_segment { row } else { row - 1 };
        return Ok(Some(accepted_row_secant_slope(
            axis[previous_row],
            signal[previous_row],
            axis[row],
            signal[row],
        )));
    }
    Ok(None)
}

/// Interpolate values in the extended-real domain used by direct measurement
/// operands. Finite endpoints retain the conventional linear formula. At an
/// interior point, a single infinite endpoint dominates and equal signed
/// infinities remain constant; opposite infinities are undefined and yield
/// NaN, which is retained as a computed undefined numeric result.
pub(crate) fn interpolate_extended_real(left: Value, right: Value, fraction: Value) -> Value {
    if fraction == 0.0 {
        return left;
    }
    if fraction == 1.0 {
        return right;
    }
    if left == right {
        return left;
    }
    if !(0.0..1.0).contains(&fraction) {
        // MINVAL endpoint handling can intentionally extrapolate a crossing.
        // Preserve the canonical affine arithmetic there; the extended-real
        // dominance rules below apply only to true interpolation.
        return left + fraction * (right - left);
    }
    if left.is_finite() && right.is_finite() {
        let delta = right - left;
        return if delta.is_finite() {
            left + fraction * delta
        } else {
            (1.0 - fraction) * left + fraction * right
        };
    }
    match (left.is_infinite(), right.is_infinite()) {
        (true, false) => left,
        (false, true) => right,
        _ => Value::NAN,
    }
}

impl Default for MeasureEngine {
    fn default() -> Self {
        Self::new()
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measurement_parameters_read_operators_in_their_deck_grammar() {
        use crate::config::ExpressionDialect;
        let engine = MeasureEngine::new();
        let mut params = crate::netlist::ParamContext::new();
        let reference = [MeasureResult::success("prior", 3.0)];
        for (dialect, expected) in [
            (ExpressionDialect::Xyce, 0.0),
            (ExpressionDialect::Ngspice, 9.0),
        ] {
            params.set_expression_dialect(dialect);
            for (source, value) in [("prior^2", expected), ("prior**2", 9.0)] {
                let result = engine
                    .eval_param(
                        "result",
                        &MeasureExpression::expression(source),
                        &reference,
                        (&params).into(),
                        0,
                        &crate::abort_signal::NoAbort,
                    )
                    .unwrap();
                assert_eq!(result.raw_value, Some(value), "{dialect:?}, {source}");
            }
        }
    }

    fn engine_with(statement: MeasureStatement) -> MeasureEngine {
        let mut engine = MeasureEngine::new();
        engine.add(statement);
        engine
    }

    fn find_at_statement(
        name: &str,
        analysis: &str,
        target: Value,
        minval: Value,
    ) -> MeasureStatement {
        MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::Find {
                signal: "Y".to_string(),
                at: Some(target),
                when: None,
                from: None,
                to: None,
                td: None,
                minval,
            },
            analysis: analysis.to_string(),
            goal: None,
            tolerance: None,
        }
    }

    fn derivative_at_statement(
        name: &str,
        analysis: &str,
        target: Value,
        minval: Value,
    ) -> MeasureStatement {
        MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::Derivative {
                signal: "Y".to_string(),
                at: Some(target),
                when: None,
                from: None,
                to: None,
                td: None,
                minval,
            },
            analysis: analysis.to_string(),
            goal: None,
            tolerance: None,
        }
    }

    #[test]
    fn finite_axis_brackets_need_not_have_representable_widths() {
        let peak = 1e308;
        assert_eq!(accepted_row_secant_slope(-peak, peak, peak, -peak), -1.);
        assert_eq!(
            accepted_row_at_match(Some(-peak), peak, 0., 1e-12),
            Some(AcceptedRowAtMatch::PreviousSegment { fraction: 0.5 })
        );
        let root = measure_condition_crossing(-peak, peak, peak, -peak, 1e-12).unwrap();
        assert_eq!(root.fraction, 0.5);
        assert_eq!(interpolate_extended_real(-peak, peak, root.fraction), 0.);
    }

    #[test]
    fn extended_real_interpolation_preserves_endpoints_and_infinities() {
        assert_eq!(interpolate_extended_real(3.0, 5.0, 0.5), 4.0);
        assert_eq!(
            interpolate_extended_real(Value::INFINITY, Value::NEG_INFINITY, 0.0),
            Value::INFINITY
        );
        assert_eq!(
            interpolate_extended_real(Value::INFINITY, Value::NEG_INFINITY, 1.0),
            Value::NEG_INFINITY
        );
        assert_eq!(
            interpolate_extended_real(Value::NEG_INFINITY, Value::NEG_INFINITY, 0.5),
            Value::NEG_INFINITY
        );
        assert_eq!(
            interpolate_extended_real(Value::INFINITY, 0.0, 0.5),
            Value::INFINITY
        );
        assert!(interpolate_extended_real(Value::INFINITY, Value::NEG_INFINITY, 0.5).is_nan());
        assert!(interpolate_extended_real(Value::INFINITY, 0.0, 1.5).is_nan());
    }

    #[test]
    fn find_at_accepted_rows_follow_xyce_minval_and_segment_rules() {
        let default_minval = XYCE_DEFAULT_MEASURE_MINVAL;

        assert_eq!(
            find_at_accepted_row(None, (0.0, 2.0), 5.0e-13, default_minval).unwrap(),
            Some(2.0),
            "the default equality band returns the first accepted value"
        );
        assert_eq!(
            find_at_accepted_row(None, (0.0, 2.0), 0.25, 0.5).unwrap(),
            Some(2.0),
            "an authored large MINVAL returns the current value early"
        );
        assert_eq!(
            find_at_accepted_row(None, (0.0, 0.0), 5.0e-13, 1.0e-14).unwrap(),
            None
        );
        assert_eq!(
            find_at_accepted_row(Some((0.0, 0.0)), (1.0, 1.0e12), 5.0e-13, 1.0e-14,).unwrap(),
            Some(0.5),
            "a smaller MINVAL waits for the steep segment interpolation"
        );
        assert_eq!(
            find_at_accepted_row(Some((0.0, 0.0)), (1.0, 10.0), 1.0 - 5.0e-13, default_minval,)
                .unwrap(),
            Some(10.0),
            "a near-current endpoint returns the exact current signal"
        );
        assert_eq!(
            find_at_accepted_row(Some((0.0, 2.0)), (1.0, 3.0), 1.0, 0.0).unwrap(),
            None,
            "strict MINVAL comparison makes zero reject even exact endpoints"
        );

        let extrapolated = find_at_accepted_row(Some((1.0, 4.0)), (2.0, 10.0), 0.995, 0.01)
            .expect("the extrapolation is defined")
            .expect("a prior point inside MINVAL qualifies the accepted row");
        assert!((extrapolated - 3.97).abs() < 1.0e-12);
        assert_eq!(
            find_at_accepted_row(Some((1.0, 4.0)), (2.0, 10.0), 0.98, 0.01).unwrap(),
            None,
            "a target beyond the prior equality band and segment range fails"
        );

        let nested_axis = [0.0, 1.0, 2.0, 3.0];
        let nested_signal = [10.0, 11.0, 20.0, 21.0];
        assert_eq!(
            find_at_accepted_points(&nested_axis, &nested_signal, 2.0, default_minval, &[2],)
                .unwrap(),
            Some(20.0)
        );
        assert_eq!(
            find_at_accepted_points(
                &nested_axis,
                &nested_signal,
                2.0 + 5.0e-13,
                default_minval,
                &[2],
            )
            .unwrap(),
            Some(20.0),
            "a near target at a later segment start has no prior row"
        );
        assert_eq!(
            find_at_accepted_points(&nested_axis, &nested_signal, 1.5, default_minval, &[2],)
                .unwrap(),
            None,
            "the apparent bracket across a DC segment barrier is invalid"
        );

        let undefined = find_at_accepted_points(
            &[0.0, 1.0, 0.5],
            &[Value::INFINITY, Value::NEG_INFINITY, 7.0],
            0.5,
            default_minval,
            &[],
        )
        .expect("the first accepted interpolation is a computed numeric result")
        .expect("the accepted point is found");
        assert!(undefined.is_nan());
    }

    #[test]
    fn scalar_find_and_when_results_retain_their_event_axes() {
        let axis = [0.0, 1.0];
        let dependent = [0.0, 10.0];
        let condition = [-1.0, 1.0];
        let signals = HashMap::from([
            ("Y".to_string(), dependent.as_slice()),
            ("CONDITION".to_string(), condition.as_slice()),
        ]);
        let when = WhenCondition {
            left: "CONDITION".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence::default(),
        };
        let mut engine = MeasureEngine::new();
        engine.add(find_at_statement(
            "find_at",
            "TRAN",
            0.25,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        engine.add(find_at_statement(
            "find_at_outside",
            "TRAN",
            2.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        engine.add(MeasureStatement {
            name: "find_when".to_string(),
            measure_type: MeasureType::Find {
                signal: "Y".to_string(),
                at: None,
                when: Some(when.clone()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        });
        engine.add(MeasureStatement {
            name: "when".to_string(),
            measure_type: MeasureType::When {
                condition: when,
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        });

        let results = engine.evaluate(&axis, &signals);
        assert_eq!(results[0].value, Some(2.5));
        assert_eq!(results[0].event_axis, Some(0.25));
        assert!(!results[1].passed);
        assert_eq!(results[1].event_axis, Some(2.0));
        assert_eq!(results[2].value, Some(5.0));
        assert_eq!(results[2].event_axis, Some(0.5));
        assert_eq!(results[3].value, Some(0.5));
        assert_eq!(results[3].event_axis, Some(0.5));
        assert!(results[0].passed && results[2].passed && results[3].passed);
    }

    #[test]
    fn find_at_accepted_rows_reject_invalid_programmatic_limits() {
        let previous = Some((0.0, 1.0));
        let current = (1.0, 2.0);
        assert_eq!(
            find_at_accepted_row(previous, current, 0.5, -1.0).unwrap(),
            None
        );
        assert_eq!(
            find_at_accepted_row(previous, current, 0.5, Value::NAN).unwrap(),
            None
        );
        assert_eq!(
            find_at_accepted_row(previous, current, 0.5, Value::INFINITY).unwrap(),
            None
        );
        assert_eq!(
            find_at_accepted_row(previous, current, Value::NAN, 1.0).unwrap(),
            None
        );
        assert_eq!(
            find_at_accepted_row(previous, current, Value::INFINITY, 1.0).unwrap(),
            None
        );

        let axis = [0.0, 1.0];
        let values = [0.0, 1.0];
        let mut signals = HashMap::new();
        signals.insert("Y".to_string(), values.as_slice());
        for minval in [-1.0, Value::NAN, Value::INFINITY] {
            let scalar = engine_with(find_at_statement("invalid", "TRAN", 0.5, minval))
                .evaluate(&axis, &signals);
            assert!(!scalar[0].passed);

            let continuous = engine_with(find_at_statement(
                "invalid_continuous",
                "TRAN_CONT",
                0.5,
                minval,
            ))
            .evaluate_continuous(&axis, &signals, &[]);
            assert!(continuous[0].failure.is_some());
            assert!(continuous[0].records.is_empty());

            let derivative = engine_with(derivative_at_statement(
                "invalid_derivative",
                "TRAN",
                0.5,
                minval,
            ))
            .evaluate(&axis, &signals);
            assert!(!derivative[0].passed);

            let continuous_derivative = engine_with(derivative_at_statement(
                "invalid_continuous_derivative",
                "TRAN_CONT",
                0.5,
                minval,
            ))
            .evaluate_continuous(&axis, &signals, &[]);
            assert!(continuous_derivative[0].failure.is_some());
            assert!(continuous_derivative[0].records.is_empty());
        }
    }

    #[test]
    fn scalar_and_continuous_find_at_keep_accepted_row_order() {
        let axis = [0.0, 2.0, 1.0];
        let values = [0.0, 20.0, 100.0];
        let mut signals = HashMap::new();
        signals.insert("Y".to_string(), values.as_slice());

        let scalar = engine_with(find_at_statement(
            "scalar",
            "TRAN",
            1.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&axis, &signals);
        assert_eq!(scalar[0].value, Some(10.0));

        let continuous = engine_with(find_at_statement(
            "continuous",
            "TRAN_CONT",
            1.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate_continuous(&axis, &signals, &[]);
        assert_eq!(continuous[0].records.len(), 1);
        assert_eq!(continuous[0].records[0].value, 10.0);
        assert_eq!(continuous[0].records[0].event_axis, Some(1.0));
    }

    #[test]
    fn derivative_at_uses_the_first_accepted_rows_backward_secant() {
        let axis = [0.0, 1.0, 2.0];
        let values = [0.0, 10.0, 40.0];
        let mut signals = HashMap::new();
        signals.insert("Y".to_string(), values.as_slice());

        let scalar = engine_with(derivative_at_statement("slope", "TRAN", 1.05, 0.1))
            .evaluate(&axis, &signals);
        assert_eq!(scalar[0].value, Some(10.0));

        let continuous = engine_with(derivative_at_statement(
            "slope_continuous",
            "TRAN_CONT",
            1.05,
            0.1,
        ))
        .evaluate_continuous(&axis, &signals, &[]);
        assert_eq!(continuous[0].records[0].value, 10.0);

        let nonmonotonic_axis = [0.0, 2.0, 1.0];
        let nonmonotonic_values = [0.0, 20.0, 100.0];
        signals.insert("Y".to_string(), nonmonotonic_values.as_slice());
        let first_bracket = engine_with(derivative_at_statement(
            "first_bracket",
            "TRAN",
            1.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&nonmonotonic_axis, &signals);
        assert_eq!(first_bracket[0].value, Some(10.0));

        let exact_zero_band = engine_with(derivative_at_statement("zero_band", "TRAN", 1.0, 0.0))
            .evaluate(&axis, &signals);
        assert!(!exact_zero_band[0].passed);
    }

    #[test]
    fn find_and_derivative_at_classify_singletons_barriers_and_zero_widths() {
        let singleton_axis = [0.0];
        let singleton_values = [3.0];
        let mut singleton_signals = HashMap::new();
        singleton_signals.insert("Y".to_string(), singleton_values.as_slice());
        let found = engine_with(find_at_statement(
            "singleton_find",
            "TRAN",
            0.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&singleton_axis, &singleton_signals);
        assert_eq!(found[0].value, Some(3.0));
        let derivative = engine_with(derivative_at_statement(
            "singleton_derivative",
            "TRAN",
            0.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&singleton_axis, &singleton_signals);
        assert!(!derivative[0].passed);

        let nested_axis = [0.0, 1.0, 2.0, 3.0];
        let nested_values = [10.0, 11.0, 20.0, 21.0];
        let mut nested_signals = HashMap::new();
        nested_signals.insert("Y".to_string(), nested_values.as_slice());
        let nested_engine = engine_with(derivative_at_statement(
            "segment_start_derivative",
            "DC",
            2.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        let nested = nested_engine.evaluate_with_segment_starts(MeasureData {
            axis: &nested_axis,
            signals: &nested_signals,
            segment_starts: &[2],
        });
        assert!(nested[0].passed, "the rollover self-secant is computed 0/0");
        assert!(nested[0].value.is_some_and(Value::is_nan));

        let duplicate_axis = [0.0, 0.0];
        let changing_values = [0.0, 1.0];
        let constant_values = [1.0, 1.0];
        let mut duplicate_signals = HashMap::new();
        duplicate_signals.insert("Y".to_string(), changing_values.as_slice());
        let infinite = engine_with(derivative_at_statement(
            "infinite",
            "TRAN",
            0.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&duplicate_axis, &duplicate_signals);
        assert_eq!(infinite[0].value, Some(Value::INFINITY));
        duplicate_signals.insert("Y".to_string(), constant_values.as_slice());
        let undefined = engine_with(derivative_at_statement(
            "undefined",
            "TRAN",
            0.0,
            XYCE_DEFAULT_MEASURE_MINVAL,
        ))
        .evaluate(&duplicate_axis, &duplicate_signals);
        assert!(undefined[0].passed);
        assert!(undefined[0].value.is_some_and(Value::is_nan));
    }

    #[test]
    fn integration_over_one_selected_sample_is_zero() {
        let statement = MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            goal: None,
            tolerance: None,
            name: "area".to_string(),
            measure_type: MeasureType::Integ {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(2.0),
            },
            analysis: "AC".to_string(),
        };
        let axis = [1.0, 2.0, 3.0];
        let values = [4.0, 5.0, 6.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);

        let results = engine_with(statement).evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(0.0));
        assert!(results[0].passed);
    }

    fn window_statement(
        name: &str,
        analysis: &str,
        kind: &str,
        from: Option<Value>,
        to: Option<Value>,
    ) -> MeasureStatement {
        let signal = "V(X)".to_string();
        MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: match kind {
                "INTEG" => MeasureType::Integ {
                    td: None,
                    signal,
                    from,
                    to,
                },
                "RMS" => MeasureType::Rms {
                    td: None,
                    signal,
                    from,
                    to,
                },
                _ => MeasureType::Avg {
                    td: None,
                    signal,
                    from,
                    to,
                },
            },
            analysis: analysis.to_string(),
        }
    }

    #[test]
    fn integrals_interpolate_a_window_that_falls_between_samples() {
        // `.dc V1 0 1 0.3` of v(x)=x, window 0.1..0.8. ngspice 46 also reads
        // INTEG 0.315; RSpice used to drop the slices outside the first and
        // last in-window samples and read 0.135. RMS is the trapezoid of the
        // squares over 0.1, 0.3, 0.6, 0.8.
        let axis = [0.0, 0.3, 0.6, 0.9];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(X)".to_string(), &axis);
        let mut engine = MeasureEngine::new();
        for (name, kind) in [("integ", "INTEG"), ("rms", "RMS"), ("avg", "AVG")] {
            engine.add(window_statement(name, "DC", kind, Some(0.1), Some(0.8)));
        }
        let results = engine.evaluate(&axis, &signals);

        let rms: Value =
            ((0.01 + 0.09) / 2.0 * 0.2 + (0.09 + 0.36) / 2.0 * 0.3 + (0.36 + 0.64) / 2.0 * 0.2)
                / 0.7;
        for (result, expected) in results.iter().zip([0.315, rms.sqrt(), 0.45]) {
            let value = result.value.expect("window measures pass");
            assert!(
                (value - expected).abs() < 1e-12,
                "{}: {value} != {expected}",
                result.name
            );
        }

        // A window strictly between two samples still has a defined area.
        let mut inner = MeasureEngine::new();
        inner.add(window_statement(
            "inner",
            "TRAN",
            "INTEG",
            Some(0.4),
            Some(0.5),
        ));
        let value = inner.evaluate(&axis, &signals)[0]
            .value
            .expect("inner window");
        assert!((value - 0.045).abs() < 1e-12, "{value}");
    }

    #[test]
    fn integrals_do_not_bridge_the_jump_between_nested_dc_passes() {
        // `.dc V1 1 0 -0.5 V2 0 1 1` of v(x)*(1+v(y)): two descending passes.
        let axis = [1.0, 0.5, 0.0, 1.0, 0.5, 0.0];
        let values = [1.0, 0.5, 0.0, 2.0, 1.0, 0.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(X)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        engine.add(window_statement("integ", "DC", "INTEG", None, None));
        engine.add(window_statement("avg", "DC", "AVG", None, None));
        let results = engine.evaluate_with_segment_starts(MeasureData {
            axis: &axis,
            signals: &signals,
            segment_starts: &[3],
        });
        // Passes integrate to 0.5 and 1.0 over unit width each; the sweep
        // descends, so the integral is negative.
        assert_eq!(results[0].value, Some(-1.5));
        assert_eq!(results[1].value, Some(0.75));
    }

    #[test]
    fn average_rejects_reversed_windows_without_analysis_normalization() {
        let statement = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "average".to_string(),
            measure_type: MeasureType::Avg {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(1.0),
            },
            analysis: "AC".to_string(),
        };
        let axis = [1.0, 2.0, 3.0];
        let values = [1.0, 2.0, 3.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);

        let results = engine_with(statement).evaluate(&axis, &signals);

        assert_eq!(results[0].value, None);
        assert!(!results[0].passed);
        assert_eq!(results[0].error.as_deref(), Some("Empty range"));
    }

    #[test]
    fn integration_accepts_reversed_windows_only_for_dc() {
        let statement = |name: &str, analysis: &str| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::Integ {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(1.0),
            },
            analysis: analysis.to_string(),
        };
        let axis = [1.0, 2.0];
        let values = [1.0, 2.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        engine.add(statement("ac_integral", "AC"));
        engine.add(statement("dc_integral", "DC"));

        let results = engine.evaluate(&axis, &signals);

        assert_eq!(results[0].value, None);
        assert!(!results[0].passed);
        assert_eq!(results[1].value, Some(-1.5));
        assert!(results[1].passed);
    }

    #[test]
    fn rms_rejects_reversed_windows_without_dc_normalization() {
        let statement = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "rms".to_string(),
            measure_type: MeasureType::Rms {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(1.0),
            },
            analysis: "AC".to_string(),
        };
        let axis = [1.0, 2.0, 3.0];
        let values = [1.0, 2.0, 3.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);

        let results = engine_with(statement).evaluate(&axis, &signals);

        assert_eq!(results[0].value, None);
        assert!(!results[0].passed);
        assert_eq!(results[0].error.as_deref(), Some("Empty range"));
    }

    #[test]
    fn extrema_reject_reversed_windows_without_dc_normalization() {
        let maximum = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "maximum".to_string(),
            measure_type: MeasureType::Max {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(1.0),
                output: ExtremaOutput::Value,
                crossing: None,
                rfc_level: None,
            },
            analysis: "AC".to_string(),
        };
        let peak_to_peak = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "peak_to_peak".to_string(),
            measure_type: MeasureType::PeakToPeak {
                td: None,
                signal: "V(out)".to_string(),
                from: Some(2.0),
                to: Some(1.0),
                crossing: None,
                rfc_level: None,
            },
            analysis: "AC".to_string(),
        };
        let axis = [1.0, 2.0, 3.0];
        let values = [1.0, 3.0, 2.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        engine.add(maximum);
        engine.add(peak_to_peak);

        let results = engine.evaluate(&axis, &signals);

        assert!(results.iter().all(|result| result.value.is_none()));
        assert!(results.iter().all(|result| !result.passed));
    }

    #[test]
    fn extrema_window_ends_between_samples_add_their_interpolated_values() {
        // LTspice 26.1.1 and QSPICE over a two-point sweep of v(1) = 1, 2:
        // MAX FROM=1 TO=1.5 is 1.5 at 1.5, MIN FROM=1.2 TO=2 is 1.2, and PP
        // FROM=1.2 TO=1.6 is 0.4 with no sample inside. ngspice-46 and Xyce
        // 7.10 read the samples only: 1, 2, and an empty window.
        let statement = |name: &str, measure_type| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type,
            analysis: "DC".to_string(),
        };
        let statements = [
            statement(
                "largest",
                MeasureType::Max {
                    td: None,
                    signal: "V(1)".to_string(),
                    from: Some(1.0),
                    to: Some(1.5),
                    output: ExtremaOutput::IndependentAxis,
                    crossing: None,
                    rfc_level: None,
                },
            ),
            statement(
                "smallest",
                MeasureType::Min {
                    td: None,
                    signal: "V(1)".to_string(),
                    from: Some(1.2),
                    to: Some(2.0),
                    output: ExtremaOutput::Value,
                    crossing: None,
                    rfc_level: None,
                },
            ),
            statement(
                "swing",
                MeasureType::PeakToPeak {
                    td: None,
                    signal: "V(1)".to_string(),
                    from: Some(1.2),
                    to: Some(1.6),
                    crossing: None,
                    rfc_level: None,
                },
            ),
            statement(
                "reversed",
                MeasureType::Max {
                    td: None,
                    signal: "V(1)".to_string(),
                    from: Some(1.6),
                    to: Some(1.2),
                    output: ExtremaOutput::Value,
                    crossing: None,
                    rfc_level: None,
                },
            ),
        ];
        let axis = [1.0, 2.0];
        let values = [1.0, 2.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(1)".to_string(), &values);
        let evaluate = |interpolate: bool| {
            let mut engine = MeasureEngine::new();
            for mut statement in statements.iter().cloned() {
                statement.interpolate_extrema_window_ends = interpolate;
                engine.add(statement);
            }
            engine
                .evaluate(&axis, &signals)
                .into_iter()
                .map(|result| result.value.map(|value| (value * 1e12).round() / 1e12))
                .collect::<Vec<_>>()
        };
        assert_eq!(evaluate(true), [Some(1.5), Some(1.2), Some(0.4), None]);
        assert_eq!(evaluate(false), [Some(1.0), Some(2.0), None, None]);
    }

    #[test]
    fn xyce_td_opens_the_window_on_the_first_step_at_or_after_it() {
        // Xyce 7.10 on `V1 1 0 PWL 0 0 1 1 2 0` with `.TRAN 0 2`: MAX V(1)
        // TD=1.5 is 0.3721612 and AVG V(1) TD=1.5 is 0.1860806, both read
        // from its first accepted step after 1.5 (t = 1.6278388) with
        // nothing interpolated at 1.5; MIN V(1) TD=0.5 is 0.
        let statement = |name: &str, measure_type| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type,
            analysis: "TRAN".to_string(),
        };
        let signal = || "V(1)".to_string();
        let statements = [
            statement(
                "mx",
                MeasureType::Max {
                    signal: signal(),
                    from: None,
                    to: None,
                    td: Some(1.5),
                    output: ExtremaOutput::Value,
                    crossing: None,
                    rfc_level: None,
                },
            ),
            statement(
                "av",
                MeasureType::Avg {
                    signal: signal(),
                    from: None,
                    to: None,
                    td: Some(1.5),
                },
            ),
            statement(
                "mn",
                MeasureType::Min {
                    signal: signal(),
                    from: None,
                    to: None,
                    td: Some(0.5),
                    output: ExtremaOutput::Value,
                    crossing: None,
                    rfc_level: None,
                },
            ),
        ];
        let axis = [0.0, 1.0, 1.4, 1.627_838_8, 2.0];
        let values = axis.map(|time: Value| if time <= 1.0 { time } else { 2.0 - time });
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(1)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        for statement in &statements {
            engine.add(statement.clone());
        }
        let values = engine
            .evaluate(&axis, &signals)
            .into_iter()
            .map(|result| result.value.map(|value| (value * 1e7).round() / 1e7))
            .collect::<Vec<_>>();
        assert_eq!(values, [Some(0.3721612), Some(0.1860806), Some(0.0)]);
    }

    #[test]
    fn xyce_on_off_statistics_follow_the_accepted_steps() {
        // Xyce's TranStats feed each accepted step after the first, judged
        // by its own value (N_IO_MeasureTranStats.C:90-115). Over the steps
        // 0..6 of 0 1 1 0 0 1 0 with ON = OFF = 0.5: DUTY is the on time over
        // the window, 3/6 (N_IO_MeasureDuty.C:85-116); ON_TIME and OFF_TIME
        // are 3 over 2 cycles each (N_IO_MeasureOnTime.C, OffTime.C); FREQ is
        // half the 4 transitions over 6 (N_IO_MeasureFrequency.C). FROM=1.5
        // opens the window on the step at 2, so DUTY is 1/4.
        let statement = |name: &str, statistic, from| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::OnOff {
                statistic,
                signal: "V(1)".to_string(),
                from,
                to: None,
                td: None,
                on: 0.5,
                off: 0.5,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "TRAN".to_string(),
        };
        let statements = [
            statement("duty", OnOffStatistic::Duty, None),
            statement("on", OnOffStatistic::OnTime, None),
            statement("off", OnOffStatistic::OffTime, None),
            statement("freq", OnOffStatistic::Frequency, None),
            statement("late", OnOffStatistic::Duty, Some(1.5)),
        ];
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let values = [0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(1)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        for statement in &statements {
            engine.add(statement.clone());
        }
        let values = engine
            .evaluate(&axis, &signals)
            .into_iter()
            .map(|result| result.value)
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                Some(0.5),
                Some(1.5),
                Some(1.5),
                Some(4.0 / 12.0),
                Some(0.25)
            ]
        );
    }

    #[test]
    fn xyce_fourier_measure_reads_the_last_period_of_its_window() {
        // Xyce's FOUR fits a spline through the window's accepted steps and
        // reports the THD of its last period (N_IO_MeasureFourier.C:159-354).
        // A 1 kHz fundamental with a fifth harmonic at a tenth of its
        // amplitude reads 10 %. TO=1.5 ms closes the window half a period
        // early, so the last period still spans one full cycle; FROM=1.8 ms
        // leaves less than a period, and the measure fails.
        let statement = |name: &str, from, to| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::Fourier {
                signal: "V(1)".to_string(),
                at: 1.0e3,
                num_freq: 10,
                grid_size: 200,
                from,
                to,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "TRAN".to_string(),
        };
        let statements = [
            statement("whole", None, None),
            statement("early", None, Some(1.5e-3)),
            statement("short", Some(1.8e-3), None),
        ];
        let axis = (0..=2000).map(|i| 1.0e-6 * i as Value).collect::<Vec<_>>();
        let omega = 2.0 * std::f64::consts::PI * 1.0e3;
        let values = axis
            .iter()
            .map(|t| (omega * t).sin() + 0.1 * (5.0 * omega * t).cos())
            .collect::<Vec<_>>();
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(1)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        for statement in &statements {
            engine.add(statement.clone());
        }
        let values = engine
            .evaluate(&axis, &signals)
            .into_iter()
            .map(|result| result.value.map(|value| (value * 1e4).round() / 1e4))
            .collect::<Vec<_>>();
        assert_eq!(values, [Some(10.0), Some(10.0), None]);
    }

    #[test]
    fn xyce_extrema_read_the_steps_of_their_rise_fall_or_cross() {
        // Over 0 1 2 1 0 1 3 1 0, Xyce's turns give rises at the steps 1
        // and 5 and falls at 3 and 7 (Base::withinRiseFallCrossWindow,
        // N_IO_MeasureBase.C:774-864): RISE=1 reads the steps 1-4, LAST
        // the steps from 5, and FALL=1 the steps 3-6. With RFC_LEVEL=1.5,
        // CROSS=1 reads step 2 alone and RISE=1 the steps 2-5. RISE=3 never
        // opens, so the measure fails.
        use crate::netlist::measure::{EdgeType, EventOccurrence};
        let crossing = |edge, number| Some(EventOccurrence { edge, number });
        let statement = |name: &str, measure_type| MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type,
            analysis: "TRAN".to_string(),
        };
        let max = |crossing, rfc_level| MeasureType::Max {
            signal: "V(1)".to_string(),
            from: None,
            to: None,
            td: None,
            output: ExtremaOutput::Value,
            crossing,
            rfc_level,
        };
        let statements = [
            statement("rise1", max(crossing(EdgeType::Rise, 1), None)),
            statement("last", max(crossing(EdgeType::Rise, -1), None)),
            statement(
                "pp_fall1",
                MeasureType::PeakToPeak {
                    signal: "V(1)".to_string(),
                    from: None,
                    to: None,
                    td: None,
                    crossing: crossing(EdgeType::Fall, 1),
                    rfc_level: None,
                },
            ),
            statement("cross1", max(crossing(EdgeType::Cross, 1), Some(1.5))),
            statement(
                "min_rise1",
                MeasureType::Min {
                    signal: "V(1)".to_string(),
                    from: None,
                    to: None,
                    td: None,
                    output: ExtremaOutput::Value,
                    crossing: crossing(EdgeType::Rise, 1),
                    rfc_level: Some(1.5),
                },
            ),
            statement("rise3", max(crossing(EdgeType::Rise, 3), None)),
        ];
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let values = [0.0, 1.0, 2.0, 1.0, 0.0, 1.0, 3.0, 1.0, 0.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(1)".to_string(), &values);
        let mut engine = MeasureEngine::new();
        for statement in &statements {
            engine.add(statement.clone());
        }
        let results = engine.evaluate(&axis, &signals);
        let values = results
            .iter()
            .map(|result| result.value)
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [Some(2.0), Some(3.0), Some(3.0), Some(2.0), Some(0.0), None]
        );
        // As Xyce does, the failure says what the signal did instead: the
        // two falls to 0 cross it.
        assert_eq!(
            results[5].error.as_deref(),
            Some("no RISE=3 in the window, which has 2 rises, 2 falls and 2 crossings")
        );
    }

    #[test]
    fn extrema_independent_axis_output_keeps_first_tie() {
        let statement = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "peak_frequency".to_string(),
            measure_type: MeasureType::Max {
                td: None,
                signal: "V(out)".to_string(),
                from: None,
                to: None,
                output: ExtremaOutput::IndependentAxis,
                crossing: None,
                rfc_level: None,
            },
            analysis: "AC".to_string(),
        };
        let axis = [10.0, 20.0, 30.0];
        let values = [2.0, 5.0, 5.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &values);

        let results = engine_with(statement).evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(20.0));
        assert_eq!(results[0].event_axis, Some(20.0));
    }

    fn max_statement(signal: &str) -> MeasureStatement {
        MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "peak".to_string(),
            measure_type: MeasureType::Max {
                td: None,
                signal: signal.to_string(),
                from: None,
                to: None,
                output: ExtremaOutput::Value,
                crossing: None,
                rfc_level: None,
            },
            analysis: "TRAN".to_string(),
        }
    }

    /// MAX of `signal` over `axis`, with `data` stored under `V(out)`.
    fn max_of_v_out(signal: &str, axis: &[Value], data: &[Value]) -> MeasureResult {
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), data);
        engine_with(max_statement(signal))
            .evaluate(axis, &signals)
            .remove(0)
    }

    /// The measurement failed without a value, with an error containing `needle`.
    fn assert_failed_with(result: &MeasureResult, needle: &str) {
        assert_eq!(result.value, None);
        let error = result.error.as_deref().unwrap_or("");
        assert!(error.contains(needle), "{error}");
    }

    #[test]
    fn lookup_is_case_insensitive() {
        let result = max_of_v_out("v(OUT)", &[0.0, 1.0, 2.0], &[0.0, 3.0, 1.0]);
        assert_eq!(result.value, Some(3.0));
        assert_eq!(result.event_axis, Some(1.0));
    }

    #[test]
    fn exact_key_wins_over_case_fold() {
        let time = [0.0, 1.0];
        let exact = [0.0, 7.0];
        let folded = [0.0, 9.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &exact);
        signals.insert("V(OUT)".to_string(), &folded);

        let results = engine_with(max_statement("V(out)")).evaluate(&time, &signals);
        assert_eq!(results[0].value, Some(7.0));
    }

    #[test]
    fn missing_signal_reports_failure() {
        let result = max_of_v_out("V(nope)", &[0.0, 1.0], &[0.0, 1.0]);
        assert_failed_with(&result, "nope");
    }

    #[test]
    fn empty_axis_reports_failed_measurement_without_panicking() {
        assert_failed_with(&max_of_v_out("V(out)", &[], &[]), "axis is empty");
    }

    #[test]
    fn mismatched_signal_length_reports_failed_measurement_without_panicking() {
        let result = max_of_v_out("V(out)", &[0.0, 1.0, 2.0], &[0.0, 1.0]);
        assert_failed_with(&result, "measurement axis has 3");
    }

    #[test]
    fn non_finite_axis_reports_failed_measurement_without_passing_specs() {
        let result = max_of_v_out("V(out)", &[0.0, f64::NAN, 2.0], &[0.0, 1.0, 2.0]);
        assert!(!result.passed);
        assert_failed_with(&result, "axis contains non-finite");
    }

    #[test]
    fn nan_in_an_unreferenced_sample_does_not_fail_other_measurement_state() {
        let result = max_of_v_out("V(out)", &[0.0, 1.0, 2.0], &[0.0, f64::NAN, 2.0]);
        assert!(result.passed);
        assert_eq!(result.value, Some(2.0));
        assert_eq!(result.error, None);
    }

    #[test]
    fn infinite_extended_real_measurement_result_is_valid() {
        let time = [0.0, 1.0, 2.0];
        let data = [Value::NEG_INFINITY; 3];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("VDB(0)".to_string(), &data);

        let result = engine_with(max_statement("VDB(0)"))
            .evaluate(&time, &signals)
            .remove(0);

        assert!(result.passed, "{result:?}");
        assert_eq!(result.value, Some(Value::NEG_INFINITY));
        assert_eq!(result.event_axis, Some(0.0));
    }

    #[test]
    fn param_measure_preserves_ngspice_complex_rejection_and_xyce_real_projection() {
        let statement = MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "bad_param".to_string(),
            measure_type: MeasureType::Param {
                expression: MeasureExpression::expression("sqrt(-1)"),
            },
            analysis: "TRAN".to_string(),
        };
        let time = [0.0, 1.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &[0.0, 1.0]);

        let engine = engine_with(statement);
        let ngspice = engine.evaluate(&time, &signals);
        assert!(!ngspice[0].passed, "{:?}", ngspice[0]);
        assert_eq!(ngspice[0].value, None);
        assert!(
            ngspice[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("complex value"))
        );

        let mut params = crate::netlist::ParamContext::new();
        params.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        let xyce = engine
            .evaluate_with_segment_starts_and_context(
                MeasureData {
                    axis: &time,
                    signals: &signals,
                    segment_starts: &[],
                },
                (&params).into(),
                &crate::abort_signal::NoAbort,
            )
            .unwrap();
        assert!(xyce[0].passed, "{:?}", xyce[0]);
        assert_eq!(xyce[0].value, Some(0.0));
        assert_eq!(xyce[0].error, None);
    }

    #[test]
    fn generic_param_measure_distinguishes_authored_and_raw_extended_real_results() {
        let mut engine = MeasureEngine::new();
        engine.add(max_statement("VDB(0)"));
        engine.add(MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "derived".to_string(),
            measure_type: MeasureType::Param {
                expression: MeasureExpression::expression("peak"),
            },
            analysis: "TRAN".to_string(),
        });
        engine.add(MeasureStatement {
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "raw_derived".to_string(),
            measure_type: MeasureType::Param {
                expression: MeasureExpression::raw_reference("peak"),
            },
            analysis: "TRAN".to_string(),
        });
        let axis = [0.0, 1.0];
        let ground_db = [Value::NEG_INFINITY; 2];
        let signals = HashMap::from([("VDB(0)".to_string(), ground_db.as_slice())]);
        let mut params = crate::netlist::ParamContext::new();
        params.set_expression_dialect(crate::config::ExpressionDialect::Xyce);

        let results = engine
            .evaluate_with_segment_starts_and_context(
                MeasureData {
                    axis: &axis,
                    signals: &signals,
                    segment_starts: &[],
                },
                (&params).into(),
                &crate::abort_signal::NoAbort,
            )
            .unwrap();

        assert_eq!(results[0].value, Some(Value::NEG_INFINITY));
        assert_eq!(results[1].value, Some(-1.0e50));
        assert_eq!(results[2].value, Some(Value::NEG_INFINITY));
        assert!(results.iter().all(|result| result.passed), "{results:?}");
    }

    fn derivative_statement(
        name: &str,
        signal: &str,
        at: Option<Value>,
        when: Option<WhenCondition>,
        from: Option<Value>,
        to: Option<Value>,
    ) -> MeasureStatement {
        MeasureStatement {
            name: name.to_string(),
            measure_type: MeasureType::Derivative {
                signal: signal.to_string(),
                at,
                when,
                from,
                to,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        }
    }

    #[test]
    fn derivative_at_uses_first_traversed_secant_and_honors_windows() {
        let ascending_axis = [1.0, 2.0, 3.0, 4.0, 5.0];
        let squares = [1.0, 4.0, 9.0, 16.0, 25.0];
        let mut ascending_signals = HashMap::new();
        ascending_signals.insert("Y".to_string(), squares.as_slice());
        let mut ascending = MeasureEngine::new();
        ascending.add(derivative_statement(
            "start",
            "Y",
            Some(1.0),
            None,
            None,
            None,
        ));
        ascending.add(derivative_statement(
            "interior",
            "Y",
            Some(2.5),
            None,
            None,
            None,
        ));
        ascending.add(derivative_statement(
            "windowed_start",
            "Y",
            Some(1.0),
            None,
            Some(1.0),
            Some(1.0),
        ));
        ascending.add(derivative_statement(
            "outside",
            "Y",
            Some(2.0),
            None,
            None,
            Some(1.0),
        ));

        let results = ascending.evaluate(&ascending_axis, &ascending_signals);
        assert_eq!(results[0].value, Some(3.0));
        assert_eq!(results[1].value, Some(5.0));
        assert_eq!(results[2].value, Some(3.0));
        assert_eq!(results[0].event_axis, Some(1.0));
        assert_eq!(results[1].event_axis, Some(2.5));
        assert_eq!(results[2].event_axis, Some(1.0));
        assert!(!results[3].passed);

        let descending_axis = [5.0, 4.0, 3.0, 2.0, 1.0];
        let half_squares = [12.5, 8.0, 4.5, 2.0, 0.5];
        let mut descending_signals = HashMap::new();
        descending_signals.insert("Y".to_string(), half_squares.as_slice());
        let mut descending = MeasureEngine::new();
        descending.add(derivative_statement(
            "interior",
            "Y",
            Some(2.5),
            None,
            None,
            None,
        ));
        descending.add(derivative_statement(
            "stop",
            "Y",
            Some(1.0),
            None,
            None,
            None,
        ));

        let results = descending.evaluate(&descending_axis, &descending_signals);
        assert_eq!(results[0].value, Some(2.5));
        assert_eq!(results[1].value, Some(1.5));
        assert_eq!(results[0].event_axis, Some(2.5));
        assert_eq!(results[1].event_axis, Some(1.0));
    }

    #[test]
    fn derivative_when_retains_found_event_with_nan_secant() {
        let axis = [0.0, 1.0];
        let source = [Value::INFINITY, Value::INFINITY];
        let condition = [-1.0, 1.0];
        let signals = HashMap::from([
            ("Y".to_string(), source.as_slice()),
            ("COND".to_string(), condition.as_slice()),
        ]);
        let statement = derivative_statement(
            "undefined_slope",
            "Y",
            None,
            Some(WhenCondition {
                left: "COND".to_string(),
                right: MeasureOperand::Constant(0.0),
                occurrence: EventOccurrence {
                    edge: EdgeType::Cross,
                    number: 1,
                },
            }),
            None,
            None,
        );

        let result = engine_with(statement).evaluate(&axis, &signals).remove(0);
        assert!(result.passed, "{result:?}");
        assert!(result.value.is_some_and(Value::is_nan));
        assert_eq!(result.event_axis, Some(0.5));
    }

    #[test]
    fn derivative_when_intersects_moving_operands_and_filters_each_crossing() {
        let axis = [1.0, 2.0, 3.0, 4.0, 5.0];
        let squares = [1.0, 4.0, 9.0, 16.0, 25.0];
        let four_x = [4.0, 8.0, 12.0, 16.0, 20.0];
        let double_crossing = [4.2, 1.1, 0.0, 0.9, 3.8];
        // Xyce tests exact dependent-variable equality before testing whether
        // the current row is inside MINVAL. A changed row this close to the
        // target is therefore a real endpoint event, even at roundoff scale.
        let constant = [1.0, 1.0 + 1.0e-14, 1.0 - 1.0e-14, 1.0, 1.0 + 5.0e-15];
        let mut signals = HashMap::new();
        signals.insert("Y".to_string(), squares.as_slice());
        signals.insert("TARGET".to_string(), four_x.as_slice());
        signals.insert("DOUBLE".to_string(), double_crossing.as_slice());
        signals.insert("CONSTANT".to_string(), constant.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(derivative_statement(
            "moving",
            "Y",
            None,
            Some(WhenCondition {
                left: "Y".to_string(),
                right: MeasureOperand::Waveform("TARGET".to_string()),
                occurrence: EventOccurrence::default(),
            }),
            None,
            None,
        ));
        engine.add(derivative_statement(
            "second_crossing",
            "DOUBLE",
            None,
            Some(WhenCondition {
                left: "DOUBLE".to_string(),
                right: MeasureOperand::Constant(0.5),
                occurrence: EventOccurrence::default(),
            }),
            Some(2.75),
            None,
        ));
        engine.add(derivative_statement(
            "constant_left_fails",
            "Y",
            None,
            Some(WhenCondition {
                left: "CONSTANT".to_string(),
                right: MeasureOperand::Constant(1.0),
                occurrence: EventOccurrence::default(),
            }),
            None,
            None,
        ));

        let results = engine.evaluate(&axis, &signals);
        assert_eq!(results[0].value, Some(7.0));
        assert_eq!(results[1].value, Some(0.9));
        assert_eq!(results[0].event_axis, Some(4.0));
        assert_eq!(results[1].event_axis, Some(3.5555555555555554));
        assert_eq!(results[2].value, Some(3.0));
        assert_eq!(results[2].event_axis, Some(1.0));
    }

    #[test]
    fn when_returns_interpolated_axis_and_honors_inclusive_windows() {
        let axis = [5.0, 4.0, 3.0, 2.0, 1.0];
        let condition = [5.0, 4.0, 3.0, 2.0, 1.0];
        let mut signals = HashMap::new();
        signals.insert("CONDITION".to_string(), condition.as_slice());
        let statement = |name: &str, from: Option<Value>, to: Option<Value>| MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::When {
                condition: WhenCondition {
                    left: "CONDITION".to_string(),
                    right: MeasureOperand::Constant(2.5),
                    occurrence: EventOccurrence::default(),
                },
                from,
                to,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        };
        let mut engine = MeasureEngine::new();
        engine.add(statement("unbounded", None, None));
        engine.add(statement("singleton_window", Some(2.5), Some(2.5)));
        engine.add(statement("excluded", Some(5.0), Some(3.0)));

        let results = engine.evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(2.5));
        assert_eq!(results[1].value, Some(2.5));
        assert!(!results[2].passed);
    }

    #[test]
    fn find_and_when_do_not_interpolate_across_dc_cycle_restarts() {
        let axis = [5.0, 4.0, 3.0, 2.0, 1.0, 5.0, 4.0, 3.0, 2.0, 1.0];
        // The first cycle stays below four. Crossing the flattened 1 -> 5
        // restart would be synthetic; the physical crossing is 4.0625 ->
        // 3.4375 in the second cycle, at an axis value of 3.9.
        let condition = [
            3.75, 3.125, 2.5, 1.875, 1.25, 4.6875, 4.0625, 3.4375, 2.8125, 2.1875,
        ];
        let found = [1.0, 2.0, 3.0, 4.0, 5.0, 3.0, 4.0, 5.0, 6.0, 7.0];
        let mut signals = HashMap::new();
        signals.insert("CONDITION".to_string(), condition.as_slice());
        signals.insert("FOUND".to_string(), found.as_slice());
        let when = WhenCondition {
            left: "CONDITION".to_string(),
            right: MeasureOperand::Constant(4.0),
            occurrence: EventOccurrence::default(),
        };
        let mut engine = MeasureEngine::new();
        engine.add(MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "event_axis".to_string(),
            measure_type: MeasureType::When {
                condition: when.clone(),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        });
        engine.add(MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "found_value".to_string(),
            measure_type: MeasureType::Find {
                signal: "FOUND".to_string(),
                at: None,
                when: Some(when),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        });

        let results = engine.evaluate_with_segment_starts(MeasureData {
            axis: &axis,
            signals: &signals,
            segment_starts: &[5],
        });

        assert_eq!(results[0].value, Some(3.9));
        assert_eq!(results[1].value, Some(4.1));
    }

    #[test]
    fn conditional_occurrences_select_rise_fall_and_windowed_cross_counts() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let statement =
            |name: &str, edge: EdgeType, number: isize, from: Option<Value>| -> MeasureStatement {
                MeasureStatement {
                    default_value: None,
                    fail_value: None,
                    print_policy: MeasurePrintPolicy::All,
                    interpolate_extrema_window_ends: false,
                    name: name.to_string(),
                    measure_type: MeasureType::When {
                        condition: WhenCondition {
                            left: "ALT".to_string(),
                            right: MeasureOperand::Constant(0.0),
                            occurrence: EventOccurrence { edge, number },
                        },
                        from,
                        to: None,
                        td: None,
                        minval: XYCE_DEFAULT_MEASURE_MINVAL,
                    },
                    analysis: "DC".to_string(),
                    goal: None,
                    tolerance: None,
                }
            };
        let mut engine = MeasureEngine::new();
        engine.add(statement("fourth_cross", EdgeType::Cross, 4, None));
        engine.add(statement("second_rise", EdgeType::Rise, 2, None));
        engine.add(statement("third_fall", EdgeType::Fall, 3, None));
        engine.add(statement(
            "second_windowed_cross",
            EdgeType::Cross,
            2,
            Some(2.0),
        ));

        let results = engine.evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(3.5));
        assert_eq!(results[1].value, Some(2.5));
        assert_eq!(results[2].value, Some(5.5));
        assert_eq!(results[3].value, Some(3.5));
    }

    #[test]
    fn transient_td_gates_interpolated_events_before_occurrence_counting() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let statement =
            |name: &str, analysis: &str, from: Option<Value>, td: Option<Value>, minval: Value| {
                MeasureStatement {
                    default_value: None,
                    fail_value: None,
                    print_policy: MeasurePrintPolicy::All,
                    interpolate_extrema_window_ends: false,
                    name: name.to_string(),
                    measure_type: MeasureType::When {
                        condition: WhenCondition {
                            left: "ALT".to_string(),
                            right: MeasureOperand::Constant(0.0),
                            occurrence: EventOccurrence::default(),
                        },
                        from,
                        to: None,
                        td,
                        minval,
                    },
                    analysis: analysis.to_string(),
                    goal: None,
                    tolerance: None,
                }
            };
        let mut engine = MeasureEngine::new();
        engine.add(statement(
            "td",
            "TRAN",
            None,
            Some(2.0),
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        engine.add(statement(
            "from_and_td",
            "TRAN",
            Some(4.0),
            Some(2.0),
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        engine.add(statement(
            "default_boundary",
            "TRAN",
            None,
            Some(0.55),
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        engine.add(statement("custom_boundary", "TRAN", None, Some(0.55), 0.1));
        engine.add(statement(
            "negative_td",
            "TRAN",
            None,
            Some(-1.0),
            XYCE_DEFAULT_MEASURE_MINVAL,
        ));
        for analysis in ["AC", "DC", "NOISE"] {
            engine.add(statement(
                &format!("ignored_{analysis}"),
                analysis,
                None,
                Some(10.0),
                XYCE_DEFAULT_MEASURE_MINVAL,
            ));
        }

        let results = engine.evaluate(&axis, &signals);
        assert_eq!(results[0].value, Some(2.5));
        assert_eq!(results[1].value, Some(4.5));
        assert_eq!(results[2].value, Some(1.5));
        assert_eq!(results[3].value, Some(0.5));
        assert_eq!(results[4].value, Some(0.5));
        assert!(results[5..].iter().all(|result| result.value == Some(0.5)));
    }

    #[test]
    fn minval_endpoint_equality_uses_xyce_linear_intersection() {
        let nearly_equal = [-1.0, -1.0e-14];
        let events = measurement_condition_crossings(
            &nearly_equal,
            ResolvedMeasureOperand::Constant(0.0),
            nearly_equal.len(),
            &[],
            EdgeType::Cross,
            XYCE_DEFAULT_MEASURE_MINVAL,
        );
        assert_eq!(events.len(), 1);
        assert!(events[0].1 > 1.0);
        assert!((events[0].1 - 1.00000000000001).abs() < 1.0e-15);
    }

    #[test]
    fn minval_endpoint_equality_is_not_recounted_on_band_exit() {
        let enters_then_leaves = [1.0, 1.0e-14, -1.0];
        let events = measurement_condition_crossings(
            &enters_then_leaves,
            ResolvedMeasureOperand::Constant(0.0),
            enters_then_leaves.len(),
            &[],
            EdgeType::Cross,
            XYCE_DEFAULT_MEASURE_MINVAL,
        );
        assert_eq!(events.len(), 1);
        assert!(events[0].1 > 1.0);
    }

    #[test]
    fn custom_minval_controls_endpoint_equality_band() {
        let nearly_equal = [-1.0, -1.0e-14];
        assert!(
            measurement_condition_crossings(
                &nearly_equal,
                ResolvedMeasureOperand::Constant(0.0),
                nearly_equal.len(),
                &[],
                EdgeType::Cross,
                1.0e-16,
            )
            .is_empty()
        );
        let events = measurement_condition_crossings(
            &nearly_equal,
            ResolvedMeasureOperand::Constant(0.0),
            nearly_equal.len(),
            &[],
            EdgeType::Cross,
            1.0e-13,
        );
        assert_eq!(events.len(), 1);
        assert!(events[0].1 > 1.0);
    }

    #[test]
    fn sub_picounit_noise_motion_remains_eligible_for_crossing_detection() {
        let falling_psd = [2.0e-14, 1.2e-14, 8.0e-15];
        let events = measurement_condition_crossings(
            &falling_psd,
            ResolvedMeasureOperand::Constant(1.0e-14),
            falling_psd.len(),
            &[],
            EdgeType::Fall,
            1.0e-16,
        );
        assert_eq!(events, vec![(1, 0.5)]);

        let flat_psd = [1.2e-14, 1.2e-14];
        assert!(
            measurement_condition_crossings(
                &flat_psd,
                ResolvedMeasureOperand::Constant(1.0e-14),
                flat_psd.len(),
                &[],
                EdgeType::Cross,
                1.0e-16,
            )
            .is_empty()
        );
    }

    #[test]
    fn two_signal_when_edges_follow_the_difference() {
        fn crossings(left: &[Value], right: &[Value], edge: EdgeType) -> Vec<(usize, Value)> {
            measurement_condition_crossings(
                left,
                ResolvedMeasureOperand::Waveform(right),
                left.len(),
                &[],
                edge,
                XYCE_DEFAULT_MEASURE_MINVAL,
            )
        }
        // The left operand rises throughout while left - right falls
        // through zero at 0.5 and 2.5 and rises through it at 1.5 and 3.5.
        // ngspice-46 and LTspice give FALL=1 0.5 and RISE=1 1.5; Xyce,
        // counting the left operand's slope, gives RISE=1 0.5 and no fall.
        let left = [0.0, 1.0, 2.0, 3.0, 4.0];
        let right = [-1.0, 2.0, 1.0, 4.0, 3.0];
        assert_eq!(
            crossings(&left, &right, EdgeType::Rise),
            vec![(1, 0.5), (3, 0.5)]
        );
        assert_eq!(
            crossings(&left, &right, EdgeType::Fall),
            vec![(0, 0.5), (2, 0.5)]
        );

        // A right operand that crosses a constant left one is an event.
        let level = [1.0, 1.0, 1.0];
        let sweep = [0.0, 2.0, 0.0];
        assert_eq!(
            crossings(&level, &sweep, EdgeType::Cross),
            vec![(0, 0.5), (1, 0.5)]
        );
        assert_eq!(crossings(&level, &sweep, EdgeType::Rise), vec![(1, 0.5)]);
        assert_eq!(crossings(&level, &sweep, EdgeType::Fall), vec![(0, 0.5)]);
    }

    #[test]
    fn two_signal_trigger_edges_follow_the_difference() {
        // LTspice gives 1 for TRIG v(a)=v(b) RISE=1 TARG v(a)=v(b) FALL=2 on
        // these waveforms: from the rise at 1.5 to the second fall at 2.5.
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0];
        let left = [0.0, 1.0, 2.0, 3.0, 4.0];
        let right = [-1.0, 2.0, 1.0, 4.0, 3.0];
        let events = |edge, number| {
            let mut tracker =
                DelayConditionTracker::new(edge, number, true, XYCE_DEFAULT_MEASURE_MINVAL);
            axis.iter()
                .zip(left.iter().zip(&right))
                .filter_map(|(&time, (&value, &target))| {
                    tracker.update_with_td(time, value, target, None)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(events(EdgeType::Rise, 1), vec![1.5]);
        assert_eq!(events(EdgeType::Fall, 2), vec![2.5]);
        // A constant left operand still triggers on a moving right one.
        let mut tracker =
            DelayConditionTracker::new(EdgeType::Cross, 1, true, XYCE_DEFAULT_MEASURE_MINVAL);
        let level = [(0.0, 1.0, 0.0), (1.0, 1.0, 2.0)];
        let found = level
            .iter()
            .filter_map(|&(time, value, target)| tracker.update_with_td(time, value, target, None))
            .collect::<Vec<_>>();
        assert_eq!(found, vec![0.5]);
    }

    #[test]
    fn delay_events_support_at_td_inheritance_and_last_occurrences() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let condition = |number| WhenCondition {
            left: "ALT".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence {
                edge: EdgeType::Cross,
                number,
            },
        };
        let mut engine = MeasureEngine::new();
        engine.add(MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "inherited_td".to_string(),
            measure_type: MeasureType::Delay {
                from: None,
                to: None,
                trig: TrigSpec {
                    event: TriggerEvent::At(4.0),
                    td: Some(5.0),
                    frac_max: None,
                    occurrence_explicit: false,
                },
                targ: TrigSpec {
                    event: TriggerEvent::When(condition(1)),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: true,
                },
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        });
        engine.add(MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "last_is_signed".to_string(),
            measure_type: MeasureType::Delay {
                from: None,
                to: None,
                trig: TrigSpec {
                    event: TriggerEvent::When(condition(-1)),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: true,
                },
                targ: TrigSpec {
                    event: TriggerEvent::At(1.0),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: false,
                },
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        });
        engine.add(MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: "second_from_last".to_string(),
            measure_type: MeasureType::Delay {
                from: None,
                to: None,
                trig: TrigSpec {
                    event: TriggerEvent::When(condition(-2)),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: true,
                },
                targ: TrigSpec {
                    event: TriggerEvent::At(1.0),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: false,
                },
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "DC".to_string(),
            goal: None,
            tolerance: None,
        });

        let results = engine.evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(1.5));
        assert_eq!(results[1].value, Some(-4.5));
        assert_eq!(results[2].value, Some(-3.5));
    }

    #[test]
    fn legacy_frac_max_recomputes_dynamic_levels_and_absolute_rfc_windows() {
        let make_clause = |signal: &str, frac_max, edge, number, explicit| TrigSpec {
            event: TriggerEvent::When(WhenCondition {
                left: signal.to_string(),
                // FRAC_MAX owns the dynamic target; the parsed placeholder is
                // intentionally not used by the legacy evaluator.
                right: MeasureOperand::Constant(0.0),
                occurrence: EventOccurrence { edge, number },
            }),
            td: None,
            frac_max: Some(frac_max),
            occurrence_explicit: explicit,
        };
        let statement = |name: &str, trig: TrigSpec, targ: TrigSpec| MeasureStatement {
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type: MeasureType::Delay {
                trig,
                targ,
                from: None,
                to: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
        };

        let axis = [0.0, 1.0, 2.0, 3.0, 4.0];
        let pulse = [0.0, 1.0, 2.0, 1.0, 0.0];
        let mut signals = HashMap::new();
        signals.insert("PULSE".to_string(), pulse.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(statement(
            "dynamic",
            make_clause("PULSE", 0.5, EdgeType::Cross, 1, false),
            make_clause("PULSE", 0.75, EdgeType::Cross, 1, false),
        ));
        // The early 1 V maximum initially produces 0.5/1.0 crossings. Once
        // the 2 V maximum arrives, Xyce revises both retained-history results
        // to 1.0 and 1.5 respectively.
        assert_eq!(engine.evaluate(&axis, &signals)[0].value, Some(0.5));

        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
        let alternating_lobes = [0.0, 1.0, 2.0, 1.0, 0.0, 1.0, 2.0, 1.0, 0.0, 1.0];
        let mut signals = HashMap::new();
        signals.insert("LOBES".to_string(), alternating_lobes.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(statement(
            "absolute_windows",
            make_clause("LOBES", 0.5, EdgeType::Rise, 2, true),
            make_clause("LOBES", 0.5, EdgeType::Fall, 2, true),
        ));
        assert_eq!(engine.evaluate(&axis, &signals)[0].value, Some(1.5));
    }

    #[test]
    fn trigger_target_at_requires_xyce_directional_accepted_point_reach() {
        assert!(delay_at_is_reached(
            &[0.0, 1.0, 2.0],
            1.0,
            &[],
            XYCE_DEFAULT_MEASURE_MINVAL
        ));
        assert!(!delay_at_is_reached(
            &[0.0, 1.0, 2.0],
            2.0,
            &[],
            XYCE_DEFAULT_MEASURE_MINVAL
        ));
        assert!(delay_at_is_reached(
            &[2.0, 1.0, 0.0],
            0.0,
            &[],
            XYCE_DEFAULT_MEASURE_MINVAL
        ));
        assert!(!delay_at_is_reached(
            &[0.0, 1.0, 2.0],
            3.0,
            &[],
            XYCE_DEFAULT_MEASURE_MINVAL
        ));
    }

    #[test]
    fn invalid_segment_boundaries_fail_all_measurements_without_panicking() {
        let axis = [0.0, 1.0, 2.0];
        let values = [0.0, 1.0, 2.0];
        let mut signals = HashMap::new();
        signals.insert("V(out)".to_string(), values.as_slice());

        for invalid in [&[0][..], &[3][..], &[2, 1][..], &[1, 1][..]] {
            let results =
                engine_with(max_statement("V(out)")).evaluate_with_segment_starts(MeasureData {
                    axis: &axis,
                    signals: &signals,
                    segment_starts: invalid,
                });
            assert_eq!(results[0].value, None);
            assert!(!results[0].passed);
            assert!(
                results[0]
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("segment starts"))
            );
        }
    }

    #[test]
    fn err_distinguishes_inactive_windows_from_computed_ieee_results() {
        let statement = |name: &str,
                         comparison: &str,
                         from: Option<Value>,
                         to: Option<Value>,
                         minval: Value,
                         ymin: Value,
                         ymax: Value| MeasureStatement {
            name: name.to_string(),
            measure_type: MeasureType::ErrorFunction {
                measured: "M".to_string(),
                comparison: comparison.to_string(),
                norm: ErrorFunctionNorm::RootMeanSquare,
                from,
                to,
                minval,
                ymin,
                ymax,
                weight: None,
            },
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        };
        let mut engine = MeasureEngine::new();
        engine.add(statement("filtered", "ZERO", None, None, 0.0, 1.0, 2.0));
        engine.add(statement(
            "inactive",
            "ZERO",
            Some(3.0),
            Some(4.0),
            0.0,
            0.0,
            1.0,
        ));
        engine.add(statement(
            "zero_over_zero",
            "ZERO",
            None,
            None,
            0.0,
            0.0,
            1.0,
        ));
        engine.add(statement(
            "nonzero_over_zero",
            "ONE",
            None,
            None,
            0.0,
            0.0,
            1.0,
        ));
        let axis = [0.0, 1.0];
        let measured = [0.0, 0.0];
        let zero = [0.0, 0.0];
        let one = [1.0, 1.0];
        let signals = HashMap::from([
            ("M".to_string(), measured.as_slice()),
            ("ZERO".to_string(), zero.as_slice()),
            ("ONE".to_string(), one.as_slice()),
        ]);

        let results = engine.evaluate(&axis, &signals);
        assert!(results[0].passed && results[0].value.is_some_and(Value::is_nan));
        assert!(!results[1].passed && results[1].value.is_none());
        assert!(results[2].passed && results[2].value.is_some_and(Value::is_nan));
        assert_eq!(results[3].value, Some(Value::INFINITY));
        assert!(results[3].passed, "{:?}", results[3]);
    }

    #[test]
    fn non_finite_goal_contract_fails_measurement() {
        let mut statement = max_statement("V(out)");
        statement.goal = Some(f64::NAN);
        let time = [0.0, 1.0];
        let data = [0.0, 1.0];
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        signals.insert("V(out)".to_string(), &data);

        let results = engine_with(statement).evaluate(&time, &signals);

        assert!(!results[0].passed);
        assert_eq!(results[0].value, Some(1.0));
        assert!(results[0].error.as_deref().unwrap_or("").contains("GOAL"));
    }

    #[test]
    fn computed_nan_is_success_without_goal_and_retained_on_goal_failure() {
        let mut statement = max_statement("V(out)");
        let no_goal = MeasureResult::success("nan", Value::NAN).with_event_axis(Value::NAN);
        assert!(no_goal.passed);
        assert!(no_goal.value.is_some_and(Value::is_nan));
        assert!(no_goal.event_axis.is_some_and(Value::is_nan));
        assert_eq!(no_goal.error, None);

        statement.goal = Some(0.0);
        let with_goal = MeasureResult::success("nan", Value::NAN).check_contract(&statement);
        assert!(!with_goal.passed);
        assert!(with_goal.value.is_some_and(Value::is_nan));
        assert_eq!(with_goal.expected, Some(0.0));
        assert!(
            with_goal
                .error
                .as_deref()
                .is_some_and(|error| error.contains("NaN"))
        );
    }

    #[test]
    fn failvalue_uses_exact_inclusive_absolute_value_semantics() {
        let cases = [
            (1.999, 2.0, false),
            (2.0, 2.0, true),
            (-2.0, 2.0, true),
            (0.0, 0.0, true),
            (0.0, -1.0, true),
            (Value::INFINITY, 1.0, true),
            (Value::NAN, 1.0, false),
        ];

        for (value, limit, exceeded) in cases {
            let mut statement = max_statement("V(out)");
            statement.fail_value = Some(limit);
            let result = MeasureResult::success("value", value).check_contract(&statement);

            assert_eq!(result.raw_value.map(Value::to_bits), Some(value.to_bits()));
            assert_eq!(result.failure_limit, Some(limit));
            assert_eq!(result.failure_limit_exceeded, exceeded);
            assert_eq!(
                result.passed,
                value.is_finite() && !exceeded,
                "value={value:?}, limit={limit:?}"
            );
            if !value.is_finite() {
                assert!(
                    result
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("non-finite"))
                );
            } else if exceeded {
                assert_eq!(result.value, Some(value));
                assert!(
                    result
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("FAILVALUE"))
                );
            }
        }
    }

    #[test]
    fn early_scalar_failure_retains_authored_contract_metadata() {
        let mut statement = max_statement("V(out)");
        statement.goal = Some(3.0);
        statement.tolerance = Some(0.25);
        statement.fail_value = Some(5.0);
        let signals = HashMap::new();

        let results = engine_with(statement).evaluate(&[], &signals);

        assert_eq!(results.len(), 1);
        let result = &results[0];
        assert!(!result.passed);
        assert_eq!(result.value, None);
        assert_eq!(result.raw_value, None);
        assert_eq!(result.expected, Some(3.0));
        assert_eq!(result.tolerance, Some(0.25));
        assert_eq!(result.failure_limit, Some(5.0));
        assert!(!result.failure_limit_exceeded);
        assert_eq!(result.error.as_deref(), Some("measurement axis is empty"));
    }

    #[test]
    fn projected_extrema_publish_axis_but_verify_and_feed_param_from_raw_value() {
        let mut peak = max_statement("V(out)");
        peak.name = "peak".to_string();
        peak.measure_type = MeasureType::Max {
            td: None,
            signal: "V(out)".to_string(),
            from: None,
            to: None,
            output: ExtremaOutput::IndependentAxis,
            crossing: None,
            rfc_level: None,
        };
        peak.fail_value = Some(4.0);
        let dependent = MeasureStatement {
            name: "dependent".to_string(),
            measure_type: MeasureType::Param {
                expression: MeasureExpression::expression("peak"),
            },
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        };
        let axis = [10.0, 20.0, 30.0];
        let values = [2.0, 5.0, 3.0];
        let signals = HashMap::from([("V(out)".to_string(), values.as_slice())]);
        let mut engine = MeasureEngine::new();
        engine.add(peak);
        engine.add(dependent);

        let results = engine.evaluate(&axis, &signals);

        assert_eq!(results[0].value, Some(20.0));
        assert_eq!(results[0].raw_value, Some(5.0));
        assert_eq!(results[0].event_axis, Some(20.0));
        assert!(results[0].failure_limit_exceeded);
        assert!(!results[0].passed);
        assert_eq!(results[1].value, Some(5.0));
        assert_eq!(results[1].raw_value, Some(5.0));
        assert!(results[1].passed);
    }

    #[test]
    fn failvalue_verdict_does_not_overwrite_an_earlier_goal_failure() {
        let mut statement = max_statement("V(out)");
        statement.goal = Some(0.0);
        statement.tolerance = Some(0.1);
        statement.fail_value = Some(1.0);

        let result = MeasureResult::success("value", 2.0).check_contract(&statement);

        assert!(!result.passed);
        assert!(result.failure_limit_exceeded);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("GOAL"))
        );
    }

    fn continuous_statement(name: &str, measure_type: MeasureType) -> MeasureStatement {
        MeasureStatement {
            name: name.to_string(),
            measure_type,
            analysis: "NOISE_CONT".to_string(),
            goal: None,
            tolerance: None,
            default_value: None,
            fail_value: None,
            print_policy: MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
        }
    }

    #[test]
    fn continuous_failvalue_verifies_each_record_without_collapsing_the_stream() {
        let axis = [0.0, 1.0, 2.0];
        let signal = [-1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), signal.as_slice());

        let mut statement = continuous_statement(
            "contract",
            MeasureType::When {
                condition: alternating_condition(1),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        );
        statement.fail_value = Some(1.0);
        let mut engine = MeasureEngine::new();
        engine.add(statement);

        let result = &engine.evaluate_continuous(&axis, &signals, &[])[0];
        assert_eq!(result.failure, None);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.records[0].raw_value, 0.5);
        assert_eq!(result.records[0].failure_limit, Some(1.0));
        assert!(!result.records[0].failure_limit_exceeded);
        assert!(result.records[0].passed);
        assert_eq!(
            result.records[0].coordinate(),
            Some(ContinuousMeasureCoordinate::Point { axis: 0.5 })
        );
        assert_eq!(result.records[1].raw_value, 1.5);
        assert!(result.records[1].failure_limit_exceeded);
        assert!(!result.records[1].passed);
        assert_eq!(
            result.records[1].verification_failure,
            Some(ContinuousMeasureVerificationFailure::FailureLimitExceeded)
        );
        assert!(!result.passed());
    }

    #[test]
    fn continuous_failvalue_fails_closed_for_non_finite_values_and_thresholds() {
        let axis = [0.0, 1.0];
        let crossing = [-1.0, 1.0];
        let infinite = [Value::INFINITY, Value::INFINITY];
        let signals = HashMap::from([
            ("CROSSING".to_string(), crossing.as_slice()),
            ("INFINITE".to_string(), infinite.as_slice()),
        ]);
        let when = || WhenCondition {
            left: "CROSSING".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence::default(),
        };

        let mut non_finite_raw = continuous_statement(
            "raw",
            MeasureType::Find {
                signal: "INFINITE".to_string(),
                at: None,
                when: Some(when()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        );
        non_finite_raw.fail_value = Some(1.0);
        let mut non_finite_limit = continuous_statement(
            "limit",
            MeasureType::When {
                condition: when(),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        );
        non_finite_limit.fail_value = Some(Value::NAN);

        let mut engine = MeasureEngine::new();
        engine.add(non_finite_raw);
        engine.add(non_finite_limit);
        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert_eq!(results[0].records[0].raw_value, Value::INFINITY);
        assert_eq!(
            results[0].records[0].verification_failure,
            Some(ContinuousMeasureVerificationFailure::NonFiniteRawValue)
        );
        assert!(!results[0].records[0].passed);
        assert_eq!(
            results[1].records[0].verification_failure,
            Some(ContinuousMeasureVerificationFailure::NonFiniteFailureLimit)
        );
        assert!(!results[1].records[0].passed);
        assert!(results.iter().all(|result| !result.passed()));
    }

    #[test]
    fn continuous_public_records_fail_invariants_when_contract_fields_disagree() {
        let malformed = ContinuousMeasureRecord {
            value: 2.0,
            raw_value: 2.0,
            event_axis: Some(0.5),
            trigger_axis: None,
            target_axis: None,
            failure_limit: Some(1.0),
            failure_limit_exceeded: false,
            passed: false,
            verification_failure: Some(ContinuousMeasureVerificationFailure::FailureLimitExceeded),
        };
        let result = ContinuousMeasureResult {
            name: "malformed".to_string(),
            records: vec![malformed],
            failure: None,
            failure_metadata: None,
        };

        assert_eq!(
            result.validate_invariants(),
            Err("continuous measurement FAILVALUE verdict is inconsistent")
        );

        let mut wrong_reason = result;
        wrong_reason.records[0].failure_limit_exceeded = true;
        wrong_reason.records[0].verification_failure =
            Some(ContinuousMeasureVerificationFailure::NonFiniteRawValue);
        assert_eq!(
            wrong_reason.validate_invariants(),
            Err("continuous measurement typed verification failure is inconsistent")
        );
    }

    fn alternating_condition(number: isize) -> WhenCondition {
        WhenCondition {
            left: "ALT".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence {
                edge: EdgeType::Cross,
                number,
            },
        }
    }

    #[test]
    fn continuous_when_filters_window_before_emitting_occurrence_suffix() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "suffix",
            MeasureType::When {
                condition: alternating_condition(2),
                from: Some(2.0),
                to: Some(5.0),
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "from_end",
            MeasureType::When {
                condition: alternating_condition(-2),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert_eq!(
            results[0]
                .records
                .iter()
                .map(|record| record.value)
                .collect::<Vec<_>>(),
            vec![3.5, 4.5]
        );
        assert_eq!(results[1].records.len(), 1);
        assert_eq!(results[1].records[0].value, 4.5);
    }

    #[test]
    fn continuous_td_applies_only_to_transient_event_streams() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let point_measure = |name: &str, td: Value| {
            continuous_statement(
                name,
                MeasureType::When {
                    condition: alternating_condition(1),
                    from: None,
                    to: None,
                    td: Some(td),
                    minval: XYCE_DEFAULT_MEASURE_MINVAL,
                },
            )
        };
        let mut transient = point_measure("transient", 2.0);
        transient.analysis = "TRAN_CONT".to_string();
        let mut ac = point_measure("ac", 10.0);
        ac.analysis = "AC_CONT".to_string();
        let mut engine = MeasureEngine::new();
        engine.add(transient);
        engine.add(ac);

        let results = engine.evaluate_continuous(&axis, &signals, &[]);
        assert_eq!(
            results[0]
                .records
                .iter()
                .filter_map(|record| record.event_axis)
                .collect::<Vec<_>>(),
            vec![2.5, 3.5]
        );
        assert_eq!(
            results[1]
                .records
                .iter()
                .filter_map(|record| record.event_axis)
                .collect::<Vec<_>>(),
            vec![0.5, 1.5, 2.5, 3.5]
        );
    }

    #[test]
    fn continuous_find_and_derivative_emit_interpolated_event_records() {
        let axis = [0.0, 1.0, 2.0, 3.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0];
        let dependent = [0.0, 10.0, 40.0, 90.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        signals.insert("Y".to_string(), dependent.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "find",
            MeasureType::Find {
                signal: "Y".to_string(),
                at: None,
                when: Some(alternating_condition(1)),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "derivative",
            MeasureType::Derivative {
                signal: "Y".to_string(),
                at: None,
                when: Some(alternating_condition(1)),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert_eq!(
            results[0]
                .records
                .iter()
                .map(|record| (record.event_axis, record.value))
                .collect::<Vec<_>>(),
            vec![(Some(0.5), 5.0), (Some(1.5), 25.0), (Some(2.5), 65.0)]
        );
        assert_eq!(
            results[1]
                .records
                .iter()
                .map(|record| record.value)
                .collect::<Vec<_>>(),
            vec![10.0, 30.0, 50.0]
        );
    }

    #[test]
    fn continuous_find_and_derivative_preserve_extended_real_values() {
        let axis = [0.0, 1.0];
        let crossing = [-1.0, 1.0];
        let constant_infinite = [Value::NEG_INFINITY, Value::NEG_INFINITY];
        let infinite_slope = [0.0, Value::INFINITY];
        let mut signals = HashMap::new();
        signals.insert("CROSSING".to_string(), crossing.as_slice());
        signals.insert(
            "CONSTANT_INFINITY".to_string(),
            constant_infinite.as_slice(),
        );
        signals.insert("INFINITE_SLOPE".to_string(), infinite_slope.as_slice());
        let when = || WhenCondition {
            left: "CROSSING".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence::default(),
        };
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "find",
            MeasureType::Find {
                signal: "CONSTANT_INFINITY".to_string(),
                at: None,
                when: Some(when()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "derivative",
            MeasureType::Derivative {
                signal: "INFINITE_SLOPE".to_string(),
                at: None,
                when: Some(when()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);
        assert_eq!(results[0].records[0].value, Value::NEG_INFINITY);
        assert_eq!(results[1].records[0].value, Value::INFINITY);
        assert!(results.iter().all(|result| result.failure.is_none()));
    }

    #[test]
    fn continuous_extended_real_undefined_results_preserve_ieee_records() {
        let axis = [0.0, 1.0, 2.0];
        let crossing = [-1.0, 1.0, -1.0];
        let opposite_infinities = [Value::INFINITY, Value::NEG_INFINITY, Value::NEG_INFINITY];
        let mixed_derivative = [Value::INFINITY, Value::INFINITY, 0.0];
        let mut signals = HashMap::new();
        signals.insert("CROSSING".to_string(), crossing.as_slice());
        signals.insert("OPPOSITE".to_string(), opposite_infinities.as_slice());
        signals.insert("MIXED_DERIVATIVE".to_string(), mixed_derivative.as_slice());
        let when = || WhenCondition {
            left: "CROSSING".to_string(),
            right: MeasureOperand::Constant(0.0),
            occurrence: EventOccurrence::default(),
        };
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "find_at",
            MeasureType::Find {
                signal: "OPPOSITE".to_string(),
                at: Some(0.5),
                when: None,
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "find_when",
            MeasureType::Find {
                signal: "OPPOSITE".to_string(),
                at: None,
                when: Some(when()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "derivative",
            MeasureType::Derivative {
                signal: "MIXED_DERIVATIVE".to_string(),
                at: None,
                when: Some(when()),
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);
        assert!(results.iter().all(|result| result.failure.is_none()));
        assert!(results.iter().all(|result| !result.records.is_empty()));
        assert!(
            results
                .iter()
                .all(|result| result.records.iter().any(|record| record.value.is_nan()))
        );
        assert!(
            results
                .iter()
                .all(|result| result.validate_invariants().is_ok())
        );
    }

    #[test]
    fn continuous_trigger_target_pairs_independent_event_vectors() {
        let axis = [0.0, 1.0, 2.0, 3.0, 4.0];
        let alternating = [-1.0, 1.0, -1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "delay",
            MeasureType::Delay {
                from: None,
                to: None,
                trig: TrigSpec {
                    event: TriggerEvent::When(alternating_condition(2)),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: true,
                },
                targ: TrigSpec {
                    event: TriggerEvent::When(WhenCondition {
                        left: "ALT".to_string(),
                        right: MeasureOperand::Constant(0.5),
                        occurrence: EventOccurrence {
                            edge: EdgeType::Cross,
                            number: 1,
                        },
                    }),
                    td: None,
                    frac_max: None,
                    occurrence_explicit: true,
                },
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert_eq!(results[0].records.len(), 3);
        assert_eq!(results[0].records[0].trigger_axis, Some(1.5));
        assert_eq!(results[0].records[0].target_axis, Some(0.75));
        assert_eq!(results[0].records[0].value, -0.75);
    }

    #[test]
    fn failed_continuous_delay_retains_the_endpoint_that_was_found() {
        let axis = [0.0, 1.0, 2.0];
        let alternating = [-1.0, 1.0, -1.0];
        let mut signals = HashMap::new();
        signals.insert("ALT".to_string(), alternating.as_slice());
        let found = TrigSpec {
            event: TriggerEvent::When(alternating_condition(1)),
            td: None,
            frac_max: None,
            occurrence_explicit: true,
        };
        let missing = TrigSpec {
            event: TriggerEvent::At(10.0),
            td: None,
            frac_max: None,
            occurrence_explicit: false,
        };
        let mut engine = MeasureEngine::new();
        engine.add(continuous_statement(
            "missing_target",
            MeasureType::Delay {
                from: None,
                to: None,
                trig: found.clone(),
                targ: missing.clone(),
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));
        engine.add(continuous_statement(
            "missing_trigger",
            MeasureType::Delay {
                from: None,
                to: None,
                trig: missing,
                targ: found,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert!(results.iter().all(|result| result.failure.is_some()));
        assert!(
            results
                .iter()
                .all(|result| result.validate_invariants().is_ok())
        );
        assert_eq!(
            results[0].failure_metadata,
            Some(ContinuousMeasureFailureMetadata {
                trigger_axis: Some(0.5),
                target_axis: None,
            })
        );
        assert_eq!(
            results[1].failure_metadata,
            Some(ContinuousMeasureFailureMetadata {
                trigger_axis: None,
                target_axis: Some(0.5),
            })
        );

        let mut inconsistent = results[0].clone();
        inconsistent
            .records
            .push(ContinuousMeasureRecord::point(1.0, 0.5));
        assert_eq!(
            inconsistent.validate_invariants(),
            Err("failed continuous measurement contains successful records")
        );
    }

    #[test]
    fn continuous_evaluator_rejects_scalar_modes_and_unsupported_measure_types() {
        let axis = [0.0, 1.0];
        let values = [0.0, 1.0];
        let mut signals = HashMap::new();
        signals.insert("Y".to_string(), values.as_slice());
        let mut scalar = continuous_statement(
            "scalar_mode",
            MeasureType::When {
                condition: WhenCondition {
                    left: "Y".to_string(),
                    right: MeasureOperand::Constant(0.5),
                    occurrence: EventOccurrence::default(),
                },
                from: None,
                to: None,
                td: None,
                minval: XYCE_DEFAULT_MEASURE_MINVAL,
            },
        );
        scalar.analysis = "NOISE".to_string();
        let mut engine = MeasureEngine::new();
        engine.add(scalar);
        engine.add(continuous_statement(
            "unsupported",
            MeasureType::Avg {
                td: None,
                signal: "Y".to_string(),
                from: None,
                to: None,
            },
        ));

        let results = engine.evaluate_continuous(&axis, &signals, &[]);

        assert!(
            results[0]
                .failure
                .as_deref()
                .unwrap()
                .contains("requires TRAN_CONT")
        );
        assert!(results[1].failure.as_deref().unwrap().contains("only WHEN"));
    }
}
