//! Operating points of a circuit whose Verilog-A modules read other instances
//! with `$simprobe`.
//!
//! A call returns a value rather than an unknown of the solve, so the point is
//! solved, the values are read from it, and it is solved again from there until
//! they stand still. What the call returns is then the value at this very
//! point. A module that only watches costs one more short solve; one that
//! drives the circuit with what it reads takes as many as the loop needs.

use super::{Engine, SimulationError};
use crate::Value;
use crate::circuit::CircuitData;
use crate::solver::StaticMatrix;

/// How close to 1 the shrinking of a value's changes is taken to be at most.
/// Rounding makes the last changes shrink at any rate, and at a rate of 1 the
/// distance left would be without end.
const SLOWEST_APPROACH: Value = 0.999;

impl Engine {
    /// Solve the operating point `solution` again until what each `$simprobe`
    /// returned during the solve is what it reads at the point. `solve` gives
    /// the point from an earlier solution.
    pub(in crate::engine) fn settle_simprobes(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &mut Vec<Value>,
        mut solve: impl FnMut(
            &mut CircuitData,
            &mut StaticMatrix,
            &[Value],
        ) -> Result<Vec<Value>, SimulationError>,
    ) -> Result<(), SimulationError> {
        if !circuit.has_simprobes() {
            return Ok(());
        }
        let mut held = circuit.held_simprobes();
        let mut last_change = vec![Value::INFINITY; held.len()];
        let mut restless = 0;
        for _ in 0..self.config.max_iterations.max(2) {
            self.try_observe_dc_operating_point(circuit, matrix, solution)?;
            let read = circuit
                .simprobes_at_operating_point(solution)
                .map_err(SimulationError::Circuit)?;
            let mut furthest = None;
            for (index, (&new, &old)) in read.iter().zip(&held).enumerate() {
                let change = (new - old).abs();
                // A loop with a gain near 1 creeps: its changes are small long
                // before it is there. What is left is the sum of the changes
                // to come, a geometric series.
                let ratio = change / last_change[index];
                let left = if ratio < 1.0 {
                    change / (1.0 - ratio.min(SLOWEST_APPROACH))
                } else {
                    change
                };
                last_change[index] = change;
                let tolerance =
                    self.voltage_reltol() * new.abs().max(old.abs()) + self.current_abstol();
                let excess = left / tolerance;
                if excess > 1.0 && furthest.is_none_or(|(_, most)| excess > most) {
                    furthest = Some((index, excess));
                }
            }
            let Some((index, _)) = furthest else {
                return Ok(());
            };
            restless = index;
            circuit.set_simprobes(&read);
            held = read;
            *solution = solve(circuit, matrix, solution)?;
        }
        Err(SimulationError::Circuit(format!(
            "{} does not come to rest at an operating point: the value it reads feeds back on \
             itself, and it was still changing by {:.3e} at {:.6e}",
            circuit.simprobes()[restless].call,
            last_change[restless],
            held[restless],
        )))
    }
}
