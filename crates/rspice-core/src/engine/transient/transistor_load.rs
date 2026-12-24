//! What [`NetworkLoad`] knows of a classic MOS transistor (LEVEL 1, 2, 3, 6
//! or 9): where it is connected, what one evaluation at an iterate gives, and
//! what the truncation error and the accepted history take from that.

use super::load_rows::take;
use super::*;
use crate::NodeId;
use crate::device::mosfet::ClassicMosTransientConstants;
use crate::device::{Mosfet, NonlinearConvergenceCriteria, NonlinearDevice};

/// The terminals of a transistor: drain, gate, source and bulk, in that order
/// wherever this file lists them.
pub(super) const TERMINALS: usize = 4;
/// How each terminal's current rises with the voltage of each, row by row.
pub(super) const SLOPES: usize = TERMINALS * TERMINALS;

/// What does not change of a transistor during a run.
pub(super) struct TransistorPlace {
    pub(super) nodes: [NodeId; TERMINALS],
    constants: ClassicMosTransientConstants,
    /// Whether the body junctions conduct from the bulk or into it.
    bulk_is_anode: bool,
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
struct Linearization {
    /// Of the channel, from drain to source.
    channel: Value,
    /// Its transconductance, its output and bulk conductances and its source
    /// diagonal, as [`Mosfet::channel_stamp_terms`] places them.
    channel_slopes: [Value; 4],
    /// The conductance of each of the [`BRANCHES`], and what it carries.
    conductances: [Value; BRANCHES],
    currents: [Value; BRANCHES],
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
fn companions<const N: usize>(
    step: EvaluationStep<'_>,
    slope: [Value; N],
    charge: [Value; N],
    [last, second_last, last_current]: [[Value; N]; 3],
) -> ([Value; N], [Value; N]) {
    let (coeff, dt) = (step.coeff, step.dt);
    let conductance = slope.map(|slope| coeff.coeff_g * slope / dt);
    let mut current: [Value; N] =
        std::array::from_fn(|branch| coeff.coeff_g * (charge[branch] - last[branch]) / dt);
    if coeff.needs_two_history {
        for branch in 0..N {
            let earlier = second_last[branch] - last[branch];
            current[branch] -= coeff.coeff_v_n_minus_1 * earlier / dt;
        }
    }
    if coeff.coeff_i_n != 0.0 {
        for branch in 0..N {
            current[branch] -= coeff.coeff_i_n * last_current[branch];
        }
    }
    let finite = (0..N).all(|branch| (conductance[branch] + current[branch]).is_finite());
    if finite {
        return (conductance, current);
    }
    // A product that overflows may have a quotient that does not.
    let terms: [_; N] = std::array::from_fn(|branch| {
        let history = BranchChargeHistory {
            q_prev: last[branch],
            q_prev_prev: second_last[branch],
            cq_prev: last_current[branch],
        };
        nonlinear_charge_companion_terms(coeff, dt, slope[branch], 0.0, charge[branch], history)
    });
    (terms.map(|terms| terms.0), terms.map(|terms| terms.3))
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

/// What every piece of an evaluation reads.
#[derive(Clone, Copy)]
pub(super) struct TransistorEvaluation<'a> {
    /// Of each transistor.
    pub(super) places: &'a [TransistorPlace],
    pub(super) terminals: &'a [Terminals],
    /// Of each node, ground first, whether its voltage changed.
    pub(super) moved: &'a [bool],
    /// Whether the step's criteria accept a transistor at rest.
    pub(super) rest_converges: bool,
    pub(super) step: EvaluationStep<'a>,
    pub(super) history: &'a MosfetTransientHistory,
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
                evaluation.run_as_compiled(piece);
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: the processor has AVX2, the one requirement of the
                // call.
                return unsafe { wide(self, piece) };
            }
        }
        self.run_as_compiled(piece);
    }

    #[inline(always)]
    fn run_as_compiled(&self, piece: TransistorPiece<'_>) {
        let step = self.step;
        let TransistorPiece {
            first,
            devices,
            charges,
            kept,
            slopes,
            currents,
            settled,
        } = piece;
        let before = ChargesBefore::of(self.history, self.places.len());
        *settled = Settled::ALL;
        // Whether all have converged is known once one has not.
        let judge = |settled: &mut Settled, device: &Mosfet| {
            settled.converged = settled.converged
                && (step.criteria).is_some_and(|criteria| device.is_converged(criteria));
        };
        for ((((index, device), charges), kept), (slopes, currents)) in (first..)
            .zip(devices)
            .zip(charges)
            .zip(kept)
            .zip(slopes.iter_mut().zip(currents))
        {
            if *kept != Kept::Nothing && self.terminals[index].are_still(self.moved) {
                // The same voltages in the same step. All that can change is
                // the iterate before, which convergence is judged against.
                if *kept == Kept::All {
                    // Asked of a copy: the update would leave the transistor's
                    // currents, slopes and history as they are, but not its
                    // count of updates made at this iterate.
                    debug_assert!(device.clone().repeat_update(step.solution).is_some());
                    settled.converged &= self.rest_converges;
                    continue;
                }
                if let Some(at_rest) = device.repeat_update(step.solution) {
                    *kept = Kept::unlimited(at_rest);
                    judge(settled, device);
                    continue;
                }
            }
            *kept = self.places[index]
                .evaluate(index, device, step, &before, charges, slopes, currents);
            judge(settled, device);
            settled.unlimited &= *kept != Kept::Nothing;
        }
        settled.foretold = settled.converged;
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
            bulk_is_anode: mos.polarity() > 0.0,
            tied: [
                gate == source,
                gate == drain,
                gate == bulk,
                bulk == source,
                bulk == drain,
            ],
        }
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
        let mut slopes = [0.0; SLOPES];
        let mut currents = [0.0; TERMINALS];
        let branches = [gate(256.0), gate(1024.0), gate(4096.0), 16384.0, 65536.0];
        self.place(
            Linearization {
                channel: 1.0,
                channel_slopes: [gm, gds, gmb, gss],
                conductances: branches,
                currents: branches,
            },
            &mut slopes,
            &mut currents,
        );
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
        let through = mos.classic_currents();
        let (mut found, mut conductances) =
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

        let mut carried = found.currents;
        for branch in 0..BRANCHES {
            let conducts = conductances[branch] > 0.0;
            if !conducts {
                conductances[branch] = 0.0;
                carried[branch] = 0.0;
            }
        }
        conductances[BULK_TO_SOURCE] += through.gbs;
        carried[BULK_TO_SOURCE] += through.body_source;
        conductances[BULK_TO_DRAIN] += through.gbd;
        carried[BULK_TO_DRAIN] += through.body_drain;
        let (gm, gds, gmb, gss, _) = Mosfet::channel_stamp_terms(
            self.nodes,
            through.gm,
            through.gds,
            through.gmb,
            through.gss,
            0.0,
        );
        self.place(
            Linearization {
                channel: through.channel,
                channel_slopes: [gm, gds, gmb, gss],
                conductances,
                currents: carried,
            },
            slopes,
            currents,
        );
        if through.limited {
            Kept::Nothing
        } else {
            Kept::unlimited(repeated == Some(true))
        }
    }

    /// The charges of `mos`, transistor `index`, at the branch voltages
    /// `(vgs, vds, vbs)`, one `step` after `before`, and the conductances of
    /// the branches that hold them. A gate charge moves by the mean of the
    /// capacitances at the two ends of the step times the voltage; a junction
    /// has its exact charge. `onset` are the transistor's onset and saturation
    /// voltages at the bias, where an update found them.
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
        let gate_voltages = [vgs, vgs - vds, vgs - vbs];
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
            let [half, voltage, last @ .., last_current] =
                (before.gates).map(|columns| columns.map(|column| column[index]));
            let capacitance = std::array::from_fn(|branch| {
                let sum = halves[branch] + half[branch] + overlap[branch];
                if sum > 0.0 && sum < Value::INFINITY {
                    sum
                } else {
                    0.0
                }
            });
            let charge = std::array::from_fn(|branch| {
                let moved = gate_voltages[branch] - voltage[branch];
                last[0][branch] + capacitance[branch] * moved
            });
            let (conductance, flow) =
                companions(step, capacitance, charge, [last[0], last[1], last_current]);
            for branch in 0..GATE_BRANCHES {
                // Without a capacitance the branch keeps its charge.
                let moves = conductance[branch] != 0.0;
                found.charges[branch] = if moves {
                    charge[branch]
                } else {
                    last[0][branch]
                };
                found.flows[branch] = if moves { flow[branch] } else { 0.0 };
                conductances[branch] = conductance[branch];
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

    /// The currents out of the terminals' nodes and how they rise with the
    /// terminals' voltages, of what the channel and the branches carry.
    #[inline(always)]
    fn place(
        &self,
        carried: Linearization,
        slopes: &mut [Value; SLOPES],
        currents: &mut [Value; TERMINALS],
    ) {
        let own = |values: [Value; BRANCHES]| -> [Value; BRANCHES] {
            std::array::from_fn(|branch| {
                if self.tied[branch] {
                    0.0
                } else {
                    values[branch]
                }
            })
        };
        let [gs, gd, gb, bs, bd] = own(carried.conductances);
        let [igs, igd, igb, ibs, ibd] = own(carried.currents);
        let [gm, gds, gmb, gss] = carried.channel_slopes;
        *slopes = [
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

        let [drain, _, source, _] = self.nodes;
        let channel = if drain == source {
            0.0
        } else {
            carried.channel
        };
        let out_of_bulk = |through: Value| {
            if self.bulk_is_anode {
                through
            } else {
                -through
            }
        };
        let (into_source, into_drain) = (out_of_bulk(ibs), out_of_bulk(ibd));
        *currents = [
            channel - igd - into_drain,
            igs + igd + igb,
            -channel - igs - into_source,
            into_source + into_drain - igb,
        ];

        // The usual transistor has its bulk on its source: one terminal, whose
        // entries of the matrix then take one slope each.
        if self.tied[BULK_TO_SOURCE] {
            let (rows, _) = slopes.as_chunks_mut::<TERMINALS>();
            for [.., source, bulk] in rows.iter_mut() {
                *source += std::mem::take(bulk);
            }
            let [_, _, source, bulk] = rows else {
                unreachable!("a row for each terminal");
            };
            for (source, bulk) in source.iter_mut().zip(bulk) {
                *source += std::mem::take(bulk);
            }
            let [.., source, bulk] = currents;
            *source += std::mem::take(bulk);
        }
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
