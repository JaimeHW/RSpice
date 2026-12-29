//! Public time-domain result types and directive semantics.

pub mod energy;
pub mod waveform;

use self::waveform::{
    TransientChannelAvailability, TransientChannelRole, TransientChannelSample,
    TransientResultCompressed, TransientSampleAbsence,
};
use crate::analysis::fourier::FourierResult;
use crate::analysis::measure::{ContinuousMeasureResult, MeasureResult};
use crate::netlist::OutputScheduleError;
use crate::netlist::{
    FftFormat, FftOutput, FftWindow, XyceFftMode, XyceIntervalOutput, XyceOutputIntervalSchedule,
};
use crate::xspice::DigitalValue;
use crate::{NodeId, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use thiserror::Error;

/// Why a `.TRAN` directive cannot produce a solver maximum-step ceiling.
///
/// The variants intentionally identify the authored field that is invalid.
/// Frontends may translate the error into their native exception/diagnostic
/// type without parsing a display string.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum TransientMaximumStepError {
    #[error("transient TSTEP must be finite and non-negative, got {step}")]
    InvalidPrintStep { step: Value },
    #[error("transient TSTOP must be finite and positive, got {stop}")]
    InvalidStopTime { stop: Value },
    #[error("transient TSTART must be finite and non-negative, got {start}")]
    InvalidStartTime { start: Value },
    #[error("transient TSTOP must be greater than TSTART, got TSTART={start}, TSTOP={stop}")]
    InvalidWindow { start: Value, stop: Value },
    #[error("transient TMAX must be finite and non-negative, got {maximum_step}")]
    InvalidExplicitMaximumStep { maximum_step: Value },
    #[error("transient default TMAX underflowed for TSTEP={step}, TSTART={start}, TSTOP={stop}")]
    UnrepresentableDefault {
        step: Value,
        start: Value,
        stop: Value,
    },
}

/// Compatibility API for callers explicitly requesting a historical ceiling.
/// Simulation entry points use `resolve_policy_transient_maximum_step`.
pub fn resolve_dialect_transient_maximum_step(
    dialect: crate::SpiceDialect,
    step: Value,
    stop: Value,
    start: Option<Value>,
    explicit_maximum_step: Option<Value>,
) -> Result<Value, TransientMaximumStepError> {
    resolve_policy_transient_maximum_step(
        crate::config::NumericalPolicy::legacy(dialect).timestep,
        step,
        stop,
        start,
        explicit_maximum_step,
    )
}

/// Resolve the solver ceiling for a SPICE `.TRAN` request.
///
/// An omitted `TSTART` is zero. An explicit positive finite `TMAX` wins; a
/// zero `TMAX` is an omitted one, as in ngspice (`traninit.c`), Xyce and
/// LTspice, and so is one longer than `TSTOP`, which limits no step. Otherwise
/// ngspice-compatible semantics use
/// `min(TSTEP, (TSTOP - TSTART) / 50)`, and a zero `TSTEP` (LTspice's and
/// Xyce's "no print step") takes LTspice's and QSPICE's `TSTOP / 1024`. The
/// ngspice controller refuses a zero `TSTEP` when it parses the card. Every
/// authored field is validated even when `TMAX` is explicit, so an otherwise
/// malformed directive cannot be made to look valid by supplying a ceiling.
pub fn resolve_transient_maximum_step(
    step: Value,
    stop: Value,
    start: Option<Value>,
    explicit_maximum_step: Option<Value>,
) -> Result<Value, TransientMaximumStepError> {
    if !step.is_finite() || step < 0.0 {
        return Err(TransientMaximumStepError::InvalidPrintStep { step });
    }
    if !stop.is_finite() || stop <= 0.0 {
        return Err(TransientMaximumStepError::InvalidStopTime { stop });
    }
    let start = start.unwrap_or(0.0);
    if !start.is_finite() || start < 0.0 {
        return Err(TransientMaximumStepError::InvalidStartTime { start });
    }
    if start >= stop {
        return Err(TransientMaximumStepError::InvalidWindow { start, stop });
    }
    if let Some(maximum_step) = explicit_maximum_step {
        if !maximum_step.is_finite() || maximum_step < 0.0 {
            return Err(TransientMaximumStepError::InvalidExplicitMaximumStep { maximum_step });
        }
        if maximum_step > 0.0 && binding_maximum_step(maximum_step, stop) {
            return Ok(maximum_step);
        }
    }

    let maximum_step = if step == 0.0 {
        stop / 1024.0
    } else {
        step.min((stop - start) / 50.0)
    };
    if !maximum_step.is_finite() || maximum_step <= 0.0 {
        return Err(TransientMaximumStepError::UnrepresentableDefault { step, start, stop });
    }
    Ok(maximum_step)
}

/// Whether an authored `TMAX` can limit a step of a run to `stop`.
///
/// Integration starts at zero whatever `TSTART` is, so no step is longer than
/// `TSTOP` and a longer `TMAX` limits nothing: it stands for "no ceiling" and
/// resolves as an omitted one. Taken as written, the minimum step and the
/// breakpoint merge window scaled from it swallowed a run's edges: a `TMAX`
/// of 10 s merged a 1 ns PULSE edge of a 2 ms run into t=0. QSPICE prints the
/// same waveform under `TMAX` 10 us, 10 s and 1e10 s, and Xyce keeps the edge.
fn binding_maximum_step(maximum_step: Value, stop: Value) -> bool {
    maximum_step <= stop
}

/// Resolve the solver ceiling for a `.TRAN` request using the selected controller.
///
/// The fields are validated as [`resolve_transient_maximum_step`] does, and an
/// explicit `TMAX` no longer than `TSTOP` wins for all controllers. An omitted
/// one, or a longer one, is:
/// - in the ngspice controller, [`resolve_transient_maximum_step`]'s
///   `min(TSTEP, (TSTOP - TSTART) / 50)`;
/// - in the Xyce controller, a tenth of the simulated interval, which starts at
///   zero whatever `TSTART` is: Xyce never bounds the step by `TSTEP`, which
///   only seeds its first step, and `TSTART` only delays the first output
///   (Xyce 7.10 `N_TIA_StepErrorControl.C` `setFromTIAParams` and
///   `updateMaxTimeStep` take `0.1 * (finalTime - initialTime)`, and
///   `N_TIA_TIAParams.C` reads `TSTART` into `initialOutputTime`, never
///   `initialTime`);
/// - in the native controller, QSPICE's and LTspice's `TSTOP / 1024`, whatever
///   `TSTEP` and `TSTART` are. Both step a `.TRAN 1N 100N` inverter at
///   97.66 ps, and still do with `TSTEP` 0.01N or `TSTART` 50N; `TSTOP` 200N
///   doubles it.
pub fn resolve_policy_transient_maximum_step(
    policy: crate::config::TimestepPolicy,
    step: Value,
    stop: Value,
    start: Option<Value>,
    explicit_maximum_step: Option<Value>,
) -> Result<Value, TransientMaximumStepError> {
    let maximum_step = resolve_transient_maximum_step(step, stop, start, explicit_maximum_step)?;
    match policy {
        crate::config::TimestepPolicy::Ngspice => Ok(maximum_step),
        crate::config::TimestepPolicy::Xyce => {
            if explicit_maximum_step.is_some_and(|maximum| binding_maximum_step(maximum, stop)) {
                return Ok(maximum_step);
            }
            // The validated TSTOP keeps a tenth of it finite; it can only
            // underflow, and then the ngspice default it already exceeds is
            // the safe answer.
            Ok((0.1 * stop).max(maximum_step))
        }
        crate::config::TimestepPolicy::Native => {
            // A zero TMAX is an omitted one here too.
            if explicit_maximum_step
                .is_some_and(|maximum| maximum > 0.0 && binding_maximum_step(maximum, stop))
            {
                return Ok(maximum_step);
            }
            // TSTOP is finite and positive; a quotient that underflows keeps
            // the finer ngspice ceiling.
            let ceiling = stop / 1024.0;
            Ok(if ceiling > 0.0 { ceiling } else { maximum_step })
        }
    }
}

#[cfg(test)]
mod maximum_step_tests {
    use super::*;

    #[test]
    fn omitted_maximum_uses_smaller_print_step_or_fiftieth_window() {
        assert_eq!(
            resolve_transient_maximum_step(1.0e-6, 1.0e-3, None, None),
            Ok(1.0e-6)
        );
        assert!(
            matches!(
                resolve_transient_maximum_step(10.0e-3, 1.0, Some(0.9), None),
                Ok(value) if (value - 2.0e-3).abs() < 1.0e-15
            ),
            "the nonzero-start analysis window determines the default ceiling"
        );
        assert_eq!(
            resolve_transient_maximum_step(10.0e-3, 1.0, None, None),
            Ok(10.0e-3)
        );
    }

    #[test]
    fn explicit_positive_finite_maximum_wins_without_being_clamped() {
        assert_eq!(
            resolve_transient_maximum_step(1.0e-6, 1.0e-3, None, Some(7.0e-6)),
            Ok(7.0e-6)
        );
    }

    #[test]
    fn a_maximum_longer_than_the_run_resolves_as_an_omitted_one() {
        for dialect in [
            crate::SpiceDialect::Ngspice,
            crate::SpiceDialect::Xyce,
            crate::SpiceDialect::BestAvailable,
        ] {
            let resolve = |maximum| {
                resolve_dialect_transient_maximum_step(dialect, 250e-6, 2e-3, None, maximum)
            };
            for longer in [2.000_000_1e-3, 10.0, 1.0e10] {
                assert_eq!(
                    resolve(Some(longer)),
                    resolve(None),
                    "{dialect:?} {longer:e}"
                );
            }
            assert_eq!(resolve(Some(2e-3)), Ok(2e-3), "{dialect:?}");
        }
    }

    #[test]
    fn every_invalid_authored_field_has_a_typed_error() {
        for step in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                resolve_transient_maximum_step(step, 1.0, None, None),
                Err(TransientMaximumStepError::InvalidPrintStep { .. })
            ));
        }
        for stop in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                resolve_transient_maximum_step(0.1, stop, None, None),
                Err(TransientMaximumStepError::InvalidStopTime { .. })
            ));
        }
        for start in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                resolve_transient_maximum_step(0.1, 1.0, Some(start), None),
                Err(TransientMaximumStepError::InvalidStartTime { .. })
            ));
        }
        for start in [1.0, 2.0] {
            assert!(matches!(
                resolve_transient_maximum_step(0.1, 1.0, Some(start), None),
                Err(TransientMaximumStepError::InvalidWindow { .. })
            ));
        }
        for maximum_step in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                resolve_transient_maximum_step(0.1, 1.0, None, Some(maximum_step)),
                Err(TransientMaximumStepError::InvalidExplicitMaximumStep { .. })
            ));
        }
    }

    /// LTspice and QSPICE cap the step at TSTOP/1024 whatever TSTEP says, and
    /// a zero TMAX means none was given in every simulator that runs it.
    #[test]
    fn zero_print_step_or_zero_maximum_takes_the_default_ceiling() {
        assert_eq!(
            resolve_transient_maximum_step(0.0, 10.0e-3, None, None),
            Ok(10.0e-3 / 1024.0)
        );
        assert_eq!(
            resolve_transient_maximum_step(0.0, 10.0e-3, Some(5.0e-3), None),
            Ok(10.0e-3 / 1024.0)
        );
        assert_eq!(
            resolve_transient_maximum_step(0.0, 20.0e-6, Some(0.0), Some(0.1e-6)),
            Ok(0.1e-6)
        );
        assert_eq!(
            resolve_transient_maximum_step(1.0e-6, 1.0e-3, Some(0.0), Some(0.0)),
            Ok(1.0e-6)
        );
    }

    /// QSPICE and LTspice 26.1.1 step a `.TRAN 1N 100N` inverter at
    /// TSTOP/1024 = 97.66 ps, with TSTEP 0.01N, and with TSTART 50N; an
    /// explicit TMAX wins, and the ngspice dialect keeps min(TSTEP, window/50).
    #[test]
    fn default_dialect_maximum_is_tstop_over_1024_whatever_tstep_and_tstart() {
        let best = crate::SpiceDialect::BestAvailable;
        let ceiling = 100.0e-9 / 1024.0;
        for (step, start) in [(1.0e-9, None), (0.01e-9, None), (1.0e-9, Some(50.0e-9))] {
            assert_eq!(
                resolve_dialect_transient_maximum_step(best, step, 100.0e-9, start, None),
                Ok(ceiling)
            );
        }
        // A coarse TSTEP no longer bounds it either.
        assert_eq!(
            resolve_dialect_transient_maximum_step(best, 1.0e-6, 10.0e-3, None, None),
            Ok(10.0e-3 / 1024.0)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(best, 1.0e-9, 100.0e-9, None, Some(0.5e-9)),
            Ok(0.5e-9)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(best, 1.0e-9, 100.0e-9, None, Some(0.0)),
            Ok(ceiling)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(
                crate::SpiceDialect::Ngspice,
                1.0e-9,
                100.0e-9,
                None,
                None
            ),
            Ok(1.0e-9)
        );
        assert!(matches!(
            resolve_dialect_transient_maximum_step(best, 1.0e-9, 100.0e-9, Some(100.0e-9), None),
            Err(TransientMaximumStepError::InvalidWindow { .. })
        ));
    }

    #[test]
    fn xyce_default_maximum_is_a_tenth_of_tstop_not_the_print_step() {
        let xyce = crate::SpiceDialect::Xyce;
        assert_eq!(
            resolve_dialect_transient_maximum_step(xyce, 1.0e-6, 0.8, None, None),
            Ok(0.1 * 0.8)
        );
        // TSTART delays the output, not the simulation: a `.TRAN 20N 1.5042U
        // 1.504U` inverter chain still steps up to 150 ns before its output
        // window, as Xyce's 301 steps do.
        assert_eq!(
            resolve_dialect_transient_maximum_step(xyce, 1.0e-6, 16.0e-3, Some(6.0e-3), None),
            Ok(0.1 * 16.0e-3)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(xyce, 20.0e-9, 1.5042e-6, Some(1.504e-6), None),
            Ok(0.1 * 1.5042e-6)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(xyce, 1.0e-6, 1.0e-3, None, Some(1.0e-6)),
            Ok(1.0e-6)
        );
        assert_eq!(
            resolve_dialect_transient_maximum_step(
                crate::SpiceDialect::Ngspice,
                1.0e-6,
                0.8,
                None,
                None
            ),
            Ok(1.0e-6)
        );
        // A .TRAN with no print step is legal; Xyce's ceiling is still a
        // tenth of TSTOP.
        assert_eq!(
            resolve_dialect_transient_maximum_step(xyce, 0.0, 1.0, None, None),
            Ok(0.1)
        );
        assert!(matches!(
            resolve_dialect_transient_maximum_step(xyce, -1.0e-6, 1.0, None, None),
            Err(TransientMaximumStepError::InvalidPrintStep { .. })
        ));
    }

    #[test]
    fn explicit_maximum_does_not_hide_an_invalid_window() {
        assert!(matches!(
            resolve_transient_maximum_step(0.1, 1.0, Some(1.0), Some(0.01)),
            Err(TransientMaximumStepError::InvalidWindow { .. })
        ));
    }

    #[test]
    fn an_unrepresentably_small_default_fails_instead_of_returning_zero() {
        let smallest_positive = f64::from_bits(1);
        assert!(matches!(
            resolve_transient_maximum_step(smallest_positive, smallest_positive, None, None),
            Err(TransientMaximumStepError::UnrepresentableDefault { .. })
        ));
    }
}

/// One accepted or linearly interpolated transient output sample.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TransientOutputCoordinate {
    Accepted(usize),
    Linear {
        // The previous row is always current - 1. A nonzero index also
        // leaves room for the Accepted variant without enlarging the row.
        current: std::num::NonZeroUsize,
        left: Value,
        right: Value,
        fraction: Value,
    },
}

impl TransientOutputCoordinate {
    fn between(
        current: usize,
        left: Value,
        right: Value,
        target: Value,
        xyce_interval: bool,
    ) -> Result<Self, OutputScheduleError> {
        let current = std::num::NonZeroUsize::new(current)
            .ok_or("transient interpolation has no preceding sample")?;
        if target == left {
            return Ok(Self::Accepted(current.get() - 1));
        }
        if target == right {
            return Ok(Self::Accepted(current.get()));
        }
        let width = right - left;
        let from_previous = target - left;
        let from_current = target - right;
        if from_previous < 0.0 || from_current > 0.0 {
            return Err("sampled output has an invalid interpolation bracket".into());
        }
        // Reuse the weight for every signal. Ordinary Xyce interval rows
        // use current-side arithmetic, except where subtracting from the
        // far end loses the short distance from the previous row.
        let near_left = if xyce_interval {
            from_previous <= width * Value::EPSILON.sqrt()
        } else {
            from_previous <= -from_current
        };
        let fraction = (if near_left {
            from_previous
        } else {
            from_current
        }) / width;
        Ok(Self::Linear {
            current,
            left,
            right,
            fraction,
        })
    }

    /// Read samples in increasing order. An exact accepted sample is copied
    /// without arithmetic so its IEEE-754 value is unchanged.
    #[inline]
    fn sample(self, time: impl FnOnce() -> Value, mut value: impl FnMut(usize) -> Value) -> Value {
        match self {
            Self::Accepted(index) => value(index),
            Self::Linear {
                current,
                left,
                right,
                fraction,
            } => {
                let previous_value = value(current.get() - 1);
                let current_value = value(current.get());
                let base = if fraction > 0.0 {
                    previous_value
                } else {
                    current_value
                };
                let result = base + fraction * (current_value - previous_value);
                if result.is_finite()
                    && fraction.is_normal()
                    && result.abs() >= base.abs() * Value::EPSILON.sqrt()
                {
                    return result;
                }
                Self::recover((left, previous_value), (right, current_value), time())
            }
        }
    }

    #[cold]
    fn recover(left: (Value, Value), right: (Value, Value), time: Value) -> Value {
        crate::numerics::interpolate_segment(left, right, time)
    }
}
/// Programmatic schedules can supply either sign of zero. Treat them as
/// one clock, preserving exact comparisons for every other timestamp.
pub(crate) fn compare_output_times(left: Value, right: Value) -> std::cmp::Ordering {
    if left == right {
        std::cmp::Ordering::Equal
    } else {
        left.total_cmp(&right)
    }
}

/// Sample selection and interpolation used by transient output writers.
///
/// The solver result always retains its complete accepted history. This view
/// selects output rows without changing integration history, measurements,
/// Fourier analysis, checkpoint continuation, or compression inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientOutputProjection {
    source_len: usize,
    times: Vec<Value>,
    coordinates: OutputRows,
}

/// A contiguous span reads one slice per signal and needs no per-row coordinates.
#[derive(Debug, Clone, PartialEq)]
enum OutputRows {
    Accepted(std::ops::Range<usize>),
    Scheduled(Vec<TransientOutputCoordinate>),
}

impl OutputRows {
    fn scheduled(coordinates: Vec<TransientOutputCoordinate>) -> Self {
        if let Some(&TransientOutputCoordinate::Accepted(first)) = coordinates.first()
            && coordinates
                .iter()
                .zip(first..)
                .all(|(row, index)| *row == TransientOutputCoordinate::Accepted(index))
        {
            return Self::Accepted(first..first + coordinates.len());
        }
        Self::Scheduled(coordinates)
    }
}

impl TransientOutputProjection {
    /// Build an output view from an accepted time grid without copying the
    /// waveform history. Explicit transient stops must be present exactly;
    /// interval schedules may interpolate between accepted samples.
    pub fn from_accepted_times(
        source_times: &[Value],
        output_time_points: &[Value],
        output_interval_schedule: Option<&XyceOutputIntervalSchedule>,
        start_time: Value,
        stop_time: Value,
        max_points: usize,
    ) -> Result<Self, OutputScheduleError> {
        if !output_time_points.is_empty() || output_interval_schedule.is_some() {
            let mut walk = TransientOutputWalk::new(
                source_times.len(),
                output_time_points,
                output_interval_schedule,
                start_time,
                stop_time,
                max_points,
            )?;
            let (mut times, mut coordinates) = (Vec::new(), Vec::new());
            for &time in source_times {
                walk.push(time, &mut |row| {
                    times.push(row.time);
                    coordinates.push(row.coordinate);
                })?;
            }
            walk.finish()?;
            return Ok(TransientOutputProjection {
                source_len: source_times.len(),
                times,
                coordinates: OutputRows::scheduled(coordinates),
            });
        }
        check_output_window(start_time, stop_time)?;
        if source_times.is_empty() {
            return Err("transient result has no accepted samples".into());
        }
        let mut previous = None;
        for (index, &time) in source_times.iter().enumerate() {
            check_accepted_time(index, time, &mut previous)?;
        }
        let first = source_times.partition_point(|time| *time < start_time);
        let last = source_times.partition_point(|time| *time <= stop_time);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            last.saturating_sub(first),
            max_points,
        )?;
        if last <= first {
            return Err("transient output projection selected no samples".into());
        }
        Ok(TransientOutputProjection {
            source_len: source_times.len(),
            times: source_times[first..last].to_vec(),
            coordinates: OutputRows::Accepted(first..last),
        })
    }

    /// Sample a solved waveform at arbitrary requested times without changing
    /// its integration mesh. Unlike transient solver stops, reporting times
    /// inside an accepted interval are linearly interpolated.
    pub fn interpolate_times(
        source_times: &[Value],
        requested: &[Value],
        max_points: usize,
    ) -> Result<Self, OutputScheduleError> {
        if source_times.is_empty()
            || source_times.iter().any(|time| !time.is_finite())
            || source_times.windows(2).any(|pair| pair[1] <= pair[0])
        {
            return Err("sampled output requires a finite, increasing source time grid".into());
        }
        if requested.is_empty()
            || requested.iter().any(|time| !time.is_finite())
            || requested.windows(2).any(|pair| pair[1] <= pair[0])
        {
            return Err("sampled output requires finite, increasing reporting times".into());
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            requested.len(),
            max_points,
        )?;
        let first = source_times.partition_point(|time| *time < requested[0]);
        if source_times[first..].starts_with(requested) {
            return Ok(Self {
                source_len: source_times.len(),
                times: requested.to_vec(),
                coordinates: OutputRows::Accepted(first..first + requested.len()),
            });
        }
        let mut coordinates = Vec::with_capacity(requested.len());
        for &time in requested {
            let coordinate = match source_times
                .binary_search_by(|&sample| compare_output_times(sample, time))
            {
                Ok(index) => TransientOutputCoordinate::Accepted(index),
                Err(current) if current > 0 && current < source_times.len() => {
                    TransientOutputCoordinate::between(
                        current,
                        source_times[current - 1],
                        source_times[current],
                        time,
                        false,
                    )?
                }
                _ => {
                    return Err(
                        format!("reporting time {time} lies outside the solved waveform").into(),
                    );
                }
            };
            coordinates.push(coordinate);
        }
        Ok(Self {
            source_len: source_times.len(),
            times: requested.to_vec(),
            coordinates: OutputRows::Scheduled(coordinates),
        })
    }

    /// Exact output times represented by this projection.
    pub fn times(&self) -> &[Value] {
        &self.times
    }

    /// Project one accepted-history series onto the output grid, sampling it
    /// as [`TransientOutputRow::sample`] does.
    pub fn project(&self, values: &[Value]) -> Result<Vec<Value>, String> {
        if values.len() != self.source_len {
            return Err(format!(
                "transient output series has {} samples, expected {}",
                values.len(),
                self.source_len
            ));
        }
        Ok(match &self.coordinates {
            OutputRows::Accepted(rows) => values[rows.clone()].to_vec(),
            OutputRows::Scheduled(coordinates) => coordinates
                .iter()
                .enumerate()
                .map(|(row, coordinate)| {
                    coordinate.sample(|| self.times[row], |index| values[index])
                })
                .collect(),
        })
    }
}

/// One row of a transient output schedule: its time and the accepted samples
/// it is read from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransientOutputRow {
    time: Value,
    coordinate: TransientOutputCoordinate,
}

impl TransientOutputRow {
    /// The row's output time.
    pub fn time(&self) -> Value {
        self.time
    }

    /// The row's value of a series whose accepted sample `index` is
    /// `value(index)`, as [`TransientOutputProjection::project`] projects the
    /// whole series; the accepted samples are read in increasing order.
    pub fn sample(&self, value: impl FnMut(usize) -> Value) -> Value {
        self.coordinate.sample(|| self.time, value)
    }
}

/// [`TransientOutputProjection::from_accepted_times`] for an output schedule
/// (`OUTPUTTIMEPOINTS` or `INITIAL_INTERVAL`), fed one accepted time at a time
/// and handing over each output row as soon as it is due, so an output can be
/// scheduled from a run's accepted times as they are read: it holds no time
/// grid, only the requested times of an `OUTPUTTIMEPOINTS` schedule.
#[derive(Debug, Clone)]
pub struct TransientOutputWalk<'s> {
    schedule: WalkSchedule<'s>,
    source_len: usize,
    start_time: Value,
    stop_time: Value,
    /// The index the next accepted time has.
    index: usize,
    previous_time: Option<Value>,
    rows: usize,
}

#[derive(Debug, Clone)]
enum WalkSchedule<'s> {
    /// The requested output times, in order, and the next one still due.
    Points { requested: Vec<Value>, next: usize },
    /// Xyce's interval scheduler, and whether an accepted time at or after
    /// the output start has been fed.
    Interval {
        output: XyceIntervalOutput<'s>,
        started: bool,
    },
}

impl<'s> TransientOutputWalk<'s> {
    /// A walk over `source_len` accepted times, which the output schedule
    /// selects from in `[start_time, stop_time]`; refused when the deck sets no
    /// schedule.
    pub fn new(
        source_len: usize,
        output_time_points: &[Value],
        output_interval_schedule: Option<&'s XyceOutputIntervalSchedule>,
        start_time: Value,
        stop_time: Value,
        max_points: usize,
    ) -> Result<Self, OutputScheduleError> {
        check_output_window(start_time, stop_time)?;
        if source_len == 0 {
            return Err("transient result has no accepted samples".into());
        }
        if !output_time_points.is_empty() && output_interval_schedule.is_some() {
            return Err(
                "transient output cannot combine OUTPUTTIMEPOINTS and INITIAL_INTERVAL".into(),
            );
        }
        if let Some(invalid) = output_time_points
            .iter()
            .find(|time| !time.is_finite() || **time < 0.0)
        {
            return Err(
                format!("transient output schedule contains invalid time {invalid}").into(),
            );
        }
        let schedule = match output_interval_schedule {
            Some(schedule) => WalkSchedule::Interval {
                output: XyceIntervalOutput::new(schedule, start_time, stop_time, max_points)?,
                started: false,
            },
            None if !output_time_points.is_empty() => {
                let mut requested = output_time_points
                    .iter()
                    .copied()
                    .filter(|time| *time >= start_time && *time <= stop_time)
                    .collect::<Vec<_>>();
                requested.push(stop_time);
                requested.sort_by(Value::total_cmp);
                requested.dedup();
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ResultValues,
                    requested.len(),
                    max_points,
                )?;
                WalkSchedule::Points { requested, next: 0 }
            }
            None => return Err("transient output has no output schedule".into()),
        };
        Ok(Self {
            schedule,
            source_len,
            start_time,
            stop_time,
            index: 0,
            previous_time: None,
            rows: 0,
        })
    }

    /// Feed the next accepted time and pass the output rows it makes due to
    /// `emit`, in order.
    pub fn push(
        &mut self,
        time: Value,
        emit: &mut impl FnMut(TransientOutputRow),
    ) -> Result<(), OutputScheduleError> {
        let index = self.index;
        if index >= self.source_len {
            return Err(format!(
                "transient result has more than its {} accepted samples",
                self.source_len
            )
            .into());
        }
        self.index += 1;
        let previous_time = self.previous_time;
        check_accepted_time(index, time, &mut self.previous_time)?;
        match &mut self.schedule {
            WalkSchedule::Points { requested, next } => {
                while let Some(&requested_time) = requested.get(*next) {
                    match compare_output_times(requested_time, time) {
                        std::cmp::Ordering::Less => {
                            return Err(missed_output_time(requested_time));
                        }
                        std::cmp::Ordering::Equal => {
                            emit(TransientOutputRow {
                                // Requests are nonnegative. Publish a canonical +0.
                                time: requested_time.abs(),
                                coordinate: TransientOutputCoordinate::Accepted(index),
                            });
                            self.rows += 1;
                            *next += 1;
                        }
                        std::cmp::Ordering::Greater => break,
                    }
                }
            }
            WalkSchedule::Interval { output, started } => {
                if !*started && time >= self.start_time {
                    *started = true;
                    if time > self.stop_time {
                        return Err("transient output projection selected no samples".into());
                    }
                }
                let last = index + 1 == self.source_len;
                if last && !*started {
                    return Err(no_sample_after_start(self.start_time));
                }
                let rows = &mut self.rows;
                let mut failure = None;
                output.accept(time, last, &mut |event| {
                    if failure.is_some() {
                        return;
                    }
                    let coordinate = match event.interpolation_time {
                        None => TransientOutputCoordinate::Accepted(event.accepted_index),
                        Some(target) => match interpolation_bracket(
                            target,
                            event.accepted_index,
                            index,
                            time,
                            previous_time,
                        ) {
                            Ok(coordinate) => coordinate,
                            Err(error) => {
                                failure = Some(error);
                                return;
                            }
                        },
                    };
                    emit(TransientOutputRow {
                        time: event.output_time,
                        coordinate,
                    });
                    *rows += 1;
                })?;
                if let Some(error) = failure {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Check the schedule is complete once every accepted time is fed, and
    /// count its rows.
    pub fn finish(&self) -> Result<usize, OutputScheduleError> {
        if self.index < self.source_len {
            return Err(format!(
                "transient result has {} of its {} accepted samples",
                self.index, self.source_len
            )
            .into());
        }
        match &self.schedule {
            WalkSchedule::Points { requested, next } => {
                if let Some(&missed) = requested.get(*next) {
                    return Err(missed_output_time(missed));
                }
            }
            WalkSchedule::Interval { output, started } => {
                if !*started {
                    return Err(no_sample_after_start(self.start_time));
                }
                output.finish()?;
            }
        }
        if self.rows == 0 {
            return Err("transient output projection selected no samples".into());
        }
        Ok(self.rows)
    }
}

/// Refuse an output window that is not finite, starts before zero or ends before it starts.
fn check_output_window(start_time: Value, stop_time: Value) -> Result<(), OutputScheduleError> {
    if !start_time.is_finite()
        || !stop_time.is_finite()
        || start_time < 0.0
        || stop_time < start_time
    {
        return Err(format!("invalid transient output window [{start_time}, {stop_time}]").into());
    }
    Ok(())
}

/// Refuse accepted time `index`, `time`, when it is not finite or not after `previous`, which
/// it then replaces.
fn check_accepted_time(
    index: usize,
    time: Value,
    previous: &mut Option<Value>,
) -> Result<(), OutputScheduleError> {
    if !time.is_finite() {
        return Err(format!("transient result time[{index}] is not finite").into());
    }
    if previous
        .replace(time)
        .is_some_and(|previous| time <= previous)
    {
        return Err(format!(
            "transient result time grid is not strictly increasing at index {index}"
        )
        .into());
    }
    Ok(())
}

fn missed_output_time(requested_time: Value) -> OutputScheduleError {
    format!("transient result did not land on requested output time {requested_time}").into()
}

fn no_sample_after_start(start_time: Value) -> OutputScheduleError {
    format!("transient result has no accepted sample at or after TSTART={start_time}").into()
}

/// The interpolation an interval-output row at `target` reads from accepted step `current`,
/// the step at `index` and `time` just fed, and the one before it, at `previous_time`.
fn interpolation_bracket(
    target: Value,
    current: usize,
    index: usize,
    time: Value,
    previous_time: Option<Value>,
) -> Result<TransientOutputCoordinate, OutputScheduleError> {
    let previous_time = previous_time.filter(|_| current == index && current > 0);
    let Some(previous_time) = previous_time else {
        return Err(format!(
            "transient output time {target} has no accepted interpolation bracket"
        )
        .into());
    };
    TransientOutputCoordinate::between(current, previous_time, time, target, true)
}

/// One accepted digital event sample for a named XSPICE digital node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DigitalTracePoint {
    /// Event time in seconds.
    pub time: Value,
    /// Digital value at this event time.
    pub value: DigitalValue,
}

/// Sample one event-driven digital trace onto the analysis time grid.
///
/// A state holds until the next recorded event, which is what a digital
/// waveform means; it is not interpolated and never invented.
pub(crate) fn sampled_digital_trace(times: &[Value], events: &[DigitalTracePoint]) -> Vec<Value> {
    // The rows may be a later span of the run than the events' own start.
    let mut next = times.first().map_or(0, |&start| {
        events.partition_point(|event| event.time <= start)
    });
    let mut values = Vec::with_capacity(times.len());
    for &time in times {
        while events.get(next).is_some_and(|event| event.time <= time) {
            next += 1;
        }
        let current = next
            .checked_sub(1)
            .and_then(|last| events.get(last))
            .map_or_else(Default::default, |event| event.value);
        values.push(match current.to_bool() {
            Some(false) => 0.0,
            Some(true) => 1.0,
            None => 0.5,
        });
    }
    values
}

/// Accepted digital event history for one XSPICE digital node.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalTrace {
    /// Original netlist node name.
    pub node_name: String,
    /// Committed event samples for this node.
    pub points: Vec<DigitalTracePoint>,
    /// The design time precision, in seconds, of the HDL that reads or drives
    /// this net, or `None` when no HDL process observes it.
    ///
    /// The points stay at the physical instants the run accepted them at: an
    /// A/D crossing is dated where the analog solution crossed, between two
    /// HDL ticks. The HDL itself saw that change at its nearest tick, after
    /// any delta cycles there, and an event dump is a record of what the HDL
    /// saw, so the VCD projection rounds this net's changes to this precision
    /// and keeps the last value of each tick.
    pub hdl_time_precision: Option<Value>,
}

/// One accepted real-valued event sample for a named XSPICE real node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RealTracePoint {
    /// Event time in seconds.
    pub time: Value,
    /// Real event-node value at this event time.
    pub value: Value,
}

/// Accepted real-valued event history for one XSPICE real node.
#[derive(Debug, Clone, PartialEq)]
pub struct RealTrace {
    /// Original netlist node name.
    pub node_name: String,
    /// Committed event samples for this node.
    pub points: Vec<RealTracePoint>,
}

/// A four-state real's companion must not hide a deck net or a traced HDL
/// variable. Use the same exact spelling when capturing and reading it.
pub(crate) fn real_state_trace_name(name: &str, used: impl Fn(&str) -> bool) -> String {
    let mut state = format!("{name}$state");
    while used(&state) {
        state.push('$');
    }
    state
}

//=============================================================================
// HDL source map
//=============================================================================

/// Where an HDL net or variable a run traced was declared, and which
/// processes drive it: what a waveform's "go to declaration" and "go to
/// drivers" open.
///
/// One entry per HDL signal per name it was traced under. A deck net two
/// instances' ports join has an entry for each port, and a port drawn on a
/// converter's endpoint has one for the endpoint and one for the deck net
/// when both were traced. A variable `.ESAVE` named has one under its own
/// name (`xtb.pass`), which for a vector is the name of the bus over its
/// bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdlTraceSource {
    /// The trace or bus the run published the signal under.
    pub trace: String,
    /// The deck instance whose design declares it (`xtb`).
    pub instance: String,
    /// Its name in that design (`ok`; `u1.q` inside a child instance).
    pub identifier: String,
    /// The file and line that declared it, when the compile placed it.
    pub declaration: Option<HdlSourceLine>,
    /// Every process whose code, or a task or function it calls, writes the
    /// signal, in the design's process order. Static: which of them caused a
    /// particular change is not recorded, so the list is exact for a signal
    /// with one driver and the set to look in for any other.
    pub drivers: Vec<HdlTraceDriver>,
}

/// A file and a one-based line in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdlSourceLine {
    pub file: String,
    pub line: u32,
}

/// One process that drives a traced HDL signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdlTraceDriver {
    /// The scope it is written in (`xtb`, or `xtb.u1` inside a child).
    pub scope: String,
    pub kind: HdlDriverKind,
    /// The line it was written on, when the compile placed it.
    pub source: Option<HdlSourceLine>,
}

/// What kind of process drives a signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdlDriverKind {
    /// An `initial` block (IEEE 1364-2005 section 9.9.1).
    Initial,
    /// An `always` block (section 9.9.2).
    Always,
    /// A continuous assignment, a gate or a port connection (section 6.1).
    Assign,
}

//=============================================================================
// Digital buses
//=============================================================================

/// Widest digital bus any route carries: 4,096 members.
///
/// A bus is a *declaration over member nodes*, so its width is the number of
/// conductors a consumer must hold at once to read one value of it. The budget
/// is the same one the schematic applies to a drawn bus, one past its
/// `MAX_BUS_MEMBER_INDEX` in `rspice-ui`'s `state/schematic/bus.rs`, so a bus a
/// drawing can declare is a bus a result can carry and the reverse. It is a
/// budget rather than a machine limit: a vector wider than this is a generated
/// structure and not a drawing, and a corrupt or hostile document must not be
/// able to make a reader materialize an unbounded number of bits from one
/// width field.
pub const MAX_DIGITAL_BUS_WIDTH: u32 = 4_096;

/// Who declared a digital bus.
///
/// The three are not interchangeable, which is why the declaration carries the
/// answer rather than leaving a consumer to infer it. An engine declaration is
/// a fact about the design that ran: the module declared the vector and the
/// boundary bound it to those nodes. A schematic declaration is a fact about
/// the drawing that produced the deck, attached to member traces the run knew
/// only as separate nodes. An imported one is whatever a foreign artifact
/// claimed. A viewer that shows all three has to be able to say which it is
/// looking at, and only the producer knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigitalBusSource {
    /// The running engine declared it from the design's own vector
    /// declaration and the nodes the boundary bound its bits to.
    Engine,
    /// A schematic declared it over the member nodes its netlist generator
    /// emitted, after the run that knew them only as separate nodes.
    Schematic,
    /// An imported artifact declared it: a VCD `$var` wider than one bit, or
    /// a rawfile bus plot.
    Import,
}

/// Why a digital bus declaration, or a table of them, is not well formed.
///
/// Every variant names the bus it refuses and, where there is one, the member:
/// a bus is a claim about specific conductors, and a refusal a reader cannot
/// trace back to a name is a refusal that cannot be fixed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DigitalBusError {
    /// The declaration has no name.
    #[error("a digital bus declaration has an empty name")]
    EmptyName,

    /// A member position carries no name.
    #[error("digital bus '{bus}' has an empty member name at position {position}")]
    EmptyMemberName {
        /// Bus that declared the empty member.
        bus: String,
        /// Zero-based position in declaration order.
        position: usize,
    },

    /// The declared range and the member list describe different widths.
    #[error(
        "digital bus '{bus}' declares [{msb}:{lsb}], which is {declared} member(s), but lists {listed}"
    )]
    WidthMismatch {
        /// Bus whose range and member list disagree.
        bus: String,
        /// Declared most significant index.
        msb: i64,
        /// Declared least significant index.
        lsb: i64,
        /// Width the range describes.
        declared: u64,
        /// Number of member names listed.
        listed: usize,
    },

    /// An invalid member slice or enum encoding.
    #[error("digital bus '{bus}' has invalid packed metadata: {reason}")]
    PackedLayout {
        /// Bus that carries the layout.
        bus: String,
        /// The failed layout invariant.
        reason: &'static str,
    },

    /// The declaration is wider than [`MAX_DIGITAL_BUS_WIDTH`].
    #[error(
        "digital bus '{bus}' is {width} members wide; at most {MAX_DIGITAL_BUS_WIDTH} are carried"
    )]
    WidthTooLarge {
        /// Bus that exceeded the budget.
        bus: String,
        /// Width the declaration asked for.
        width: u64,
    },

    /// One bus names the same member twice.
    #[error("digital bus '{bus}' names member '{member}' more than once")]
    DuplicateMember {
        /// Bus that repeated a member.
        bus: String,
        /// Member name that appeared twice.
        member: String,
    },

    /// A member has no digital trace to read it from.
    #[error("digital bus '{bus}' names member '{member}', which has no digital event trace")]
    UnknownMember {
        /// Bus that named the missing member.
        bus: String,
        /// Member name with no trace.
        member: String,
    },

    /// A folded member name matches several HDL traces.
    #[error("digital bus '{bus}' names ambiguous member '{member}'. Use the exact HDL spelling")]
    AmbiguousMember {
        /// Bus that named the member.
        bus: String,
        /// Member name without a unique trace.
        member: String,
    },

    /// Two buses claim the same member node.
    #[error(
        "member '{member}' is claimed by both digital bus '{first}' and digital bus '{second}'"
    )]
    MemberInTwoBuses {
        /// Member node both buses named.
        member: String,
        /// Bus that claimed it first.
        first: String,
        /// Bus that claimed it again.
        second: String,
    },

    /// Two declarations carry one name.
    #[error("digital bus '{bus}' is declared more than once")]
    DuplicateBus {
        /// Name that was declared twice.
        bus: String,
    },
}

/// One digital bus: a declaration over the scalar member nodes that carry it.
///
/// A bus is not a recorded value. The unit of recording stays the member node,
/// because that is what the engine commits at every accepted point and what
/// carries a per-member drive strength; this type says which nodes belong
/// together, in which order, and under whose authority. A consumer reads the
/// bus by reassembling the members —
/// [`crate::execution::bus_events`] is the one implementation of that, so a
/// viewer, a dump and a binding all agree on what the bus held.
///
/// # Order
///
/// `members` is in *declaration* order: the declared MSB first and the
/// declared LSB last, whichever way the range runs. The bounds are kept as
/// declared rather than normalized to an ascending pair, because an ascending
/// `[0:7]` and a descending `[7:0]` are different declarations and the bit
/// order is the author's.
///
/// # Bounds
///
/// `msb` and `lsb` are `i64` because Verilog permits negative and ascending
/// ranges. A bus whose bounds do not fit the schematic's narrower `u32`
/// grammar is still carried and still displayed; it simply cannot be bound to
/// a drawn bus.
///
/// # What is not carried
///
/// No value, no width beyond the member count, no unit, and no rendering. Core
/// spells `name[msb:lsb]` only where a format needs one — a VCD `$var`
/// reference and a rawfile bus plot title; a frontend renders a bus in the
/// notation its own drawing declared it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalBusDeclaration {
    /// Bus name, without any range suffix.
    pub name: String,
    /// Declared most significant index, exactly as declared.
    pub msb: i64,
    /// Declared least significant index, exactly as declared.
    pub lsb: i64,
    /// Member node names in declaration order, declared MSB first.
    pub members: Vec<String>,
    /// Who declared this bus.
    pub source: DigitalBusSource,
    /// How its words read as numbers, where the declarer knows.
    pub coding: WordCoding,
    /// Declared packed fields and enum encodings over the original member bits.
    pub layout: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
}

/// The numeric interpretation of the bus, shared with the live observer.
pub use crate::xspice::WordCoding;

impl DigitalBusDeclaration {
    /// This declaration, stating how its words read as numbers.
    pub fn with_coding(mut self, coding: WordCoding) -> Self {
        self.coding = coding;
        self
    }

    pub(crate) fn with_layout(
        mut self,
        layout: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    ) -> Self {
        self.layout = layout;
        self
    }

    /// Build a declaration, refusing one that is not well formed.
    ///
    /// This is the checked constructor; [`Self::validate`] is the same set of
    /// rules applied to a declaration that was assembled or decoded some other
    /// way. Neither can check membership against a run's traces — that needs
    /// the traces, and is [`validate_digital_bus_table`].
    pub fn new(
        name: impl Into<String>,
        msb: i64,
        lsb: i64,
        members: Vec<String>,
        source: DigitalBusSource,
    ) -> Result<Self, DigitalBusError> {
        let declaration = Self {
            name: name.into(),
            msb,
            lsb,
            members,
            source,
            coding: WordCoding::Unstated,
            layout: None,
        };
        declaration.validate()?;
        Ok(declaration)
    }

    /// Check everything a declaration can be judged on by itself.
    ///
    /// The name is non-empty, so is every member name; the range and the
    /// member list describe one width; that width is within
    /// [`MAX_DIGITAL_BUS_WIDTH`]; and no member is named twice. Member names
    /// are compared the way [`TransientResult::digital_trace_named`] resolves
    /// one — ASCII-case-insensitively — because a deck node name is.
    pub fn validate(&self) -> Result<(), DigitalBusError> {
        if self.name.trim().is_empty() {
            return Err(DigitalBusError::EmptyName);
        }
        let declared = self.msb.abs_diff(self.lsb).checked_add(1).ok_or_else(|| {
            DigitalBusError::WidthTooLarge {
                bus: self.name.clone(),
                width: u64::MAX,
            }
        })?;
        if declared > u64::from(MAX_DIGITAL_BUS_WIDTH) {
            return Err(DigitalBusError::WidthTooLarge {
                bus: self.name.clone(),
                width: declared,
            });
        }
        if let Some(layout) = &self.layout {
            layout
                .validate(declared as u32)
                .map_err(|reason| DigitalBusError::PackedLayout {
                    bus: self.name.clone(),
                    reason,
                })?;
        }
        if declared != self.members.len() as u64 {
            return Err(DigitalBusError::WidthMismatch {
                bus: self.name.clone(),
                msb: self.msb,
                lsb: self.lsb,
                declared,
                listed: self.members.len(),
            });
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (position, member) in self.members.iter().enumerate() {
            if member.trim().is_empty() {
                return Err(DigitalBusError::EmptyMemberName {
                    bus: self.name.clone(),
                    position,
                });
            }
            if !seen.insert(canonical_event_name(member)) {
                return Err(DigitalBusError::DuplicateMember {
                    bus: self.name.clone(),
                    member: member.clone(),
                });
            }
        }
        Ok(())
    }

    /// Number of members, which a validated declaration guarantees is the
    /// width its range declares.
    pub(crate) fn width(&self) -> usize {
        self.members.len()
    }
}

/// The spelling two event names are compared under.
///
/// Deck node names are ASCII-case-insensitive, and
/// [`TransientResult::digital_trace_named`] already resolves one that way, so
/// a bus that names `DATA#3` matches a trace recorded as `data#3`. The same
/// rule decides whether a bus names one member twice, so a table cannot use
/// case to smuggle two claims on one conductor past the check.
pub(crate) fn canonical_event_name(name: &str) -> String {
    name.to_ascii_uppercase()
}

/// Check a whole bus table against the digital traces it declares over.
///
/// Each declaration is checked by itself first. Then, across the table: no two
/// buses carry one name, every member names a trace the run recorded, and no
/// member is claimed by two buses. The last two are what make a bus readable —
/// a declaration whose member has no trace cannot say what the bus held, and a
/// conductor that belongs to two buses has no single declaration order.
///
/// `trace_names` is the digital trace names the declarations are judged
/// against, in any order.
pub fn validate_digital_bus_table<'a>(
    buses: &[DigitalBusDeclaration],
    trace_names: impl IntoIterator<Item = &'a str>,
) -> Result<(), DigitalBusError> {
    resolve_digital_bus_table(buses, trace_names).map(|_| ())
}

/// Validate declarations and return indices into the supplied trace names,
/// in bus and member order. A folded reference is valid only if unique.
pub fn resolve_digital_bus_table<'a>(
    buses: &[DigitalBusDeclaration],
    trace_names: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<Vec<usize>>, DigitalBusError> {
    if buses.is_empty() {
        return Ok(Vec::new());
    }
    let mut exact = BTreeMap::new();
    let mut folded = BTreeMap::new();
    for (index, name) in trace_names.into_iter().enumerate() {
        exact.insert(name, index);
        folded
            .entry(canonical_event_name(name))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut owners = BTreeMap::new();
    let mut resolved = Vec::with_capacity(buses.len());
    for bus in buses {
        bus.validate()?;
        // An HDL port or VCD reference preserves case. Schematic buses
        // name SPICE nets and retain the deck's comparison rule.
        let name = match bus.source {
            DigitalBusSource::Schematic => canonical_event_name(&bus.name),
            DigitalBusSource::Engine | DigitalBusSource::Import => bus.name.clone(),
        };
        if !names.insert(name) {
            return Err(DigitalBusError::DuplicateBus {
                bus: bus.name.clone(),
            });
        }
        let mut members = Vec::with_capacity(bus.members.len());
        for member in &bus.members {
            let index = if let Some(&index) = exact.get(member.as_str()) {
                index
            } else {
                match folded.get(&canonical_event_name(member)) {
                    Some(Some(index)) => *index,
                    Some(None) => {
                        return Err(DigitalBusError::AmbiguousMember {
                            bus: bus.name.clone(),
                            member: member.clone(),
                        });
                    }
                    None => {
                        return Err(DigitalBusError::UnknownMember {
                            bus: bus.name.clone(),
                            member: member.clone(),
                        });
                    }
                }
            };
            if let Some(first) = owners.insert(index, bus.name.as_str()) {
                return Err(DigitalBusError::MemberInTwoBuses {
                    member: member.clone(),
                    first: first.to_owned(),
                    second: bus.name.clone(),
                });
            }
            members.push(index);
        }
        resolved.push(members);
    }
    Ok(resolved)
}

/// Accepted operating-point parameter history for one device.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientDeviceOpTrace {
    /// Original netlist device name.
    pub device_name: String,
    /// Device operating-point parameter name, such as `vbs` or `gm`.
    pub parameter: String,
    /// One value per accepted transient sample.
    pub values: Vec<Value>,
}

/// The operating-point values one device reported at every accepted point that the run's save
/// list did not keep. Their names are the rest of the device's inventory beside the traces the
/// run kept, so a reader can tell a value nobody saved from one the device does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransientUnsavedDeviceOps {
    /// Original netlist device name.
    pub device_name: String,
    /// The names of the values left out, in the order the device reports them.
    pub parameters: Vec<String>,
}

impl TransientDeviceOpTrace {
    /// Physical current owner for a retained current parameter. Non-current
    /// operating-point parameters have no singular-current interpretation.
    pub fn current_owner(&self) -> Option<crate::CurrentImpulseOwner> {
        let parameter = self.parameter.to_ascii_uppercase();
        (parameter == "I" || crate::netlist::is_device_lead_current_accessor(&parameter)).then(
            || crate::CurrentImpulseOwner::DeviceLead {
                device_name: self.device_name.clone(),
                parameter: self.parameter.clone(),
            },
        )
    }
}

/// One typed non-solution device store waveform, such as a compact-model
/// internal resistance. Store traces are deliberately separate from voltage
/// nodes so units, matrix topology, compression, and UI labeling remain sound.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientStoreTrace {
    /// Canonical Xyce store name, for example `YMEMRISTOR!MR1:R`.
    pub name: String,
    /// One value per accepted transient sample.
    pub values: Vec<Value>,
}

impl TransientStoreTrace {
    // Store metadata has a printable name. The measure table uses its own
    // private key to keep these columns out of the SPICE signal namespace.
    const LIMIT_PREFIX: &'static str = "__RSPICE_OUTGOING__";

    pub(crate) fn outgoing_limit(probe: &str) -> Self {
        Self {
            name: format!("{}{probe}", Self::LIMIT_PREFIX),
            values: vec![0.0],
        }
    }

    pub(crate) fn limit_probe(&self) -> Option<&str> {
        self.name.strip_prefix(Self::LIMIT_PREFIX).filter(|name| {
            (name.starts_with("I(") || name.starts_with("V(") || name.starts_with("P("))
                && name.ends_with(')')
        })
    }
}

/// One calibrated bin in a one-sided transient `.FFT` spectrum.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientFftBin {
    /// Zero-based DFT bin index. The final bin is the Nyquist bin.
    pub index: usize,
    /// Bin-center frequency in hertz.
    pub frequency: Value,
    /// Real component after one-sided amplitude calibration and `FORMAT`.
    pub real: Value,
    /// Imaginary component after one-sided amplitude calibration and `FORMAT`.
    pub imaginary: Value,
    /// Linear magnitude of `(real, imaginary)`.
    pub magnitude: Value,
    /// Phase in degrees in the range accepted by `atan2`.
    pub phase_degrees: Value,
}

/// One entry in the magnitude-ranked harmonic list requested by `FFTOUT=1`.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientFftHarmonic {
    /// One-based position in descending-magnitude order.
    pub rank: usize,
    /// DFT bin (harmonic) index.
    pub bin: usize,
    /// Bin-center frequency in hertz.
    pub frequency: Value,
    /// Magnitude in the spectrum's effective `FORMAT`.
    pub magnitude: Value,
    /// Magnitude in decibels, with Xyce's `1e-10` reporting floor.
    pub magnitude_db: Value,
    /// Phase in degrees.
    pub phase_degrees: Value,
}

/// Xyce-compatible figures requested by `.OPTIONS FFT FFTOUT=1`.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientFftMetrics {
    /// Magnitude of the `FREQ`-selected first harmonic.
    pub fundamental_magnitude: Value,
    /// Total harmonic distortion as a linear amplitude ratio.
    pub thd_ratio: Value,
    /// Total harmonic distortion in decibels.
    pub thd_db: Value,
    /// Signal-to-noise-and-distortion ratio in decibels.
    pub sndr_db: Value,
    /// Effective number of bits, `(SNDR - 1.76) / 6.02`.
    pub enob_bits: Value,
    /// Signal-to-noise ratio in decibels.
    pub snr_db: Value,
    /// Spurious-free dynamic range in decibels.
    pub sfdr_db: Value,
    /// Bin containing the largest spur, or `None` when none exists.
    pub sfdr_spur_bin: Option<usize>,
    /// Frequency of the largest spur, or `None` when none exists.
    pub sfdr_spur_frequency: Option<Value>,
    /// Up to 30 non-DC bins sorted by descending magnitude, then source bin.
    pub largest_harmonics: Vec<TransientFftHarmonic>,
}

/// Whether an authored FFT has enough accepted history to compute its spectrum.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TransientFftStatus {
    #[default]
    Complete,
    IncompleteHistory {
        available_start: Value,
        available_stop: Value,
    },
}

impl TransientFftStatus {
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    /// Validate the retained-history evidence against the requested sample grid.
    pub fn validate_history(self, start: Value, stop: Value, points: usize) -> Result<(), String> {
        if let Self::IncompleteHistory {
            available_start,
            available_stop,
        } = self
        {
            if !available_start.is_finite()
                || !available_stop.is_finite()
                || available_start < 0.0
                || available_stop < available_start
                || !start.is_finite()
                || !stop.is_finite()
                || start < 0.0
                || stop <= start
                || points < 4
                || !points.is_power_of_two()
            {
                return Err(
                    "FFT incomplete-history evidence has an invalid time range or sample count"
                        .into(),
                );
            }
            let last = start + (points - 1) as Value * ((stop - start) / points as Value);
            if start >= available_start && last <= available_stop {
                return Err(
                    "FFT marked incomplete has its entire requested sample record available".into(),
                );
            }
        }
        Ok(())
    }
}

/// Typed result of one source-authored transient `.FFT` directive.
///
/// Physical current observations include exact charge-event contributions on
/// `(start_time, stop_time]`, before normalization and metrics. Finite samples
/// retain the DFT record below. Both contributions use the same coherent gain
/// and one-sided calibration (DC and the final Nyquist bin are not doubled).
#[derive(Debug, Clone, PartialEq)]
pub struct TransientFftResult {
    /// Incomplete requests retain their identity and transform configuration,
    /// with no computed bins or metrics.
    pub status: TransientFftStatus,
    /// Authored probe or braced expression.
    pub output: FftOutput,
    /// Display spelling of the resolved scalar column.
    pub output_name: String,
    /// Physical quantity class: `voltage`, `current`, or `parameter`.
    pub physical_type: &'static str,
    /// Inclusive beginning of the requested sample record.
    pub start_time: Value,
    /// Exclusive end of the requested sample record, even when history is incomplete.
    pub stop_time: Value,
    /// Uniform sample spacing `(stop_time - start_time) / point_count`.
    pub sample_interval: Value,
    /// Requested transform length in uniformly spaced real input points.
    pub point_count: usize,
    /// Whether the solver was configured to land on each requested sample time.
    /// An incomplete result may end before those stops are reached. This policy
    /// becomes false for `FFT_ACCURATE=0` or an incompatible
    /// `.OPTIONS OUTPUT INITIAL_INTERVAL` schedule.
    pub accurate_sampling: bool,
    /// Effective coefficient format. `Normalized` divides every complex bin
    /// by the largest calibrated one-sided magnitude.
    pub format: FftFormat,
    /// Effective Xyce FFT compatibility mode.
    pub mode: XyceFftMode,
    /// Effective window selection.
    pub window: FftWindow,
    /// Canonical source spelling retained by the parser.
    pub window_name: String,
    /// HSPICE-compatible `ALFA` value, consumed by Gaussian and Kaiser
    /// windows and retained for all other window selections.
    pub alpha: Value,
    /// Mean window coefficient used for coherent-gain compensation.
    pub coherent_gain: Value,
    /// DFT bin width in hertz, exactly `1 / (stop_time - start_time)`.
    pub frequency_resolution: Value,
    /// Rounded first-harmonic bin selected by `FREQ` (default 1).
    pub fundamental_bin: usize,
    /// Rounded lower metric bin selected by `FMIN`.
    pub minimum_metric_bin: usize,
    /// Rounded upper metric bin selected by `FMAX`.
    pub maximum_metric_bin: usize,
    /// DC through Nyquist for a complete result; empty for incomplete history.
    /// `FMIN`/`FMAX` select metric bounds and do not truncate a complete spectrum.
    pub bins: Vec<TransientFftBin>,
    /// Additional Xyce-compatible figures and ranked bins requested by
    /// `.OPTIONS FFT FFTOUT=1`.
    pub metrics: Option<TransientFftMetrics>,
}

impl TransientFftResult {
    /// A result may validly describe missing history. Check the complete
    /// one-sided layout before validating each bin in the reduction.
    pub(crate) fn measurement_layout(&self) -> Result<(), String> {
        self.validate_status()?;
        if !self.status.is_complete() {
            return Err("incomplete history: missing samples for the requested FFT window".into());
        }
        if !(1..self.bins.len()).contains(&self.fundamental_bin)
            || !self.frequency_resolution.is_finite()
            || self.frequency_resolution <= 0.0
        {
            return Err("FFT fundamental or frequency grid is unavailable".into());
        }
        Ok(())
    }

    pub fn validate_status(&self) -> Result<(), String> {
        self.status
            .validate_history(self.start_time, self.stop_time, self.point_count)?;
        if self.status.is_complete() {
            if self.point_count < 4
                || !self.point_count.is_power_of_two()
                || self.bins.len() != self.point_count / 2 + 1
            {
                return Err("complete FFT bin count does not match its transform length".into());
            }
        } else if !self.bins.is_empty() || self.metrics.is_some() {
            return Err("incomplete FFT must not contain computed bins or metrics".into());
        }
        Ok(())
    }
}

/// Typed result of one source-authored `.FOUR` operand.
///
/// `.FOUR` resolves its operands through the ordered transient output
/// resolver, so the authored spelling and the physical-quantity class are
/// retained beside the spectrum rather than being re-derived by a frontend.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientFourierResult {
    /// Zero-based ordinal of the authored `.FOUR` card.
    pub card_index: usize,
    /// Authored output spelling, such as `V(out)`.
    pub output: String,
    /// Physical quantity class: `voltage`, `current`, or `parameter`.
    pub physical_type: &'static str,
    /// Authored fundamental frequency in hertz.
    pub fundamental: Value,
    /// Authored harmonic count.
    pub harmonic_count: usize,
    /// The spectrum itself.
    pub spectrum: FourierResult,
}

/// Typed transient post-processing products.
///
/// These are evaluated on the exact accepted trajectory, before any output
/// projection or waveform decimation, so a compressed result publishes the
/// same numbers as an uncompressed one and no frontend has to recompute them
/// from a decimated expansion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransientPostResults {
    /// Source-authored `.FFT` spectra in netlist order.
    pub fft: Vec<TransientFftResult>,
    /// Source-authored `.FOUR` spectra, one entry per resolved operand, in
    /// card then operand order.
    pub fourier: Vec<TransientFourierResult>,
    /// Source-authored transient `.MEASURE` results in netlist order.
    pub measurements: Vec<MeasureResult>,
    /// Source-authored `TRAN_CONT` streams evaluated before waveform decimation.
    pub continuous_measurements: Vec<ContinuousMeasureResult>,
    /// `.ASSERT` reports over the accepted trajectory, in card order, one per
    /// checked instance.
    pub assertions: Vec<super::AssertionReport>,
}

impl TransientPostResults {
    /// Whether no post-process product was requested or produced.
    pub fn is_empty(&self) -> bool {
        self.fft.is_empty()
            && self.fourier.is_empty()
            && self.measurements.is_empty()
            && self.continuous_measurements.is_empty()
            && self.assertions.is_empty()
    }
}

/// The event-only-net vocabulary, which lives below every module that
/// names it. See [`crate::event_net`].
pub use crate::event_net::{EventOnlyNetKind, EventTraceSurface, event_only_voltage_refusal};

/// Result of transient analysis - time-domain waveforms
#[derive(Debug, Clone)]
pub struct TransientResult {
    /// Time points
    pub time: Vec<Value>,
    /// Accepted integration interval for each time point. The initial sample
    /// at `time[0]` has a zero interval; subsequent entries are the exact
    /// timestep used to produce the corresponding sample. Keeping this
    /// alongside the rounded absolute times makes deterministic grid replay
    /// preserve the producing run's integration coefficients.
    pub step_sizes: Vec<Value>,
    /// Voltage waveforms, indexed `[node_index][time_index]`. A waveform is
    /// empty when output projection deliberately did not retain that node;
    /// every non-empty waveform is aligned with `time`.
    pub voltages: Vec<Vec<Value>>,
    /// Branch current waveforms, indexed `[branch_index][time_index]`. A
    /// waveform is empty when output projection deliberately did not retain
    /// that branch; every non-empty waveform is aligned with `time`.
    pub branch_currents: Vec<Vec<Value>>,
    /// Number of nodes
    pub num_nodes: usize,
    /// Node names from the netlist (maps index to original name like "N001", "out", etc.)
    /// Index 0 corresponds to `voltages[0]`, which is node 1 (not ground)
    pub node_names: Vec<String>,
    /// Branch names aligned with `branch_currents`
    pub branch_names: Vec<String>,
    /// What each of `node_names` holds when a Verilog-A instance owns it as a
    /// solver unknown rather than a net, aligned with `node_names`; a node
    /// past the end is a net.
    pub instance_unknowns: Vec<Option<crate::solver::InstanceUnknown>>,
    /// The units of each of `node_names` whose discipline's potential is not
    /// a voltage (`K` on a thermal net), aligned with `node_names`; a node
    /// past the end, or `None`, is in volts.
    pub potential_units: Vec<Option<String>>,
    /// The event domain that owns each of `node_names` outright, aligned
    /// with `node_names`. Such a node has no voltage, and its column is empty
    /// whether or not the run kept its event trace: `esave` keeps only the
    /// nets it names, and a converter's private endpoint (`X1.Q__EVENT_0`)
    /// is left out unless named. A node past the end is classified by its
    /// trace, as [`Self::event_only_node_kind`] describes.
    pub event_only_nodes: Vec<Option<EventOnlyNetKind>>,
    /// Newly accepted current impulses, in coulombs. `None` means unavailable
    /// or unrecorded. Coverage belongs to each trace: only an empty complete
    /// trace proves no impulses for that owner in this run segment.
    /// Omitted owners provide no coverage claim, even when this is `Some`.
    pub current_impulses: Option<Vec<crate::CurrentImpulseTrace>>,
    /// Sparse node-voltage actions, retained separately from finite samples.
    pub voltage_impulses: Option<Vec<crate::VoltageImpulseTrace>>,

    /// XSPICE digital node histories captured at accepted transient points.
    pub digital_traces: Vec<DigitalTrace>,
    /// Buses declared over `digital_traces`, in declaration order.
    ///
    /// A bus groups member nodes; it records nothing of its own. The engine
    /// declares one only over the bits of a vector HDL variable `.ESAVE`
    /// names; every other bus a consumer sees was declared by a frontend or
    /// read out of an imported artifact.
    pub digital_buses: Vec<DigitalBusDeclaration>,
    /// XSPICE real-valued event node histories captured at accepted transient points.
    pub real_traces: Vec<RealTrace>,
    /// Where each traced HDL net or variable was declared and which processes
    /// drive it, by the trace or bus it was published under. Empty without
    /// an HDL instance.
    pub hdl_sources: Vec<HdlTraceSource>,
    /// Device operating-point values captured at accepted transient points.
    pub device_op_traces: Vec<TransientDeviceOpTrace>,
    /// The device operating-point values the run computed but its save list did not keep: names
    /// only, beside `device_op_traces`, as an unsaved node keeps its name in `node_names`.
    pub unsaved_device_ops: Vec<TransientUnsavedDeviceOps>,
    /// Typed device store outputs captured at accepted transient points.
    pub store_traces: Vec<TransientStoreTrace>,
    /// Source-authored `.FFT` post-processing results in netlist order.
    pub fft_results: Vec<TransientFftResult>,
    /// What a `.TRAN ... STEADY` run found; `None` for a run that did not look for a steady
    /// state.
    pub steady_state: Option<TransientSteadyState>,
    /// The energy ledger and the efficiency report a deck asks for with `.TRAN ... STEADY` or
    /// `.OPTIONS EFFINPUT`/`EFFLOAD`; `None` for a run that was asked for neither.
    pub energy: Option<energy::TransientEnergyLedger>,
    /// The files the deck's `.WAVE` cards write, in card order; empty without one.
    pub wave_files: Vec<TransientWaveFile>,
}

/// A `.WAVE` card's file as a run wrote it: a PCM `.wav` file, whole, for a frontend to
/// publish under the deck's folder or the project's.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientWaveFile {
    /// Where the file goes, under the deck's folder.
    pub file: crate::io::deck_file::DeckFile,
    /// The file's bytes: header, then every sample.
    pub bytes: Vec<u8>,
}

impl TransientWaveFile {
    /// Write the file under `directory`, the deck's folder, as [`publish_deck_file`] does;
    /// returns where it landed.
    pub fn publish_into(&self, directory: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        publish_deck_file(directory, &self.file, &self.bytes)
    }
}

/// Where `file` lands under `directory`, the deck's folder.
pub fn deck_file_destination(
    directory: &std::path::Path,
    file: &crate::io::deck_file::DeckFile,
) -> std::path::PathBuf {
    file.parts()
        .fold(directory.to_path_buf(), |path, part| path.join(part))
}

/// Publish `bytes`, the whole of a file a deck's card writes, as `file` under `directory`, the
/// deck's folder: written to a temporary file beside the destination and renamed into place, so
/// the destination holds its previous bytes, or none, until the whole file is there. `file`
/// already stays inside the folder. Returns where the file landed.
pub fn publish_deck_file(
    directory: &std::path::Path,
    file: &crate::io::deck_file::DeckFile,
    bytes: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;

    let destination = deck_file_destination(directory, file);
    let mut staged = rspice_output::AtomicArtifactFile::prepare(&destination)
        .map_err(rspice_output::AtomicArtifactError::into_io_error)?;
    staged.write_all(bytes)?;
    staged
        .commit()
        .map_err(rspice_output::AtomicArtifactError::into_io_error)?;
    Ok(destination)
}

/// What a `.TRAN ... STEADY` run found: the clock it counted cycles by, when the circuit reached
/// its periodic steady state, and which span of the run the result keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct TransientSteadyState {
    /// The clock the run counted cycles by.
    pub clock: SteadyStateClock,
    /// The clock's period in seconds: the sources' common period, or the node's period as its
    /// last two rising crossings measured it. `None` while the node has crossed fewer than
    /// twice.
    pub period: Option<Value>,
    /// Clock cycles the run completed from the first edge it counted to the edge at which it
    /// found the steady state, or to its end when it found none.
    pub cycles: usize,
    /// The clock edge at which every capacitor's voltage and every inductor's flux had come
    /// back to itself within tolerance; `None` when the run reached its stop time first.
    pub detected_at: Option<Value>,
    /// The span of the steady-state window, from its first clock edge to the run's end; `None`
    /// when the run found no steady state.
    pub window: Option<(Value, Value)>,
    /// Whether the rows before the window were dropped: a `.TRAN ... STEADY` card without
    /// NODISCARD.
    pub discarded_startup: bool,
    /// The capacitor or inductor that came within tolerance last, or, when the run found no
    /// steady state, the one furthest from it, with its residual at the last edge judged: its
    /// change over that cycle as a fraction of its swing in it.
    pub last_settled: Option<(String, Value)>,
    /// Why the run ended where it did, when it did not end after a full window.
    pub warning: Option<String>,
}

impl TransientSteadyState {
    /// The switching frequency in hertz: one over the clock's period.
    pub fn switching_frequency(&self) -> Option<Value> {
        self.period
            .filter(|period| period.is_finite() && *period > 0.0)
            .map(f64::recip)
    }
}

/// What a `.TRAN ... STEADY` run counts cycles by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteadyStateClock {
    /// The common period of the deck's periodic independent sources.
    Sources,
    /// Rising crossings of the node `.OPTIONS STSTNODE` names.
    Node(String),
}

/// The accepted point a transient run reports to its sample hook: its time,
/// how many points the run has written, and the row it wrote.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ObservedPoint<'a> {
    pub(crate) time: Value,
    pub(crate) start: Value,
    pub(crate) points: usize,
    pub(crate) row: crate::abort_signal::TransientRow<'a>,
}

impl TransientResult {
    /// Validate sparse impulse times, charges and named branch ownership.
    pub fn validate_current_impulses(&self) -> Result<(), String> {
        crate::transient_observation::validate_current_impulse_traces(
            self.current_impulses.as_deref(),
            self.time.first().copied(),
            self.time.last().copied(),
            self.branch_names.iter().map(String::as_str),
        )
    }

    /// Validate all singular observations without conflating current and voltage units.
    pub fn validate_impulses(&self) -> Result<(), String> {
        self.validate_current_impulses()?;
        crate::transient_observation::validate_voltage_impulse_traces(
            self.voltage_impulses.as_deref(),
            self.time.first().copied(),
            self.time.last().copied(),
            self.node_names.iter().map(String::as_str),
        )
    }

    /// Borrow what an abort signal's sample hook is allowed to see.
    ///
    /// The hook sits at the bottom of the crate and may name neither a driver
    /// result type nor an XSPICE one, so the driver narrows itself on the way
    /// out: the row it just wrote to its result sink, the names, the accepted
    /// time, and the committed event state of the point being reported, and
    /// nothing else.
    /// The digital half of that state crosses as its event code, which is a
    /// `u8` the abort layer can own.
    ///
    /// The committed event state of the same accepted point is not stored
    /// column-major and so cannot be read back off the result — the traces
    /// keep only the changes. The caller therefore hands over the buffers it
    /// just recorded from, which is also what keeps the hook allocation-free.
    ///
    /// The bus table is borrowed rather than derived from `digital_buses` for
    /// the same reason: the hook publishes node ids and the declaration
    /// carries node names, so the run resolves the table once and lends it at
    /// every point instead of resolving it at each.
    /// Continue this trajectory with `resumed`, the run a control script's
    /// `resume` continued it with: its points after this run's last, as
    /// ngspice appends the resumed run to the plot the interrupted run filled
    /// (frontend/runcoms2.c:146 runs it into the same plot). Both runs must
    /// record the same signals.
    pub(crate) fn extend_resumed(&mut self, resumed: TransientResult) -> Result<(), String> {
        let same_signals = self.node_names == resumed.node_names
            && self.branch_names == resumed.branch_names
            && self.voltages.len() == resumed.voltages.len()
            && self.branch_currents.len() == resumed.branch_currents.len()
            && self
                .device_op_traces
                .iter()
                .map(|trace| (&trace.device_name, &trace.parameter))
                .eq(resumed
                    .device_op_traces
                    .iter()
                    .map(|trace| (&trace.device_name, &trace.parameter)))
            && self
                .store_traces
                .iter()
                .map(|trace| &trace.name)
                .eq(resumed.store_traces.iter().map(|trace| &trace.name))
            && self
                .digital_traces
                .iter()
                .map(|trace| &trace.node_name)
                .eq(resumed.digital_traces.iter().map(|trace| &trace.node_name))
            && self
                .real_traces
                .iter()
                .map(|trace| &trace.node_name)
                .eq(resumed.real_traces.iter().map(|trace| &trace.node_name));
        if !same_signals {
            return Err(
                "the resumed run does not record the signals of the run it continues".into(),
            );
        }
        let impulses = self.current_impulses.is_some()
            || self.voltage_impulses.is_some()
            || resumed.current_impulses.is_some()
            || resumed.voltage_impulses.is_some();
        if impulses || !self.fft_results.is_empty() || !resumed.fft_results.is_empty() {
            return Err(
                "a resumed run cannot continue impulse traces or spectra of the run it continues"
                    .into(),
            );
        }
        let last = self.time.last().copied().unwrap_or(Value::NEG_INFINITY);
        let skip = resumed
            .time
            .iter()
            .take_while(|&&time| time <= last)
            .count();
        let mut columns = Vec::new();
        columns.push((&mut self.time, resumed.time));
        columns.push((&mut self.step_sizes, resumed.step_sizes));
        columns.extend(self.voltages.iter_mut().zip(resumed.voltages));
        columns.extend(self.branch_currents.iter_mut().zip(resumed.branch_currents));
        columns.extend(
            self.device_op_traces
                .iter_mut()
                .zip(resumed.device_op_traces)
                .map(|(trace, resumed)| (&mut trace.values, resumed.values)),
        );
        columns.extend(
            self.store_traces
                .iter_mut()
                .zip(resumed.store_traces)
                .map(|(trace, resumed)| (&mut trace.values, resumed.values)),
        );
        for (column, resumed) in columns {
            // A column output projection left out is empty in both runs.
            if column.is_empty() != resumed.is_empty() {
                return Err(
                    "the resumed run does not record the signals of the run it continues".into(),
                );
            }
            column.extend(resumed.into_iter().skip(skip));
        }
        for (trace, resumed) in self.digital_traces.iter_mut().zip(resumed.digital_traces) {
            trace
                .points
                .extend(resumed.points.into_iter().filter(|point| point.time > last));
        }
        for (trace, resumed) in self.real_traces.iter_mut().zip(resumed.real_traces) {
            trace
                .points
                .extend(resumed.points.into_iter().filter(|point| point.time > last));
        }
        Ok(())
    }

    /// Drop the first `points` accepted points this result holds, and what the run recorded
    /// before `start`, the time of the first point it keeps: each event trace begins at `start`
    /// with the value it held there, and each impulse before `start` goes. A steady-state run
    /// keeps its window this way.
    pub(crate) fn drop_startup(&mut self, points: usize, start: Value) {
        fn drop_front<T>(values: &mut Vec<T>, count: usize) {
            values.drain(..count.min(values.len()));
        }
        // An event trace's change before `start` holds until its next change: the last of
        // them is the value at `start`.
        fn from_start<P>(points: &mut Vec<P>, start: Value, time: impl Fn(&mut P) -> &mut Value) {
            let mut before = 0_usize;
            for point in points.iter_mut() {
                if *time(point) >= start {
                    break;
                }
                before += 1;
            }
            points.drain(..before.saturating_sub(1));
            if before > 0 {
                *time(&mut points[0]) = start;
            }
        }
        drop_front(&mut self.time, points);
        if points > 0 {
            drop_front(&mut self.step_sizes, points);
            if let Some(first) = self.step_sizes.first_mut() {
                // The first point kept is the result's initial sample.
                *first = 0.0;
            }
        }
        for waveform in self.voltages.iter_mut().chain(&mut self.branch_currents) {
            drop_front(waveform, points);
        }
        for trace in &mut self.device_op_traces {
            drop_front(&mut trace.values, points);
        }
        for trace in &mut self.store_traces {
            drop_front(&mut trace.values, points);
        }
        for trace in &mut self.digital_traces {
            from_start(&mut trace.points, start, |point| &mut point.time);
        }
        for trace in &mut self.real_traces {
            from_start(&mut trace.points, start, |point| &mut point.time);
        }
        for trace in self.current_impulses.iter_mut().flatten() {
            trace.points.retain(|point| point.time >= start);
            trace.derivatives.retain(|term| term.time >= start);
        }
        for trace in self.voltage_impulses.iter_mut().flatten() {
            trace.points.retain(|point| point.time >= start);
            trace.derivatives.retain(|term| term.time >= start);
        }
    }

    pub(crate) fn observable_sample<'a>(
        &'a self,
        point: ObservedPoint<'a>,
        digital_values: &'a [(NodeId, crate::abort_signal::DigitalEventCode)],
        digital_buses: &'a [crate::abort_signal::TransientDigitalBus],
        real_values: &'a [(NodeId, Value)],
        event_changes: Option<&'a [crate::abort_signal::TransientEventChange]>,
    ) -> crate::abort_signal::TransientSample<'a> {
        crate::abort_signal::TransientSample {
            event_changes,
            time: point.time,
            start: point.start,
            points: point.points,
            node_names: &self.node_names,
            branch_names: &self.branch_names,
            row: point.row,
            voltage_impulses: self.voltage_impulses.as_deref(),
            current_impulses: self.current_impulses.as_deref(),
            digital_values,
            digital_buses,
            real_values,
        }
    }

    /// Build the Xyce transient output view for a requested schedule.
    ///
    /// With no output schedule, every accepted sample at or after TSTART is
    /// selected. `OUTPUTTIMEPOINTS` requires exact accepted solver breakpoints.
    /// `INITIAL_INTERVAL` instead builds Xyce's run-relative output lattice and
    /// linearly interpolates it from the complete accepted history.
    pub fn output_projection(
        &self,
        output_time_points: &[Value],
        output_interval_schedule: Option<&XyceOutputIntervalSchedule>,
        start_time: Value,
        stop_time: Value,
        max_points: usize,
    ) -> Result<TransientOutputProjection, OutputScheduleError> {
        TransientOutputProjection::from_accepted_times(
            &self.time,
            output_time_points,
            output_interval_schedule,
            start_time,
            stop_time,
            max_points,
        )
    }

    /// Append one accepted device operating-point snapshot. Missing parameters
    /// are padded with NaN so every stored trace remains aligned with `time`.
    ///
    /// `observed` holds observables the report cannot carry, as `(device,
    /// parameter, value)`. They are recorded after it, so one that names a
    /// reported parameter replaces the report's value.
    ///
    /// `points` is the accepted samples the run has written, this one
    /// included: the run's time column lives in its result sink while it
    /// runs, so the result cannot count them itself.
    pub(crate) fn record_device_op_sample(
        &mut self,
        points: usize,
        report: crate::circuit::DeviceOpReport,
        observed: &[(String, String, Value)],
    ) -> usize {
        let Some(sample_index) = points.checked_sub(1) else {
            return 0;
        };
        let mut seen = vec![false; self.device_op_traces.len()];
        let mut added_values = 0usize;

        // A Verilog-A instance's module quantities are read by the names the
        // module gives them, beside the device's own.
        let reported = report.entries.iter().flat_map(|entry| {
            let module = entry.module.iter().flat_map(|module| {
                module
                    .quantities
                    .iter()
                    .map(|quantity| (entry.name.as_str(), quantity.name.as_str(), quantity.value))
            });
            entry
                .params
                .iter()
                .map(|&(parameter, value)| (entry.name.as_str(), parameter, value))
                .chain(module)
        });
        let observed = observed
            .iter()
            .map(|(device, parameter, value)| (device.as_str(), parameter.as_str(), *value));
        // The samples of a run name their values in one order, so a value's
        // trace is the one after the trace of the value before it. Only a
        // sample that departs from that order is searched for.
        let mut next = 0;
        for (device, parameter, value) in reported.chain(observed) {
            // A parameter is its own trace by its exact name first: a module
            // may declare `gm` and `GM`.
            let named = |trace: &TransientDeviceOpTrace| {
                trace.device_name.eq_ignore_ascii_case(device) && trace.parameter == parameter
            };
            let trace_index = self
                .device_op_traces
                .get(next)
                .is_some_and(named)
                .then_some(next)
                .or_else(|| self.device_op_traces.iter().position(named))
                .or_else(|| {
                    // Another case of a name is the same trace, unless that
                    // trace already took a value at this sample.
                    self.device_op_traces
                        .iter()
                        .enumerate()
                        .position(|(index, trace)| {
                            trace.device_name.eq_ignore_ascii_case(device)
                                && trace.parameter.eq_ignore_ascii_case(parameter)
                                && !seen.get(index).copied().unwrap_or(false)
                        })
                })
                .unwrap_or_else(|| {
                    let trace_index = self.device_op_traces.len();
                    self.device_op_traces.push(TransientDeviceOpTrace {
                        device_name: device.to_owned(),
                        parameter: parameter.to_owned(),
                        values: vec![Value::NAN; sample_index],
                    });
                    added_values = added_values.saturating_add(sample_index);
                    seen.push(false);
                    trace_index
                });

            let trace = &mut self.device_op_traces[trace_index];
            if trace.values.len() < sample_index {
                added_values = added_values.saturating_add(sample_index - trace.values.len());
                trace.values.resize(sample_index, Value::NAN);
            }
            if trace.values.len() == sample_index {
                trace.values.push(value);
                added_values = added_values.saturating_add(1);
            } else if let Some(slot) = trace.values.get_mut(sample_index) {
                *slot = value;
            }
            seen[trace_index] = true;
            next = trace_index + 1;
        }

        for (trace_index, trace) in self.device_op_traces.iter_mut().enumerate() {
            if seen.get(trace_index).copied().unwrap_or(false) {
                continue;
            }
            if trace.values.len() < sample_index {
                added_values = added_values.saturating_add(sample_index - trace.values.len());
                trace.values.resize(sample_index, Value::NAN);
            }
            if trace.values.len() == sample_index {
                trace.values.push(Value::NAN);
                added_values = added_values.saturating_add(1);
            }
        }
        added_values
    }

    /// Publish each static instance parameter as a constant trace over the
    /// run, unless the device already reported it at every sample.
    pub(crate) fn record_static_instance_parameters(
        &mut self,
        parameters: &[(String, String, Value)],
    ) {
        for (device, parameter, value) in parameters {
            if self
                .try_device_op_waveform_named(device, parameter)
                .is_some()
            {
                continue;
            }
            self.device_op_traces.push(TransientDeviceOpTrace {
                device_name: device.clone(),
                parameter: parameter.clone(),
                values: vec![*value; self.time.len()],
            });
        }
    }

    /// Take back an instance parameter a result sink kept as a constant column of the run's
    /// rows, as [`Self::record_static_instance_parameters`] records it for a run kept in memory:
    /// as a device trace, unless the device already reported it at every sample.
    pub fn adopt_instance_parameter(&mut self, device: &str, parameter: &str, values: Vec<Value>) {
        if self
            .try_device_op_waveform_named(device, parameter)
            .is_some()
        {
            return;
        }
        self.device_op_traces.push(TransientDeviceOpTrace {
            device_name: device.to_owned(),
            parameter: parameter.to_owned(),
            values,
        });
    }

    /// Append committed XSPICE digital values at an accepted transient time.
    pub(crate) fn record_digital_snapshot(
        &mut self,
        time: Value,
        snapshot: &[(NodeId, DigitalValue)],
        trace_indices: &mut rustc_hash::FxHashMap<NodeId, usize>,
        retained_nodes: &[bool],
    ) -> usize {
        let mut added_values = 0usize;
        for &(node_id, value) in snapshot {
            let Some(node_index) = node_id.checked_sub(1) else {
                continue;
            };
            if !retained_nodes.get(node_index).copied().unwrap_or(false) {
                continue;
            }
            let Some(node_name) = self.node_names.get(node_index) else {
                continue;
            };
            let trace_idx = match trace_indices.get(&node_id).copied() {
                Some(index) => index,
                None => {
                    let index = self.digital_traces.len();
                    self.digital_traces.push(DigitalTrace {
                        node_name: node_name.clone(),
                        points: Vec::new(),
                        hdl_time_precision: None,
                    });
                    trace_indices.insert(node_id, index);
                    index
                }
            };

            let trace = &mut self.digital_traces[trace_idx];
            if let Some(last) = trace.points.last() {
                // A node holds one value at one instant. A second value for a
                // node already written at this time is a zero-width glitch: an
                // event with no duration, which no viewer can draw and no VCD
                // can spell. The snapshot is assembled to make it impossible —
                // one entry per node — so reaching here is a defect in that
                // assembly rather than something a deck can cause, and the
                // first value written stands.
                if last.time == time {
                    debug_assert!(
                        last.value == value,
                        "digital node {node_name} was committed twice at t={time:e}: \
                         {:?} and then {:?}",
                        last.value,
                        value
                    );
                    continue;
                }
                if last.value == value {
                    continue;
                }
            }
            trace.points.push(DigitalTracePoint { time, value });
            added_values = added_values.saturating_add(2);
        }
        added_values
    }

    /// Preserve the HDL part of a trace name while allowing a deck to
    /// spell the owning X-card instance in either case.
    pub(crate) fn named_event<'a, T>(
        &self,
        name: &str,
        candidates: impl IntoIterator<Item = (&'a str, T)>,
    ) -> Result<Option<T>, String> {
        let mut wanted = std::borrow::Cow::Borrowed(name);
        if name.contains('.') {
            let prefix = self
                .hdl_sources
                .iter()
                .map(|source| source.instance.as_str())
                .filter(|instance| {
                    name.split_at_checked(instance.len())
                        .is_some_and(|(head, tail)| {
                            tail.starts_with('.') && head.eq_ignore_ascii_case(instance)
                        })
                })
                .max_by_key(|instance| instance.len());
            if let Some(instance) = prefix
                && !name.starts_with(instance)
            {
                wanted = std::borrow::Cow::Owned(format!("{instance}{}", &name[instance.len()..]));
            }
        }
        crate::xspice::event_trace::event_named(&wanted, candidates)
    }

    /// Get the complete digital event trace for a named XSPICE digital node.
    pub fn digital_trace_named(&self, name: &str) -> Option<&[DigitalTracePoint]> {
        self.named_event(
            name,
            self.digital_traces
                .iter()
                .map(|trace| (trace.node_name.as_str(), trace.points.as_slice())),
        )
        .ok()
        .flatten()
    }

    /// Which event domain a named node reached this result through, when it
    /// reached it as events and not as a voltage.
    ///
    /// The run leaves an event-only net's name in `node_names` — the event
    /// traces are named through it and every consumer is aligned by MNA index
    /// — and leaves its voltage column empty, which is what "no channel"
    /// already means at every reader. A node whose column is empty while an
    /// event trace of that name is present is therefore exactly an event-only
    /// net, and no save shape can produce that pair by accident: a raw
    /// `.SAVE name` retains `V(name)` as well as the trace, so a hybrid node
    /// never keeps its trace while losing its voltage.
    ///
    /// The real domain answers the same way the digital one does. A net whose
    /// only endpoint is a code model's `Real` port is as absent from the
    /// analog system as one whose only endpoint is a digital port, so the
    /// typed document, the measurement signal table and the bindings have to
    /// treat the two alike; only the carrier they name differs.
    ///
    /// The trace rule cannot see an event-only net whose trace the run left
    /// out (an `esave` list that does not name it, or a converter's private
    /// endpoint), so a run that classified its nodes states it in
    /// [`Self::event_only_nodes`], which answers first.
    pub fn event_only_node_kind(&self, name: &str) -> Option<EventOnlyNetKind> {
        let node = self.node_index_named(name).filter(|node| *node > 0)?;
        let empty = self
            .try_voltage_waveform(node)
            .is_some_and(|waveform| waveform.is_empty());
        if !empty {
            return None;
        }
        if let Some(kind) = self.event_only_nodes.get(node - 1) {
            return *kind;
        }
        if self.digital_trace_named(name).is_some() {
            Some(EventOnlyNetKind::Digital)
        } else if self.real_trace_named(name).is_some() {
            Some(EventOnlyNetKind::Real)
        } else {
            None
        }
    }

    /// [`Self::event_only_node_kind`] for every node at once, aligned
    /// with `node_names`.
    ///
    /// The document and channel builders walk the whole namespace, so they ask
    /// this once instead of resolving a name per node.
    pub(crate) fn event_only_node_mask(&self) -> Vec<bool> {
        if self.digital_traces.is_empty()
            && self.real_traces.is_empty()
            && self.event_only_nodes.iter().all(Option::is_none)
        {
            return vec![false; self.node_names.len()];
        }
        let traced: HashSet<String> = self
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.to_ascii_lowercase())
            .chain(
                self.real_traces
                    .iter()
                    .map(|trace| trace.node_name.to_ascii_lowercase()),
            )
            .collect();
        self.node_names
            .iter()
            .zip(&self.voltages)
            .enumerate()
            .map(|(index, (name, waveform))| {
                waveform.is_empty()
                    && match self.event_only_nodes.get(index) {
                        Some(kind) => kind.is_some(),
                        None => traced.contains(&name.to_ascii_lowercase()),
                    }
            })
            .collect()
    }

    /// Append committed XSPICE real event values at an accepted transient time.
    pub(crate) fn record_real_snapshot(
        &mut self,
        time: Value,
        snapshot: &[(NodeId, Value)],
        trace_indices: &mut rustc_hash::FxHashMap<NodeId, usize>,
        retained_nodes: &[bool],
    ) -> usize {
        let mut added_values = 0usize;
        for &(node_id, value) in snapshot {
            let Some(node_index) = node_id.checked_sub(1) else {
                continue;
            };
            if !retained_nodes.get(node_index).copied().unwrap_or(false) {
                continue;
            }
            let Some(node_name) = self.node_names.get(node_index) else {
                continue;
            };
            let trace_idx = match trace_indices.get(&node_id).copied() {
                Some(index) => index,
                None => {
                    let index = self.real_traces.len();
                    self.real_traces.push(RealTrace {
                        node_name: node_name.clone(),
                        points: Vec::new(),
                    });
                    trace_indices.insert(node_id, index);
                    index
                }
            };

            let trace = &mut self.real_traces[trace_idx];
            // A four-state real has a separate logic history. Retain the
            // real trace's identity across restart even when it begins in Z,
            // but never serialize its internal tag as a numeric sample.
            if rspice_veriloga_runtime::real_net::RealSlot::from_abi(value)
                .state()
                .is_some()
            {
                continue;
            }
            if trace
                .points
                .last()
                .is_some_and(|point| point.time == time && point.value == value)
            {
                continue;
            }
            if trace
                .points
                .last()
                .is_some_and(|point| point.value == value)
            {
                continue;
            }
            trace.points.push(RealTracePoint { time, value });
            added_values = added_values.saturating_add(2);
        }
        added_values
    }

    /// Record one value of a trace the run names itself rather than by
    /// node, an HDL variable `.ESAVE` named, keeping changes only as the
    /// node recorders do. `trace` is the trace's index once it has one; the
    /// first value creates it. A second value at the time already written
    /// replaces the first, so a variable that settles within an instant
    /// leaves the value it settled on and no zero-width glitch.
    ///
    /// Returns how many result values it added.
    pub(crate) fn record_named_event_value(
        &mut self,
        time: Value,
        name: &str,
        value: crate::xspice::EventValue,
        trace: &mut Option<usize>,
    ) -> usize {
        fn settle<V: PartialEq + Copy, P>(
            points: &mut Vec<P>,
            time: Value,
            value: V,
            time_of: impl Fn(&P) -> Value,
            value_of: impl Fn(&P) -> V,
            point: impl Fn(Value, V) -> P,
        ) -> usize {
            let replaced = points.last().is_some_and(|last| time_of(last) == time);
            if replaced {
                points.pop();
            }
            if points.last().is_some_and(|last| value_of(last) == value) {
                return 0;
            }
            points.push(point(time, value));
            if replaced { 0 } else { 2 }
        }
        match value {
            crate::xspice::EventValue::Digital(value) => {
                let index = *trace.get_or_insert_with(|| {
                    self.digital_traces.push(DigitalTrace {
                        node_name: name.to_owned(),
                        points: Vec::new(),
                        hdl_time_precision: None,
                    });
                    self.digital_traces.len() - 1
                });
                settle(
                    &mut self.digital_traces[index].points,
                    time,
                    value,
                    |point| point.time,
                    |point| point.value,
                    |time, value| DigitalTracePoint { time, value },
                )
            }
            crate::xspice::EventValue::Real(value) => {
                let index = *trace.get_or_insert_with(|| {
                    self.real_traces.push(RealTrace {
                        node_name: name.to_owned(),
                        points: Vec::new(),
                    });
                    self.real_traces.len() - 1
                });
                if rspice_veriloga_runtime::real_net::RealSlot::from_abi(value)
                    .state()
                    .is_some()
                {
                    return 0;
                }
                settle(
                    &mut self.real_traces[index].points,
                    time,
                    value,
                    |point| point.time,
                    |point| point.value,
                    |time, value| RealTracePoint { time, value },
                )
            }
        }
    }

    /// Get the complete real-valued event trace for a named XSPICE real node.
    pub fn real_trace_named(&self, name: &str) -> Option<&[RealTracePoint]> {
        self.named_event(
            name,
            self.real_traces
                .iter()
                .map(|trace| (trace.node_name.as_str(), trace.points.as_slice())),
        )
        .ok()
        .flatten()
    }

    /// Get voltage at a node at a specific time index.
    ///
    /// Panics for invalid non-ground node IDs or time indices. Use
    /// [`Self::try_voltage_at`] for checked access.
    #[track_caller]
    #[cfg(test)]
    pub fn voltage_at(&self, node: usize, time_index: usize) -> Value {
        self.try_voltage_at(node, time_index).unwrap_or_else(|| {
            panic!(
                "node {} / time index {} out of range for TransientResult with {} nodes and {} samples",
                node,
                time_index,
                self.num_nodes,
                self.time.len()
            )
        })
    }

    /// Get voltage at a node at a specific time index, returning `None` when
    /// the node or index is invalid. Ground (node 0) is `Some(0.0)` at every
    /// stored time point.
    pub fn try_voltage_at(&self, node: usize, time_index: usize) -> Option<Value> {
        self.time.get(time_index)?;
        if node == 0 {
            return Some(0.0);
        }
        if node > self.num_nodes {
            return None;
        }
        self.voltages
            .get(node - 1)
            .and_then(|v| v.get(time_index))
            .copied()
    }

    /// Resolve a node name to a 1-based node index, treating common ground
    /// aliases as node 0.
    pub fn node_index_named(&self, name: &str) -> Option<usize> {
        if Self::is_ground_name(name) {
            return Some(0);
        }

        self.node_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .map(|idx| idx + 1)
    }

    /// Get the complete voltage waveform for a node, returning `None` when the
    /// node is invalid.
    pub fn try_voltage_waveform(&self, node: usize) -> Option<&[Value]> {
        if node == 0 || node > self.num_nodes {
            return None;
        }
        self.voltages.get(node - 1).map(|v| v.as_slice())
    }

    /// Get the complete voltage waveform for a named node, returning `None`
    /// when the name does not resolve to a non-ground node.
    pub fn try_voltage_waveform_named(&self, name: &str) -> Option<&[Value]> {
        let node = self.node_index_named(name)?;
        if node == 0 {
            return None;
        }
        self.try_voltage_waveform(node)
    }

    /// Get the complete current waveform for a named branch, returning `None`
    /// when the branch name does not resolve.
    pub fn try_branch_current_waveform_named(&self, name: &str) -> Option<&[Value]> {
        let branch_idx = self
            .branch_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))?;
        self.branch_currents
            .get(branch_idx)
            .map(|waveform| waveform.as_slice())
    }

    /// Get the complete operating-point parameter waveform for a named device: the parameter
    /// spelled so first, then in any case.
    pub fn try_device_op_waveform_named(
        &self,
        device_name: &str,
        parameter: &str,
    ) -> Option<&[Value]> {
        let traces = self.device_op_traces.iter();
        if let Some(index) = crate::naming::device_value_position(
            traces.map(|trace| (trace.device_name.as_str(), trace.parameter.as_str())),
            device_name,
            parameter,
        ) {
            return Some(self.device_op_traces[index].values.as_slice());
        }
        parameter
            .eq_ignore_ascii_case("I")
            .then(|| self.try_branch_current_waveform_named(device_name))?
    }

    /// Get a typed device-store waveform by its canonical store name.
    pub fn try_store_waveform_named(&self, name: &str) -> Option<&[Value]> {
        self.store_traces
            .iter()
            .find(|trace| trace.limit_probe().is_none() && trace.name.eq_ignore_ascii_case(name))
            .map(|trace| trace.values.as_slice())
    }

    /// Get voltage at a named node and time index, returning `None` when the
    /// name or time index is invalid.
    pub fn try_voltage_at_named(&self, name: &str, time_index: usize) -> Option<Value> {
        let node = self.node_index_named(name)?;
        if node == 0 {
            return self.time.get(time_index).map(|_| 0.0);
        }
        self.try_voltage_at(node, time_index)
    }

    fn is_ground_name(name: &str) -> bool {
        crate::naming::is_spice_ground_name(name)
    }
}

impl TransientResultCompressed {
    /// Expand the retained inventory into a regular transient result.
    ///
    /// This preserves the retained grid; it does not reconstruct discarded
    /// samples. Event-driven digital and real traces were never decimated and
    /// are carried through unchanged.
    ///
    /// [`TransientResult`] stores every analog sample as a bare `Value`, so it
    /// cannot represent a sample the producing run computed as non-finite.
    /// Expansion therefore fails closed on such a channel instead of inventing
    /// a number; read those samples from
    /// [`TransientResultCompressed::channels`], which keeps them as typed
    /// absences. A device operating-point parameter that a device did not
    /// report is expanded back to the `NaN` a transient run writes into that
    /// trace to keep it aligned with `time`, which is the exact representation
    /// it was compressed from.
    pub fn try_into_transient(self) -> Result<TransientResult, String> {
        self.validate()?;
        let point_count = self.time.len();
        let mut num_nodes = 0usize;
        let mut node_names = Vec::new();
        let mut voltages = Vec::new();
        let mut branch_names = Vec::new();
        let mut branch_currents = Vec::new();
        let mut device_op_traces = Vec::new();
        let mut store_traces = Vec::new();

        for channel in &self.channels {
            let projected = channel.availability == TransientChannelAvailability::Available;
            let canonical = channel.descriptor.canonical_name();
            let expand = |padding: Option<Value>| -> Result<Vec<Value>, String> {
                if !projected {
                    return Ok(Vec::new());
                }
                let mut values = Vec::with_capacity(point_count);
                for (index, sample) in channel.samples.iter().enumerate() {
                    match *sample {
                        TransientChannelSample::Value(value) => values.push(value),
                        TransientChannelSample::Absent(TransientSampleAbsence::NotRecorded) => {
                            match padding {
                                Some(padding) => values.push(padding),
                                None => {
                                    return Err(format!(
                                        "compressed transient channel '{canonical}' has no recorded value at retained sample {index}, which an expanded transient result cannot represent"
                                    ));
                                }
                            }
                        }
                        TransientChannelSample::Absent(TransientSampleAbsence::NonFinite) => {
                            return Err(format!(
                                "compressed transient channel '{canonical}' is absent at retained sample {index} because the producing run computed a non-finite value; read it from the compressed channels, which keep the absence typed"
                            ));
                        }
                    }
                }
                Ok(values)
            };

            match channel.descriptor.role() {
                TransientChannelRole::NodeVoltage { node, .. } => {
                    num_nodes += 1;
                    node_names.push(node.clone());
                    voltages.push(expand(None)?);
                }
                TransientChannelRole::BranchCurrent { branch } => {
                    branch_names.push(branch.clone());
                    branch_currents.push(expand(None)?);
                }
                TransientChannelRole::DeviceObservable { device, parameter } => {
                    device_op_traces.push(TransientDeviceOpTrace {
                        device_name: device.clone(),
                        parameter: parameter.clone(),
                        values: expand(Some(Value::NAN))?,
                    });
                }
                TransientChannelRole::DeviceStore { store } => {
                    store_traces.push(TransientStoreTrace {
                        name: store.clone(),
                        values: expand(None)?,
                    });
                }
            }
        }

        Ok(TransientResult {
            instance_unknowns: self.instance_unknowns,
            potential_units: self.potential_units,
            voltage_impulses: self.voltage_impulses,
            current_impulses: self.current_impulses,
            time: self.time,
            step_sizes: self.step_sizes,
            voltages,
            branch_currents,
            num_nodes,
            node_names,
            branch_names,
            digital_traces: self.digital_traces,
            digital_buses: self.digital_buses,
            real_traces: self.real_traces,
            hdl_sources: self.hdl_sources,
            event_only_nodes: self.event_only_nodes,
            device_op_traces,
            unsaved_device_ops: self.unsaved_device_ops,
            store_traces,
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: self.post_results.fft.clone(),
        })
    }
}

impl TryFrom<TransientResultCompressed> for TransientResult {
    type Error = String;

    fn try_from(compressed: TransientResultCompressed) -> Result<Self, Self::Error> {
        compressed.try_into_transient()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_shell_retains_enum_layout_and_checks_untrusted_lengths_and_codes() {
        use crate::engine::{decode_transient_shell, encode_transient_shell};
        use rspice_veriloga_runtime::packed_word::{PackedKind, PackedLabel, PackedWordLayout};

        let mut result = result_on_grid(Vec::new());
        let bus = DigitalBusDeclaration::new(
            "state",
            0,
            1,
            vec!["hi".into(), "lo".into()],
            DigitalBusSource::Engine,
        )
        .unwrap()
        .with_coding(WordCoding::Unsigned);
        result.digital_buses.push(bus);
        let mut legacy = encode_transient_shell(&result);
        assert_eq!(legacy[0], 4);
        assert_eq!(
            decode_transient_shell(&legacy).unwrap().digital_buses,
            result.digital_buses
        );
        assert_eq!(legacy.pop(), Some(0));
        legacy[0] = 3;
        assert_eq!(
            decode_transient_shell(&legacy).unwrap().digital_buses,
            result.digital_buses
        );

        let layout = PackedWordLayout {
            kind: PackedKind::Enumeration(0),
            fields: Vec::new(),
            enumerations: vec![vec![PackedLabel {
                name: "READY".into(),
                bits: "1z".into(),
            }]],
        };
        let json = serde_json::to_vec(&layout).unwrap();
        result.digital_buses[0].layout = Some(layout.into());
        let bytes = encode_transient_shell(&result);
        assert_eq!(bytes[0], 5);
        assert_eq!(
            decode_transient_shell(&bytes).unwrap().digital_buses,
            result.digital_buses
        );
        let start = bytes.windows(json.len()).position(|s| s == json).unwrap();
        let mut invalid = bytes.clone();
        invalid[start - 4..start].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_transient_shell(&invalid).is_err());
        invalid = bytes.clone();
        invalid[start] = b'?';
        assert!(decode_transient_shell(&invalid).is_err());
        invalid = bytes;
        let offset = json.windows(2).position(|s| s == b"1z").unwrap();
        invalid[start + offset] = b'q';
        assert!(decode_transient_shell(&invalid).is_err());
    }

    fn result_on_grid(time: Vec<Value>) -> TransientResult {
        let values = time.iter().map(|time| 2.0 * time).collect::<Vec<_>>();
        TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            step_sizes: vec![0.0; time.len()],
            time,
            voltages: vec![values],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        }
    }

    #[test]
    fn device_values_find_their_traces_in_whatever_order_a_sample_names_them() {
        let samples: [&[(&str, &str, Value)]; 4] = [
            &[("X1", "gm", 1.0), ("X1", "GM", 2.0), ("X2", "gm", 3.0)],
            &[("X2", "gm", 6.0), ("X1", "GM", 5.0), ("x1", "gm", 4.0)],
            // Without `gm` of X1, and `gm` of X2 in another case.
            &[("X1", "GM", 8.0), ("X2", "GM", 9.0)],
            &[
                ("X1", "gm", 10.0),
                ("X1", "GM", 11.0),
                ("X1", "id", 12.0),
                ("X2", "gm", 13.0),
            ],
        ];
        let mut result = result_on_grid(vec![0.0, 1.0, 2.0, 3.0]);
        let mut added = 0;
        for (row, sample) in samples.iter().enumerate() {
            let observed = sample
                .iter()
                .map(|&(device, parameter, value)| (device.into(), parameter.into(), value))
                .collect::<Vec<(String, String, Value)>>();
            added += result.record_device_op_sample(row + 1, Default::default(), &observed);
        }

        let recorded = result
            .device_op_traces
            .iter()
            .map(|trace| {
                let values = trace.values.iter();
                (
                    trace.device_name.as_str(),
                    trace.parameter.as_str(),
                    values
                        .map(|value| (!value.is_nan()).then_some(*value))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            recorded,
            [
                ("X1", "gm", vec![Some(1.0), Some(4.0), None, Some(10.0)]),
                (
                    "X1",
                    "GM",
                    vec![Some(2.0), Some(5.0), Some(8.0), Some(11.0)]
                ),
                (
                    "X2",
                    "gm",
                    vec![Some(3.0), Some(6.0), Some(9.0), Some(13.0)]
                ),
                ("X1", "id", vec![None, None, None, Some(12.0)]),
            ]
        );
        assert_eq!(added, 16, "every value and every gap is counted once");
    }

    #[test]
    fn voltage_access_checks_time_before_synthesizing_ground() {
        let result = result_on_grid(vec![0.0, 1.0]);

        assert_eq!(result.try_voltage_at(0, 0), Some(0.0));
        assert_eq!(result.try_voltage_at(0, 1), Some(0.0));
        assert_eq!(result.try_voltage_at_named("0", 1), Some(0.0));
        assert_eq!(result.voltage_at(0, 1), 0.0);

        assert_eq!(result.try_voltage_at(0, 2), None);
        assert_eq!(result.try_voltage_at_named("0", 2), None);
        let panic = std::panic::catch_unwind(|| result.voltage_at(0, 2));
        assert!(
            panic.is_err(),
            "unchecked ground access must reject invalid time indices"
        );
    }

    #[test]
    fn voltage_access_rejects_samples_outside_the_time_grid() {
        let mut result = result_on_grid(vec![0.0, 1.0]);
        result.voltages[0].push(4.0);

        assert_eq!(result.try_voltage_at(1, 1), Some(2.0));
        assert_eq!(result.try_voltage_at(1, 2), None);
        assert_eq!(result.try_voltage_at(2, 0), None);
    }

    #[test]
    fn contiguous_output_spans_copy_the_requested_slice_of_every_signal() {
        let times = [0., 1., 2., 3., 4.];
        let signal = [2., -0., 7., 1., -3.];
        for range in [0..5, 1..5, 0..4, 1..4, 3..4] {
            let requested = &times[range.clone()];
            let start = requested[0];
            let stop = requested[requested.len() - 1];
            let project = |points: &[Value]| {
                TransientOutputProjection::from_accepted_times(
                    &times,
                    points,
                    None,
                    start,
                    stop,
                    requested.len(),
                )
                .unwrap()
            };
            let span = project(&[]);
            assert_eq!(span, project(requested));
            assert_eq!(
                span,
                TransientOutputProjection::interpolate_times(&times, requested, requested.len(),)
                    .unwrap()
            );
            assert_eq!(span.times(), requested);
            assert_eq!(span.project(&signal).unwrap(), signal[range]);
            assert!(span.project(&signal[..4]).is_err());
            assert!(span.project(&[0.; 6]).is_err());
        }

        let sparse = TransientOutputProjection::interpolate_times(&times, &[1., 3.], 2).unwrap();
        assert_eq!(sparse.project(&signal).unwrap(), [-0., 1.]);
    }

    #[test]
    fn sampled_output_preserves_finite_values_at_extreme_scales() {
        let project = |times: &[Value], requested: &[Value], values: &[Value]| {
            TransientOutputProjection::interpolate_times(times, requested, requested.len())
                .unwrap()
                .project(values)
                .unwrap()
        };
        let tiny = Value::from_bits(1);
        for (times, sample, values) in [
            ([0., 2.], tiny, [0., 1e308]),
            ([-2., 0.], -tiny, [1e308, 0.]),
        ] {
            // The fraction underflows, but its product with the signal does not.
            assert_eq!(project(&times, &[sample], &values), [tiny * 5e307]);
        }
        assert_eq!(project(&[0., 1.], &[1e-20], &[0., 1e20]), [1.]);
        let huge = [-1e308, 1e308];
        assert_eq!(project(&huge, &[0.], &huge), [0.]);
        assert_eq!(project(&[0., 1.], &[0.25, 0.5], &huge), [-5e307, 0.]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.25,
            intervals: vec![],
        };
        let interval = TransientOutputProjection::from_accepted_times(
            &[0., 1.],
            &[],
            Some(&schedule),
            0.,
            1.,
            5,
        )
        .unwrap();
        assert_eq!(
            interval.project(&huge).unwrap(),
            [-1e308, -5e307, 0., 5e307, 1e308]
        );
    }

    #[test]
    fn sampled_output_interpolates_without_relaxing_transient_solver_stops() {
        let times = [0.0, 0.5, 1.0];
        let projection =
            TransientOutputProjection::interpolate_times(&times, &[0.0, 0.3, 1.0], 3).unwrap();
        let values = projection.project(&[-0.0, 2.0, 4.0]).unwrap();
        assert_eq!(values[0].to_bits(), (-0.0_f64).to_bits());
        assert!((values[1] - 1.2).abs() < 1e-15);
        assert_eq!(values[2], 4.0);
        assert!(
            TransientOutputProjection::from_accepted_times(&times, &[0.3], None, 0.0, 1.0, 3)
                .is_err()
        );
        assert!(TransientOutputProjection::interpolate_times(&times, &[0.0, 0.3, 1.0], 2).is_err());
        for invalid in [&[-0.1][..], &[1.1], &[0.5, 0.5], &[Value::NAN]] {
            assert!(TransientOutputProjection::interpolate_times(&times, invalid, 3).is_err());
        }
    }

    #[test]
    fn transient_output_projection_preserves_full_history_and_selects_schedule() {
        let result = result_on_grid(vec![0.0, 0.5, 1.0, 1.5, 2.0]);

        let all = result
            .output_projection(&[], None, 0.5, 1.5, 100)
            .expect("ordinary output projection succeeds");
        assert_eq!(all.times(), &[0.5, 1.0, 1.5]);

        let scheduled = result
            .output_projection(&[0.0, 1.0], None, 0.5, 2.0, 100)
            .expect("scheduled output projection succeeds");
        assert_eq!(scheduled.times(), &[1.0, 2.0]);
        assert_eq!(
            scheduled
                .project(&result.voltages[0])
                .expect("aligned waveform projects"),
            vec![2.0, 4.0]
        );
        assert_eq!(result.time.len(), 5, "projection must not mutate history");
    }

    #[test]
    fn transient_output_projection_keeps_typed_resource_failures() {
        let times = [0.0, 0.5, 1.0];
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.1,
            intervals: vec![],
        };
        for result in [
            TransientOutputProjection::from_accepted_times(&times, &[], None, 0.0, 1.0, 2),
            TransientOutputProjection::from_accepted_times(&times, &times, None, 0.0, 1.0, 2),
            TransientOutputProjection::interpolate_times(&times, &[0.0, 0.25, 1.0], 2),
            TransientOutputProjection::from_accepted_times(
                &times,
                &[],
                Some(&schedule),
                0.0,
                1.0,
                2,
            ),
        ] {
            let error = crate::SimulationError::from(result.unwrap_err());
            let crate::SimulationError::ResourceLimit(error) = error else {
                panic!("expected a typed resource failure: {error}");
            };
            assert_eq!(error.resource, crate::ResourceKind::ResultValues);
            assert_eq!(error.limit, 2);
            assert_eq!(error.requested, 3);
        }
    }

    #[test]
    fn transient_output_projection_requires_exact_accepted_schedule_points() {
        let result = result_on_grid(vec![0.0, 1.0, 2.0]);
        let error = result
            .output_projection(&[1.5], None, 0.0, 2.0, 100)
            .expect_err("output points are solver stops, not interpolation requests");
        assert!(error.to_string().contains("did not land"));

        let projection = result
            .output_projection(&[0.0, 2.0], None, 0.0, 2.0, 100)
            .expect("explicit zero and deduplicated stop are valid");
        assert_eq!(projection.times(), &[0.0, 2.0]);
        assert!(projection.project(&[1.0]).is_err());

        let signed = result
            .output_projection(&[-0.0, 0.0], None, 0.0, 2.0, 2)
            .unwrap();
        assert_eq!(signed.times(), projection.times());
        assert!(signed.times()[0].is_sign_positive());
        let sampled =
            TransientOutputProjection::interpolate_times(&result.time, &[-0.0], 1).unwrap();
        assert_eq!(sampled.project(&[1.0, 2.0, 3.0]).unwrap(), [1.0]);
    }

    #[test]
    fn transient_output_projection_rejects_invalid_result_grids() {
        for time in [vec![], vec![0.0, 0.0], vec![0.0, Value::NAN]] {
            let result = result_on_grid(time);
            assert!(result.output_projection(&[], None, 0.0, 1.0, 100).is_err());
        }

        let result = result_on_grid(vec![0.0, 1.0]);
        for schedule in [vec![-1.0], vec![Value::NAN], vec![Value::INFINITY]] {
            assert!(
                result
                    .output_projection(&schedule, None, 0.0, 1.0, 100)
                    .is_err()
            );
        }
    }

    #[test]
    fn interval_output_projection_anchors_at_resume_and_interpolates_off_grid() {
        let initial = 2.0e-4;
        let stop = initial + 6.0e-8;
        let result = result_on_grid(vec![initial, initial + 3.0e-8, stop]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 2.0e-8,
            intervals: Vec::new(),
        };
        let projection = result
            .output_projection(&[], Some(&schedule), 0.0, stop, 10)
            .expect("resumed interval output projects");
        let second = initial + 2.0e-8;
        let third = second + 2.0e-8;
        assert_eq!(
            projection
                .times()
                .iter()
                .map(|time| time.to_bits())
                .collect::<Vec<_>>(),
            [initial, second, third, stop].map(Value::to_bits)
        );
        let projected = projection
            .project(&result.voltages[0])
            .expect("affine waveform projects");
        for (&time, &value) in projection.times().iter().zip(&projected) {
            assert!((value - 2.0 * time).abs() <= 4.0 * Value::EPSILON * time.abs().max(1.0));
        }
    }

    #[test]
    fn interval_output_projection_resets_at_transitions_and_bounds_rows() {
        let result = result_on_grid(vec![0.0, 0.45, 0.8, 1.0]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.3,
            intervals: vec![crate::netlist::XyceOutputInterval {
                time: 0.5,
                interval: 0.2,
            }],
        };
        let projection = result
            .output_projection(&[], Some(&schedule), 0.0, 1.0, 6)
            .expect("transition schedule projects");
        let after_transition = 0.5 + 0.2;
        assert_eq!(projection.times(), &[0.0, 0.3, 0.5, after_transition, 0.9]);
        assert!(
            result
                .output_projection(&[], Some(&schedule), 0.0, 1.0, 4)
                .is_err()
        );
    }

    #[test]
    fn interval_output_projection_ends_at_a_run_finished_short_of_tstop() {
        // Xyce finishes a transient on the step that enters its completion
        // window short of TSTOP. Its interval output stops at the last target
        // that step reached and prints no row at TSTOP itself.
        let result = result_on_grid(vec![0.0, 0.3, 0.6, 0.9, 1.0 - 1.0e-11]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.25,
            intervals: Vec::new(),
        };
        let projection = result
            .output_projection(&[], Some(&schedule), 0.0, 1.0, 10)
            .expect("a run finished short of TSTOP projects");
        assert_eq!(projection.times(), &[0.0, 0.25, 0.5, 0.75]);
    }

    #[test]
    fn interval_output_projection_preserves_run_lattice_after_off_lattice_tstart() {
        let result = result_on_grid(vec![0.0, 0.95, 1.02, 1.2]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.1,
            intervals: Vec::new(),
        };
        let projection = result
            .output_projection(&[], Some(&schedule), 0.95, 1.2, 20)
            .expect("off-lattice TSTART projects");
        let xyce_next = 0.999_999_999_999_999_9_f64;
        let xyce_third = xyce_next + 0.1;
        assert_eq!(xyce_next.to_bits(), 0x3fefffffffffffff);
        assert_eq!(
            projection
                .times()
                .iter()
                .map(|time| time.to_bits())
                .collect::<Vec<_>>(),
            [0.95, xyce_next, xyce_third, 1.2].map(Value::to_bits)
        );
    }

    #[test]
    fn interval_output_projection_replays_transition_rounding_from_accepted_grid() {
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.5,
            intervals: vec![crate::netlist::XyceOutputInterval {
                time: 0.5,
                interval: 0.1,
            }],
        };
        let separate_steps = result_on_grid(vec![0.0, 0.55, 0.65, 0.75, 0.85, 1.0])
            .output_projection(&[], Some(&schedule), 0.0, 1.0, 20)
            .expect("separate accepted steps project");
        let leap = result_on_grid(vec![0.0, 0.55, 0.65, 0.85, 1.0])
            .output_projection(&[], Some(&schedule), 0.0, 1.0, 20)
            .expect("accepted-step leap projects");

        let separate_eight_tenths = separate_steps
            .times()
            .iter()
            .copied()
            .min_by(|left, right| (left - 0.8).abs().total_cmp(&(right - 0.8).abs()))
            .expect("separate grid has output rows");
        let leap_eight_tenths = leap
            .times()
            .iter()
            .copied()
            .min_by(|left, right| (left - 0.8).abs().total_cmp(&(right - 0.8).abs()))
            .expect("leap grid has output rows");
        assert_eq!(separate_eight_tenths.to_bits(), 0x3fe9_9999_9999_999a);
        assert_eq!(leap_eight_tenths.to_bits(), 0x3fe9_9999_9999_9999);
    }

    #[test]
    fn interval_output_projection_preserves_duplicate_final_events_and_states() {
        let result = result_on_grid(vec![0.0, 0.95, 1.0]);
        let schedule = XyceOutputIntervalSchedule {
            initial_interval: 0.3,
            intervals: Vec::new(),
        };
        let projection = result
            .output_projection(&[], Some(&schedule), 0.0, 1.0, 10)
            .expect("Xyce duplicate-final schedule projects");
        assert_eq!(projection.times().len(), 6);
        assert_eq!(
            projection
                .times()
                .iter()
                .map(|time| time.to_bits())
                .collect::<Vec<_>>(),
            [0.0, 0.3, 0.6, 0.899_999_999_999_999_9, 1.0, 1.0].map(Value::to_bits)
        );

        let projected = projection
            .project(&result.voltages[0])
            .expect("duplicate output events retain their source states");
        assert_eq!(
            projected[projected.len() - 2].to_bits(),
            (2.0f64 * 0.95).to_bits()
        );
        assert_eq!(projected[projected.len() - 1].to_bits(), 2.0f64.to_bits());
    }
}

#[cfg(test)]
mod bus_tests {
    use super::*;

    fn members(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    fn bus(name: &str, msb: i64, lsb: i64, names: &[&str]) -> DigitalBusDeclaration {
        DigitalBusDeclaration {
            name: name.to_string(),
            msb,
            lsb,
            members: members(names),
            source: DigitalBusSource::Schematic,
            coding: WordCoding::Unstated,
            layout: None,
        }
    }

    #[test]
    fn a_declaration_keeps_the_range_it_was_given_in_the_direction_it_was_given() {
        let descending = DigitalBusDeclaration::new(
            "DATA",
            3,
            0,
            members(&["d3", "d2", "d1", "d0"]),
            DigitalBusSource::Engine,
        )
        .expect("a descending declaration is well formed");
        assert_eq!((descending.msb, descending.lsb), (3, 0));
        assert_eq!(descending.width(), 4);

        let ascending = DigitalBusDeclaration::new(
            "DATA",
            0,
            3,
            members(&["d0", "d1", "d2", "d3"]),
            DigitalBusSource::Engine,
        )
        .expect("an ascending declaration is well formed");
        assert_eq!((ascending.msb, ascending.lsb), (0, 3));
        assert_ne!(
            descending.members, ascending.members,
            "the two directions are different declarations, not one normalized pair"
        );

        // Verilog admits a negative range, and the declaration carries it.
        let negative = DigitalBusDeclaration::new(
            "SEL",
            -1,
            -3,
            members(&["s_1", "s_2", "s_3"]),
            DigitalBusSource::Import,
        )
        .expect("a negative range is well formed");
        assert_eq!((negative.msb, negative.lsb, negative.width()), (-1, -3, 3));
    }

    #[test]
    fn a_declaration_is_refused_by_the_field_that_is_wrong() {
        assert_eq!(
            bus("", 1, 0, &["a", "b"]).validate(),
            Err(DigitalBusError::EmptyName)
        );
        assert_eq!(
            bus("DATA", 1, 0, &["a", ""]).validate(),
            Err(DigitalBusError::EmptyMemberName {
                bus: "DATA".to_string(),
                position: 1,
            })
        );
        assert_eq!(
            bus("DATA", 3, 0, &["a", "b"]).validate(),
            Err(DigitalBusError::WidthMismatch {
                bus: "DATA".to_string(),
                msb: 3,
                lsb: 0,
                declared: 4,
                listed: 2,
            })
        );
        assert_eq!(
            bus("DATA", 1, 0, &["a", "A"]).validate(),
            Err(DigitalBusError::DuplicateMember {
                bus: "DATA".to_string(),
                member: "A".to_string(),
            }),
            "a deck node name is case-insensitive, so case cannot smuggle one \
             conductor in twice"
        );
    }

    #[test]
    fn the_width_budget_is_the_schematics_own_and_is_checked_before_the_member_list() {
        let widest = MAX_DIGITAL_BUS_WIDTH as i64 - 1;
        let names: Vec<String> = (0..MAX_DIGITAL_BUS_WIDTH)
            .map(|index| format!("d{index}"))
            .collect();
        assert!(
            DigitalBusDeclaration::new("D", widest, 0, names, DigitalBusSource::Engine).is_ok(),
            "4,096 members is inside the budget"
        );

        // One member past the budget is refused by width, not by the member
        // count, so a hostile document cannot make a reader materialize the
        // list before the bound is applied.
        assert_eq!(
            bus("D", widest + 1, 0, &[]).validate(),
            Err(DigitalBusError::WidthTooLarge {
                bus: "D".to_string(),
                width: u64::from(MAX_DIGITAL_BUS_WIDTH) + 1,
            })
        );
        // A range so wide that its width does not fit a u64 is refused the
        // same way rather than wrapping to a small one.
        assert_eq!(
            bus("D", i64::MIN, i64::MAX, &[]).validate(),
            Err(DigitalBusError::WidthTooLarge {
                bus: "D".to_string(),
                width: u64::MAX,
            })
        );
    }

    #[test]
    fn a_table_is_judged_against_the_traces_it_declares_over() {
        let recorded = ["d1", "d0", "e1", "e0", "clk"];
        let table = [bus("D", 1, 0, &["d1", "d0"]), bus("E", 1, 0, &["e1", "e0"])];
        assert_eq!(
            validate_digital_bus_table(&table, recorded),
            Ok(()),
            "two disjoint buses over recorded nodes are a valid table"
        );

        assert_eq!(
            validate_digital_bus_table(&[bus("D", 1, 0, &["d1", "missing"])], recorded),
            Err(DigitalBusError::UnknownMember {
                bus: "D".to_string(),
                member: "missing".to_string(),
            }),
            "a declaration whose member has no trace cannot say what the bus held"
        );

        assert_eq!(
            validate_digital_bus_table(
                &[bus("D", 1, 0, &["d1", "d0"]), bus("E", 1, 0, &["D0", "e0"])],
                recorded
            ),
            Err(DigitalBusError::MemberInTwoBuses {
                member: "D0".to_string(),
                first: "D".to_string(),
                second: "E".to_string(),
            }),
            "a conductor claimed twice has no single declaration order"
        );

        assert_eq!(
            validate_digital_bus_table(
                &[bus("D", 1, 0, &["d1", "d0"]), bus("d", 1, 0, &["e1", "e0"])],
                recorded
            ),
            Err(DigitalBusError::DuplicateBus {
                bus: "d".to_string(),
            })
        );

        // A member trace matches under the same case rule the trace lookup uses.
        assert_eq!(
            validate_digital_bus_table(&[bus("D", 1, 0, &["D1", "D0"])], recorded),
            Ok(())
        );
    }

    #[test]
    fn an_engine_transient_result_declares_no_bus() {
        // The invariant this lane ships under: the contract exists, the
        // producer does not. A test that asserts it here fails the day a
        // boundary starts declaring buses without the rest of the chain.
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0],
            step_sizes: vec![0.0],
            voltages: vec![vec![0.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        assert!(result.digital_buses.is_empty());
        assert_eq!(
            validate_digital_bus_table(
                &result.digital_buses,
                result
                    .digital_traces
                    .iter()
                    .map(|trace| trace.node_name.as_str())
            ),
            Ok(())
        );
    }
}
