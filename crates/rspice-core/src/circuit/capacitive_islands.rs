//! The operating point of a capacitive island.
//!
//! A node set that no DC-conducting element ties to ground, joined to the rest
//! of the circuit only through capacitors, has no DC equation for its common
//! mode, and the nodal conditioning shunt would hold it at 0 V. Its physical
//! operating point is the one its capacitors reach charging up from rest: the
//! island's net charge is zero, so a 1 V source across two equal capacitors in
//! series puts 0.5 V on the node between them, as QSPICE, Xyce and ngspice
//! give it.

use crate::abort_signal::AbortSignal;
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use crate::solver::StaticMatrix;
use crate::{CircuitData, SimulationError, Value};
use rustc_hash::FxHashSet;

/// A linear capacitor with exactly one plate on an island: the island, the
/// matrix row of that plate, the row of the far plate (`None` for ground) and
/// the capacitance.
#[derive(Clone, Copy)]
struct IslandCoupling {
    near: usize,
    far: Option<usize>,
    capacitance: Value,
}

impl CircuitData {
    /// Raise the nodal floor `gmin` on a floating group its own resistors
    /// would round it away on.
    ///
    /// Against a 1 mOhm resistor's 1000 S, 1e-15 S is lost in a double: the
    /// group's rows cancel exactly and a linear circuit is refused as
    /// singular. Only this floor sets the common mode of such a group and no
    /// current leaves it through anything else, so the larger floor moves no
    /// other node, and its charge is settled afterwards as for any island.
    pub(crate) fn stamp_resistive_island_floor(&self, matrix: &mut StaticMatrix, gmin: Value) {
        const ROUNDING_MARGIN: Value = 16.0 * Value::EPSILON;
        if self.dc_floating_component_nodes.is_empty() {
            return;
        }
        let mut largest = vec![0.0_f64; self.dc_floating_component_nodes.len()];
        let by_node = &self.dc_floating_component_by_node;
        let resistors = &self.resistors;
        for (stamp, conductance) in resistors.stamps.iter().zip(&resistors.conductances) {
            if let Some(&Some(component)) = by_node.get(stamp.pp.row) {
                largest[component] = largest[component].max(conductance.abs());
            }
        }
        let local = gmin == 0.;
        let floor = if local { self.settled_node_gmin } else { gmin };
        let rows = if local {
            self.dc_floor_held_nodes.len()
        } else {
            by_node.len().saturating_sub(1)
        };
        for index in 0..rows {
            let node = if local {
                self.dc_floor_held_nodes[index] + 1
            } else {
                index + 1
            };
            let Some(component) = by_node[node] else {
                continue;
            };
            let raised = ROUNDING_MARGIN * largest[component] - floor;
            let qualifies = |flags: &[bool]| flags.get(component).copied().unwrap_or(false);
            if raised > 0.0
                && qualifies(&self.dc_floating_component_is_certain)
                && qualifies(&self.dc_floating_component_is_passive)
                && self.receives_nodal_gmin(node - 1)
            {
                matrix.add(node - 1, node - 1, raised);
            }
        }
    }

    /// Find the passive components whose common mode is set by charge.
    /// A read-only port keeps its conventional DC reference. A current
    /// source that reads the island *and drives a plate* couples its charge
    /// equation back to the circuit and needs a simultaneous solve.
    pub(crate) fn capacitive_islands(
        &self,
        matrix: &StaticMatrix,
        held_rows: &[usize],
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Option<ChargeRows>, SimulationError> {
        let count = self.dc_floating_component_nodes.len();
        if count == 0 || self.capacitors.is_empty() {
            return Ok(None);
        }
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            count,
            limits.max_matrix_unknowns,
        )?;
        let mut eligible: Vec<_> = self
            .dc_floating_component_is_passive
            .iter()
            .zip(&self.dc_floating_component_is_certain)
            .map(|(passive, certain)| *passive && *certain)
            .collect();
        let island_at =
            |row: Option<usize>| row.and_then(|row| self.dc_floating_component_for_matrix_row(row));
        for &row in held_rows {
            if let Some(i) = island_at(Some(row)) {
                eligible[i] = false;
            }
        }
        if !eligible.iter().any(|&v| v) {
            return Ok(None);
        }
        let mut members = vec![Vec::new(); count];
        for (row, component) in self
            .dc_floating_component_by_node
            .iter()
            .skip(1)
            .enumerate()
        {
            if row.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some(i) = *component {
                members[i].push(row);
            }
        }
        let mut plates = vec![Vec::new(); count];
        let mut positions = FxHashSet::default();
        let capacitors = &self.capacitors;
        for (index, stamp) in capacitors.stamps.iter().enumerate() {
            if index.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let positive = stamp.pp.row.checked_sub(1);
            let negative = stamp.nn.row.checked_sub(1);
            let (positive_island, negative_island) = (island_at(positive), island_at(negative));
            if positive_island.is_none() && negative_island.is_none() {
                continue;
            }
            let capacitance = capacitors.capacitances[index];
            let linear = capacitors.value_expressions[index].is_none()
                && capacitors.ic_branch_indices[index].is_none()
                && capacitance.is_finite()
                && capacitance > 0.0;
            if !linear {
                for island in [positive_island, negative_island].into_iter().flatten() {
                    eligible[island] = false;
                }
                continue;
            }
            if positive_island == negative_island {
                // Both plates on one island: their charges cancel.
                continue;
            }
            for (island, near, far) in [
                (positive_island, positive, negative),
                (negative_island, negative, positive),
            ] {
                if let (Some(island), Some(near)) = (island, near) {
                    if let Some(far) = far {
                        positions.insert((far, near));
                    }
                    plates[island].push(IslandCoupling {
                        near,
                        far,
                        capacitance,
                    });
                }
            }
        }

        // A CSC slot is not an owner. The control derivative can be zero
        // at the starting bias and can share a slot with a capacitor.
        let mut feedback = vec![false; count];
        let mut record = |column: usize, p: usize, n: usize| {
            if let Some(i) = island_at(Some(column))
                && [p, n]
                    .into_iter()
                    .filter_map(|node| node.checked_sub(1))
                    .any(|row| positions.contains(&(row, column)))
            {
                feedback[i] = true;
            }
        };
        let g = &self.vccs;
        for i in 0..g.node_pos.len() {
            for ctrl in [g.ctrl_pos[i], g.ctrl_neg[i]] {
                if ctrl != 0 {
                    record(ctrl - 1, g.node_pos[i], g.node_neg[i]);
                }
            }
        }
        for source in &self.behavioral_sources.current_sources {
            for column in source.bound_solution_indices() {
                record(column, source.node_pos, source.node_neg);
            }
        }
        for (offset, (row, column)) in matrix.stored_positions().enumerate() {
            if offset.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some(i) = island_at(Some(column))
                && !feedback[i]
                && island_at(Some(row)) != Some(i)
                && !positions.contains(&(row, column))
            {
                eligible[i] = false;
            }
        }
        // Flood from a capacitor plate on a solved node. An isolated
        // connected group has no reference for its net voltage.
        let mut reached = vec![false; count];
        let mut queue = Vec::new();
        for (i, edges) in plates.iter().enumerate() {
            if eligible[i]
                && edges
                    .iter()
                    .any(|edge| island_at(edge.far).is_none_or(|j| !eligible[j]))
            {
                reached[i] = true;
                queue.push(i);
            }
        }
        let mut k = 0;
        while k < queue.len() {
            let i = queue[k];
            k += 1;
            for edge in &plates[i] {
                if let Some(j) = island_at(edge.far)
                    && eligible[j]
                    && !reached[j]
                {
                    reached[j] = true;
                    queue.push(j);
                }
            }
        }
        if queue.is_empty() {
            return Ok(None);
        }
        let coupled = queue.iter().any(|&i| feedback[i]);
        Ok(Some(ChargeRows {
            members,
            plates,
            active: queue,
            coupled,
        }))
    }
}

/// The charge constraints on exactly the islands the bias must settle.
pub(crate) struct ChargeRows {
    members: Vec<Vec<usize>>,
    plates: Vec<Vec<IslandCoupling>>,
    active: Vec<usize>,
    pub(crate) coupled: bool,
}

impl ChargeRows {
    /// One redundant KCL row per component becomes its normalized
    /// charge equation. All independent KCL rows and branch constraints,
    /// including the feedback current, remain in the same system.
    pub(crate) fn solve_coupled(
        &self,
        probe: &StaticMatrix,
        rhs: &mut [Value],
        point: &[Value],
        direct: bool,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let n = point.len();
        // A general (nonsymmetric) reader can cause arbitrary factor fill.
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            n.saturating_mul(n),
            limits.max_result_values,
        )?;
        let mut replaced = vec![false; n];
        let mut entries = Vec::new();
        for &i in &self.active {
            let row = self.members[i][0];
            replaced[row] = true;
            let total: Value = self.plates[i].iter().map(|edge| edge.capacitance).sum();
            if !total.is_finite() || total <= 0. {
                return Err(SimulationError::Circuit(
                    "Non-finite capacitive island coefficient".into(),
                ));
            }
            rhs[row] = 0.;
            for edge in &self.plates[i] {
                let weight = edge.capacitance / total;
                entries.push((row, edge.near, weight));
                if let Some(far) = edge.far {
                    entries.push((row, far, -weight));
                }
                if direct {
                    rhs[row] -= weight * (point[edge.near] - edge.far.map_or(0., |far| point[far]));
                }
            }
        }
        for (offset, (row, column, a)) in probe.stored_entries().enumerate() {
            if offset.is_multiple_of(4096) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if !replaced[row] && a != 0. {
                entries.push((row, column, a));
            }
        }
        let mut matrix =
            StaticMatrix::from_triplets_with_options(n, n, &entries, probe.solver_options())?;
        let mut result = matrix.solve(rhs)?;
        if direct {
            for (value, old) in result.iter_mut().zip(point) {
                *value += old;
            }
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(result)
    }

    pub(crate) fn settle_passive(
        &self,
        circuit: &CircuitData,
        solution: &mut [Value],
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let size = self.active.len();
        let mut positions = vec![None; self.members.len()];
        for (pos, &i) in self.active.iter().enumerate() {
            positions[i] = Some(pos);
        }
        let values = size.saturating_mul(size);
        ResourceLimitError::ensure(ResourceKind::ResultValues, values, limits.max_result_values)?;
        let mut system = vec![0.; values];
        let mut charge = vec![0.; size];
        for (row, &i) in self.active.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for edge in &self.plates[i] {
                let far_voltage = edge.far.map_or(0., |j| solution[j]);
                system[row * size + row] += edge.capacitance;
                charge[row] -= edge.capacitance * (solution[edge.near] - far_voltage);
                if let Some(far) = edge
                    .far
                    .and_then(|j| circuit.dc_floating_component_for_matrix_row(j))
                    .and_then(|j| positions[j])
                {
                    system[row * size + far] -= edge.capacitance;
                }
            }
        }
        let shift = solve_dense(size, system, charge).ok_or_else(|| {
            SimulationError::Circuit(
                "Could not establish charge neutrality on a capacitive island".into(),
            )
        })?;
        for (&i, delta) in self.active.iter().zip(shift) {
            for &row in &self.members[i] {
                solution[row] += delta;
            }
        }
        Ok(())
    }
}

/// Solve the dense `size` x `size` system by elimination with partial
/// pivoting; `None` when it is singular, as a group of islands with no
/// capacitive path to a solved node is.
fn solve_dense(size: usize, mut system: Vec<Value>, mut rhs: Vec<Value>) -> Option<Vec<Value>> {
    let scale = system
        .iter()
        .fold(0.0_f64, |largest, value| largest.max(value.abs()));
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    for pivot in 0..size {
        let best = (pivot..size).max_by(|&left, &right| {
            system[left * size + pivot]
                .abs()
                .total_cmp(&system[right * size + pivot].abs())
        })?;
        if system[best * size + pivot].abs() <= 1.0e-12 * scale {
            return None;
        }
        if best != pivot {
            for column in 0..size {
                system.swap(pivot * size + column, best * size + column);
            }
            rhs.swap(pivot, best);
        }
        for row in pivot + 1..size {
            let factor = system[row * size + pivot] / system[pivot * size + pivot];
            if factor == 0.0 {
                continue;
            }
            for column in pivot..size {
                system[row * size + column] -= factor * system[pivot * size + column];
            }
            rhs[row] -= factor * rhs[pivot];
        }
    }
    let mut solution = vec![0.0; size];
    for row in (0..size).rev() {
        let tail: Value = (row + 1..size)
            .map(|column| system[row * size + column] * solution[column])
            .sum();
        solution[row] = (rhs[row] - tail) / system[row * size + row];
    }
    solution
        .iter()
        .all(|value| value.is_finite())
        .then_some(solution)
}

#[cfg(test)]
mod tests {
    use crate::netlist::{DcSecondSweep, DcSweepSpec};
    use crate::{Engine, Netlist, NoAbort};

    fn feedback(source: &str, sign: f64) -> Netlist {
        Netlist::parse(&format!(
            "feedback\nV1 i 0 {sign}\nR1 i a 1\nC1 a out 1n\nC2 out 0 1n\n{source}\n.end\n"
        ))
        .unwrap()
    }

    #[test]
    fn a_feedback_current_and_a_capacitor_sharing_a_stamp_obey_both_equations() {
        let engine = Engine::default();
        for source in [
            "G1 a 0 out 0 1",
            "B1 a 0 I=V(out)",
            "G1 0 a 0 out 1",
            "B1 0 a I=-V(out)",
        ] {
            for sign in [1., -1.] {
                let deck = feedback(source, sign);
                let op = engine.run_dc_op(&deck).unwrap();
                let tran = engine.run_tran(&deck, 1e-10, 1e-11).unwrap();
                for (a, out) in [
                    (
                        op.try_voltage_named("a").unwrap(),
                        op.try_voltage_named("out").unwrap(),
                    ),
                    (
                        tran.try_voltage_at_named("a", 0).unwrap(),
                        tran.try_voltage_at_named("out", 0).unwrap(),
                    ),
                ] {
                    assert!((sign - a - out).abs() < 1e-9, "{source}, {a} {out}");
                    assert!((a - 2. * out).abs() < 1e-9, "{source}, {a} {out}");
                }
                assert!((op.branch_current_named("V1").unwrap() + sign / 3.).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn an_inconsistent_nonlinear_reader_cannot_publish_the_unloaded_solution() {
        // a = 2*out at zero charge, while KCL demands a - 2*out = 1 + out^2.
        let deck = feedback("B1 a 0 I=-2*V(out)-V(out)*V(out)", 1.);
        let error = Engine::default().run_dc_op(&deck).unwrap_err();
        let text = error.to_string().to_ascii_lowercase();
        assert!(
            text.contains("singular") || text.contains("physical operating-point"),
            "{error}"
        );
    }

    #[test]
    fn reversed_and_nested_charge_sweeps_match_restarted_bias_points() {
        let deck =
            Netlist::parse("sweep\nV1 a 0 1\nV2 b 0 0\nC1 a out 1n\nC2 out b 1n\n.end\n").unwrap();
        let outer = DcSecondSweep::linear("V2".to_owned(), 0., 1., 1.);
        for restart in [true, false] {
            for (start, end, step) in [(1., 2., 1.), (2., 1., -1.)] {
                let mut inner = DcSweepSpec::linear(start, end, step);
                inner.restart = restart;
                let points = Engine::default()
                    .run_dc_sweep2_spec_with_report_and_abort(
                        &deck,
                        "V1",
                        &inner,
                        Some(&outer),
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(points.len(), 4);
                for (index, point) in points.iter().enumerate() {
                    let expected = (point.sweep_value + (index / 2) as f64) / 2.;
                    let value = point.result.try_voltage_named("out").unwrap();
                    assert!(
                        (expected - value).abs() < 1e-10,
                        "{restart} {index} {value}"
                    );
                }
            }
        }
    }
}
