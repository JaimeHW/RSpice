//! Trapezoidal integration of a mode with x = ωh advances by 2 atan(x/2)
//! radians. It can keep the amplitude exactly while losing x³/12 per step.
//! Limiting the observed turn to 0.04 radians bounds this relative frequency
//! error near 1.33e-4 on a resolved sinusoid. The charge and flux estimates
//! still control the step where they ask for more accuracy.

use crate::{Value, circuit::CircuitData, solver::StaticMatrix};

const MAX_TURN: Value = 0.04;

/// The angle between the last two increments of the storage state, with
/// voltage weighted by sqrt(C) and current by sqrt(L). An undamped mode
/// traces a circle in these coordinates. Taking differences removes any DC
/// bias. A straight ramp or a single exponential has zero turn.
#[derive(Default)]
struct Turn {
    older: Value,
    newer: Value,
    dot: Value,
    resolved: bool,
}

impl Turn {
    fn from_samples(
        samples: impl Iterator<Item = (Value, Value, Value, Value, Value)> + Clone,
    ) -> Self {
        let mut turn = Self::default();
        for (weight, a, b, c, tolerance) in samples.clone() {
            turn.add(weight, a, b, c, tolerance);
        }
        if turn.resolved && (!turn.older.is_normal() || !turn.newer.is_normal()) {
            return Self::rescaled(samples);
        }
        turn
    }

    // A common power of two cancels out of the angle and speed ratio.
    // Keep it separate until after multiplication so even a weighted
    // increment outside the f64 range contributes to the direction.
    #[cold]
    fn rescaled(
        samples: impl Iterator<Item = (Value, Value, Value, Value, Value)> + Clone,
    ) -> Self {
        let chords = samples.map(|(weight, a, b, c, _)| {
            let (mut u, mut v) = (b - a, c - b);
            let (scale, mut exponent) = libm::frexp(weight);
            if !u.is_finite() || !v.is_finite() {
                u = b * 0.5 - a * 0.5;
                v = c * 0.5 - b * 0.5;
                exponent += 1;
            }
            let (_, shift) = libm::frexp(u.abs().max(v.abs()));
            (
                libm::scalbn(u, -shift) * scale,
                libm::scalbn(v, -shift) * scale,
                exponent + shift,
            )
        });
        let Some(common) = chords
            .clone()
            .filter_map(|(u, v, exponent)| (u != 0. || v != 0.).then_some(exponent))
            .max()
        else {
            return Self::default();
        };
        let mut turn = Self {
            resolved: true,
            ..Self::default()
        };
        for (u, v, exponent) in chords {
            turn.accumulate(
                libm::scalbn(u, exponent - common),
                libm::scalbn(v, exponent - common),
            );
        }
        turn
    }

    #[inline]
    fn add(&mut self, scale: Value, a: Value, b: Value, c: Value, tolerance: Value) {
        let (u, v) = (b - a, c - b);
        self.resolved |= u.abs().max(v.abs()) > tolerance;
        self.accumulate(scale * u, scale * v);
    }

    #[inline]
    fn accumulate(&mut self, u: Value, v: Value) {
        self.older += u * u;
        self.newer += v * v;
        self.dot += u * v;
    }

    fn step(self, previous: Value, current: Value, max_turn: Value) -> Option<Value> {
        if !self.resolved || self.dot <= 0.0 || self.older <= 0.0 || self.newer <= 0.0 {
            return None;
        }
        // A corner, a discontinuity or a rapidly settling mode can change
        // speed abruptly. Use charge LTE alone until the two chords have
        // comparable speeds. This also prevents chasing roundoff on a tail.
        let speed_ratio_squared = (self.newer / self.older) * (previous / current).powi(2);
        if !(0.25..=4.0).contains(&speed_ratio_squared) {
            return None;
        }
        let sine_squared = 1.0 - (self.dot / self.older) * (self.dot / self.newer);
        if sine_squared <= 0.0 {
            return None;
        }
        // The chords are centered (previous + current)/2 apart. sin(angle)
        // is sufficient at small angles and softens a sharp turn. A large
        // change may only limit the next step, never invalidate this one.
        let width = (0.5 * max_turn) * (previous + current) / sine_squared.sqrt();
        (width.is_finite() && width > 0.0).then_some(width)
    }
}

/// An independent storage component has its own angle. Otherwise a large
/// ramp in another component could hide the rotation of a small oscillator.
#[derive(Default)]
struct Group {
    caps: Vec<(usize, Value)>,
    windings: Vec<(usize, Value)>,
}

pub(super) struct Groups {
    groups: Vec<Group>,
    max_turn: Value,
    voltage_tolerance: Value,
    current_tolerance: Value,
}

impl Groups {
    pub(super) fn new(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        relative: Value,
        voltage_tolerance: Value,
        current_tolerance: Value,
    ) -> Option<Self> {
        let caps = &circuit.capacitors;
        let windings = &circuit.inductors;
        if caps.is_empty() || windings.is_empty() {
            return None;
        }
        // The structural pattern includes branch equations and dependent
        // sources, even when their present coefficient is zero. Ground has
        // no equation and therefore does not join unrelated circuits.
        fn root(parents: &mut [usize], mut row: usize) -> usize {
            while parents[row] != row {
                parents[row] = parents[parents[row]];
                row = parents[row];
            }
            row
        }
        let mut parents: Vec<_> = (0..matrix.nrows).collect();
        for (row, column) in matrix.stored_positions() {
            if row != column {
                let a = root(&mut parents, row);
                let b = root(&mut parents, column);
                parents[a] = b;
            }
        }
        let mut ids = vec![usize::MAX; matrix.nrows];
        let mut groups = Vec::<Group>::new();
        for (n, &inductance) in windings.inductances.iter().enumerate() {
            let node = windings.node_pos[n].max(windings.node_neg[n]);
            if node == 0 || inductance <= 0.0 || !inductance.is_finite() {
                continue;
            }
            let id = &mut ids[root(&mut parents, node - 1)];
            if *id == usize::MAX {
                *id = groups.len();
                groups.push(Group::default());
            }
            groups[*id].windings.push((n, inductance.sqrt()));
        }
        // The activity limiter's terminal list is policy-dependent and
        // omits switches and diodes. Classify the actual load here once,
        // leaving nonlinear components on their own device truncation.
        let mut exclude = |node: usize| {
            if let Some(row) = node.checked_sub(1) {
                ids[root(&mut parents, row)] = usize::MAX;
            }
        };
        circuit.visit_transistor_terminals(&mut |nodes: &[usize]| {
            nodes.iter().copied().for_each(&mut exclude);
        });
        for diode in &circuit.diodes.devices {
            exclude(diode.node_anode);
            exclude(diode.node_cathode);
        }
        for switch in &circuit.vswitches {
            exclude(switch.node_pos);
            exclude(switch.node_neg);
        }
        for switch in &circuit.iswitches {
            exclude(switch.node_pos);
            exclude(switch.node_neg);
        }
        for switch in &circuit.generic_switches {
            exclude(switch.node_pos);
            exclude(switch.node_neg);
        }
        for (n, &capacitance) in caps.capacitances.iter().enumerate() {
            let node = caps.stamps[n].pp.row.max(caps.stamps[n].nn.row);
            if node == 0
                || capacitance <= 0.0
                || !capacitance.is_finite()
                || caps.value_expressions.get(n).is_some_and(Option::is_some)
            {
                continue;
            }
            if let Some(group) = groups.get_mut(ids[root(&mut parents, node - 1)]) {
                group.caps.push((n, capacitance.sqrt()));
            }
        }
        groups.retain(|group| !group.caps.is_empty());
        // Trapezoidal frequency error is quadratic in the turn. Tightening
        // RELTOL therefore tightens the phase budget as sqrt(RELTOL).
        let max_turn = MAX_TURN.min(0.9 * relative.sqrt().sqrt());
        (!groups.is_empty()).then_some(Self {
            groups,
            max_turn,
            voltage_tolerance,
            current_tolerance,
        })
    }

    pub(super) fn limit(
        &self,
        circuit: &CircuitData,
        previous: Value,
        current: Value,
    ) -> Option<Value> {
        let caps = &circuit.capacitors;
        let windings = &circuit.inductors;
        self.groups
            .iter()
            .filter_map(|group| {
                let voltages = group.caps.iter().map(|&(n, weight)| {
                    (
                        weight,
                        caps.v_prev_prev_prev[n],
                        caps.v_prev_prev[n],
                        caps.v_prev[n],
                        self.voltage_tolerance,
                    )
                });
                let currents = group.windings.iter().map(|&(n, weight)| {
                    (
                        weight,
                        windings.i_prev_prev_prev[n],
                        windings.i_prev_prev[n],
                        windings.i_prev[n],
                        self.current_tolerance,
                    )
                });
                let turn = Turn::from_samples(voltages.chain(currents));
                turn.step(previous, current, self.max_turn)
            })
            .reduce(Value::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_diodes_and_switches_keep_the_device_step_controller() {
        let engine = crate::Engine::default();
        for (load, active) in [
            ("D1 a 0 dm", false),
            ("S1 a 0 ctrl 0 sm", false),
            ("D1 b 0 dm", true),
            ("S1 b 0 ctrl 0 sm", true),
        ] {
            let deck = crate::Netlist::parse(&format!(
                "LC phase eligibility\nL1 a 0 1m\nC1 a 0 1n\nV1 ctrl 0 1\nR1 b 0 1k\n\
                 {load}\n.model dm D\n.model sm SW(Ron=1 Roff=1meg Vt=.5)\n.end\n"
            ))
            .unwrap();
            let circuit = engine.build_circuit(&deck).unwrap();
            let matrix = engine.build_matrix(&circuit).unwrap();
            let groups = Groups::new(&circuit, &matrix, 1e-3, 1e-6, 1e-12);
            assert_eq!(groups.is_some(), active, "{load}");
        }
    }

    #[test]
    fn a_common_energy_scale_does_not_change_the_turn() {
        let width = |weight, size: f64| {
            let samples = [
                (weight, 0., size, 2. * size, 0.),
                (weight, 0., 0., size, 0.),
            ];
            Turn::from_samples(samples.into_iter())
                .step(1., 1., MAX_TURN)
                .unwrap()
        };
        let reference = width(1., 1.);
        for (weight, size) in [(1e150, 1e200), (1e-150, 1e-200), (1., 1e-160)] {
            assert!((width(weight, size) / reference - 1.).abs() < 1e-12);
        }
    }

    #[test]
    fn straight_motion_and_unresolved_changes_need_no_phase_limit() {
        let mut straight = Turn::default();
        straight.add(2.0, 1.0, 0.5, 0.25, 1e-6);
        straight.add(4.0, 10.0, 11.0, 11.5, 1e-6);
        assert!(straight.step(1.0, 1.0, MAX_TURN).is_none());
        let mut quiet = Turn::default();
        quiet.add(1.0, 0.0, 1e-9, 1.5e-9, 1e-6);
        quiet.add(1.0, 0.0, 0.0, 1e-9, 1e-6);
        assert!(quiet.step(1.0, 1.0, MAX_TURN).is_none());
    }

    #[test]
    fn unequally_spaced_samples_of_a_biased_mode_recover_the_rate() {
        let mut turn = Turn::default();
        let [a, b, c] = [0.7_f64, 0.72, 0.76];
        turn.add(
            1e-9_f64.sqrt(),
            5.0 + a.cos(),
            5.0 + b.cos(),
            5.0 + c.cos(),
            1e-6,
        );
        turn.add(
            1e-3_f64.sqrt(),
            1e-3 * a.sin(),
            1e-3 * b.sin(),
            1e-3 * c.sin(),
            1e-12,
        );
        let step = turn.step(20e-9, 40e-9, MAX_TURN).unwrap();
        assert!((step / 40e-9 - 1.0).abs() < 0.001, "{step:e}");
    }
}
