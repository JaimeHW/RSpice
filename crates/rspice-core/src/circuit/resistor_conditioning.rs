//! Choose a current unknown before a large link conductance can obscure a
//! much weaker incident conductance in either the DC or AC nodal equations.

use super::{CircuitData, ResistorValues, xyce_load::XyceDeviceRef};
use crate::abort_signal::AbortSignal;
use crate::resource::{ResourceKind, ResourceLimitError};
use crate::{NodeId, SimulationError, Value};

// A diagonal g + h must still represent h after eliminating the -g mutual
// stamp. Even compensated accumulation leaves the factorization using a
// rounded diagonal. Bound its ulp relative to the *other* element, allowing
// one part per million for this subtraction. This is invariant under a change
// of resistance scale and does not rely on a rounded-matrix residual.
fn at_risk(strong: Value, weak: Value) -> bool {
    strong * (Value::EPSILON * 1e6) > weak
}

// Scan dense source or resistor columns without building per-node state
// unless their dynamic range could affect the requested precision.
fn scan_magnitudes(
    values: &[Value],
    abort: &dyn AbortSignal,
    mut visit: impl FnMut(Value),
) -> Result<(), SimulationError> {
    for chunk in values.chunks(4096) {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        for &value in chunk {
            if value != 0.0 && value.is_finite() {
                visit(value.abs());
            }
        }
    }
    Ok(())
}

impl CircuitData {
    /// Nodes an ideal voltage element holds to ground, directly or through
    /// other ideal voltage elements. Such an element carries whatever current
    /// the circuit asks of it, so a weak conductance at one of these nodes
    /// does not set the current of a link beside it, and a weak current that
    /// arrives at one along a link ends there.
    fn ground_held_nodes(&self) -> Vec<bool> {
        fn root(parents: &mut [usize], mut node: usize) -> usize {
            while parents[node] != node {
                parents[node] = parents[parents[node]];
                node = parents[node];
            }
            node
        }
        let size = self.num_nodes() + 1;
        let mut parents: Vec<usize> = (0..size).collect();
        let mut join = |p: NodeId, n: NodeId| {
            if p < size && n < size {
                let (p, n) = (root(&mut parents, p), root(&mut parents, n));
                // The smaller root wins, so ground roots its own set.
                parents[p.max(n)] = p.min(n);
            }
        };
        let sources = &self.voltage_sources;
        for (&p, &n) in sources.node_pos.iter().zip(&sources.node_neg) {
            join(p, n);
        }
        for (&p, &n) in self.vcvs.node_pos.iter().zip(&self.vcvs.node_neg) {
            join(p, n);
        }
        for (&p, &n) in self.ccvs.node_pos.iter().zip(&self.ccvs.node_neg) {
            join(p, n);
        }
        for source in &self.behavioral_sources.voltage_sources {
            join(source.node_pos, source.node_neg);
        }
        (0..size)
            .map(|node| root(&mut parents, node) == 0)
            .collect()
    }

    fn vulnerable_links(
        &self,
        small_signal: bool,
        held: &mut Option<Vec<bool>>,
        promote: &mut Vec<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        // GSHUNT belongs only to the large-signal equations, while
        // RSHUNT also appears on the AC diagonal.
        let r = &self.resistors;
        let v = &self.voltage_sources;
        let sources = &self.current_sources;
        let (conductances, shunt, voltages, currents) = if small_signal {
            (
                &r.small_signal_conductances,
                self.global_shunt_conductance - self.large_signal_shunt_conductance,
                &v.ac_magnitudes,
                &sources.ac_magnitudes,
            )
        } else {
            (
                &r.conductances,
                self.global_shunt_conductance,
                &v.dc_values,
                &sources.dc_values,
            )
        };
        let mut min = if shunt > 0.0 { shunt } else { Value::INFINITY };
        let mut max = 0.0_f64;
        scan_magnitudes(conductances, abort, |g| {
            min = min.min(g);
            max = max.max(g);
        })?;

        // Evaluating g * (Vp - Vn) loses about g * ulp(V) at common
        // mode V, even without a weak diagonal stamp. Compare |I| / |V|
        // with conductance using this analysis's independent drives.
        // Only the load's own terminals seed a walk.
        let mut voltage = 0.0_f64;
        let mut min_load = Value::INFINITY;
        if !currents.is_empty() && !voltages.is_empty() {
            scan_magnitudes(currents, abort, |amps| min_load = min_load.min(amps))?;
            if min_load.is_finite() {
                scan_magnitudes(voltages, abort, |volts| voltage = voltage.max(volts))?;
                if voltage > 0.0 {
                    min = min.min(min_load / voltage);
                }
            }
        }
        if !at_risk(max, min) {
            return Ok(());
        }
        let held = held.get_or_insert_with(|| self.ground_held_nodes());

        // Build adjacency only for potentially strong links. Ground has
        // no equation and a shunt has no mutual stamp to cancel.
        let mut weakest = vec![Value::INFINITY; self.num_nodes() + 1];
        let mut links = rustc_hash::FxHashMap::<usize, Vec<usize>>::default();
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let g = conductances[i].abs();
            if p == n || g == 0. || !g.is_finite() {
                continue;
            }
            weakest[p] = weakest[p].min(g);
            weakest[n] = weakest[n].min(g);
            // Thermal states and compact-device internals have their own
            // update and reporting contracts.
            if p != 0
                && n != 0
                && at_risk(g, min)
                && r.thermal[i].is_none()
                && r.device_owners[i].is_none()
                && [r.conductances[i], r.small_signal_conductances[i]]
                    .iter()
                    .all(|x| x.is_finite() && x.recip().is_finite())
            {
                links.entry(p).or_default().push(i);
                links.entry(n).or_default().push(i);
            }
        }

        if voltage > 0.0 && at_risk(max, min_load / voltage) {
            for (index, &current) in currents.iter().enumerate() {
                if index.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let (p, n) = (sources.node_pos[index], sources.node_neg[index]);
                if current != 0.0 && p != n {
                    let weak = current.abs() / voltage;
                    weakest[p] = weakest[p].min(weak);
                    weakest[n] = weakest[n].min(weak);
                }
            }
        }
        if shunt > 0.0 && at_risk(max, shunt) {
            for &node in links.keys() {
                if self.has_global_shunt_at(node - 1) {
                    weakest[node] = weakest[node].min(shunt);
                }
            }
        }

        // Eliminating a chain of strong links transfers the weak conductance
        // through the chain, up to a node held to ground. Visit the weakest
        // incident conductances first: any link they cannot cross is also
        // safe for all later visits.
        let mut starts: Vec<_> = links
            .keys()
            .copied()
            .filter(|&n| !held[n] && at_risk(max, weakest[n]))
            .collect();
        starts.sort_unstable_by(|&a, &b| weakest[a].total_cmp(&weakest[b]));
        let mut stack = Vec::new();
        for start in starts {
            let weak = weakest[start];
            stack.push(start);
            while let Some(node) = stack.pop() {
                let Some(edges) = links.remove(&node) else {
                    continue;
                };
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                for index in edges {
                    let g = conductances[index].abs();
                    if at_risk(g, weak) {
                        let stamp = r.stamps[index];
                        let (p, n) = (stamp.pp.row, stamp.nn.row);
                        let other = if p == node { n } else { p };
                        if !links.contains_key(&other) {
                            continue;
                        }
                        log::trace!(
                            "{} on nodes {p}/{n} has {g} S beside {weak} S",
                            r.names[index]
                        );
                        promote.push(index);
                        if !held[other] {
                            stack.push(other);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn condition_resistors(
        &mut self,
        max_unknowns: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let r = &self.resistors;
        if r.is_empty()
            || (r.len() == 1 && !self.has_global_shunt() && self.current_sources.is_empty())
        {
            return Ok(());
        }
        // Keep DC and AC scales separate. They never share a diagonal.
        let mut promote = Vec::new();
        let mut held = None;
        self.vulnerable_links(false, &mut held, &mut promote, abort)?;
        self.vulnerable_links(true, &mut held, &mut promote, abort)?;
        promote.sort_unstable();
        promote.dedup();
        if promote.is_empty() {
            return Ok(());
        }
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            self.matrix_size().saturating_add(promote.len()),
            max_unknowns,
        )?;
        log::debug!(
            "using branch equations for {} high-contrast resistor links",
            promote.len()
        );
        for &i in &promote {
            let name = std::mem::take(&mut self.resistors.names[i]);
            let branch = self.allocate_branch_named(&name);
            let r = &self.resistors;
            let temperature = self.resistor_absolute_noise_temperature(i);
            let b = &mut self.resistor_branches;
            b.add_with_reported(
                name,
                r.stamps[i].pp.row,
                r.stamps[i].nn.row,
                branch,
                ResistorValues {
                    resistance: r.conductances[i].recip(),
                    small_signal_resistance: r.small_signal_conductances[i].recip(),
                    reported_resistance: r.reported_resistances[i],
                },
            );
            if let Some(kelvin) = temperature {
                b.set_last_absolute_noise_temperature(kelvin);
            } else {
                b.set_last_noise_temperature_offset(r.noise_temperature_offsets[i]);
            }
            b.set_last_noisy(r.noisy[i]);
            if let Some(flicker) = r.flicker[i] {
                b.set_last_flicker_noise(flicker);
            }
        }

        // Keep original branch ordinals and relative device order. At this
        // stage only the pending Xyce plan uses nodal resistor indices.
        self.xyce_topology_order.retain_mut(|device| {
            if let XyceDeviceRef::Resistor(index) = device {
                match promote.binary_search(index) {
                    Ok(_) => return false,
                    Err(skipped) => *index -= skipped,
                }
            }
            true
        });
        let r = &mut self.resistors;
        remove(&mut r.names, &promote);
        remove(&mut r.device_owners, &promote);
        remove(&mut r.stamps, &promote);
        remove(&mut r.conductances, &promote);
        remove(&mut r.small_signal_conductances, &promote);
        remove(&mut r.reported_resistances, &promote);
        remove(&mut r.noise_temperature_offsets, &promote);
        remove(&mut r.noisy, &promote);
        remove(&mut r.flicker, &promote);
        remove(&mut r.thermal, &promote);
        if let Some(provenance) = &mut self.resistor_noise_temperature_provenance {
            remove(&mut provenance.absolute_by_resistor, &promote);
            provenance.trim_ambient();
            if provenance.is_empty() {
                self.resistor_noise_temperature_provenance = None;
            }
        }
        Ok(())
    }
}

/// Linear in the column length even when many links need current unknowns.
fn remove<T>(column: &mut Vec<T>, mut selected: &[usize]) {
    let mut index = 0;
    column.retain(|_| {
        let remove = selected.first() == Some(&index);
        if remove {
            selected = &selected[1..];
        }
        index += 1;
        !remove
    });
}
