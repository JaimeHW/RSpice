//! A level-1 JFET evaluated for the load of a transient.
//!
//! The channel, the gate junctions and their charges at an iterate come out of
//! one evaluation, by the functions that serve [`Jfet::update`] and the general
//! load, with what the card and the temperature settle worked out once.

use super::bias::{ChannelLaw, GateLaw, GateLimiter};
use super::*;
use crate::device::mosfet::channel_load::is_foretold;
use crate::device::mosfet::{BranchLoad, BranchPlace, ChannelLoad, ChannelNodes};
use crate::device::semiconductor::depletion_charge_and_capacitance;

/// What a card has of a transistor that [`Jfet::load_channel`] serves.
#[derive(Debug, Clone, Copy)]
pub struct JfetCard {
    nodes: ChannelNodes,
    channel: ChannelLaw,
    gate: GateLaw,
    /// The conductance from the gate to whichever of the source and the drain
    /// acts as the source.
    leak: Value,
    limiter: Option<GateLimiter>,
    /// Of the gate-source and the gate-drain junction, at zero bias.
    capacitances: [Value; 2],
    potential: Value,
}

impl JfetCard {
    pub fn nodes(&self) -> ChannelNodes {
        self.nodes
    }
}

/// Declares the fields an iterate changes, with the state that holds them all.
macro_rules! stand {
    ($($field:ident: $kind:ty,)*) => {
        /// Where an iterate left a transistor, what it carried there, and what
        /// the next iterate is limited against and judged by.
        #[derive(Debug, Clone, Copy)]
        pub struct JfetStand {
            update_open: bool,
            $($field: $kind,)*
        }

        impl Jfet {
            /// Where the transistor stands, for [`Self::return_to`].
            pub fn stand(&self) -> JfetStand {
                JfetStand {
                    update_open: self.update_open.get(),
                    $($field: self.$field,)*
                }
            }

            /// Have the transistor stand where it stood before.
            pub fn return_to(&mut self, stand: &JfetStand) {
                self.update_open.set(stand.update_open);
                $(self.$field = stand.$field;)*
            }
        }
    };
}

stand! {
    vgs: Value,
    vds: Value,
    vgs_prev: Value,
    vds_prev: Value,
    last_raw_vgs_prev: Value,
    last_raw_vgd_prev: Value,
    last_raw_vgs: Value,
    last_raw_vgd: Value,
    eval_valid: bool,
    limiter_applied: bool,
    eval_ids: Value,
    eval_gm: Value,
    eval_gds: Value,
    eval_igs: Value,
    eval_igd: Value,
    eval_ggs: Value,
    eval_ggd: Value,
    eval_gmg: Value,
    eval_gmd: Value,
    eval_vds_linear: Value,
    lin_vgs: Value,
    lin_vgd: Value,
    lin_cg: Value,
    lin_cd: Value,
}

impl Jfet {
    /// What [`Self::load_channel`] needs of this transistor's card, or None
    /// where it must not serve the transistor: any but the level-1 model of
    /// ngspice and QSPICE, one with two of its terminals tied together, and one
    /// that starts off.
    pub fn load_card(&self) -> Option<JfetCard> {
        let (drain, gate, source) = (self.drain, self.gate, self.source);
        if self.params.channel_model != JfetChannelModel::ShichmanHodges
            || self.initial_off
            || drain == gate
            || gate == source
            || source == drain
        {
            return None;
        }
        let (temperature, ..) = self.resolved_temperatures(self.analysis_temperature());
        let (potential, cgs, cgd) =
            self.ngspice_junction_capacitance_at(temperature, self.params.tnom);
        let capacitances = [cgs, cgd].map(|capacitance| capacitance * self.junction_scale());
        let [to_source, to_drain] = self.classic_charge_storage_nodes();
        let place = |to: NodeId, stores: bool| BranchPlace {
            nodes: [gate, to],
            conducts: true,
            stores,
        };
        let channel = self.channel_law(temperature);
        let gate_law = self.gate_law(temperature);
        let current = channel.at(0.0, 1.0);
        let finite = [
            current.0,
            current.1,
            gate_law.at(0.5).0,
            gate_law.at(-1.0).0,
            capacitances[0],
            capacitances[1],
            potential,
        ];
        (finite.iter().all(|value| value.is_finite())).then(|| JfetCard {
            nodes: ChannelNodes {
                channel: [drain, source],
                gate,
                branches: [
                    place(source, to_source.is_some()),
                    place(drain, to_drain.is_some()),
                    BranchPlace::default(),
                ],
            },
            channel,
            gate: gate_law,
            leak: self.qspice_gate_gmin(),
            limiter: self.voltage_limiting.then(|| self.gate_limiter()),
            capacitances,
            potential,
        })
    }

    /// Move the transistor to `solution`, as [`Self::update`] does where it
    /// evaluates anew, and take what it carries and stores there. `criteria`
    /// has it judge whether it has converged. `card` is its
    /// [`Self::load_card`].
    pub fn load_channel(
        &mut self,
        card: &JfetCard,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> ChannelLoad {
        let [drain, gate, source] =
            [self.drain, self.gate, self.source].map(|node| Self::node_voltage(solution, node));
        let raw = [gate - source, gate - drain];
        let p = self.jfet_type.polarity();
        let [vgs, vgd] = match &card.limiter {
            None => raw,
            Some(_) if !(self.vgs.is_finite() && self.vds.is_finite()) => {
                [self.ngspice_startup_branch_seed(p); 2]
            }
            Some(limiter) => {
                let old = [p * self.vgs, p * (self.vgs - self.vds)];
                (limiter.limited(raw.map(|voltage| p * voltage), old)).map(|voltage| voltage / p)
            }
        };
        let limited = [vgs, vgd] != raw;
        let vds = if limited {
            vgs - vgd
        } else {
            self.direct_channel_vds(drain, source, vgs, vgd)
                .unwrap_or(vgs - vgd)
        };
        let (current, gm, gds) = card.channel.at(vgs, vds);
        let at = [p * vgs, p * vgd];
        let mut junctions = at.map(|voltage| card.gate.at(voltage));
        if card.leak > 0.0 {
            let acting = usize::from(self.drain_acts_as_source(vds));
            junctions[acting].0 += card.leak * at[acting];
            junctions[acting].1 += card.leak;
        }
        let [(igs, ggs), (igd, ggd)] = junctions.map(|(current, slope)| (p * current, slope));

        // Against the linearization that led here, before another replaces it.
        let (by_gate, by_drain) = (vgs - self.lin_vgs, vgd - self.lin_vgd);
        let foretold = |criteria| {
            is_foretold(
                criteria,
                current,
                self.eval_ids + self.eval_gm * by_gate + self.eval_gds * (by_gate - by_drain),
            ) && is_foretold(criteria, igs, self.eval_igs + self.eval_ggs * by_gate)
                && is_foretold(criteria, igd, self.eval_igd + self.eval_ggd * by_drain)
        };
        let foretold = !limited && self.eval_valid && criteria.is_some_and(foretold);

        (self.vgs_prev, self.vds_prev) = (self.vgs, self.vds);
        self.last_raw_vgs_prev = self.last_raw_vgs;
        self.last_raw_vgd_prev = self.last_raw_vgd;
        [self.last_raw_vgs, self.last_raw_vgd] = raw;
        (self.vgs, self.vds) = (vgs, vds);
        self.limiter_applied = limited;
        (self.eval_ids, self.eval_gm, self.eval_gds) = (current, gm, gds);
        (self.eval_igs, self.eval_igd) = (igs, igd);
        (self.eval_ggs, self.eval_ggd) = (ggs, ggd);
        (self.eval_gmg, self.eval_gmd) = (0.0, 0.0);
        self.eval_vds_linear = vds;
        (self.lin_vgs, self.lin_vgd) = (vgs, vgd);
        self.lin_cg = igs + igd;
        self.lin_cd = current - igd;
        self.eval_valid = true;
        self.update_open.set(true);

        let junction = |index: usize, voltage: Value, (current, conductance): (Value, Value)| {
            let (charge, capacitance) = depletion_charge_and_capacitance(
                at[index],
                card.capacitances[index],
                card.potential,
                self.params.m,
                self.params.fc,
            );
            BranchLoad {
                voltage,
                beyond: raw[index] - voltage,
                current,
                conductance,
                charge: Some(p * charge),
                capacitance,
            }
        };
        ChannelLoad {
            current: current + gm * (raw[0] - vgs) + gds * ((raw[0] - raw[1]) - vds),
            gm,
            gds,
            branches: [
                junction(0, vgs, (igs, ggs)),
                junction(1, vgd, (igd, ggd)),
                BranchLoad::default(),
            ],
            unlimited: !limited,
            foretold,
            converged: criteria.is_some_and(|criteria| self.is_converged(criteria)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Iterates from a transistor that is off through its triode region to one
    /// whose gate conducts, forward and reverse, with a few near each, which
    /// the limiter comes to: nodes 1 to 3 are the drain, the gate and the
    /// source of an N-channel transistor.
    fn iterates() -> impl Iterator<Item = [Value; 3]> {
        [
            [10.0, -5.0, 0.0],
            [9.0, -1.0, 0.0],
            [0.4, -0.5, 0.1],
            [0.3, 0.7, 0.1],
            [-3.0, -3.5, 0.0],
        ]
        .into_iter()
        .flat_map(|[drain, gate, source]| {
            (0..8).map(move |step| [drain, gate + 1.0e-5 * Value::from(step), source])
        })
    }

    fn transistors() -> Vec<Jfet> {
        let mut transistors = Vec::new();
        for jfet_type in [JfetType::NJF, JfetType::PJF] {
            for qspice in [false, true] {
                let mut jfet = match jfet_type {
                    JfetType::NJF => Jfet::njf("j", 1, 2, 3),
                    JfetType::PJF => Jfet::pjf("j", 1, 2, 3),
                };
                jfet.params.vto = -2.0;
                jfet.params.beta = 1.0e-3;
                jfet.params.lambda = 0.02;
                jfet.params.is = 1.0e-14;
                jfet.params.doping_tail = 0.8;
                (jfet.params.cgs, jfet.params.cgd) = (5.0e-12, 2.0e-12);
                jfet.m = 2.0;
                jfet.set_junction_gmin(1.0e-12);
                jfet.set_qspice_gate_gmin(qspice);
                jfet.set_qspice_temperature_law(qspice);
                transistors.push(jfet);
            }
        }
        transistors
    }

    #[test]
    fn a_load_leaves_a_transistor_where_a_fresh_update_does() {
        let criteria = NonlinearConvergenceCriteria::new(1.0e-6, 1.0e-12, 1.0e-3);
        let (mut limited, mut converged) = (0, 0);
        for mut loaded in transistors() {
            let p = loaded.jfet_type.polarity();
            let card = loaded.load_card().expect("an ordinary card");
            let mut updated = loaded.clone();
            for iterate in iterates() {
                let solution = iterate.map(|voltage| p * voltage);
                // An update otherwise keeps an evaluation near by.
                updated.eval_valid = false;
                updated.update(&solution);
                let load = loaded.load_channel(&card, &solution, Some(criteria));
                assert_eq!(
                    format!("{:?}", loaded.stand()),
                    format!("{:?}", updated.stand()),
                    "{p} at {solution:?}"
                );
                assert_eq!(load.converged, updated.is_converged(criteria));
                assert_eq!(load.unlimited, !updated.limiter_applied);
                limited += usize::from(!load.unlimited);
                converged += usize::from(load.converged);

                let (vgs, vds) = (updated.vgs, updated.vds);
                let state = updated.classic_gate_charge_state(
                    vgs,
                    vgs - vds,
                    updated.analysis_temperature(),
                );
                let [to_source, to_drain, _] = load.branches;
                assert_eq!(
                    (to_source.charge, to_source.capacitance),
                    (Some(state.qgs), state.cgs)
                );
                assert_eq!(to_source.voltage, vgs);
                // The voltage of the drain comes out of the other two.
                assert!((to_drain.voltage - (vgs - vds)).abs() <= 4.0 * Value::EPSILON * 10.0);
                assert!((to_drain.capacitance - state.cgd).abs() <= 1.0e-14 * state.cgd);
            }
        }
        assert!(limited > 0 && converged > 0);
    }

    #[test]
    fn a_transistor_returns_to_where_it_stood() {
        for mut transistor in transistors() {
            let p = transistor.jfet_type.polarity();
            let card = transistor.load_card().expect("an ordinary card");
            let mut left = transistor.clone();
            for iterate in iterates() {
                let solution = iterate.map(|voltage| p * voltage);
                let stand = transistor.stand();
                for elsewhere in [[9.0, 1.0, 0.0], [-2.0, 0.0, 0.0]] {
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
