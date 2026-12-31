//! The states of the Verilog-A `laplace_*` and `zi_*` filters among the
//! shooting coordinates.
//!
//! A `laplace_*` keeps the states `x` of `dx/dt = A·x + B·u`, `y = C·x + D·u`,
//! each the rate of the one before it, so the states of a filter whose poles
//! lie near `ρ` are powers of `ρ` apart. The coordinate of a state is `w·x`:
//! with `w` as [`weights`] gives it, no coordinate moves the output by more
//! than itself, and no rate is faster than `ρ`. A coordinate is then of the
//! output's size and in its units. The weights are powers of two, so a state
//! is read and written without rounding.
//!
//! A `zi_*` keeps the inputs and the outputs of its last samples, and the
//! value its output's ramp left. They change at its sampling instants alone,
//! which its period and its first sample fix. Which of those comes next is
//! discrete state, the same after a period that holds a whole number of its
//! samples.

use super::{Probe, ShootingBasis};
use crate::engine::pss_event::samples::Landing;
use crate::{CircuitData, Value};
#[cfg(feature = "veriloga")]
use rspice_veriloga::vm::{PeriodicOperatorKind, PeriodicOperatorSite};
#[cfg(feature = "veriloga")]
use rspice_veriloga::zfilter::ZiCheckpoint;

/// What an accepted point holds of one filter.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct FilterReading {
    /// A `laplace_*`'s states, or what a `zi_*` keeps: its inputs, its
    /// outputs, each the latest first, and the value its ramp left.
    pub(super) state: Vec<Value>,
    /// The rates of a `laplace_*`'s states.
    pub(super) rate: Vec<Value>,
    /// A `zi_*`'s output.
    pub(super) visible: Value,
}

/// What an accepted point holds of one instance's filters.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct InstanceReadings {
    /// Its carried model's index.
    pub(super) device: usize,
    pub(super) laplace: Vec<FilterReading>,
    pub(super) sampled: Vec<FilterReading>,
}

/// Where a `zi_*` stands on its clock at an accepted point.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct SampleClock {
    /// The sample it takes next.
    pub(super) next: u64,
    /// Whether its output is on its way to the last one.
    pub(super) ramping: bool,
}

/// What a `zi_*` keeps from one sample to the next.
#[cfg(feature = "veriloga")]
pub(super) fn kept_samples(kept: &ZiCheckpoint) -> Vec<Value> {
    let outputs = if kept.y_hist.is_empty() {
        std::slice::from_ref(&kept.held)
    } else {
        &kept.y_hist
    };
    let mut values = kept.x_hist.clone();
    values.extend_from_slice(outputs);
    values.push(kept.ramp_start_value);
    values
}

/// Have `kept` keep `values`, its [`kept_samples`] with or without the last.
#[cfg(feature = "veriloga")]
pub(super) fn write_samples(kept: &mut ZiCheckpoint, values: &[Value]) {
    let (inputs, outputs) = values.split_at(kept.x_hist.len().min(values.len()));
    kept.x_hist.copy_from_slice(inputs);
    let (outputs, ramp) = outputs.split_at(kept.y_hist.len().max(1).min(outputs.len()));
    if let Some(&held) = outputs.first() {
        kept.held = held;
    }
    for (kept, output) in kept.y_hist.iter_mut().zip(outputs) {
        *kept = *output;
    }
    if let Some(&start) = ramp.first() {
        kept.ramp_start_value = start;
    }
}

/// Whether the output of `kept` is on a ramp at `time`.
#[cfg(feature = "veriloga")]
pub(super) fn ramping(kept: &ZiCheckpoint, time: Value) -> bool {
    kept.ramp_end_time > kept.ramp_start_time && kept.ramp_end_time > time
}

/// The instants up to `end` that the `zi_*` filters of `circuit` land a run on:
/// each sample, and the end of each ramp that follows one. A transition is as
/// long as a filter's last one was.
pub(in crate::engine::pss_event) fn sample_landings(
    circuit: &CircuitData,
    end: Value,
) -> Vec<Landing> {
    #[cfg(feature = "veriloga")]
    {
        let mut landings = Vec::new();
        for kept in super::models(circuit)
            .filter_map(|live| live.checkpoint_state().ok())
            .flat_map(|state| state.accepted.zi_filters)
            .filter(|kept| kept.transient_active)
        {
            let transition = (kept.ramp_end_time - kept.ramp_start_time).max(0.0);
            let ramp_end =
                |time: Value| (transition > 0.0).then_some(Landing { time, jumps: false });
            landings.extend(ramp_end(kept.ramp_end_time));
            for index in kept.next_sample_index.. {
                let time = kept.first_transition + index as Value * kept.period;
                if time > end {
                    break;
                }
                landings.push(Landing {
                    time,
                    jumps: transition == 0.0,
                });
                landings.extend(ramp_end(time + transition));
            }
        }
        landings
    }
    #[cfg(not(feature = "veriloga"))]
    {
        let _ = (circuit, end);
        Vec::new()
    }
}

/// How far the output of `kept` is on its way to the value it holds at
/// `time`: one where no ramp is under way.
#[cfg(feature = "veriloga")]
pub(in crate::engine::pss_event) fn ramp_progress(ramp: (Value, Value), time: Value) -> Value {
    let (start, end) = ramp;
    if end <= start || time >= end {
        1.0
    } else {
        ((time - start) / (end - start)).max(0.0)
    }
}

/// The output of the `zi_*` that keeps `kept`, where it was last accepted.
#[cfg(feature = "veriloga")]
pub(in crate::engine::pss_event) fn sampled_output(kept: &ZiCheckpoint) -> Value {
    let time = kept.accepted_time.unwrap_or(0.0);
    let done = ramp_progress((kept.ramp_start_time, kept.ramp_end_time), time);
    (1.0 - done).mul_add(kept.ramp_start_value, done * kept.held)
}

/// The reading of the `zi_*` that keeps `kept`.
#[cfg(feature = "veriloga")]
pub(super) fn sampled_reading(kept: &ZiCheckpoint) -> FilterReading {
    FilterReading {
        state: kept_samples(kept),
        rate: Vec::new(),
        visible: sampled_output(kept),
    }
}

/// One filter's place in `z`.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(in crate::engine::pss_event) struct FilterCoordinates {
    /// Its place among its instance's filters.
    pub(in crate::engine::pss_event) slot: usize,
    /// The instance and the filter, as a refusal names them.
    pub(super) name: String,
    /// What multiplies each state.
    pub(in crate::engine::pss_event) weights: Vec<Value>,
    law: Law,
    /// How large each coordinate is over a period.
    sizes: Vec<Value>,
    /// The absolute tolerances of its input and of its output: the output's is
    /// the one its module gives it, or what the circuit's tolerances leave.
    floors: (Value, Value),
}

/// How a filter's states meet its output.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
enum Law {
    Laplace {
        /// `C`.
        output: Vec<Value>,
        /// What of the output its input gives directly, `D·u`, read from the
        /// states and their rates.
        direct: Option<Direct>,
    },
    /// A `zi_*`, with how many inputs it keeps, which come before its outputs.
    Sampled { inputs: usize },
}

/// `D·u = gain·(ẋ_i − Σ row·x)`, of a state `i` the input drives.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
struct Direct {
    gain: Value,
    state: usize,
    row: Vec<Value>,
}

impl FilterCoordinates {
    /// The coordinates of `filter`, the `slot`th of its instance, or `None`
    /// for a gain, which keeps no state.
    #[cfg(feature = "veriloga")]
    pub(super) fn of(
        slot: usize,
        name: String,
        filter: &rspice_veriloga::laplace::StateSpaceFilter,
    ) -> Result<Option<Self>, crate::engine::SimulationError> {
        let realization = filter.realization().map_err(|error| {
            crate::engine::SimulationError::Circuit(format!("{name} has no states: {error}"))
        })?;
        if realization.c.is_empty() {
            return Ok(None);
        }
        let driven = realization
            .b
            .iter()
            .enumerate()
            .filter(|(_, gain)| **gain != 0.0)
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));
        let direct = driven
            .filter(|_| realization.d != 0.0)
            .map(|(state, gain)| Direct {
                gain: realization.d / gain,
                state,
                row: realization.a[state].clone(),
            });
        Ok(Some(Self {
            slot,
            name,
            weights: weights(realization.a, realization.c),
            law: Law::Laplace {
                output: realization.c.to_vec(),
                direct,
            },
            sizes: vec![1.0; realization.c.len()],
            floors: (0.0, filter.output_abstol().unwrap_or(0.0)),
        }))
    }

    /// The coordinates of the `zi_*` that keeps `kept` at `time`, the
    /// `slot`th of its instance. What a finished ramp left is none: nothing
    /// reads it again.
    #[cfg(feature = "veriloga")]
    pub(super) fn sampled(slot: usize, name: String, kept: &ZiCheckpoint, time: Value) -> Self {
        let count = kept_samples(kept).len() - usize::from(!ramping(kept, time));
        Self {
            slot,
            name,
            weights: vec![1.0; count],
            law: Law::Sampled {
                inputs: kept.x_hist.len(),
            },
            sizes: vec![1.0; count],
            floors: (0.0, 0.0),
        }
    }

    /// Its place among its instance's operators.
    #[cfg(feature = "veriloga")]
    pub(in crate::engine::pss_event) fn site(&self) -> PeriodicOperatorSite {
        let kind = match self.law {
            Law::Laplace { .. } => PeriodicOperatorKind::Laplace,
            Law::Sampled { .. } => PeriodicOperatorKind::Sampled,
        };
        PeriodicOperatorSite {
            kind,
            slot: self.slot,
        }
    }

    /// What a coordinate's name says it is.
    #[cfg(feature = "veriloga")]
    pub(super) fn state_name(&self, state: usize) -> String {
        let Law::Sampled { inputs } = self.law else {
            return format!("state {}", state + 1);
        };
        match state.checked_sub(inputs) {
            None => format!("input {} samples ago", state + 1),
            Some(0) => "last sample".to_owned(),
            Some(output) => format!("output {} samples ago", output + 1),
        }
    }

    /// The part of its output that its states hold: `C·x`, or a `zi_*`'s
    /// whole output.
    fn held(&self, reading: &FilterReading) -> Value {
        match &self.law {
            Law::Laplace { output, .. } => dot(output, &reading.state),
            Law::Sampled { .. } => reading.visible,
        }
    }

    /// Its output.
    fn output(&self, reading: &FilterReading) -> Value {
        let direct = match &self.law {
            Law::Laplace { direct, .. } => direct.as_ref(),
            Law::Sampled { .. } => None,
        };
        let direct = direct.map_or(0.0, |direct| {
            let rate = reading.rate.get(direct.state).copied().unwrap_or(0.0);
            direct.gain * (rate - dot(&direct.row, &reading.state))
        });
        self.held(reading) + direct
    }
}

fn dot(a: &[Value], b: &[Value]) -> Value {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// The weight of each state of a filter with the realization `A`, whose last
/// row is `−α`, and `C`: with `ρ` the largest `|α_(n−k)|^(1/k)`, which no
/// pole is twice as fast as, `w_i = σ·ρ^(1−i)`, where `σ` is the largest
/// `|C_i|·ρ^(i−1)`.
#[cfg(feature = "veriloga")]
fn weights(a: &[Vec<Value>], c: &[Value]) -> Vec<Value> {
    let n = c.len();
    let rate = a
        .last()
        .into_iter()
        .flatten()
        .rev()
        .enumerate()
        .filter(|(_, alpha)| **alpha != 0.0)
        .map(|(k, alpha)| alpha.abs().log2() / (k + 1) as Value)
        .reduce(Value::max)
        .unwrap_or(0.0);
    let size = c
        .iter()
        .enumerate()
        .filter(|(_, gain)| **gain != 0.0)
        .map(|(state, gain)| gain.abs().log2() + state as Value * rate)
        .reduce(Value::max)
        .unwrap_or(n as Value * rate);
    // The exponents a double holds a reciprocal of.
    (0..n)
        .map(|state| {
            (size - state as Value * rate)
                .round()
                .clamp(-1000.0, 1000.0)
                .exp2()
        })
        .collect()
}

/// The largest magnitudes a period's filters reached.
#[derive(Clone, Debug, Default)]
pub(in crate::engine::pss_event) struct FilterPeaks {
    /// Of every filter coordinate, in `z` order.
    pub(in crate::engine::pss_event) coordinates: Vec<Value>,
    /// Of every filter's output, in `z` order.
    pub(in crate::engine::pss_event) outputs: Vec<Value>,
}

impl ShootingBasis {
    /// Every carried filter, with the index in `z` of its first state and its
    /// instance's place, in `z` order.
    #[cfg(feature = "veriloga")]
    fn filters(&self) -> impl Iterator<Item = (usize, usize, &FilterCoordinates)> {
        let mut next = self.unknowns;
        self.models.iter().flat_map(move |model| {
            let first = next + model.states.len();
            let mut at = first;
            let placed: Vec<_> = model
                .filters
                .iter()
                .map(|filter| {
                    let first = at;
                    at += filter.weights.len();
                    (first, model.device, filter)
                })
                .collect();
            next = at + model.reals.len();
            placed
        })
    }

    #[cfg(not(feature = "veriloga"))]
    fn filters(&self) -> impl Iterator<Item = (usize, usize, &FilterCoordinates)> {
        std::iter::empty()
    }

    /// The filter whose state coordinate `index` is, and which state.
    fn filter_at(&self, index: usize) -> Option<(&FilterCoordinates, usize)> {
        self.filters()
            .find(|(first, _, filter)| (*first..first + filter.weights.len()).contains(&index))
            .map(|(first, _, filter)| (filter, index - first))
    }

    /// The indices in `z` of the filters' states.
    pub(in crate::engine::pss_event) fn filter_coordinates(&self) -> Vec<usize> {
        self.filters()
            .flat_map(|(first, _, filter)| first..first + filter.weights.len())
            .collect()
    }

    /// The scale the finite-difference step of coordinate `index` at `value`
    /// is measured against: for a filter's state no less than its size over
    /// a period, which its value at one instant may be far below.
    pub(in crate::engine::pss_event) fn scale(&self, index: usize, value: Value) -> Value {
        if let Some(&(_, scale)) = self.potential_limits.get(&index) {
            return value.abs().max(scale);
        }
        match self.filter_at(index) {
            Some((filter, state)) => value.abs().max(filter.sizes[state]),
            None => self.unit(index).scale(value),
        }
    }

    pub(in crate::engine::pss_event) fn potential_abstol(
        &self,
        index: usize,
        global: Value,
    ) -> Value {
        self.potential_limits
            .get(&index)
            .and_then(|&(limit, _)| limit)
            .map_or(global, |limit| global.min(limit))
    }

    /// The absolute tolerance of coordinate `index` where a filter gives it
    /// one.
    pub(in crate::engine::pss_event) fn filter_floor(&self, index: usize) -> Option<Value> {
        let (filter, state) = self.filter_at(index)?;
        Some(match filter.law {
            Law::Sampled { inputs } if state < inputs => filter.floors.0,
            _ => filter.floors.1,
        })
    }

    /// Each filter's name and its output's absolute tolerance, in `z` order.
    pub(in crate::engine::pss_event) fn filter_outputs(
        &self,
    ) -> impl Iterator<Item = (&str, Value)> {
        self.filters()
            .map(|(_, _, filter)| (filter.name.as_str(), filter.floors.1))
    }

    /// Each filter beside what `probe` read of it.
    fn readings<'a>(
        &'a self,
        probe: &'a Probe,
    ) -> impl Iterator<Item = (&'a FilterCoordinates, &'a FilterReading)> {
        self.filters().filter_map(move |(_, device, filter)| {
            let read = probe.filters.iter().find(|read| read.device == device)?;
            let readings = match filter.law {
                Law::Laplace { .. } => &read.laplace,
                Law::Sampled { .. } => &read.sampled,
            };
            Some((filter, readings.get(filter.slot)?))
        })
    }

    /// The part of each filter's output that its states hold where `probe`
    /// read them. A step of a `laplace_*`'s input moves the output but not
    /// this.
    pub(in crate::engine::pss_event) fn held_outputs<'a>(
        &'a self,
        probe: &'a Probe,
    ) -> impl Iterator<Item = Value> + 'a {
        self.readings(probe)
            .map(|(filter, reading)| filter.held(reading))
    }

    /// The filters' peaks over `probes`, accepted points of one period. The
    /// first may hold states a caller wrote beside rates it did not, so no
    /// output is read there.
    pub(in crate::engine::pss_event) fn filter_peaks(&self, probes: &[Probe]) -> FilterPeaks {
        let mut peaks = FilterPeaks::default();
        if self.filters().next().is_none() {
            return peaks;
        }
        let largest = |peaks: &mut Vec<Value>, place: usize, value: Value| {
            if peaks.len() <= place {
                peaks.resize(place + 1, 0.0);
            }
            peaks[place] = peaks[place].max(value.abs());
        };
        for (point, probe) in probes.iter().enumerate() {
            let mut place = 0;
            for (output, (filter, reading)) in self.readings(probe).enumerate() {
                for (weight, state) in filter.weights.iter().zip(&reading.state) {
                    largest(&mut peaks.coordinates, place, weight * state);
                    place += 1;
                }
                if point > 0 {
                    largest(&mut peaks.outputs, output, filter.output(reading));
                }
            }
        }
        peaks
    }

    /// Take each filter coordinate's size from `probes`, accepted points of
    /// the stabilization's last period, and the absolute tolerances of its
    /// input and, where its module gives none, of its output from `floors`, in
    /// `z` order.
    pub(in crate::engine::pss_event) fn size_filters(
        &mut self,
        probes: &[Probe],
        floors: &[(Value, Value)],
    ) {
        let mut peaks = self.filter_peaks(probes).coordinates.into_iter();
        #[cfg(feature = "veriloga")]
        for (filter, floor) in self
            .models
            .iter_mut()
            .flat_map(|model| &mut model.filters)
            .zip(floors)
        {
            filter.floors.0 = floor.0;
            if filter.floors.1 == 0.0 {
                filter.floors.1 = floor.1;
            }
            for (size, peak) in filter.sizes.iter_mut().zip(&mut peaks) {
                // A filter at rest moves by a unit of its output.
                *size = if peak > 0.0 { peak } else { 1.0 };
            }
        }
        #[cfg(not(feature = "veriloga"))]
        debug_assert!(peaks.next().is_none() && floors.is_empty());
    }
}
