//! Fourier Analysis (.FOUR directive)
//!
//! Computes Fourier components and Total Harmonic Distortion (THD) from
//! transient simulation results.
//!
//! # SPICE Syntax
//! ```text
//! .FOUR <freq> [nharms] <output> [output...] [PERIODS=k] [FROM=t] [TO=t]
//! .FOUR 1kHz V(out)
//! .FOUR 60Hz 15 V(load) I(Rsense)
//! .FOUR 1k 9 V(out) PERIODS=4 FROM=2m TO=6m
//! ```
//!
//! # Output
//! Computes magnitude and phase of DC, fundamental, and harmonics up to nharms.
//! Also computes THD (Total Harmonic Distortion).
//!
//! # Algorithm
//! Reads the last configured period(s) of the analysis window by the rule of
//! the dialect's own simulator ([`FourierMethod`]): the exact integral of the
//! samples' piecewise-linear interpolant (QSPICE, LTspice), or a DFT of a
//! 200-point-per-period grid interpolated linearly (ngspice) or by a natural
//! cubic spline (Xyce). The window ends at the authored `TO` or, when the card
//! states none, at the last accepted transient time; `FROM` is the earliest
//! time that window may reach, so a card can refuse rather than integrate over
//! a start-up transient it was meant to skip.

use super::measure_signals::impulse_observation::{self, ImpulseContribution};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::netlist::{AnalysisCommand, engineering};
use crate::numerics::compensated_add;
use std::f64::consts::PI;

/// Ratios require a fundamental distinguishable from roundoff in the
/// transform. Allow sixteen rounding units per reduction level (products,
/// real and imaginary sums, and calibration). Scale and fundamental use
/// the same normalization, so changing volts to millivolts or normalizing
/// all bins changes neither the decision nor the inferred distortion.
///
/// Public so that a reader re-deriving published FFTOUT metrics admits the
/// same spectra the engine does.
pub fn resolved_fundamental(fundamental: Value, scale: Value, samples: usize) -> bool {
    let levels = samples.max(1).ilog2() + 1;
    fundamental.is_finite()
        && scale.is_finite()
        && fundamental > scale * (16.0 * Value::EPSILON * Value::from(levels))
}

//=============================================================================
// Fourier Analysis Settings
//=============================================================================

/// Configuration for Fourier analysis
#[derive(Debug, Clone)]
pub struct FourierConfig {
    /// Fundamental frequency (Hz)
    pub fundamental_freq: Value,
    /// Number of harmonics to compute (default 9)
    pub num_harmonics: usize,
    /// Number of periods to analyze (default 1)
    pub num_periods: usize,
    /// Time the analysis window ends at, or `None` for the last accepted
    /// transient time (`.FOUR`'s `TO=`).
    ///
    /// The window is the whole `num_periods` fundamental periods that END
    /// here, so moving this end moves the whole window rather than trimming
    /// it: a card can read the spectrum of a settled interval in the middle of
    /// a long record.
    pub window_stop: Option<Value>,
    /// Earliest time that window may reach, or `None` when the card states no
    /// settling guard (`.FOUR`'s `FROM=`).
    ///
    /// This is a refusal, not a clamp. Shortening the window to honour it
    /// would integrate over a fraction of a period and bias every coefficient,
    /// so a window that reaches back past this time is refused by name.
    pub earliest_start: Option<Value>,
    /// How the window's samples become coefficients.
    pub method: FourierMethod,
}

/// How a `.FOUR` card turns the samples of its window into harmonics.
///
/// The simulators disagree, and on a coarsely sampled waveform their spectra
/// differ by whole percent of THD, so each dialect reads its own simulator's
/// rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FourierMethod {
    /// The exact Fourier integral of the samples' piecewise-linear
    /// interpolant. QSPICE resamples that interpolant finely and takes an FFT
    /// (QPOST); LTspice prints the same spectrum. This is the limit both
    /// converge to.
    #[default]
    Interpolant,
    /// ngspice's: the samples interpolated linearly onto 200 equally spaced
    /// points per period from the window start, then a DFT of those points
    /// (frontend/fourier.c: fourgridsize 200, polydegree 1, CKTfour).
    LinearGrid,
    /// Xyce's: a natural cubic spline through the samples from the last one at
    /// or before the window start, evaluated at 200 equally spaced points per
    /// period, then a DFT of those points (N_IO_FourierMgr.C:722-905).
    SplineGrid,
}

impl FourierMethod {
    /// The rule each dialect's own simulator applies.
    pub fn for_dialect(dialect: crate::config::SpiceDialect) -> Self {
        match dialect {
            crate::config::SpiceDialect::Ngspice => Self::LinearGrid,
            crate::config::SpiceDialect::Xyce => Self::SplineGrid,
            crate::config::SpiceDialect::BestAvailable => Self::Interpolant,
        }
    }
}

/// Grid points per fundamental period of ngspice's and Xyce's Fourier
/// resampling (ngspice DEF_FOURGRIDSIZE; Xyce gridSize_).
const FOURIER_GRID_POINTS_PER_PERIOD: usize = 200;

impl FourierConfig {
    /// Create new Fourier config with fundamental frequency
    pub fn new(freq: Value) -> Self {
        Self {
            fundamental_freq: freq,
            num_harmonics: 9,
            num_periods: 1,
            window_stop: None,
            earliest_start: None,
            method: FourierMethod::Interpolant,
        }
    }

    /// Set how the window's samples become coefficients.
    pub fn with_method(mut self, method: FourierMethod) -> Self {
        self.method = method;
        self
    }

    /// Set number of harmonics
    pub fn with_harmonics(mut self, n: usize) -> Self {
        self.num_harmonics = n;
        self
    }

    /// Get period of fundamental
    pub(crate) fn period(&self) -> Value {
        1.0 / self.fundamental_freq
    }

    /// Get analysis window duration
    pub(crate) fn window_duration(&self) -> Value {
        self.period() * self.num_periods as f64
    }

    /// Qualify the request itself, before any waveform evidence is read.
    fn validate(&self) -> Result<(), FourierError> {
        if !self.fundamental_freq.is_finite() || self.fundamental_freq <= 0.0 {
            return Err(FourierError::InvalidFundamentalFrequency {
                frequency: self.fundamental_freq,
            });
        }
        if self.num_harmonics == 0 {
            return Err(FourierError::NoHarmonics);
        }
        if self.num_harmonics.checked_add(1).is_none() {
            return Err(FourierError::HarmonicCapacity {
                num_harmonics: self.num_harmonics,
            });
        }
        if self.num_periods == 0 {
            return Err(FourierError::NoPeriods);
        }
        Ok(())
    }
}

/// The one reading of a `.FOUR` card.
///
/// Every surface that runs an authored Fourier card converts the parsed card
/// here rather than destructuring it, so the window a deck asks for cannot be
/// honoured on one route and dropped on another. A card that authors no
/// keyword yields exactly `FourierConfig::new(f).with_harmonics(n)`.
impl TryFrom<&AnalysisCommand> for FourierConfig {
    type Error = FourierError;

    fn try_from(command: &AnalysisCommand) -> Result<Self, Self::Error> {
        let AnalysisCommand::Four {
            fundamental,
            num_harmonics,
            periods,
            window_from,
            window_to,
            ..
        } = command
        else {
            return Err(FourierError::NotAFourierCard);
        };
        let config = Self {
            fundamental_freq: *fundamental,
            num_harmonics: *num_harmonics,
            num_periods: *periods,
            window_stop: *window_to,
            earliest_start: *window_from,
            method: FourierMethod::Interpolant,
        };
        config.validate()?;
        Ok(config)
    }
}

/// A failure to qualify a Fourier configuration, waveform, or computed
/// spectrum.
///
/// Fourier failures are explicit because a zero-filled spectrum is a valid
/// numerical result for some waveforms and therefore cannot also represent
/// missing or invalid evidence.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FourierError {
    /// A requested current lacks coverage or has undefined impulse algebra.
    #[error("Fourier current observation: {detail}")]
    CurrentObservation { detail: String },
    /// Cooperative cancellation was requested while qualifying or
    /// integrating the retained waveform.
    #[error("Fourier analysis aborted")]
    Aborted,
    /// The requested fundamental cannot define a physical period.
    #[error("fundamental frequency must be positive and finite, got {frequency}")]
    InvalidFundamentalFrequency { frequency: Value },
    /// A result without a fundamental component cannot satisfy `.FOUR`.
    #[error("number of harmonics must be at least one")]
    NoHarmonics,
    /// The analysis window must contain at least one period.
    #[error("number of analysis periods must be at least one")]
    NoPeriods,
    /// A Fourier configuration was asked for from a card that is not `.FOUR`.
    #[error("a Fourier configuration can only be read from a .FOUR card")]
    NotAFourierCard,
    /// The authored window end does not lie within the transient record.
    ///
    /// Integrating up to a time the run never reached would silently end the
    /// window at the last accepted point instead, which is a different
    /// spectrum from the one the card asked for.
    #[error(
        "the Fourier window ends at {stop} s; it must lie after the first transient sample at {record_start} s and no later than the last at {record_end} s"
    )]
    WindowStopOutsideRecord {
        stop: Value,
        record_start: Value,
        record_end: Value,
    },
    /// The whole-period window reaches back past the authored earliest start.
    #[error(
        "the Fourier window begins at {start} s, before FROM = {earliest} s; lower PERIODS or FROM, or raise TO"
    )]
    WindowStartsBeforeEarliestStart { start: Value, earliest: Value },
    /// The requested harmonic vector cannot be represented or allocated.
    #[error("cannot allocate a Fourier result for {num_harmonics} harmonics")]
    HarmonicCapacity { num_harmonics: usize },
    /// The selected waveform window cannot be retained safely.
    #[error("cannot allocate a Fourier analysis window for {samples} samples")]
    WindowCapacity { samples: usize },
    /// No waveform samples were supplied.
    #[error("waveform is empty")]
    EmptyWaveform,
    /// Time and value evidence must describe the same samples.
    #[error("time/value length mismatch: {time_points} time points and {values} waveform values")]
    LengthMismatch { time_points: usize, values: usize },
    /// Numerical integration requires at least two samples.
    #[error("waveform has {samples} sample(s); Fourier integration requires at least two")]
    InsufficientSamples { samples: usize },
    /// A time coordinate is not usable numerical evidence.
    #[error("time sample {index} is non-finite ({value})")]
    NonFiniteTime { index: usize, value: Value },
    /// A waveform coordinate is not usable numerical evidence.
    #[error("waveform sample {index} is non-finite ({value})")]
    NonFiniteValue { index: usize, value: Value },
    /// Integration requires a strictly increasing time axis.
    #[error(
        "time sample {index} ({current}) is not strictly greater than the preceding sample ({previous})"
    )]
    NonIncreasingTime {
        index: usize,
        previous: Value,
        current: Value,
    },
    /// Finite endpoints can still have an unrepresentable span.
    #[error("waveform time span from {start} to {end} is not finite and positive")]
    InvalidTimeSpan { start: Value, end: Value },
    /// The frequency/period request overflowed or underflowed.
    #[error("Fourier analysis window duration is not finite and positive ({duration})")]
    InvalidWindowDuration { duration: Value },
    /// The waveform does not cover the configured number of periods.
    #[error(
        "waveform duration {available} s is shorter than the required Fourier window {required} s"
    )]
    InsufficientDuration { available: Value, required: Value },
    /// The covered window does not contain enough integration points.
    #[error("Fourier analysis window contains only {samples} sample(s)")]
    InsufficientWindowSamples { samples: usize },
    /// A requested harmonic frequency overflowed.
    #[error("frequency for harmonic {harmonic} is non-finite ({frequency})")]
    NonFiniteHarmonicFrequency { harmonic: usize, frequency: Value },
    /// Numerical integration produced an unauthenticatable coefficient.
    #[error("computed {quantity} for harmonic {harmonic} is non-finite")]
    NonFiniteCoefficient {
        harmonic: usize,
        quantity: &'static str,
    },
    /// The aggregate distortion metric overflowed.
    #[error("computed total harmonic distortion is non-finite ({value})")]
    NonFiniteThd { value: Value },
    /// A public magnitude field or reference is not a valid magnitude.
    #[error("{role} must be finite and non-negative, got {value}")]
    InvalidMagnitude { role: &'static str, value: Value },
    /// A retained public THD field is malformed.
    #[error("total harmonic distortion must be finite and non-negative, got {value}")]
    InvalidThd { value: Value },
    /// A mathematically nonzero relative result cannot be represented by
    /// [`Value`].
    #[error("{quantity} is outside the representable floating-point range")]
    UnrepresentableRelativeSpectrum { quantity: &'static str },
}

//=============================================================================
// Fourier Analysis Engine
//=============================================================================

/// Fourier Analysis Engine
#[derive(Debug, Clone)]
pub struct FourierAnalysis {
    /// Configuration
    config: FourierConfig,
}

impl FourierAnalysis {
    /// Create new Fourier analysis
    pub fn new(config: FourierConfig) -> Self {
        Self { config }
    }

    /// Perform Fourier analysis on a finite sampled waveform.
    /// For a retained result with charge impulses, use
    /// [`Self::analyze_transient_output_with_abort`] to include its singular current.
    ///
    /// # Arguments
    /// * `time` - Time points
    /// * `values` - Waveform values at each time point
    ///
    /// # Returns
    /// A qualified Fourier result, or a typed error when the configuration,
    /// waveform evidence, or computed coefficients are invalid.
    pub fn analyze(&self, time: &[Value], values: &[Value]) -> Result<FourierResult, FourierError> {
        self.analyze_with_abort(time, values, &NoAbort)
    }

    /// Perform Fourier analysis with cooperative cancellation.
    pub fn analyze_with_abort(
        &self,
        time: &[Value],
        values: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        self.analyze_observation(time, values, &[], abort)
    }

    /// Transform an output column already resolved from `result` and `spec`.
    ///
    /// `values` must be the finite column produced by the shared transient
    /// output resolver for this specification. Complete current observations
    /// additionally contribute their charge impulses analytically. The window
    /// excludes impulses at its start and includes its end (`(start, end]`),
    /// so adjacent and resumed intervals count each accepted impulse once. Affine current
    /// expressions accept time-independent real coefficients; undefined
    /// impulse products and nonlinear projections return explicit errors.
    ///
    /// Results without an impulse section retain the historical sampled-only
    /// interpretation; they do not certify complete physical-current history.
    /// With an impulse section, missing/incomplete current coverage is an error.
    pub fn analyze_transient_output_with_abort(
        &self,
        netlist: Option<&crate::Netlist>,
        result: &super::transient::TransientResult,
        spec: &str,
        values: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        if abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        self.validate_configuration()?;
        // The impulse interval is the analysis window itself, `(start, stop]`,
        // so a charge step the card's window excludes is not counted and one
        // it includes is counted exactly once.
        let (start, stop) = self.window_bounds(&result.time)?;
        let impulses = impulse_observation::resolve(netlist, result, spec, (start, stop), abort)?;
        self.analyze_observation(&result.time, values, &impulses, abort)
    }

    /// Analyze a finite signal and a real, time-independent linear combination
    /// of typed singular histories. For V(a,b), pass voltage traces with weights
    /// +1 and -1. Every supplied history must cover the full sampled extent.
    /// Voltage actions retain volt-seconds and higher derivative coefficients;
    /// they are never converted into current charge or sampled voltage spikes.
    pub fn analyze_impulses_with_abort(
        &self,
        time: &[Value],
        values: &[Value],
        traces: &[(crate::ImpulseTraceRef<'_>, Value)],
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        if abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        self.validate_configuration()?;
        validate_waveform(time, values, abort)?;
        let mut terms = Vec::new();
        terms
            .try_reserve_exact(traces.len())
            .map_err(|_| FourierError::CurrentObservation {
                detail: "cannot allocate impulse contributions".into(),
            })?;
        for &(trace, weight) in traces {
            if abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            if !weight.is_finite() {
                return Err(FourierError::CurrentObservation {
                    detail: "impulse weight must be finite".into(),
                });
            }
            if !trace.complete() {
                return Err(FourierError::CurrentObservation {
                    detail: format!("signal '{trace}' has incomplete impulse history"),
                });
            }
            trace
                .validate(time[0], time[time.len() - 1])
                .map_err(|detail| FourierError::CurrentObservation { detail })?;
            terms.push(ImpulseContribution { trace, weight });
        }
        terms.sort_unstable_by_key(|term| term.trace.identity());
        let mut merged: Vec<ImpulseContribution<'_>> = Vec::new();
        merged
            .try_reserve_exact(terms.len())
            .map_err(|_| FourierError::CurrentObservation {
                detail: "cannot allocate merged impulse contributions".into(),
            })?;
        for term in terms {
            if abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            if let Some(last) = merged.last_mut()
                && last.trace.identity() == term.trace.identity()
            {
                last.weight += term.weight;
                if !last.weight.is_finite() {
                    return Err(FourierError::CurrentObservation {
                        detail: "combined impulse weight is not representable".into(),
                    });
                }
            } else {
                merged.push(term);
            }
        }
        merged.retain(|term| term.weight != 0.0);
        // Both the full waveform and the history bounds were validated above.
        self.transform(time, values, &merged, self.window_bounds(time)?, abort)
    }

    /// The window `(start, stop]` [`Self::analyze_transient_record_with_abort`] reads of a
    /// record with these facts; the rows it reads are those from the last sample before
    /// `start` through the first one after `stop`.
    pub fn record_window(&self, record: &FourierRecord) -> Result<(Value, Value), FourierError> {
        self.validate_configuration()?;
        if let Some(error @ FourierError::LengthMismatch { .. }) = &record.error {
            return Err(error.clone());
        }
        // As [`Self::analyze_transient_output_with_abort`] reads it: the window over the
        // record's time, and then the record's samples.
        let bounds = if record.count == 0 {
            self.window_bounds(&[])
        } else {
            self.window_between(record.first, record.last)
        }?;
        record.check()?;
        Ok(bounds)
    }

    /// [`Self::analyze_transient_output_with_abort`] of a record the caller holds only part
    /// of: `record` gives what the transform reads of the whole one (its validity and its
    /// first and last time), and `window` and `values` hold its rows from the last sample
    /// before [`Self::record_window`]'s start through the first one after its stop, or all of
    /// them. The result is the one the whole record gives. `window` carries no impulses.
    pub fn analyze_transient_record_with_abort(
        &self,
        record: &FourierRecord,
        window: &super::transient::TransientResult,
        values: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        if abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        let bounds = self.record_window(record)?;
        // These rows can be read separately from the qualifying pass.
        // Validate them before binary search and never integrate a shorter
        // window as though it covered the requested number of periods.
        validate_waveform(&window.time, values, abort)?;
        let first = window.time[0];
        let last = window.time[window.time.len() - 1];
        if first > bounds.0 || last < bounds.1 {
            return Err(FourierError::InsufficientDuration {
                available: (last.min(bounds.1) - first.max(bounds.0)).max(0.0),
                required: bounds.1 - bounds.0,
            });
        }
        if window.voltage_impulses.is_some() || window.current_impulses.is_some() {
            return Err(FourierError::CurrentObservation {
                detail: "a window of a record is read without its impulses".into(),
            });
        }
        self.transform(&window.time, values, &[], bounds, abort)
    }

    fn analyze_observation(
        &self,
        time: &[Value],
        values: &[Value],
        impulses: &[ImpulseContribution<'_>],
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        if abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        self.validate_configuration()?;
        validate_waveform(time, values, abort)?;

        let bounds = self.window_bounds(time)?;
        self.transform(time, values, impulses, bounds, abort)
    }

    /// The spectrum over `(t_start, t_stop]` of a record whose rows around that window are
    /// `time` and `values`.
    fn transform(
        &self,
        time: &[Value],
        values: &[Value],
        impulses: &[ImpulseContribution<'_>],
        (t_start, t_stop): (Value, Value),
        abort: &dyn AbortSignal,
    ) -> Result<FourierResult, FourierError> {
        // Retain an exact-period window. When either edge lies between
        // samples, interpolate the boundary instead of silently lengthening
        // or shortening the integration interval and biasing every
        // coefficient.
        let (window_time, window_values, offset) =
            exact_window(time, values, t_start, t_stop, abort)?;

        let highest_frequency = self.config.num_harmonics as Value * self.config.fundamental_freq;
        if !highest_frequency.is_finite() {
            return Err(FourierError::NonFiniteHarmonicFrequency {
                harmonic: self.config.num_harmonics,
                frequency: highest_frequency,
            });
        }
        // A step longer than an eighth of the highest harmonic's period leaves
        // that harmonic to the interpolation rule rather than to the samples.
        // Every simulator computes it anyway, and so does this; Spectre warns.
        let maximum_interval = 0.125 / highest_frequency;
        let largest_interval = window_time
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold(0.0, Value::max);
        if largest_interval > maximum_interval * (1.0 + 16.0 * Value::EPSILON) {
            log::warn!(
                "[four.coarse] .FOUR {}: the transient's samples are up to {} apart, longer than an \
                 eighth of harmonic {}'s period, so its harmonics read the interpolation between \
                 samples; a Step time of {} or less samples it finely enough",
                engineering(self.config.fundamental_freq, "Hz"),
                engineering(largest_interval, "s"),
                self.config.num_harmonics,
                engineering(maximum_interval, "s")
            );
        }

        // Compute Fourier coefficients using DFT
        let harmonic_count =
            self.config
                .num_harmonics
                .checked_add(1)
                .ok_or(FourierError::HarmonicCapacity {
                    num_harmonics: self.config.num_harmonics,
                })?;
        let mut harmonics = Vec::new();
        harmonics.try_reserve_exact(harmonic_count).map_err(|_| {
            FourierError::HarmonicCapacity {
                num_harmonics: self.config.num_harmonics,
            }
        })?;

        let duration = window_time[window_time.len() - 1] - window_time[0];
        let grid;
        let quadrature = match self.config.method {
            FourierMethod::Interpolant => {
                FourierQuadrature::new(&window_time, &window_values, duration, abort)?
                    .with_rule(QuadratureRule::Interpolant)
            }
            method => {
                let points = FOURIER_GRID_POINTS_PER_PERIOD
                    .checked_mul(self.config.num_periods)
                    .ok_or(FourierError::WindowCapacity {
                        samples: usize::MAX,
                    })?;
                grid = uniform_grid(
                    method,
                    (time, values),
                    (&window_time, &window_values),
                    offset,
                    points,
                    abort,
                )?;
                FourierQuadrature::new(&grid.0, &grid.1, duration, abort)?
                    .on_uniform_grid(t_start, t_stop)
            }
        };
        let mut signal_level: Value = 0.;
        for n in 0..=self.config.num_harmonics {
            if abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            let freq = n as f64 * self.config.fundamental_freq;
            if !freq.is_finite() {
                return Err(FourierError::NonFiniteHarmonicFrequency {
                    harmonic: n,
                    frequency: freq,
                });
            }
            // A constant contributes only to DC and to the exact DC aliases
            // of the fixed-size ngspice and Xyce grids.
            let constant = if n == 0
                || (self.config.method != FourierMethod::Interpolant
                    && n.is_multiple_of(FOURIER_GRID_POINTS_PER_PERIOD))
            {
                offset
            } else {
                0.0
            };
            let ((mag, phase), level) =
                quadrature.component_with_impulses(freq, n, constant, impulses, abort)?;
            if n <= 1 {
                signal_level = signal_level.max(level);
            }

            harmonics.push(HarmonicComponent {
                harmonic_number: n,
                frequency: freq,
                magnitude: mag,
                phase,
            });
        }

        // Calculate THD
        let dc = harmonics[0].magnitude;
        let fundamental = harmonics.get(1).map(|h| h.magnitude).unwrap_or(0.0);

        let mut harmonic_norm: Value = 0.0;
        for (index, harmonic) in harmonics.iter().enumerate().skip(2) {
            if index.is_multiple_of(256) && abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            harmonic_norm = harmonic_norm.hypot(harmonic.magnitude);
        }

        // A large DC term removed before the transform cannot leak into
        // the fundamental. Conversely a tone outside the requested bins
        // can leave roundoff even when all reported coefficients are tiny.
        let scale = harmonic_norm.max(signal_level).max(fundamental);
        let thd = if !resolved_fundamental(fundamental, scale, quadrature.time.len()) {
            None
        } else {
            let value = relative_percent(harmonic_norm, fundamental);
            if !value.is_finite() {
                return Err(FourierError::NonFiniteThd { value });
            }
            Some(value)
        };

        Ok(FourierResult {
            fundamental_freq: self.config.fundamental_freq,
            dc_component: dc,
            harmonics,
            thd,
        })
    }

    /// The `[t0, t1]` interval this configuration asks to integrate over.
    ///
    /// `t1` is the authored window end or, when the card states none, the last
    /// accepted time; `t0` is `t1` less the configured whole number of
    /// fundamental periods. Both ends are qualified against the record and
    /// against an authored earliest start before a single sample is read, so a
    /// window the deck cannot have meant is refused by name rather than
    /// quietly replaced by a shorter one.
    fn window_bounds(&self, time: &[Value]) -> Result<(Value, Value), FourierError> {
        // Find analysis window (last periods of waveform)
        let window_duration = self.config.window_duration();
        if !window_duration.is_finite() || window_duration <= 0.0 {
            return Err(FourierError::InvalidWindowDuration {
                duration: window_duration,
            });
        }
        let first = time.first().copied().ok_or(FourierError::EmptyWaveform)?;
        let record_end = time.last().copied().ok_or(FourierError::EmptyWaveform)?;
        self.window_between(first, record_end)
    }

    /// [`Self::window_bounds`] of a record from `first` to `record_end`.
    fn window_between(
        &self,
        first: Value,
        record_end: Value,
    ) -> Result<(Value, Value), FourierError> {
        let window_duration = self.config.window_duration();
        if !window_duration.is_finite() || window_duration <= 0.0 {
            return Err(FourierError::InvalidWindowDuration {
                duration: window_duration,
            });
        }
        let t_end = match self.config.window_stop {
            None => record_end,
            Some(stop) => {
                // An authored end one rounding step past the record's own last
                // time is that time: a deck writing `TO=5m` beside `.TRAN … 5m`
                // asks for the record it produced, not for a refusal.
                let tolerance = 64.0
                    * Value::EPSILON
                    * stop.abs().max(record_end.abs()).max(Value::MIN_POSITIVE);
                if !stop.is_finite() || stop <= first || stop > record_end + tolerance {
                    return Err(FourierError::WindowStopOutsideRecord {
                        stop,
                        record_start: first,
                        record_end,
                    });
                }
                stop.min(record_end)
            }
        };
        let available_duration = t_end - first;
        if !available_duration.is_finite() || available_duration <= 0.0 {
            return Err(FourierError::InvalidTimeSpan {
                start: first,
                end: t_end,
            });
        }
        let duration_tolerance = 64.0
            * Value::EPSILON
            * available_duration
                .max(window_duration)
                .max(Value::MIN_POSITIVE);
        if available_duration + duration_tolerance < window_duration {
            return Err(FourierError::InsufficientDuration {
                available: available_duration,
                required: window_duration,
            });
        }
        let t_start = if available_duration <= window_duration {
            first
        } else {
            t_end - window_duration
        };
        if let Some(earliest) = self.config.earliest_start {
            // Subtracting a long period from TO can erase significant digits
            // of a small FROM. Conversely a large absolute clock should
            // never admit a shorter window. Compare durations on a miss.
            let tolerance = 64.0 * Value::EPSILON * window_duration.max(Value::MIN_POSITIVE);
            if !earliest.is_finite()
                || (t_start < earliest && t_end - earliest + tolerance < window_duration)
            {
                return Err(FourierError::WindowStartsBeforeEarliestStart {
                    start: t_start,
                    earliest,
                });
            }
        }
        Ok((t_start, t_end))
    }

    fn validate_configuration(&self) -> Result<(), FourierError> {
        self.config.validate()
    }
}

/// One qualified waveform and normalization window shared by transient FOUR
/// and retained PSS spectra. Scaling precedes integration, so finite results
/// do not depend on the physical units of time or voltage.
pub(crate) struct FourierQuadrature<'a> {
    time: &'a [Value],
    values: &'a [Value],
    duration: Value,
    scale: Value,
    rule: QuadratureRule,
    /// Impulses use the physical window (start, end], even when the
    /// resampling grid uses local offsets too fine for the absolute clock.
    start: Value,
    end: Value,
    /// Each knot's correction in seconds, beside its trapezoid share, under
    /// [`QuadratureRule::SmoothCubics`].
    corrections: Vec<Value>,
}

/// How a [`FourierQuadrature`] weighs its samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuadratureRule {
    /// The trapezoidal rule on the samples.
    Trapezoid,
    /// The exact integral of the samples' piecewise-linear interpolant.
    Interpolant,
    /// Equal weights on a grid of equally spaced samples from the window
    /// start, its end excluded: a DFT.
    Uniform,
    /// The trapezoidal rule with each step corrected to the integral of the
    /// cubics through it and its neighbours on either side, each weighed by
    /// how smoothly it runs: fourth order on a smooth periodic waveform over
    /// an uneven grid, and a corner beside a step is read from the step's
    /// smooth side wherever the grid leaves one. A cubic that would reach
    /// past knots bunched to one side is left out, and a step with none
    /// keeps the trapezoid.
    SmoothCubics,
}

impl<'a> FourierQuadrature<'a> {
    pub(crate) fn new(
        time: &'a [Value],
        values: &'a [Value],
        duration: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Self, FourierError> {
        let scale = validate_waveform(time, values, abort)?;
        if !duration.is_finite() || duration <= 0.0 {
            return Err(FourierError::InvalidWindowDuration { duration });
        }
        let span = time[time.len() - 1] - time[0];
        if !span.is_finite() || span <= 0.0 {
            return Err(FourierError::InvalidTimeSpan {
                start: time[0],
                end: time[time.len() - 1],
            });
        }
        Ok(Self {
            time,
            values,
            duration,
            // Normalized trapezoidal weights already bound the sum of
            // physical contributions over a complete period. Scale small
            // signals up to preserve subnormal coefficients, but do not
            // divide large signals down: that could erase a tiny DC term
            // between exactly canceling large samples.
            scale: scale.min(1.0),
            rule: QuadratureRule::Trapezoid,
            start: time[0],
            end: time[time.len() - 1],
            corrections: Vec::new(),
        })
    }

    /// The quadrature of samples that span one whole period of a periodic
    /// waveform, the last a period after the first: on an uneven grid, each
    /// step integrates the cubics through it and its neighbours, weighed by
    /// how smoothly each runs; an even grid keeps the trapezoid, which a
    /// periodic waveform already meets to rounding there.
    pub(crate) fn periodic(
        time: &'a [Value],
        values: &'a [Value],
        duration: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Self, FourierError> {
        let mut quadrature = Self::new(time, values, duration, abort)?;
        let last = time.len() - 1;
        let span = time[last] - time[0];
        // Rounding alone parts the steps of an even grid by a few ulps of
        // the period, and leaves its span a few ulps from it.
        let rounding = 16.0 * Value::EPSILON * duration;
        let uneven = time
            .windows(3)
            .any(|knots| ((knots[2] - knots[1]) - (knots[1] - knots[0])).abs() > rounding);
        let increasing = time.windows(2).all(|pair| pair[1] > pair[0]);
        let finite = values.iter().all(|value| value.is_finite());
        // Six knots of the periodic extension around a step must be distinct.
        if last < 6 || (span - duration).abs() > rounding || !uneven || !increasing || !finite {
            return Ok(quadrature);
        }
        let knots = last as isize;
        // Knot `k` of the periodic extension is sample `k mod last`, a whole
        // number of periods on; every harmonic of the period takes the same
        // phase at both. The time between two knots is read off samples
        // beside each, so that a step far below the period's rounding keeps
        // its length across the seam.
        let between = |from: isize, to: isize| -> Value {
            let (i, j) = (
                from.rem_euclid(knots) as usize,
                to.rem_euclid(knots) as usize,
            );
            match to.div_euclid(knots) - from.div_euclid(knots) {
                0 => time[j] - time[i],
                1 => (time[j] - time[0]) + (time[last] - time[i]),
                -1 => -((time[i] - time[0]) + (time[last] - time[j])),
                wraps => (time[j] - time[i]) + wraps as Value * span,
            }
        };
        let mut corrections = vec![0.0; time.len()];
        for step in 0..last {
            if step.is_multiple_of(256) && abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            let step = step as isize;
            // Knots `step - 2 ..= step + 3`, timed from the step's start.
            let index: [usize; 6] =
                std::array::from_fn(|m| (step - 2 + m as isize).rem_euclid(knots) as usize);
            let at: [Value; 6] = std::array::from_fn(|m| between(step, step - 2 + m as isize));
            let h = at[3];
            // Each cubic through the step and two more of these knots, and
            // its third divided difference: how far the samples stray from
            // the quadratics the step's neighbours would read.
            let third = |first: usize| -> Value {
                let mut table: [Value; 4] = std::array::from_fn(|m| values[index[first + m]]);
                for order in 1..4 {
                    for m in 0..4 - order {
                        table[m] =
                            (table[m + 1] - table[m]) / (at[first + m + order] - at[first + m]);
                    }
                }
                table[0].abs()
            };
            // Each cubic's correction to the trapezoid's weights on its
            // knots: two Gauss points meet a cubic's integral over the step
            // exactly. A cubic whose correction outweighs the step itself
            // reads it by reaching past knots bunched on one side, and is
            // left out.
            let offset = h / (2.0 * Value::sqrt(3.0));
            let gauss = [0.5 * h - offset, 0.5 * h + offset];
            let cubics: [Option<(Value, [Value; 4])>; 3] = std::array::from_fn(|first| {
                let weights: [Value; 4] = std::array::from_fn(|k| {
                    let m = first + k;
                    let basis = |point: Value| {
                        (first..first + 4)
                            .filter(|&other| other != m)
                            .map(|other| (point - at[other]) / (at[m] - at[other]))
                            .product::<Value>()
                    };
                    let trapezoid = if m == 2 || m == 3 { 0.5 * h } else { 0.0 };
                    0.5 * h * (basis(gauss[0]) + basis(gauss[1])) - trapezoid
                });
                let size: Value = weights.iter().map(|weight| weight.abs()).sum();
                (size <= h).then(|| (third(first), weights))
            });
            // The smoother a cubic, the more it counts; one across a corner
            // that a smoother one avoids counts for almost nothing. Equally
            // smooth cubics count alike. With none left, or none smooth
            // enough to tell, the step keeps the trapezoid.
            let smoothest = cubics
                .iter()
                .flatten()
                .map(|&(rough, _)| rough)
                .fold(Value::INFINITY, Value::min);
            if !smoothest.is_finite() {
                continue;
            }
            let share = |rough: Value| {
                if rough == smoothest {
                    1.0
                } else {
                    (smoothest / rough).powi(4)
                }
            };
            let total: Value = cubics
                .iter()
                .flatten()
                .map(|&(rough, _)| share(rough))
                .sum();
            for (first, cubic) in cubics.iter().enumerate() {
                let Some((rough, weights)) = cubic else {
                    continue;
                };
                let part = share(*rough) / total;
                for (k, weight) in weights.iter().enumerate() {
                    corrections[index[first + k]] += part * weight;
                }
            }
        }
        quadrature.corrections = corrections;
        quadrature.rule = QuadratureRule::SmoothCubics;
        Ok(quadrature)
    }

    fn with_rule(mut self, rule: QuadratureRule) -> Self {
        self.rule = rule;
        self
    }

    fn on_uniform_grid(mut self, start: Value, end: Value) -> Self {
        self.rule = QuadratureRule::Uniform;
        self.start = start;
        self.end = end;
        self
    }

    /// Signed DC or physical peak magnitude and cosine-referenced phase.
    pub(crate) fn component(
        &self,
        frequency: Value,
        harmonic: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(Value, Value), FourierError> {
        self.component_with_impulses(frequency, harmonic, 0.0, &[], abort)
            .map(|(component, _)| component)
    }

    fn component_with_impulses(
        &self,
        frequency: Value,
        harmonic: usize,
        constant: Value,
        impulses: &[ImpulseContribution<'_>],
        abort: &dyn AbortSignal,
    ) -> Result<((Value, Value), Value), FourierError> {
        let cycles = harmonic_cycles(frequency, self.duration, harmonic, abort)?;
        // Normalize finite and singular contributions together. Choosing a
        // scale from the finite waveform alone can overflow a valid charge
        // contribution when that waveform is tiny or identically zero.
        let mut scale = self.scale.max(constant.abs().min(1.0));
        for term in impulses {
            for (index, point) in term.trace.points().enumerate() {
                if index.is_multiple_of(256) && abort.is_aborted() {
                    return Err(FourierError::Aborted);
                }
                if point.time <= self.start || point.time > self.end {
                    continue;
                }
                let rate = crate::numerics::scaled_exp_product(
                    &[point.coefficient, term.weight],
                    &[self.duration],
                    0.0,
                );
                ensure_finite_coefficient(rate, harmonic, "impulse charge per period")?;
                if rate == 0.0 && point.coefficient != 0.0 && term.weight != 0.0 {
                    return Err(FourierError::CurrentObservation {
                        detail: "impulse charge per period is below the representable range".into(),
                    });
                }
                scale = scale.max(rate.abs().min(1.0));
            }
            for (index, point) in term.trace.derivatives().iter().enumerate() {
                if index.is_multiple_of(256) && abort.is_aborted() {
                    return Err(FourierError::Aborted);
                }
                if point.time <= self.start || point.time > self.end {
                    continue;
                }
                let rate = point
                    .periodic_rate(frequency, term.weight, self.duration, 1.0)
                    .map_err(|detail| FourierError::CurrentObservation { detail })?;
                scale = scale.max(rate.abs().min(1.0));
            }
        }
        if scale == 0.0 {
            return Ok(((0.0, 0.0), 0.0));
        }
        // Accumulate absolute knot areas on the DC pass. Weighting them
        // by duration keeps a narrow spike from hiding a resolved tone.
        let mut level = 0.;
        let mut cosine_integral = constant / scale;
        let mut cosine_correction = 0.0;
        let mut sine_integral = 0.0;
        let mut sine_correction = 0.0;
        let impulse_phase = |time: Value| trapezoid_phase(time, self.start, self.duration, cycles);
        // The interpolant's DC term is the trapezoidal one; its harmonics are
        // integrated step by step.
        let samples = if self.rule == QuadratureRule::Interpolant && harmonic != 0 {
            self.add_interpolant(
                cycles,
                scale,
                (&mut cosine_integral, &mut cosine_correction),
                (&mut sine_integral, &mut sine_correction),
                abort,
            )?;
            0
        } else {
            self.time.len()
        };
        for index in 0..samples {
            if index.is_multiple_of(256) && abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            let sample = self.knot_sample(index, scale);
            let (cosine, sine) = if harmonic == 0 {
                level += sample.abs();
                (1.0, 0.0)
            } else {
                let (sine, cosine) =
                    trapezoid_phase(self.time[index], self.time[0], self.duration, cycles)
                        .sin_cos();
                (cosine, sine)
            };
            // Accumulate each knot's contribution separately. Averaging a
            // tiny sample with its large neighbor would discard it before
            // compensation ever sees the term.
            compensated_add(
                &mut cosine_integral,
                &mut cosine_correction,
                sample * cosine,
            );
            if harmonic != 0 {
                compensated_add(&mut sine_integral, &mut sine_correction, sample * sine);
            }
        }
        for term in impulses {
            for (index, point) in term.trace.points().enumerate() {
                if index.is_multiple_of(256) && abort.is_aborted() {
                    return Err(FourierError::Aborted);
                }
                if point.time <= self.start || point.time > self.end {
                    continue;
                }
                let sample = crate::numerics::scaled_exp_product(
                    &[point.coefficient, term.weight],
                    &[self.duration, scale],
                    0.0,
                );
                let (cosine, sine) = if harmonic == 0 {
                    level += sample.abs();
                    (1.0, 0.0)
                } else {
                    let (sine, cosine) = impulse_phase(point.time).sin_cos();
                    (cosine, sine)
                };
                compensated_add(
                    &mut cosine_integral,
                    &mut cosine_correction,
                    sample * cosine,
                );
                if harmonic != 0 {
                    compensated_add(&mut sine_integral, &mut sine_correction, sample * sine);
                }
            }
            if harmonic != 0 {
                for (index, point) in term.trace.derivatives().iter().enumerate() {
                    if index.is_multiple_of(256) && abort.is_aborted() {
                        return Err(FourierError::Aborted);
                    }
                    if point.time <= self.start || point.time > self.end {
                        continue;
                    }
                    let sample = point
                        .periodic_rate(frequency, term.weight, self.duration, scale)
                        .map_err(|detail| FourierError::CurrentObservation { detail })?;
                    if harmonic == 1 {
                        level += sample.abs();
                    }
                    let (sine, cosine) = impulse_phase(point.time).sin_cos();
                    // (-1)^n times the n-th derivative of the real Fourier
                    // basis. Integer quarter turns preserve exact axis zeros.
                    let (cosine, sine) = match point.order % 4 {
                        0 => (cosine, sine),
                        1 => (sine, -cosine),
                        2 => (-cosine, -sine),
                        _ => (-sine, cosine),
                    };
                    compensated_add(
                        &mut cosine_integral,
                        &mut cosine_correction,
                        sample * cosine,
                    );
                    compensated_add(&mut sine_integral, &mut sine_correction, sample * sine);
                }
            }
        }
        let component = finish_component(
            harmonic,
            (cosine_integral, cosine_correction),
            (sine_integral, sine_correction),
            scale,
        )?;
        Ok((component, level * scale))
    }

    /// Knot `index`'s weighted share of the period's integral, its value
    /// taken at `scale`: the trapezoid weighs it by half the span between
    /// its neighbours, a uniform grid by one step.
    fn knot_sample(&self, index: usize, scale: Value) -> Value {
        let value = self.values[index] / scale;
        if self.rule == QuadratureRule::Uniform {
            self.weighted_sample(value, self.duration / self.time.len() as Value)
        } else {
            let before = index.saturating_sub(1);
            let after = (index + 1).min(self.time.len() - 1);
            let span = self.time[after] - self.time[before];
            match self.corrections.get(index) {
                Some(&correction) => self.weighted_sample(value, 0.5 * span + correction),
                None => self.weighted_sample(0.5 * value, span),
            }
        }
    }

    /// Add the exact integral of the piecewise-linear interpolant times the
    /// harmonic's cosine and sine over each step: on a step of `h` seconds
    /// and `phi` radians from `v0` to `v1`, `h e^{-j theta0} (v0 (I0 - I1) +
    /// v1 I1)` with `Ik = int_0^1 s^k e^{-j phi s} ds`.
    fn add_interpolant(
        &self,
        cycles: Value,
        scale: Value,
        cosine: (&mut Value, &mut Value),
        sine: (&mut Value, &mut Value),
        abort: &dyn AbortSignal,
    ) -> Result<(), FourierError> {
        let (cosine_integral, cosine_correction) = cosine;
        let (sine_integral, sine_correction) = sine;
        for index in 0..self.time.len() - 1 {
            if index.is_multiple_of(256) && abort.is_aborted() {
                return Err(FourierError::Aborted);
            }
            let start = self.time[index];
            let span = self.time[index + 1] - start;
            let turns = ((start - self.time[0]) / self.duration) * cycles;
            let theta = std::f64::consts::TAU * turns.fract();
            let phi = std::f64::consts::TAU * (span / self.duration) * cycles;
            let ((i0_re, i0_im), (i1_re, i1_im)) = linear_basis_moments(phi);
            let v0 = self.values[index] / scale;
            let v1 = self.values[index + 1] / scale;
            let weight_re = v0 * (i0_re - i1_re) + v1 * i1_re;
            let weight_im = v0 * (i0_im - i1_im) + v1 * i1_im;
            // The step's integral of v e^{-j omega t} is its weight turned by
            // e^{-j theta0}; the cosine integral is the real part, the sine
            // integral minus the imaginary part.
            let (sin_theta, cos_theta) = theta.sin_cos();
            let real = weight_re * cos_theta + weight_im * sin_theta;
            let imaginary = weight_im * cos_theta - weight_re * sin_theta;
            compensated_add(
                cosine_integral,
                cosine_correction,
                self.weighted_sample(real, span),
            );
            compensated_add(
                sine_integral,
                sine_correction,
                self.weighted_sample(-imaginary, span),
            );
        }
        Ok(())
    }

    fn weighted_sample(&self, value: Value, span: Value) -> Value {
        let weight = span / self.duration;
        if weight.is_normal() {
            return value * weight;
        }
        // A subnormal (or zero) duration ratio may lose significant bits
        // even when the final physical contribution is normal. Reorder the
        // same product/quotient using a normal intermediate when available.
        let area = value * span;
        if area.is_normal() {
            return area / self.duration;
        }
        let normalized = value / self.duration;
        if normalized.is_normal() {
            return normalized * span;
        }
        value * weight
    }
}

/// The cycles harmonic `harmonic` at `frequency` turns through in a window of
/// `duration`, refusing a frequency or count that is not finite.
fn harmonic_cycles(
    frequency: Value,
    duration: Value,
    harmonic: usize,
    abort: &dyn AbortSignal,
) -> Result<Value, FourierError> {
    if abort.is_aborted() {
        return Err(FourierError::Aborted);
    }
    let cycles = frequency * duration;
    if !frequency.is_finite() || !cycles.is_finite() {
        return Err(FourierError::NonFiniteHarmonicFrequency {
            harmonic,
            frequency,
        });
    }
    Ok(cycles)
}

/// The phase in radians at `time` of a harmonic that turns `cycles` times in
/// the window of `duration` from `start`.
fn trapezoid_phase(time: Value, start: Value, duration: Value, cycles: Value) -> Value {
    // Form dimensionless cycles before radians. `TAU * frequency` can
    // overflow even when the frequency and phase are finite.
    let turns = ((time - start) / duration) * cycles;
    std::f64::consts::TAU * turns.fract()
}

/// A harmonic's signed DC or physical peak magnitude and cosine-referenced
/// phase in degrees, from its compensated cosine and sine integrals taken at
/// `scale`.
fn finish_component(
    harmonic: usize,
    (cosine_integral, cosine_correction): (Value, Value),
    (sine_integral, sine_correction): (Value, Value),
    scale: Value,
) -> Result<(Value, Value), FourierError> {
    if harmonic == 0 {
        let dc = (cosine_integral + cosine_correction) * scale;
        ensure_finite_coefficient(dc, harmonic, "DC component")?;
        return Ok((dc, 0.0));
    }
    let a_n = 2.0 * (cosine_integral + cosine_correction);
    let b_n = 2.0 * (sine_integral + sine_correction);
    let magnitude = a_n.hypot(b_n) * scale;
    let phase = (-b_n).atan2(a_n) * 180.0 / PI;
    ensure_finite_coefficient(magnitude, harmonic, "magnitude")?;
    ensure_finite_coefficient(phase, harmonic, "phase")?;

    Ok((magnitude, phase))
}

/// Each waveform's [`FourierQuadrature::component`] at every harmonic of one
/// shared grid, indexed `[waveform][harmonic]`, or the first error that
/// waveform meets in harmonic order.
pub(crate) type SharedGridComponents = Vec<Result<Vec<(Value, Value)>, FourierError>>;

/// One waveform of a shared grid, ready to integrate: its quadrature scale
/// and each knot's weighted sample at that scale.
struct SharedGridWaveform {
    scale: Value,
    samples: Vec<Value>,
}

/// The trapezoidal components of several waveforms sampled at the same
/// instants `time` over a period of `duration` seconds, at harmonics
/// `0..=harmonics` of `fundamental` hertz: for each waveform, bit for bit
/// what [`FourierQuadrature::component`] gives it at
/// `harmonic as Value * fundamental`, harmonic by harmonic, or the first
/// error it meets in that order.
///
/// A harmonic's phase at an instant is the same for every waveform on the
/// grid, so it is formed once per harmonic and instant rather than once more
/// for each waveform, and a knot's weighted sample is formed once per
/// waveform rather than once per harmonic. Harmonics are independent, so they
/// spread over the worker pool where there is one; each waveform's sums at
/// one harmonic still run over its knots in order on one thread, so neither
/// the sharing nor the threads move a bit.
pub(crate) fn shared_grid_components(
    time: &[Value],
    waveforms: &[&[Value]],
    duration: Value,
    fundamental: Value,
    harmonics: usize,
    abort: &dyn AbortSignal,
) -> SharedGridComponents {
    let prepared: Vec<Result<SharedGridWaveform, FourierError>> = waveforms
        .iter()
        .map(|values| {
            let quadrature = FourierQuadrature::new(time, values, duration, abort)?;
            let scale = quadrature.scale;
            // A zero scale makes every component zero, as `component`
            // returns it, so its samples are never read.
            let samples = if scale == 0.0 {
                Vec::new()
            } else {
                (0..time.len())
                    .map(|index| quadrature.knot_sample(index, scale))
                    .collect()
            };
            Ok(SharedGridWaveform { scale, samples })
        })
        .collect();
    let harmonic = |harmonic: usize, basis: &mut Vec<(Value, Value)>| {
        shared_grid_harmonic(
            time,
            &prepared,
            duration,
            harmonic as Value * fundamental,
            harmonic,
            basis,
            abort,
        )
    };
    #[cfg(feature = "parallel")]
    let by_harmonic: Vec<Vec<Result<(Value, Value), FourierError>>> = {
        use rayon::prelude::*;
        (0..=harmonics)
            .into_par_iter()
            .map_init(Vec::new, |basis, index| harmonic(index, basis))
            .collect()
    };
    #[cfg(not(feature = "parallel"))]
    let by_harmonic: Vec<Vec<Result<(Value, Value), FourierError>>> = {
        let mut basis = Vec::new();
        (0..=harmonics)
            .map(|index| harmonic(index, &mut basis))
            .collect()
    };
    prepared
        .into_iter()
        .enumerate()
        .map(|(waveform, prepared)| {
            prepared?;
            by_harmonic
                .iter()
                .map(|components| components[waveform].clone())
                .collect()
        })
        .collect()
}

/// Every prepared waveform's component at one harmonic of `frequency` hertz,
/// each as [`FourierQuadrature::component`] forms it, reading the harmonic's
/// cosine and sine at each instant from `basis`, which this fills.
fn shared_grid_harmonic(
    time: &[Value],
    prepared: &[Result<SharedGridWaveform, FourierError>],
    duration: Value,
    frequency: Value,
    harmonic: usize,
    basis: &mut Vec<(Value, Value)>,
    abort: &dyn AbortSignal,
) -> Vec<Result<(Value, Value), FourierError>> {
    let cycles = match harmonic_cycles(frequency, duration, harmonic, abort) {
        Ok(cycles) => cycles,
        Err(error) => return vec![Err(error); prepared.len()],
    };
    if harmonic != 0 {
        basis.clear();
        basis.extend(time.iter().map(|&instant| {
            let (sine, cosine) = trapezoid_phase(instant, time[0], duration, cycles).sin_cos();
            (cosine, sine)
        }));
    }
    prepared
        .iter()
        .map(|waveform| {
            // A waveform that could not be prepared reports its own error.
            let Ok(SharedGridWaveform { scale, samples }) = waveform else {
                return Ok((0.0, 0.0));
            };
            if *scale == 0.0 {
                return Ok((0.0, 0.0));
            }
            let mut cosine_integral = 0.0;
            let mut cosine_correction = 0.0;
            let mut sine_integral = 0.0;
            let mut sine_correction = 0.0;
            for (index, &sample) in samples.iter().enumerate() {
                let (cosine, sine) = if harmonic == 0 {
                    (1.0, 0.0)
                } else {
                    basis[index]
                };
                compensated_add(
                    &mut cosine_integral,
                    &mut cosine_correction,
                    sample * cosine,
                );
                if harmonic != 0 {
                    compensated_add(&mut sine_integral, &mut sine_correction, sample * sine);
                }
            }
            finish_component(
                harmonic,
                (cosine_integral, cosine_correction),
                (sine_integral, sine_correction),
                *scale,
            )
        })
        .collect()
}

/// `int_0^1 e^{-j phi s} ds` and `int_0^1 s e^{-j phi s} ds` as `(re, im)`
/// pairs: their power series below a radian, where the closed forms cancel,
/// and the closed forms above.
fn linear_basis_moments(phi: Value) -> ((Value, Value), (Value, Value)) {
    if phi.abs() < 1.0 {
        // Split the real and imaginary parts of both moments into even
        // powers of phi. The first omitted term is at most 1/19! on this
        // interval. Evaluate the four series together without divisions.
        const COEFFICIENTS: [[Value; 4]; 9] = {
            let mut terms = [[0.0; 4]; 9];
            let mut k = 0;
            let mut factorial = 1.0;
            while k < terms.len() {
                let n = (2 * k) as Value;
                let odd = factorial * (n + 1.0);
                let next = odd * (n + 2.0);
                terms[k] = [
                    1.0 / odd,
                    1.0 / next,
                    1.0 / (factorial * (n + 2.0)),
                    1.0 / (odd * (n + 3.0)),
                ];
                factorial = next;
                k += 1;
            }
            terms
        };
        let x = -phi * phi;
        let mut result = COEFFICIENTS[8];
        for row in COEFFICIENTS[..8].iter().rev() {
            for (value, &coefficient) in result.iter_mut().zip(row) {
                *value = *value * x + coefficient;
            }
        }
        let [a, b, c, d] = result;
        return ((a, -phi * b), (c, -phi * d));
    }
    let (sin_phi, cos_phi) = phi.sin_cos();
    let half = (0.5 * phi).sin();
    let phi2 = phi * phi;
    (
        (sin_phi / phi, -2.0 * half * half / phi),
        (
            (cos_phi + phi * sin_phi - 1.0) / phi2,
            (phi * cos_phi - sin_phi) / phi2,
        ),
    )
}

/// The window resampled onto `points` equally spaced times from its start,
/// its end excluded, the way ngspice (linearly, from the window's own
/// samples) or Xyce (by a natural cubic spline from the last raw sample at or
/// before the start) does.
fn uniform_grid(
    method: FourierMethod,
    (time, values): (&[Value], &[Value]),
    (window_time, window_values): (&[Value], &[Value]),
    offset: Value,
    points: usize,
    abort: &dyn AbortSignal,
) -> Result<(Vec<Value>, Vec<Value>), FourierError> {
    let start = window_time[0];
    let stop = window_time[window_time.len() - 1];
    let step = (stop - start) / points as Value;
    let mut grid_time = Vec::new();
    grid_time
        .try_reserve_exact(points)
        .map_err(|_| FourierError::WindowCapacity { samples: points })?;
    // Return offsets. Adding a small pitch to a late start can round
    // successive grid points to the same instant and bias the phase.
    grid_time.extend((0..points).map(|index| index as Value * step));
    let spline = match method {
        FourierMethod::SplineGrid => {
            let first = time
                .partition_point(|&sample| sample <= start)
                .saturating_sub(1);
            let last = time
                .partition_point(|&sample| sample < stop)
                .min(time.len() - 1);
            natural_spline_grid(
                &time[first..=last],
                &values[first..=last],
                offset,
                start,
                step,
                points,
            )
        }
        FourierMethod::Interpolant | FourierMethod::LinearGrid => None,
    };
    if let Some(grid_values) = spline {
        return Ok((grid_time, grid_values));
    }
    // ngspice's linear interpolation, and a spline's through two samples.
    let mut grid_values = Vec::new();
    grid_values
        .try_reserve_exact(points)
        .map_err(|_| FourierError::WindowCapacity { samples: points })?;
    let mut segment = 0;
    for (index, &at) in grid_time.iter().enumerate() {
        if index.is_multiple_of(256) && abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        while segment + 2 < window_time.len() && window_time[segment + 1] - start <= at {
            segment += 1;
        }
        let (t0, t1) = (window_time[segment], window_time[segment + 1]);
        let (v0, v1) = (window_values[segment], window_values[segment + 1]);
        grid_values.push(crate::numerics::interpolate_segment(
            (t0 - start, v0),
            (t1 - start, v1),
            at,
        ));
    }
    Ok((grid_time, grid_values))
}

/// A power of two with finite normal reciprocal for scaling the
/// spline and DFT. Ordinary waveforms retain their original rounding.
pub(crate) fn binary_unit(peak: Value) -> Value {
    libm::scalbn(1.0, libm::ilogb(peak).clamp(-1022, 1022))
}

/// Xyce's Fourier resampling (N_IO_FourierMgr.C interpolateData_, and the
/// `FOUR` measure's N_IO_MeasureFourier.C:244-308): a natural cubic spline
/// through `time`/`values`, whose first sample is the last one at or before
/// `start`, evaluated at `grid_size` points `step` apart from `start`. A grid
/// point at or past the last sample reads that sample's value. `None` for
/// fewer than three samples, which have no spline.
pub(crate) fn natural_spline_grid(
    time: &[Value],
    values: &[Value],
    offset: Value,
    start: Value,
    step: Value,
    grid_size: usize,
) -> Option<Vec<Value>> {
    let n = time.len();
    if n < 3 || values.len() != n || start < time[0] || step <= 0.0 || !step.is_finite() {
        return None;
    }
    // Use binary units close to one grid interval and one peak.
    // A finite waveform can otherwise overflow a divided difference
    // or underflow the cubic coefficient long before evaluation.
    let clock = binary_unit(step).recip();
    let unit = binary_unit(
        values
            .iter()
            .fold(0.0_f64, |m, v| m.max((v - offset).abs())),
    );
    let gain = unit.recip();
    let width = |i: usize| (time[i + 1] - time[i]) * clock;
    let sample = |i: usize| (values[i] - offset) * gain;

    // Eliminate the tridiagonal system in one walk. Only the pivots
    // and transformed RHS are needed for back substitution. Reuse
    // the latter for the natural spline's second derivatives.
    let mut pivots = vec![0.0; n - 1];
    let mut z = vec![0.0; n];
    let mut h = width(0);
    let mut b = (6.0 / h) * (sample(1) - sample(0));
    for i in 1..n - 1 {
        let next_h = width(i);
        let next_b = (6.0 / next_h) * (sample(i + 1) - sample(i));
        pivots[i] = 2.0 * (h + next_h);
        z[i] = next_b - b;
        if i > 1 {
            pivots[i] -= h * h / pivots[i - 1];
            z[i] -= h * z[i - 1] / pivots[i - 1];
        }
        h = next_h;
        b = next_b;
    }
    for i in (1..n - 1).rev() {
        z[i] = (z[i] - width(i) * z[i + 1]) / pivots[i];
    }
    let mut grid = Vec::new();
    grid.try_reserve_exact(grid_size).ok()?;
    // Successive grid points never move backwards. Locate the knots
    // in one forward walk even with millions of accepted rows.
    let mut j = 0;
    for i in 0..grid_size {
        // The nth ordinate and its DFT phase must describe the same
        // instant. A running absolute clock accumulates rounding drift.
        let elapsed = i as Value * step;
        while j + 1 < n && time[j + 1] - start <= elapsed {
            j += 1;
        }
        grid.push(if j == n - 1 {
            values[j] - offset
        } else {
            let h = width(j);
            let a = (z[j + 1] - z[j]) / (6.0 * h);
            let b = z[j] / 2.0;
            let c = -(h / 6.0) * z[j + 1] - (h / 3.0) * z[j] + (sample(j + 1) - sample(j)) / h;
            let offset = (elapsed - (time[j] - start)) * clock;
            (sample(j) + offset * (c + offset * (b + offset * a))) * unit
        });
    }
    Some(grid)
}

/// What `.FOUR` reads of a whole record besides the rows of its window, gathered over its
/// samples in order: [`validate_waveform`]'s verdict, and its first and last time.
#[derive(Debug, Clone)]
pub struct FourierRecord {
    count: usize,
    first: Value,
    last: Value,
    error: Option<FourierError>,
}

impl Default for FourierRecord {
    fn default() -> Self {
        Self::new()
    }
}

impl FourierRecord {
    /// A record of no samples yet.
    pub fn new() -> Self {
        Self {
            count: 0,
            first: Value::NAN,
            last: Value::NAN,
            error: None,
        }
    }

    /// The record's next aligned samples. A mismatch reports the lengths
    /// of the first malformed chunk, even if later chunks compensate.
    pub fn push(&mut self, time: &[Value], values: &[Value]) {
        if matches!(self.error, Some(FourierError::LengthMismatch { .. })) {
            return;
        }
        if time.len() != values.len() {
            self.error = Some(FourierError::LengthMismatch {
                time_points: time.len(),
                values: values.len(),
            });
            return;
        }
        for (&sample_time, &sample_value) in time.iter().zip(values) {
            let index = self.count;
            self.count += 1;
            let previous = std::mem::replace(&mut self.last, sample_time);
            if index == 0 {
                self.first = sample_time;
            }
            if self.error.is_some() {
                continue;
            }
            // [`validate_waveform`]'s checks, in its order at each sample.
            if !sample_time.is_finite() {
                self.error = Some(FourierError::NonFiniteTime {
                    index,
                    value: sample_time,
                });
            } else if !sample_value.is_finite() {
                self.error = Some(FourierError::NonFiniteValue {
                    index,
                    value: sample_value,
                });
            } else if index > 0 && sample_time <= previous {
                self.error = Some(FourierError::NonIncreasingTime {
                    index,
                    previous,
                    current: sample_time,
                });
            }
        }
    }

    /// [`validate_waveform`]'s verdict on the whole record.
    fn check(&self) -> Result<(), FourierError> {
        match (&self.error, self.count) {
            (_, 0) => Err(FourierError::EmptyWaveform),
            (_, 1) => Err(FourierError::InsufficientSamples { samples: 1 }),
            (Some(error), _) => Err(error.clone()),
            (None, _) => Ok(()),
        }
    }
}

fn validate_waveform(
    time: &[Value],
    values: &[Value],
    abort: &dyn AbortSignal,
) -> Result<Value, FourierError> {
    if time.len() != values.len() {
        return Err(FourierError::LengthMismatch {
            time_points: time.len(),
            values: values.len(),
        });
    }
    if time.is_empty() {
        return Err(FourierError::EmptyWaveform);
    }
    if time.len() < 2 {
        return Err(FourierError::InsufficientSamples {
            samples: time.len(),
        });
    }
    let mut scale: Value = 0.0;
    for (index, (&sample_time, &sample_value)) in time.iter().zip(values).enumerate() {
        if index.is_multiple_of(256) && abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        if !sample_time.is_finite() {
            return Err(FourierError::NonFiniteTime {
                index,
                value: sample_time,
            });
        }
        if !sample_value.is_finite() {
            return Err(FourierError::NonFiniteValue {
                index,
                value: sample_value,
            });
        }
        scale = scale.max(sample_value.abs());
        if index > 0 && sample_time <= time[index - 1] {
            return Err(FourierError::NonIncreasingTime {
                index,
                previous: time[index - 1],
                current: sample_time,
            });
        }
    }
    Ok(scale)
}

fn ensure_finite_coefficient(
    value: Value,
    harmonic: usize,
    quantity: &'static str,
) -> Result<(), FourierError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(FourierError::NonFiniteCoefficient { harmonic, quantity })
    }
}

/// Select the analysis window `[t_start, t_stop]` and interpolate whichever of
/// its boundaries falls between authored transient samples.
///
/// Snapping a boundary to the nearest sample instead would change the
/// integration interval by up to one time step, which scales every coefficient
/// by the wrong window length; the interpolated edge keeps the window exactly
/// the whole number of periods the card asked for.
fn exact_window(
    time: &[Value],
    values: &[Value],
    t_start: Value,
    t_stop: Value,
    abort: &dyn AbortSignal,
) -> Result<(Vec<Value>, Vec<Value>, Value), FourierError> {
    if abort.is_aborted() {
        return Err(FourierError::Aborted);
    }
    let first = time
        .partition_point(|&sample| sample <= t_start)
        .saturating_sub(1);
    let last = time
        .partition_point(|&sample| sample < t_stop)
        .min(time.len() - 1);
    let time = &time[first..=last];
    let values = &values[first..=last];
    let samples = time.len();
    if samples < 3 {
        return Err(FourierError::InsufficientWindowSamples { samples });
    }

    // Subtract the common level before interpolation. Within a factor of
    // two the subtraction is exact (Sterbenz), so a small ripple need
    // never compete with the roundoff of the DC level in the basis sums.
    let offset = common_level(values);
    let mut window_time = Vec::new();
    let mut window_values = Vec::new();
    for buffer in [&mut window_time, &mut window_values] {
        buffer
            .try_reserve_exact(samples)
            .map_err(|_| FourierError::WindowCapacity { samples })?;
    }
    for (index, (&t, &v)) in time.iter().zip(values).enumerate() {
        if index.is_multiple_of(256) && abort.is_aborted() {
            return Err(FourierError::Aborted);
        }
        window_time.push(t);
        window_values.push(v - offset);
    }
    let end = samples - 1;
    for (index, lower, at) in [(0, 0, t_start), (end, end - 1, t_stop)] {
        if window_time[index] != at {
            window_values[index] =
                interpolated_boundary(time, &window_values, lower, lower + 1, at)?;
            window_time[index] = at;
        }
    }
    Ok((window_time, window_values, offset))
}

pub(crate) fn common_level(values: &[Value]) -> Value {
    let first = values[0];
    let half = first * 0.5;
    let twice = first * 2.0;
    let range = half.min(twice)..=half.max(twice);
    if first != 0.0 && values.iter().all(|v| range.contains(v)) {
        first
    } else {
        0.0
    }
}

/// Linear value at `boundary`, which lies strictly between `time[lower]` and
/// `time[upper]`.
fn interpolated_boundary(
    time: &[Value],
    values: &[Value],
    lower: usize,
    upper: usize,
    boundary: Value,
) -> Result<Value, FourierError> {
    let interpolated = crate::numerics::interpolate_segment(
        (time[lower], values[lower]),
        (time[upper], values[upper]),
        boundary,
    );
    ensure_finite_coefficient(interpolated, 0, "interpolated window boundary")?;
    Ok(interpolated)
}

//=============================================================================
// Results
//=============================================================================

/// Single harmonic component
#[derive(Debug, Clone, PartialEq)]
pub struct HarmonicComponent {
    /// Harmonic number (0 = DC, 1 = fundamental, 2 = 2nd harmonic, etc.)
    pub harmonic_number: usize,
    /// Frequency (Hz)
    pub frequency: Value,
    /// Magnitude
    pub magnitude: Value,
    /// Phase (degrees) of the cosine-referenced phasor; see
    /// [`HarmonicComponent::sine_referenced_phase`] for the `.FOUR` table's.
    pub phase: Value,
}

impl HarmonicComponent {
    /// Phase (degrees) against a sine, the way a SPICE `.FOUR` table reports
    /// it (SPICE2; ngspice `frontend/fourier.c`, `atan2(cos_sum, sin_sum)`),
    /// so a `SIN` source at zero phase reads 0°. A cosine leads the sine of
    /// the same phase by a quarter turn; the DC term keeps its zero phase.
    #[must_use]
    pub fn sine_referenced_phase(&self) -> Value {
        if self.harmonic_number == 0 {
            return self.phase;
        }
        let phase = self.phase + 90.0;
        if phase > 180.0 { phase - 360.0 } else { phase }
    }

    /// Get normalized magnitude (percent of the fundamental).
    ///
    /// `Ok(None)` means the reference magnitude is exactly zero. Invalid
    /// public magnitude fields are rejected instead of being interpreted as
    /// zero.
    pub fn normalized(&self, fundamental_mag: Value) -> Result<Option<Value>, FourierError> {
        validate_relative_magnitude("harmonic magnitude", self.magnitude)?;
        validate_relative_magnitude("fundamental reference magnitude", fundamental_mag)?;
        if fundamental_mag == 0.0 {
            return Ok(None);
        }
        if self.magnitude == 0.0 {
            return Ok(Some(0.0));
        }

        let percent = relative_percent(self.magnitude, fundamental_mag);
        if !percent.is_finite() || percent == 0.0 {
            return Err(FourierError::UnrepresentableRelativeSpectrum {
                quantity: "normalized harmonic magnitude",
            });
        }
        Ok(Some(percent))
    }

    /// Get magnitude in dB relative to the fundamental.
    ///
    /// `Ok(None)` means the reference is exactly zero. An exactly zero
    /// numerator with a nonzero reference is represented by negative
    /// infinity, its exact logarithmic value.
    pub fn db(&self, fundamental_mag: Value) -> Result<Option<Value>, FourierError> {
        validate_relative_magnitude("harmonic magnitude", self.magnitude)?;
        validate_relative_magnitude("fundamental reference magnitude", fundamental_mag)?;
        if fundamental_mag == 0.0 {
            return Ok(None);
        }
        if self.magnitude == 0.0 {
            return Ok(Some(Value::NEG_INFINITY));
        }

        let value = relative_db(self.magnitude, fundamental_mag);
        if !value.is_finite() {
            return Err(FourierError::UnrepresentableRelativeSpectrum {
                quantity: "relative harmonic magnitude in dB",
            });
        }
        Ok(Some(value))
    }
}

fn relative_percent(magnitude: Value, reference: Value) -> Value {
    let ratio = magnitude / reference;
    if ratio < Value::MIN_POSITIVE {
        // Even a nonzero subnormal quotient may have only one bit left.
        // Here the numerator is small enough to scale first.
        (magnitude * 100.0) / reference
    } else {
        ratio * 100.0
    }
}

fn relative_db(magnitude: Value, reference: Value) -> Value {
    let difference = magnitude - reference;
    if difference.abs() <= 0.5 * reference {
        // Nearby magnitudes can have identical rounded logarithms.
        (20.0 * std::f64::consts::LOG10_E) * (difference / reference).ln_1p()
    } else {
        // A direct ratio could overflow or underflow at the extremes.
        20.0 * (magnitude.log10() - reference.log10())
    }
}

fn validate_relative_magnitude(role: &'static str, value: Value) -> Result<(), FourierError> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err(FourierError::InvalidMagnitude { role, value })
    }
}

/// Fourier analysis result
#[derive(Debug, Clone, PartialEq)]
pub struct FourierResult {
    /// Fundamental frequency analyzed
    pub fundamental_freq: Value,
    /// DC component
    pub dc_component: Value,
    /// All harmonic components (including DC and fundamental)
    pub harmonics: Vec<HarmonicComponent>,
    /// Total harmonic distortion (%), or `None` when the fundamental
    /// cannot be distinguished from transform roundoff.
    pub thd: Option<Value>,
}

impl FourierResult {
    /// Get fundamental component
    pub fn fundamental(&self) -> Option<&HarmonicComponent> {
        self.harmonics.get(1)
    }

    /// Get specific harmonic
    pub fn harmonic(&self, n: usize) -> Option<&HarmonicComponent> {
        self.harmonics.get(n)
    }

    /// Get THD in dB.
    ///
    /// `Ok(None)` preserves undefined THD from an unresolved fundamental.
    /// A defined zero-percent THD is exactly negative infinity in dB.
    pub fn thd_db(&self) -> Result<Option<Value>, FourierError> {
        let Some(thd) = self.thd else {
            return Ok(None);
        };
        if !thd.is_finite() || thd < 0.0 {
            return Err(FourierError::InvalidThd { value: thd });
        }
        if thd == 0.0 {
            return Ok(Some(Value::NEG_INFINITY));
        }

        let value = relative_db(thd, 100.0);
        if !value.is_finite() {
            return Err(FourierError::UnrepresentableRelativeSpectrum {
                quantity: "total harmonic distortion in dB",
            });
        }
        Ok(Some(value))
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod shared_grid_tests {
    use super::*;

    /// Integrating several waveforms on their shared grid together gives each
    /// the components it gets alone, to the bit, and the error it meets alone.
    #[test]
    fn shared_grid_components_are_each_waveforms_own_to_the_bit() {
        let period = 1.0e-3;
        let fundamental = 1.0 / period;
        // An uneven grid over one period, its ends included.
        let time: Vec<Value> = (0..=40)
            .map(|index| {
                let phase = index as Value / 40.0;
                period * (phase + 0.03 * (std::f64::consts::TAU * phase).sin())
            })
            .collect();
        let wave = |scale: Value| -> Vec<Value> {
            time.iter()
                .map(|&t| {
                    let phase = std::f64::consts::TAU * t / period;
                    scale * (0.3 + phase.sin() + 0.2 * (3.0 * phase).cos()).max(0.0)
                })
                .collect()
        };
        let mut unrepresentable = wave(1.0);
        unrepresentable[7] = Value::NAN;
        let waveforms = [
            wave(1.0),
            wave(1e-300),
            vec![0.0; time.len()],
            unrepresentable,
            wave(-3e5),
        ];
        let slices: Vec<&[Value]> = waveforms.iter().map(Vec::as_slice).collect();
        let harmonics = 12;
        let shared =
            shared_grid_components(&time, &slices, period, fundamental, harmonics, &NoAbort);
        assert_eq!(shared.len(), waveforms.len());
        for (values, shared) in waveforms.iter().zip(&shared) {
            let alone =
                FourierQuadrature::new(&time, values, period, &NoAbort).and_then(|quadrature| {
                    (0..=harmonics)
                        .map(|harmonic| {
                            quadrature.component(
                                harmonic as Value * fundamental,
                                harmonic,
                                &NoAbort,
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                });
            match (alone, shared) {
                (Ok(alone), Ok(shared)) => {
                    assert_eq!(alone.len(), shared.len());
                    for (alone, shared) in alone.iter().zip(shared) {
                        assert_eq!(alone.0.to_bits(), shared.0.to_bits());
                        assert_eq!(alone.1.to_bits(), shared.1.to_bits());
                    }
                }
                // A refused NaN never equals itself, so the errors are
                // compared by what they say.
                (Err(alone), Err(shared)) => {
                    assert_eq!(format!("{alone:?}"), format!("{shared:?}"))
                }
                (alone, shared) => panic!("alone {alone:?}, shared {shared:?}"),
            }
        }
    }
}

#[cfg(test)]
mod periodic_read_tests {
    use super::*;
    use num_complex::Complex64;
    use std::f64::consts::TAU;

    /// One period of a second laid out as an adaptive run lays it out: from
    /// each of `corners` the step starts at `small` and grows by a third at a
    /// time to `big`.
    fn graded(small: Value, big: Value, corners: &[Value]) -> Vec<Value> {
        let mut time = Vec::new();
        let ends: Vec<Value> = corners.iter().copied().chain([1.0]).collect();
        for pair in ends.windows(2) {
            let (mut at, mut step) = (pair[0], small);
            time.push(at);
            while at + step < pair[1] - 1e-12 {
                at += step;
                time.push(at);
                step = (step * 1.3).min(big);
            }
        }
        time.push(1.0);
        time
    }

    /// Each harmonic the periodic quadrature reads off `values`, as its
    /// complex peak amplitude `a - jb`, and DC as it is.
    fn read(time: &[Value], values: &[Value]) -> Vec<Complex64> {
        let quadrature = FourierQuadrature::periodic(time, values, 1.0, &NoAbort).unwrap();
        (0..=5)
            .map(|harmonic| {
                let (magnitude, phase) = quadrature
                    .component(harmonic as Value, harmonic, &NoAbort)
                    .unwrap();
                Complex64::from_polar(magnitude, phase.to_radians())
            })
            .collect()
    }

    /// The worst miss of the read off `wave` on the grid from `small` to
    /// `big` against the exact components `exact`.
    fn worst_miss(
        wave: &dyn Fn(Value) -> Value,
        exact: &[Complex64],
        (small, big): (Value, Value),
        corners: &[Value],
    ) -> Value {
        let time = graded(small, big, corners);
        let values: Vec<Value> = time.iter().map(|&t| wave(t)).collect();
        read(&time, &values)
            .iter()
            .zip(exact)
            .map(|(read, exact)| (read - exact).norm())
            .fold(0.0, Value::max)
    }

    /// On a smooth waveform over an adaptive grid the read is fourth order:
    /// halving every step takes at least sixteen times off its worst miss of
    /// the exact spectrum, where the trapezoid's falls eightfold.
    #[test]
    fn periodic_read_of_a_smooth_wave_on_an_adaptive_grid_is_fourth_order() {
        let wave = |t: Value| 2.5 + 0.5 * (TAU * t + 0.3).sin() + 1e-3 * (3.0 * TAU * t).cos();
        let zero = Complex64::new(0.0, 0.0);
        let exact = [
            Complex64::new(2.5, 0.0),
            Complex64::from_polar(0.5, 0.3 - TAU / 4.0),
            zero,
            Complex64::new(1e-3, 0.0),
            zero,
            zero,
        ];
        let coarse = worst_miss(&wave, &exact, (1e-4, 4e-3), &[0.0, 0.5]);
        let fine = worst_miss(&wave, &exact, (5e-5, 2e-3), &[0.0, 0.5]);
        assert!(fine < coarse / 16.0, "{coarse:e} then {fine:e}");
    }

    /// A pulse with ramps drives an RC: the output's slope turns at each
    /// corner of the drive, where the grid starts over from its smallest
    /// step. Each step beside a corner reads the corner's smooth side, so
    /// the read stays fourth order against the exact spectrum.
    #[test]
    fn periodic_read_of_an_rc_driven_through_corners_is_fourth_order() {
        let tau = 0.1;
        let drive = [(0.0, 0.0), (0.01, 1.0), (0.5, 1.0), (0.51, 0.0), (1.0, 0.0)];
        // Over a ramp from `(a, ua)` to `(b, ub)` the output follows the
        // ramp less `slope * tau` and decays toward it.
        let across = |output: Value, (a, ua): (Value, Value), (b, ub): (Value, Value)| {
            let slope = (ub - ua) / (b - a);
            (ub - slope * tau) + (output - (ua - slope * tau)) * (-(b - a) / tau).exp()
        };
        let mut one_period = 0.0;
        for pair in drive.windows(2) {
            one_period = across(one_period, pair[0], pair[1]);
        }
        let start = one_period / -(-1.0 / tau).exp_m1();
        let wave = |t: Value| {
            let mut output = start;
            for pair in drive.windows(2) {
                let ((a, ua), (b, ub)) = (pair[0], pair[1]);
                if t <= a {
                    break;
                }
                let end = b.min(t);
                output = across(output, (a, ua), (end, ua + (ub - ua) * (end - a) / (b - a)));
            }
            output
        };
        // The drive's coefficients, piecewise linear in closed form, through
        // the RC's 1 / (1 + j k w tau).
        let exact: Vec<Complex64> = (0..=5)
            .map(|harmonic| {
                let omega = TAU * harmonic as Value;
                let mut coefficient = Complex64::new(0.0, 0.0);
                for pair in drive.windows(2) {
                    let ((a, fa), (b, fb)) = (pair[0], pair[1]);
                    if harmonic == 0 {
                        coefficient += 0.5 * (fa + fb) * (b - a);
                        continue;
                    }
                    let slope = (fb - fa) / (b - a);
                    let (at_a, at_b) = (
                        Complex64::from_polar(1.0, -omega * a),
                        Complex64::from_polar(1.0, -omega * b),
                    );
                    coefficient += (at_a * fa - at_b * fb) / Complex64::new(0.0, omega)
                        + (at_b - at_a) * slope / (omega * omega);
                }
                let peak = if harmonic == 0 { 1.0 } else { 2.0 };
                peak * coefficient / Complex64::new(1.0, omega * tau)
            })
            .collect();
        let corners = [0.0, 0.01, 0.5, 0.51];
        let coarse = worst_miss(&wave, &exact, (1e-4, 4e-3), &corners);
        let fine = worst_miss(&wave, &exact, (5e-5, 2e-3), &corners);
        assert!(fine < coarse / 16.0, "{coarse:e} then {fine:e}");
    }

    /// An even grid keeps the trapezoid, which a periodic waveform meets to
    /// rounding there: the read is the plain quadrature's to the bit.
    #[test]
    fn periodic_read_keeps_the_trapezoid_on_an_even_grid() {
        let time: Vec<Value> = (0..=64).map(|index| index as Value / 64.0).collect();
        let values: Vec<Value> = time
            .iter()
            .map(|&t| (0.3 + (TAU * t).sin() + 0.2 * (3.0 * TAU * t).cos()).max(0.0))
            .collect();
        let plain = FourierQuadrature::new(&time, &values, 1.0, &NoAbort).unwrap();
        let periodic = FourierQuadrature::periodic(&time, &values, 1.0, &NoAbort).unwrap();
        for harmonic in 0..=8 {
            let plain = plain
                .component(harmonic as Value, harmonic, &NoAbort)
                .unwrap();
            let periodic = periodic
                .component(harmonic as Value, harmonic, &NoAbort)
                .unwrap();
            assert_eq!(plain.0.to_bits(), periodic.0.to_bits());
            assert_eq!(plain.1.to_bits(), periodic.1.to_bits());
        }
    }
}
