//! Level 1 transistors updated four at a time on a processor with AVX2, each
//! to the last bit as [`Mosfet::update_with_classic_transient_constants`]
//! updates it alone.

use super::*;

/// What the equations of a level 1 transistor read of its card, in the rows
/// that `Level1Card` turns into columns.
#[derive(Clone, Copy)]
#[doc(hidden)]
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub struct Level1Record {
    rows: [[Value; 4]; 5],
    /// One where the bulk is on the source, else zero.
    bulk_on_source: Value,
}

impl Mosfet {
    /// What [`Level1Card`] reads of a transistor whose equations it has: a
    /// level 1 one that follows ngspice's limiting and convergence test, has
    /// no junction charge, and has its bulk on its source or no two terminals
    /// on one node.
    #[doc(hidden)]
    pub fn level1_record(&self, constants: &ClassicMosTransientConstants) -> Option<Level1Record> {
        let [drain, gate, source, bulk] = [
            self.node_drain,
            self.node_gate,
            self.node_source,
            self.node_bulk,
        ];
        let apart = drain != gate && drain != source && gate != source;
        let bulk_apart = bulk != drain && bulk != gate;
        let usual = self.level == 1
            && !self.uses_legacy_bsim()
            && self.legacy_bsim_sized.is_none()
            && self.ngspice_dialect
            && !self.native_xyce_transient_convergence
            && self.body_junction_model != MosBodyJunctionModel::XyceClassicLinearizedReverse
            && !constants.uses_linearized_reverse_body_junction
            && !constants.cubic_reverse_body_junction
            && constants.body_junction_charge_mask == 0;
        if !(usual && apart && bulk_apart) {
            return None;
        }
        let channel = self.level1_channel(constants.level1_sqrt_phi, constants.level1_beta);
        let nvt = constants.body_junction_nvt;
        let reverse_edge = if constants.clamps_reverse_body_junction {
            -3.0 * nvt
        } else {
            -Value::INFINITY
        };
        let (overlap_source, overlap_drain, overlap_bulk) = constants.overlap_capacitances;
        let rows = [
            [
                channel.polarity,
                channel.threshold,
                channel.gamma,
                channel.phi,
            ],
            [channel.sqrt_phi, channel.lambda, channel.beta, nvt],
            [
                constants.source_body.0,
                constants.source_body.1,
                constants.drain_body.0,
                constants.drain_body.1,
            ],
            [
                constants.source_body_vcrit,
                constants.drain_body_vcrit,
                self.body_junction_conductance_limit_value(),
                reverse_edge,
            ],
            [
                constants.oxide_capacitance_total,
                overlap_source,
                overlap_drain,
                overlap_bulk,
            ],
        ];
        Some(Level1Record {
            rows,
            bulk_on_source: Value::from(u8::from(bulk == source)),
        })
    }

    /// The branch voltages vgs, vds and vbs between the terminals, where they
    /// are not those of the last update and nothing but the limiter comes
    /// between them and the equations.
    #[inline]
    #[doc(hidden)]
    pub fn moved_branch_voltages(&self, voltages: &[Value]) -> Option<[Value; 3]> {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        let moved = !same_bias([vgs, vds, vbs], [self.vgs, self.vds, self.vbs]);
        let usual = self.has_branch_history
            && self.voltage_limiting
            && self.pending_startup_bias().is_none()
            && !self.holds_through_initial_fix();
        (moved && usual).then_some([vgs, vds, vbs])
    }
}

#[cfg(target_arch = "x86_64")]
#[doc(hidden)]
pub use four::{FourLevel1, Level1Card};

#[cfg(target_arch = "x86_64")]
mod four {
    use super::super::capacitance::MeyerBias;
    use super::super::construction::{
        GateStep, forward_limits, reverse_limited, shunted_equivalent_current,
    };
    use super::super::current::Level1Channel;
    use super::super::junctions::exponential_junction;
    use super::super::nonlinear::{Iterate, IterateBefore};
    use super::super::stamping::merged;
    use super::*;
    use crate::device::mosfet::{Four, FourMask};

    /// The cards of four transistors.
    #[doc(hidden)]
    pub struct Level1Card {
        channel: Level1Channel<Four>,
        /// The saturation current of each body junction, and its conductance
        /// at no bias.
        source_body: (Four, Four),
        drain_body: (Four, Four),
        source_vcrit: Four,
        drain_vcrit: Four,
        nvt: Four,
        /// The conductance past which a body junction runs on its tangent.
        conductance_limit: Four,
        /// The voltage past which a body junction holds its saturation
        /// current.
        reverse_edge: Four,
        oxide_capacitance: Four,
        /// Of the gate, with the source, the drain and the bulk.
        overlap_capacitances: [Four; 3],
        /// Which have their bulk on their source.
        bulk_on_source: FourMask,
    }

    /// What an update of four transistors leaves of them.
    #[doc(hidden)]
    pub struct FourLevel1 {
        iterate: Iterate<Four>,
        before: IterateBefore<Four>,
        /// The onset and saturation voltages.
        onset: (Four, Four),
    }

    /// A row of the records, a column to each of its numbers.
    #[inline(always)]
    fn columns([a, b, c, d]: [&Level1Record; 4], row: usize) -> [Four; 4] {
        Four::transposed([
            Four::new(a.rows[row]),
            Four::new(b.rows[row]),
            Four::new(c.rows[row]),
            Four::new(d.rows[row]),
        ])
    }

    impl Level1Card {
        /// The cards that `records` are of.
        #[inline(always)]
        #[doc(hidden)]
        pub fn of(records: [&Level1Record; 4]) -> Self {
            let [polarity, threshold, gamma, phi] = columns(records, 0);
            let [sqrt_phi, lambda, beta, nvt] = columns(records, 1);
            let [source_isat, source_slope, drain_isat, drain_slope] = columns(records, 2);
            let [source_vcrit, drain_vcrit, conductance_limit, reverse_edge] = columns(records, 3);
            let [
                oxide_capacitance,
                overlap_source,
                overlap_drain,
                overlap_bulk,
            ] = columns(records, 4);
            Self {
                channel: Level1Channel {
                    polarity,
                    threshold,
                    gamma,
                    phi,
                    sqrt_phi,
                    lambda,
                    beta,
                },
                source_body: (source_isat, source_slope),
                drain_body: (drain_isat, drain_slope),
                source_vcrit,
                drain_vcrit,
                nvt,
                conductance_limit,
                reverse_edge,
                oxide_capacitance,
                overlap_capacitances: [overlap_source, overlap_drain, overlap_bulk],
                bulk_on_source: Four::from_lanes(|lane| records[lane].bulk_on_source)
                    .equals(Four::all(1.0)),
            }
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn polarity(&self) -> Four {
            self.channel.polarity
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn overlap_capacitances(&self) -> [Four; 3] {
            self.overlap_capacitances
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn bulk_on_source(&self) -> FourMask {
            self.bulk_on_source
        }

        /// See [`exponential_junction`].
        #[inline(always)]
        fn junction(&self, (isat, slope): (Four, Four), v: Four, gmin: Four) -> [Four; 3] {
            exponential_junction(isat, slope, v, self.nvt, gmin, v.at_most(self.reverse_edge))
        }

        /// Update the first `count` of the `members` of `devices`, whose
        /// cards these are, to the voltages that
        /// [`Mosfet::moved_branch_voltages`] gave. The other members, if any,
        /// repeat one of those, to fill the lanes. Changes nothing and gives
        /// None where a transistor needs more than the equations here: a
        /// logarithm to limit a junction or to run it on its tangent, or a
        /// bias that is not finite.
        #[inline(always)]
        #[doc(hidden)]
        pub fn update(
            &self,
            devices: &mut [Mosfet],
            (members, count): ([usize; 4], usize),
            raw: [Four; 3],
        ) -> Option<FourLevel1> {
            let number = devices.len();
            if members[0] >= number
                || members[1] >= number
                || members[2] >= number
                || members[3] >= number
            {
                return None;
            }
            macro_rules! column {
                ($field:ident) => {
                    Four::from_lanes(|lane| devices[members[lane]].$field)
                };
            }
            let last_raw = [column!(vgs), column!(vds), column!(vbs)];
            let last = [column!(eval_vgs), column!(eval_vds), column!(eval_vbs)];
            // Finite only where each of them is.
            let sum = raw[0]
                + raw[1]
                + raw[2]
                + last_raw[0]
                + last_raw[1]
                + last_raw[2]
                + last[0]
                + last[1]
                + last[2];

            let channel = &self.channel;
            let polarity = channel.polarity;
            let step = GateStep::of(polarity, raw, last);
            let onset = channel.onset(last[1], last[2]);
            let step = step.with_gate(dev_fetlim(step.vnew, step.vold, onset), true);
            let vcrit = Four::select(step.forward, self.source_vcrit, self.drain_vcrit);
            let limited = forward_limits(step.vnew, step.vold, self.nvt, vcrit);
            let junction = reverse_limited(step.vnew, step.vold);
            let evaluated = step.with_junction(polarity, junction);
            let [vgs, vds, vbs] = evaluated;
            if Four::any(limited | !(sum + (vgs + vds + vbs)).is_finite()) {
                return None;
            }

            let gmin = column!(junction_gmin).max(Four::all(0.0));
            let [ibs, gbs, source_carried] = self.junction(self.source_body, polarity * vbs, gmin);
            let [ibd, gbd, drain_carried] =
                self.junction(self.drain_body, polarity * (vbs - vds), gmin);
            let limit = self.conductance_limit;
            if Four::any(limit.below(source_carried) | limit.below(drain_carried)) {
                return None;
            }

            let point = channel.at(evaluated);
            let shunt = Four::from_lanes(|lane| devices[members[lane]].channel_gmin_conductance());
            let (id, slopes, id_eq) =
                shunted_equivalent_current(polarity, evaluated, point.id, point.slopes, shunt);

            let last_slopes = [column!(gm), column!(gds), column!(gmb), column!(gss)];
            let [last_gm, last_gds, last_gmb, last_gss] = last_slopes;
            let inverse = (polarity * last[1]).below(Four::all(0.0));
            let updated = FourLevel1 {
                iterate: Iterate {
                    polarity,
                    raw,
                    evaluated,
                    channel: id,
                    slopes,
                    body_source: (ibs, gbs),
                    body_drain: (ibd, gbd),
                },
                before: IterateBefore {
                    evaluated: last,
                    channel: column!(id),
                    slopes: [last_gm, Four::select(inverse, last_gss, last_gds), last_gmb],
                    body_source: (column!(ibs), column!(gbs)),
                    body_drain: (column!(ibd), column!(gbd)),
                },
                onset: point.onset,
            };

            let updated_members = &members[..count.min(4)];
            for &member in updated_members {
                devices[member].advance_iterate_history(None);
            }
            macro_rules! put {
                ($($field:ident: $value:expr),* $(,)?) => {
                    $(let $field = $value.to_array();)*
                    for (lane, &member) in updated_members.iter().enumerate() {
                        let device = &mut devices[member];
                        $(device.$field = $field[lane];)*
                    }
                };
            }
            put! {
                eval_vgs: vgs, eval_vds: vds, eval_vbs: vbs,
                vgs: raw[0], vds: raw[1], vbs: raw[2],
                id: id, id_eq: id_eq,
                gm: slopes[0], gds: slopes[1], gmb: slopes[2], gss: slopes[3],
                ibs: ibs, gbs: gbs, ibd: ibd, gbd: gbd,
            }
            let (conducts, saturates) = (point.conducts.to_array(), point.saturates.to_array());
            for (lane, &member) in updated_members.iter().enumerate() {
                let device = &mut devices[member];
                device.region = MosRegion::of(conducts[lane], saturates[lane]);
                device.junction_limited = false;
                device.linearization_cache_valid = true;
                device.update_open = true;
            }
            Some(updated)
        }

        /// The halves of the Meyer capacitances of the gate with the source,
        /// the drain and the bulk where an update evaluated the transistors.
        #[inline(always)]
        #[doc(hidden)]
        pub fn capacitance_halves(&self, updated: &FourLevel1) -> [Four; 3] {
            let oxide = self.oxide_capacitance;
            let bias = MeyerBias::of(self.channel.polarity, updated.iterate.evaluated);
            let (von, vdsat) = updated.onset;
            let halves = bias.at_terminals(Mosfet::meyer_intrinsic_capacitances(
                bias.to_source,
                bias.to_drain,
                bias.to_bulk,
                von,
                vdsat,
                self.channel.phi,
                oxide,
            ));
            let zero = Four::all(0.0);
            Choice::select(
                oxide.equals(zero),
                [zero; 3],
                [halves.0, halves.1, halves.2],
            )
        }

        /// The slopes gm, gds, gmb and gss of `through` as
        /// [`Mosfet::channel_stamp_terms`] places them.
        #[inline(always)]
        #[doc(hidden)]
        pub fn channel_stamp_terms(&self, through: &ClassicMosCurrents<Four>) -> [Four; 4] {
            let (gm, gds, gmb, gss) = (through.gm, through.gds, through.gmb, through.gss);
            Choice::select(
                self.bulk_on_source,
                [gm, gds, Four::all(0.0), merged(gds, gm, gss, -gmb)],
                [gm, gds, gmb, gss],
            )
        }
    }

    impl FourLevel1 {
        /// [`Mosfet::classic_currents`].
        #[inline(always)]
        #[doc(hidden)]
        pub fn currents(&self) -> ClassicMosCurrents<Four> {
            self.iterate.currents()
        }

        /// Whether each follows its linearization
        /// ([`Mosfet::follows_linearization`]), and whether each has converged.
        #[inline(always)]
        #[doc(hidden)]
        pub fn settled(&self, criteria: NonlinearConvergenceCriteria) -> [bool; 2] {
            let there = self.iterate.is_at_iterate(criteria);
            (self.iterate.is_as_predicted(&self.before, criteria, true))
                .map(|holds| !Four::any(!(there & holds)))
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use crate::device::mosfet::{Four, Lanes};

    /// The bits, one of the undefined numbers for all.
    fn bits<const N: usize>(values: [Value; N]) -> [u64; N] {
        values.map(|value| {
            if value.is_nan() {
                u64::MAX
            } else {
                value.to_bits()
            }
        })
    }

    /// Transistors that differ in all that the equations read of a card.
    fn transistor(number: usize) -> Mosfet {
        let pick = |every: usize| number % every == 1;
        let bulk = if pick(2) { 3 } else { 4 };
        let mut mos = if pick(3) {
            Mosfet::new_pmos(format!("p{number}"), 1, 2, 3, bulk)
        } else {
            Mosfet::new_nmos(format!("n{number}"), 1, 2, 3, bulk)
        };
        mos.level = 1;
        mos.vto = if pick(3) { -0.8 } else { 0.7 };
        mos.kp = 60.0e-6 * (1.0 + number as Value);
        mos.w = 7.0e-6;
        mos.l = 1.3e-6;
        mos.phi = 0.65;
        mos.gamma = if pick(5) { 0.0 } else { 0.4 };
        mos.lambda = 0.01 * (number % 4) as Value;
        mos.is_bulk = [1e-14, 1e-9, 0.0][number % 3];
        mos.cox = if pick(7) { 0.0 } else { 1.7e-3 };
        mos.cgso = 0.23e-9;
        mos.junction_gmin = [1e-12, 0.0, 1e-3][number % 3];
        if pick(4) {
            mos.body_junction_model = MosBodyJunctionModel::Qspice;
            mos.channel_gmin = true;
        }
        mos
    }

    /// Whether all four transistors have converged, then for each the halves
    /// of its gate's capacitances and its currents and conductances.
    type UpdatedTogether = (bool, [[Value; 4]; 3], [[Value; 4]; 9]);

    #[target_feature(enable = "avx2")]
    fn update_together(
        records: [&Level1Record; 4],
        devices: &mut [Mosfet],
        raw: [[Value; 3]; 4],
        criteria: NonlinearConvergenceCriteria,
    ) -> Option<UpdatedTogether> {
        let card = Level1Card::of(records);
        let raw = std::array::from_fn(|branch| Four::from_lanes(|lane| raw[lane][branch]));
        let updated = card.update(devices, ([0, 1, 2, 3], 4), raw)?;
        let through = updated.currents();
        let currents = [
            through.channel,
            through.body_source,
            through.body_drain,
            through.gm,
            through.gds,
            through.gmb,
            through.gss,
            through.gbs,
            through.gbd,
        ];
        Some((
            updated.settled(criteria)[1],
            card.capacitance_halves(&updated).map(Four::to_array),
            currents.map(Four::to_array),
        ))
    }

    /// Four transistors updated together are left as each of them alone is, to
    /// the last bit, whatever the bias and the one before.
    #[test]
    fn four_level1_transistors_update_as_each_does_alone() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            eprintln!("Skipping MOSFET lane comparison because the host lacks AVX2");
            return;
        }
        let mut seed = 1_u64;
        let mut random = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 32) as Value / Value::from(u32::MAX)
        };
        let criteria = NonlinearConvergenceCriteria::default();
        let (mut together, mut converged) = (0, 0);
        for round in 0..300 {
            let mut alone: [Mosfet; 4] = std::array::from_fn(|lane| transistor(round + lane));
            let constants = alone.each_ref().map(Mosfet::classic_transient_constants);
            let records = std::array::from_fn(|lane| {
                alone[lane]
                    .level1_record(&constants[lane])
                    .expect("a level 1 transistor")
            });
            let mut four = alone.clone();
            let mut nodes = [[0.0; 4]; 4];
            for step in 0..40 {
                // Leaps, ordinary steps, and ones within the tolerance.
                let reach = [6.0, 0.6, 0.02, 1e-5][step % 4];
                for (lane, nodes) in nodes.iter_mut().enumerate() {
                    for node in &mut *nodes {
                        *node += reach * (random() - 0.5);
                    }
                    // Most of the junctions stay below the bias that takes a
                    // logarithm to limit.
                    let polarity = alone[lane].polarity();
                    let [drain, _, source, bulk] = &mut *nodes;
                    let least = polarity * *source - 0.5;
                    *drain = polarity * (polarity * *drain).clamp(least, least + 6.0);
                    let most = (polarity * *drain).min(least) + 0.4;
                    *bulk = polarity * (polarity * *bulk).clamp(most - 6.0, most);
                    if step == 17 {
                        nodes[lane] = 0.0;
                    }
                }
                let onsets: [_; 4] = std::array::from_fn(|lane| {
                    alone[lane]
                        .update_with_classic_transient_constants(&nodes[lane], &constants[lane])
                });
                let raw: [_; 4] =
                    std::array::from_fn(|lane| four[lane].moved_branch_voltages(&nodes[lane]));
                let found = match raw {
                    [Some(a), Some(b), Some(c), Some(d)] => {
                        // SAFETY: the processor has AVX2.
                        unsafe {
                            update_together(records.each_ref(), &mut four, [a, b, c, d], criteria)
                        }
                    }
                    _ => None,
                };
                let Some((all_converged, halves, currents)) = found else {
                    for lane in 0..4 {
                        four[lane].update_with_classic_transient_constants(
                            &nodes[lane],
                            &constants[lane],
                        );
                    }
                    continue;
                };
                together += 1;
                converged += usize::from(all_converged);
                assert_eq!(
                    all_converged,
                    alone.iter().all(|mos| mos.is_converged(criteria))
                );
                for (lane, mos) in alone.iter().enumerate() {
                    let place = format!("round {round}, step {step}, lane {lane}");
                    assert_eq!(
                        format!("{:?}", four[lane].nonlinear_state_snapshot()),
                        format!("{:?}", mos.nonlinear_state_snapshot()),
                        "{place}"
                    );
                    let through = mos.classic_currents();
                    assert_eq!(
                        bits(currents.map(|current| current[lane])),
                        bits([
                            through.channel,
                            through.body_source,
                            through.body_drain,
                            through.gm,
                            through.gds,
                            through.gmb,
                            through.gss,
                            through.gbs,
                            through.gbd,
                        ]),
                        "{place}"
                    );
                    let (vgs, vds, vbs) = through.evaluated;
                    let alone: [Value; 3] = mos
                        .transient_capacitance_halves_with_constants(
                            vgs,
                            vds,
                            vbs,
                            &constants[lane],
                            onsets[lane],
                        )
                        .into();
                    assert_eq!(bits(halves.map(|half| half[lane])), bits(alone), "{place}");
                }
            }
        }
        assert!(
            together > 3000 && converged > 100,
            "{together} updates, {converged} converged"
        );
    }
}
