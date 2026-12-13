//! A VDMOS's stored charges as functions of its bias, and its currents and
//! charges as the periodic analyses read them.
//!
//! The transient integrates seven branch charges: gate-source, gate-drain,
//! gate-bulk, drain-source, bulk-source, bulk-drain and the body diode's.
//! Under an ngspice, LTspice or QSPICE card each is a function of its own
//! branch voltage: Cgs, Cgb and Cds are constant, the gate-drain charge is
//! the integral of the Cgdmax/Cgdmin law, and the junctions' charges are
//! their depletion and diffusion charges. A period start that solves the
//! branch voltages therefore fixes every charge, and harmonic balance's
//! `Q(x)` is their sum. A Xyce LEVEL=18 card integrates Meyer
//! capacitances, which are not the derivatives of any charge, so none of
//! this applies to it.

use super::*;

impl Vdmos {
    /// Whether every charge the device stores is a function of the branch
    /// voltages it sits across, as the transient integrates it: true for
    /// every ngspice, LTspice and QSPICE card, false for Xyce LEVEL=18's
    /// Meyer capacitances.
    pub fn stores_charges_as_functions_of_bias(&self) -> bool {
        !self.xyce_level18
            && self.ngspice_capacitance_law
            && (self.ngspice_cgd_a == 0.0 || self.gate_drain_charge_at(0.0).is_some())
    }

    /// The seven charge branches `(positive, negative)` in the transient's
    /// companion order: gate-source, gate-drain, gate-bulk, drain-source,
    /// bulk-source, bulk-drain and the body diode. Each branch's voltage is
    /// its positive node's less its negative node's, polarity included.
    pub fn charge_branch_nodes(&self) -> [(NodeId, NodeId); 7] {
        [
            self.gate_source_charge_nodes(),
            self.gate_drain_charge_nodes(),
            self.gate_bulk_charge_nodes(),
            self.drain_source_charge_nodes(),
            self.body_source_charge_nodes(),
            self.body_drain_charge_nodes(),
            self.d1_charge_nodes(),
        ]
    }

    /// Each branch of [`Self::charge_branch_nodes`] that can store charge,
    /// for the period map's coordinates: a capacitance that is not zero at
    /// every bias, between two distinct nodes.
    pub fn shooting_charge_storage_nodes(&self) -> [Option<(NodeId, NodeId)>; 7] {
        let (bs_bottom, bs_sidewall) = self.body_source_zero_bias_caps();
        let (bd_bottom, bd_sidewall) = self.body_drain_zero_bias_caps();
        let stores = [
            self.cgs0.max(0.0) + self.cgs_overlap.max(0.0) > 0.0,
            self.ngspice_cgd_max.max(self.ngspice_cgd_min) > 0.0 || self.cgd_overlap > 0.0,
            self.cgb_overlap > 0.0,
            self.cds > 0.0,
            bs_bottom > 0.0 || bs_sidewall > 0.0,
            bd_bottom > 0.0 || bd_sidewall > 0.0,
            self.d1_cjo > 0.0 || (self.d1_current_enabled && self.d1_tt > 0.0),
        ];
        let nodes = self.charge_branch_nodes();
        std::array::from_fn(|branch| {
            let (pos, neg) = nodes[branch];
            (stores[branch] && pos != neg).then_some((pos, neg))
        })
    }

    /// Each branch's charge and capacitance at `voltages`: the charge the
    /// transient integrates on it, and its derivative in the branch voltage.
    pub fn charge_branches_at(&self, voltages: &[Value]) -> [(Value, Value); 7] {
        let (vgs, vgd, vgb, vds) = self.transient_charge_branch_voltages_at(voltages);
        let (vbs, vbd) = self.body_charge_branch_voltages_at(voltages);
        let vd1 = self.d1_charge_branch_voltage_at(voltages);
        let (cgs, cgd, cds) = self.capacitances(vgs, vds);
        let (cgs, cds) = (cgs.max(0.0), cds.max(0.0));
        let cgb = self.gate_bulk_capacitance();
        let qgd = self.gate_drain_charge_at(vgd).unwrap_or(cgd.max(0.0) * vgd);
        [
            (cgs * vgs, cgs),
            (qgd, cgd.max(0.0)),
            (cgb * vgb, cgb),
            (cds * vds, cds),
            self.body_source_transient_charge_and_capacitance_at(vbs),
            self.body_drain_transient_charge_and_capacitance_at(vbd),
            self.d1_charge_and_capacitance_at(vd1),
        ]
    }

    /// The body diode's charge-branch voltage a Newton iterate at `voltages`
    /// integrates its charge at: the junction voltage the load limited, as a
    /// junction diode's transient charge takes it.
    pub fn limited_d1_charge_voltage(&self, voltages: &[Value]) -> Value {
        -self.d1_evaluation_voltage_at(voltages)
    }

    /// Make the solved bias in `solution` the iterate the next Newton load
    /// limits against, so a step from an accepted point, or a period from a
    /// shooting state, starts from that point alone and not from whatever
    /// iterate the device saw last.
    pub fn seed_accepted_periodic_bias(&mut self, solution: &[Value]) {
        self.has_branch_history = false;
        self.initial_off_seed_pending = false;
        self.initial_off_seed_evaluations = 0;
        self.update_open = false;
        self.d1_vd = self.d1_junction_voltage_at(solution);
        self.update(solution);
        // The second update makes the bias both generations of history.
        self.update(solution);
    }

    /// Every node the device's equations read or write, in slot order:
    /// drain, gate, source and bulk terminals, then the internal drain,
    /// source and gate and the body diode's internal node, each of which is
    /// its terminal's node when the card has no such resistance.
    pub fn periodic_coupling_nodes(&self) -> [NodeId; 8] {
        [
            self.drain,
            self.gate,
            self.source,
            self.bulk,
            self.drain_int.unwrap_or(self.drain),
            self.source_int.unwrap_or(self.source),
            self.gate_prime(),
            self.d1_prime_node(),
        ]
    }

    /// Stamp `-F` and `-Q` on the right-hand sides and their derivatives in
    /// the matrices at `solution`, unlimited and without history: `F` is
    /// every current the device's transient load carries (channel, series
    /// resistances, the drain-source shunt, the body diode and the GMIN the
    /// dialect loads in a transient), `Q` the seven branch charges.
    pub fn stamp_periodic_fq(
        &self,
        solution: &[Value],
        f: &mut impl MatrixStamper,
        q: &mut impl MatrixStamper,
    ) -> Result<(), String> {
        let nodes = self.periodic_coupling_nodes();
        self.visit_periodic_branches(solution, |carried, pos, neg, value, gradient| {
            let (pos, neg) = (nodes[pos], nodes[neg]);
            match carried {
                Carried::Current => branch(f, pos, neg, value, gradient),
                Carried::Charge => branch(q, pos, neg, value, gradient),
            }
        })
    }

    /// The current into each terminal, drain, gate, source and bulk, and
    /// the charge whose rate adds to it, at `solution`.
    pub fn periodic_lead_fq(&self, solution: &[Value]) -> Result<([Value; 4], [Value; 4]), String> {
        let (mut currents, mut charges) = ([0.0; 4], [0.0; 4]);
        self.visit_periodic_branches(solution, |carried, pos, neg, value, _| {
            let leads = match carried {
                Carried::Current => &mut currents,
                Carried::Charge => &mut charges,
            };
            if pos < 4 {
                leads[pos] += value;
            }
            if neg < 4 {
                leads[neg] -= value;
            }
        })?;
        Ok((currents, charges))
    }

    /// Visit every branch of the device at `solution`: what it carries, its
    /// two ends as slots of [`Self::periodic_coupling_nodes`], the current or
    /// charge leaving the first end for the second, and that value's
    /// derivative in each node voltage it reads.
    fn visit_periodic_branches(
        &self,
        solution: &[Value],
        mut visit: impl FnMut(Carried, usize, usize, Value, &[(NodeId, Value)]),
    ) -> Result<(), String> {
        if !self.stores_charges_as_functions_of_bias() {
            return Err(format!(
                "VDMOS '{}' integrates Xyce LEVEL=18 Meyer capacitances, which are not charges",
                self.name
            ));
        }
        let nodes = self.periodic_coupling_nodes();
        let voltage = |slot: usize| match nodes[slot] {
            0 => 0.0,
            node => solution[node - 1],
        };
        let (d, g, s, b) = (0, 1, 2, 3);
        let distinct = |slot: usize, terminal: usize| {
            if nodes[slot] == nodes[terminal] {
                terminal
            } else {
                slot
            }
        };
        let (di, si, gp, d1p) = (
            distinct(4, d),
            distinct(5, s),
            distinct(6, g),
            distinct(7, s),
        );
        let vgs = voltage(gp) - voltage(si);
        let vds = voltage(di) - voltage(si);
        let vbs = voltage(b) - voltage(si);

        let mut linear = |pos: usize, neg: usize, conductance: Value| {
            if pos != neg && conductance != 0.0 {
                visit(
                    Carried::Current,
                    pos,
                    neg,
                    conductance * (voltage(pos) - voltage(neg)),
                    &[(nodes[pos], conductance), (nodes[neg], -conductance)],
                );
            }
        };
        if self.rd > 1e-12 {
            let forward = self.polarity() * vds >= 0.0;
            linear(d, di, self.drain_conductance_at(solution, forward));
        }
        linear(d, s, self.drain_source_conductance().max(0.0));
        if self.gmin_loading.loads_in(true) {
            let (diode, drain_source, gate) = self.gmin_conductances();
            linear(d, d1p, diode);
            linear(d, s, drain_source);
            linear(gp, d, gate);
            linear(gp, s, gate);
        }
        if self.rs > 1e-12 {
            linear(s, si, 1.0 / self.rs);
        }
        if self.gate_resistance_enabled() {
            linear(g, gp, 1.0 / self.rg);
        }
        if self.d1_series_resistance_enabled() {
            linear(d1p, s, 1.0 / self.d1_rs);
        }
        if self.d1_current_enabled {
            let (current, conductance) =
                self.d1_current_and_conductance(self.d1_junction_voltage_at(solution));
            let conductance = conductance.max(0.0);
            visit(
                Carried::Current,
                d,
                d1p,
                -self.polarity() * current,
                &[(nodes[d], conductance), (nodes[d1p], -conductance)],
            );
        }
        let (id, _, gm, gds, gmb, _) = self.linearized_operating_point(vgs, vds, vbs);
        visit(
            Carried::Current,
            di,
            si,
            id,
            &[
                (nodes[gp], gm),
                (nodes[di], gds),
                (nodes[b], gmb),
                (nodes[si], -(gm + gds + gmb)),
            ],
        );

        let (gs, gd, gb, ds, bs, bd, d1) = (
            (gp, si),
            (gp, di),
            (gp, b),
            (di, si),
            (b, si),
            (b, di),
            (d, d1p),
        );
        let ends = [gs, gd, gb, ds, bs, bd, d1].map(|(pos, neg)| {
            if self.polarity() > 0.0 {
                (pos, neg)
            } else {
                (neg, pos)
            }
        });
        for ((pos, neg), (charge, capacitance)) in
            ends.into_iter().zip(self.charge_branches_at(solution))
        {
            if nodes[pos] != nodes[neg] {
                visit(
                    Carried::Charge,
                    pos,
                    neg,
                    charge,
                    &[(nodes[pos], capacitance), (nodes[neg], -capacitance)],
                );
            }
        }
        Ok(())
    }
}

/// What a periodic branch carries: a current, or a charge whose rate is one.
#[derive(Clone, Copy)]
enum Carried {
    Current,
    Charge,
}

/// `value` leaves `pos` and enters `neg`; `gradient` is its derivative in
/// each node voltage.
fn branch(
    stamp: &mut impl MatrixStamper,
    pos: NodeId,
    neg: NodeId,
    value: Value,
    gradient: &[(NodeId, Value)],
) {
    stamp.stamp_rhs(pos, -value);
    stamp.stamp_rhs(neg, value);
    for &(column, derivative) in gradient {
        stamp.stamp(pos, column, derivative);
        stamp.stamp(neg, column, -derivative);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;
    use std::collections::HashMap;

    /// A dense record of one stamp: matrix entries and right-hand side,
    /// one-based rows, ground dropped.
    struct Dense {
        matrix: Vec<Vec<Value>>,
        rhs: Vec<Value>,
    }

    impl Dense {
        fn new(size: usize) -> Self {
            Self {
                matrix: vec![vec![0.0; size]; size],
                rhs: vec![0.0; size],
            }
        }
    }

    impl MatrixStamper for Dense {
        fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
            if row > 0 && col > 0 {
                self.matrix[row - 1][col - 1] += value;
            }
        }

        fn stamp_rhs(&mut self, index: NodeId, value: Value) {
            if index > 0 {
                self.rhs[index - 1] += value;
            }
        }
    }

    /// A power device with every element the periodic stamp carries: series
    /// drain, source and gate resistances behind internal nodes, the body
    /// diode behind RB with charge storage, the Cgdmax/Cgdmin law, a
    /// drain-source shunt and the GMIN QSPICE loads in a transient.
    fn power_device(vdmos_type: VdmosType) -> Vdmos {
        let params = [
            ("VTO", 2.5),
            ("KP", 30.0),
            ("LAMBDA", 0.01),
            ("RD", 0.012),
            ("RS", 0.003),
            ("RG", 1.5),
            ("RB", 0.005),
            ("RDS", 1.0e7),
            ("CGS", 1.0e-9),
            ("CGDMAX", 1.0e-9),
            ("CGDMIN", 50.0e-12),
            ("A", 0.5),
            ("CJO", 500.0e-12),
            ("IS", 1.0e-12),
            ("N", 1.1),
            ("TT", 20.0e-9),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect::<HashMap<_, _>>();
        let mut vdmos = Vdmos::new("m1".to_string(), vdmos_type, 1, 2, 3)
            .with_params(&params, SpiceDialect::BestAvailable);
        vdmos.set_internal_nodes(4, 5);
        vdmos.set_gate_internal_node(6);
        vdmos.set_d1_prime_node(7);
        vdmos.set_junction_gmin(1.0e-12);
        vdmos
    }

    /// Biases across the channel's regions and both senses of the body
    /// diode: on in saturation, on in triode, off, and reverse conducting.
    fn biases(p: Value) -> [[Value; 7]; 4] {
        [
            [6.0, 5.0, 0.0, 5.99, 0.01, 4.99, 0.02],
            [0.2, 8.0, 0.0, 0.19, 0.005, 7.9, 0.01],
            [12.0, 0.5, 0.0, 11.99, 0.0, 0.5, 0.0],
            [-0.7, 0.0, 0.0, -0.69, -0.01, 0.0, -0.01],
        ]
        .map(|bias| bias.map(|v| p * v))
    }

    #[test]
    fn periodic_currents_are_the_transient_load_and_its_jacobian() {
        for vdmos_type in [VdmosType::NVdmos, VdmosType::PVdmos] {
            let mut vdmos = power_device(vdmos_type);
            assert!(vdmos.stores_charges_as_functions_of_bias());
            for bias in biases(vdmos.polarity()) {
                vdmos.seed_accepted_periodic_bias(&bias);
                assert!(!vdmos.limiter_applied);
                let mut load = Dense::new(7);
                vdmos.stamp_nonlinear(&bias, &mut load, &mut []);
                let (mut f, mut q) = (Dense::new(7), Dense::new(7));
                vdmos.stamp_periodic_fq(&bias, &mut f, &mut q).unwrap();
                for row in 0..7 {
                    // The load solves G x = rhs, so its currents are G x - rhs.
                    let current = (0..7)
                        .map(|col| load.matrix[row][col] * bias[col])
                        .sum::<Value>()
                        - load.rhs[row];
                    // Against the terms it is the difference of.
                    let scale = (0..7)
                        .map(|col| (load.matrix[row][col] * bias[col]).abs())
                        .sum::<Value>()
                        + load.rhs[row].abs();
                    assert!(
                        (-f.rhs[row] - current).abs() <= 1.0e-12 * scale.max(1.0e-9),
                        "{vdmos_type:?} {bias:?} row {row}: {} vs {current}",
                        -f.rhs[row]
                    );
                    // The channel's conductances are central differences of
                    // its current, which the load takes at its own rounding
                    // of the bias: they agree to about 1e-9.
                    for col in 0..7 {
                        let expected = load.matrix[row][col];
                        assert!(
                            (f.matrix[row][col] - expected).abs()
                                <= 1.0e-8 * expected.abs().max(1.0),
                            "{vdmos_type:?} {bias:?} ({row}, {col}): {} vs {expected}",
                            f.matrix[row][col]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn periodic_currents_and_charges_differentiate_to_their_jacobians() {
        for vdmos_type in [VdmosType::NVdmos, VdmosType::PVdmos] {
            let vdmos = power_device(vdmos_type);
            for bias in biases(vdmos.polarity()) {
                let stamp = |bias: &[Value]| {
                    let (mut f, mut q) = (Dense::new(7), Dense::new(7));
                    vdmos.stamp_periodic_fq(bias, &mut f, &mut q).unwrap();
                    (f, q)
                };
                let (f, q) = stamp(&bias);
                for col in 0..7 {
                    let step = 1.0e-6;
                    let mut high = bias;
                    high[col] += step;
                    let mut low = bias;
                    low[col] -= step;
                    let ((f_high, q_high), (f_low, q_low)) = (stamp(&high), stamp(&low));
                    // A current's difference quotient carries the rounding
                    // of currents up to a kiloampere over the step.
                    for (what, at, high, low, floor) in [
                        ("current", &f, &f_high, &f_low, 1.0e-6),
                        ("charge", &q, &q_high, &q_low, 1.0e-18),
                    ] {
                        for row in 0..7 {
                            let derivative = -(high.rhs[row] - low.rhs[row]) / (2.0 * step);
                            let expected = at.matrix[row][col];
                            assert!(
                                (derivative - expected).abs() <= 1.0e-5 * expected.abs() + floor,
                                "{vdmos_type:?} {bias:?} {what} ({row}, {col}): {derivative} vs {expected}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn each_lead_carries_its_terminals_row_of_the_periodic_stamp() {
        for vdmos_type in [VdmosType::NVdmos, VdmosType::PVdmos] {
            let mut vdmos = power_device(vdmos_type);
            vdmos.set_bulk_node(8);
            for bias in biases(vdmos.polarity()) {
                let mut bias = bias.to_vec();
                bias.push(-0.3 * vdmos.polarity());
                let (mut f, mut q) = (Dense::new(8), Dense::new(8));
                vdmos.stamp_periodic_fq(&bias, &mut f, &mut q).unwrap();
                let (currents, charges) = vdmos.periodic_lead_fq(&bias).unwrap();
                for (lead, row) in [1, 2, 3, 8].into_iter().enumerate() {
                    for (value, stamp) in [(currents[lead], &f), (charges[lead], &q)] {
                        let expected = -stamp.rhs[row - 1];
                        assert!(
                            (value - expected).abs() <= 1.0e-12 * expected.abs().max(1.0e-12),
                            "{vdmos_type:?} {bias:?} lead {lead}: {value} vs {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_xyce_level18_card_refuses_the_periodic_stamp() {
        let params = HashMap::from([("LEVEL".to_string(), 18.0)]);
        let vdmos =
            Vdmos::new_nvdmos("m1".to_string(), 1, 2, 3).with_params(&params, SpiceDialect::Xyce);
        assert!(!vdmos.stores_charges_as_functions_of_bias());
        let (mut f, mut q) = (Dense::new(3), Dense::new(3));
        assert!(
            vdmos
                .stamp_periodic_fq(&[1.0, 1.0, 0.0], &mut f, &mut q)
                .is_err()
        );
    }
}
