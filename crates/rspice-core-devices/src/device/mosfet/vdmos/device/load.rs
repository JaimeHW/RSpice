//! A VDMOS evaluated for the load of a transient.
//!
//! The channel, the body diode and the charges of an iterate come out of one
//! evaluation, by the functions that serve [`Vdmos::update`] and the general
//! load, with what the card settles worked out once.

use super::body_diode::{BodyConduction, BodyDepletion, BodyLimiter};
use super::*;
use crate::device::mosfet::{BranchLoad, BranchPlace, ChannelLoad, ChannelNodes};

/// The branches beside the channel, in the order this file lists them: from
/// the gate to the source, from the gate to the drain, and the body diode
/// from its cathode to its anode, all of it mirrored in a P-channel
/// transistor.
const GATE_SOURCE: usize = 0;
const GATE_DRAIN: usize = 1;
const BODY: usize = 2;

/// What a card has of a transistor that [`Vdmos::load_channel`] serves.
#[derive(Debug, Clone)]
pub struct VdmosCard {
    nodes: ChannelNodes,
    /// The conductances no bias changes, and the nodes each joins.
    leads: Vec<([NodeId; 2], Value)>,
    conduction: BodyConduction,
    limiter: Option<BodyLimiter>,
    depletion: BodyDepletion,
    transit_time: Value,
    gate_source: Value,
    shunt: Value,
}

impl VdmosCard {
    pub fn nodes(&self) -> ChannelNodes {
        self.nodes
    }

    /// The conductances of the transistor that no bias changes: its series
    /// resistances, the shunt of its drain and source and GMIN.
    pub fn leads(&self) -> &[([NodeId; 2], Value)] {
        &self.leads
    }
}

/// Declares the fields an iterate changes, with the state that holds them all.
macro_rules! stand {
    ($($field:ident: $kind:ty,)*) => {
        /// Where an iterate left a transistor, what it carried there, and what
        /// the next iterate is limited against and judged by.
        #[derive(Debug, Clone, Copy)]
        pub struct VdmosStand {
            $($field: $kind,)*
        }

        impl Vdmos {
            /// Where the transistor stands, for [`Self::return_to`].
            pub fn stand(&self) -> VdmosStand {
                VdmosStand {
                    $($field: self.$field,)*
                }
            }

            /// Have the transistor stand where it stood before.
            pub fn return_to(&mut self, stand: &VdmosStand) {
                $(self.$field = stand.$field;)*
            }
        }
    };
}

stand! {
    region: VdmosRegion,
    id: Value,
    id_diode: Value,
    body_slope: Value,
    power: Value,
    shunt_current: Value,
    prev_vgs: Value,
    prev_vds: Value,
    prev_vbs: Value,
    vgs_prev: Value,
    vds_prev: Value,
    vbs_prev: Value,
    eval_vgs: Value,
    eval_vds: Value,
    eval_vbs: Value,
    eval_vgs_prev: Value,
    eval_vds_prev: Value,
    eval_vbs_prev: Value,
    id_prev: Value,
    gm: Value,
    gds: Value,
    gmb: Value,
    gm_prev: Value,
    gds_prev: Value,
    gmb_prev: Value,
    id_eq: Value,
    limiter_applied: bool,
    update_open: bool,
    d1_vd_raw: Value,
    d1_vd: Value,
    d1_vd_prev: Value,
    has_branch_history: bool,
}

impl Vdmos {
    /// What [`Self::load_channel`] needs of this transistor's card, or None
    /// where it must not serve the transistor: Xyce's LEVEL=18 and its
    /// dialect, a drain resistance that changes with the bias, charges beside
    /// those of the gate and the body diode, and one that starts off.
    pub fn load_card(&self) -> Option<VdmosCard> {
        let none = |capacitances: (Value, Value)| capacitances == (0.0, 0.0);
        if self.xyce_level18
            || self.uses_ngspice_quasi_saturation()
            || !self.d1_current_enabled
            || !self.ngspice_capacitance_law
            || self.gmin_loading == VdmosGminLoading::None
            || self.initial_off
            || self.cds != 0.0
            || self.gate_bulk_capacitance() != 0.0
            || !none(self.body_source_zero_bias_caps())
            || !none(self.body_drain_zero_bias_caps())
        {
            return None;
        }
        let (_, gate_drain) = self.gate_drain_charge_and_capacitance(0.0)?;
        let gate_source = self.cgs_effective(0.0) + self.cgs_overlap.max(0.0);
        let conduction = self.body_conduction();
        let transit_time = self.d1_tt.max(0.0);
        let shunt = self.drain_source_conductance();

        let place = |(first, second): (NodeId, NodeId), conducts: bool, stores: bool| {
            let joins = first != second;
            BranchPlace {
                nodes: [first, second],
                conducts: joins && conducts,
                stores: joins && stores,
            }
        };
        let (drain, source) = (self.drain, self.source);
        let inner_drain = self.drain_int.unwrap_or(drain);
        let inner_source = self.source_int.unwrap_or(source);
        let (gate, body) = (self.gate_prime(), self.d1_prime_node());
        let nodes = ChannelNodes {
            channel: [inner_drain, inner_source],
            gate,
            branches: [
                place(self.gate_source_charge_nodes(), false, gate_source > 0.0),
                place(self.gate_drain_charge_nodes(), false, gate_drain > 0.0),
                place(
                    self.d1_charge_nodes(),
                    true,
                    self.d1_cjo > 0.0 || transit_time > 0.0,
                ),
            ],
        };

        let through = |resistance: Value| {
            if resistance > 1.0e-12 {
                1.0 / resistance
            } else {
                0.0
            }
        };
        let (across_body, across, from_gate) = self.gmin_conductances();
        let mut leads = vec![
            ([drain, inner_drain], through(self.rd)),
            ([source, inner_source], through(self.rs)),
            ([self.gate, gate], through(self.rg)),
            ([body, source], through(self.d1_rs)),
            ([drain, source], shunt),
            ([drain, body], across_body),
            ([drain, source], across),
            ([gate, drain], from_gate),
            ([gate, source], from_gate),
        ];
        leads.retain(|&([first, second], conductance)| first != second && conductance != 0.0);

        let finite = leads.iter().all(|(_, conductance)| conductance.is_finite())
            && [
                self.vth,
                self.kp,
                self.lambda,
                gate_source,
                gate_drain,
                self.gate_drain_charge_at(-1.0)?,
                conduction.at(0.5).0,
                conduction.at(-1.0).0,
                transit_time,
            ]
            .iter()
            .all(|value| value.is_finite());
        finite.then(|| VdmosCard {
            nodes,
            leads,
            limiter: self.body_limiter(&conduction),
            conduction,
            depletion: self.body_depletion().complete(),
            transit_time,
            gate_source,
            shunt,
        })
    }

    /// Move the transistor to `solution`, as [`Self::update`] does, and take
    /// what it carries and stores there. `criteria` has it judge whether it
    /// has converged. `card` is its [`Self::load_card`].
    pub fn load_channel(
        &mut self,
        card: &VdmosCard,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> ChannelLoad {
        let voltage = |node: NodeId| if node > 0 { solution[node - 1] } else { 0.0 };
        let [drain, source] = card.nodes.channel.map(voltage);
        let gate = voltage(card.nodes.gate);
        let raw = VdmosBias {
            vgs: gate - source,
            vds: drain - source,
            vbs: voltage(self.bulk) - source,
            junction: self.d1_junction_voltage_at(solution),
        };
        let body_before = (self.id_diode, self.body_slope);
        self.pass_iterate();

        let (vgs, vds, vbs, channel_limited) =
            self.limited_branch_voltages_for_eval(raw.vgs, raw.vds, raw.vbs);
        let (junction, body_limited) = match &card.limiter {
            Some(limiter) if raw.junction.is_finite() => {
                limiter.limited(raw.junction, self.d1_vd_prev)
            }
            _ => (raw.junction, false),
        };
        let ([current, gm, gds], region) = self.channel(vgs, vds);
        let (body_current, body_slope) = card.conduction.at(junction);
        let limited = channel_limited || body_limited;
        let external = voltage(self.drain) - voltage(self.source);
        self.stand_at(
            raw,
            VdmosBias {
                vgs,
                vds,
                vbs,
                junction,
            },
            limited,
            (
                current,
                region,
                gm,
                gds,
                0.0,
                current - gm * vgs - gds * vds,
            ),
            (external, card.shunt * external),
        );
        self.stand_at_body((body_current, body_slope), external);

        // The charges are those of the iterate, wherever the limiter put the
        // currents.
        let (diffused, diffused_slope) =
            if card.transit_time == 0.0 || junction.to_bits() == raw.junction.to_bits() {
                (body_current, body_slope)
            } else {
                card.conduction.at(raw.junction)
            };
        let (depletion, depletion_slope) = card.depletion.at(raw.junction);
        let p = self.polarity();
        let to_drain = p * (gate - drain);
        let (gate_drain, gate_drain_slope) = self
            .gate_drain_charge_and_capacitance(to_drain)
            .expect("a card with that charge");
        let body_conductance = body_slope.max(0.0);

        let mut load = ChannelLoad {
            current: current + gm * (raw.vgs - vgs) + gds * (raw.vds - vds),
            gm,
            gds,
            unlimited: !limited,
            converged: criteria.is_some_and(|criteria| {
                self.voltages_converged(criteria)
                    && Self::follows_tangent(
                        criteria,
                        (self.d1_vd_prev, body_before),
                        (junction, body_current),
                    )
            }),
            ..ChannelLoad::default()
        };
        load.branches[GATE_SOURCE] = BranchLoad {
            voltage: p * raw.vgs,
            capacitance: card.gate_source,
            ..BranchLoad::default()
        };
        load.branches[GATE_DRAIN] = BranchLoad {
            voltage: to_drain,
            charge: Some(gate_drain),
            capacitance: gate_drain_slope,
            ..BranchLoad::default()
        };
        load.branches[BODY] = BranchLoad {
            voltage: -raw.junction,
            current: -(body_current + body_conductance * (raw.junction - junction)),
            conductance: body_conductance,
            charge: Some(-(card.transit_time * diffused + depletion)),
            capacitance: card.transit_time * diffused_slope + depletion_slope,
        };
        load
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;
    use std::collections::HashMap;

    /// Iterates from a transistor that blocks through its channel and its body
    /// diode in conduction to the breakdown of that diode: nodes 1 to 3 are
    /// the drain, the gate and the source of an N-channel transistor.
    const ITERATES: [[Value; 3]; 10] = [
        [48.0, 0.0, 0.0],
        [47.0, 12.0, 0.0],
        [46.0, 12.0, 0.0],
        [3.0, 7.0, 0.2],
        [2.999_99, 7.0, 0.2],
        [-0.7, -3.0, 0.1],
        [-0.71, -3.0, 0.1],
        [-0.710_000_01, -3.0, 0.1],
        [66.0, -3.0, 0.1],
        [65.9, -3.0, 0.1],
    ];

    fn transistors() -> Vec<Vdmos> {
        let mut transistors = Vec::new();
        for (p, dialect) in [
            (1.0, SpiceDialect::Ngspice),
            (-1.0, SpiceDialect::Ngspice),
            (1.0, SpiceDialect::BestAvailable),
            (-1.0, SpiceDialect::BestAvailable),
        ] {
            let params: HashMap<_, _> = [
                ("VTO", p * 3.0),
                ("KP", 20.0),
                ("LAMBDA", 0.01),
                ("KSUBTHRES", 0.1),
                ("CGS", 1.0e-9),
                ("CGDMAX", 1.0e-9),
                ("CGDMIN", 1.0e-11),
                ("A", 0.7),
                ("IS", 1.0e-12),
                ("N", 1.1),
                ("CJO", 5.0e-10),
                ("M", 0.4),
                ("TT", 1.0e-8),
                ("BV", 60.0),
            ]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
            let transistor = if p > 0.0 {
                Vdmos::new_nvdmos("n".to_string(), 1, 2, 3)
            } else {
                Vdmos::new_pvdmos("p".to_string(), 1, 2, 3)
            };
            transistors.push(transistor.with_params(&params, dialect));
        }
        transistors
    }

    #[test]
    fn a_load_leaves_a_transistor_where_an_update_does() {
        let criteria = NonlinearConvergenceCriteria::new(1.0e-6, 1.0e-12, 1.0e-3);
        let (mut limited, mut converged) = (0, 0);
        for mut loaded in transistors() {
            let p = loaded.polarity();
            let card = loaded.load_card().expect("an ordinary card");
            let mut updated = loaded.clone();
            for iterate in ITERATES {
                let solution = iterate.map(|voltage| p * voltage);
                updated.update(&solution);
                let load = loaded.load_channel(&card, &solution, Some(criteria));
                assert_eq!(
                    format!("{:?}", loaded.stand()),
                    format!("{:?}", updated.stand()),
                    "{} at {solution:?}",
                    loaded.name
                );
                assert_eq!(load.converged, updated.is_converged(criteria));
                assert_eq!(load.unlimited, !updated.limiter_applied);
                limited += usize::from(!load.unlimited);
                converged += usize::from(load.converged);

                let (vgs, vgd, _, vds) = updated.transient_charge_branch_voltages_at(&solution);
                let (cgs, cgd, _) = updated.capacitances(vgs, vds);
                let gate_drain = updated.gate_drain_charge_at(vgd);
                let body = updated.d1_charge_branch_voltage_at(&solution);
                let (stored, capacitance) = updated.d1_charge_and_capacitance_at(body);
                for (branch, voltage, charge, capacitance) in [
                    (GATE_SOURCE, vgs, None, cgs),
                    (GATE_DRAIN, vgd, gate_drain, cgd),
                    (BODY, body, Some(stored), capacitance),
                ] {
                    let found = load.branches[branch];
                    assert_eq!((found.voltage, found.charge), (voltage, charge));
                    // One is taken with the charge, the other alone.
                    assert!(
                        (found.capacitance - capacitance).abs() <= 1.0e-14 * capacitance,
                        "branch {branch} at {solution:?}"
                    );
                }
            }
        }
        assert!(limited > 0 && converged > 0);
    }

    #[test]
    fn a_transistor_returns_to_where_it_stood() {
        for mut transistor in transistors() {
            let p = transistor.polarity();
            let card = transistor.load_card().expect("an ordinary card");
            let mut left = transistor.clone();
            for iterate in ITERATES {
                let solution = iterate.map(|voltage| p * voltage);
                let stand = transistor.stand();
                for elsewhere in [[9.0, 9.0, 0.0], [-2.0, 0.0, 0.0]] {
                    transistor.load_channel(&card, &elsewhere, None);
                }
                transistor.return_to(&stand);
                transistor.load_channel(&card, &solution, None);
                left.load_channel(&card, &solution, None);
                assert_eq!(format!("{transistor:?}"), format!("{left:?}"));
            }
        }
    }
}
