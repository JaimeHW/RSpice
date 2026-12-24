//! The `.MEAS` statement as parsed from a deck.
//!
//! These types are deck syntax, not results. A `.MEAS` card names a
//! measurement type, an operand, trigger and target specifications, and a
//! print policy; all of that is decided while reading the deck, and none of
//! it depends on having run an analysis.
//!
//! They lived in `analysis::measure` beside the engine that evaluates them,
//! which meant the parser reached five layers up into an analysis module for
//! the vocabulary of the card it was parsing — the single largest inverted
//! edge in the crate at 77 references. The evaluator (`MeasureEngine`,
//! `MeasureResult`, and the continuous-measure machinery) stays where it
//! belongs and now reads these types downward.
//!
//! `analysis::measure` re-exports everything here, so `rspice_core::analysis::MeasureType`
//! and friends keep resolving for callers outside the crate.

use super::{GroundPolicy, apply_ground_policy_to_probe_references};
use crate::Value;

/// Edge type for trigger/target detection
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EdgeType {
    /// Rising edge (signal crosses threshold going up)
    #[default]
    Rise,
    /// Falling edge (signal crosses threshold going down)
    Fall,
    /// Either edge
    Cross,
}

/// Selects whether an extrema measurement reports the dependent value or the
/// independent-axis location where that value first occurs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExtremaOutput {
    #[default]
    Value,
    IndependentAxis,
}

/// Norm used by Xyce's waveform-relative error functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorFunctionNorm {
    /// `ERR`/`ERR1`: root mean square relative error.
    RootMeanSquare,
    /// `ERR2`: mean absolute relative error.
    MeanAbsolute,
}

/// Norm applied to the absolute difference vector by Xyce's file-backed
/// `ERROR` measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileErrorNorm {
    /// Maximum absolute difference.
    Infinity,
    /// Sum of absolute differences.
    L1,
    /// Euclidean (Frobenius) norm.
    L2,
}

/// Right-hand operand of a `WHEN left=right` measurement condition.
///
/// Numeric values are retained as scalars. Signal references and braced
/// expressions are retained as waveform names and materialized against the
/// accepted analysis-point stream before evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum MeasureOperand {
    Constant(Value),
    Waveform(String),
    /// The final result of an earlier measurement of the same analysis, as
    /// LTspice and QSPICE read `FIND V(in) AT t1`: the cards evaluate in
    /// order once the analysis is complete.
    Result(String),
}

/// Xyce's default absolute equality tolerance for conditional measurements.
#[doc(hidden)]
pub const XYCE_DEFAULT_MEASURE_MINVAL: Value = 1.0e-12;

/// Complete Xyce 7.10 `.MEASURE` type-keyword vocabulary.
pub(crate) const XYCE_MEASURE_TYPE_KEYWORDS: &[&str] = &[
    "TRIG",
    "TARG",
    "AVG",
    "MAX",
    "MIN",
    "PP",
    "RMS",
    "FREQ",
    "FIND",
    "WHEN",
    "PARAM",
    "EQN",
    "DERIVATIVE",
    "DERIV",
    "DUTY",
    "INTEGRAL",
    "INTEG",
    "ERROR",
    "ON_TIME",
    "OFF_TIME",
    "FOUR",
    "ERR",
    "ERR1",
    "ERR2",
    "ENOB",
    "SFDR",
    "SNDR",
    "SNR",
    "THD",
];

/// Xyce `.MEASURE` qualifier-keyword vocabulary supported by the parser.
///
/// This includes measure families not yet executable in RSpice. Recognizing
/// the full vocabulary is still essential: unsupported qualifiers must never
/// be mistaken for equation text or discarded as anonymous operands. The
/// regression corpus also carries statement-wide `FAILVALUE` metadata as an
/// authored oracle even though Release 7.10's measurement keyword table does
/// not register it as an executable measure keyword.
pub(crate) const XYCE_MEASURE_QUALIFIER_KEYWORDS: &[&str] = &[
    "GOAL",
    "DEFAULT_VAL",
    "FAILVALUE",
    "PRINT",
    "MINVAL",
    "FROM",
    "TO",
    "OUTPUT",
    "AT",
    "WHEN",
    "TD",
    "RISE",
    "FALL",
    "CROSS",
    "YMIN",
    "YMAX",
    "IGNOR",
    "IGNORE",
    "WEIGHT",
    "ON",
    "OFF",
    "MIN_THRESH",
    "MAX_THRESH",
    "NUMFREQ",
    "GRIDSIZE",
    "FILE",
    "COMP_FUNCTION",
    "INDEPVARCOL",
    "INDEPVAR2COL",
    "DEPVARCOL",
    "RFC_LEVEL",
    "FRAC_MAX",
    "BINSIZ",
    "MINFREQ",
    "MAXFREQ",
    "NBHARM",
    "PRECISION",
];

/// Selects a particular conditional crossing in accepted-point order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventOccurrence {
    pub edge: EdgeType,
    /// Positive values select from the start; negative values select from the
    /// end (`-1` is Xyce's `LAST`). Zero is invalid and never matches.
    pub number: isize,
}

impl Default for EventOccurrence {
    fn default() -> Self {
        Self {
            edge: EdgeType::Cross,
            number: 1,
        }
    }
}

/// A typed conditional event used by FIND and DERIV measurements.
#[derive(Debug, Clone, PartialEq)]
pub struct WhenCondition {
    pub left: String,
    pub right: MeasureOperand,
    pub occurrence: EventOccurrence,
}

/// Event form for one side of a trigger/target delay measurement.
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerEvent {
    /// Exact independent-axis location (`TRIG AT=...`).
    At(Value),
    /// Conditional waveform intersection (`TRIG lhs=rhs`).
    When(WhenCondition),
}

/// Trigger/Target specification for delay measurements.
#[derive(Debug, Clone, PartialEq)]
pub struct TrigSpec {
    pub event: TriggerEvent,
    /// Optional numeric-axis lower bound. Xyce copies an explicitly supplied
    /// TRIG TD to TARG when TARG omits TD.
    pub td: Option<Value>,
    /// Fraction of the dynamically observed maximum used as the crossing
    /// level by Xyce's legacy transient RiseFallDelay implementation.
    pub frac_max: Option<Value>,
    /// Whether the deck explicitly authored RISE/FALL/CROSS. Xyce's delay
    /// detector leaves the RFC-count window unrestricted when the qualifier
    /// is omitted; that is observably different from explicit `CROSS=1` for
    /// raw IEEE NaN history.
    pub occurrence_explicit: bool,
}

/// Authored scalar source for Xyce `PARAM`/`EQN` measures.
///
/// Xyce routes bare parameter/measurement references and most unbraced output
/// operators through raw `Op` getters, preserving their IEEE values.  These
/// two forms remain distinct because an output operator is a direct circuit
/// lookup (and may contain syntax that is not a generic expression), whereas a
/// bare reference first addresses the live measurement namespace.  Braced and
/// quoted forms route through `ExpressionOp`, whose root applies
/// `fixNan`/`fixInf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasureExpression {
    pub text: String,
    pub(crate) kind: MeasureExpressionKind,
}

impl MeasureExpression {
    #[doc(hidden)]
    pub fn raw_reference(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: MeasureExpressionKind::RawReference,
        }
    }

    pub(crate) fn raw_output_operator(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: MeasureExpressionKind::RawOutputOperator,
        }
    }

    #[doc(hidden)]
    pub fn expression(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: MeasureExpressionKind::Expression,
        }
    }

    #[doc(hidden)]
    pub fn is_expression(&self) -> bool {
        self.kind == MeasureExpressionKind::Expression
    }

    /// Which route the authored source takes, fixed by the constructor.
    #[doc(hidden)]
    pub fn kind(&self) -> MeasureExpressionKind {
        self.kind
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum MeasureExpressionKind {
    RawReference,
    RawOutputOperator,
    Expression,
}

/// A comparison file's logical name and optional captured input. Keeping the
/// contents on the measurement makes cloned and parallel circuits independent.
#[derive(Clone, PartialEq, Eq)]
pub struct MeasurementFileReference {
    name: String,
    contents: Option<std::sync::Arc<str>>,
}

impl MeasurementFileReference {
    pub fn path(&self) -> &str {
        &self.name
    }
    pub fn contents(&self) -> Option<&str> {
        self.contents.as_deref()
    }
    #[doc(hidden)]
    pub fn bind_contents(&mut self, contents: std::sync::Arc<str>) {
        self.contents = Some(contents);
    }
    pub(crate) fn resolve_path(&mut self, name: String) {
        self.name = name;
    }
}

impl From<String> for MeasurementFileReference {
    fn from(name: String) -> Self {
        Self {
            name,
            contents: None,
        }
    }
}

impl From<&str> for MeasurementFileReference {
    fn from(name: &str) -> Self {
        Self::from(name.to_owned())
    }
}

impl std::fmt::Display for MeasurementFileReference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.name)
    }
}

impl std::fmt::Debug for MeasurementFileReference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Checkpoint identity already hashes the measurement's Debug form. An
        // ordinary path keeps the exact old String encoding; captured bytes
        // extend that identity so changed reference data cannot resume old rows.
        if let Some(contents) = &self.contents {
            formatter
                .debug_struct("BoundMeasurementFile")
                .field("name", &self.name)
                .field("contents", contents)
                .finish()
        } else {
            std::fmt::Debug::fmt(&self.name, formatter)
        }
    }
}

/// The statistic a Xyce `DUTY`, `ON_TIME`, `OFF_TIME` or `FREQ` measure
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnOffStatistic {
    /// `DUTY`: the fraction of the window the signal is on.
    Duty,
    /// `ON_TIME`: the time the signal is on, per cycle.
    OnTime,
    /// `OFF_TIME`: the time the signal is off, per cycle.
    OffTime,
    /// `FREQ`: half the on and off transitions per unit time.
    Frequency,
}

/// The figure a Xyce `.MEASURE FFT` statistic reads from the spectrum of a
/// `.FFT` (N_IO_MeasureFFT.C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FftMetric {
    /// `ENOB`: the effective number of bits, `(SNDR - 1.76) / 6.02`.
    Enob,
    /// `SFDR`: the first harmonic over the largest spur, in dB.
    Sfdr,
    /// `SNR`: the first harmonic over the bins that are not its harmonics,
    /// in dB.
    Snr,
    /// `SNDR`: the first harmonic over every other bin, in dB.
    Sndr,
    /// `THD`: the harmonics over the first harmonic, in dB.
    Thd,
}

/// Type of measurement to perform
#[derive(Debug, Clone)]
pub enum MeasureType {
    /// Delay measurement: time between trigger and target events
    /// .MEAS TRAN name TRIG ... TARG ...
    Delay {
        trig: TrigSpec,
        targ: TrigSpec,
        /// Global legacy RiseFallDelay measurement window. Modern TrigTarg
        /// accepts the syntax but does not apply it to WHEN clauses.
        from: Option<Value>,
        to: Option<Value>,
        minval: Value,
    },

    /// Find value at specific time or when condition is met
    /// .MEAS TRAN name FIND V(out) AT=time
    /// .MEAS TRAN name FIND V(out) WHEN V(in)=0.5
    Find {
        signal: String,
        at: Option<Value>,
        when: Option<WhenCondition>,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        minval: Value,
    },

    /// Independent-axis value where a conditional event is first met.
    /// .MEAS DC name WHEN left=right
    When {
        condition: WhenCondition,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        minval: Value,
    },

    /// Time-derivative of a signal at a point
    /// .MEAS TRAN name DERIV V(out) AT=time | WHEN sig=value
    Derivative {
        signal: String,
        at: Option<Value>,
        when: Option<WhenCondition>,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        minval: Value,
    },

    /// Expression over previously evaluated measurement results
    /// .MEAS TRAN name PARAM='expr'
    Param { expression: MeasureExpression },

    /// Xyce continuous equation measure. `PARAM` and `EQN` are aliases in
    /// Xyce mode: the expression is evaluated at every accepted analysis
    /// point and its current value can be consumed by later equation measures
    /// and output probes.
    Equation {
        expression: MeasureExpression,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
    },

    /// Pointwise relative error between two accepted-point waveforms.
    ErrorFunction {
        measured: String,
        comparison: String,
        norm: ErrorFunctionNorm,
        from: Option<Value>,
        to: Option<Value>,
        minval: Value,
        ymin: Value,
        ymax: Value,
        /// Xyce parses WEIGHT but intentionally does not apply it here.
        weight: Option<Value>,
    },

    /// Difference norm between an accepted-point waveform and one column of
    /// an external Xyce PRN, CSV, or CSDF table.
    FileError {
        signal: String,
        file: MeasurementFileReference,
        norm: FileErrorNorm,
        /// Retained for non-DC interpolation support. Xyce deliberately
        /// ignores this option for DC measurements.
        independent_column: Option<isize>,
        dependent_column: usize,
    },

    /// Minimum value over range
    Min {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
        output: ExtremaOutput,
        /// Xyce `RISE`, `FALL` or `CROSS`: only the steps of that rise, fall
        /// or crossing count, and `LAST` (-1) reads the last one
        /// (Base::withinRiseFallCrossWindow, N_IO_MeasureBase.C:774-864).
        crossing: Option<EventOccurrence>,
        /// Xyce `RFC_LEVEL`: RISE and FALL count crossings of this level
        /// instead of turns of the signal, and CROSS counts crossings of it
        /// instead of 0.
        rfc_level: Option<Value>,
    },

    /// Maximum value over range
    Max {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
        output: ExtremaOutput,
        /// Xyce `RISE`, `FALL` or `CROSS`: only the steps of that rise, fall
        /// or crossing count, and `LAST` (-1) reads the last one
        /// (Base::withinRiseFallCrossWindow, N_IO_MeasureBase.C:774-864).
        crossing: Option<EventOccurrence>,
        /// Xyce `RFC_LEVEL`: RISE and FALL count crossings of this level
        /// instead of turns of the signal, and CROSS counts crossings of it
        /// instead of 0.
        rfc_level: Option<Value>,
    },

    /// Peak-to-peak (max - min) over range
    PeakToPeak {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
        /// Xyce `RISE`, `FALL` or `CROSS`: only the steps of that rise, fall
        /// or crossing count, and `LAST` (-1) reads the last one
        /// (Base::withinRiseFallCrossWindow, N_IO_MeasureBase.C:774-864).
        crossing: Option<EventOccurrence>,
        /// Xyce `RFC_LEVEL`: RISE and FALL count crossings of this level
        /// instead of turns of the signal, and CROSS counts crossings of it
        /// instead of 0.
        rfc_level: Option<Value>,
    },

    /// Average value over range
    Avg {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
    },

    /// RMS value over range
    Rms {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
    },

    /// Integral of signal over range
    Integ {
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        /// Xyce `TD`: only the accepted steps at or after this time count,
        /// with no interpolation at the boundary (N_IO_MeasureBase.C:668-677).
        td: Option<Value>,
    },

    /// Xyce `DUTY`, `ON_TIME`, `OFF_TIME` and `FREQ`: a statistic of the
    /// signal's on and off states over the accepted transient steps in the
    /// window, with nothing interpolated (N_IO_MeasureTranStats.C:90-115,
    /// N_IO_MeasureDuty.C, N_IO_MeasureOnTime.C, N_IO_MeasureOffTime.C,
    /// N_IO_MeasureFrequency.C).
    OnOff {
        statistic: OnOffStatistic,
        signal: String,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        /// `ON`: the level above which the signal is on (Xyce default 0).
        on: Value,
        /// `OFF`: the level below which it is off (Xyce default 0).
        off: Value,
        /// `MINVAL`: Xyce's comparison and window tolerance.
        minval: Value,
    },

    /// Xyce `FOUR`: the total harmonic distortion, in percent, of the last
    /// period (1/`AT`) of the accepted steps in the window, read from a
    /// natural cubic spline on `GRIDSIZE` points with `NUMFREQ` harmonics
    /// counted from DC (N_IO_MeasureFourier.C).
    Fourier {
        signal: String,
        /// `AT`: the fundamental frequency.
        at: Value,
        /// `NUMFREQ`: the harmonics computed, DC included (Xyce default 10).
        num_freq: usize,
        /// `GRIDSIZE`: the spline samples in the period (Xyce default 200).
        grid_size: usize,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        /// `MINVAL`: Xyce's window tolerance.
        minval: Value,
    },

    /// Xyce `.MEASURE FFT` `ENOB`, `SFDR`, `SNR`, `SNDR` and `THD`: a figure
    /// of the spectrum of the last `.FFT` of the same output
    /// (N_IO_MeasureManager.C:486-525, N_IO_FFTAnalysis.C:801-990).
    FftMetric {
        metric: FftMetric,
        signal: String,
        /// `BINSIZ`: the bins on each side of the first harmonic that count
        /// as signal for ENOB, SFDR and SNDR (Xyce default 0).
        bin_size: usize,
        /// `MINFREQ`: the lowest frequency SFDR searches.
        min_freq: Option<Value>,
        /// `MAXFREQ`: the highest frequency SFDR searches and SNR and THD
        /// count harmonics to (Xyce default: half the points).
        max_freq: Option<Value>,
        /// `NBHARM`: the harmonics THD counts.
        harmonics: Option<i64>,
    },
}

/// Per-statement Xyce measurement-output routing.
///
/// This is independent of whether the measurement is evaluated. It controls
/// whether a successful or failed result is emitted to the aggregate
/// measurement file, standard output, both, or neither.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MeasurePrintPolicy {
    /// Emit to both the aggregate measurement file and standard output.
    #[default]
    All,
    /// Emit only to standard output.
    Stdout,
    /// Suppress both aggregate-file and standard-output emission.
    None,
}

/// A complete measurement statement
#[derive(Debug, Clone)]
pub struct MeasureStatement {
    /// Measurement name (result variable)
    pub name: String,
    /// Type of measurement
    pub measure_type: MeasureType,
    /// Analysis type (TRAN, AC, DC)
    pub analysis: String,
    /// Expected value (`GOAL=`): a computed value that misses the goal
    /// fails the measurement.
    pub goal: Option<Value>,
    /// Allowed deviation from the goal (`TOL=`). Defaults to
    /// max(1% of |goal|, 1e-12) when a goal is given without a tolerance.
    pub tolerance: Option<Value>,
    /// Per-statement Xyce `DEFAULT_VAL`. The global
    /// `.OPTIONS MEASURE DEFAULT_VAL` setting takes precedence when present.
    pub default_value: Option<Value>,
    /// Per-statement Xyce `FAILVALUE` threshold. A completed measurement is
    /// considered failed when the absolute value of its raw result is greater
    /// than or equal to this value.
    pub fail_value: Option<Value>,
    /// Per-statement Xyce `PRINT=ALL|STDOUT|NONE` output policy.
    pub print_policy: MeasurePrintPolicy,
    /// Include the interpolated values at off-grid MIN, MAX and PP window
    /// boundaries. Resolved at the statement's source, including libraries.
    pub interpolate_extrema_window_ends: bool,
}

impl MeasureStatement {
    /// Normalize dialect-specific node-zero aliases in execution-facing
    /// waveform and expression fields. Authored spelling remains available in
    /// the netlist source and output-provenance sidecar.
    pub(crate) fn apply_ground_policy(&mut self, policy: GroundPolicy) {
        fn rewrite(value: &mut String, policy: GroundPolicy) {
            *value = apply_ground_policy_to_probe_references(value, policy);
        }

        fn rewrite_operand(operand: &mut MeasureOperand, policy: GroundPolicy) {
            if let MeasureOperand::Waveform(value) = operand {
                rewrite(value, policy);
            }
        }

        fn rewrite_condition(condition: &mut WhenCondition, policy: GroundPolicy) {
            rewrite(&mut condition.left, policy);
            rewrite_operand(&mut condition.right, policy);
        }

        fn rewrite_trigger(trigger: &mut TrigSpec, policy: GroundPolicy) {
            if let TriggerEvent::When(condition) = &mut trigger.event {
                rewrite_condition(condition, policy);
            }
        }

        match &mut self.measure_type {
            MeasureType::Delay { trig, targ, .. } => {
                rewrite_trigger(trig, policy);
                rewrite_trigger(targ, policy);
            }
            MeasureType::Find { signal, when, .. }
            | MeasureType::Derivative { signal, when, .. } => {
                rewrite(signal, policy);
                if let Some(condition) = when {
                    rewrite_condition(condition, policy);
                }
            }
            MeasureType::When { condition, .. } => rewrite_condition(condition, policy),
            MeasureType::Param { expression } | MeasureType::Equation { expression, .. } => {
                rewrite(&mut expression.text, policy);
            }
            MeasureType::ErrorFunction {
                measured,
                comparison,
                ..
            } => {
                rewrite(measured, policy);
                rewrite(comparison, policy);
            }
            MeasureType::FileError { signal, .. }
            | MeasureType::Min { signal, .. }
            | MeasureType::Max { signal, .. }
            | MeasureType::PeakToPeak { signal, .. }
            | MeasureType::Avg { signal, .. }
            | MeasureType::Rms { signal, .. }
            | MeasureType::Integ { signal, .. }
            | MeasureType::OnOff { signal, .. }
            | MeasureType::Fourier { signal, .. }
            | MeasureType::FftMetric { signal, .. } => rewrite(signal, policy),
        }
    }
}
