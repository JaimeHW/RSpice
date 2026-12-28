//! A transient's record as the uniformly spaced samples a spectrum is taken
//! from.
//!
//! The number of samples is chosen first: the count or the rate the reader
//! set, or as many as the record holds. A record with no more rows than that
//! is read straight onto that grid. One with more is put on a grid at least
//! as dense as its rows, and of that grid's own transform only the part below
//! half the new rate is kept and turned back into samples. That is the
//! anti-alias filter: nothing above half the new rate folds back, everything
//! below keeps its level, and the record is one period to it as it is to the
//! transform, so a coherent record stays coherent.

use thiserror::Error;

use super::data::{BlockTransform, FftBuildError, transformed};
use record::{Columns, Rows, Slices, Survey, Window};
use rustfft::num_complex::Complex;

mod record;
#[cfg(test)]
mod reduction_tests;

/// Minimum usable sample count for FFT processing.
pub const MIN_FFT_SAMPLES: usize = super::data::MIN_FFT_DATA_SAMPLES;

/// The most samples a spectrum is taken from: the longest transform's length.
/// The record itself can hold any number of rows.
pub const MAX_REFERENCE_RESAMPLE_POINTS: usize =
    rspice_core::numerics::rustfft_qualification::MAX_QUALIFIED_RUSTFFT_LENGTH;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FftInputAllocationStage {
    Name,
    ResampledSamples,
    ExactSumPartials,
}

impl FftInputAllocationStage {
    const fn label(self) -> &'static str {
        match self {
            Self::Name => "FFT input name",
            Self::ResampledSamples => "resampled FFT input",
            Self::ExactSumPartials => "exact DC-mean residuals",
        }
    }
}

/// A transient record could not be prepared without altering or fabricating
/// numerical evidence.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum FftInputError {
    #[error("FFT input could not be read: {0}")]
    Unreadable(String),
    #[error("FFT input time/value lengths differ ({time_count} time points, {value_count} values)")]
    LengthMismatch {
        time_count: usize,
        value_count: usize,
    },
    #[error("FFT input requires at least {minimum} samples; received {length}")]
    InsufficientSamples { length: usize, minimum: usize },
    #[error("FFT input time {index} is non-finite ({value:?})")]
    NonFiniteTime { index: usize, value: f64 },
    #[error("FFT input sample {index} is non-finite ({value:?})")]
    NonFiniteValue { index: usize, value: f64 },
    #[error(
        "FFT input time must increase strictly at index {index} ({previous:?} then {current:?})"
    )]
    NonIncreasingTime {
        index: usize,
        previous: f64,
        current: f64,
    },
    #[error("FFT target sample count must be between {minimum} and {maximum}; received {value}")]
    InvalidTargetCount {
        value: usize,
        minimum: usize,
        maximum: usize,
    },
    /// The rate asked for gives too few or too many samples of this record.
    #[error(
        "At {rate} Hz this record gives {count} samples. A spectrum takes {minimum} to {maximum}."
    )]
    SamplesAtRate {
        rate: f64,
        count: f64,
        minimum: usize,
        maximum: usize,
    },
    #[error("FFT time window must have finite ordered bounds; received [{start:?}, {end:?}]")]
    InvalidTimeWindow { start: f64, end: f64 },
    #[error("FFT time window [{start:?}, {end:?}] holds only {retained} samples")]
    InsufficientWindowSamples {
        start: f64,
        end: f64,
        retained: usize,
    },
    #[error("FFT input could not reserve {requested} units for {stage}")]
    Allocation {
        stage: &'static str,
        requested: usize,
    },
    /// The record starts so late that its times cannot tell its steps apart.
    #[error(
        "The times of this record are written to the nearest {resolution:e} s, too coarse for its steps of {step:e} s"
    )]
    TimestampResolution { resolution: f64, step: f64 },
    #[error("FFT sample rate is not representable as a finite positive value ({sample_rate:?})")]
    InvalidSampleRate { sample_rate: f64 },
    #[error("FFT sample {index} has no row of the record on both sides")]
    Unbracketed { index: usize },
    /// The record's own transform, which it is reduced through, failed.
    #[error("{0}")]
    Reduction(#[from] FftBuildError),
    #[error("FFT numerical {stage} failed at index {index}: {reason}")]
    Numerical {
        stage: &'static str,
        index: usize,
        reason: &'static str,
    },
    #[error("FFT prepared-output invariant failed (length {length}, sample rate {sample_rate:?})")]
    OutputInvariant { length: usize, sample_rate: f64 },
}

/// The record a spectrum transforms: from `start`, inclusive, to `end`,
/// exclusive, taken as one period of the signal, as ViVA's `dft` takes it.
/// A record set to a whole number of periods is then coherent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FftTimeWindow {
    /// The record's first instant (seconds), inclusive.
    pub start: f64,
    /// The record's end (seconds), exclusive: one period after `start`.
    pub end: f64,
}

impl FftTimeWindow {
    pub const fn new(start: f64, end: f64) -> Self {
        Self { start, end }
    }

    fn validated(self) -> Result<Self, FftInputError> {
        if self.start.is_finite() && self.end.is_finite() && self.end > self.start {
            Ok(self)
        } else {
            Err(FftInputError::InvalidTimeWindow {
                start: self.start,
                end: self.end,
            })
        }
    }
}

/// How the transform's samples are made where the record holds none on its
/// grid: Eldo's resampling choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Resampling {
    /// A straight line between the neighbouring samples.
    #[default]
    Linear,
    /// The last sample at or before the grid point, held.
    SampleAndHold,
}

impl Resampling {
    /// Both choices, in the order a menu lists them.
    pub const ALL: [Self; 2] = [Self::Linear, Self::SampleAndHold];

    /// The choice as a menu names it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Linear => "Interpolate",
            Self::SampleAndHold => "Sample and hold",
        }
    }
}

/// End-to-end FFT input preparation options.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FftInputOptions {
    /// The record to transform; `None` is the whole record, its last sample
    /// taken as the end of its one period.
    pub time_window: Option<FftTimeWindow>,
    /// The transform's sample count `N`; `None` takes as many as the record
    /// holds inside its window, as [`auto_sample_count`] counts them.
    pub target_samples: Option<usize>,
    /// The rate the record is sampled at, in hertz, when the reader set a
    /// rate rather than a count: `N` is the rate times the record's length.
    pub target_rate: Option<f64>,
    /// How samples off the record's own grid are made.
    pub resampling: Resampling,
    /// The equal records the samples are cut into for averaging, and each
    /// one's transform's length over its own: what a count taken from the
    /// record has to suit.
    pub averages: usize,
    pub padding: usize,
}

impl Default for FftInputOptions {
    fn default() -> Self {
        Self {
            time_window: None,
            target_samples: None,
            target_rate: None,
            resampling: Resampling::Linear,
            averages: 1,
            padding: 1,
        }
    }
}

impl FftInputOptions {
    pub fn with_time_window(mut self, time_window: Option<FftTimeWindow>) -> Self {
        self.time_window = time_window;
        self
    }

    pub fn with_target_samples(mut self, target_samples: Option<usize>) -> Self {
        self.target_samples = target_samples;
        self
    }

    pub fn with_target_rate(mut self, target_rate: Option<f64>) -> Self {
        self.target_rate = target_rate;
        self
    }

    pub fn with_resampling(mut self, resampling: Resampling) -> Self {
        self.resampling = resampling;
        self
    }

    pub fn with_transform(mut self, averages: usize, padding: usize) -> Self {
        self.averages = averages;
        self.padding = padding;
        self
    }

    /// The samples these options take of `window`.
    fn sample_count(&self, window: &Window, survey: &Survey) -> Result<usize, FftInputError> {
        if let Some(count) = self.target_samples {
            return Ok(count);
        }
        let Some(rate) = self.target_rate else {
            return Ok(auto_sample_count(
                window.inside,
                survey.uniform,
                self.averages,
                self.padding,
            ));
        };
        let count = (rate * (window.stop - window.start)).round();
        let (minimum, maximum) = (MIN_FFT_SAMPLES, MAX_REFERENCE_RESAMPLE_POINTS);
        if count >= minimum as f64 && count <= maximum as f64 {
            Ok(count as usize)
        } else {
            Err(FftInputError::SamplesAtRate {
                rate,
                count,
                minimum,
                maximum,
            })
        }
    }
}

/// The samples taken of a record of `rows` rows when the reader sets neither
/// a count nor a rate: as many as it holds, shared equally among `averages`
/// records, each no longer than a transform `padding` times its length.
///
/// Rows at uniform steps are the samples themselves, so their number is kept
/// or lowered. Any other record is resampled in any case, and its number is
/// raised to the next with no prime factor above 5, which transforms fastest.
#[must_use]
pub fn auto_sample_count(
    rows: usize,
    uniform_steps: bool,
    averages: usize,
    padding: usize,
) -> usize {
    let (averages, padding) = (averages.max(1), padding.max(1));
    if rows / averages < MIN_FFT_SAMPLES {
        // Too few to share out, which the transform reports.
        return rows.min(MAX_REFERENCE_RESAMPLE_POINTS);
    }
    let most = MAX_REFERENCE_RESAMPLE_POINTS / averages.max(padding);
    let each = if uniform_steps {
        (rows / averages).min(most)
    } else {
        (rows.div_ceil(averages)..=most)
            .find(|count| only_small_factors(*count))
            .or_else(|| (1..=most).rev().find(|count| only_small_factors(*count)))
            .unwrap_or(most)
    };
    averages * each
}

fn only_small_factors(mut count: usize) -> bool {
    for factor in [2, 3, 5] {
        while count > 1 && count.is_multiple_of(factor) {
            count /= factor;
        }
    }
    count == 1
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedFftInput {
    /// Source label (typically waveform name).
    pub name: String,
    /// The unit the source is in; empty where nothing states one.
    pub unit: String,
    /// Uniformly sampled signal values.
    pub samples: Vec<f64>,
    /// Effective sample rate (Hz) for `samples`.
    pub sample_rate: f64,
    /// The record's own rows inside the record window.
    pub original_count: usize,
    /// Those rows stand at uniform steps.
    pub uniform_steps: bool,
    /// The record's mean over its window, taken out before the transform.
    pub dc_level: f64,
    /// The record transformed, `[start, end)`.
    pub record: FftTimeWindow,
}

/// Prepare a waveform for FFT analysis using explicit options.
///
/// The authored record is validated as a whole. Invalid samples, invalid
/// configuration, allocation failure, and unrepresentable derived values are
/// errors rather than silently discarded evidence. Slices state no unit.
pub fn prepare_fft_input_with_options(
    name: &str,
    time: &[f64],
    values: &[f64],
    options: FftInputOptions,
) -> Result<PreparedFftInput, FftInputError> {
    prepare((name, ""), &Slices { time, values }, options)
}

/// Prepare a waveform for FFT analysis as [`prepare_fft_input_with_options`] prepares the same
/// samples, reading its columns rather than slices. The columns are read a block at a time, so a
/// record kept in a results store is prepared whatever its length; a block that cannot be read is
/// [`FftInputError::Unreadable`]. The record is known by its name and the unit it is in.
pub fn prepare_fft_input_from_columns(
    label: (&str, &str),
    time: &crate::waveform::WaveformValues,
    values: &crate::waveform::WaveformValues,
    options: FftInputOptions,
) -> Result<PreparedFftInput, FftInputError> {
    prepare(label, &Columns { time, values }, options)
}

fn prepare(
    (name, unit): (&str, &str),
    record: &dyn Rows,
    options: FftInputOptions,
) -> Result<PreparedFftInput, FftInputError> {
    validate_target_count(options.target_samples)?;
    record::validate(record)?;
    let window = Window::of(record, options.time_window)?;
    let survey = window.survey(record)?;
    let count = options.sample_count(&window, &survey)?;
    let sample_rate = window.rate(count)?;
    let (mut samples, level) = if count < window.inside {
        reduced(record, &window, &survey, count, options.resampling)?
    } else {
        let mut samples = room_for_samples(count)?;
        window.on_grid(record, count, options.resampling, &mut |sample| {
            samples.push(sample);
            Ok(())
        })?;
        (samples, 0.0)
    };
    let dc_level = level + remove_dc_offset(&mut samples)?;
    if samples.len() != count || samples.iter().any(|value| !value.is_finite()) {
        return Err(FftInputError::OutputInvariant {
            length: samples.len(),
            sample_rate,
        });
    }
    Ok(PreparedFftInput {
        name: try_owned_name(name)?,
        unit: try_owned_name(unit)?,
        samples,
        sample_rate,
        original_count: window.inside,
        uniform_steps: survey.uniform,
        dc_level,
        record: FftTimeWindow::new(window.start, window.stop),
    })
}

/// The window as `count` samples, fewer than its rows, and its mean, which
/// is taken out of them.
fn reduced(
    record: &dyn Rows,
    window: &Window,
    survey: &Survey,
    count: usize,
    resampling: Resampling,
) -> Result<(Vec<f64>, f64), FftInputError> {
    let mut samples = room_for_samples(count)?;
    // The rows are transformed about the middle of their range, and in units
    // of half of it, so no sum overflows and a large mean costs a small
    // signal none of its digits.
    let middle = 0.5 * survey.least + 0.5 * survey.greatest;
    let reach = 0.5 * survey.greatest - 0.5 * survey.least;
    if reach == 0.0 {
        samples.resize(count, 0.0);
        return Ok((samples, middle));
    }
    // Rows at uniform steps are their own grid. Others are put on one at
    // least as dense, a whole number of points to each sample.
    let grid = if survey.uniform {
        window.inside
    } else {
        window.inside.div_ceil(count) * count
    };
    let mut transform = BlockTransform::new(grid, count / 2 + 1)?;
    let mut bins = vec![Complex::new(0.0, 0.0); count / 2 + 1];
    let mut block = Vec::with_capacity(transform.block().min(grid));
    let mut done = 0;
    window.on_grid(record, grid, resampling, &mut |sample| {
        block.push(Complex::new((sample - middle) / reach, 0.0));
        if block.len() == transform.block() {
            transform.add(&block, done, 0, &mut bins);
            done += block.len();
            block.clear();
        }
        Ok(())
    })?;
    if !block.is_empty() {
        transform.add(&block, done, 0, &mut bins);
    }
    drop((block, transform));

    // Back to samples: the inverse transform is the forward one of the
    // conjugate, and the bins above half the rate mirror those below.
    let mut mirrored = vec![Complex::new(0.0, 0.0); count];
    for (index, bin) in bins.iter().enumerate().skip(1) {
        mirrored[index] = bin.conj();
        mirrored[count - index] = *bin;
    }
    if count.is_multiple_of(2) {
        // The bin at half the rate stands for both signs of its frequency.
        mirrored[count / 2] = Complex::new(2.0 * bins[count / 2].re, 0.0);
    }
    let scale = reach / grid as f64;
    let level = middle + bins[0].re * scale;
    samples.extend(
        transformed(mirrored, count)?
            .iter()
            .map(|sample| sample.re * scale),
    );
    Ok((samples, level))
}

fn room_for_samples(count: usize) -> Result<Vec<f64>, FftInputError> {
    let mut samples = Vec::new();
    try_reserve_exact(
        &mut samples,
        count,
        FftInputAllocationStage::ResampledSamples,
    )?;
    Ok(samples)
}

fn validate_target_count(target: Option<usize>) -> Result<(), FftInputError> {
    match target {
        Some(value) if !(MIN_FFT_SAMPLES..=MAX_REFERENCE_RESAMPLE_POINTS).contains(&value) => {
            Err(FftInputError::InvalidTargetCount {
                value,
                minimum: MIN_FFT_SAMPLES,
                maximum: MAX_REFERENCE_RESAMPLE_POINTS,
            })
        }
        _ => Ok(()),
    }
}

/// Take the record's mean out of it, and return the mean.
fn remove_dc_offset(samples: &mut [f64]) -> Result<f64, FftInputError> {
    if samples.is_empty() {
        return Err(FftInputError::InsufficientSamples {
            length: 0,
            minimum: MIN_FFT_SAMPLES,
        });
    }
    if samples.iter().all(|value| *value == samples[0]) {
        let level = samples[0];
        samples.fill(0.0);
        return Ok(level);
    }
    let scale = samples
        .iter()
        .fold(0.0_f64, |max, value| max.max(value.abs()));
    if !scale.is_finite() || scale == 0.0 {
        return Err(FftInputError::Numerical {
            stage: "DC centering",
            index: 0,
            reason: "nonconstant record has an invalid scale",
        });
    }
    let mut sum =
        ExactFloatSum::with_capacity(samples.len(), FftInputAllocationStage::ExactSumPartials)?;
    for (index, &sample) in samples.iter().enumerate() {
        let normalized = sample / scale;
        if !normalized.is_finite() || (sample != 0.0 && normalized == 0.0) {
            return Err(FftInputError::Numerical {
                stage: "DC input scaling",
                index,
                reason: "normalization erased or overflowed a sample",
            });
        }
        sum.add(normalized)?;
    }
    let total = sum.finish()?;
    let count = exactly_represented_usize(samples.len()).ok_or(FftInputError::Numerical {
        stage: "DC centering",
        index: samples.len(),
        reason: "sample count is not exactly representable",
    })?;
    let mean = total / count;
    if !mean.is_finite() || !(-1.0..=1.0).contains(&mean) || (total != 0.0 && mean == 0.0) {
        return Err(FftInputError::Numerical {
            stage: "DC centering",
            index: samples.len(),
            reason: "normalized mean is unrepresentable",
        });
    }
    let represented_mean = mean * scale;
    if !represented_mean.is_finite() || (mean != 0.0 && represented_mean == 0.0) {
        return Err(FftInputError::Numerical {
            stage: "DC centering",
            index: samples.len(),
            reason: "restoring the mean scale erased or overflowed the mean",
        });
    }
    for (index, sample) in samples.iter_mut().enumerate() {
        let normalized = *sample / scale;
        let (high, low) =
            error_free_sum(normalized, -mean).map_err(|reason| FftInputError::Numerical {
                stage: "DC subtraction",
                index,
                reason,
            })?;
        let centered = high + low;
        if !centered.is_finite()
            || (centered == 0.0 && (high != 0.0 || low != 0.0 || *sample != represented_mean))
        {
            return Err(FftInputError::Numerical {
                stage: "DC subtraction",
                index,
                reason: "centering erased a nonzero difference",
            });
        }
        let restored = centered * scale;
        if !restored.is_finite() || (centered != 0.0 && restored == 0.0) {
            return Err(FftInputError::Numerical {
                stage: "DC output scaling",
                index,
                reason: "restoring the source scale erased or overflowed a sample",
            });
        }
        *sample = if restored == 0.0 { 0.0 } else { restored };
    }
    Ok(represented_mean)
}

struct ExactFloatSum {
    partials: Vec<f64>,
}

impl ExactFloatSum {
    fn with_capacity(
        capacity: usize,
        stage: FftInputAllocationStage,
    ) -> Result<Self, FftInputError> {
        let mut partials = Vec::new();
        try_reserve_exact(&mut partials, capacity, stage)?;
        Ok(Self { partials })
    }

    fn add(&mut self, mut value: f64) -> Result<(), FftInputError> {
        if !value.is_finite() {
            return Err(FftInputError::Numerical {
                stage: "exact accumulation",
                index: self.partials.len(),
                reason: "component is non-finite",
            });
        }
        if value == 0.0 {
            return Ok(());
        }
        let existing = self.partials.len();
        let mut retained = 0usize;
        for index in 0..existing {
            let mut partial = self.partials[index];
            if value.abs() < partial.abs() {
                std::mem::swap(&mut value, &mut partial);
            }
            let high = value + partial;
            if !high.is_finite() {
                return Err(FftInputError::Numerical {
                    stage: "exact accumulation",
                    index,
                    reason: "partial sum is non-finite",
                });
            }
            let low = partial - (high - value);
            if low != 0.0 {
                self.partials[retained] = low;
                retained += 1;
            }
            value = high;
        }
        self.partials.truncate(retained);
        if value != 0.0 {
            self.partials.push(value);
        }
        Ok(())
    }

    fn finish(self) -> Result<f64, FftInputError> {
        let mut result = 0.0;
        for (index, partial) in self.partials.into_iter().enumerate() {
            let next = result + partial;
            if !next.is_finite() {
                return Err(FftInputError::Numerical {
                    stage: "exact accumulation",
                    index,
                    reason: "final sum is non-finite",
                });
            }
            result = next;
        }
        Ok(if result == 0.0 { 0.0 } else { result })
    }
}

fn error_free_sum(left: f64, right: f64) -> Result<(f64, f64), &'static str> {
    let sum = left + right;
    if !sum.is_finite() {
        return Err("floating-point sum is non-finite");
    }
    let right_virtual = sum - left;
    let residual = (left - (sum - right_virtual)) + (right - right_virtual);
    if !residual.is_finite() {
        return Err("floating-point sum residual is non-finite");
    }
    Ok((sum, residual))
}

fn exactly_represented_usize(value: usize) -> Option<f64> {
    let represented = value as f64;
    (represented.is_finite() && represented as usize == value).then_some(represented)
}

fn try_owned_name(name: &str) -> Result<String, FftInputError> {
    let mut owned = String::new();
    owned
        .try_reserve_exact(name.len())
        .map_err(|_| FftInputError::Allocation {
            stage: FftInputAllocationStage::Name.label(),
            requested: name.len(),
        })?;
    owned.push_str(name);
    Ok(owned)
}

fn try_reserve_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
    stage: FftInputAllocationStage,
) -> Result<(), FftInputError> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| FftInputError::Allocation {
            stage: stage.label(),
            requested: additional,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn uniform_record(length: usize, start: f64, interval: f64) -> (Vec<f64>, Vec<f64>) {
        let time = (0..length)
            .map(|index| start + index as f64 * interval)
            .collect::<Vec<_>>();
        // One period over the record's `length − 1` steps, the last sample
        // ending it.
        let values = (0..length)
            .map(|index| (2.0 * PI * index as f64 / (length - 1) as f64).sin() + 4.0)
            .collect::<Vec<_>>();
        (time, values)
    }

    #[test]
    fn authored_grid_is_validated_without_truncation_or_sample_dropping() {
        let (time, values) = uniform_record(MIN_FFT_SAMPLES, 0.0, 1.0);
        assert!(matches!(
            prepare_fft_input_with_options(
                "short",
                &time[..MIN_FFT_SAMPLES - 1],
                &values[..MIN_FFT_SAMPLES - 1],
                FftInputOptions::default()
            ),
            Err(FftInputError::InsufficientSamples {
                length,
                minimum: MIN_FFT_SAMPLES
            }) if length == MIN_FFT_SAMPLES - 1
        ));
        assert!(matches!(
            prepare_fft_input_with_options(
                "mismatch",
                &time,
                &values[..values.len() - 1],
                FftInputOptions::default()
            ),
            Err(FftInputError::LengthMismatch { .. })
        ));

        for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut invalid_time = time.clone();
            invalid_time[6] = nonfinite;
            assert!(matches!(
                prepare_fft_input_with_options(
                    "nonfinite-time",
                    &invalid_time,
                    &values,
                    FftInputOptions::default()
                ),
                Err(FftInputError::NonFiniteTime { index: 6, .. })
            ));

            let mut invalid_values = values.clone();
            invalid_values[7] = nonfinite;
            assert!(matches!(
                prepare_fft_input_with_options(
                    "nonfinite-value",
                    &time,
                    &invalid_values,
                    FftInputOptions::default()
                ),
                Err(FftInputError::NonFiniteValue { index: 7, .. })
            ));
        }

        for current in [time[7], time[7] - 1.0] {
            let mut nonmonotonic = time.clone();
            nonmonotonic[8] = current;
            assert!(matches!(
                prepare_fft_input_with_options(
                    "nonmonotonic",
                    &nonmonotonic,
                    &values,
                    FftInputOptions::default()
                ),
                Err(FftInputError::NonIncreasingTime { index: 8, .. })
            ));
        }
    }

    #[test]
    fn invalid_configuration_is_rejected_instead_of_clamped_or_ignored() {
        let (time, values) = uniform_record(32, 0.0, 1.0);
        let invalid_target = FftInputOptions::default().with_target_samples(Some(0));
        assert!(matches!(
            prepare_fft_input_with_options("target", &time, &values, invalid_target),
            Err(FftInputError::InvalidTargetCount { .. })
        ));

        // A second at 2 Hz is no spectrum, and neither is one of 10⁸ samples.
        for rate in [2.0 / 31.0, 1.0e8 / 31.0, f64::NAN] {
            let options = FftInputOptions::default().with_target_rate(Some(rate));
            assert!(matches!(
                prepare_fft_input_with_options("rate", &time, &values, options),
                Err(FftInputError::SamplesAtRate { .. })
            ));
        }

        let invalid_window =
            FftInputOptions::default().with_time_window(Some(FftTimeWindow::new(f64::NAN, 1.0)));
        assert!(matches!(
            prepare_fft_input_with_options("window", &time, &values, invalid_window),
            Err(FftInputError::InvalidTimeWindow { .. })
        ));

        let reversed_window =
            FftInputOptions::default().with_time_window(Some(FftTimeWindow::new(4.0, 3.0)));
        assert!(matches!(
            prepare_fft_input_with_options("window", &time, &values, reversed_window),
            Err(FftInputError::InvalidTimeWindow { .. })
        ));

        // One period [0, 4) of a record sampled each second holds 4 samples.
        let short_window =
            FftInputOptions::default().with_time_window(Some(FftTimeWindow::new(0.0, 4.0)));
        assert!(matches!(
            prepare_fft_input_with_options("window", &time, &values, short_window),
            Err(FftInputError::InsufficientWindowSamples { retained: 4, .. })
        ));
    }

    #[test]
    fn allocation_failures_preserve_every_preparation_stage() {
        for stage in [
            FftInputAllocationStage::Name,
            FftInputAllocationStage::ResampledSamples,
            FftInputAllocationStage::ExactSumPartials,
        ] {
            let mut bytes = Vec::<u8>::new();
            assert_eq!(
                try_reserve_exact(&mut bytes, usize::MAX, stage),
                Err(FftInputError::Allocation {
                    stage: stage.label(),
                    requested: usize::MAX,
                })
            );
        }

        assert!(matches!(
            ExactFloatSum::with_capacity(usize::MAX, FftInputAllocationStage::ExactSumPartials),
            Err(FftInputError::Allocation {
                stage: "exact DC-mean residuals",
                requested: usize::MAX
            })
        ));
    }

    #[test]
    fn uniform_record_preserves_rate_and_removes_dc() {
        let (time, values) = uniform_record(32, 0.0, 0.25);
        let prepared =
            prepare_fft_input_with_options("ordinary", &time, &values, FftInputOptions::default())
                .expect("ordinary uniform record should qualify");
        assert_eq!(prepared.name, "ordinary");
        // The last sample ends the record's one period: 31 samples over
        // [0, 7.75) at 4 per second.
        assert_eq!(prepared.original_count, 31);
        assert_eq!(prepared.samples.len(), 31);
        assert!(prepared.uniform_steps);
        assert_eq!(prepared.sample_rate, 4.0);
        assert_eq!(prepared.record, FftTimeWindow::new(0.0, 7.75));
        assert!(prepared.samples.iter().all(|value| value.is_finite()));
        assert!(prepared.samples.iter().sum::<f64>().abs() <= 32.0 * f64::EPSILON);
    }

    #[test]
    fn finite_extreme_constants_center_to_exact_zero() {
        let time = (0..=MIN_FFT_SAMPLES)
            .map(|index| index as f64)
            .collect::<Vec<_>>();
        for constant in [f64::MAX, f64::from_bits(1)] {
            let values = vec![constant; MIN_FFT_SAMPLES + 1];
            let prepared = prepare_fft_input_with_options(
                "constant",
                &time,
                &values,
                FftInputOptions::default(),
            )
            .expect("a finite constant record has an exact zero centered signal");
            assert!(prepared.samples.iter().all(|value| *value == 0.0));
        }
    }

    #[test]
    fn mixed_scale_centering_fails_when_normalization_erases_evidence() {
        let time = (0..=MIN_FFT_SAMPLES)
            .map(|index| index as f64)
            .collect::<Vec<_>>();
        let mut values = vec![f64::MAX; MIN_FFT_SAMPLES + 1];
        values[3] = f64::from_bits(1);
        assert!(matches!(
            prepare_fft_input_with_options("mixed", &time, &values, FftInputOptions::default()),
            Err(FftInputError::Numerical {
                stage: "DC input scaling",
                index: 3,
                ..
            })
        ));
    }

    #[test]
    fn nonuniform_resampling_is_linear_over_one_period_from_the_start() {
        let data = (0..=MIN_FFT_SAMPLES)
            .map(|index| {
                let time = (index * index) as f64;
                (time, 3.0 * time - 7.0)
            })
            .collect::<Vec<_>>();
        let (time, values): (Vec<_>, Vec<_>) = data.iter().copied().unzip();
        let stop = time[MIN_FFT_SAMPLES];
        let on_grid = |resampling| {
            let rows = Slices {
                time: &time,
                values: &values,
            };
            let window = Window::of(&rows, None).expect("the whole record");
            let mut samples = Vec::new();
            window
                .on_grid(&rows, MIN_FFT_SAMPLES, resampling, &mut |sample| {
                    samples.push(sample);
                    Ok(())
                })
                .expect("a grid inside the record");
            samples
        };
        let resampled = on_grid(Resampling::Linear);
        assert_eq!(resampled.len(), MIN_FFT_SAMPLES);
        assert_eq!(resampled[0], values[0]);
        for (index, value) in resampled.iter().enumerate() {
            let time = stop * index as f64 / MIN_FFT_SAMPLES as f64;
            let expected = 3.0 * time - 7.0;
            let ulp = expected.abs().next_up() - expected.abs();
            assert!((*value - expected).abs() <= 2.0 * ulp);
        }

        // Sample and hold keeps the last sample at or before each point.
        for (index, value) in on_grid(Resampling::SampleAndHold).iter().enumerate() {
            let time = stop * index as f64 / MIN_FFT_SAMPLES as f64;
            let before = data.iter().rev().find(|(t, _)| *t <= time).expect("a row");
            assert_eq!(*value, before.1, "grid point {index} at {time}");
        }
    }

    #[test]
    fn overflowing_raw_time_span_still_has_a_qualified_finite_rate() {
        let interval_count = MIN_FFT_SAMPLES as f64;
        let time = (0..=MIN_FFT_SAMPLES)
            .map(|index| f64::MAX * (2.0 * index as f64 / interval_count - 1.0))
            .collect::<Vec<_>>();
        let values = vec![f64::MAX; MIN_FFT_SAMPLES + 1];
        let prepared = prepare_fft_input_with_options(
            "extreme-time",
            &time,
            &values,
            FftInputOptions::default(),
        )
        .expect("raw span overflow is not a semantic failure when the rate is representable");
        assert!(prepared.sample_rate.is_finite() && prepared.sample_rate > 0.0);
        assert!(prepared.samples.iter().all(|value| *value == 0.0));
    }

    #[test]
    fn timestamp_ulp_must_be_small_relative_to_nominal_interval() {
        let start = 1.0e16;
        let time = (0..=MIN_FFT_SAMPLES)
            .map(|index| start + 2.0 * index as f64)
            .collect::<Vec<_>>();
        let values = vec![1.0; MIN_FFT_SAMPLES + 1];
        assert!(matches!(
            prepare_fft_input_with_options(
                "poor-resolution",
                &time,
                &values,
                FftInputOptions::default()
            ),
            Err(FftInputError::TimestampResolution { .. })
        ));
    }

    /// A record that starts long after time zero is put on its grid by the
    /// time since its start, whose steps its times still tell apart.
    #[test]
    fn a_record_far_from_time_zero_is_resampled() {
        let (start, interval) = (1.0e16, 4.0e9);
        let time = (0..=MIN_FFT_SAMPLES)
            .map(|index| start + interval * index as f64)
            .collect::<Vec<_>>();
        let values = (0..=MIN_FFT_SAMPLES)
            .map(|index| index as f64)
            .collect::<Vec<_>>();
        let options = FftInputOptions::default().with_target_samples(Some(1024));
        let prepared = prepare_fft_input_with_options("late", &time, &values, options)
            .expect("steps two thousand million times the times' own spacing");
        // The times are 2 s apart at the closest, 5e-10 of a step, and a row
        // that close to a grid point is the sample there.
        for (index, sample) in prepared.samples.iter().enumerate() {
            let expected = index as f64 / 64.0;
            assert!((sample + prepared.dc_level - expected).abs() <= 2.0e-9);
        }
    }

    /// A column kept in a store, read a block at a time.
    struct Stored(Vec<f64>);

    impl crate::waveform::ColumnSource for Stored {
        fn name(&self) -> &str {
            "column"
        }

        fn store(&self) -> String {
            "run.rsr".to_owned()
        }

        fn rows(&self) -> u64 {
            self.0.len() as u64
        }

        fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
            let first = first as usize;
            out.copy_from_slice(&self.0[first..first + out.len()]);
            Ok(())
        }
    }

    fn stored(values: &[f64]) -> crate::waveform::WaveformValues {
        crate::waveform::WaveformValues::stored(
            std::sync::Arc::new(Stored(values.to_vec())),
            crate::waveform::StoredWindow {
                first: 0,
                rows: values.len() as u64,
                lead: crate::waveform::WindowLead::None,
            },
        )
        .expect("the window fits the column")
    }

    /// Columns prepare what slices of the same samples prepare: a record of several blocks cut by
    /// a time window, in memory, in a store and one of each, and each refusal at the same row.
    #[test]
    fn columns_prepare_what_slices_of_the_same_samples_prepare() {
        use crate::waveform::{BLOCK_SAMPLES, WaveformValues};
        let rows = 3 * BLOCK_SAMPLES + 17;
        let (time, values) = uniform_record(rows, 0.0, 1.0e-9);
        let options = FftInputOptions::default().with_time_window(Some(FftTimeWindow {
            start: 1.0e-6,
            end: (rows - 500) as f64 * 1.0e-9,
        }));
        let prepared = prepare_fft_input_with_options("v", &time, &values, options);
        assert!(prepared.is_ok(), "{prepared:?}");
        let columns = [
            (
                WaveformValues::from(time.clone()),
                WaveformValues::from(values.clone()),
            ),
            (stored(&time), stored(&values)),
            (WaveformValues::from(time.clone()), stored(&values)),
        ];
        for (time, values) in &columns {
            assert_eq!(
                prepare_fft_input_from_columns(("v", ""), time, values, options),
                prepared
            );
        }

        let mut repeated = time.clone();
        repeated[2 * BLOCK_SAMPLES + 5] = repeated[2 * BLOCK_SAMPLES + 4];
        let refused = prepare_fft_input_with_options("v", &repeated, &values, options);
        assert!(
            matches!(refused, Err(FftInputError::NonIncreasingTime { index, .. }) if index == 2 * BLOCK_SAMPLES + 5),
            "{refused:?}"
        );
        assert_eq!(
            prepare_fft_input_from_columns(
                ("v", ""),
                &stored(&repeated),
                &stored(&values),
                options
            ),
            refused
        );
        let mut gap = values.clone();
        gap[BLOCK_SAMPLES + 3] = f64::NAN;
        assert!(matches!(
            prepare_fft_input_from_columns(("v", ""), &stored(&time), &stored(&gap), options),
            Err(FftInputError::NonFiniteValue { index, .. }) if index == BLOCK_SAMPLES + 3
        ));
        for reduced in [
            options.with_target_samples(Some(4096)),
            options.with_target_samples(Some(1000)),
        ] {
            let prepared = prepare_fft_input_with_options("v", &time, &values, reduced);
            assert!(prepared.is_ok(), "{prepared:?}");
            for (time, values) in &columns {
                assert_eq!(
                    prepare_fft_input_from_columns(("v", ""), time, values, reduced),
                    prepared
                );
            }
        }
        let narrow = options.with_time_window(Some(FftTimeWindow {
            start: 1.0e-6,
            end: 1.0e-6 + 2.0e-9,
        }));
        assert_eq!(
            prepare_fft_input_from_columns(("v", ""), &stored(&time), &stored(&values), narrow),
            prepare_fft_input_with_options("v", &time, &values, narrow)
        );
    }

    /// The record is N samples over [start, stop), one period of the signal,
    /// as ViVA's `dft` takes it. A transient written to an exact whole number
    /// of periods, 127 cycles of 1 kHz at 4096 steps (4097 points, 0 to
    /// 127 ms inclusive), is then coherent: the 4096 samples are numpy's
    /// coherent record, and its rectangular spectrum holds the tone in bin 127
    /// with every other bin at rounding. Taking the end sample into the
    /// period, as the record once did, leaked the tone and read SNR 29 dB.
    #[test]
    fn a_whole_number_of_periods_is_a_coherent_record() {
        use crate::fft::data::{FftData, SpectrumAnalysis, SpectrumNormalization};
        use crate::fft::window::WindowFunction;
        let (cycles, n) = (127.0_f64, 4096_usize);
        let step = cycles * 1.0e-3 / n as f64;
        let time = (0..=n).map(|k| k as f64 * step).collect::<Vec<_>>();
        let values = time
            .iter()
            .map(|t| (2.0 * PI * 1.0e3 * t).sin())
            .collect::<Vec<_>>();
        for window in [None, Some(FftTimeWindow::new(0.0, cycles * 1.0e-3))] {
            let options = FftInputOptions::default().with_time_window(window);
            let prepared = prepare_fft_input_with_options("V(out)", &time, &values, options)
                .expect("a coherent record");
            assert_eq!(prepared.samples.len(), n);
            assert!((prepared.sample_rate - n as f64 / (cycles * 1.0e-3)).abs() < 1.0e-6);
            let data = FftData::from_time_domain_with_normalization(
                "V(out)",
                &prepared.samples,
                prepared.sample_rate,
                WindowFunction::Rectangular,
                SpectrumNormalization::Rms,
            )
            .expect("a spectrum");
            let analysis = SpectrumAnalysis::analyze(&data, 10).expect("its figures");
            assert_eq!(analysis.fundamental_bin, Some(127));
            assert!((analysis.fundamental_frequency.unwrap() - 1.0e3).abs() < 1.0e-9);
            assert!((analysis.fundamental_db.unwrap() + 3.010_299_956_639_812).abs() < 1.0e-9);
            assert!(analysis.snr_db.unwrap() > 250.0, "{analysis:?}");
            assert!(analysis.sfdr_db.unwrap() > 250.0, "{analysis:?}");
            assert!(analysis.thd_percent.unwrap() < 1.0e-10, "{analysis:?}");
        }
    }

    /// The steady state of a 1 kHz, 0 to 1 V square wave through an RC low
    /// pass of τ = 100 µs, as a transient writes it: fine steps at each edge,
    /// coarse between. Each half period is an exponential towards the rail,
    /// `v(t) = rail + (v₀ − rail)·e^(−t/τ)`, starting from the level the last
    /// one ended at, `v₀ = 1/(1 + e^(−T/2τ))` after a rising edge.
    fn rc_square_wave(cycles: usize) -> (Vec<f64>, Vec<f64>) {
        let (period, tau) = (1.0e-3_f64, 1.0e-4_f64);
        let half = period / 2.0;
        let high_start = 1.0 / (1.0 + (-half / tau).exp());
        let low_start = 1.0 - high_start;
        let level = |t: f64| {
            let phase = t.rem_euclid(period);
            if phase < half {
                1.0 + (low_start - 1.0) * (-phase / tau).exp()
            } else {
                high_start * (-(phase - half) / tau).exp()
            }
        };
        let mut time = vec![0.0];
        let mut t = 0.0_f64;
        let end = cycles as f64 * period;
        while t < end {
            let since_edge = t.rem_euclid(half);
            // 1 ns steps for 20 ns after each edge, then growing to 10 µs.
            let step = if since_edge < 2.0e-8 {
                1.0e-9
            } else {
                (since_edge * 0.05).clamp(1.0e-9, 1.0e-5)
            };
            let next_edge = (t / half).floor() * half + half;
            t = (t + step).min(next_edge).min(end);
            time.push(t);
        }
        let values = time.iter().map(|t| level(*t)).collect();
        (time, values)
    }

    /// Auto N resamples a record whose steps are not uniform, rather than
    /// refusing it on a timestamp check: a transient's switching edges take
    /// steps a billionth of their timestamps, and the record once got no
    /// spectrum at all. The THD through HD10 is the Fourier series' answer,
    /// 20.27 %: the odd harmonics `4/(πk)` of the square wave, each through
    /// the low pass `1/√(1 + (2πk·f₀τ)²)`.
    #[test]
    fn auto_n_resamples_a_transient_and_reads_its_fourier_series() {
        use crate::fft::data::{FftData, SpectrumAnalysis, SpectrumNormalization};
        use crate::fft::window::WindowFunction;
        let (time, values) = rc_square_wave(20);
        let prepared =
            prepare_fft_input_with_options("V(out)", &time, &values, FftInputOptions::default())
                .expect("a transient record resamples");
        let data = FftData::from_time_domain_with_normalization(
            "V(out)",
            &prepared.samples,
            prepared.sample_rate,
            WindowFunction::Hanning,
            SpectrumNormalization::Rms,
        )
        .expect("a spectrum");
        let analysis = SpectrumAnalysis::analyze(&data, 10).expect("its figures");
        let amplitude = |k: f64| 4.0 / (PI * k) / (1.0 + (2.0 * PI * k * 0.1).powi(2)).sqrt();
        let thd = 100.0
            * [3.0, 5.0, 7.0, 9.0]
                .iter()
                .map(|k| amplitude(*k).powi(2))
                .sum::<f64>()
                .sqrt()
            / amplitude(1.0);
        assert!((thd - 20.27).abs() < 0.01, "the closed form itself: {thd}");
        let measured = analysis.thd_percent.expect("THD");
        assert!(
            (measured - thd).abs() < 0.03,
            "THD {measured} % against the Fourier series' {thd} %"
        );
        // The fundamental's rms level, 0.5 of the square's 4/π, through the
        // low pass.
        let level = 20.0 * (amplitude(1.0) / 2.0 / std::f64::consts::SQRT_2).log10();
        assert!(
            (analysis.fundamental_db.unwrap() - level).abs() < 0.01,
            "{} against {level}",
            analysis.fundamental_db.unwrap()
        );
        // The record's mean, taken out before the transform, is its DC.
        assert!(
            (prepared.dc_level - 0.5).abs() < 1.0e-3,
            "{}",
            prepared.dc_level
        );
    }
}
