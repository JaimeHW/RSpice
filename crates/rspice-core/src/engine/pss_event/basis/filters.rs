//! The states of the Verilog-A `laplace_*` filters among the shooting
//! coordinates.
//!
//! A filter keeps the states `x` of `dx/dt = A·x + B·u`, `y = C·x + D·u`,
//! each the rate of the one before it, so the states of a filter whose poles
//! lie near `ρ` are powers of `ρ` apart. The coordinate of a state is `w·x`:
//! with `w` as [`weights`] gives it, no coordinate moves the output by more
//! than itself, and no rate is faster than `ρ`. A coordinate is then of the
//! output's size and in its units. The weights are powers of two, so a state
//! is read and written without rounding.

use super::{Probe, ShootingBasis};
use crate::Value;

/// What an accepted point holds of one filter: its states and their rates.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct FilterReading {
    pub(super) state: Vec<Value>,
    pub(super) rate: Vec<Value>,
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
    /// `C`.
    output: Vec<Value>,
    /// What of the output its input gives directly, `D·u`, read from the
    /// states and their rates.
    direct: Option<Direct>,
    /// How large each coordinate is over a period.
    sizes: Vec<Value>,
    /// The absolute tolerance of its output: the one its module gives it, or
    /// what the circuit's tolerances leave.
    floor: Value,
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
            output: realization.c.to_vec(),
            direct,
            sizes: vec![1.0; realization.c.len()],
            floor: filter.output_abstol().unwrap_or(0.0),
        }))
    }

    /// The part of its output that its states hold, `C·x`.
    fn held(&self, reading: &FilterReading) -> Value {
        dot(&self.output, &reading.state)
    }

    /// Its output.
    fn output(&self, reading: &FilterReading) -> Value {
        let direct = self.direct.as_ref().map_or(0.0, |direct| {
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
        match self.filter_at(index) {
            Some((filter, state)) => value.abs().max(filter.sizes[state]),
            None => self.unit(index).scale(value),
        }
    }

    /// The absolute tolerance of coordinate `index` where a filter gives it
    /// one.
    pub(in crate::engine::pss_event) fn filter_floor(&self, index: usize) -> Option<Value> {
        Some(self.filter_at(index)?.0.floor)
    }

    /// Each filter's name and its output's absolute tolerance, in `z` order.
    pub(in crate::engine::pss_event) fn filter_outputs(
        &self,
    ) -> impl Iterator<Item = (&str, Value)> {
        self.filters()
            .map(|(_, _, filter)| (filter.name.as_str(), filter.floor))
    }

    /// Each filter beside what `probe` read of it.
    fn readings<'a>(
        &'a self,
        probe: &'a Probe,
    ) -> impl Iterator<Item = (&'a FilterCoordinates, &'a FilterReading)> {
        self.filters().filter_map(move |(_, device, filter)| {
            let (_, readings) = probe.filters.iter().find(|(owner, _)| *owner == device)?;
            Some((filter, readings.get(filter.slot)?))
        })
    }

    /// The part of each filter's output that its states hold, `C·x`, where
    /// `probe` read them. A step of the input moves the output but not this.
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
    /// the stabilization's last period, and the absolute tolerance of each
    /// filter whose module gives none from `floors`, in `z` order.
    pub(in crate::engine::pss_event) fn size_filters(
        &mut self,
        probes: &[Probe],
        floors: &[Value],
    ) {
        let mut peaks = self.filter_peaks(probes).coordinates.into_iter();
        #[cfg(feature = "veriloga")]
        for (filter, floor) in self
            .models
            .iter_mut()
            .flat_map(|model| &mut model.filters)
            .zip(floors)
        {
            if filter.floor == 0.0 {
                filter.floor = *floor;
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
