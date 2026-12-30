//! Eye Diagram Data Structures
//!
//! Core data types for eye diagram construction and analysis.
//! Supports alignment of transient waveforms to bit period for overlay display.

use std::sync::Arc;

// =============================================================================
// Eye Trace
// =============================================================================

/// A single trace segment for eye diagram overlay
#[derive(Debug, Clone, PartialEq)]
pub struct EyeTrace {
    /// Normalized time values (0.0 to ui_count as fraction of bit period):
    /// one list that every bit sampled at the same phases shares, since a
    /// long record folds into hundreds of thousands of bits.
    pub time: Arc<[f64]>,
    /// Signal amplitude values
    pub amplitude: Vec<f64>,
}

impl EyeTrace {
    /// Create new trace
    pub fn new(time: impl Into<Arc<[f64]>>, amplitude: Vec<f64>) -> Self {
        Self {
            time: time.into(),
            amplitude,
        }
    }

    /// Number of points in trace
    pub fn len(&self) -> usize {
        self.time.len().min(self.amplitude.len())
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// =============================================================================
// Eye Data
// =============================================================================

/// Complete eye diagram data
#[derive(Debug, Clone)]
pub struct EyeData {
    /// All overlaid traces
    pub traces: Vec<EyeTrace>,
    /// Bit period in seconds
    pub bit_period: f64,
    /// Number of unit intervals displayed
    pub ui_count: u32,
    /// Data rate in bits per second
    pub data_rate: f64,
    /// Signal swing (peak-to-peak)
    pub swing: f64,
    /// High level (VOH)
    pub v_high: f64,
    /// Low level (VOL)
    pub v_low: f64,
    /// Crossover voltage (typically mid-swing)
    pub v_cross: f64,
}

impl Default for EyeData {
    fn default() -> Self {
        Self {
            traces: Vec::new(),
            bit_period: 1e-9, // 1ns default
            ui_count: 2,
            data_rate: 1e9, // 1 Gbps default
            swing: 0.8,     // 800mV default
            v_high: 0.4,
            v_low: -0.4,
            v_cross: 0.0,
        }
    }
}

impl EyeData {
    /// Create new empty eye data with specified parameters
    pub fn new(bit_period: f64, ui_count: u32) -> Self {
        Self {
            bit_period,
            ui_count,
            data_rate: 1.0 / bit_period,
            ..Default::default()
        }
    }

    /// Number of traces
    pub fn trace_count(&self) -> usize {
        self.traces.len()
    }

    /// Total number of points across all traces
    pub fn total_points(&self) -> usize {
        self.traces.iter().map(|t| t.len()).sum()
    }

    /// Add a trace
    pub fn add_trace(&mut self, trace: EyeTrace) {
        self.traces.push(trace);
    }

    /// Clear all traces
    pub fn clear(&mut self) {
        self.traces.clear();
    }
}

// =============================================================================
// Eye Diagram Builder
// =============================================================================

/// Builder for constructing eye diagrams from transient data
#[derive(Debug, Clone)]
pub struct EyeDataBuilder {
    /// Bit period in seconds
    bit_period: f64,
    /// Number of unit intervals to display
    ui_count: u32,
    /// Number of initial bits to skip for settling
    skip_initial: usize,
    /// Points per UI for interpolation
    points_per_ui: usize,
    /// Absolute time, modulo the bit period, that phase 0 of every folded
    /// window lands on. `None` starts the first window at the first usable
    /// sample — an arbitrary phase.
    fold_anchor: Option<f64>,
    /// Absolute times each acquisition starts at, ascending, for an eye
    /// triggered from a clock signal; `None` steps one bit period from the
    /// anchor.
    triggers: Option<Vec<f64>>,
}

impl Default for EyeDataBuilder {
    fn default() -> Self {
        Self {
            bit_period: 1e-9,
            ui_count: 2,
            skip_initial: 10,
            points_per_ui: 100,
            fold_anchor: None,
            triggers: None,
        }
    }
}

impl EyeDataBuilder {
    /// Create new builder
    pub fn new() -> Self {
        Self::default()
    }

    /// Set bit period
    pub fn bit_period(mut self, period: f64) -> Self {
        self.bit_period = period;
        self
    }

    /// Set from data rate (bits per second)
    pub fn data_rate(mut self, rate: f64) -> Self {
        if rate > 0.0 {
            self.bit_period = 1.0 / rate;
        }
        self
    }

    /// Set number of unit intervals to display
    pub fn ui_count(mut self, count: u32) -> Self {
        self.ui_count = count.max(1);
        self
    }

    /// Set number of initial bits to skip
    pub fn skip_initial(mut self, skip: usize) -> Self {
        self.skip_initial = skip;
        self
    }

    /// Set interpolation resolution
    pub fn points_per_ui(mut self, points: usize) -> Self {
        self.points_per_ui = points.max(10);
        self
    }

    /// Pin phase 0 of the folded window to an absolute time.
    ///
    /// Without an anchor the first window starts at whatever sample follows
    /// the settling skip, so where the crossings and the opening land in the
    /// window depends on when the record happens to begin. Every downstream
    /// measurement that samples a fixed phase — eye height and the noise
    /// statistics at the window centre, and every compliance mask — is then
    /// reading an arbitrary point on the waveform.
    ///
    /// Pass [`super::unit_interval::fold_anchor`] of the recovered mean
    /// crossing phase to put crossings at half-integer phases and the eye
    /// opening at the window centre.
    pub fn fold_anchor(mut self, anchor: Option<f64>) -> Self {
        self.fold_anchor = anchor.filter(|value| value.is_finite());
        self
    }

    /// Start every acquisition at one of `times`, ascending, rather than one
    /// bit period after the last: the edges of a clock signal the eye is
    /// triggered from, each moved by the delay that places the data. Times
    /// before the settling skip, and windows past the record's end, are not
    /// acquired.
    pub fn triggers(mut self, times: Vec<f64>) -> Self {
        self.triggers = Some(times.into_iter().filter(|t| t.is_finite()).collect());
        self
    }

    /// Build eye diagram from transient waveform
    pub fn build(&self, time: &[f64], signal: &[f64]) -> EyeData {
        let n = time.len().min(signal.len());
        if n < 2 || self.bit_period <= 0.0 {
            return EyeData::new(self.bit_period, self.ui_count);
        }

        let mut eye_data = EyeData::new(self.bit_period, self.ui_count);
        let window_duration = self.bit_period * self.ui_count as f64;
        let skip_time = self.bit_period * self.skip_initial as f64;

        // Find first usable time point
        let start_idx = time.iter().position(|&t| t >= skip_time).unwrap_or(0);
        if start_idx >= n - 1 {
            return eye_data;
        }

        let first_time = time[start_idx];
        let last_time = time[n - 1];

        // Calculate voltage levels from data
        let valid_samples: Vec<f64> = signal[start_idx..n]
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .collect();

        if valid_samples.is_empty() {
            return eye_data;
        }

        let v_min = valid_samples.iter().copied().fold(f64::MAX, f64::min);
        let v_max = valid_samples.iter().copied().fold(f64::MIN, f64::max);
        eye_data.v_low = v_min;
        eye_data.v_high = v_max;
        eye_data.swing = v_max - v_min;
        eye_data.v_cross = (v_max + v_min) / 2.0;
        eye_data.data_rate = 1.0 / self.bit_period;

        let resampled_points = (self.ui_count as usize)
            .saturating_mul(self.points_per_ui)
            .saturating_add(1)
            .max(2);
        let step = window_duration / (resampled_points - 1) as f64;
        let phases: Arc<[f64]> = (0..resampled_points)
            .map(|index| index as f64 * step / self.bit_period)
            .collect();

        // Build traces by slicing waveform into windows and resampling each window
        // to a consistent point count for stable rendering and measurement fidelity.
        let mut window_start = match self.fold_anchor {
            // First anchored window at or after the settling skip. Every
            // later window is one bit period on, so all of them share the
            // anchor's phase.
            Some(anchor) => {
                let steps = ((first_time - anchor) / self.bit_period).ceil();
                anchor + self.bit_period * steps
            }
            None => first_time,
        };
        let mut triggers = self
            .triggers
            .as_deref()
            .map(|times| times.iter().copied().filter(|&t| t >= first_time));
        if let Some(first) = triggers.as_mut().map(Iterator::next) {
            match first {
                Some(first) => window_start = first,
                None => return eye_data,
            }
        }
        let mut sample_start_idx = start_idx;
        let mut sample_end_idx = start_idx;
        while window_start + window_duration <= last_time {
            let window_end = window_start + window_duration;

            while sample_start_idx < n && time[sample_start_idx] < window_start {
                sample_start_idx += 1;
            }
            if sample_end_idx < sample_start_idx {
                sample_end_idx = sample_start_idx;
            }
            while sample_end_idx < n && time[sample_end_idx] <= window_end {
                sample_end_idx += 1;
            }

            let interp_start_idx = sample_start_idx.saturating_sub(1);
            let interp_end_idx = (sample_end_idx + 1).min(n);
            if interp_end_idx.saturating_sub(interp_start_idx) >= 2
                && let Some(trace) = resample_window_trace(
                    &time[..n],
                    &signal[..n],
                    interp_start_idx,
                    interp_end_idx,
                    EyeResampleWindow {
                        window_start,
                        step,
                        phases: &phases,
                    },
                )
            {
                eye_data.add_trace(trace);
            }

            match triggers.as_mut() {
                Some(times) => match times.next() {
                    Some(next) => window_start = next,
                    None => break,
                },
                None => window_start += self.bit_period,
            }
        }

        eye_data
    }
}

/// The window one eye trace is resampled onto: where it starts, how far
/// apart its samples stand, and the phase of each.
#[derive(Clone, Copy)]
struct EyeResampleWindow<'a> {
    window_start: f64,
    step: f64,
    phases: &'a Arc<[f64]>,
}

fn resample_window_trace(
    time: &[f64],
    signal: &[f64],
    start_idx: usize,
    end_idx: usize,
    window: EyeResampleWindow<'_>,
) -> Option<EyeTrace> {
    let EyeResampleWindow {
        window_start,
        step,
        phases,
    } = window;
    if end_idx <= start_idx + 1 || !step.is_finite() {
        return None;
    }

    let first_t = time[start_idx];
    let last_t = time[end_idx - 1];
    if !first_t.is_finite() || !last_t.is_finite() || last_t <= first_t {
        return None;
    }

    // The samples taken, and which of the window's they are once one of them
    // could not be.
    let mut trace_amp = Vec::with_capacity(phases.len());
    let mut taken: Option<Vec<f64>> = None;
    let mut segment_idx = start_idx;

    for (j, &phase) in phases.iter().enumerate() {
        if trace_amp.len() < j && taken.is_none() {
            taken = Some(phases[..trace_amp.len()].to_vec());
        }
        let target_t = window_start + j as f64 * step;
        if target_t < first_t || target_t > last_t {
            continue;
        }

        while segment_idx + 1 < end_idx && time[segment_idx + 1] < target_t {
            segment_idx += 1;
        }
        if segment_idx + 1 >= end_idx {
            break;
        }

        let t0 = time[segment_idx];
        let t1 = time[segment_idx + 1];
        let v0 = signal[segment_idx];
        let v1 = signal[segment_idx + 1];
        if !t0.is_finite() || !t1.is_finite() || !v0.is_finite() || !v1.is_finite() {
            continue;
        }

        let dt = t1 - t0;
        if dt <= 0.0 {
            continue;
        }

        let alpha = ((target_t - t0) / dt).clamp(0.0, 1.0);
        let amplitude = v0 + alpha * (v1 - v0);

        if phase.is_finite() && amplitude.is_finite() {
            trace_amp.push(amplitude);
            if let Some(taken) = &mut taken {
                taken.push(phase);
            }
        }
    }

    if trace_amp.len() < 2 {
        return None;
    }
    let time = match taken {
        Some(taken) => taken.into(),
        None if trace_amp.len() < phases.len() => phases[..trace_amp.len()].into(),
        None => Arc::clone(phases),
    };
    Some(EyeTrace::new(time, trace_amp))
}

// =============================================================================
// Edge Detection
// =============================================================================

/// Detected edge in waveform
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    /// Time of edge crossing
    pub time: f64,
    /// Is this a rising edge
    pub rising: bool,
    /// Slew rate (V/s)
    pub slew_rate: f64,
}

/// Find edges in waveform (threshold crossings)
pub fn find_edges(time: &[f64], signal: &[f64], threshold: f64) -> Vec<Edge> {
    let n = time.len().min(signal.len());
    if n < 2 {
        return Vec::new();
    }

    let mut edges = Vec::new();

    for i in 0..n - 1 {
        let v0 = signal[i];
        let v1 = signal[i + 1];
        let t0 = time[i];
        let t1 = time[i + 1];

        if !v0.is_finite() || !v1.is_finite() || !t0.is_finite() || !t1.is_finite() {
            continue;
        }

        let dt = t1 - t0;
        if dt <= 0.0 {
            continue;
        }

        // Rising edge
        if v0 < threshold && v1 >= threshold {
            let t_cross = t0 + (threshold - v0) / (v1 - v0) * dt;
            let slew = (v1 - v0) / dt;
            edges.push(Edge {
                time: t_cross,
                rising: true,
                slew_rate: slew,
            });
        }
        // Falling edge
        else if v0 >= threshold && v1 < threshold {
            let t_cross = t0 + (v0 - threshold) / (v0 - v1) * dt;
            let slew = (v1 - v0) / dt;
            edges.push(Edge {
                time: t_cross,
                rising: false,
                slew_rate: slew.abs(),
            });
        }
    }

    edges
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// The bits of one record are sampled at the same phases, which are kept
    /// once; a bit with a sample that is no number keeps the phases of those
    /// it has.
    #[test]
    fn the_bits_of_an_eye_share_one_list_of_times() {
        let time: Vec<f64> = (0..=200).map(|index| f64::from(index) * 0.1).collect();
        let signal: Vec<f64> = time.iter().map(|t| (t * 3.0).sin()).collect();
        let builder = EyeDataBuilder::new()
            .bit_period(1.0)
            .ui_count(2)
            .skip_initial(0)
            .points_per_ui(10);

        let whole = builder.build(&time, &signal);
        assert!(whole.traces.len() > 10);
        let phases = &whole.traces[0].time;
        assert_eq!((phases.len(), phases[20]), (21, 2.0));
        for bit in &whole.traces {
            assert!(Arc::ptr_eq(&bit.time, phases));
            assert_eq!(bit.amplitude.len(), phases.len());
        }

        let mut holed = signal;
        holed[55] = f64::NAN;
        let holed = builder.build(&time, &holed);
        assert_eq!(holed.traces.len(), whole.traces.len());
        let short: Vec<_> = holed
            .traces
            .iter()
            .filter(|bit| !Arc::ptr_eq(&bit.time, &holed.traces[0].time))
            .collect();
        assert_eq!(short.len(), 2, "the two windows over the hole");
        for bit in short {
            assert_eq!(bit.time.len(), bit.amplitude.len());
            assert!(bit.time.len() < 21);
            assert!(bit.time.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }
}
