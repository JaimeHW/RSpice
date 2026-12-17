//! Choose a current unknown before a large link conductance can obscure a
//! much weaker incident conductance in either the DC or AC nodal equations.

use super::{CircuitData, ResistorValues, xyce_load::XyceDeviceRef};
use crate::abort_signal::AbortSignal;
use crate::resource::{ResourceKind, ResourceLimitError};
use crate::{SimulationError, Value};

// A diagonal g + h must still represent h after eliminating the -g mutual
// stamp. Even compensated accumulation leaves the factorization using a
// rounded diagonal. Bound its ulp relative to the *other* element, allowing
// one part per million for this subtraction. This is invariant under a change
// of resistance scale and does not rely on a rounded-matrix residual.
fn at_risk(strong: Value, weak: Value) -> bool {
    strong * (Value::EPSILON * 1e6) > weak
}

impl CircuitData {
    fn vulnerable_links(
        &self,
        conductances: &[Value],
        promote: &mut Vec<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let mut min = Value::INFINITY;
        let mut max = 0.0_f64;
        for chunk in conductances.chunks(4096) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for &g in chunk {
                if g != 0.0 && g.is_finite() {
                    min = min.min(g.abs());
                    max = max.max(g.abs());
                }
            }
        }
        if !at_risk(max, min) {
            return Ok(());
        }

        // Build adjacency only for potentially strong links. Ground has
        // no equation and a shunt has no mutual stamp to cancel.
        let r = &self.resistors;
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

        // Eliminating a chain of strong links transfers the weak conductance
        // through the chain. Visit the weakest incident conductances first:
        // any link they cannot cross is also safe for all later visits.
        let mut starts: Vec<_> = links
            .keys()
            .copied()
            .filter(|&n| at_risk(max, weakest[n]))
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
                        stack.push(other);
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
        if r.len() < 2 {
            return Ok(());
        }
        // The usual case only reads two dense columns. Don't compare a DC
        // value with an AC one: they never share a diagonal.
        let mut promote = Vec::new();
        self.vulnerable_links(&r.conductances, &mut promote, abort)?;
        self.vulnerable_links(&r.small_signal_conductances, &mut promote, abort)?;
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
