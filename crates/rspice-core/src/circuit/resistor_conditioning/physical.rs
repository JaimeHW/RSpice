use super::{CircuitData, RELATIVE_CURRENT_ERROR, SimulationError, Value, root};
use crate::abort_signal::AbortSignal;
use crate::engine::periodic_capability::PeriodicDeviceFamily as Family;

/// Groups joined by links whose solved common mode puts one ulp of
/// conductance current outside ABSTOL. Membership survives a layout change.
pub(crate) struct DcLinkGroups {
    group: Vec<usize>,
    watched: Vec<bool>,
    abstol: Value,
    audit_nodes: bool,
}

impl CircuitData {
    /// Only families whose complete DC terminal currents are available
    /// without advancing a device's state may participate in the audit.
    fn has_dc_link_inventory(&self) -> bool {
        !(Family::ALL.into_iter().any(|f| {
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
                    | Family::Diode
                    | Family::Capacitor
            ) && f.instance_count(self) != 0
        }) || !self.behavioral_sources.has_smooth_physical_equations()
            || self
                .capacitors
                .ic_branch_indices
                .iter()
                .any(Option::is_some))
    }

    /// Verify the external KCL of preselected strong links. The two
    /// terminal voltages can round equal even when the current is real.
    pub(crate) fn verify_dc_link_currents(
        &self,
        x: &[Value],
        abstol: Value,
    ) -> Result<(), SimulationError> {
        let rb = &self.resistor_branches;
        if rb.names.is_empty()
            || (rb.conditioned_vccs.is_empty()
                && self.diodes.devices.is_empty()
                && self.capacitors.is_empty())
        {
            return Ok(());
        }
        let links = rb
            .node_pos
            .iter()
            .copied()
            .zip(rb.node_neg.iter().copied())
            .zip(&rb.resistances)
            .filter_map(|((p, n), r)| {
                (p != 0
                    && n != 0
                    && p != n
                    && *r != 0.
                    && x[p - 1].abs().max(x[n - 1].abs()) * Value::EPSILON > abstol * r.abs())
                .then_some((p, n))
            });
        let mut links = links.peekable();
        if links.peek().is_none() || !self.has_dc_link_inventory() {
            return Ok(());
        }
        let mut group: Vec<_> = (0..=self.num_nodes()).collect();
        for (p, n) in links {
            let p = root(&mut group, p);
            let n = root(&mut group, n);
            group[p.max(n)] = p.min(n);
        }
        let mut watched = vec![false; group.len()];
        for i in 1..group.len() {
            let owner = root(&mut group, i);
            group[i] = owner;
            if owner != i {
                watched[owner] = true;
            }
        }
        DcLinkGroups {
            group,
            watched,
            abstol,
            audit_nodes: false,
        }
        .verify(self, x)
    }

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
        if !(self.has_controlled_loads()
            || (self.has_generated_drive() && !self.current_sources.is_empty()))
            || self.resistors.is_empty()
            // A tie to an isolated part is a source like the others below.
            || self.hidden_state_count() != self.part_ties().len()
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
        if candidates.is_empty() || !self.has_dc_link_inventory() {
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
            audit_nodes: true,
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
        self.reserve_resistive_links(candidates, &[], max_unknowns)?;
        Ok(Some(audit))
    }
}

impl DcLinkGroups {
    /// Keep external KCL free of any internal link cancellation. When
    /// considering a retry, also test each node: a physical Newton load
    /// can recover a source current exactly even while all the internal
    /// drops round to zero. The group as a whole then balances.
    fn unbalanced(&self, c: &CircuitData, x: &[Value]) -> Result<Vec<bool>, SimulationError> {
        let zeros = || vec![(0.0_f64, 0.0_f64, 0.0_f64); self.group.len()];
        let mut sums = zeros();
        let mut nodes = self.audit_nodes.then(zeros);
        let accumulate = |(sum, correction, scale): &mut (Value, Value, Value), i: Value| {
            crate::numerics::compensated_add(sum, correction, i);
            *scale += i.abs();
        };
        let mut add = |p: usize, n: usize, current: Value, source: bool| {
            if p == n {
                return;
            }
            let (a, b) = (self.group[p], self.group[n]);
            for (node, group, i) in [(p, a, current), (n, b, -current)] {
                if self.watched[group] {
                    if a != b {
                        accumulate(&mut sums[group], i);
                    }
                    if let Some(nodes) = &mut nodes {
                        let balance = &mut nodes[node];
                        accumulate(balance, i);
                        if source {
                            balance.2 = (balance.0 + balance.1).abs();
                        }
                    }
                }
            }
        };
        let voltage = |node: usize| if node == 0 { 0. } else { x[node - 1] };
        let branch = |ordinal: usize| x[c.num_nodes() + ordinal - 1];
        // Accumulate the current sources first. A node's relative scale
        // starts with their net load: two opposing 100 A sources cannot
        // justify losing the entire 1 nA that its link has to carry.
        let i = &c.current_sources;
        for (k, &amps) in i.dc_values.iter().enumerate() {
            add(i.node_pos[k], i.node_neg[k], amps, true);
        }
        let g = &c.vccs;
        for (k, &gm) in g.transconductances.iter().enumerate() {
            add(
                g.node_pos[k],
                g.node_neg[k],
                gm * (voltage(g.ctrl_pos[k]) - voltage(g.ctrl_neg[k])),
                true,
            );
        }
        let f = &c.cccs;
        for (k, &gain) in f.gains.iter().enumerate() {
            add(
                f.node_pos[k],
                f.node_neg[k],
                gain * branch(f.ctrl_branch[k]),
                true,
            );
        }
        for source in &c.behavioral_sources.current_sources {
            let amps = source
                .clone()
                .evaluate(x, 0.)
                .map_err(|e| SimulationError::Circuit(e.to_string()))?;
            add(source.node_pos, source.node_neg, amps, true);
        }
        let mut add = |p, n, current| add(p, n, current, false);
        let r = &c.resistors;
        for (i, s) in r.stamps.iter().enumerate() {
            let (p, n) = (s.pp.row, s.nn.row);
            if self.audit_nodes || self.group[p] != self.group[n] {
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
        for diode in &c.diodes.devices {
            let (p, n) = (diode.node_anode, diode.node_cathode);
            add(
                p,
                n,
                diode.stamped_conduction_current(voltage(p) - voltage(n)),
            );
        }
        for source in &c.behavioral_sources.voltage_sources {
            add(
                source.node_pos,
                source.node_neg,
                branch(source.branch_ordinal),
            );
        }
        if c.has_global_shunt() {
            for n in 1..=c.num_nodes() {
                let shunt = c.dc_shunt_at(n - 1);
                if shunt != 0.0 {
                    add(n, 0, shunt * voltage(n));
                }
            }
        }
        let fails = |(sum, correction, scale): (Value, Value, Value)| {
            let current = sum + correction;
            !current.is_finite() || current.abs() > self.abstol + RELATIVE_CURRENT_ERROR * scale
        };
        let mut failures: Vec<_> = sums
            .iter()
            .zip(&self.watched)
            .map(|(&sum, &watched)| watched && fails(sum))
            .collect();
        if let Some(nodes) = nodes {
            for (sum, &group) in nodes.into_iter().zip(&self.group) {
                failures[group] |= self.watched[group] && fails(sum);
            }
        }
        Ok(failures)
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
    fn conditioned_vccs_rejects_a_spurious_common_mode_by_external_kcl() {
        let netlist =
            Netlist::parse("G link\nV1 in 0 12\nR1 in a 1G\nG1 a b a b 8Meg\nR2 b 0 1G\n.end")
                .unwrap();
        let c = Engine::default().build_circuit(&netlist).unwrap();
        let mut x = vec![0.; c.matrix_size()];
        let row = |name| c.get_node_by_name(name).unwrap() - 1;
        x[row("in")] = 12.;
        for v in [6., 15.] {
            x[row("a")] = v;
            x[row("b")] = v;
            assert_eq!(c.verify_dc_link_currents(&x, 1e-12).is_ok(), v == 6.);
        }
    }

    #[test]
    fn strong_links_keep_open_caps_and_reverse_junctions_at_their_dc_current() {
        for r in ["1n", "10n", "1u", "100u"] {
            for sign in [-1., 1.] {
                for load in [
                    "",
                    "C1 b 0 1u",
                    if sign > 0. { "D1 0 b dm" } else { "D1 b 0 dm" },
                ] {
                    let deck = Netlist::parse(&format!(
                        "strong link\nV1 a 0 {sign}\nR1 a b {r}\n{load}\n.model dm D(Is=1n)\n.options gmin=0\n.end\n"
                    )).unwrap();
                    let engine = Engine::default().resolved_for_netlist(&deck);
                    let expected = if load.starts_with('D') {
                        1e-9 * sign
                    } else {
                        0.
                    };
                    for (_, point) in engine
                        .run_dc_sweep(&deck, "V1", sign, 2. * sign, sign)
                        .unwrap()
                    {
                        let v = point.branch_current_named("V1").unwrap();
                        let link = point.try_dc_observable_named("I(R1)").unwrap();
                        assert!(
                            (v + expected).abs() <= 1e-12 && (link - expected).abs() <= 1e-12,
                            "{load} R={r}: {v}, {link}"
                        );
                    }
                }
            }
        }
    }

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
