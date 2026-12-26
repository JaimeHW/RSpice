//! Operating points of circuits whose logic drives its own inputs.
//!
//! A Schmitt trigger or a gate has one of two levels, and Newton's method
//! cannot choose between them where each changes what the inputs ask for: it
//! goes from one to the other without end. So where a solve fails, each such
//! device is held at a level, the rest of the circuit is solved, and the first
//! device whose inputs then ask for its other level takes it, one at a time as
//! devices of unequal delays would. This ends in levels every device asks for,
//! which is an operating point, or in levels it has been through. Then the
//! circuit has none on this way: it oscillates, as a comparator that charges
//! the capacitor at its own input does. A transient starts there, the held
//! devices following their inputs from time zero, and any other analysis is
//! told which device keeps switching.

use std::collections::HashSet;

use super::{Engine, SimulationError};
use crate::{
    CircuitData, Value, abort_signal::AbortSignal, solver::StaticMatrix, xspice::AnalysisType,
};

/// Where a walk through the levels of a circuit's logic ends.
pub(in crate::engine) enum LogicLevels {
    /// Every device has the level its inputs ask for.
    Settled(Vec<Value>),
    /// The levels come back to ones they had, at this solution.
    Oscillating {
        solution: Vec<Value>,
        /// A device that keeps switching.
        instance: String,
    },
}

impl CircuitData {
    /// Let every logic device follow its inputs in an operating point again.
    pub(in crate::engine) fn release_logic_levels(&mut self) {
        for index in 0..self.xspice_instances.len() {
            if self.xspice_instances[index].held_level().is_some() {
                self.xspice_instances[index].make_mut().hold_level(None);
            }
        }
    }
}

impl Engine {
    /// Find the levels of the logic in `circuit` with `solve`, which failed
    /// while each device followed its inputs. None where the circuit has no
    /// such device, or where a solve at held levels fails too.
    pub(in crate::engine) fn walk_logic_levels(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        analysis: AnalysisType,
        abort: &dyn AbortSignal,
        mut solve: impl FnMut(
            &mut CircuitData,
            &mut StaticMatrix,
        ) -> Result<Vec<Value>, SimulationError>,
    ) -> Result<Option<LogicLevels>, SimulationError> {
        let (devices, mut levels): (Vec<usize>, Vec<Value>) = circuit
            .xspice_instances
            .iter()
            .enumerate()
            .filter_map(|(index, instance)| Some((index, instance.asked_level()?)))
            .unzip();
        if devices.is_empty() {
            return Ok(None);
        }
        let mut been_through = HashSet::new();
        loop {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for (&index, &level) in devices.iter().zip(&levels) {
                circuit.xspice_instances[index]
                    .make_mut()
                    .hold_level(Some(level));
            }
            let solution = match solve(circuit, matrix) {
                Ok(solution) => solution,
                Err(error) if error.is_stopped() => return Err(error),
                Err(error) => {
                    log::debug!("No solution with the logic held at a level: {error}");
                    circuit.release_logic_levels();
                    return Ok(None);
                }
            };
            circuit.evaluate_xspice_operating_point_load(0.0, &solution, analysis);
            let switching = devices.iter().zip(&levels).position(|(&index, &level)| {
                circuit.xspice_instances[index]
                    .asked_level()
                    .is_some_and(|asked| asked != level)
            });
            let Some(switching) = switching else {
                circuit.release_logic_levels();
                return Ok(Some(LogicLevels::Settled(solution)));
            };
            let instance = &circuit.xspice_instances[devices[switching]];
            let state: Vec<u64> = levels.iter().map(|level| level.to_bits()).collect();
            if !been_through.insert(state) {
                return Ok(Some(LogicLevels::Oscillating {
                    solution,
                    instance: instance.name.clone(),
                }));
            }
            levels[switching] = instance.asked_level().unwrap_or(levels[switching]);
        }
    }

    /// The operating point of a circuit whose logic would not settle in the
    /// solve that ended in `error`.
    pub(in crate::engine) fn solve_with_logic_levels(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        error: SimulationError,
        abort: &dyn AbortSignal,
        solve: impl FnMut(&mut CircuitData, &mut StaticMatrix) -> Result<Vec<Value>, SimulationError>,
    ) -> Result<Vec<Value>, SimulationError> {
        if !Self::is_recoverable_startup_error(&error) {
            return Err(error);
        }
        match self.walk_logic_levels(circuit, matrix, AnalysisType::DcOp, abort, solve)? {
            None => Err(error),
            Some(LogicLevels::Settled(solution)) => Ok(solution),
            Some(LogicLevels::Oscillating { instance, .. }) => {
                circuit.release_logic_levels();
                Err(SimulationError::Circuit(format!(
                    "The circuit has no operating point. The input of {instance} asks for its \
                     other output level at either level, so the circuit oscillates. A transient \
                     analysis runs it. A logic device given IC=0 or IC=1 holds its output \
                     through the operating point."
                )))
            }
        }
    }
}
