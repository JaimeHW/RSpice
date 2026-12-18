//! Winding currents that independent current sources prescribe.
//!
//! A winding in a cutset of current sources carries `I = P·x + q(t)`: the
//! free currents `x` of the loops it closes, and `q`, the sources' currents
//! its cutset sums. Differencing the whole current, as the companion does,
//! loses a small ripple under a large bias and turns the slope of `q` at a
//! source's corner into the incoming one. Native shooting differences only
//! the free part and adds back the sources' exact outgoing rate `q′`; an
//! event-shooting traversal does the same through this record.

use super::{CurrentSources, SourceTimeSide};
use crate::Value;
use crate::numerics::integration::CompanionCoefficients;

/// The prescribed part of every winding's current over the step being
/// solved and the two accepted points before it.
#[derive(Debug, Clone, Default)]
pub(crate) struct PrescribedWindingCurrents {
    /// For each winding, the current sources whose currents it carries,
    /// with the sign each enters it by.
    weights: Vec<Vec<(usize, Value)>>,
    /// `q` and `q′` at the time the step being solved reaches.
    trial: Sample,
    /// `q` and `q′` at the last two accepted points, the latest first.
    history: [Sample; 2],
}

#[derive(Debug, Clone, Default)]
struct Sample {
    time: Value,
    side: SourceTimeSide,
    currents: Vec<Value>,
    rates: Vec<Value>,
}

impl PrescribedWindingCurrents {
    /// The record of `weights` from an accepted point at `time`, or `None`
    /// when no winding carries a source's current.
    pub(crate) fn starting(
        weights: Vec<Vec<(usize, Value)>>,
        sources: &CurrentSources,
        time: Value,
    ) -> Option<Self> {
        if weights.iter().all(Vec::is_empty) {
            return None;
        }
        let mut record = Self {
            weights,
            ..Self::default()
        };
        let start = record.sample(sources, time, SourceTimeSide::Published);
        record.trial = start.clone();
        record.history = [start.clone(), start];
        Some(record)
    }

    /// Whether winding `index` carries a source's current.
    pub(crate) fn prescribes(&self, index: usize) -> bool {
        self.weights.get(index).is_some_and(|row| !row.is_empty())
    }

    fn sample(&self, sources: &CurrentSources, time: Value, side: SourceTimeSide) -> Sample {
        let values: Vec<Value> = (0..sources.names.len())
            .map(|index| sources.value_at_time_on_side(index, time, side))
            .collect();
        let slopes: Vec<Value> = (0..sources.names.len())
            .map(|index| sources.right_derivative_at_time(index, time))
            .collect();
        let sum = |row: &Vec<(usize, Value)>, of: &[Value]| -> Value {
            row.iter()
                .map(|&(source, weight)| weight * of[source])
                .sum()
        };
        Sample {
            time,
            side,
            currents: self.weights.iter().map(|row| sum(row, &values)).collect(),
            rates: self.weights.iter().map(|row| sum(row, &slopes)).collect(),
        }
    }

    /// Evaluate the sources for the step that reaches `time`, on the side
    /// the step stamps them at.
    pub(crate) fn prepare(&mut self, sources: &CurrentSources, time: Value, side: SourceTimeSide) {
        if self.trial.time != time || self.trial.side != side {
            self.trial = self.sample(sources, time, side);
        }
    }

    /// Accept the point at `time`: the step just solved, whose clock a
    /// locked mesh may round to its own point.
    pub(crate) fn commit(&mut self, sources: &CurrentSources, time: Value) {
        let roundoff = 64.0 * Value::EPSILON * time.abs();
        let accepted = if (self.trial.time - time).abs() <= roundoff {
            self.trial.clone()
        } else {
            self.sample(sources, time, SourceTimeSide::Published)
        };
        let [latest, _] = std::mem::take(&mut self.history);
        self.history = [accepted, latest];
    }

    /// Winding `index`'s current samples, at the step's end and the two
    /// accepted points before it, with the prescribed part taken out.
    pub(crate) fn free(&self, index: usize, samples: [Value; 3]) -> [Value; 3] {
        let [present, previous, older] = samples;
        [
            present - self.trial.currents[index],
            previous - self.history[0].currents[index],
            older - self.history[1].currents[index],
        ]
    }

    /// The flux rate per henry the companion of `coeff` takes from winding
    /// `index`'s prescribed current: its exact outgoing rate at the step's
    /// end, and at the point before it where the formula carries the
    /// previous voltage.
    pub(crate) fn rate(&self, index: usize, coeff: &CompanionCoefficients) -> Value {
        let present = self.trial.rates[index];
        if coeff.coeff_i_n == 0.0 {
            present
        } else {
            present + coeff.coeff_i_n * self.history[0].rates[index]
        }
    }

    /// What the absolute companion row of winding `index` gains per henry:
    /// the exact rate in place of the companion's difference of the
    /// prescribed current.
    pub(crate) fn absolute_rate(
        &self,
        index: usize,
        dt: Value,
        coeff: &CompanionCoefficients,
    ) -> Value {
        self.rate(index, coeff)
            - coeff.inductor_charge_derivative_correction(
                1.0,
                dt,
                self.trial.currents[index],
                self.history[0].currents[index],
                self.history[1].currents[index],
            )
    }
}
