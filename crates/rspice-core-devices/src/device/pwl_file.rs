//! PWL (Piecewise Linear) File Loading
//!
//! Supports loading waveform data from external files for PWL sources:
//! - **CSV format**: Two-column (time, value) text files
//! - **WAV format**: Audio files converted to time-value pairs
//!
//! # SPICE Syntax
//! ```text
//! V1 in 0 PWL FILE="stimulus.csv"
//! V2 in 0 PWL FILE="audio.wav" TSCALE=1e-3 VSCALE=5
//! ```
//!
//! # Tables kept in memory
//! A line names a file, and a table can also be kept in memory under the path
//! a line names ([`register_table`]): a run that carries its tables with it
//! reads them so, with or without a file system, and a browser, which has
//! none, reads every table that way. A kept table is read in place of any file
//! at that path, by the same readers, so a table reads alike from either.
//!
//! # Performance
//! Uses binary search for O(log n) interpolation on large datasets.

use crate::Value;
use crate::netlist::PwlDataRule;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

//=============================================================================
// Errors
//=============================================================================

/// Errors that can occur when loading PWL files
#[derive(Debug)]
pub enum PwlFileError {
    /// File not found or inaccessible
    IoError(std::io::Error),
    /// Invalid CSV format
    ParseError(String),
    /// Invalid WAV format
    WavError(String),
    /// Empty file or no data points
    EmptyData,
    /// Time values not monotonically increasing
    NonMonotonic,
    /// Non-finite time/value data encountered
    NonFiniteData,
    /// A configured runtime-data resource limit was exceeded.
    ResourceLimit(crate::resource::ResourceLimitError),
}

impl std::fmt::Display for PwlFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PwlFileError::IoError(e) => write!(f, "IO error: {}", e),
            PwlFileError::ParseError(s) => write!(f, "Parse error: {}", s),
            PwlFileError::WavError(s) => write!(f, "WAV error: {}", s),
            PwlFileError::EmptyData => write!(f, "No data points found"),
            PwlFileError::NonMonotonic => write!(f, "Time values must be monotonically increasing"),
            PwlFileError::NonFiniteData => write!(f, "Time/value data must be finite"),
            PwlFileError::ResourceLimit(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PwlFileError {}

impl From<std::io::Error> for PwlFileError {
    fn from(e: std::io::Error) -> Self {
        PwlFileError::IoError(e)
    }
}

impl From<crate::resource::ResourceLimitError> for PwlFileError {
    fn from(error: crate::resource::ResourceLimitError) -> Self {
        Self::ResourceLimit(error)
    }
}

//=============================================================================
// PWL Waveform Data
//=============================================================================

/// Loaded PWL waveform data with efficient interpolation
#[derive(Debug, Clone)]
pub struct PwlWaveform {
    /// Time points (sorted, monotonically increasing)
    times: Vec<Value>,
    /// Value points (corresponding to times)
    values: Vec<Value>,
    /// Number charged to the input budget, before any profile merges rows.
    input_rows: usize,
    /// Time scaling factor
    pub time_scale: Value,
    /// Value scaling factor
    pub value_scale: Value,
    /// Time offset
    pub time_offset: Value,
    /// Value offset
    pub value_offset: Value,
}

impl PwlWaveform {
    /// Create a new PWL waveform from time-value pairs
    pub fn new(points: Vec<(Value, Value)>) -> Result<Self, PwlFileError> {
        Self::from_points(points, PwlDataRule::Native)
    }

    fn from_points(
        mut points: Vec<(Value, Value)>,
        rule: PwlDataRule,
    ) -> Result<Self, PwlFileError> {
        let input_rows = points.len();
        rule.normalize_table(&mut points);
        if points.is_empty() {
            return Err(PwlFileError::EmptyData);
        }

        let mut times = Vec::with_capacity(points.len());
        let mut values = Vec::with_capacity(points.len());

        for (t, v) in points {
            if !t.is_finite() || !v.is_finite() {
                return Err(PwlFileError::NonFiniteData);
            }
            if !times.is_empty() && t <= *times.last().unwrap() {
                return Err(PwlFileError::NonMonotonic);
            }
            times.push(t);
            values.push(v);
        }

        Ok(Self {
            times,
            values,
            input_rows,
            time_scale: 1.0,
            value_scale: 1.0,
            time_offset: 0.0,
            value_offset: 0.0,
        })
    }

    /// Create with scaling/offset parameters
    pub fn with_scaling(
        mut self,
        time_scale: Value,
        value_scale: Value,
        time_offset: Value,
        value_offset: Value,
    ) -> Self {
        self.time_scale = time_scale;
        self.value_scale = value_scale;
        self.time_offset = time_offset;
        self.value_offset = value_offset;
        self
    }

    /// Get value at specified time with linear interpolation
    ///
    /// Uses binary search for O(log n) performance on large waveforms.
    pub fn value_at(&self, time: Value) -> Value {
        self.time_component::<false>(time, 0.0, None)
    }

    /// Get value at specified time, repeating from `repeat_from` after the
    /// final source-time knot when requested.
    pub fn value_at_repeating(&self, time: Value, repeat_from: Option<Value>) -> Value {
        self.published_at_repeating::<false>(time, repeat_from, 0.0)
    }

    /// Keep the source delay on the physical event clock until after
    /// reducing the time into the repeated part of the table.
    #[doc(hidden)]
    pub fn published_at_repeating<const DERIVATIVE: bool>(
        &self,
        time: Value,
        repeat_from: Option<Value>,
        source_delay: Value,
    ) -> Value {
        self.repeating_component::<DERIVATIVE>(time, repeat_from, source_delay, None)
    }

    /// Physical one-sided value at a repeat seam. Negative time scaling
    /// reverses which raw-clock side belongs to the outgoing physical interval.
    #[doc(hidden)]
    pub fn limit_at_repeating(
        &self,
        time: Value,
        repeat_from: Option<Value>,
        right: bool,
        source_delay: Value,
    ) -> Value {
        self.repeating_component::<false>(time, repeat_from, source_delay, Some(right))
    }

    #[doc(hidden)]
    pub fn physical_repeat_geometry(&self, repeat_from: Option<Value>) -> Option<(Value, Value)> {
        crate::numerics::pwl_repeat_geometry(
            self.times[0],
            self.times[self.times.len() - 1],
            repeat_from,
        )
        .map(|(start, period)| (self.project_time(start, 0.0), period * self.time_scale))
    }

    /// A raw table timestamp on the physical source clock.
    #[doc(hidden)]
    pub fn project_time(&self, raw: Value, source_delay: Value) -> Value {
        let at = crate::numerics::scaled_table_time(raw, self.time_scale, self.time_offset);
        if at.is_finite() || source_delay == 0.0 {
            return at + source_delay;
        }
        rspice_veriloga_runtime::arithmetic::sum_products_div(
            &[
                [raw, self.time_scale],
                [self.time_offset, 1.0],
                [source_delay, 1.0],
            ],
            1.0,
        )
    }

    // When the entire first repeat is in the past, locate the seam at
    // or just before zero once, then map *all* knots relative to that seam.
    // Adding a long advance to each knot independently and undoing it a
    // cycle at a time can move a peak by a large fraction of its width.
    fn playback_clock(
        &self,
        repeat_from: Option<Value>,
        source_delay: Value,
        time: Value,
    ) -> (impl Fn(Value) -> Value + Copy, Option<(Value, Value)>, bool) {
        let last = self.times[self.times.len() - 1];
        let repeat = crate::numerics::pwl_repeat_geometry(self.times[0], last, repeat_from)
            .map(|(start, period)| (start, period * self.time_scale));
        let absolute = move |raw: Value| self.project_time(raw, source_delay);
        let anchor = repeat.and_then(|(start, period)| {
            let end = absolute(last);
            let direction = period.signum();
            let period = period.abs();
            if !period.is_finite() || period == 0.0 || direction * end > -period {
                return None;
            }
            // Keep a represented whole-period offset on its seam while
            // multiplication can distinguish neighbouring fractions. At
            // large cycle counts even an interior knot can round to that
            // product. Reduce each authored term before combining them.
            let reduce = |value: Value| {
                if value.abs() < period {
                    return value;
                }
                let cycles = value / period;
                if cycles.abs() < 0.125 / Value::EPSILON && period * cycles.round() == value {
                    0.0
                } else {
                    value % period
                }
            };
            let phase =
                -reduce(self.time_offset) - reduce(start * self.time_scale) - reduce(source_delay);
            // Orient the seam search along playback. Reversing the raw
            // time scale must mirror both the offset and the chosen cycle.
            let prior = -(direction * phase).rem_euclid(period);
            (direction * time > prior - period).then_some(direction * prior)
        });
        let physical = move |raw: Value| match anchor {
            Some(end) => crate::numerics::scaled_table_time(raw - last, self.time_scale, end),
            None => absolute(raw),
        };
        (physical, repeat, anchor.is_some())
    }

    /// Physical clocks for the same repeated playback used for source values.
    #[doc(hidden)]
    pub fn event_clocks(
        &self,
        repeat_from: Option<Value>,
        source_delay: Value,
        retain_flat_knots: bool,
    ) -> (impl Iterator<Item = Value> + '_, Option<(Value, Value)>) {
        // Reversed playback can start in the future. Keep its
        // actual clocks when listing events, even when a lookup around zero
        // uses the far end of the repeated train.
        let at = if self.time_scale < 0.0 {
            self.project_time(self.times[0], source_delay)
        } else {
            0.0
        };
        let (physical, repeat, _) = self.playback_clock(repeat_from, source_delay, at);
        let times = crate::numerics::pwl_event_points(self.unscaled_points(), retain_flat_knots)
            .map(move |(time, _)| physical(time));
        (
            times,
            repeat.map(|(start, period)| (physical(start), period)),
        )
    }

    /// Regular slope on a physical event side, excluding any impulse at a
    /// repeat seam. Select by forward event clocks; inverse time scaling can
    /// move an exact knot to the wrong segment after rounding.
    #[doc(hidden)]
    pub fn derivative_limit_at_repeating(
        &self,
        time: Value,
        repeat_from: Option<Value>,
        right: bool,
        source_delay: Value,
    ) -> Value {
        if ![
            time,
            source_delay,
            self.time_scale,
            self.time_offset,
            self.value_scale,
        ]
        .into_iter()
        .all(Value::is_finite)
        {
            return Value::NAN;
        }
        if self.time_scale == 0.0 || self.value_scale == 0.0 {
            return 0.0;
        }
        let forward = self.time_scale > 0.0;
        let raw_right = right == forward;
        let (physical, repeat, _) = self.playback_clock(repeat_from, source_delay, time);
        let end_clock = physical(self.times[self.times.len() - 1]);
        let mut cycle = 0.0;
        if let Some((_, period)) = repeat.filter(|(_, p)| p.is_finite() && *p != 0.0) {
            let center =
                crate::numerics::source_cycle_position(time, end_clock, period).round() + 1.0;
            for delta in [-1.0, 0.0, 1.0] {
                let candidate = center + delta;
                let at = crate::numerics::scaled_table_time(candidate - 1.0, period, end_clock);
                if candidate.is_finite()
                    && candidate >= 1.0
                    && candidate > cycle
                    && (if forward { at < time } else { at > time } || (at == time && raw_right))
                {
                    cycle = candidate;
                }
            }
        }
        let active = if cycle > 0.0 { repeat } else { None };
        let first_index = active.map_or(0, |(start, _)| {
            self.times.partition_point(|&raw| raw < start)
        });
        let upper = first_index
            + self.times[first_index..].partition_point(|&raw| {
                let at = active.map_or_else(
                    || physical(raw),
                    |(start, period)| {
                        crate::numerics::pwl_event_clock(
                            physical(raw),
                            physical(start),
                            end_clock,
                            period,
                            cycle,
                        )
                    },
                );
                (if forward { at < time } else { at > time }) || (at == time && raw_right)
            });
        // A fractional repeat start lies inside its original segment. Its
        // slope is that segment's slope, without rounding an interpolated
        // virtual endpoint or allocating a transformed waveform.
        if upper == 0 || upper == self.times.len() {
            return 0.0;
        }
        self.scaled_segment_slope(upper)
    }

    fn segment_slope(&self, upper: usize) -> Value {
        let dv = self.values[upper] - self.values[upper - 1];
        if dv == 0.0 || self.value_scale == 0.0 {
            return 0.0;
        }
        let dt = self.times[upper] - self.times[upper - 1];
        let slope = dv / dt;
        let scaled = slope * self.value_scale;
        if slope.is_normal() && scaled.is_normal() {
            return scaled / self.time_scale;
        }
        // Raw differences and slopes may overflow or underflow before
        // time and value scaling bring the physical slope back in range.
        self.scaled_segment_slope(upper)
    }

    fn scaled_segment_slope(&self, upper: usize) -> Value {
        use rspice_veriloga_runtime::arithmetic::ScaledValue as S;
        S::sum_products_div(
            [
                [S::new(self.times[upper]), S::new(1.0)],
                [S::new(-self.times[upper - 1]), S::new(1.0)],
            ]
            .into_iter(),
            S::new(1.0),
        )
        .and_then(|width| {
            S::sum_products_div(
                [
                    [S::new(self.values[upper]), S::new(self.value_scale)],
                    [S::new(-self.values[upper - 1]), S::new(self.value_scale)],
                ]
                .into_iter(),
                width.multiply(S::new(self.time_scale)),
            )
        })
        .map_or(Value::NAN, |value| value.binary64())
    }

    /// Right-hand source slope in output units per second. A repeat boundary
    /// with a value jump has no finite slope at its published value.
    #[doc(hidden)]
    pub fn right_derivative_at_repeating(&self, time: Value, repeat_from: Option<Value>) -> Value {
        self.published_at_repeating::<true>(time, repeat_from, 0.0)
    }

    fn repeating_component<const DERIVATIVE: bool>(
        &self,
        time: Value,
        repeat_from: Option<Value>,
        source_delay: Value,
        right: Option<bool>,
    ) -> Value {
        if repeat_from.is_none() {
            return self.time_component::<DERIVATIVE>(time, source_delay, right);
        }
        let last = self.times[self.times.len() - 1];
        let (physical, repeat, folded) = self.playback_clock(repeat_from, source_delay, time);
        let end_clock = physical(last);
        if let Some((start, period)) = repeat
            && let Some((phase, cycle)) =
                crate::numerics::pwl_repeat_phase_and_cycle(time, end_clock, period).or_else(|| {
                    // The cycle preceding a folded seam is still part of
                    // the replay. Subtract from the seam itself rather than
                    // rounding a new clock one period back and adding it again.
                    folded.then(|| ((time - end_clock) * period.signum(), 0.0))
                })
        {
            // Evaluate directly in raw table time. Adding the offset back
            // before interpolating would round away the recovered phase.
            let t = if phase > 0.0 {
                start + phase / self.time_scale.abs()
            } else if phase < 0.0 {
                last + phase / self.time_scale.abs()
            } else if DERIVATIVE && self.time_scale > 0.0 {
                // At a seam the published sample is the final level. Several
                // initial knots can share the outgoing physical clock.
                if self.scale_value(self.values[self.values.len() - 1])
                    != self.limit_at_repeating(time, repeat_from, true, source_delay)
                {
                    return Value::NAN;
                }
                start
            } else if right == Some(self.time_scale > 0.0) {
                start
            } else {
                last
            };
            let entering = phase > 0.0 || (phase == 0.0 && t == start);
            let cycle = cycle + if entering { 1.0 } else { 0.0 };
            // Keep exact event levels on the represented seam. Away from
            // it, undo all authored shifts before interpolating the ramp.
            // A folded clock has already reduced its advance modulo period.
            let (t, terms) =
                if phase != 0.0 && !folded && !DERIVATIVE && cycle < 1.0 / Value::EPSILON {
                    let local = crate::numerics::pwl_cycle_time(
                        time,
                        source_delay,
                        self.time_offset,
                        period,
                        cycle,
                        self.time_scale,
                    );
                    if local < start {
                        (
                            start,
                            [(start, self.time_scale), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)],
                        )
                    } else {
                        (
                            local,
                            [
                                (time, 1.0),
                                (-source_delay, 1.0),
                                (-self.time_offset, 1.0),
                                (-period, cycle),
                            ],
                        )
                    }
                } else {
                    let anchor = if entering { start } else { last };
                    (
                        t,
                        [
                            (anchor, self.time_scale),
                            (phase, self.time_scale.signum()),
                            (0.0, 0.0),
                            (0.0, 0.0),
                        ],
                    )
                };
            return self.raw_component::<DERIVATIVE>(
                t,
                (phase != 0.0 || DERIVATIVE || right.is_some()).then_some((time, &terms)),
                right,
                |raw| {
                    if raw == start {
                        crate::numerics::scaled_table_time(cycle - 1.0, period, end_clock)
                    } else {
                        crate::numerics::scaled_table_time(cycle, period, physical(raw))
                    }
                },
            );
        }
        self.time_component::<DERIVATIVE>(time, source_delay, right)
    }

    fn time_component<const DERIVATIVE: bool>(
        &self,
        time: Value,
        source_delay: Value,
        right: Option<bool>,
    ) -> Value {
        if self.time_scale == 1.0 && self.time_offset == 0.0 && source_delay == 0.0 {
            return self.raw_component::<DERIVATIVE>(time, None, None, |raw| raw);
        }
        let delta = (time - source_delay) - self.time_offset;
        let t = if !time.is_finite() || !source_delay.is_finite() {
            time - source_delay
        } else if !self.time_scale.is_finite() || self.time_scale == 0.0 {
            Value::NEG_INFINITY
        } else if delta.is_finite() {
            delta / self.time_scale
        } else {
            rspice_veriloga_runtime::arithmetic::sum_products_div(
                &[[time, 1.0], [-source_delay, 1.0], [-self.time_offset, 1.0]],
                self.time_scale,
            )
        };
        let terms = [
            (time, 1.0),
            (-source_delay, 1.0),
            (-self.time_offset, 1.0),
            (0.0, 0.0),
        ];
        self.raw_component::<DERIVATIVE>(t, Some((time, &terms)), right, |raw| {
            self.project_time(raw, source_delay)
        })
    }

    fn scale_value(&self, value: Value) -> Value {
        if self.value_offset == 0.0 {
            value * self.value_scale
        } else {
            value.mul_add(self.value_scale, self.value_offset)
        }
    }

    #[inline]
    fn raw_component<const DERIVATIVE: bool>(
        &self,
        t: Value,
        query: Option<(Value, &[(Value, Value); 4])>,
        right: Option<bool>,
        project: impl Fn(Value) -> Value,
    ) -> Value {
        let scaled_start = || self.scale_value(self.values[0]);
        let scaled_end = || self.scale_value(self.values[self.values.len() - 1]);
        if !t.is_finite() {
            return if DERIVATIVE {
                0.0
            } else if t.is_sign_positive() {
                scaled_end()
            } else {
                scaled_start()
            };
        }

        let i = if t <= self.times[0] {
            0
        } else if t > self.times[self.times.len() - 1] {
            self.times.len()
        } else {
            self.times.partition_point(|&raw| raw < t)
        };
        // Compare numerically so signed zeros share a clock. Inverting a
        // transformed knot can land on either side of it. Authenticate the
        // neighbouring candidates by exact forward projection.
        let mut position = if let Some((time, _)) = query {
            let before = |clock: Value| {
                if self.time_scale > 0.0 {
                    clock < time
                } else {
                    clock > time
                }
            };
            let at = self.times.get(i).map(|&raw| project(raw));
            let prior = i.checked_sub(1).map(|index| project(self.times[index]));
            if at == Some(time) {
                Ok(i)
            } else if prior == Some(time) {
                Ok(i - 1)
            } else if at.is_some_and(before) || prior.is_some_and(|clock| !before(clock)) {
                // The inverse arithmetic can round past either neighbour.
                // Recover the bracket from the scheduled clocks themselves.
                let upper = self.times.partition_point(|&raw| before(project(raw)));
                if self
                    .times
                    .get(upper)
                    .is_some_and(|&raw| project(raw) == time)
                {
                    Ok(upper)
                } else {
                    Err(upper)
                }
            } else {
                Err(i)
            }
        } else if self.times.get(i) == Some(&t) {
            Ok(i)
        } else {
            Err(i)
        };
        // Distinct table times can project onto one event. Select the
        // outside edge of the entire run, including reversed playback.
        if let Ok(index) = position
            && let Some((time, _)) = query
            && ((index > 0 && project(self.times[index - 1]) == time)
                || self
                    .times
                    .get(index + 1)
                    .is_some_and(|&raw| project(raw) == time))
        {
            let forward = self.time_scale > 0.0;
            let initial = if forward { 0 } else { self.times.len() - 1 };
            if !DERIVATIVE && right.is_none() && project(self.times[initial]) == time {
                return self.scale_value(self.values[initial]);
            }
            position = Ok(if right.unwrap_or(true) == forward {
                index + self.times[index + 1..].partition_point(|&raw| project(raw) == time)
            } else {
                self.times[..index].partition_point(|&raw| project(raw) != time)
            });
        }
        if DERIVATIVE {
            let upper = match position {
                Ok(index) if self.time_scale > 0.0 => index + 1,
                Ok(index) | Err(index) => index,
            };
            if upper == 0 || upper >= self.times.len() {
                return 0.0;
            }
            return self.segment_slope(upper);
        }
        let value = match position {
            Ok(idx) => self.values[idx],
            Err(0) => self.values[0],
            Err(idx) if idx == self.times.len() => self.values[idx - 1],
            Err(idx) => {
                // Interpolate between idx-1 and idx
                let t0 = self.times[idx - 1];
                let t1 = self.times[idx];
                let v0 = self.values[idx - 1];
                let v1 = self.values[idx];

                if let Some((_, terms)) = query
                    && crate::numerics::near_segment_knot(t0, t1, t)
                {
                    crate::numerics::interpolate_projected_segment(
                        (t0, v0),
                        (t1, v1),
                        self.time_scale,
                        *terms,
                    )
                } else {
                    crate::numerics::interpolate_segment((t0, v0), (t1, v1), t)
                }
            }
        };
        self.scale_value(value)
    }

    /// Get number of data points
    pub fn len(&self) -> usize {
        self.times.len()
    }

    /// A cached table must satisfy the same input limit as a fresh read.
    #[doc(hidden)]
    pub fn input_rows(&self) -> usize {
        self.input_rows
    }

    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.times
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
    }

    /// Last source-time knot before scaling and offset.
    pub fn last_source_time(&self) -> Value {
        self.times.last().copied().unwrap_or(0.0)
    }

    /// Smallest physical knot interval without subtracting rounded offsets.
    /// Preserve an underflowed scaled interval as zero so the caller cannot
    /// silently certify a waveform whose features are unrepresentable.
    #[doc(hidden)]
    pub fn minimum_segment_duration(&self) -> Option<Value> {
        if self.value_scale == 0.0 {
            return None;
        }
        crate::numerics::minimum_pwl_interval(self.unscaled_points())
            .map(|interval| interval * self.time_scale.abs())
    }

    /// Compare a virtual repeat endpoint before projecting the raw time.
    /// Interpolate before scaling the value, as playback does.
    #[doc(hidden)]
    pub fn repeat_values_match(&self, start: Value) -> bool {
        self.raw_component::<false>(start.max(self.times[0]), None, None, |raw| raw)
            == self.scale_value(self.values[self.values.len() - 1])
    }

    /// A regular prescribed winding current needs finite physical slopes.
    /// Small but nonzero time intervals are valid; machine epsilon is a
    /// relative precision, not a duration below which a ramp becomes a hold.
    #[doc(hidden)]
    pub fn has_finite_segment_slopes(&self) -> bool {
        self.has_finite_segment_slopes_from(None)
    }

    /// Check the played suffix, including the segment arriving at the
    /// repeat mark. The mark is in authored time, before scaling.
    #[doc(hidden)]
    pub fn has_finite_segment_slopes_from(&self, repeat_from: Option<Value>) -> bool {
        let first = repeat_from
            .filter(|&start| start < self.times[self.times.len() - 1])
            .map_or(1, |start| self.times.partition_point(|&t| t < start).max(1));
        (first..self.times.len()).all(|upper| self.segment_slope(upper).is_finite())
    }

    /// Check if waveform is empty
    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// Get the time range (start, end)
    pub fn time_range(&self) -> (Value, Value) {
        let start = self.project_time(self.times[0], 0.0);
        let end = self.project_time(*self.times.last().unwrap(), 0.0);
        (start, end)
    }

    /// Iterate over scaled knot times used by the waveform interpolation.
    ///
    /// Each returned time already includes `time_scale` and `time_offset`.
    pub fn scaled_knot_times(&self) -> impl Iterator<Item = Value> + '_ {
        self.times
            .iter()
            .copied()
            .map(|t| self.project_time(t, 0.0))
    }

    /// Authored knots before scaling. Repeated event detection must
    /// preserve a nonzero slope even when an offset rounds both levels alike.
    #[doc(hidden)]
    pub fn unscaled_points(&self) -> impl DoubleEndedIterator<Item = (Value, Value)> + Clone + '_ {
        self.times.iter().copied().zip(self.values.iter().copied())
    }

    /// Authored times and played levels. Structural checks subtract raw
    /// timestamps before scaling their differences, as playback does.
    #[doc(hidden)]
    pub fn raw_time_points(&self) -> impl Iterator<Item = (Value, Value)> + '_ {
        self.unscaled_points()
            .map(|(time, value)| (time, self.scale_value(value)))
    }

    /// Scaled authored points before the time offset.
    #[doc(hidden)]
    pub fn unshifted_points(&self) -> impl Iterator<Item = (Value, Value)> + '_ {
        self.raw_time_points()
            .map(|(time, value)| (time * self.time_scale, value))
    }

    #[doc(hidden)]
    pub fn scaled_event_knot_times(
        &self,
        retain_flat_knots: bool,
    ) -> impl Iterator<Item = Value> + '_ {
        crate::numerics::pwl_event_points(self.unscaled_points(), retain_flat_knots)
            .map(|(time, _)| self.project_time(time, 0.0))
    }
}

//=============================================================================
// File Loading
//=============================================================================

/// Load a CSV/whitespace PWL waveform under an explicit resource policy.
///
/// Expected format: two columns (time, value) separated by comma, semicolon,
/// tab, or whitespace. Lines starting with '#' or containing non-numeric
/// data are skipped (header lines).
pub fn load_csv_with_limits<P: AsRef<Path>>(
    path: P,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<Vec<(Value, Value)>, PwlFileError> {
    let points = load_csv_rows(path.as_ref(), resource_limits)?;
    if points.windows(2).any(|pair| pair[1].0 <= pair[0].0) {
        return Err(PwlFileError::NonMonotonic);
    }
    Ok(points)
}

fn load_csv_rows(
    path: &Path,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<Vec<(Value, Value)>, PwlFileError> {
    let file = File::open(path)?;
    let metadata_bytes = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataBytes,
        metadata_bytes,
        resource_limits.max_external_data_bytes,
    )?;
    let read_limit = u64::try_from(resource_limits.max_external_data_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    read_csv_points(BufReader::new(file.take(read_limit)), resource_limits)
}

/// Read the rows as authored. The card's profile decides which of them
/// are ordered, merged, or rejected after the input limits have been checked.
fn read_csv_points(
    mut reader: impl BufRead,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<Vec<(Value, Value)>, PwlFileError> {
    let mut points = Vec::new();
    let mut line = String::new();
    let mut consumed_bytes = 0usize;
    let mut line_num = 0usize;

    loop {
        line.clear();
        let read_bytes = reader.read_line(&mut line)?;
        if read_bytes == 0 {
            break;
        }
        line_num += 1;
        consumed_bytes = consumed_bytes.saturating_add(read_bytes);
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataBytes,
            consumed_bytes,
            resource_limits.max_external_data_bytes,
        )?;
        let trimmed = line.trim();

        // Skip empty lines and comments
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }

        // Try to parse as two numeric values
        let mut parts = trimmed
            .split([',', ';', '\t', ' '])
            .filter(|part| !part.is_empty());
        let first = parts.next();
        let second = parts.next();
        let column_count = usize::from(first.is_some()) + usize::from(second.is_some());

        let (Some(first), Some(second)) = (first, second) else {
            if points.is_empty() {
                continue;
            }
            return Err(PwlFileError::ParseError(format!(
                "Invalid data at line {}: expected 2 columns, got {}: '{}'",
                line_num, column_count, trimmed
            )));
        };

        match (table_number(first), table_number(second)) {
            (Some(time), Some(value)) => {
                if !time.is_finite() || !value.is_finite() {
                    return Err(PwlFileError::NonFiniteData);
                }
                let requested_values = points.len().saturating_add(1).saturating_mul(2);
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ExternalDataValues,
                    requested_values,
                    resource_limits.max_external_data_values,
                )?;
                points.try_reserve(1).map_err(|error| {
                    PwlFileError::ParseError(format!(
                        "unable to reserve PWL row {line_num}: {error}"
                    ))
                })?;
                points.push((time, value));
            }
            _ => {
                // Skip non-numeric lines (headers)
                if points.is_empty() {
                    continue;
                }
                return Err(PwlFileError::ParseError(format!(
                    "Invalid data at line {}: '{}'",
                    line_num, trimmed
                )));
            }
        }
    }

    if points.is_empty() {
        return Err(PwlFileError::EmptyData);
    }

    Ok(points)
}

/// A number of a table spelled as a deck spells one: an engineering suffix
/// and unit letters are read as in the deck (`1m`, `1ms`, `2V`, `3MEG`), as
/// LTspice and QSPICE read their PWL files.
fn table_number(text: &str) -> Option<Value> {
    rspice_core_netlist::netlist::lexer::parse_spice_value_complete(text).ok()
}

/// Load a PCM WAV waveform under an explicit resource policy: its `channel`,
/// counted from 0, one point a sample, at the times the sample rate gives.
///
/// Values are read in full-scale units as LTspice's `wavefile=` source reads
/// them ([`crate::io::wav`]), and every bit depth from 1 to 32 is read.
pub fn load_wav_with_limits<P: AsRef<Path>>(
    path: P,
    channel: u16,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<Vec<(Value, Value)>, PwlFileError> {
    read_wav_points(&mut File::open(path.as_ref())?, channel, resource_limits)
}

/// The points of `channel` of a PCM WAV recording read from `reader`, as
/// [`load_wav_with_limits`] reads a file's.
fn read_wav_points(
    reader: &mut (impl Read + Seek),
    channel: u16,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<Vec<(Value, Value)>, PwlFileError> {
    let wav = crate::io::wav::read_wav(reader, resource_limits).map_err(|error| match error {
        crate::io::wav::WavError::Io(error) => PwlFileError::IoError(error),
        crate::io::wav::WavError::ResourceLimit(error) => PwlFileError::ResourceLimit(error),
        crate::io::wav::WavError::Format(message) => PwlFileError::WavError(message),
    })?;
    let channels = wav.format().channels();
    if channel >= channels {
        return Err(PwlFileError::WavError(match channels {
            1 => format!("the file holds one channel, channel 0, and has no channel {channel}"),
            2 => format!("the file holds 2 channels, 0 and 1, and has no channel {channel}"),
            _ => format!(
                "the file holds {channels} channels, numbered 0 to {}, and has no channel {channel}",
                channels - 1
            ),
        }));
    }
    let frames = wav.frames();
    if frames == 0 {
        return Err(PwlFileError::EmptyData);
    }

    // Every sample is kept, as LTspice plays a whole wavefile: dropping
    // samples to fit a count would alias the recording. The file's size is
    // bounded by the external-data policy; the table by the allocator.
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataValues,
        frames.saturating_mul(2),
        resource_limits.max_external_data_values,
    )?;
    let mut points = Vec::new();
    points.try_reserve_exact(frames).map_err(|error| {
        PwlFileError::WavError(format!(
            "unable to reserve {frames} WAV points ({} bytes): {error}",
            frames.saturating_mul(std::mem::size_of::<(f64, f64)>())
        ))
    })?;
    let sample_period = 1.0 / f64::from(wav.format().sample_rate());
    for frame in 0..frames {
        points.push((frame as f64 * sample_period, wav.sample(frame, channel)));
    }
    Ok(points)
}

/// Load PWL waveform from file (auto-detect format by extension)
pub fn load_pwl_file<P: AsRef<Path>>(path: P) -> Result<PwlWaveform, PwlFileError> {
    load_pwl_file_with_limits(path, None, crate::resource::ResourceLimits::default())
}

/// Load a PWL file under an explicit resource policy: a WAV file's
/// `wav_channel` when one is named, and otherwise what the extension says the
/// file holds, a `.wav` file's first channel or a table. A table kept in
/// memory under `path` ([`register_table`]) is read in place of the file.
pub fn load_pwl_file_with_limits<P: AsRef<Path>>(
    path: P,
    wav_channel: Option<u16>,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<PwlWaveform, PwlFileError> {
    load_pwl_file_with_rule(path, wav_channel, PwlDataRule::Native, resource_limits)
}

/// Read a PWL source under the card's table policy, including registered
/// tables. Audio frames retain their original sample clock in all profiles.
#[doc(hidden)]
pub fn load_pwl_file_with_rule(
    path: impl AsRef<Path>,
    wav_channel: Option<u16>,
    rule: PwlDataRule,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<PwlWaveform, PwlFileError> {
    let path = path.as_ref();
    if let Some(table) = path.to_str().and_then(registered_table) {
        return load_pwl_bytes_with_rule(path, table.bytes(), wav_channel, rule, resource_limits);
    }
    if wav_channel.is_some() || reads_as_wav(path) {
        return PwlWaveform::new(load_wav_with_limits(
            path,
            wav_channel.unwrap_or(0),
            resource_limits,
        )?);
    }
    PwlWaveform::from_points(load_csv_rows(path, resource_limits)?, rule)
}

/// Load the table `bytes` hold, read as a file at `path` holding them is read
/// ([`load_pwl_file_with_limits`]): its extension decides between a recording
/// and a table when no `wav_channel` is named.
pub fn load_pwl_bytes_with_limits(
    path: impl AsRef<Path>,
    bytes: &[u8],
    wav_channel: Option<u16>,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<PwlWaveform, PwlFileError> {
    load_pwl_bytes_with_rule(
        path.as_ref(),
        bytes,
        wav_channel,
        PwlDataRule::Native,
        resource_limits,
    )
}

fn load_pwl_bytes_with_rule(
    path: &Path,
    bytes: &[u8],
    wav_channel: Option<u16>,
    rule: PwlDataRule,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<PwlWaveform, PwlFileError> {
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ExternalDataBytes,
        bytes.len(),
        resource_limits.max_external_data_bytes,
    )?;
    if wav_channel.is_some() || reads_as_wav(path) {
        return PwlWaveform::new(read_wav_points(
            &mut std::io::Cursor::new(bytes),
            wav_channel.unwrap_or(0),
            resource_limits,
        )?);
    }
    PwlWaveform::from_points(read_csv_points(bytes, resource_limits)?, rule)
}

/// Whether a file at `path` with no channel named is read as a recording: a
/// `.wav` extension, in any case.
fn reads_as_wav(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
}

//=============================================================================
// Tables kept in memory
//=============================================================================

/// A table kept in memory under the path a line names.
#[derive(Debug, Clone)]
pub struct RegisteredTable {
    bytes: Arc<[u8]>,
    generation: u64,
}

impl RegisteredTable {
    /// The table's bytes, as a file holding the table would hold them.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Which keeping of its path this is: other bytes kept under the same
    /// path have another generation, and the same bytes kept again the same
    /// one, so a reader that remembers what it read by path and generation
    /// reads a table again exactly when it has changed.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Debug, Default)]
struct RegisteredTables {
    generations: u64,
    tables: HashMap<String, RegisteredTable>,
}

fn registered_tables() -> MutexGuard<'static, RegisteredTables> {
    static TABLES: OnceLock<Mutex<RegisteredTables>> = OnceLock::new();
    TABLES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `bytes` as the table a line naming `path` reads, in place of any
/// file at that path, until [`unregister_table`] releases it. Keeping other
/// bytes under a path replaces the table kept there.
pub fn register_table(path: impl Into<String>, bytes: Arc<[u8]>) {
    let path = path.into();
    let mut tables = registered_tables();
    if tables
        .tables
        .get(&path)
        .is_some_and(|kept| Arc::ptr_eq(&kept.bytes, &bytes) || kept.bytes == bytes)
    {
        return;
    }
    tables.generations = tables.generations.wrapping_add(1);
    let generation = tables.generations;
    tables
        .tables
        .insert(path, RegisteredTable { bytes, generation });
}

/// Release the table kept under `path`: a line naming it reads the file
/// there again.
pub fn unregister_table(path: &str) {
    registered_tables().tables.remove(path);
}

/// The table kept in memory under `path`, when one is.
#[must_use]
pub fn registered_table(path: &str) -> Option<RegisteredTable> {
    registered_tables().tables.get(path).cloned()
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pwl_signed_zero_knot_has_the_same_value_and_slope_on_either_representation() {
        for zero in [0.0, -0.0] {
            let raw = PwlWaveform::new(vec![(-1., -1.), (zero, 2.), (1., 3.)]).unwrap();
            for scale in [1.0, -1.0] {
                let wave = raw.clone().with_scaling(scale, 1., 0., 0.);
                for time in [0., -0.] {
                    let (left, right) = if scale > 0. { (3., 1.) } else { (-1., -3.) };
                    assert_eq!(wave.value_at(time), 2.);
                    assert_eq!(
                        wave.derivative_limit_at_repeating(time, None, false, 0.),
                        left
                    );
                    assert_eq!(
                        wave.derivative_limit_at_repeating(time, None, true, 0.),
                        right
                    );
                    assert_eq!(
                        wave.right_derivative_at_repeating(time, None),
                        right,
                        "zero={zero:?} time={time:?} scale={scale}"
                    );
                }
            }
        }
    }

    #[test]
    fn pwl_clocks_preserve_projected_knots_and_outgoing_slopes() {
        for scale in [1.0, -1.0, 0.3, -0.3] {
            let wave = PwlWaveform::new(vec![(0.0, 0.0), (0.1, 1.0), (1.0, 0.0)])
                .unwrap()
                .with_scaling(scale, 1.0, 1e12, 0.0);
            let peak = wave.scaled_knot_times().nth(1).unwrap();
            assert_eq!(wave.value_at(peak), 1.0);
            for delay in [0.0, 0.25] {
                let (mut events, repeat) = wave.event_clocks(Some(0.0), delay, true);
                let peak = events.nth(1).unwrap();
                let (_, period) = repeat.unwrap();
                for cycle in [0.0, 1.0, 17.0] {
                    let time = peak + period * cycle;
                    let sample = |t| wave.published_at_repeating::<false>(t, Some(0.0), delay);
                    assert_eq!(sample(time), 1.0);
                    assert!(sample(time.next_down()) < 1.0);
                    assert!(sample(time.next_up()) < 1.0);
                    let slope = wave.published_at_repeating::<true>(time, Some(0.0), delay);
                    let right = wave.derivative_limit_at_repeating(time, Some(0.0), true, delay);
                    assert!((slope - right).abs() <= 1e-14);
                }
            }
        }
    }

    #[test]
    fn pwl_scaled_clock_only_fuses_out_of_range_products() {
        let wave = PwlWaveform::new(vec![(0.0, 0.0), (1.0, 1.0), (2.0, 2.0)])
            .unwrap()
            .with_scaling(1e308, 1.0, -1e308, 0.0);
        assert_eq!(wave.time_range(), (-1e308, 1e308));
        assert_eq!(
            wave.scaled_event_knot_times(true).collect::<Vec<_>>(),
            [-1e308, 0.0, 1e308]
        );
        assert_eq!(wave.value_at(1e308), 2.0);
        assert!((wave.value_at(9e307) - 1.9).abs() <= Value::EPSILON);
        let rounded = PwlWaveform::new(vec![(0.1, 1.0)])
            .unwrap()
            .with_scaling(10.0, 1.0, -1.0, 0.0);
        assert_eq!(rounded.time_range(), (0.0, 0.0));
    }

    #[test]
    fn pwl_amplitudes_keep_offsets_that_cancel_the_scaled_value() {
        let x = 1.0_f64.next_up();
        let eps = Value::EPSILON;
        for (raw, scale, offset, expected) in [
            (x, x, -(1.0 + 2.0 * eps), eps * eps),
            (1e308, 2.0, -1e308, 1e308),
        ] {
            let wave = PwlWaveform::new(vec![(0.0, raw), (1.0, raw)])
                .unwrap()
                .with_scaling(1.0, scale, 0.0, offset);
            for time in [-1.0, 0.0, 0.5, 1.0, 2.0] {
                assert_eq!(wave.value_at(time), expected);
            }
            assert!(wave.unshifted_points().all(|(_, v)| v == expected));
        }
    }

    #[test]
    fn coincident_file_clocks_keep_the_outer_values_and_slopes() {
        let delay = 2_f64.powi(52);
        let points = [0., 0.25, 0.75, 1., 1.25, 1.75, 2.];
        let wave = PwlWaveform::new(
            points
                .into_iter()
                .zip(0..)
                .map(|(t, v)| (t, Value::from(v)))
                .collect(),
        )
        .unwrap();
        for scale in [1., -1.] {
            let w = wave.clone().with_scaling(scale, 1., scale * delay, 0.);
            let knot = scale * (delay + 1.);
            let seam = scale * (delay + 2.);
            let sides = |time, repeat| {
                [false, true].map(|right| w.limit_at_repeating(time, repeat, right, 0.))
            };
            let expected = if scale > 0. { [2., 4.] } else { [4., 2.] };
            assert_eq!(sides(knot, None), expected);
            assert_eq!(w.value_at(knot), expected[1]);
            assert_eq!(w.right_derivative_at_repeating(knot, None), 2. * scale);
            assert_eq!(w.value_at_repeating(seam, Some(0.)), 6.);
            assert_eq!(
                sides(seam, Some(0.)),
                if scale > 0. { [5., 1.] } else { [1., 5.] }
            );
        }
        assert_eq!(wave.published_at_repeating::<false>(delay, None, delay), 0.);
    }

    #[test]
    fn projected_pwl_slopes_recover_when_the_inverse_crosses_a_knot() {
        let wave = PwlWaveform::new(vec![(0.0, 0.0), (0.1, 1.0), (0.2, 0.0)]).unwrap();
        for (scale, offset) in [(1.5, -0.1), (-1.5, 0.1)] {
            let w = wave.clone().with_scaling(scale, 1.0, offset, 0.0);
            let peak = w.project_time(0.1, 0.0);
            assert!(w.right_derivative_at_repeating(peak.next_down(), None) > 0.0);
            assert!(w.right_derivative_at_repeating(peak, None) < 0.0);
            assert!(w.right_derivative_at_repeating(peak.next_up(), None) < 0.0);
        }
    }

    #[test]
    fn projected_pwl_ramps_keep_the_last_sample_before_a_knot() {
        let wave = PwlWaveform::new(vec![(0.0, 1e30), (1.0, 1.0)]).unwrap();
        for (scale, offset, delay, repeat) in [
            (1.0, 0.0, -0.5, None),
            (1.0, -0.5, 0.0, None),
            (-1.0, 0.5, 0.0, None),
            (1.0, 0.0, -1.5, Some(0.0)),
        ] {
            let w = wave.clone().with_scaling(scale, 1.0, offset, 0.0);
            let end: Value = 0.5 * scale;
            let mut t = end;
            for _ in 0..5 {
                t = if scale > 0.0 {
                    t.next_down()
                } else {
                    t.next_up()
                };
                let expected = (end - t).abs() * 1e30 + 1.0;
                let value = w.published_at_repeating::<false>(t, repeat, delay);
                let slope = w.published_at_repeating::<true>(t, repeat, delay);
                assert!((value / expected - 1.0).abs() < 1e-15);
                assert_eq!(slope, -1e30 / scale);
            }
        }
    }

    #[test]
    fn pwl_file_segment_values_and_slopes_survive_extreme_scaling() {
        let identity = PwlWaveform::new(vec![(-1e308, -1e308), (1e308, 1e308)]).unwrap();
        assert_eq!(identity.value_at(1.0), 1.0);
        assert_eq!(identity.right_derivative_at_repeating(1.0, None), 1.0);
        assert!(identity.has_finite_segment_slopes());

        for (dt, dv) in [(1e-308, 1e308), (1e308, 1e-308)] {
            let ramp = PwlWaveform::new(vec![(0.0, 0.0), (dt, dv)])
                .unwrap()
                .with_scaling(dv, dt, 0.0, 0.0);
            assert!(ramp.has_finite_segment_slopes());
            assert_eq!(ramp.right_derivative_at_repeating(0.5, None), 1.0);
            assert_eq!(
                ramp.derivative_limit_at_repeating(0.5, None, true, 0.0),
                1.0
            );
        }
        let vertical = PwlWaveform::new(vec![(0.0, -1e308), (1.0, 1e308)]).unwrap();
        assert!(!vertical.has_finite_segment_slopes());
    }

    #[test]
    fn pwl_time_scaling_preserves_ramps_and_outgoing_slopes() {
        for scale in [1e-30, 1e-18, 1e-12, 1.0, 1e12, 1e30] {
            let raw = PwlWaveform::new(vec![(0.0, 0.0), (scale, 1.0), (2.0 * scale, 0.0)]).unwrap();
            let scaled = PwlWaveform::new(vec![(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)])
                .unwrap()
                .with_scaling(scale, 1.0, 0.0, 0.0);
            for waveform in [&raw, &scaled] {
                assert!(waveform.has_finite_segment_slopes(), "scale={scale:e}");
                assert_eq!(waveform.minimum_segment_duration(), Some(scale));
                for phase in [0.25_f64, 0.75, 1.25, 1.75, 4.25, 4.75, 5.25, 5.75] {
                    let local = phase.rem_euclid(2.0);
                    let expected = if local < 1.0 { local } else { 2.0 - local };
                    let slope = if local < 1.0 { 1.0 } else { -1.0 };
                    let time = phase * scale;
                    assert!(
                        (waveform.value_at_repeating(time, Some(0.0)) - expected).abs() < 1e-14,
                        "scale={scale:e}, phase={phase}"
                    );
                    assert!(
                        (waveform.right_derivative_at_repeating(time, Some(0.0)) * scale - slope)
                            .abs()
                            < 1e-14,
                        "slope at scale={scale:e}, phase={phase}"
                    );
                }
            }
            let reversed = PwlWaveform::new(vec![(0.0, 0.0), (1.0, 1.0)])
                .unwrap()
                .with_scaling(-scale, 1.0, 0.0, 0.0);
            assert!((reversed.value_at(-0.5 * scale) - 0.5).abs() < 1e-14);
            assert_eq!(reversed.minimum_segment_duration(), Some(scale));
            assert!(
                (reversed.right_derivative_at_repeating(-0.5 * scale, None) * scale + 1.0).abs()
                    < 1e-14
            );
        }
    }

    #[test]
    fn a_large_whole_period_offset_preserves_the_ramp_and_both_sides_of_zero() {
        for scale in [2.0_f64.powi(-39), -2.0_f64.powi(-39)] {
            let waveform = |offset| {
                PwlWaveform::new(vec![(0.0, 0.0), (2.0, 1.0)])
                    .unwrap()
                    .with_scaling(scale, 1.0, offset, 0.0)
            };
            let original = waveform(0.0);
            let advanced = waveform(-3600.0 * scale.signum());
            for i in 0..=130 {
                let time = f64::from(i) * scale / 16.0;
                assert_eq!(
                    advanced.value_at_repeating(time, Some(0.0)),
                    original.value_at_repeating(time + 2.0 * scale, Some(0.0)),
                );
            }
            for seam in [0.0_f64, 8.0 * scale] {
                for right in [false, true] {
                    let limit = if right == (scale > 0.0) { 0.0 } else { 1.0 };
                    assert_eq!(
                        advanced.limit_at_repeating(seam, Some(0.0), right, 0.0),
                        limit
                    );
                    let time = if right {
                        seam.next_up()
                    } else {
                        seam.next_down()
                    };
                    assert!((advanced.value_at_repeating(time, Some(0.0)) - limit).abs() < 1e-14);
                }
            }
        }
    }

    #[test]
    fn advancing_by_an_extra_fraction_of_a_period_keeps_the_residual_phase() {
        let unit = 2.0_f64.powi(-34);
        let shifted = PwlWaveform::new(vec![(0., 0.), (1., 1.), (2., 0.)])
            .unwrap()
            .with_scaling(5. * unit, 1., (-1_310_720.0_f64).next_down(), 0.);
        // One ULP of the offset advances playback by 4/5 of a ramp.
        for (delay, peak) in [(0., unit), (unit, 2. * unit)] {
            let (mut clocks, repeat) = shifted.event_clocks(Some(0.), delay, true);
            let (_, period) = repeat.unwrap();
            assert_eq!(clocks.nth(1).unwrap() + period, peak);
            assert_eq!(
                shifted.published_at_repeating::<false>(peak, Some(0.), delay),
                1.
            );
        }
    }

    #[test]
    fn reversed_pwl_playback_mirrors_advanced_clocks_and_limits() {
        let table = PwlWaveform::new(vec![(0.0, 2.0), (0.5, 3.0), (1.0, 10.0)]).unwrap();
        for (scale, offset, delay) in [(1.0, -1000.0, 0.03), (1e-12, -3600.0, 0.0)] {
            let forward = table.clone().with_scaling(scale, 1.0, offset, 0.0);
            let reverse = table.clone().with_scaling(-scale, 1.0, -offset, 0.0);
            let repeat = Some(0.0);
            let (a, _) = forward.event_clocks(repeat, delay, true);
            let (mut b, _) = reverse.event_clocks(repeat, -delay, true);
            assert_eq!(b.next(), Some(-offset - delay));
            let prior = a.last().unwrap();
            let seam = prior + 10.0 * scale;
            for t in [
                prior.next_down(),
                prior,
                prior.next_up(),
                seam.next_down(),
                seam,
                seam.next_up(),
            ] {
                assert_eq!(
                    forward.published_at_repeating::<false>(t, repeat, delay),
                    reverse.published_at_repeating::<false>(-t, repeat, -delay)
                );
                for right in [false, true] {
                    assert_eq!(
                        forward.limit_at_repeating(t, repeat, right, delay),
                        reverse.limit_at_repeating(-t, repeat, !right, -delay)
                    );
                    assert_eq!(
                        forward.derivative_limit_at_repeating(t, repeat, right, delay),
                        -reverse.derivative_limit_at_repeating(-t, repeat, !right, -delay)
                    );
                }
            }
        }
    }

    #[test]
    fn pwl_repeat_boundary_does_not_hold_the_previous_endpoint_after_the_seam() {
        for scale in [1e-30, 1e-18, 1e-12, 1.0, 1e12, 1e30] {
            let waveform = PwlWaveform::new(vec![(0.0, 1.0), (scale, 2.0)]).unwrap();
            let seam = 2.0 * scale;
            assert_eq!(waveform.value_at_repeating(seam, Some(0.0)), 2.0);
            assert!(
                waveform
                    .right_derivative_at_repeating(seam, Some(0.0))
                    .is_nan()
            );
            let after = waveform.value_at_repeating(seam.next_up(), Some(0.0));
            assert!(
                (after - 1.0).abs() < 1e-14,
                "scale={scale:e}, after={after}"
            );
            assert!(
                (waveform.right_derivative_at_repeating(seam.next_up(), Some(0.0)) * scale - 1.0)
                    .abs()
                    < 1e-14
            );
        }
    }

    #[test]
    fn outgoing_pwl_slopes_preserve_scaling_orientation_and_repeat_seams() {
        for scale in [-2.0, 2.0] {
            let waveform = PwlWaveform::new(vec![(0.0, 1.0), (1.0, 3.0), (2.0, 1.0)])
                .unwrap()
                .with_scaling(scale, -3.0, 10.0, 7.0);
            for (raw_time, derivative) in [
                (0.0, if scale > 0.0 { -3.0 } else { 0.0 }),
                (0.5, -6.0 / scale),
                (1.0, 3.0),
                (1.5, 6.0 / scale),
                (2.0, if scale > 0.0 { 0.0 } else { -3.0 }),
            ] {
                assert_eq!(
                    waveform.right_derivative_at_repeating(10.0 + raw_time * scale, None),
                    derivative
                );
            }
            if scale > 0.0 {
                assert_eq!(
                    waveform.right_derivative_at_repeating(14.0, Some(0.0)),
                    -3.0
                );
                assert_eq!(
                    waveform.right_derivative_at_repeating(18.0, Some(0.0)),
                    -3.0
                );
                assert!(
                    waveform
                        .right_derivative_at_repeating(14.0, Some(1.0))
                        .is_nan()
                );
            }
        }
    }
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is available")
            .as_nanos();
        path.push(format!("rspice-pwl-file-{name}-{nonce}.wav"));
        path
    }

    fn write_temp_wav(name: &str, bytes: &[u8]) -> PathBuf {
        let path = temp_path(name);
        fs::write(&path, bytes).expect("write temporary WAV fixture");
        path
    }

    fn write_temp_csv(name: &str, contents: &str) -> PathBuf {
        let path = temp_path(name).with_extension("csv");
        fs::write(&path, contents).expect("write temporary CSV fixture");
        path
    }

    fn pcm_wav_bytes(
        num_channels: u16,
        sample_rate: u32,
        bits_per_sample: u16,
        sample_bytes: &[u8],
    ) -> Vec<u8> {
        let bytes_per_sample = u32::from(bits_per_sample).div_ceil(8);
        let block_align = u32::from(num_channels).saturating_mul(bytes_per_sample) as u16;
        let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
        let data_size = sample_bytes.len() as u32;
        let riff_size = 4 + (8 + 16) + (8 + data_size);

        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&num_channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        bytes.extend_from_slice(sample_bytes);
        bytes
    }

    fn assert_wav_error_contains(bytes: Vec<u8>, needle: &str) {
        let path = write_temp_wav("bad-metadata", &bytes);
        let err = load_wav_with_limits(&path, 0, crate::resource::ResourceLimits::default())
            .expect_err("malformed WAV metadata must be rejected");
        let _ = fs::remove_file(&path);
        match err {
            PwlFileError::WavError(message) => {
                assert!(
                    message.contains(needle),
                    "expected WAV error containing `{needle}`, got `{message}`"
                );
            }
            other => panic!("expected WAV metadata error, got {other:?}"),
        }
    }

    #[test]
    fn pwl_waveform_repeats_from_requested_source_time() {
        let waveform = PwlWaveform::new(vec![(0.0, 1.0), (2.0, 5.0), (4.0, 3.0)]).unwrap();

        assert!((waveform.value_at_repeating(5.0, Some(0.0)) - 3.0).abs() < 1e-15);
        assert!((waveform.value_at_repeating(4.5, Some(2.0)) - 4.5).abs() < 1e-15);
        assert_eq!(waveform.value_at_repeating(8.0, Some(0.0)), 3.0);
        assert_eq!(waveform.value_at_repeating(4.5, None), 3.0);
    }

    /// LTspice 26.1.1 plays an 8-bit sample as its offset from 128 over 127: 1 is -1 V,
    /// 255 is +1 V and 0 is -128/127 V.
    #[test]
    fn standard_pcm_wav_loads_samples() {
        let path = write_temp_wav("standard", &pcm_wav_bytes(1, 8_000, 8, &[1, 128, 255, 0]));

        let points = load_wav_with_limits(&path, 0, crate::resource::ResourceLimits::default())
            .expect("standard PCM WAV should load");
        let _ = fs::remove_file(&path);

        assert_eq!(points.len(), 4);
        assert_eq!(points[0], (0.0, -1.0));
        assert!((points[1].0 - 1.0 / 8_000.0).abs() < 1e-15);
        assert_eq!(points[1].1, 0.0);
        assert!((points[2].0 - 2.0 / 8_000.0).abs() < 1e-15);
        assert_eq!(points[2].1, 1.0);
        assert_eq!(points[3].1, -128.0 / 127.0);
    }

    /// LTspice writes 1 to 32 bits, each left-justified in whole bytes, and reads them all
    /// back by their container: a 12-bit sample of -2048 is -1 V, and a 7-bit byte
    /// reads as an 8-bit one.
    #[test]
    fn a_sample_of_any_depth_loads_by_its_container() {
        let twelve = (-32768i16).to_le_bytes();
        let path = write_temp_wav("twelve", &pcm_wav_bytes(1, 8_000, 12, &twelve));
        let points = load_wav_with_limits(&path, 0, crate::resource::ResourceLimits::default())
            .expect("a 12-bit file loads");
        let _ = fs::remove_file(&path);
        assert_eq!(points, [(0.0, -1.0)]);

        let path = write_temp_wav("seven", &pcm_wav_bytes(1, 8_000, 7, &[254]));
        let points = load_wav_with_limits(&path, 0, crate::resource::ResourceLimits::default())
            .expect("a 7-bit file loads");
        let _ = fs::remove_file(&path);
        // +1 V written at 7 bits is 127 with its low bit cleared, offset to 254.
        assert_eq!(points, [(0.0, 126.0 / 127.0)]);
    }

    #[test]
    fn a_wav_file_past_a_million_samples_keeps_every_sample() {
        let samples = 1_200_000usize;
        let mut data = Vec::with_capacity(samples * 2);
        for index in 0..samples {
            let sample = if index % 2 == 0 { i16::MAX } else { -i16::MAX };
            data.extend_from_slice(&sample.to_le_bytes());
        }
        let path = write_temp_wav("long", &pcm_wav_bytes(1, 48_000, 16, &data));
        let points = load_wav_with_limits(&path, 0, crate::resource::ResourceLimits::default())
            .expect("a 1.2-million-sample recording loads");
        let _ = fs::remove_file(&path);

        assert_eq!(points.len(), samples);
        let full_scale = f64::from(i16::MAX) / 32768.0;
        for index in [0, 1, 999_999, 1_000_000, 1_000_001, samples - 1] {
            let (time, value) = points[index];
            assert_eq!(time, index as f64 * (1.0 / 48_000.0));
            let expected = if index % 2 == 0 {
                full_scale
            } else {
                -full_scale
            };
            assert_eq!(value, expected, "sample {index}");
        }
    }

    #[test]
    fn a_wav_file_larger_than_the_data_policy_is_refused_before_it_is_tabled() {
        let path = write_temp_wav("policy", &pcm_wav_bytes(1, 8_000, 8, &[128; 64]));
        let limits = crate::resource::ResourceLimits::default()
            .with(|limits| limits.max_external_data_values = 100);
        let error = load_wav_with_limits(&path, 0, limits)
            .expect_err("64 samples are 128 values, above a 100-value policy");
        let _ = fs::remove_file(&path);
        assert!(matches!(error, PwlFileError::ResourceLimit(_)), "{error:?}");
    }

    #[test]
    fn wav_loader_rejects_invalid_pcm_metadata_before_sample_math() {
        assert_wav_error_contains(pcm_wav_bytes(0, 8_000, 8, &[128]), "channel");
        assert_wav_error_contains(pcm_wav_bytes(1, 0, 8, &[128]), "sample rate");
        assert_wav_error_contains(pcm_wav_bytes(1, 8_000, 33, &[128; 5]), "bits per sample");
        assert_wav_error_contains(pcm_wav_bytes(1, 8_000, 16, &[0]), "data chunk size");
    }

    /// A table kept in memory under a path is read in place of the file
    /// there, by the same readers: a table and a recording read alike from
    /// either, nothing is read from a path with no file, and keeping other
    /// bytes under the path is a new generation while the same bytes are not.
    #[test]
    fn a_table_kept_in_memory_reads_as_the_file_holding_its_bytes_reads() {
        let limits = crate::resource::ResourceLimits::default();
        let text = "time,value\n0,0\n1e-6,2.5\n3e-6,-1\n";
        let file = write_temp_csv("kept-table", text);
        let kept = format!("kept-{}/step.csv", std::process::id());
        assert!(!Path::new(&kept).exists(), "the kept path names no file");
        assert!(load_pwl_file_with_limits(&kept, None, limits).is_err());

        register_table(kept.clone(), Arc::from(text.as_bytes()));
        let from_memory = load_pwl_file_with_limits(&kept, None, limits).expect("the kept table");
        let from_file = load_pwl_file_with_limits(&file, None, limits).expect("the file");
        let _ = fs::remove_file(&file);
        for time in [0.0, 0.5e-6, 1e-6, 2e-6, 3e-6] {
            assert_eq!(from_memory.value_at(time), from_file.value_at(time));
        }
        assert!((from_memory.value_at(2e-6) - 0.75).abs() < 1e-12);

        let first = registered_table(&kept).expect("kept").generation();
        register_table(kept.clone(), Arc::from(text.as_bytes()));
        assert_eq!(registered_table(&kept).map(|t| t.generation()), Some(first));
        register_table(kept.clone(), Arc::from(&b"0 1\n1 1\n"[..]));
        assert_ne!(registered_table(&kept).map(|t| t.generation()), Some(first));
        unregister_table(&kept);
        assert!(registered_table(&kept).is_none());

        let recording = format!("kept-{}/take.wav", std::process::id());
        register_table(
            recording.clone(),
            Arc::from(pcm_wav_bytes(1, 1_000, 16, &[0, 0, 0, 64]).as_slice()),
        );
        let played = load_pwl_file_with_limits(&recording, None, limits).expect("the recording");
        unregister_table(&recording);
        assert_eq!(played.value_at(1e-3), 0.5);
    }

    #[test]
    fn table_profiles_apply_to_disk_and_registered_rows_before_scaling() {
        use PwlDataRule::{Ltspice, Native, Qspice};

        let text = "t,v\n-1u,2\n0,1\n1u,10\n500n,5\n1u,2\n2u,3\n";
        let file = write_temp_csv("pwl-rules", text);
        let kept = format!("kept-{}/rule.csv", std::process::id());
        register_table(kept.clone(), Arc::from(text.as_bytes()));
        let limits = crate::resource::ResourceLimits::default();
        for path in [file.as_path(), Path::new(&kept)] {
            let read = |rule| load_pwl_file_with_rule(path, None, rule, limits);
            assert!(matches!(read(Native), Err(PwlFileError::NonMonotonic)));
            for (rule, first, rows, peak) in
                [(Ltspice, 0.0, 3, 6.0), (Qspice, -1e-6, 4, 17.0 / 3.0)]
            {
                let data = read(rule).unwrap();
                assert_eq!(data.input_rows(), 6);
                assert_eq!(data.len(), rows);
                assert_eq!(data.time_range().0, first);
                let scaled = data.with_scaling(2.0, 3.0, 0.0, -1.0);
                assert_eq!(scaled.value_at(2e-6), peak * 3.0 - 1.0);
            }
        }
        let _ = fs::remove_file(file);
        unregister_table(&kept);
    }

    #[test]
    fn csv_loader_rejects_short_rows_after_data_starts() {
        let path = write_temp_csv("short-row", "time,value\n0,0\n1e-6\n2e-6,1\n");

        let err = load_csv_with_limits(&path, crate::resource::ResourceLimits::default())
            .expect_err("short CSV rows after data starts must reject");
        let _ = fs::remove_file(&path);

        match err {
            PwlFileError::ParseError(message) => {
                assert!(
                    message.contains("line 3") && message.contains("expected 2 columns"),
                    "unexpected parse message: {message}"
                );
            }
            other => panic!("expected CSV parse error, got {other:?}"),
        }
    }

    /// A table's numbers carry engineering suffixes and unit letters as a
    /// deck's do. LTspice 26.1.1 and QSPICE read this table, comma or space
    /// separated, as 2 V at 2 ms and -1 V at 4 ms.
    #[test]
    fn csv_loader_reads_engineering_suffixes_and_units() {
        let limits = crate::resource::ResourceLimits::default();
        for table in [
            "time,value\n0,0\n1m,0\n1.001m,2\n3m,2\n3.001m,-1\n5m,-1\n",
            "0 0\n1ms 0V\n1.001ms 2V\n3MS 2\n3.001m -1\n5m -1\n",
        ] {
            let points = read_csv_points(table.as_bytes(), limits).expect(table);
            assert_eq!(points.len(), 6, "{table}");
            assert!(
                (points[2].0 - 1.001e-3).abs() < 1e-15,
                "{table}: {points:?}"
            );
            let waveform = PwlWaveform::new(points).expect(table);
            assert!((waveform.value_at(2e-3) - 2.0).abs() < 1e-12, "{table}");
            assert!((waveform.value_at(4e-3) + 1.0).abs() < 1e-12, "{table}");
        }
        // A row a deck could not read as two numbers is still refused once
        // the data has started.
        let err = read_csv_points("0 0\n1m 0\n2bogus 1\n".as_bytes(), limits)
            .expect_err("a word in the data");
        assert!(matches!(err, PwlFileError::ParseError(_)), "{err:?}");
    }
}
