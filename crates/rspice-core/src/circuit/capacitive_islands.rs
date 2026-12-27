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
use std::collections::{BTreeMap, BTreeSet};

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
    /// Each floating stack's authored voltages fix differences only. Its
    /// internal charges cancel, so across the remaining, initially uncharged
    /// plates the net charge of each stack is zero. This gives every omitted
    /// IC zero volts when possible, and charge balance when the defaults
    /// conflict. Include free intermediate plates on the same network,
    /// without changing an explicit voltage or a separate UIC island.
    pub(crate) fn settle_uic_stacks(
        &self,
        stacks: &[(usize, Vec<usize>)],
        constrained: impl Iterator<Item = usize>,
        solution: &mut [Value],
        limit: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        use super::resistor_conditioning::root;
        const FREE: usize = usize::MAX;
        let mut owner = vec![FREE; self.num_nodes() + 1];
        owner[0] = 0;
        for node in constrained
            .chain(self.voltage_sources.node_pos.iter().copied())
            .chain(self.voltage_sources.node_neg.iter().copied())
        {
            owner[node] = 0;
        }
        for (i, (_, members)) in stacks.iter().enumerate() {
            for &node in members {
                owner[node] = i + 1;
            }
        }
        let caps = &self.capacitors;
        let voltage = |node: usize| if node == 0 { 0. } else { solution[node - 1] };
        // A fixed, charged plate can also feed a string of unassigned
        // plates. Ground itself must never join unrelated strings.
        let mut anchored = vec![false; owner.len()];
        for (stamp, ic) in caps.stamps.iter().zip(&caps.ic) {
            if ic.is_some() {
                for node in [stamp.pp.row, stamp.nn.row] {
                    anchored[node] = owner[node] == 0 && voltage(node) != 0.;
                }
            }
        }
        let plates = || {
            caps.stamps.iter().enumerate().filter_map(|(i, stamp)| {
                let c = caps.capacitances[i];
                (caps.value_expressions[i].is_none() && c > 0.).then_some((
                    stamp.pp.row,
                    stamp.nn.row,
                    c,
                ))
            })
        };
        // Follow only unassigned plates, stopping at a fixed boundary.
        // A stack wins over a free terminal as its component's root.
        let mut parents: Vec<_> = (0..owner.len()).collect();
        for (i, (p, n, _)) in plates().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if owner[p] == 0 || owner[n] == 0 {
                for (fixed, free) in [(p, n), (n, p)] {
                    if owner[free] != 0 && anchored[fixed] {
                        anchored[root(&mut parents, free)] = true;
                    }
                }
            } else {
                let a = root(&mut parents, p);
                let b = root(&mut parents, n);
                let (keep, join) = if owner[a] <= owner[b] { (a, b) } else { (b, a) };
                parents[join] = keep;
                anchored[keep] = anchored[keep] || anchored[join];
            }
        }
        let mut count = stacks.len();
        for node in 1..owner.len() {
            if owner[node] == FREE {
                let component = root(&mut parents, node);
                let group = owner[component];
                owner[node] = if anchored[component] || (group != 0 && group <= stacks.len()) {
                    count += 1;
                    count
                } else {
                    0
                };
            }
        }
        if count == 0 {
            return Ok(());
        }
        check_storage::<ChargeRow>(count, limit)?;
        let mut rows: Vec<_> = (0..count).map(|_| ChargeRow::default()).collect();
        parents.clear();
        parents.extend(0..=count);
        for (i, (p, n, c)) in plates().enumerate() {
            if i.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if owner[p] == owner[n] {
                continue;
            }
            let a = root(&mut parents, owner[p]);
            let b = root(&mut parents, owner[n]);
            parents[a.max(b)] = a.min(b);
            for (near, far) in [(p, n), (n, p)] {
                if owner[near] != 0 {
                    let row = &mut rows[owner[near] - 1];
                    row.rhs -= c * (voltage(near) - voltage(far));
                    if owner[far] == 0 {
                        row.boundary += c;
                    } else {
                        *row.edges.entry(owner[far] - 1).or_default() += c;
                    }
                }
            }
        }
        // Index zero is the fixed boundary. Each group that cannot reach it
        // retains the first stack's existing reference, in node-name order.
        for i in 0..rows.len() {
            if parents[i + 1] == i + 1 {
                for (other, c) in std::mem::take(&mut rows[i].edges) {
                    rows[other].edges.remove(&i);
                    rows[other].boundary += c;
                }
                rows[i].rhs = 0.;
                rows[i].boundary = 1.;
            }
        }
        let offsets = solve_charge_graph(rows, limit, abort)?;
        for (&group, voltage) in owner[1..].iter().zip(solution) {
            if group != 0 {
                *voltage += offsets[group - 1];
            }
        }
        Ok(())
    }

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
        // Count directed plates as well as unknowns. Check representable
        // array lengths even when the caller supplies unlimited budgets.
        let max_plates = self.capacitors.len().saturating_mul(2);
        check_storage::<IslandCoupling>(max_plates, usize::MAX)?;
        check_storage::<Vec<IslandCoupling>>(count, usize::MAX)?;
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
        let mut entries = 0usize;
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
                    entries = entries.saturating_add(1);
                    check_storage::<IslandCoupling>(entries, limits.max_result_values)?;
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

        // A current meter or an internal source can lie on a feedback
        // path too. Its branch row depends only on voltage differences.
        let r = &self.resistor_branches;
        let v = &self.voltage_sources;
        let l = &self.inductors;
        let branches = [
            (&r.node_pos, &r.node_neg, &r.branch_indices),
            (&v.node_pos, &v.node_neg, &v.branch_indices),
            (&l.node_pos, &l.node_neg, &l.branch_indices),
        ]
        .into_iter()
        .flat_map(|(p, n, ordinals)| p.iter().zip(n).zip(ordinals));
        // A CSC slot is not an owner. The control derivative can be zero
        // at the starting bias and can share a slot with a capacitor.
        let mut feedback = vec![false; count];
        let g = &self.vccs;
        let currents = &self.behavioral_sources.current_sources;
        if !g.node_pos.is_empty() || !currents.is_empty() {
            // A drive and a sense port can close the same feedback loop
            // through several capacitors or a series resistance. Follow
            // those passive connections without joining unrelated sensors
            // through the ground reference.
            use super::resistor_conditioning::root;
            let mut path: Vec<_> = (0..=self.num_nodes()).collect();
            let links = self
                .resistors
                .stamps
                .iter()
                .map(|stamp| (stamp.pp.row, stamp.nn.row))
                .chain(branches.clone().map(|((&p, &n), _)| (p, n)))
                .chain(
                    plates
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| eligible[*i])
                        .flat_map(|(_, edges)| {
                            edges.iter().filter_map(|e| Some((e.near + 1, e.far? + 1)))
                        }),
                );
            for (k, (p, n)) in links.enumerate() {
                if k.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if p != 0 && n != 0 {
                    let p = root(&mut path, p);
                    let n = root(&mut path, n);
                    path[p.max(n)] = p.min(n);
                }
            }
            let mut record = |column: usize, p: usize, n: usize| {
                if let Some(i) = island_at(Some(column)) {
                    let sense = root(&mut path, column + 1);
                    if root(&mut path, p) == sense || root(&mut path, n) == sense {
                        feedback[i] = true;
                    }
                }
            };
            for i in 0..g.node_pos.len() {
                for ctrl in [g.ctrl_pos[i], g.ctrl_neg[i]] {
                    if ctrl != 0 {
                        record(ctrl - 1, g.node_pos[i], g.node_neg[i]);
                    }
                }
            }
            for source in currents {
                for column in source.bound_solution_indices() {
                    record(column, source.node_pos, source.node_neg);
                }
            }
        }
        // Do not mistake a branch within this component for an external
        // reader of its common mode.
        for ((&positive, &negative), &ordinal) in branches {
            let p = positive.checked_sub(1);
            let n = negative.checked_sub(1);
            if let (Some(p), Some(n)) = (p, n)
                && let Some(i) = island_at(Some(p))
                && eligible[i]
                && island_at(Some(n)) == Some(i)
            {
                let row = self.num_nodes() + ordinal - 1;
                positions.insert((row, p));
                positions.insert((row, n));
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
        let mut k: usize = 0;
        while k < queue.len() {
            if k.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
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
            reached,
            coupled,
        }))
    }
}

/// The charge constraints on exactly the islands the bias must settle.
pub(crate) struct ChargeRows {
    members: Vec<Vec<usize>>,
    plates: Vec<Vec<IslandCoupling>>,
    active: Vec<usize>,
    reached: Vec<bool>,
    pub(crate) coupled: bool,
}

impl ChargeRows {
    pub(crate) fn contains_row(&self, circuit: &CircuitData, row: usize) -> bool {
        circuit
            .dc_floating_component_for_matrix_row(row)
            .is_some_and(|i| self.reached[i])
    }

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
        check_storage::<(usize, usize, Value)>(n.saturating_mul(n), limits.max_result_values)?;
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
        // Dense pivoting is attractive only for tiny systems. Charge
        // graphs are Laplacians, so no dense factor is needed for a chain
        // or a larger network.
        let far = |edge: &IslandCoupling| {
            edge.far
                .and_then(|row| circuit.dc_floating_component_for_matrix_row(row))
                .and_then(|i| positions[i])
        };
        let dense = if size <= 24 && size * size <= limits.max_result_values {
            let mut system = vec![0.; size * size];
            let mut charge = vec![0.; size];
            for (row, &i) in self.active.iter().enumerate() {
                for (index, edge) in self.plates[i].iter().enumerate() {
                    if index.is_multiple_of(1024) && abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    let voltage = edge.far.map_or(0., |j| solution[j]);
                    system[row * size + row] += edge.capacitance;
                    charge[row] -= edge.capacitance * (solution[edge.near] - voltage);
                    if let Some(col) = far(edge) {
                        system[row * size + col] -= edge.capacitance;
                    }
                }
            }
            solve_dense(size, system, charge)
        } else {
            None
        };
        let shift = if let Some(shift) = dense {
            shift
        } else {
            check_storage::<ChargeRow>(size, limits.max_result_values)?;
            let mut rows = Vec::with_capacity(size);
            for &i in &self.active {
                let mut row = ChargeRow::default();
                for (index, edge) in self.plates[i].iter().enumerate() {
                    if index.is_multiple_of(1024) && abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    let voltage = edge.far.map_or(0., |j| solution[j]);
                    row.rhs -= edge.capacitance * (solution[edge.near] - voltage);
                    if let Some(col) = far(edge) {
                        *row.edges.entry(col).or_default() += edge.capacitance;
                    } else {
                        row.boundary += edge.capacitance;
                    }
                }
                rows.push(row);
            }
            solve_charge_graph(rows, limits.max_result_values, abort)?
        };
        for (&i, delta) in self.active.iter().zip(shift) {
            for &row in &self.members[i] {
                solution[row] += delta;
            }
        }
        Ok(())
    }
}

/// Check element and byte counts before any factor or dense allocation.
fn check_storage<T>(count: usize, limit: usize) -> Result<(), SimulationError> {
    let addressable = (isize::MAX as usize) / std::mem::size_of::<T>().max(1);
    ResourceLimitError::ensure(ResourceKind::ResultValues, count, limit.min(addressable))?;
    Ok(())
}

#[derive(Default)]
struct ChargeRow {
    boundary: Value,
    rhs: Value,
    edges: BTreeMap<usize, Value>,
}

/// Eliminate a capacitive star by its equivalent mesh. All additions to
/// the graph have the same sign, including indirect paths to the fixed
/// boundary. This avoids subtracting almost equal diagonal contributions
/// when a very weak plate is the only path to a known voltage. A minimum
/// degree order leaves chains and trees free of fill, regardless of node
/// numbering. The stored star suffices for back substitution.
fn solve_charge_graph(
    mut rows: Vec<ChargeRow>,
    limit: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, SimulationError> {
    let n = rows.len();
    let mut order = BTreeSet::new();
    let mut terms = n;
    for (i, row) in rows.iter().enumerate() {
        if i.is_multiple_of(1024) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        order.insert((row.edges.len(), i));
        terms = terms.saturating_add(row.edges.len());
    }
    check_storage::<(usize, Value)>(terms, limit)?;
    let mut factors = Vec::with_capacity(n);
    let mut work = 0usize;
    while let Some((_, index)) = order.pop_first() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let star = std::mem::take(&mut rows[index]);
        let diag = star.boundary + star.edges.values().sum::<Value>();
        if !diag.is_finite() || diag <= 0. {
            return Err(SimulationError::Circuit(
                "Capacitive island has no finite path to a reference".into(),
            ));
        }
        for (&other, &weight) in &star.edges {
            let row = &mut rows[other];
            order.remove(&(row.edges.len(), other));
            row.edges.remove(&index);
            terms -= 1;
            let ratio = weight / diag;
            row.boundary += ratio * star.boundary;
            row.rhs += ratio * star.rhs;
        }
        for (&i, &a) in &star.edges {
            for (&j, &b) in star.edges.range(..i) {
                work = work.wrapping_add(1);
                if work.is_multiple_of(1024) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if !rows[i].edges.contains_key(&j) {
                    terms = terms.saturating_add(2);
                    check_storage::<(usize, Value)>(terms, limit)?;
                }
                let fill = (a.max(b) / diag) * a.min(b);
                *rows[i].edges.entry(j).or_default() += fill;
                *rows[j].edges.entry(i).or_default() += fill;
            }
        }
        // Fill can increase either endpoint's degree. Reinsert only after
        // the entire mesh has been added, once per affected endpoint.
        for &i in star.edges.keys() {
            order.insert((rows[i].edges.len(), i));
        }
        factors.push((index, diag, star));
    }
    let mut solution = vec![0.; n];
    for (index, diag, star) in factors.into_iter().rev() {
        if index.is_multiple_of(1024) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut rhs = star.rhs;
        for (j, weight) in star.edges {
            rhs += weight * solution[j];
        }
        solution[index] = rhs / diag;
        if !solution[index].is_finite() {
            return Err(SimulationError::Circuit(
                "Non-finite capacitor charge solution".into(),
            ));
        }
    }
    Ok(solution)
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

    use super::{ChargeRow, check_storage, solve_charge_graph};
    use crate::SimulationError;
    use crate::abort_signal::CountingAbort;

    fn chain(n: usize) -> Vec<ChargeRow> {
        let mut rows: Vec<_> = (0..n).map(|_| ChargeRow::default()).collect();
        rows[0].rhs = 1.;
        rows[0].boundary = 1.;
        rows[n - 1].boundary = 1.;
        for i in 1..n {
            rows[i - 1].edges.insert(i, 1.);
            rows[i].edges.insert(i - 1, 1.);
        }
        rows
    }

    #[test]
    fn sparse_charge_factors_bound_every_drop_without_dense_storage() {
        for n in [512, 1024, 2048, 4096] {
            let result = solve_charge_graph(chain(n), 3 * n, &NoAbort).unwrap();
            let mut last = 1.;
            let drop = 1. / (n + 1) as f64;
            for voltage in result.into_iter().chain([0.]) {
                assert!(
                    (last - voltage - drop).abs() < 1e-12,
                    "{n}: {last} {voltage}"
                );
                last = voltage;
            }
        }
    }

    #[test]
    fn sparse_charge_fill_and_abort_are_bounded() {
        assert!(check_storage::<ChargeRow>(usize::MAX, usize::MAX).is_err());
        assert!(matches!(
            solve_charge_graph(chain(4096), 4096, &NoAbort),
            Err(SimulationError::ResourceLimit(_))
        ));
        let abort = CountingAbort::new(10);
        assert!(matches!(
            solve_charge_graph(chain(512), 1536, &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.count(), 11);
        // K4,4 starts with 8 + 32 terms. Its first star requires
        // six new undirected edges after four back edges are removed.
        let bipartite = || {
            let mut rows: Vec<_> = (0..8)
                .map(|_| ChargeRow {
                    boundary: 1.,
                    rhs: 0.5,
                    ..Default::default()
                })
                .collect();
            for i in 0..4 {
                for j in 4..8 {
                    rows[i].edges.insert(j, 1.);
                    rows[j].edges.insert(i, 1.);
                }
            }
            rows
        };
        assert!(matches!(
            solve_charge_graph(bipartite(), 40, &NoAbort),
            Err(SimulationError::ResourceLimit(_))
        ));
        let result = solve_charge_graph(bipartite(), 80, &NoAbort).unwrap();
        assert!(result.iter().all(|v| (*v - 0.5).abs() < 1e-12));
        let mut floating = chain(10);
        for row in &mut floating {
            row.boundary = 0.;
        }
        assert!(matches!(
            solve_charge_graph(floating, 30, &NoAbort),
            Err(SimulationError::Circuit(_))
        ));
    }

    #[test]
    fn a_promoted_resistor_inside_an_island_preserves_its_common_mode() {
        for resistance in ["0", "1n", "1u", "1m", "1k"] {
            let deck = Netlist::parse(&format!(
                "floating short\nV1 i 0 1\nC1 i n 1n\nR2 n m {resistance}\nC2 m 0 1n\n.end\n"
            ))
            .unwrap();
            let op = Engine::default().run_dc_op(&deck).unwrap();
            for node in ["n", "m"] {
                let value = op.try_voltage_named(node).unwrap();
                assert!((value - 0.5).abs() < 1e-12, "{resistance} {node} {value}");
            }
            if let Some(current) = op.branch_current_named("R2") {
                assert!(current.abs() <= 1e-12, "{resistance} {current}");
            }
        }
    }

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
    fn a_feedback_path_can_cross_multiple_passive_elements() {
        for (path, expected) in [
            ("C1 a x 1n\nR2 x out 1k", 1. / 3.),
            ("C1 a x 1n\nR2 x out 1n", 1. / 3.),
            ("C1 a x 1n\nC3 x out 1n", 1. / 4.),
            ("C1 x out 1n\nR2 a x 1k", 1. / 3.),
        ] {
            let deck = Netlist::parse(&format!(
                "feedback\nV1 i 0 1\nR1 i a 1\n{path}\nC2 out 0 1n\nG1 a 0 out 0 1\n.end\n"
            ))
            .unwrap();
            let op = Engine::default().run_dc_op(&deck).unwrap();
            let out = op.try_voltage_named("out").unwrap();
            let a = op.try_voltage_named("a").unwrap();
            assert!((out - expected).abs() < 1e-9, "{path} {out}");
            assert!((a + out - 1.).abs() < 1e-9, "{path} {a} {out}");
        }
    }

    #[test]
    fn a_charge_constraint_removes_its_artificial_floor_but_respects_hard_ics() {
        for source in ["G1 a 0 out 0 1", "B1 a 0 I=V(out)"] {
            for (setup, expected) in [
                (".options abstol=1e-19 reltol=1e-7", 1. / 3.),
                (".ic v(out)=0.7", 0.7),
            ] {
                let deck = feedback(&format!("{source}\n{setup}"), 1.);
                let engine = Engine::default().resolved_for_netlist(&deck);
                let op = engine.run_dc_op(&deck).unwrap();
                let tran = engine.run_tran(&deck, 1e-10, 1e-11).unwrap();
                for (name, target) in [("out", expected), ("a", 1. - expected)] {
                    let dc = op.try_voltage_named(name).unwrap();
                    let start = tran.try_voltage_at_named(name, 0).unwrap();
                    assert!((dc - target).abs() < 1e-9, "{source}, {setup} {name} {dc}");
                    assert!(
                        (start - target).abs() < 1e-9,
                        "{source}, {setup} {name} {start}"
                    );
                }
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
