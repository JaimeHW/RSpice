//! Trapezoidal integration of a mode with x = ωh advances by 2 atan(x/2)
//! radians. It can keep the amplitude exactly while losing x³/12 per step.
//! Limiting the observed turn to 0.04 radians bounds this relative frequency
//! error near 1.33e-4 on a resolved sinusoid. The charge and flux estimates
//! still control the step where they ask for more accuracy.

use crate::{Value, circuit::CircuitData};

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
    #[inline]
    fn add(&mut self, weight: Value, a: Value, b: Value, c: Value, tolerance: Value) {
        let (u, v) = (b - a, c - b);
        self.older += weight * u * u;
        self.newer += weight * v * v;
        self.dot += weight * u * v;
        self.resolved |= u.abs().max(v.abs()) > tolerance;
    }

    fn step(self, previous: Value, current: Value) -> Option<Value> {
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
        let width = (0.5 * MAX_TURN) * (previous + current) / sine_squared.sqrt();
        (width.is_finite() && width > 0.0).then_some(width)
    }
}

pub(super) fn limit(
    circuit: &CircuitData,
    previous: Value,
    current: Value,
    voltage_tolerance: Value,
    current_tolerance: Value,
) -> Option<Value> {
    let mut turn = Turn::default();
    let caps = &circuit.capacitors;
    for (n, &capacitance) in caps.capacitances.iter().enumerate() {
        if capacitance <= 0.0 {
            return None;
        }
        turn.add(
            capacitance,
            caps.v_prev_prev_prev[n],
            caps.v_prev_prev[n],
            caps.v_prev[n],
            voltage_tolerance,
        );
    }
    let windings = &circuit.inductors;
    for (n, &inductance) in windings.inductances.iter().enumerate() {
        if inductance <= 0.0 {
            return None;
        }
        turn.add(
            inductance,
            windings.i_prev_prev_prev[n],
            windings.i_prev_prev[n],
            windings.i_prev[n],
            current_tolerance,
        );
    }
    turn.step(previous, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_motion_and_unresolved_changes_need_no_phase_limit() {
        let mut straight = Turn::default();
        straight.add(2.0, 1.0, 0.5, 0.25, 1e-6);
        straight.add(4.0, 10.0, 11.0, 11.5, 1e-6);
        assert!(straight.step(1.0, 1.0).is_none());
        let mut quiet = Turn::default();
        quiet.add(1.0, 0.0, 1e-9, 1.5e-9, 1e-6);
        quiet.add(1.0, 0.0, 0.0, 1e-9, 1e-6);
        assert!(quiet.step(1.0, 1.0).is_none());
    }

    #[test]
    fn unequally_spaced_samples_of_a_biased_mode_recover_the_rate() {
        let mut turn = Turn::default();
        let [a, b, c] = [0.7_f64, 0.72, 0.76];
        turn.add(1e-9, 5.0 + a.cos(), 5.0 + b.cos(), 5.0 + c.cos(), 1e-6);
        turn.add(1e-3, 1e-3 * a.sin(), 1e-3 * b.sin(), 1e-3 * c.sin(), 1e-12);
        let step = turn.step(20e-9, 40e-9).unwrap();
        assert!((step / 40e-9 - 1.0).abs() < 0.001, "{step:e}");
    }
}
