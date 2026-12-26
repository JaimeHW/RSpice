//! The signal-activity step limit: how far a transistor's terminals may move
//! in one step.
//!
//! It complements the polynomial charge LTE, which estimates error from
//! divided differences of sampled charges and is therefore blind to curvature
//! lying entirely between samples (see
//! [`crate::constants::DEVICE_ACTIVITY_STEP_BOUND`]).

use super::*;

/// The share of the voltage between two terminals of a transistor by which
/// that voltage may change in one step, once the share is more than the bound
/// in volts.
///
/// A transistor's currents and charges follow powers of the voltage between
/// its terminals, so what a step may change without losing their curvature
/// grows with that voltage: over 8 % of it a junction's capacitance changes by
/// 4 %. The bound in volts is what a gate or a base needs. Held to it, a drain
/// that falls from 400 V takes a thousand steps where the first volts change
/// nothing in the device.
const RELATIVE_BOUND: Value = 0.08;

/// The terminals of the transistors the activity limit watches.
pub(super) struct ActivityTerminals {
    /// The solution index of every solved terminal, once, in rising order.
    solved: Vec<usize>,
    /// Every transistor's terminals, one transistor after the other.
    terminals: Vec<Terminal>,
    /// Where each transistor's terminals end in `terminals`.
    ends: Vec<usize>,
}

/// A terminal of a watched transistor.
#[derive(Clone, Copy)]
struct Terminal {
    /// Its solution index; `None` on ground.
    index: Option<usize>,
    /// Whether the circuit's dynamics move it. Ground does not move, and an
    /// ideal source sets its node's voltage without an error of integration.
    solved: bool,
}

impl ActivityTerminals {
    /// The terminals `policy` watches in `circuit`. Its topology does not
    /// change during an analysis, so the step loop need not find them again.
    pub(super) fn new(
        circuit: &crate::circuit::CircuitData,
        excluded_solution_indices: &[bool],
        policy: TimestepPolicy,
    ) -> Self {
        let mut included = vec![false; excluded_solution_indices.len()];
        let mut terminals = Vec::new();
        let mut ends = Vec::new();
        let mut include = |nodes: &[crate::NodeId]| {
            for node in nodes {
                let index = node.checked_sub(1);
                let solved =
                    index.is_some_and(|index| excluded_solution_indices.get(index) == Some(&false));
                if let Some(slot) = index.and_then(|index| included.get_mut(index)) {
                    *slot |= solved;
                }
                terminals.push(Terminal { index, solved });
            }
            ends.push(terminals.len());
        };

        // The ngspice policy leaves every other transistor to its own
        // truncation and Newton-failure cuts, the limits its references were
        // made with. A bipolar latch keeps the bound: its regeneration turns
        // a truncation estimate a fraction of a percent from ngspice's
        // acceptance threshold into a whole step of difference on the edge.
        if policy == TimestepPolicy::Ngspice {
            circuit.visit_bipolar_transistor_terminals(&mut include);
        } else {
            circuit.visit_transistor_terminals(&mut include);
        }

        let solved = included
            .into_iter()
            .enumerate()
            .filter_map(|(index, include)| include.then_some(index))
            .collect();
        Self {
            solved,
            terminals,
            ends,
        }
    }

    /// The solution indices of the solved terminals.
    #[cfg(test)]
    pub(super) fn solved(&self) -> &[usize] {
        &self.solved
    }

    /// The step in which no transistor moves further than the bound allows,
    /// scaled down from the step `dt` that leads from `accepted` to
    /// `candidate`. `None` when `dt` keeps to the bound.
    ///
    /// No solved terminal may move more than `bound` volts. A transistor with
    /// more voltage across two of its terminals than [`RELATIVE_BOUND`] turns
    /// into `bound` is held to the change between its terminals instead, where
    /// that allows it a longer step: the change of each voltage may be `bound`
    /// or that share of the voltage, whichever is more.
    pub(super) fn step_limit(
        &self,
        accepted: &[Value],
        candidate: &[Value],
        dt: Value,
        bound: Value,
    ) -> Option<Value> {
        if !(bound.is_finite() && bound > 0.0 && dt.is_finite() && dt > 0.0) {
            return None;
        }
        let at = |solution: &[Value], index: usize| solution.get(index).copied().unwrap_or(0.0);
        let largest = |change: Value, other: Value| {
            if other.is_finite() && other > change {
                other
            } else {
                change
            }
        };

        let moved = |index: usize| (at(candidate, index) - at(accepted, index)).abs();
        let furthest = self
            .solved
            .iter()
            .fold(0.0, |change, &index| largest(change, moved(index)));
        if furthest <= bound {
            return None;
        }

        let mut start = 0;
        let mut change: Value = 0.0;
        for &end in &self.ends {
            let terminals = &self.terminals[start..end];
            start = end;
            let own = terminals
                .iter()
                .filter(|terminal| terminal.solved)
                .filter_map(|terminal| terminal.index)
                .fold(0.0, |change, index| largest(change, moved(index)));
            // A transistor that asks for no more than another needs no look
            // at the voltages between its terminals.
            if own <= change.max(bound) {
                continue;
            }
            let voltage = |solution: &[Value], terminal: Terminal| {
                terminal.index.map_or(0.0, |index| at(solution, index))
            };
            let between = Self::change_between(terminals, bound, |one, other| {
                (
                    voltage(accepted, one) - voltage(accepted, other),
                    voltage(candidate, one) - voltage(candidate, other),
                )
            });
            change = largest(change, between.map_or(own, |between| own.min(between)));
        }
        (change > bound).then(|| dt * bound / change)
    }

    /// The largest change of a voltage between two of `terminals`, each scaled
    /// to the `bound` it would be if the voltage's share did not exceed it.
    /// `None` when no voltage has a share above `bound`, and when a voltage is
    /// not a number. `voltages` gives the voltage between two terminals before
    /// and after the step.
    fn change_between(
        terminals: &[Terminal],
        bound: Value,
        voltages: impl Fn(Terminal, Terminal) -> (Value, Value),
    ) -> Option<Value> {
        let mut has_share = false;
        let mut change: Value = 0.0;
        for (position, &one) in terminals.iter().enumerate() {
            for &other in &terminals[position + 1..] {
                if !(one.solved || other.solved) {
                    continue;
                }
                let (before, after) = voltages(one, other);
                let moved = (after - before).abs();
                if !moved.is_finite() {
                    return None;
                }
                // A voltage that turns passes through zero on the way.
                let least = if before * after > 0.0 {
                    before.abs().min(after.abs())
                } else {
                    0.0
                };
                let share = RELATIVE_BOUND * least;
                has_share |= share > bound;
                change = change.max(if share > bound {
                    moved * bound / share
                } else {
                    moved
                });
            }
        }
        has_share.then_some(change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUND: Value = crate::constants::DEVICE_ACTIVITY_STEP_BOUND;

    /// The limit on a 1 ns step for one NMOS with its drain, gate and source
    /// on the first three nodes and its bulk on its source.
    fn limit(excluded: [bool; 3], accepted: [Value; 3], candidate: [Value; 3]) -> Option<Value> {
        let mut circuit = crate::circuit::CircuitData::new();
        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "M1".to_string(),
            1,
            2,
            3,
            3,
        ));
        ActivityTerminals::new(&circuit, &excluded, TimestepPolicy::Native)
            .step_limit(&accepted, &candidate, 1.0e-9, BOUND)
    }

    #[test]
    fn a_terminal_an_ideal_source_holds_does_not_limit_the_step() {
        let accepted = [0.0; 3];
        let gate_moves = [0.0, 1.0, 0.0];
        assert_eq!(
            limit([false; 3], accepted, gate_moves),
            Some(1.0e-9 * BOUND)
        );
        assert_eq!(limit([false, true, false], accepted, gate_moves), None);
        assert_eq!(
            limit([false, true, false], accepted, [1.0, 1.0, 0.0]),
            Some(1.0e-9 * BOUND)
        );
    }

    #[test]
    fn a_transistor_without_a_high_voltage_keeps_the_bound_in_volts() {
        // 8 % of 5 V is the bound itself. The terminals that rise together
        // change no voltage between them, and the bound holds all the same.
        for rise in [0.5, 0.7, 1.1] {
            assert_eq!(
                limit([false; 3], [4.9, 3.0, 0.0], [4.9 - rise, 3.0, 0.0]),
                Some(1.0e-9 * BOUND / (4.9 - (4.9 - rise))),
            );
            assert_eq!(
                limit([false; 3], [0.0; 3], [rise; 3]),
                Some(1.0e-9 * BOUND / rise)
            );
        }
    }

    #[test]
    fn a_drain_at_a_high_voltage_may_move_by_a_share_of_it() {
        // 8 % of the 370 V left is 29.6 V.
        let near = |limit: Option<Value>, expected: Value| {
            let limit = limit.expect("the step is limited");
            assert!((limit / expected - 1.0).abs() < 1e-12, "{limit:e}");
        };
        assert_eq!(
            limit([false; 3], [390.0, 0.0, 0.0], [370.0, 0.0, 0.0]),
            None
        );
        near(
            limit([false; 3], [429.2, 0.0, 0.0], [370.0, 0.0, 0.0]),
            0.5e-9,
        );
        // The gate moves the channel: its own voltage to the source counts.
        near(
            limit([false; 3], [390.0, 2.0, 0.0], [370.0, 2.8, 0.0]),
            0.5e-9,
        );
        // Near the end of its fall the drain is back at the bound in volts.
        near(
            limit([false; 3], [10.0, 0.0, 0.0], [2.0, 0.0, 0.0]),
            1.0e-9 * BOUND / 8.0,
        );
        // A voltage that turns over has been at zero.
        near(
            limit([false; 3], [50.0, 0.0, 0.0], [-50.0, 0.0, 0.0]),
            1.0e-9 * BOUND / 100.0,
        );
    }

    #[test]
    fn a_transistor_that_floats_to_a_high_voltage_is_held_to_its_own_voltages() {
        // Source and gate ride from 0 V to 20 V below a drain at 400 V, with
        // 10 V between them all the way.
        let step = |gate: Value| {
            limit(
                [true, false, false],
                [400.0, 10.0, 0.0],
                [400.0, gate, 20.0],
            )
        };
        assert_eq!(step(30.0), None);
        // The gate falls behind by 1.6 V where 0.672 V is allowed.
        let limited = step(28.4).expect("the gate's own voltage limits the step");
        assert!((limited / (1.0e-9 * 0.672 / 1.6) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn one_transistor_at_a_low_voltage_keeps_a_high_voltage_step_short() {
        let mut circuit = crate::circuit::CircuitData::new();
        for (name, drain, gate) in [("M1", 1, 2), ("M2", 3, 2)] {
            circuit.mosfets.add(crate::device::Mosfet::new_nmos(
                name.to_string(),
                drain,
                gate,
                0,
                0,
            ));
        }
        let terminals = ActivityTerminals::new(&circuit, &[false; 3], TimestepPolicy::Native);
        let limit = |low: Value| {
            terminals.step_limit(&[390.0, 0.0, 3.3], &[370.0, 0.0, 3.3 - low], 1.0e-9, BOUND)
        };
        assert_eq!(limit(0.3), None);
        assert_eq!(limit(0.8), Some(1.0e-9 * BOUND / (3.3 - (3.3 - 0.8))));
    }
}
