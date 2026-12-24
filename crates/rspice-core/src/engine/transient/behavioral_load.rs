//! What [`NetworkLoad`] knows of behavioral sources: the rows that take the
//! value of each, the unknowns its expression reads, and what one evaluation
//! at an iterate gives. The sources it serves are compiled functions of the
//! unknowns and the time alone, so there is nothing else to them.

use std::ops::Range;

use super::load_rows::LEAVES;
use super::network_load::NEGATED;
use super::*;
use crate::circuit::CircuitData;
use crate::device::behavioral::LinearizationTolerances;
use crate::solver::StaticMatrix;

/// Where a source is connected.
struct Place {
    /// The row its value enters and the row it leaves. The equation of a
    /// voltage source's branch takes the voltage; a current leaves one node
    /// and enters another.
    enters: Option<usize>,
    leaves: Option<usize>,
    /// Which of the inputs are its own.
    inputs: Range<usize>,
}

/// The behavioral sources of a circuit: the voltage sources, then the current
/// sources, wherever this file or the load lists them.
pub(super) struct BehavioralPlaces {
    places: Vec<Place>,
    /// The unknowns the expressions read, each source's together. A slope is
    /// kept for each.
    inputs: Vec<usize>,
    tolerances: LinearizationTolerances,
}

impl BehavioralPlaces {
    pub(super) fn of(engine: &Engine, circuit: &CircuitData) -> Self {
        let sources = &circuit.behavioral_sources;
        let mut inputs = Vec::new();
        let mut place = |enters, leaves, reads: &mut dyn Iterator<Item = usize>| {
            let first = inputs.len();
            inputs.extend(reads);
            Place {
                enters,
                leaves,
                inputs: first..inputs.len(),
            }
        };
        let mut places = Vec::with_capacity(sources.len());
        for source in &sources.voltage_sources {
            let branch = circuit.num_nodes() + source.branch_ordinal - 1;
            places.push(place(
                Some(branch),
                None,
                &mut source.bound_solution_indices(),
            ));
        }
        for source in &sources.current_sources {
            // A current back into its own node carries nothing out of it.
            let [leaves, enters] = if source.node_pos == source.node_neg {
                [None; 2]
            } else {
                [source.node_pos, source.node_neg].map(|node| node.checked_sub(1))
            };
            places.push(place(enters, leaves, &mut source.bound_solution_indices()));
        }
        Self {
            places,
            inputs,
            tolerances: LinearizationTolerances {
                relative: engine.voltage_reltol(),
                voltage: engine.voltage_abstol(),
                current: engine.current_abstol(),
            },
        }
    }

    /// The number of sources, and so of their values.
    pub(super) fn len(&self) -> usize {
        self.places.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The number of slopes of all sources.
    pub(super) fn slopes(&self) -> usize {
        self.inputs.len()
    }

    /// Stamp the constant part of every voltage source's equations: its
    /// voltage in its own row and its current in the rows of its nodes.
    pub(super) fn stamp_incidence(circuit: &CircuitData, matrix: &mut StaticMatrix) {
        for source in &circuit.behavioral_sources.voltage_sources {
            let branch = circuit.num_nodes() + source.branch_ordinal - 1;
            for (node, sign) in [(source.node_pos, 1.0), (source.node_neg, -1.0)] {
                if node > 0 {
                    matrix.add(branch, node - 1, sign);
                    matrix.add(node - 1, branch, sign);
                }
            }
        }
    }

    /// Have the rows of each source take its value, which is kept at `first`
    /// and on.
    pub(super) fn add_terms(&self, row_terms: &mut [Vec<u32>], first: usize) {
        for (value, place) in (first as u32..).zip(&self.places) {
            if let Some(row) = place.leaves {
                row_terms[row].push(value | LEAVES);
            }
            if let Some(row) = place.enters {
                row_terms[row].push(value);
            }
        }
    }

    /// Have the matrix values the slopes fall on take them. They are kept at
    /// `first` and on. None where `matrix` has no place for one.
    pub(super) fn add_entries(
        &self,
        matrix: &StaticMatrix,
        first: usize,
        entries: &mut Vec<(u32, u32)>,
    ) -> Option<()> {
        for place in &self.places {
            for input in place.inputs.clone() {
                let slope = (first + input) as u32;
                for (row, sign) in [(place.leaves, 0), (place.enters, NEGATED)] {
                    if let Some(row) = row {
                        let offset = matrix.get_index(row, self.inputs[input])?.0 as u32;
                        entries.push((offset, slope | sign));
                    }
                }
            }
        }
        Some(())
    }

    /// The sum of the products of `source`'s `slopes`, of which these are all
    /// sources', and its inputs, and that of their magnitudes.
    pub(super) fn products(
        &self,
        source: usize,
        slopes: &[Value],
        solution: &[Value],
    ) -> (Value, Value) {
        let (mut product, mut gross) = (0.0, 0.0);
        for input in self.places[source].inputs.clone() {
            let term = slopes[input] * solution[self.inputs[input]];
            product += term;
            gross += term.abs();
        }
        (product, gross)
    }

    /// Linearize every source at `solution` and `time`, into its value and
    /// slopes. Where they stand linearized at the iterate this one was solved
    /// from, `judged`, the answer is whether they foretold their values here.
    pub(super) fn evaluate(
        &self,
        circuit: &mut CircuitData,
        solution: &[Value],
        time: Value,
        judged: bool,
        values: &mut [Value],
        slopes: &mut [Value],
    ) -> Result<bool, SimulationError> {
        if self.is_empty() {
            return Ok(true);
        }
        let judged = judged.then_some(self.tolerances);
        Ok(circuit.linearize_behavioral_sources(solution, time, judged, values, slopes)?)
    }
}
