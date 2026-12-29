//! Conductive device power from the electrical F contribution at the accepted
//! solution. Q/dt (capacitor storage and release) is deliberately absent.
//!
//! Include every electrical prime node in sum(V * F), and separately add the
//! losses of explicitly owned, builder-lowered resistors. This is the device's
//! modeled conductive power, including its junction leakage/GMIN. It is not a
//! claim that the model includes every physical loss or a junction thermal model.

use super::*;
use crate::device::NonlinearDevice;

#[derive(Default)]
struct Sum {
    value: Value,
    correction: Value,
}
impl Sum {
    fn add(&mut self, value: Value) {
        let next = self.value + value;
        self.correction += if self.value.abs() >= value.abs() {
            (self.value - next) + value
        } else {
            (value - next) + self.value
        };
        self.value = next;
    }
    fn total(&self) -> Value {
        self.value + self.correction
    }
}

/// The currents a stamp draws into each electrical row at a solution: each row's stamped
/// conductances times the solution, less its right-hand side. Evaluated at the point a device was
/// linearized at, that is the current the device carries into the row there.
pub(crate) struct RowStamp<'a> {
    solution: &'a [Value],
    nodes: usize,
    excluded: &'a [NodeId],
    rows: Vec<(NodeId, Sum)>,
    invalid: bool,
}
impl<'a> RowStamp<'a> {
    /// A stamp read at `solution` over the circuit's `nodes` node rows, leaving out the
    /// `excluded` rows and branch columns.
    pub(crate) fn new(solution: &'a [Value], nodes: usize, excluded: &'a [NodeId]) -> Self {
        Self {
            solution,
            nodes,
            excluded,
            rows: Vec::new(),
            invalid: false,
        }
    }

    /// Add `current` into the device at `row`.
    pub(crate) fn add_current(&mut self, row: NodeId, current: Value) {
        // Thermal, excess-phase and charge-deficit coordinates are not volts;
        // branch-equation rows beyond the nodal prefix are not electrical KCL.
        if row == 0 || row > self.nodes || self.excluded.contains(&row) {
            return;
        }
        self.invalid |= !current.is_finite();
        if let Some((_, sum)) = self.rows.iter_mut().find(|(node, _)| *node == row) {
            sum.add(current);
        } else {
            let mut sum = Sum::default();
            sum.add(current);
            self.rows.push((row, sum));
        }
    }
    /// Each row the stamp reached, with the current into the device there.
    pub(crate) fn currents(self) -> Result<Vec<(NodeId, Value)>, String> {
        if self.invalid {
            return Err("non-finite stamped current".into());
        }
        Ok(self
            .rows
            .into_iter()
            .map(|(node, current)| (node, current.total()))
            .collect())
    }

    fn power(self) -> Result<Value, String> {
        let mut power = Sum::default();
        for (node, current) in &self.rows {
            let voltage = self
                .solution
                .get(node - 1)
                .ok_or("power observation node outside solution")?;
            power.add(voltage * current.total());
        }
        let power = power.total();
        if self.invalid || !power.is_finite() {
            Err("non-finite conductive power observation".into())
        } else {
            Ok(power)
        }
    }
}
impl MatrixStamper for RowStamp<'_> {
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        if row == 0
            || col == 0
            || value == 0.0
            || (col > self.nodes && self.excluded.contains(&col))
        {
            return;
        }
        if let Some(voltage) = self.solution.get(col - 1) {
            self.add_current(row, value * voltage);
        } else {
            self.invalid = true;
        }
    }
    fn stamp_rhs(&mut self, row: NodeId, value: Value) {
        self.add_current(row, -value);
    }
}

fn conductive_power(
    device: &(impl NonlinearDevice + Clone),
    solution: &[Value],
    nodes: usize,
    excluded: &[NodeId],
) -> Result<Value, String> {
    let mut stamp = RowStamp::new(solution, nodes, excluded);
    // Native stamps can consume limiter/startup cache flags through interior
    // mutability. Observe an isolated copy so reporting cannot change the next
    // Newton iterate. These admitted native implementations write RHS through
    // MatrixStamper; none uses the legacy separate RHS argument.
    device
        .clone()
        .stamp_nonlinear(solution, &mut stamp, &mut []);
    stamp.power()
}

// Instance-IC voltage constraints are artificial startup sources, not device
// dissipation. Exclude their current columns as well as their non-KCL rows.
fn soi_exclusions(
    temp: NodeId,
    ic: &crate::device::mosfet::b3soi::common::B3SoiInstanceIc,
) -> Vec<NodeId> {
    std::iter::once(temp)
        .chain(
            ic.constraints()
                .iter()
                .flatten()
                .map(|c| c.branch_matrix_index()),
        )
        .collect()
}

/// The device families whose terminal currents are read off their own stamps: the static stamp
/// at the accepted solution, and the charge companion at the currents the step integrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StampedFamily {
    Vdmos,
    Bsim3,
    Bsim4,
    B3soiDd,
    B3soiFd,
    B3soiPd,
}

impl StampedFamily {
    pub(crate) const ALL: [Self; 6] = [
        Self::Vdmos,
        Self::Bsim3,
        Self::Bsim4,
        Self::B3soiDd,
        Self::B3soiFd,
        Self::B3soiPd,
    ];

    /// The family's name in [`CircuitData::device_inventory`].
    pub(crate) fn inventory_name(self) -> &'static str {
        match self {
            Self::Vdmos => "vdmos",
            Self::Bsim3 => "bsim3",
            Self::Bsim4 => "bsim4",
            Self::B3soiDd => "b3soidd",
            Self::B3soiFd => "b3soifd",
            Self::B3soiPd => "b3soipd",
        }
    }
}

impl CircuitData {
    /// How many devices of `family` the circuit has.
    pub(crate) fn stamped_count(&self, family: StampedFamily) -> usize {
        match family {
            StampedFamily::Vdmos => self.vdmoses.devices.len(),
            StampedFamily::Bsim3 => self.bsim3v3.devices.len(),
            StampedFamily::Bsim4 => self.bsim4v8.devices.len(),
            StampedFamily::B3soiDd => self.b3soi.devices.len(),
            StampedFamily::B3soiFd => self.b3soi_fd.devices.len(),
            StampedFamily::B3soiPd => self.b3soi_pd.devices.len(),
        }
    }

    /// The name of `family`'s device at `index`, the rows it stamps (its external and internal
    /// electrical nodes, its drain first, without ground), and the states it stamps that are not
    /// voltages: a thermal or charge-deficit node, an initial-condition constraint.
    pub(crate) fn stamped_device(
        &self,
        family: StampedFamily,
        index: usize,
    ) -> (&str, Vec<NodeId>, Vec<NodeId>) {
        let (name, nodes, excluded): (&str, Vec<NodeId>, Vec<NodeId>) = match family {
            StampedFamily::Vdmos => {
                let d = &self.vdmoses.devices[index];
                let di = d.drain_int.unwrap_or(d.drain);
                let nodes = vec![
                    d.drain,
                    d.gate,
                    d.source,
                    d.bulk,
                    d.drain_drift.unwrap_or(di),
                    di,
                    d.source_int.unwrap_or(d.source),
                    d.d1_prime.unwrap_or(d.source),
                    d.gate_prime(),
                ];
                (&d.name, nodes, Vec::new())
            }
            StampedFamily::Bsim3 => {
                let d = &self.bsim3v3.devices[index];
                let nodes = vec![d.node_drain, d.node_gate, d.node_source, d.node_bulk];
                (&d.name, nodes, vec![d.node_charge_deficit])
            }
            StampedFamily::Bsim4 => {
                let d = &self.bsim4v8.devices[index];
                let nodes = vec![
                    d.node_drain_external,
                    d.node_drain,
                    d.node_gate_external,
                    d.node_gate_mid,
                    d.node_gate,
                    d.node_source_external,
                    d.node_source,
                    d.node_bulk_external,
                    d.node_bulk,
                    d.node_drain_body,
                    d.node_source_body,
                ];
                (&d.name, nodes, vec![d.node_charge_deficit])
            }
            StampedFamily::B3soiDd => {
                let d = &self.b3soi.devices[index];
                let nodes = vec![
                    d.node_drain,
                    d.node_gate_external,
                    d.node_gate,
                    d.node_source,
                    d.node_e,
                    d.node_body,
                    d.node_p,
                ];
                (&d.name, nodes, soi_exclusions(d.node_temp, d.instance_ic()))
            }
            StampedFamily::B3soiFd => {
                let d = &self.b3soi_fd.devices[index];
                let nodes = vec![
                    d.node_drain,
                    d.node_gate,
                    d.node_source,
                    d.node_e,
                    d.node_body,
                ];
                (&d.name, nodes, soi_exclusions(d.node_temp, d.instance_ic()))
            }
            StampedFamily::B3soiPd => {
                let d = &self.b3soi_pd.devices[index];
                let nodes = vec![
                    d.node_drain,
                    d.node_gate,
                    d.node_source,
                    d.node_e,
                    d.node_body,
                    d.node_p,
                ];
                (&d.name, nodes, soi_exclusions(d.node_temp, d.instance_ic()))
            }
        };
        let mut rows = Vec::with_capacity(nodes.len());
        for node in nodes {
            if node != 0
                && node <= self.num_nodes()
                && !excluded.contains(&node)
                && !self.non_electrical_state_nodes.contains(&node)
                && !rows.contains(&node)
            {
                rows.push(node);
            }
        }
        (name, rows, excluded)
    }

    /// The currents `family`'s device at `index` draws into its rows at `solution` through its
    /// static stamp: its conduction, without its charges' currents.
    pub(crate) fn static_row_currents(
        &self,
        family: StampedFamily,
        index: usize,
        solution: &[Value],
    ) -> Result<Vec<(NodeId, Value)>, String> {
        let nodes = self.num_nodes();
        macro_rules! currents {
            ($device:expr, $excluded:expr) => {{
                let excluded: Vec<NodeId> = $excluded;
                let mut stamp = RowStamp::new(solution, nodes, &excluded);
                // An isolated copy, as for the power observation: a stamp can move a limiter.
                $device
                    .clone()
                    .stamp_nonlinear(solution, &mut stamp, &mut []);
                stamp.currents()
            }};
        }
        match family {
            StampedFamily::Vdmos => currents!(self.vdmoses.devices[index], Vec::new()),
            StampedFamily::Bsim3 => {
                let d = &self.bsim3v3.devices[index];
                currents!(d, vec![d.node_charge_deficit])
            }
            StampedFamily::Bsim4 => {
                let d = &self.bsim4v8.devices[index];
                currents!(d, vec![d.node_charge_deficit])
            }
            StampedFamily::B3soiDd => {
                let d = &self.b3soi.devices[index];
                currents!(d, soi_exclusions(d.node_temp, d.instance_ic()))
            }
            StampedFamily::B3soiFd => {
                let d = &self.b3soi_fd.devices[index];
                currents!(d, soi_exclusions(d.node_temp, d.instance_ic()))
            }
            StampedFamily::B3soiPd => {
                let d = &self.b3soi_pd.devices[index];
                currents!(d, soi_exclusions(d.node_temp, d.instance_ic()))
            }
        }
    }

    pub(super) fn add_conductive_power_observations(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        dc_bias: bool,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        let mut powers = HashMap::<&str, Value>::new();
        // Static F stamps include built-in nonlinear resistors and omit charge
        // companions. Explicit exclusions are the native model's non-electrical
        // coordinates; they may control electrical rows, but contribute no V*I.
        macro_rules! sample {
            ($devices:expr, $device:ident, $excluded:expr) => {
                for $device in $devices {
                    if !wants(&$device.name) {
                        continue;
                    }
                    let value = conductive_power($device, solution, self.num_nodes(), &$excluded)
                        .map_err(|error| format!("device '{}': {error}", $device.name))?;
                    powers.insert(&$device.name, value);
                }
            };
        }
        for mos in &self.mosfets.devices {
            if !wants(&mos.name) {
                continue;
            }
            let value =
                if dc_bias && let Some([vgs, vds, vbs]) = mos.held_branch_voltages_at(solution) {
                    // The source is a local reference, eliminating the common
                    // voltage before multiplying currents by terminal voltages.
                    let [id, ig, _, ib] = mos.reported_currents_at(solution, [0.; 5])?;
                    id * vds + ig * vgs + ib * vbs
                } else {
                    conductive_power(mos, solution, self.num_nodes(), &[])
                        .map_err(|error| format!("device '{}': {error}", mos.name))?
                };
            powers.insert(&mos.name, value);
        }
        sample!(&self.bsim3v3.devices, d, [d.node_charge_deficit]);
        sample!(&self.bsim4v8.devices, d, [d.node_charge_deficit]);
        sample!(
            &self.b3soi_fd.devices,
            d,
            soi_exclusions(d.node_temp, d.instance_ic())
        );
        sample!(
            &self.b3soi.devices,
            d,
            soi_exclusions(d.node_temp, d.instance_ic())
        );
        sample!(
            &self.b3soi_pd.devices,
            d,
            soi_exclusions(d.node_temp, d.instance_ic())
        );
        sample!(&self.vdmoses.devices, d, []);
        let voltage = |n| {
            solution_node_voltage(solution, n)
                .ok_or("device power observation node outside solution")
        };
        for bjt in &self.bjts.devices {
            if !wants(&bjt.name) {
                continue;
            }
            let power = if dc_bias
                && bjt.uses_legacy_gummel_poon()
                && !bjt.mna_promoted()
                && !bjt.has_intrinsic_state_unknowns()
            {
                // Without internal rows the four pin currents account for all
                // conduction. Refer them to E before forming products.
                let vc = voltage(bjt.node_collector)?;
                let vb = voltage(bjt.node_base)?;
                let ve = voltage(bjt.node_emitter)?;
                let vs = voltage(bjt.node_substrate)?;
                let [ic, ib, _, isub] = bjt.external_terminal_currents_at_bias(vc, vb, ve, vs);
                ic * (vc - ve) + ib * (vb - ve) + isub * (vs - ve)
            } else {
                conductive_power(
                    bjt,
                    solution,
                    self.num_nodes(),
                    &[bjt.node_rth, bjt.node_xf1, bjt.node_xf2],
                )
                .map_err(|error| format!("device '{}': {error}", bjt.name))?
            };
            powers.insert(&bjt.name, power);
        }
        if dc_bias {
            for jfet in &self.jfets {
                if !wants(&jfet.name) {
                    continue;
                }
                // Multiply intrinsic branch drops by the same conductive currents
                // as the DC report. The owned lead resistors are added below.
                let vd = voltage(jfet.drain)?;
                let vg = voltage(jfet.gate)?;
                let vs = voltage(jfet.source)?;
                let [vd, vg, vs] = jfet.local_terminals([vd, vg, vs]);
                let [ids, igs, igd] = jfet.conductive_branch_currents_at(solution);
                powers.insert(
                    &jfet.name,
                    ids * (vd - vs) + igs * (vg - vs) + igd * (vg - vd),
                );
            }
        } else {
            sample!(&self.jfets, d, []);
        }
        // A split RSW sidewall dissipates inside the diode it belongs to.
        for diode in &self.diodes.devices {
            let owner = diode.split_sidewall_owner().unwrap_or(&diode.name);
            if !wants(owner) {
                continue;
            }
            let value = if dc_bias {
                // At the accepted DC point this is the junction's F current,
                // including GMIN. Subtracting terminal powers can lose the
                // entire loss when the junction rides on a large common bias.
                let (vd, id, ..) = diode.op_values();
                vd * id
            } else {
                conductive_power(diode, solution, self.num_nodes(), &[])
                    .map_err(|error| format!("device '{}': {error}", diode.reported_label()))?
            };
            *powers.entry(owner).or_insert(0.0) += value;
        }
        for (index, owner) in self.resistors.device_owners.iter().enumerate() {
            let Some(power) = owner.as_deref().and_then(|owner| powers.get_mut(owner)) else {
                continue;
            };
            let stamp = &self.resistors.stamps[index];
            let voltage = |node| {
                solution_node_voltage(solution, node)
                    .ok_or("device series resistor node outside solution")
            };
            let drop = voltage(stamp.pp.row)? - voltage(stamp.nn.row)?;
            *power += self.resistors.output_conductance(index) * drop * drop;
        }
        for entry in &mut report.entries {
            let Some(power) = powers.remove(entry.name.as_str()) else {
                continue;
            };
            if !power.is_finite() {
                return Err(format!("device '{}': non-finite series loss", entry.name));
            }
            if let Some((_, value)) = entry
                .params
                .iter_mut()
                .find(|(label, _)| *label == OpLabel::POWER.as_str())
            {
                *value = power;
            } else {
                entry.params.push((OpLabel::POWER.as_str(), power));
            }
        }
        if let Some(name) = powers.keys().next() {
            return Err(format!("device '{name}' is missing from power report"));
        }
        Ok(())
    }
}
