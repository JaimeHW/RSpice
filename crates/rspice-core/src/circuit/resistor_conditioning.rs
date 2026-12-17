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

fn wide_range(conductances: &[Value], abort: &dyn AbortSignal) -> Result<bool, SimulationError> {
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
        if at_risk(max, min) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl CircuitData {
    pub(crate) fn condition_resistors(
        &mut self,
        max_unknowns: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let r = &self.resistors;
        // The usual case only reads two dense columns. Don't compare a DC
        // value with an AC one: they never share a diagonal.
        if r.len() < 2
            || (!wide_range(&r.conductances, abort)?
                && !wide_range(&r.small_signal_conductances, abort)?)
        {
            return Ok(());
        }
        let mut weakest = vec![[Value::INFINITY; 2]; self.num_nodes() + 1];
        let values = |i: usize| {
            [
                r.conductances[i].abs(),
                r.small_signal_conductances[i].abs(),
            ]
        };
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if stamp.pp.row != stamp.nn.row {
                for node in [stamp.pp.row, stamp.nn.row] {
                    for (weak, g) in weakest[node].iter_mut().zip(values(i)) {
                        if g > 0.0 {
                            *weak = weak.min(g);
                        }
                    }
                }
            }
        }
        let mut promote = Vec::new();
        for (i, stamp) in r.stamps.iter().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            // Ground has no equation and a shunt has no mutual stamp to
            // cancel. Thermal states and compact-device internals have their
            // own update and reporting contracts.
            if p == 0 || n == 0 || p == n || r.thermal[i].is_some() || r.device_owners[i].is_some()
            {
                continue;
            }
            let g = values(i);
            if (0..2).any(|j| at_risk(g[j], weakest[p][j].min(weakest[n][j])))
                && g.iter().all(|x| x.is_finite() && x.recip().is_finite())
            {
                log::trace!(
                    "{} on nodes {p}/{n} has [DC, AC] conductances {g:?} S beside {:?}/{:?} S",
                    r.names[i],
                    weakest[p],
                    weakest[n],
                );
                promote.push(i);
            }
        }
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
