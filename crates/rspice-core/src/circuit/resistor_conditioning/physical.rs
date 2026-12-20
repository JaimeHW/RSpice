use super::{CircuitData, RELATIVE_CURRENT_ERROR, SimulationError, Value, root};
use crate::abort_signal::AbortSignal;
use crate::engine::periodic_capability::PeriodicDeviceFamily as Family;

/// Groups joined by links whose solved common mode puts one ulp of
/// conductance current outside ABSTOL. Membership survives a layout change.
pub(crate) struct DcLinkGroups {
    group: Vec<usize>,
    watched: Vec<bool>,
    abstol: Value,
}

impl CircuitData {
    /// Controlled and behavioral sources can exceed every independent
    /// source level. Only a memoryless circuit with the complete current
    /// inventory below may be re-solved without advancing any model state.
    pub(crate) fn recondition_dc_loads(
        &mut self,
        x: &[Value],
        abstol: Value,
        max_unknowns: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<DcLinkGroups>, SimulationError> {
        let generated_drive = !self.vcvs.is_empty()
            || !self.ccvs.is_empty()
            || !self.behavioral_sources.voltage_sources.is_empty();
        if !(self.has_controlled_loads() || (generated_drive && !self.current_sources.is_empty()))
            || self.resistors.is_empty()
            || self.hidden_state_count() != 0
        {
            return Ok(None);
        }
        let r = &self.resistors;
        let mut candidates = Vec::new();
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            if p == 0 || n == 0 || p == n {
                continue;
            }
            let common = x[p - 1].abs().max(x[n - 1].abs());
            if common * Value::EPSILON * r.conductances[i].abs() > abstol
                && self.can_promote_link(i)
            {
                candidates.push(i);
            }
        }
        if candidates.is_empty()
            || Family::ALL.into_iter().any(|f| {
                !matches!(
                    f,
                    Family::Resistor
                        | Family::ResistorBranch
                        | Family::VoltageSource
                        | Family::CurrentSource
                        | Family::Vcvs
                        | Family::Vccs
                        | Family::Cccs
                        | Family::Ccvs
                        | Family::BehavioralSource
                ) && f.instance_count(self) != 0
            })
            || !self.behavioral_sources.has_smooth_physical_equations()
        {
            return Ok(None);
        }

        let mut group: Vec<_> = (0..=self.num_nodes()).collect();
        for &i in &candidates {
            let stamp = r.stamps[i];
            let p = root(&mut group, stamp.pp.row);
            let n = root(&mut group, stamp.nn.row);
            group[p.max(n)] = p.min(n);
        }
        for i in 1..group.len() {
            group[i] = root(&mut group, i);
        }
        let mut audit = DcLinkGroups {
            watched: vec![false; group.len()],
            group,
            abstol,
        };
        for &i in &candidates {
            audit.watched[audit.group[r.stamps[i].pp.row]] = true;
        }
        let failures = audit.unbalanced(self, x)?;
        candidates.retain(|&i| failures[audit.group[r.stamps[i].pp.row]]);
        if candidates.is_empty() {
            return Ok(None);
        }
        audit.watched = failures;
        self.reserve_resistive_links(candidates, max_unknowns)?;
        Ok(Some(audit))
    }
}

impl DcLinkGroups {
    /// Sum only currents crossing each boundary. Dropping internal links
    /// *before* accumulation avoids subtracting two large mutual stamps.
    fn unbalanced(&self, c: &CircuitData, x: &[Value]) -> Result<Vec<bool>, SimulationError> {
        let mut sums = vec![(0.0_f64, 0.0_f64, 0.0_f64); self.group.len()];
        let mut add = |p: usize, n: usize, current: Value| {
            let (a, b) = (self.group[p], self.group[n]);
            if a == b {
                return;
            }
            for (node, i) in [(a, current), (b, -current)] {
                if self.watched[node] {
                    let (sum, correction, scale) = &mut sums[node];
                    crate::numerics::compensated_add(sum, correction, i);
                    *scale += i.abs();
                }
            }
        };
        let voltage = |node: usize| if node == 0 { 0. } else { x[node - 1] };
        let branch = |ordinal: usize| x[c.num_nodes() + ordinal - 1];
        let r = &c.resistors;
        for (i, s) in r.stamps.iter().enumerate() {
            let (p, n) = (s.pp.row, s.nn.row);
            if self.group[p] != self.group[n] {
                add(p, n, (voltage(p) - voltage(n)) * r.conductances[i]);
            }
        }
        let rb = &c.resistor_branches;
        let v = &c.voltage_sources;
        let e = &c.vcvs;
        let h = &c.ccvs;
        for (p, n, ordinals) in [
            (&rb.node_pos, &rb.node_neg, &rb.branch_indices),
            (&v.node_pos, &v.node_neg, &v.branch_indices),
            (&e.node_pos, &e.node_neg, &e.branch_indices),
            (&h.node_pos, &h.node_neg, &h.branch_indices),
        ] {
            for (k, &ordinal) in ordinals.iter().enumerate() {
                add(p[k], n[k], branch(ordinal));
            }
        }
        let i = &c.current_sources;
        for (k, &amps) in i.dc_values.iter().enumerate() {
            add(i.node_pos[k], i.node_neg[k], amps);
        }
        let g = &c.vccs;
        for (k, &gm) in g.transconductances.iter().enumerate() {
            add(
                g.node_pos[k],
                g.node_neg[k],
                gm * (voltage(g.ctrl_pos[k]) - voltage(g.ctrl_neg[k])),
            );
        }
        let f = &c.cccs;
        for (k, &gain) in f.gains.iter().enumerate() {
            add(
                f.node_pos[k],
                f.node_neg[k],
                gain * branch(f.ctrl_branch[k]),
            );
        }
        for source in &c.behavioral_sources.voltage_sources {
            add(
                source.node_pos,
                source.node_neg,
                branch(source.branch_ordinal),
            );
        }
        for source in &c.behavioral_sources.current_sources {
            let amps = source
                .clone()
                .evaluate(x, 0.)
                .map_err(|e| SimulationError::Circuit(e.to_string()))?;
            add(source.node_pos, source.node_neg, amps);
        }
        if c.has_global_shunt() {
            for n in 1..=c.num_nodes() {
                if c.has_global_shunt_at(n - 1) {
                    add(n, 0, c.global_shunt_conductance * voltage(n));
                }
            }
        }
        Ok(sums
            .iter()
            .zip(&self.watched)
            .map(|(&(sum, correction, scale), &watched)| {
                let current = sum + correction;
                watched
                    && (!current.is_finite()
                        || current.abs() > self.abstol + RELATIVE_CURRENT_ERROR * scale)
            })
            .collect())
    }

    pub(crate) fn verify(&self, c: &CircuitData, x: &[Value]) -> Result<(), SimulationError> {
        if let Some(group) = self.unbalanced(c, x)?.iter().position(|&failed| failed) {
            let r = &c.resistor_branches;
            let link = r
                .node_pos
                .iter()
                .zip(&r.node_neg)
                .enumerate()
                .find(|(_, (p, n))| self.group[**p] == group && self.group[**n] == group)
                .map(|(k, (&p, &n))| {
                    format!(
                        "{} between {} and {}",
                        r.names[k],
                        c.node_name_by_id(p).unwrap_or("?"),
                        c.node_name_by_id(n).unwrap_or("?")
                    )
                })
                .unwrap_or_else(|| format!("node {group}"));
            return Err(SimulationError::Circuit(format!(
                "physical DC current balance still fails after conditioning the group containing {link}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::config::PhaseTimings;
    use crate::engine::SimulationConfig;
    use crate::{Engine, Netlist};
    use std::sync::Arc;

    #[test]
    fn ordinary_controlled_ladders_keep_the_nodal_pattern_and_one_solve() {
        let timings = Arc::new(PhaseTimings::default());
        let engine = Engine::new(SimulationConfig {
            phase_timings: Some(timings.clone()),
            ..Default::default()
        });
        let mut baseline = None;
        for kind in ["", "B", "G"] {
            let mut text = "* ordinary ladder\nV1 x0 0 1\n".to_owned();
            for n in 1..=128 {
                text.push_str(&format!("R{n} x{} x{n} 1k\n", n - 1));
                match kind {
                    "B" => text.push_str(&format!("B{n} x{n} 0 I=1u*V(x{n})\n")),
                    "G" => text.push_str(&format!("G{n} x{n} 0 x{n} 0 1u\n")),
                    _ => {}
                }
            }
            text.push_str("RL x128 0 1k\n.op\n.end");
            let deck = Netlist::parse(&text).unwrap();
            let c = engine.build_circuit(&deck).unwrap();
            assert_eq!((c.matrix_size(), c.num_branches()), (130, 1));
            let pattern: Vec<_> = engine
                .build_matrix(&c)
                .unwrap()
                .stored_positions()
                .collect();
            assert_eq!(pattern.len(), 388);
            assert_eq!(&pattern, baseline.get_or_insert_with(|| pattern.clone()));
            let op = engine.run_dc_op(&deck).unwrap();
            assert_eq!(timings.take().operating_points, 1);
            assert!(op.branch_current_named("R1").is_none());
        }
    }
}
