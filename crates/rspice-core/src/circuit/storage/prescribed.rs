//! The parts of windings' currents and capacitors' voltages that independent
//! sources prescribe.
//!
//! A winding in a cutset of current sources carries `I = P·x + q(t)`: the
//! free currents `x` of the loops it closes, and `q`, the sources' currents
//! its cutset sums. A capacitor in a loop of voltage sources holds
//! `V = P·x + q(t)` likewise: the free voltages `x` of the other capacitors
//! in the loop, and `q`, the sources' voltages around it. Differencing the
//! whole quantity, as the companion does, loses a small ripple under a large
//! bias and turns the slope of `q` at a source's corner into the incoming
//! one, so a winding's voltage and a capacitor's current at the corner are
//! those before it. Native shooting differences only the free part and adds
//! back the sources' exact outgoing rate `q′`; an event-shooting traversal
//! does the same through this record.

use super::{Capacitors, CurrentSources, SourceTimeSide, VoltageSources};
use crate::Value;
use crate::numerics::integration::CompanionCoefficients;

/// Independent sources whose waveforms a [`PrescribedParts`] sums.
pub(crate) trait PrescribingSources {
    /// Source `index`'s value at `time` on `side`, as the transient stamps it.
    fn value(&self, index: usize, time: Value, side: SourceTimeSide) -> Value;
    /// Source `index`'s slope leaving `time`.
    fn outgoing_rate(&self, index: usize, time: Value) -> Value;
}

impl PrescribingSources for CurrentSources {
    fn value(&self, index: usize, time: Value, side: SourceTimeSide) -> Value {
        self.value_at_time_on_side(index, time, side)
    }

    fn outgoing_rate(&self, index: usize, time: Value) -> Value {
        self.right_derivative_at_time(index, time)
    }
}

impl PrescribingSources for VoltageSources {
    fn value(&self, index: usize, time: Value, side: SourceTimeSide) -> Value {
        self.transient_value_at_on_side(index, time, side)
    }

    fn outgoing_rate(&self, index: usize, time: Value) -> Value {
        self.right_derivative_at_time(index, time)
    }
}

/// The prescribed part of every element's quantity over the step being
/// solved and the two accepted points before it.
#[derive(Debug, Clone, Default)]
pub(crate) struct PrescribedParts {
    /// For each element, the sources whose waveforms it carries, by their
    /// place in `sources`, with the sign each enters it by.
    weights: Vec<Vec<(usize, Value)>>,
    /// The sources any element carries.
    sources: Vec<usize>,
    /// `q` and `q′` at the time the step being solved reaches.
    trial: Sample,
    /// `q` and `q′` at the last two accepted points, the latest first.
    history: [Sample; 2],
}

#[derive(Debug, Clone, Default)]
struct Sample {
    time: Value,
    side: SourceTimeSide,
    values: Vec<Value>,
    rates: Vec<Value>,
}

impl PrescribedParts {
    /// The record of `weights`, each element's sources by their index in
    /// `all`, from an accepted point at `time`, or `None` when no element
    /// carries a source's waveform.
    pub(crate) fn starting(
        weights: Vec<Vec<(usize, Value)>>,
        all: &impl PrescribingSources,
        time: Value,
    ) -> Option<Self> {
        if weights.iter().all(Vec::is_empty) {
            return None;
        }
        let mut sources: Vec<usize> = weights
            .iter()
            .flatten()
            .map(|&(source, _)| source)
            .collect();
        sources.sort_unstable();
        sources.dedup();
        let weights = weights
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .filter_map(|(source, weight)| {
                        Some((sources.binary_search(&source).ok()?, weight))
                    })
                    .collect()
            })
            .collect();
        let mut record = Self {
            weights,
            sources,
            ..Self::default()
        };
        let start = record.sample(all, time, SourceTimeSide::Published);
        record.trial = start.clone();
        record.history = [start.clone(), start];
        Some(record)
    }

    /// Whether element `index` carries a source's waveform.
    pub(crate) fn prescribes(&self, index: usize) -> bool {
        self.weights.get(index).is_some_and(|row| !row.is_empty())
    }

    fn sample(&self, all: &impl PrescribingSources, time: Value, side: SourceTimeSide) -> Sample {
        let values: Vec<Value> = self
            .sources
            .iter()
            .map(|&index| all.value(index, time, side))
            .collect();
        let slopes: Vec<Value> = self
            .sources
            .iter()
            .map(|&index| all.outgoing_rate(index, time))
            .collect();
        let sum = |row: &Vec<(usize, Value)>, of: &[Value]| -> Value {
            row.iter()
                .map(|&(source, weight)| weight * of[source])
                .sum()
        };
        Sample {
            time,
            side,
            values: self.weights.iter().map(|row| sum(row, &values)).collect(),
            rates: self.weights.iter().map(|row| sum(row, &slopes)).collect(),
        }
    }

    /// Evaluate the sources for the step that reaches `time`, on the side
    /// the step stamps them at.
    pub(crate) fn prepare(
        &mut self,
        all: &impl PrescribingSources,
        time: Value,
        side: SourceTimeSide,
    ) {
        if self.trial.time != time || self.trial.side != side {
            self.trial = self.sample(all, time, side);
        }
    }

    /// Accept the point at `time`: the step just solved, whose clock a
    /// locked mesh may round to its own point.
    pub(crate) fn commit(&mut self, all: &impl PrescribingSources, time: Value) {
        let roundoff = 64.0 * Value::EPSILON * time.abs();
        let accepted = if (self.trial.time - time).abs() <= roundoff {
            self.trial.clone()
        } else {
            self.sample(all, time, SourceTimeSide::Published)
        };
        let [latest, _] = std::mem::take(&mut self.history);
        self.history = [accepted, latest];
    }

    /// Element `index`'s samples, at the step's end and the two accepted
    /// points before it, with the prescribed part taken out.
    pub(crate) fn free(&self, index: usize, samples: [Value; 3]) -> [Value; 3] {
        let [present, previous, older] = samples;
        [
            present - self.trial.values[index],
            previous - self.history[0].values[index],
            older - self.history[1].values[index],
        ]
    }

    /// The rate the companion of `coeff` takes from element `index`'s
    /// prescribed part: its exact outgoing rate at the step's end, and at the
    /// point before it where the formula carries the previous rate.
    pub(crate) fn rate(&self, index: usize, coeff: &CompanionCoefficients) -> Value {
        let present = self.trial.rates[index];
        if coeff.coeff_i_n == 0.0 {
            present
        } else {
            present + coeff.coeff_i_n * self.history[0].rates[index]
        }
    }

    /// What the absolute companion of element `index` gains per henry or
    /// farad: the exact rate in place of the companion's difference of the
    /// prescribed part.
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
                self.trial.values[index],
                self.history[0].values[index],
                self.history[1].values[index],
            )
    }
}

impl PrescribedParts {
    /// What the companion current of capacitor `index`, of `capacitance`,
    /// gains from the voltage sources prescribe across it.
    pub(crate) fn current(
        &self,
        index: usize,
        capacitance: Value,
        dt: Value,
        coeff: &CompanionCoefficients,
    ) -> Value {
        if self.prescribes(index) {
            capacitance * self.absolute_rate(index, dt, coeff)
        } else {
            0.0
        }
    }
}

impl crate::CircuitData {
    /// Evaluate the voltages sources prescribe across capacitors, if the
    /// circuit holds any, for the step that reaches `time` with its sources
    /// on `side`.
    pub(crate) fn prepare_prescribed_capacitor_voltages(
        &mut self,
        time: Value,
        side: SourceTimeSide,
    ) {
        if let Some(prescribed) = self.capacitors.prescribed.as_deref_mut() {
            prescribed.prepare(&self.voltage_sources, time, side);
        }
    }

    /// Accept the voltages sources prescribe across capacitors at `time`.
    pub(crate) fn commit_prescribed_capacitor_voltages(&mut self, time: Value) {
        if let Some(prescribed) = self.capacitors.prescribed.as_deref_mut() {
            prescribed.commit(&self.voltage_sources, time);
        }
    }
}

/// The source on an edge of [`capacitor_loop_sources`]'s forest, by its
/// index, and the sign its voltage drops across the edge by; `None` on a
/// capacitor's edge.
type SourceDrop = Option<(usize, Value)>;

/// For each capacitor, the independent voltage sources whose voltages it
/// holds and the sign each enters it by: those around the loop it closes
/// through voltage sources and other capacitors. A capacitor that closes no
/// such loop, or whose charge or current is kept another way (a capacitance
/// of zero, one that follows an expression, an initial condition held by a
/// branch of its own), holds none.
pub(crate) fn capacitor_loop_sources(
    capacitors: &Capacitors,
    sources: &VoltageSources,
    nodes: usize,
) -> Vec<Vec<(usize, Value)>> {
    let mut weights = vec![Vec::new(); capacitors.stamps.len()];
    if sources.names.is_empty() {
        return weights;
    }
    let mut roots: Vec<usize> = (0..=nodes).collect();
    fn root(roots: &mut [usize], mut node: usize) -> usize {
        while roots[node] != node {
            roots[node] = roots[roots[node]];
            node = roots[node];
        }
        node
    }
    // The forest's edges at each node: the node across, and the source
    // whose voltage the edge drops from this node to that one, if any.
    let mut adjacency: Vec<Vec<(usize, SourceDrop)>> = vec![Vec::new(); nodes + 1];
    let mut links = Vec::new();
    // Sources first, so that a capacitor beside one closes the loop and the
    // forest's capacitors are the free ones.
    let edges = sources
        .node_pos
        .iter()
        .zip(&sources.node_neg)
        .enumerate()
        .map(|(index, (&pos, &neg))| (pos, neg, Err(index)))
        .chain(
            capacitors
                .stamps
                .iter()
                .enumerate()
                .filter(|&(index, _)| {
                    capacitors.capacitances[index] != 0.0
                        && capacitors.value_expression(index).is_none()
                        && capacitors.ic_branch_indices[index].is_none()
                })
                .map(|(index, stamp)| (stamp.pp.row, stamp.nn.row, Ok(index))),
        );
    for (pos, neg, element) in edges {
        if pos == neg || pos > nodes || neg > nodes {
            continue;
        }
        let (a, b) = (root(&mut roots, pos), root(&mut roots, neg));
        if a != b {
            roots[a] = b;
            let source = element.err();
            adjacency[pos].push((neg, source.map(|index| (index, 1.0))));
            adjacency[neg].push((pos, source.map(|index| (index, -1.0))));
        } else if let Ok(capacitor) = element {
            links.push((capacitor, pos, neg));
        }
    }
    if links.is_empty() {
        return weights;
    }
    // Each node's parent in its tree, the source on the edge to it, and its
    // depth: `v(node) = v(parent) − weight·V_source`.
    let mut parent: Vec<Option<(usize, SourceDrop)>> = vec![None; nodes + 1];
    let mut depth = vec![usize::MAX; nodes + 1];
    for start in 0..=nodes {
        if depth[start] != usize::MAX {
            continue;
        }
        depth[start] = 0;
        let mut pending = vec![start];
        while let Some(node) = pending.pop() {
            for &(other, source) in &adjacency[node] {
                if depth[other] == usize::MAX {
                    depth[other] = depth[node] + 1;
                    // The edge drops `weight·V` from `node` to `other`, so
                    // `v(other) = v(node) − weight·V`.
                    parent[other] = Some((node, source));
                    pending.push(other);
                }
            }
        }
    }
    for (capacitor, pos, neg) in links {
        // `v(pos) − v(neg)`: up from each end to where their paths meet.
        let mut sums: Vec<(usize, Value)> = Vec::new();
        let mut add = |source: Option<(usize, Value)>, sign: Value| {
            if let Some((index, weight)) = source {
                match sums.iter_mut().find(|(other, _)| *other == index) {
                    Some((_, total)) => *total += sign * weight,
                    None => sums.push((index, sign * weight)),
                }
            }
        };
        let (mut a, mut b) = (pos, neg);
        while a != b {
            if depth[a] >= depth[b] {
                let Some((up, source)) = parent[a] else { break };
                // `v(a) = v(up) − weight·V`.
                add(source, -1.0);
                a = up;
            } else {
                let Some((up, source)) = parent[b] else { break };
                add(source, 1.0);
                b = up;
            }
        }
        sums.retain(|&(_, weight)| weight != 0.0);
        sums.sort_by_key(|&(index, _)| index);
        weights[capacitor] = sums;
    }
    weights
}
