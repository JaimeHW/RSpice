//! What [`NetworkLoad`] knows of a classic MOS transistor (LEVEL 1, 2, 3, 6
//! or 9): where it is connected, what one evaluation at an iterate gives, and
//! what the truncation error and the accepted history take from that.

use super::load_rows::take;
use super::network_load::TRANSISTORS_PER_PIECE;
use super::*;
use crate::NodeId;
#[cfg(target_arch = "x86_64")]
use crate::device::mosfet::{Choice, Four, Level1Card};
use crate::device::mosfet::{
    ClassicMosCurrents, ClassicMosTransientConstants, Lanes, Level1Record,
};
use crate::device::{Mosfet, NonlinearConvergenceCriteria, NonlinearDevice};
use rspice_core_devices::choose;

/// The terminals of a transistor: drain, gate, source and bulk, in that order
/// wherever this file lists them.
pub(super) const TERMINALS: usize = 4;
/// How each terminal's current rises with the voltage of each, row by row.
pub(super) const SLOPES: usize = TERMINALS * TERMINALS;

/// What does not change of a transistor during a run.
pub(super) struct TransistorPlace {
    pub(super) nodes: [NodeId; TERMINALS],
    constants: ClassicMosTransientConstants,
    /// One where the body junctions conduct from the bulk, less one where they
    /// conduct into it.
    polarity: Value,
    /// Whether each of the [`BRANCHES`] has both its ends on one node. Such a
    /// branch carries nothing out of the node, and its conductance would only
    /// round the node's other ones.
    tied: [bool; BRANCHES],
}

/// The nodes of a transistor.
pub(super) struct Terminals([u32; TERMINALS]);

impl Terminals {
    pub(super) fn of(place: &TransistorPlace) -> Self {
        Self(place.nodes.map(|node| node as u32))
    }

    /// Whether none of them has `moved`.
    #[inline]
    pub(super) fn are_still(&self, moved: &[bool]) -> bool {
        !self.0.iter().any(|&node| moved[node as usize])
    }
}

/// The two-terminal branches of a transistor: gate to source, gate to drain,
/// gate to bulk, and the source and drain junctions, in that order wherever
/// this file lists them.
const BRANCHES: usize = 5;
const GATE_BRANCHES: usize = 3;
const BULK_TO_SOURCE: usize = 3;
const BULK_TO_DRAIN: usize = 4;

/// What a transistor carries at an iterate, and how that rises with the
/// voltages.
struct Linearization<T: Lanes> {
    /// See [`TransistorPlace`].
    polarity: T,
    tied: [T::Mask; BRANCHES],
    /// Of the channel, from drain to source: nothing where they are one node.
    channel: T,
    /// Its transconductance, its output and bulk conductances and its source
    /// diagonal, as [`Mosfet::channel_stamp_terms`] places them.
    channel_slopes: [T; 4],
    /// The conductance of each of the [`BRANCHES`], and what it carries.
    conductances: [T; BRANCHES],
    currents: [T; BRANCHES],
}

impl<T: Lanes> Linearization<T> {
    /// What the last update left `through` a transistor beside the
    /// `conductances` and `currents` of its charges.
    #[inline(always)]
    fn of(
        through: &ClassicMosCurrents<T>,
        channel_slopes: [T; 4],
        mut conductances: [T; BRANCHES],
        mut currents: [T; BRANCHES],
        (polarity, tied): (T, [T::Mask; BRANCHES]),
    ) -> Self {
        let zero = T::all(0.0);
        for branch in 0..BRANCHES {
            let conducts = zero.below(conductances[branch]);
            conductances[branch] = conductances[branch].kept_where(conducts);
            currents[branch] = currents[branch].kept_where(conducts);
        }
        conductances[BULK_TO_SOURCE] = conductances[BULK_TO_SOURCE] + through.gbs;
        currents[BULK_TO_SOURCE] = currents[BULK_TO_SOURCE] + through.body_source;
        conductances[BULK_TO_DRAIN] = conductances[BULK_TO_DRAIN] + through.gbd;
        currents[BULK_TO_DRAIN] = currents[BULK_TO_DRAIN] + through.body_drain;
        Self {
            polarity,
            tied,
            channel: through.channel,
            channel_slopes,
            conductances,
            currents,
        }
    }

    /// The currents out of the terminals' nodes and how they rise with the
    /// terminals' voltages.
    #[inline(always)]
    fn placed(&self) -> ([T; SLOPES], [T; TERMINALS]) {
        let zero = T::all(0.0);
        let (mut conductances, mut carried) = (self.conductances, self.currents);
        for branch in 0..BRANCHES {
            let apart = !self.tied[branch];
            conductances[branch] = conductances[branch].kept_where(apart);
            carried[branch] = carried[branch].kept_where(apart);
        }
        let [gs, gd, gb, bs, bd] = conductances;
        let [igs, igd, igb, ibs, ibd] = carried;
        let [gm, gds, gmb, gss] = self.channel_slopes;
        let slopes = [
            // Out of the drain's node.
            gds + gd + bd,
            gm - gd,
            -gss,
            gmb - bd,
            // Out of the gate's.
            -gd,
            gs + gd + gb,
            -gs,
            -gb,
            // Out of the source's.
            -gds,
            -gm - gs,
            gss + gs + bs,
            -gmb - bs,
            // Out of the bulk's.
            -bd,
            -gb,
            -bs,
            gb + bs + bd,
        ];
        let (into_source, into_drain) = (self.polarity * ibs, self.polarity * ibd);
        let currents = [
            self.channel - igd - into_drain,
            igs + igd + igb,
            -self.channel - igs - into_source,
            into_source + into_drain - igb,
        ];

        // The usual transistor has its bulk on its source: one terminal, whose
        // entries of the matrix then take one slope each.
        choose!(
            T: self.tied[BULK_TO_SOURCE],
            {
                let [
                    dd, dg, ds, db, //
                    gd, gg, gs, gb, //
                    sd, sg, ss, sb, //
                    bd, bg, bs, bb,
                ] = slopes;
                let [out_of_drain, out_of_gate, out_of_source, out_of_bulk] = currents;
                (
                    [
                        dd,
                        dg,
                        ds + db,
                        zero,
                        gd,
                        gg,
                        gs + gb,
                        zero,
                        sd + bd,
                        sg + bg,
                        (ss + sb) + (bs + bb),
                        zero,
                        zero,
                        zero,
                        zero,
                        zero,
                    ],
                    [
                        out_of_drain,
                        out_of_gate,
                        out_of_source + out_of_bulk,
                        zero,
                    ],
                )
            },
            (slopes, currents),
        )
    }
}

/// The charges of a transistor at an iterate, taken where its Newton limiter
/// put it.
#[derive(Clone, Copy, Default)]
pub(super) struct TransistorCharges {
    /// Half of each Meyer capacitance; the next step averages with them.
    halves: [Value; GATE_BRANCHES],
    /// The voltage each charge was taken at, the charge, and what the branch
    /// carries there.
    voltages: [Value; BRANCHES],
    charges: [Value; BRANCHES],
    flows: [Value; BRANCHES],
    /// What each branch carries at the terminals' own voltages.
    currents: [Value; BRANCHES],
}

/// The accepted points a step starts from, as the charges of a run of
/// transistors saw them.
#[derive(Clone, Copy)]
struct ChargesBefore<'a> {
    /// Of each gate branch, half its Meyer capacitance, its voltage, its
    /// charge there and a point earlier, and its charge current.
    gates: [[&'a [Value]; GATE_BRANCHES]; 5],
    /// Of each body junction, its charge, that a point earlier, and its charge
    /// current.
    junctions: [[&'a [Value]; BRANCHES - GATE_BRANCHES]; 3],
}

impl<'a> ChargesBefore<'a> {
    /// Of the first `count` transistors of `history`.
    #[inline(always)]
    fn of(history: &'a MosfetTransientHistory, count: usize) -> Self {
        let first = |column: &'a Vec<Value>| &column[..count];
        Self {
            gates: [
                [
                    first(&history.capgs_prev_half),
                    first(&history.capgd_prev_half),
                    first(&history.capgb_prev_half),
                ],
                [
                    first(&history.vgs_prev),
                    first(&history.vgd_prev),
                    first(&history.vgb_prev),
                ],
                [
                    first(&history.qgs_prev),
                    first(&history.qgd_prev),
                    first(&history.qgb_prev),
                ],
                [
                    first(&history.qgs_prev_prev),
                    first(&history.qgd_prev_prev),
                    first(&history.qgb_prev_prev),
                ],
                [
                    first(&history.cqgs_prev),
                    first(&history.cqgd_prev),
                    first(&history.cqgb_prev),
                ],
            ],
            junctions: [
                [first(&history.qbs_prev), first(&history.qbd_prev)],
                [first(&history.qbs_prev_prev), first(&history.qbd_prev_prev)],
                [first(&history.cqbs_prev), first(&history.cqbd_prev)],
            ],
        }
    }
}

/// The conductances and currents of `N` branches over `step`, whose charges
/// are `charge` at its end and rise by `slope` there, after what `before` has:
/// the charges at the start, those a point earlier, and the currents at the
/// start. [`nonlinear_charge_companion_terms`] of each.
#[inline(always)]
fn companions<T: Lanes, const N: usize>(
    step: EvaluationStep<'_>,
    slope: [T; N],
    charge: [T; N],
    [last, second_last, last_current]: [[T; N]; 3],
) -> ([T; N], [T; N]) {
    let (coeff, dt) = (step.coeff, step.dt);
    let of = T::all;
    let (gain, dt_lanes) = (of(coeff.coeff_g), of(dt));
    let (mut conductance, mut current) = (slope, charge);
    let mut finite = conductance[0].equals(conductance[0]);
    for branch in 0..N {
        conductance[branch] = gain * slope[branch] / dt_lanes;
        let mut through = gain * (charge[branch] - last[branch]) / dt_lanes;
        if coeff.needs_two_history {
            let earlier = second_last[branch] - last[branch];
            through = through - of(coeff.coeff_v_n_minus_1) * earlier / dt_lanes;
        }
        if coeff.coeff_i_n != 0.0 {
            through = through - of(coeff.coeff_i_n) * last_current[branch];
        }
        current[branch] = through;
        finite = finite & (conductance[branch] + through).is_finite();
    }
    if !T::any(!finite) {
        return (conductance, current);
    }
    // A product that overflows may have a quotient that does not.
    let terms = |branch: usize, lane: usize| {
        let history = BranchChargeHistory {
            q_prev: last[branch].lane(lane),
            q_prev_prev: second_last[branch].lane(lane),
            cq_prev: last_current[branch].lane(lane),
        };
        let (slope, charge) = (slope[branch].lane(lane), charge[branch].lane(lane));
        nonlinear_charge_companion_terms(coeff, dt, slope, 0.0, charge, history)
    };
    (
        std::array::from_fn(|branch| T::from_lanes(|lane| terms(branch, lane).0)),
        std::array::from_fn(|branch| T::from_lanes(|lane| terms(branch, lane).3)),
    )
}

/// The gate charges of a transistor at an iterate.
struct GateCharges<T> {
    /// The charge of each gate branch, what it carries, and its conductance.
    charges: [T; GATE_BRANCHES],
    flows: [T; GATE_BRANCHES],
    conductances: [T; GATE_BRANCHES],
}

impl<T: Lanes> GateCharges<T> {
    /// One `step` after `before`, whose columns are [`ChargesBefore::gates`],
    /// at `voltages` where the Meyer capacitances have the `halves`. A charge
    /// moves by the mean of the capacitances at the two ends of the step times
    /// the voltage.
    #[inline(always)]
    fn at(
        step: EvaluationStep<'_>,
        voltages: [T; GATE_BRANCHES],
        halves: [T; GATE_BRANCHES],
        overlap: [T; GATE_BRANCHES],
        before: [[T; GATE_BRANCHES]; 5],
    ) -> Self {
        let zero = T::all(0.0);
        let [half, voltage, last, second_last, last_current] = before;
        let (mut capacitance, mut charges) = (halves, last);
        for branch in 0..GATE_BRANCHES {
            let sum = halves[branch] + half[branch] + overlap[branch];
            let some = zero.below(sum) & sum.below(T::all(Value::INFINITY));
            capacitance[branch] = sum.kept_where(some);
            charges[branch] =
                last[branch] + capacitance[branch] * (voltages[branch] - voltage[branch]);
        }
        let (conductances, mut flows) = companions(
            step,
            capacitance,
            charges,
            [last, second_last, last_current],
        );
        for branch in 0..GATE_BRANCHES {
            // Without a capacitance the branch keeps its charge.
            let moves = !conductances[branch].equals(zero);
            charges[branch] = T::select(moves, charges[branch], last[branch]);
            flows[branch] = flows[branch].kept_where(moves);
        }
        Self {
            charges,
            flows,
            conductances,
        }
    }
}

/// What the transistors of one piece of work reported together.
#[derive(Clone, Copy)]
pub(super) struct Settled {
    /// Every device had converged, where the evaluation was to judge that.
    pub(super) converged: bool,
    /// Every device carried what its last linearization said it would, though
    /// it may have moved too far for its own test, where the evaluation was to
    /// judge that.
    pub(super) foretold: bool,
    /// Every device was evaluated at the iterate itself.
    pub(super) unlimited: bool,
}

impl Settled {
    pub(super) const ALL: Self = Self {
        converged: true,
        foretold: true,
        unlimited: true,
    };
    pub(super) const NOT: Self = Self {
        converged: false,
        foretold: false,
        unlimited: false,
    };

    /// What is asked of all is known once one fails it.
    #[inline(always)]
    fn judge(&mut self, step: EvaluationStep<'_>, device: &Mosfet) {
        let asked = |criteria| self.foretold && device.follows_linearization(criteria);
        self.foretold = step.criteria.is_some_and(asked);
        self.converged = self.converged
            && self.foretold
            && (step.criteria).is_some_and(|criteria| device.is_converged(criteria));
    }
}

/// What another evaluation of a transistor finds as the last one left it, if
/// neither its voltages nor the step have changed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kept {
    /// The limiter held the transistor away from its voltages, and another
    /// evaluation follows them further.
    Nothing,
    /// What the transistor carries.
    Result,
    /// That, and its Newton history: the iterate before was the same one.
    All,
}

impl Kept {
    /// Of a transistor evaluated at its voltages, that was `at_rest` if the
    /// iterate before was the same one.
    pub(super) fn unlimited(at_rest: bool) -> Self {
        if at_rest { Self::All } else { Self::Result }
    }
}

/// The step an evaluation belongs to.
#[derive(Clone, Copy)]
pub(super) struct EvaluationStep<'a> {
    pub(super) coeff: &'a CompanionCoefficients,
    pub(super) dt: Value,
    /// What to judge the devices' convergence by, if at all.
    pub(super) criteria: Option<NonlinearConvergenceCriteria>,
    pub(super) solution: &'a [Value],
}

/// The transistors of one piece of work, the first of which is number `first`,
/// and the part of the load's arrays it fills.
pub(super) struct TransistorPiece<'a> {
    pub(super) first: usize,
    pub(super) devices: &'a mut [Mosfet],
    pub(super) charges: &'a mut [TransistorCharges],
    pub(super) kept: &'a mut [Kept],
    pub(super) slopes: &'a mut [[Value; SLOPES]],
    pub(super) currents: &'a mut [[Value; TERMINALS]],
    pub(super) settled: &'a mut Settled,
}

/// Transistors of a piece that may be evaluated together.
struct Together {
    /// How many there are, their numbers in the piece, and their branch
    /// voltages vgs, vds and vbs.
    count: usize,
    members: [usize; TRANSISTORS_PER_PIECE],
    voltages: [[Value; 4]; TRANSISTORS_PER_PIECE],
}

impl Together {
    const NONE: Self = Self {
        count: 0,
        members: [0; TRANSISTORS_PER_PIECE],
        voltages: [[0.0; 4]; TRANSISTORS_PER_PIECE],
    };

    #[inline(always)]
    fn add(&mut self, member: usize, [vgs, vds, vbs]: [Value; 3]) {
        self.members[self.count] = member;
        self.voltages[self.count] = [vgs, vds, vbs, 0.0];
        self.count += 1;
    }
}

/// What every piece of an evaluation reads.
#[derive(Clone, Copy)]
pub(super) struct TransistorEvaluation<'a> {
    /// Of each transistor.
    pub(super) places: &'a [TransistorPlace],
    pub(super) terminals: &'a [Terminals],
    /// Of each that [`Level1Card`] has the equations of, if the processor can
    /// evaluate them.
    pub(super) cards: &'a [Option<Level1Record>],
    /// Of each node, ground first, whether its voltage changed.
    pub(super) moved: &'a [bool],
    /// Whether the step's criteria accept a transistor at rest.
    pub(super) rest_converges: bool,
    pub(super) step: EvaluationStep<'a>,
    pub(super) history: &'a MosfetTransientHistory,
}

/// What [`TransistorEvaluation::cards`] holds of the transistors, in the order
/// of `places`: nothing for a processor that has no use for them.
pub(super) fn cards(mosfets: &[Mosfet], places: &[TransistorPlace]) -> Vec<Option<Level1Record>> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        return (mosfets.iter().zip(places))
            .map(|(mos, place)| mos.level1_record(&place.constants))
            .collect();
    }
    let _ = mosfets;
    places.iter().map(|_| None).collect()
}

/// The voltages of the gate branches at `(vgs, vds, vbs)`.
#[inline(always)]
fn gate_voltages<T: Lanes>((vgs, vds, vbs): (T, T, T)) -> [T; GATE_BRANCHES] {
    [vgs, vgs - vds, vgs - vbs]
}

/// The columns of four rows.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn transposed(rows: &[[Value; 4]; 4]) -> [Four; 4] {
    Four::transposed([
        Four::new(rows[0]),
        Four::new(rows[1]),
        Four::new(rows[2]),
        Four::new(rows[3]),
    ])
}

/// The rows of four columns.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn rows(columns: [Four; 4]) -> [[Value; 4]; 4] {
    let [a, b, c, d] = Four::transposed(columns);
    [a.to_array(), b.to_array(), c.to_array(), d.to_array()]
}

impl TransistorEvaluation<'_> {
    /// Evaluate the transistors of `piece`, as compiled for a processor with
    /// AVX2 where it is one. AVX2 has no fused multiply-add, so the arithmetic
    /// is the portable build's.
    pub(super) fn run(&self, piece: TransistorPiece<'_>) {
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx2")]
            fn wide(evaluation: &TransistorEvaluation<'_>, piece: TransistorPiece<'_>) {
                evaluation.run_as_compiled(piece, |piece, before, stores, members, voltages| {
                    evaluation.evaluate_together(piece, before, stores, members, voltages)
                });
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: the processor has AVX2, the one requirement of the
                // call.
                return unsafe { wide(self, piece) };
            }
        }
        self.run_as_compiled(piece, |_, _, _, _, _| false);
    }

    /// `evaluate_together` is [`Self::evaluate_together`] or, for a processor
    /// that has not the instructions, returns false.
    #[inline(always)]
    fn run_as_compiled(
        &self,
        mut piece: TransistorPiece<'_>,
        evaluate_together: impl Fn(
            &mut TransistorPiece<'_>,
            &ChargesBefore<'_>,
            bool,
            ([usize; 4], usize),
            [[Value; 4]; 4],
        ) -> bool,
    ) {
        let step = self.step;
        let before = ChargesBefore::of(self.history, self.places.len());
        *piece.settled = Settled::ALL;
        let mut alone = ([0; TRANSISTORS_PER_PIECE], 0);
        let mut leave_alone = |member: usize| {
            alone.0[alone.1] = member;
            alone.1 += 1;
        };
        let mut together = [Together::NONE; 2];
        for (member, (device, kept)) in piece.devices.iter_mut().zip(&mut *piece.kept).enumerate() {
            let index = piece.first + member;
            if *kept != Kept::Nothing && self.terminals[index].are_still(self.moved) {
                // The same voltages in the same step. All that can change is
                // the iterate before, which convergence is judged against.
                if *kept == Kept::All {
                    // Asked of a copy: the update would leave the transistor's
                    // currents, slopes and history as they are, but not its
                    // count of updates made at this iterate.
                    debug_assert!(device.clone().repeat_update(step.solution).is_some());
                    piece.settled.foretold &= self.rest_converges;
                    piece.settled.converged &= self.rest_converges;
                    continue;
                }
                if let Some(at_rest) = device.repeat_update(step.solution) {
                    *kept = Kept::unlimited(at_rest);
                    piece.settled.judge(step, device);
                    continue;
                }
            }
            if self.cards[index].is_some()
                && let Some(voltages) = device.moved_branch_voltages(step.solution)
            {
                let stores = self.places[index].gate_stores_charge();
                together[usize::from(stores)].add(member, voltages);
            } else {
                leave_alone(member);
            }
        }
        for (stores, together) in [false, true].into_iter().zip(&together) {
            let members = together.members[..together.count].chunks(4);
            for (own, own_voltages) in members.zip(together.voltages.chunks(4)) {
                let count = own.len();
                let (mut members, mut voltages) = ([own[0]; 4], [own_voltages[0]; 4]);
                members[..count].copy_from_slice(own);
                voltages[..count].copy_from_slice(&own_voltages[..count]);
                // One transistor is sooner evaluated by itself.
                if count == 1
                    || !evaluate_together(&mut piece, &before, stores, (members, count), voltages)
                {
                    own.iter().copied().for_each(&mut leave_alone);
                }
            }
        }
        for &member in &alone.0[..alone.1] {
            let index = piece.first + member;
            let device = &mut piece.devices[member];
            let kept = self.places[index].evaluate(
                index,
                device,
                step,
                &before,
                &mut piece.charges[member],
                &mut piece.slopes[member],
                &mut piece.currents[member],
            );
            piece.kept[member] = kept;
            piece.settled.judge(step, device);
            piece.settled.unlimited &= kept != Kept::Nothing;
        }
    }

    /// [`TransistorPlace::evaluate`] and [`Settled::judge`] of the first
    /// `count` of the `members` of `piece`, which the others repeat. They have
    /// [`Self::cards`] and are to move to the branch `voltages`, and the gates
    /// of all of them hold charge, or of none, as `stores` says. Returns
    /// whether it did: see [`Level1Card::update`].
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    fn evaluate_together(
        &self,
        piece: &mut TransistorPiece<'_>,
        history: &ChargesBefore<'_>,
        stores: bool,
        (members, count): ([usize; 4], usize),
        voltages: [[Value; 4]; 4],
    ) -> bool {
        let step = self.step;
        let indices = members.map(|member| piece.first + member);
        let [Some(a), Some(b), Some(c), Some(d)] = indices.map(|index| &self.cards[index]) else {
            return false;
        };
        let card = Level1Card::of([a, b, c, d]);
        let raw = transposed(&voltages);
        let raw = [raw[0], raw[1], raw[2]];
        let Some(updated) = card.update(piece.devices, (members, count), raw) else {
            return false;
        };

        let through = updated.currents();
        let zero = Four::all(0.0);
        let at = gate_voltages(through.evaluated);
        let mut charges = [[zero; GATE_BRANCHES], at, [zero; 3], [zero; 3], [zero; 3]];
        let mut conductances = [zero; BRANCHES];
        let mut carried = [zero; BRANCHES];
        if stores {
            let halves = card.capacitance_halves(&updated);
            let mut before = [[zero; GATE_BRANCHES]; 5];
            for (before, columns) in before.iter_mut().zip(&history.gates) {
                for (before, column) in before.iter_mut().zip(columns) {
                    *before = Four::from_lanes(|lane| column[indices[lane]]);
                }
            }
            let gates = GateCharges::at(step, at, halves, card.overlap_capacitances(), before);
            let there = through.terminal.0.equals(through.evaluated.0)
                & through.terminal.1.equals(through.evaluated.1)
                & through.terminal.2.equals(through.evaluated.2);
            let terminal = gate_voltages(through.terminal);
            for branch in 0..GATE_BRANCHES {
                let (flow, conductance) = (gates.flows[branch], gates.conductances[branch]);
                let followed = flow + conductance * (terminal[branch] - at[branch]);
                carried[branch] = Four::select(there, flow, followed);
                conductances[branch] = conductance;
            }
            let [source, drain, bulk, ..] = carried;
            charges = [
                halves,
                at,
                gates.charges,
                gates.flows,
                [source, drain, bulk],
            ];
        }

        let no = Four::mask([false; 4]);
        let tied = [no, no, no, card.bulk_on_source(), no];
        let (slopes, currents) = Linearization::of(
            &through,
            card.channel_stamp_terms(&through),
            conductances,
            carried,
            (card.polarity(), tied),
        )
        .placed();
        let currents = rows(currents);
        let (columns, _) = slopes.as_chunks::<4>();
        let slopes = [
            rows(columns[0]),
            rows(columns[1]),
            rows(columns[2]),
            rows(columns[3]),
        ];
        // The three branches of each kind and a zero.
        let charges = [
            rows([charges[0][0], charges[0][1], charges[0][2], zero]),
            rows([charges[1][0], charges[1][1], charges[1][2], zero]),
            rows([charges[2][0], charges[2][1], charges[2][2], zero]),
            rows([charges[3][0], charges[3][1], charges[3][2], zero]),
            rows([charges[4][0], charges[4][1], charges[4][2], zero]),
        ];
        let limited = through.limited.to_array();
        for (lane, &member) in members.iter().take(count).enumerate() {
            piece.currents[member] = currents[lane];
            let (rows, _) = piece.slopes[member].as_chunks_mut::<4>();
            for (row, found) in rows.iter_mut().zip(&slopes) {
                *row = found[lane];
            }
            let widened =
                |[source, drain, bulk, none]: [Value; 4]| [source, drain, bulk, none, none];
            let [source, drain, bulk, _] = charges[0][lane];
            piece.charges[member] = TransistorCharges {
                halves: [source, drain, bulk],
                voltages: widened(charges[1][lane]),
                charges: widened(charges[2][lane]),
                flows: widened(charges[3][lane]),
                currents: widened(charges[4][lane]),
            };
            piece.kept[member] = if limited[lane] {
                Kept::Nothing
            } else {
                Kept::unlimited(false)
            };
        }
        let settled = &mut *piece.settled;
        settled.unlimited &= !Four::any(through.limited);
        let [foretold, converged] = (step.criteria.filter(|_| settled.foretold))
            .map_or([false; 2], |criteria| updated.settled(criteria));
        settled.foretold = foretold;
        settled.converged &= converged;
        true
    }
}

impl TransistorPlace {
    pub(super) fn of(mos: &Mosfet) -> Self {
        let nodes = [
            mos.node_drain,
            mos.node_gate,
            mos.node_source,
            mos.node_bulk,
        ];
        let [drain, gate, source, bulk] = nodes;
        Self {
            nodes,
            constants: mos.classic_transient_constants(),
            polarity: mos.polarity(),
            tied: [
                gate == source,
                gate == drain,
                gate == bulk,
                bulk == source,
                bulk == drain,
            ],
        }
    }

    /// What the channel's `current` takes out of the drain's node.
    #[inline(always)]
    fn of_channel(&self, current: Value) -> Value {
        let [drain, _, source, _] = self.nodes;
        if drain == source { 0.0 } else { current }
    }

    /// Whether the gate holds any charge.
    pub(super) fn gate_stores_charge(&self) -> bool {
        self.constants.gate_stores_charge()
    }

    /// Which slopes and which currents of the transistor can be other than
    /// zero.
    pub(super) fn active(&self) -> ([bool; SLOPES], [bool; TERMINALS]) {
        // No sums and differences of a few distinct powers of four cancel.
        let gate = |value: Value| {
            if self.gate_stores_charge() {
                value
            } else {
                0.0
            }
        };
        let (gm, gds, gmb, gss, _) =
            Mosfet::channel_stamp_terms(self.nodes, 1.0, 4.0, 16.0, 64.0, 0.0);
        let branches = [gate(256.0), gate(1024.0), gate(4096.0), 16384.0, 65536.0];
        let (slopes, currents) = Linearization {
            polarity: self.polarity,
            tied: self.tied,
            channel: self.of_channel(1.0),
            channel_slopes: [gm, gds, gmb, gss],
            conductances: branches,
            currents: branches,
        }
        .placed();
        (
            slopes.map(|slope| slope != 0.0),
            currents.map(|current| current != 0.0),
        )
    }

    /// Move `mos`, transistor `index`, to the step's solution, and take its
    /// `charges` there. `slopes` and `currents` take the linearization: the
    /// currents out of the terminals' nodes, and how they rise with the
    /// terminals' voltages. Returns what another evaluation can keep.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn evaluate(
        &self,
        index: usize,
        mos: &mut Mosfet,
        step: EvaluationStep<'_>,
        before: &ChargesBefore<'_>,
        charges: &mut TransistorCharges,
        slopes: &mut [Value; SLOPES],
        currents: &mut [Value; TERMINALS],
    ) -> Kept {
        let repeated = mos.repeat_update(step.solution);
        let onset = if repeated.is_some() {
            None
        } else {
            mos.update_with_classic_transient_constants(step.solution, &self.constants)
        };
        let mut through = mos.classic_currents();
        let (mut found, conductances) =
            self.charges(index, mos, through.evaluated, onset, step, before);
        if through.terminal != through.evaluated {
            let (vgs, vds, vbs) = through.terminal;
            let at_terminals = [
                vgs,
                vgs - vds,
                vgs - vbs,
                mos.body_source_charge_branch_voltage(vbs),
                mos.body_drain_charge_branch_voltage(vds, vbs),
            ];
            for branch in 0..BRANCHES {
                let moved = at_terminals[branch] - found.voltages[branch];
                found.currents[branch] += conductances[branch] * moved;
            }
        }
        *charges = found;

        let (gm, gds, gmb, gss, _) = Mosfet::channel_stamp_terms(
            self.nodes,
            through.gm,
            through.gds,
            through.gmb,
            through.gss,
            0.0,
        );
        through.channel = self.of_channel(through.channel);
        (*slopes, *currents) = Linearization::of(
            &through,
            [gm, gds, gmb, gss],
            conductances,
            found.currents,
            (self.polarity, self.tied),
        )
        .placed();
        if through.limited {
            Kept::Nothing
        } else {
            Kept::unlimited(repeated == Some(true))
        }
    }

    /// The charges of `mos`, transistor `index`, at the branch voltages
    /// `(vgs, vds, vbs)`, one `step` after `before`, and the conductances of
    /// the branches that hold them. A junction has its exact charge. `onset`
    /// are the transistor's onset and saturation voltages at the bias, where
    /// an update found them.
    #[inline(always)]
    fn charges(
        &self,
        index: usize,
        mos: &Mosfet,
        (vgs, vds, vbs): (Value, Value, Value),
        onset: Option<(Value, Value)>,
        step: EvaluationStep<'_>,
        before: &ChargesBefore<'_>,
    ) -> (TransistorCharges, [Value; BRANCHES]) {
        let gate_voltages = gate_voltages((vgs, vds, vbs));
        let mut conductances = [0.0; BRANCHES];
        let mut found = TransistorCharges::default();
        for branch in 0..GATE_BRANCHES {
            found.voltages[branch] = gate_voltages[branch];
        }
        if self.constants.gate_stores_charge() {
            let constants = &self.constants;
            let halves: [Value; GATE_BRANCHES] = mos
                .transient_capacitance_halves_with_constants(vgs, vds, vbs, constants, onset)
                .into();
            let overlap: [Value; GATE_BRANCHES] = constants.overlap_capacitances().into();
            let before = (before.gates).map(|columns| columns.map(|column| column[index]));
            let gates = GateCharges::at(step, gate_voltages, halves, overlap, before);
            for branch in 0..GATE_BRANCHES {
                found.charges[branch] = gates.charges[branch];
                found.flows[branch] = gates.flows[branch];
                conductances[branch] = gates.conductances[branch];
            }
            found.halves = halves;
        }

        let stores = self.constants.body_junction_charge_mask();
        if stores != 0 {
            let stores = [stores & 1 != 0, stores & 2 != 0];
            let voltage = [
                mos.body_source_charge_branch_voltage(vbs),
                mos.body_drain_charge_branch_voltage(vds, vbs),
            ];
            let [source, drain] = [
                if stores[0] {
                    mos.body_source_junction_charge_and_capacitance_at(vbs)
                } else {
                    (0.0, 0.0)
                },
                if stores[1] {
                    mos.body_drain_junction_charge_and_capacitance_at(vds, vbs)
                } else {
                    (0.0, 0.0)
                },
            ];
            let (charge, capacitance) = ([source.0, drain.0], [source.1, drain.1]);
            let last = (before.junctions).map(|columns| columns.map(|column| column[index]));
            let (conductance, flow) = companions(step, capacitance, charge, last);
            for (junction, stores) in stores.into_iter().enumerate() {
                if stores {
                    let branch = GATE_BRANCHES + junction;
                    conductances[branch] = conductance[junction];
                    found.voltages[branch] = voltage[junction];
                    found.charges[branch] = charge[junction];
                    found.flows[branch] = flow[junction];
                }
            }
        }
        found.currents = found.flows;
        (found, conductances)
    }
}

/// The least [`NgspiceChargeTruncationContext::allowance`] of the gate
/// charges of the transistors at `places`, the first of which is number
/// `first`, as an evaluation `found` them.
pub(super) fn least_gate_allowance(
    first: usize,
    places: &[TransistorPlace],
    found: &[TransistorCharges],
    history: &MosfetTransientHistory,
    context: &NgspiceChargeTruncationContext,
) -> Value {
    /// Transistors worked out together, few enough to stay at hand.
    const RUN: usize = 64;
    let [mut charge, mut current, mut scratch] = [[0.0; RUN]; 3];
    let mut least = Value::INFINITY;
    let runs = places.chunks(RUN).zip(found.chunks(RUN));
    for (first, (places, found)) in (first..).step_by(RUN).zip(runs) {
        let count = places.len();
        for (branch, columns) in history.gate_columns().into_iter().enumerate() {
            let [before @ .., halves] = columns.map(|column| &column[first..first + count]);
            let now = charge.iter_mut().zip(&mut current);
            let devices = places.iter().zip(found).zip(halves);
            for ((charge, current), ((place, found), half)) in now.zip(devices) {
                let overlap: [Value; 3] = place.constants.overlap_capacitances().into();
                let capacitance = found.halves[branch] + half + overlap[branch];
                // A charge limits the step where it has a capacitance, if of
                // nothing; one without end does not.
                *charge = if capacitance.is_finite() && capacitance >= 0.0 {
                    found.charges[branch]
                } else {
                    Value::INFINITY
                };
                *current = found.flows[branch];
            }
            least = least.min(context.least_allowance(
                &charge[..count],
                &current[..count],
                before,
                &mut scratch,
            ));
        }
    }
    least
}

/// The accepted history of a run of transistors.
pub(super) struct HistoryPart<'a> {
    /// The voltage, charge and charge current of each gate branch, and half
    /// its Meyer capacitance.
    gates: [[&'a mut [Value]; 4]; 3],
    /// The voltage and charge of each body junction, both with the point
    /// before, and its charge current.
    junctions: [[&'a mut [Value]; 5]; 2],
    displacement: &'a mut [[Value; 5]],
}

impl<'a> HistoryPart<'a> {
    /// All of `history`, whose gate generations have been rotated.
    pub(super) fn all(history: &'a mut MosfetTransientHistory) -> Self {
        Self {
            gates: [
                [
                    &mut history.vgs_prev,
                    &mut history.qgs_prev,
                    &mut history.cqgs_prev,
                    &mut history.capgs_prev_half,
                ],
                [
                    &mut history.vgd_prev,
                    &mut history.qgd_prev,
                    &mut history.cqgd_prev,
                    &mut history.capgd_prev_half,
                ],
                [
                    &mut history.vgb_prev,
                    &mut history.qgb_prev,
                    &mut history.cqgb_prev,
                    &mut history.capgb_prev_half,
                ],
            ],
            junctions: [
                [
                    &mut history.vbs_j_prev,
                    &mut history.vbs_j_prev_prev,
                    &mut history.qbs_prev,
                    &mut history.qbs_prev_prev,
                    &mut history.cqbs_prev,
                ],
                [
                    &mut history.vbd_j_prev,
                    &mut history.vbd_j_prev_prev,
                    &mut history.qbd_prev,
                    &mut history.qbd_prev_prev,
                    &mut history.cqbd_prev,
                ],
            ],
            displacement: &mut history.accepted_displacement_currents,
        }
    }

    /// Split off that of the next `count` transistors.
    pub(super) fn take(&mut self, count: usize) -> HistoryPart<'a> {
        HistoryPart {
            gates: (self.gates.each_mut()).map(|gate| gate.each_mut().map(|own| take(own, count))),
            junctions: (self.junctions.each_mut())
                .map(|junction| junction.each_mut().map(|own| take(own, count))),
            displacement: take(&mut self.displacement, count),
        }
    }

    /// Accept what the transistors at `places` found.
    pub(super) fn accept(&mut self, places: &[TransistorPlace], found: &[TransistorCharges]) {
        for (index, (place, charges)) in places.iter().zip(found).enumerate() {
            for (branch, [voltage, charge, current, half]) in self.gates.iter_mut().enumerate() {
                voltage[index] = charges.voltages[branch];
                charge[index] = charges.charges[branch];
                current[index] = charges.flows[branch];
                half[index] = charges.halves[branch];
            }
            let stores = place.constants.body_junction_charge_mask();
            for (junction, [voltage, voltage_before, charge, charge_before, current]) in
                self.junctions.iter_mut().enumerate()
            {
                if stores & (1 << junction) != 0 {
                    let branch = GATE_BRANCHES + junction;
                    voltage_before[index] = voltage[index];
                    voltage[index] = charges.voltages[branch];
                    charge_before[index] = charge[index];
                    charge[index] = charges.charges[branch];
                    current[index] = charges.flows[branch];
                }
            }
            self.displacement[index] = charges.currents;
        }
    }
}
