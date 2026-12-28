//! The rows of a record: checked, cut to a time window and put on a uniform
//! grid, read a block at a time so a record of any length can be prepared
//! without being held.

use std::ops::Range;

use super::{FftInputError, FftTimeWindow, MIN_FFT_SAMPLES, Resampling};
use crate::waveform::{ColumnReadFailure, WaveformValues};

/// How far a row may stand from a point of a grid, in steps of the grid, and
/// be the sample at that point: the rounding a written time step carries.
const ON_GRID: f64 = 1.0e-9;
/// How far the rows may stand from the uniform grid of as many points, in
/// steps, and be that grid's own samples up to a correction in proportion.
const NEARLY_ON_GRID: f64 = 1.0e-3;
/// The coarsest time stamps, in steps of the record, a spectrum is taken
/// from: a sample a thousandth of a step out of place is as far off as the
/// relative accuracy a transient run is solved to.
const COARSEST_STAMPS: f64 = 1.0e-3;

/// A source of `(time, value)` rows in the order of time.
pub(super) trait Rows {
    /// The number of times and of values.
    fn counts(&self) -> (usize, usize);
    /// The first and the last time.
    fn ends(&self) -> (f64, f64);
    /// The number of rows before the first that `before` does not hold for.
    fn rows_before(&self, before: &dyn Fn(f64) -> bool) -> usize;
    /// Every row of `rows`, in order.
    fn each(
        &self,
        rows: Range<usize>,
        each: &mut dyn FnMut(f64, f64) -> Result<(), FftInputError>,
    ) -> Result<(), FftInputError>;
}

/// Rows held in two slices.
pub(super) struct Slices<'a> {
    pub(super) time: &'a [f64],
    pub(super) values: &'a [f64],
}

impl Rows for Slices<'_> {
    fn counts(&self) -> (usize, usize) {
        (self.time.len(), self.values.len())
    }

    fn ends(&self) -> (f64, f64) {
        let first = self.time.first().copied().unwrap_or(f64::NAN);
        (first, self.time.last().copied().unwrap_or(f64::NAN))
    }

    fn rows_before(&self, before: &dyn Fn(f64) -> bool) -> usize {
        self.time.partition_point(|time| before(*time))
    }

    fn each(
        &self,
        rows: Range<usize>,
        each: &mut dyn FnMut(f64, f64) -> Result<(), FftInputError>,
    ) -> Result<(), FftInputError> {
        self.time[rows.clone()]
            .iter()
            .zip(&self.values[rows])
            .try_for_each(|(&time, &value)| each(time, value))
    }
}

/// Rows of two columns, in memory or in a results store.
pub(super) struct Columns<'a> {
    pub(super) time: &'a WaveformValues,
    pub(super) values: &'a WaveformValues,
}

impl Rows for Columns<'_> {
    fn counts(&self) -> (usize, usize) {
        (self.time.len(), self.values.len())
    }

    fn ends(&self) -> (f64, f64) {
        let last = self.time.len().saturating_sub(1);
        let at = |row| self.time.sample(row).unwrap_or(f64::NAN);
        (at(0), at(last))
    }

    fn rows_before(&self, before: &dyn Fn(f64) -> bool) -> usize {
        self.time.partition_point(before)
    }

    /// The columns' blocks need not line up.
    fn each(
        &self,
        rows: Range<usize>,
        each: &mut dyn FnMut(f64, f64) -> Result<(), FftInputError>,
    ) -> Result<(), FftInputError> {
        let unreadable =
            |failure: ColumnReadFailure| FftInputError::Unreadable(failure.to_string());
        let (mut times, mut samples) = (self.time.blocks(rows.clone()), self.values.blocks(rows));
        let (mut time_block, mut time_at) = (std::borrow::Cow::Borrowed(&[][..]), 0);
        let (mut value_block, mut value_at) = (std::borrow::Cow::Borrowed(&[][..]), 0);
        loop {
            if time_at == time_block.len() {
                let Some(block) = times.next() else {
                    return Ok(());
                };
                (time_block, time_at) = (block.map_err(unreadable)?, 0);
            }
            if value_at == value_block.len() {
                let Some(block) = samples.next() else {
                    return Ok(());
                };
                (value_block, value_at) = (block.map_err(unreadable)?, 0);
            }
            let run = (time_block.len() - time_at).min(value_block.len() - value_at);
            for (&time, &value) in time_block[time_at..time_at + run]
                .iter()
                .zip(&value_block[value_at..value_at + run])
            {
                each(time, value)?;
            }
            time_at += run;
            value_at += run;
        }
    }
}

/// Check the whole record: as many times as values, enough of them, each
/// finite, and time running forward.
pub(super) fn validate(record: &dyn Rows) -> Result<(), FftInputError> {
    let (time_count, value_count) = record.counts();
    if time_count != value_count {
        return Err(FftInputError::LengthMismatch {
            time_count,
            value_count,
        });
    }
    if time_count < MIN_FFT_SAMPLES {
        return Err(FftInputError::InsufficientSamples {
            length: time_count,
            minimum: MIN_FFT_SAMPLES,
        });
    }
    let mut previous = None;
    let mut index = 0;
    record.each(0..time_count, &mut |time, value| {
        if !time.is_finite() {
            return Err(FftInputError::NonFiniteTime { index, value: time });
        }
        if !value.is_finite() {
            return Err(FftInputError::NonFiniteValue { index, value });
        }
        if let Some(previous) = previous
            && time <= previous
        {
            return Err(FftInputError::NonIncreasingTime {
                index,
                previous,
                current: time,
            });
        }
        previous = Some(time);
        index += 1;
        Ok(())
    })
}

/// The part of a record a spectrum transforms, `[start, stop)`.
///
/// Times are measured from its start, and halved: the difference of two
/// finite times can be past the largest number, half of it cannot, and a
/// ratio of two halves is the ratio.
pub(super) struct Window {
    /// Every row from the last at or before the start to the first at or
    /// after the end, so each point of a grid in the window has a row on
    /// either side.
    rows: Range<usize>,
    /// The rows inside the window.
    pub(super) inside: usize,
    pub(super) start: f64,
    pub(super) stop: f64,
}

/// What a pass over a window's rows finds.
pub(super) struct Survey {
    pub(super) least: f64,
    pub(super) greatest: f64,
    /// The rows inside the window are the samples of its uniform grid.
    pub(super) uniform: bool,
}

impl Window {
    /// The window `asked` for, kept inside the record; the whole record when
    /// none is, its last row taken as the end of its one period.
    pub(super) fn of(
        record: &dyn Rows,
        asked: Option<FftTimeWindow>,
    ) -> Result<Self, FftInputError> {
        let (first, last) = record.ends();
        let too_few = |window: FftTimeWindow, retained| FftInputError::InsufficientWindowSamples {
            start: window.start,
            end: window.end,
            retained,
        };
        let (start, stop) = match asked {
            None => (first, last),
            Some(window) => {
                let window = window.validated()?;
                let (start, stop) = (window.start.max(first), window.end.min(last));
                if stop <= start {
                    return Err(too_few(window, 0));
                }
                (start, stop)
            }
        };
        let through_start = record.rows_before(&|time| time <= start);
        let before_start = record.rows_before(&|time| time < start);
        // A time summed step by step can miss the end it was meant to land
        // on: a row within a millionth of a step of the end is at it.
        let steps = (record.rows_before(&|time| time < stop) - before_start).max(1) as f64;
        let step = stop / steps - start / steps;
        let resolution = resolution(start, stop);
        if resolution > COARSEST_STAMPS * step {
            return Err(FftInputError::TimestampResolution { resolution, step });
        }
        let slack = (step * 1.0e-6).max(4.0 * resolution);
        let before_stop = record.rows_before(&|time| time < stop - slack);
        let window = Self {
            rows: through_start.saturating_sub(1)..(before_stop + 1).min(record.counts().0),
            inside: before_stop.saturating_sub(before_start),
            start,
            stop,
        };
        if window.inside < MIN_FFT_SAMPLES {
            return Err(too_few(FftTimeWindow::new(start, stop), window.inside));
        }
        Ok(window)
    }

    /// Half the time from the window's start to `time`.
    fn half_offset(&self, time: f64) -> f64 {
        0.5 * time - 0.5 * self.start
    }

    /// The rate `count` samples over the window are taken at.
    pub(super) fn rate(&self, count: usize) -> Result<f64, FftInputError> {
        let sample_rate = 0.5 * count as f64 / self.half_offset(self.stop);
        if sample_rate.is_finite() && sample_rate > 0.0 {
            Ok(sample_rate)
        } else {
            Err(FftInputError::InvalidSampleRate { sample_rate })
        }
    }

    pub(super) fn survey(&self, record: &dyn Rows) -> Result<Survey, FftInputError> {
        let half = self.half_offset(self.stop);
        let slack = NEARLY_ON_GRID * half / self.inside as f64;
        let mut survey = Survey {
            least: f64::INFINITY,
            greatest: f64::NEG_INFINITY,
            uniform: true,
        };
        let mut index = 0;
        record.each(self.rows.clone(), &mut |time, value| {
            survey.least = survey.least.min(value);
            survey.greatest = survey.greatest.max(value);
            if time >= self.start && index < self.inside {
                let point = half * (index as f64 / self.inside as f64);
                survey.uniform &= (self.half_offset(time) - point).abs() <= slack;
                index += 1;
            }
            Ok(())
        })?;
        Ok(survey)
    }

    /// The record's values at the `count` points `start + k·(stop − start)/count`
    /// in order, each made from the rows as `resampling` says. A row that
    /// stands at a point is the sample there.
    pub(super) fn on_grid(
        &self,
        record: &dyn Rows,
        count: usize,
        resampling: Resampling,
        sample: &mut dyn FnMut(f64) -> Result<(), FftInputError>,
    ) -> Result<(), FftInputError> {
        let half = self.half_offset(self.stop);
        let slack = ON_GRID * half / count as f64 + resolution(self.start, self.stop);
        let (mut index, mut point) = (0, 0.0);
        let mut before: Option<(f64, f64)> = None;
        record.each(self.rows.clone(), &mut |time, value| {
            let offset = self.half_offset(time);
            while index < count && point <= offset + slack {
                sample(match (before, resampling) {
                    _ if offset - point <= slack => value,
                    (Some((_, held)), Resampling::SampleAndHold) => held,
                    (Some((earlier, held)), Resampling::Linear) => {
                        let part = (point - earlier) / (offset - earlier);
                        // Rounding must not carry the point past its ends.
                        (held * (1.0 - part) + value * part).clamp(held.min(value), held.max(value))
                    }
                    (None, _) => return Err(FftInputError::Unbracketed { index }),
                })?;
                index += 1;
                point = half * (index as f64 / count as f64);
            }
            before = Some((offset, value));
            Ok(())
        })?;
        if index < count {
            return Err(FftInputError::Unbracketed { index });
        }
        Ok(())
    }
}

/// The spacing of the numbers a time between `start` and `stop` can be
/// written in.
fn resolution(start: f64, stop: f64) -> f64 {
    let largest = start.abs().max(stop.abs());
    largest - largest.next_down()
}
