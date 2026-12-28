use super::super::{
    AbortSignal, CompanionCoefficients, Engine, SimulationError, Value,
    charge_event::circuit::PreparedEventCircuit,
};
use crate::circuit::{CircuitData, SourceTimeSide};
use crate::netlist::SourceSpec;
use crate::solver::StaticMatrix;

/// The accepted solution has no usable divided differences on interval one.
/// Compare the full BE trial with two private BE half steps where the linear
/// stamp is complete. No model, event queue or source history can advance.
pub(in crate::engine::transient) struct FirstInterval<'a> {
    pub circuit: &'a CircuitData,
    pub solution: &'a [Value],
    pub dt: Value,
    pub side: SourceTimeSide,
    pub replay_allowed: bool,
    pub gmin: Value,
}

fn deterministic(spec: &SourceSpec) -> bool {
    match spec {
        SourceSpec::TrNoise { .. } | SourceSpec::TrRandom { .. } | SourceSpec::Prbs(_) => false,
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::RfPort { inner, .. }
        | SourceSpec::DcTransient {
            transient: inner, ..
        }
        | SourceSpec::AcTransient {
            transient: inner, ..
        }
        | SourceSpec::DcAcTransient {
            transient: inner, ..
        } => deterministic(inner),
        _ => true,
    }
}

impl FirstInterval<'_> {
    fn can_replay(&self) -> bool {
        let c = self.circuit;
        self.replay_allowed
            // The flux estimator builds these rows only for a positive
            // definite inductance matrix. Singular modes and prescribed
            // rates cannot be advanced as independent BE currents.
            && ((c.couplings.is_empty() && c.coupled_inductor_pairs.is_empty())
                || (!c.inductors.mutual_flux_terms.is_empty()
                    && c.inductors.prescribed.is_none()
                    && c.capacitors.prescribed.is_none()))
            && c.capacitors.ic_branch_indices.iter().all(Option::is_none)
            && PreparedEventCircuit::has_linear_equations_except_lines(c)
            // Both probes see only the accepted prehistory before the
            // first arrival. No midpoint wave needs to be launched.
            && c.tlines.iter().all(|line| {
                line.is_memoryless_two_port()
                    || (line.supports_sided_history_events() && self.dt < line.delay())
            })
            && c.voltage_sources
                .source_specs
                .iter()
                .chain(&c.current_sources.source_specs)
                .flatten()
                .all(deterministic)
    }

    fn half_step(
        &self,
        matrix: &mut StaticMatrix,
        midpoint: Option<&[Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let c = self.circuit;
        let n = c.num_nodes();
        let h = 0.5 * self.dt;
        let be = CompanionCoefficients::backward_euler();
        let (time, side) = if midpoint.is_none() {
            (h, SourceTimeSide::Published)
        } else {
            (self.dt, self.side)
        };
        matrix.with_probe_values(|probe, rhs| {
            Engine::stamp_nodal_gmin_stage(c, probe, self.gmin, self.gmin);
            c.stamp_transient_linear_direct(probe, rhs);
            c.voltage_sources
                .update_transient_rhs_on_side(rhs, time, |i| n + i, side);
            c.current_sources
                .stamp_transient_rhs_on_side(rhs, time, side);
            Engine::stamp_tline_companions(c, probe, rhs, time, &[]);
            c.inductors.stamp_transient_companion(probe, rhs, h, &be, n);
            c.stamp_coupled_inductor_pairs_transient(probe, rhs, h, &be);
            let caps = &c.capacitors;
            caps.stamp_transient_norton_companions(probe, rhs, h, &be);
            // The second half has the same matrix. Replace only its BE
            // history sources, leaving the circuit's accepted history intact.
            if let Some(mid) = midpoint {
                for (i, stamp) in caps.stamps.iter().enumerate() {
                    let (p, q) = (stamp.pp.row, stamp.nn.row);
                    let dv = Engine::differential_voltage(mid, p, q) - caps.v_prev[i];
                    let delta = be.capacitor_geq(caps.capacitances[i], h) * dv;
                    if p != 0 {
                        rhs[p - 1] += delta;
                    }
                    if q != 0 {
                        rhs[q - 1] -= delta;
                    }
                }
                for (i, &ordinal) in c.inductors.branch_indices.iter().enumerate() {
                    let branch = n + ordinal - 1;
                    rhs[branch] = -be.inductor_req(c.inductors.inductances[i], h) * mid[branch];
                }
                // Each pair contributes the opposite winding's flux.
                // Accumulate all pairs after replacing every self term.
                for pair in &c.coupled_inductor_pairs {
                    let first = n + pair.branch1_ordinal - 1;
                    let second = n + pair.branch2_ordinal - 1;
                    let mutual = be.inductor_req(pair.device.m, h);
                    rhs[first] -= mutual * mid[second];
                    rhs[second] -= mutual * mid[first];
                }
            }
            probe.solve(rhs).map_err(SimulationError::Solver)
        })
    }

    pub(in crate::engine::transient) fn retry(
        &self,
        engine: &Engine,
        matrix: &mut StaticMatrix,
        floor: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, SimulationError> {
        let c = self.circuit;
        let rel = engine.transient_lte_reltol();
        let voltage = engine.transient_lte_abstol();
        let current = engine.current_abstol();
        let charge = engine.charge_abstol();
        let mut error: Value = 0.;
        let mut active = false;
        let mut energized = false;
        let mut check = |old: Value, trial: Value, abs: Value| {
            let change = (trial - old).abs();
            let scale = old.abs().max(trial.abs());
            let tol = abs + rel * scale;
            active |= change > tol;
            energized |= old.abs() > abs;
            // For passive relaxation h/tau = |x0-x1|/|x1| under BE.
            // Squared fractional change bounds its leading local error,
            // even when *both* BE estimates collapse towards zero for h >> tau.
            // Also applies when nonlinear/stateful stamps prohibit replay.
            if old.abs() > abs && (old - trial).signum() == old.signum() {
                error = error.max((change / scale) * (change / tol));
            }
        };
        let caps = &c.capacitors;
        for (i, stamp) in caps.stamps.iter().enumerate() {
            let v = Engine::differential_voltage(self.solution, stamp.pp.row, stamp.nn.row);
            if caps.capacitances[i] > 0. {
                check(
                    caps.v_prev[i],
                    v,
                    voltage.min(charge / caps.capacitances[i]),
                );
            }
        }
        // For a perfectly coupled Core the inductance matrix is proportional
        // to N N^T. Only N^T i stores flux. Currents in its null space can
        // redistribute instantly when a winding IC is released. Shrinking h
        // cannot reduce that algebraic jump. Test the shared state once,
        // with the branch absolute tolerances propagated to ampere-turns.
        let mut shared = Vec::new();
        if !c.xyce_core_groups.is_empty() {
            shared.resize(c.inductors.branch_indices.len(), false);
            for group in &c.xyce_core_groups {
                let (mut old, mut trial, mut turns) = (0., 0., 0.);
                for winding in &group.windings {
                    let i = winding.inductor_index;
                    let branch = c.num_nodes() + c.inductors.branch_indices[i] - 1;
                    old += winding.turns * c.inductors.i_prev[i];
                    trial += winding.turns * self.solution[branch];
                    turns += winding.turns.abs();
                    shared[i] = true;
                }
                if turns > 0. {
                    check(old, trial, current * turns);
                }
            }
        }
        for (i, &ordinal) in c.inductors.branch_indices.iter().enumerate() {
            if c.inductors.inductances[i] > 0. && !shared.get(i).copied().unwrap_or(false) {
                check(
                    c.inductors.i_prev[i],
                    self.solution[c.num_nodes() + ordinal - 1],
                    current,
                );
            }
        }
        // A ramp starting with zero drive and no energy has zero initial
        // derivative. Its relative error near the zero crossing is ill
        // conditioned. Keep the source-controlled ramp in that case.
        let driven_at_start = || {
            let v = &c.voltage_sources;
            let i = &c.current_sources;
            (0..v.len())
                .any(|k| v.transient_value_at_on_side(k, 0., SourceTimeSide::RightLimit) != 0.)
                || (0..i.len())
                    .any(|k| i.value_at_time_on_side(k, 0., SourceTimeSide::RightLimit) != 0.)
        };
        if error <= 1. && active && self.can_replay() && (energized || driven_at_start()) {
            let mid = self.half_step(matrix, None, abort)?;
            let fine = self.half_step(matrix, Some(&mid), abort)?;
            // BE has second-order local error. The two half steps halve
            // that error, so twice their difference estimates the full step.
            let mut compare = |a: Value, b: Value, abs: Value| {
                error = error.max(2. * (a - b).abs() / (abs + rel * a.abs().max(b.abs())));
            };
            for (&a, &b) in self.solution[..c.num_nodes()].iter().zip(&fine) {
                compare(a, b, voltage);
            }
            for &ordinal in &c.inductors.branch_indices {
                let branch = c.num_nodes() + ordinal - 1;
                compare(self.solution[branch], fine[branch], current);
            }
            for (i, stamp) in caps.stamps.iter().enumerate() {
                let q = |x| {
                    caps.capacitances[i]
                        * Engine::differential_voltage(x, stamp.pp.row, stamp.nn.row)
                };
                compare(q(self.solution), q(&fine), charge);
            }
        }
        if error <= 1. {
            return Ok(None);
        }
        let retry = (self.dt * (0.8 / error.sqrt()).clamp(0.05, 0.8)).max(floor);
        if retry >= self.dt {
            return Err(SimulationError::Circuit(format!(
                "transient startup accuracy requires a step below {floor:e} s (normalized error {error:e})"
            )));
        }
        Ok(Some(retry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_probe_stops_before_the_earliest_line_arrival() {
        let mut circuit = CircuitData::new();
        let td = 1e-9_f64;
        for (name, delay) in [("T1", 2. * td), ("T2", td)] {
            circuit.tlines.push(crate::device::TransmissionLine::new(
                name.into(),
                1,
                0,
                2,
                0,
                50.,
                delay,
            ));
        }
        let probe = |dt| FirstInterval {
            circuit: &circuit,
            solution: &[],
            dt,
            side: SourceTimeSide::Published,
            replay_allowed: true,
            gmin: 0.,
        };
        assert!(probe(td.next_down()).can_replay());
        assert!(!probe(td).can_replay());
        assert!(!probe(td.next_up()).can_replay());
        assert!(!PreparedEventCircuit::has_linear_equations(&circuit));
    }
}
