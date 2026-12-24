//! What [`NetworkLoad`] knows of a classic MOS transistor (LEVEL 1, 2, 3, 6
//! or 9): where it is connected, what one evaluation at an iterate gives, and
//! what the truncation error and the accepted history take from that.

use super::load_rows::take;
use super::state::MosfetChargeBranch;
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
}

/// The charges of a transistor at an iterate, taken where its Newton limiter
/// put it.
#[derive(Clone, Copy, Default)]
pub(super) struct TransistorCharges {
    /// Half of each Meyer capacitance; the next step averages with them.
    halves: (Value, Value, Value),
    /// Gate to source, gate to drain, gate to bulk, and the source and drain
    /// junctions.
    branches: [MosfetChargeBranch; 5],
    /// What each branch carries at the terminals' own voltages.
    currents: [Value; 5],
}

/// What the transistors of one piece of work reported together.
#[derive(Clone, Copy)]
pub(super) struct Settled {
    pub(super) converged: bool,
    /// Every device was evaluated at the iterate itself.
    pub(super) unlimited: bool,
}

impl Settled {
    pub(super) const ALL: Self = Self {
        converged: true,
        unlimited: true,
    };
    pub(super) const NOT: Self = Self {
        converged: false,
        unlimited: false,
    };
}

/// The step an evaluation belongs to.
#[derive(Clone, Copy)]
pub(super) struct EvaluationStep<'a> {
    pub(super) coeff: &'a CompanionCoefficients,
    pub(super) dt: Value,
    pub(super) criteria: NonlinearConvergenceCriteria,
    pub(super) solution: &'a [Value],
}

impl TransistorPlace {
    pub(super) fn of(mos: &Mosfet) -> Self {
        Self {
            nodes: [
                mos.node_drain,
                mos.node_gate,
                mos.node_source,
                mos.node_bulk,
            ],
            constants: mos.classic_transient_constants(),
            bulk_is_anode: mos.polarity() > 0.0,
        }
    }

    /// Move `mos`, transistor `index`, to the step's solution. `slopes` and
    /// `currents` take the linearization there: the currents out of the
    /// terminals' nodes, and how they rise with the terminals' voltages.
    pub(super) fn evaluate(
        &self,
        index: usize,
        mos: &mut Mosfet,
        step: EvaluationStep<'_>,
        history: &MosfetTransientHistory,
        slopes: &mut [Value],
        currents: &mut [Value],
    ) -> (TransistorCharges, Settled) {
        mos.update_with_classic_transient_constants(step.solution, &self.constants);
        let converged = mos.is_converged(step.criteria);
        let through = mos.classic_currents();
        let (branches, halves) = Engine::mosfet_charge_branches(
            mos,
            index,
            through.evaluated,
            step.coeff,
            step.dt,
            history,
            Some(&self.constants),
        );
        let mut charges = TransistorCharges {
            halves,
            branches,
            currents: branches.map(|branch| branch.current),
        };
        if through.terminal != through.evaluated {
            let (vgs, vds, vbs) = through.terminal;
            let at_terminals = [
                vgs,
                vgs - vds,
                vgs - vbs,
                mos.body_source_charge_branch_voltage(vbs),
                mos.body_drain_charge_branch_voltage(vds, vbs),
            ];
            for ((current, branch), voltage) in
                (charges.currents.iter_mut().zip(&branches)).zip(at_terminals)
            {
                *current += branch.conductance * (voltage - branch.voltage);
            }
        }

        let [drain, gate, source, bulk] = self.nodes;
        let [mut gs, mut gd, mut gb, mut bs, mut bd] = [(0.0, 0.0); 5];
        for (place, (branch, current)) in [&mut gs, &mut gd, &mut gb, &mut bs, &mut bd]
            .into_iter()
            .zip(branches.iter().zip(charges.currents))
        {
            if branch.conductance > 0.0 {
                *place = (branch.conductance, current);
            }
        }
        bs = (bs.0 + through.gbs, bs.1 + through.body_source);
        bd = (bd.0 + through.gbd, bd.1 + through.body_drain);
        // A branch between two terminals on one node carries nothing out of
        // it, and its conductance would only round the node's other ones.
        for (branch, ends) in [
            (&mut gs, (gate, source)),
            (&mut gd, (gate, drain)),
            (&mut gb, (gate, bulk)),
            (&mut bs, (bulk, source)),
            (&mut bd, (bulk, drain)),
        ] {
            if ends.0 == ends.1 {
                *branch = (0.0, 0.0);
            }
        }
        let channel = if drain == source {
            0.0
        } else {
            through.channel
        };
        let (gm, gds, gmb, gss, _) = Mosfet::channel_stamp_terms(
            self.nodes,
            through.gm,
            through.gds,
            through.gmb,
            through.gss,
            0.0,
        );

        slopes.copy_from_slice(&[
            // Out of the drain's node.
            gds + gd.0 + bd.0,
            gm - gd.0,
            -gss,
            gmb - bd.0,
            // Out of the gate's.
            -gd.0,
            gs.0 + gd.0 + gb.0,
            -gs.0,
            -gb.0,
            // Out of the source's.
            -gds,
            -gm - gs.0,
            gss + gs.0 + bs.0,
            -gmb - bs.0,
            // Out of the bulk's.
            -bd.0,
            -gb.0,
            -bs.0,
            gb.0 + bs.0 + bd.0,
        ]);
        let out_of_bulk = |through: Value| {
            if self.bulk_is_anode {
                through
            } else {
                -through
            }
        };
        let (into_source, into_drain) = (out_of_bulk(bs.1), out_of_bulk(bd.1));
        currents.copy_from_slice(&[
            channel - gd.1 - into_drain,
            gs.1 + gd.1 + gb.1,
            -channel - gs.1 - into_source,
            into_source + into_drain - gb.1,
        ]);
        let settled = Settled {
            converged,
            unlimited: !through.limited,
        };
        (charges, settled)
    }

    /// The step the gate charges of transistor `index` allow.
    pub(super) fn truncation_limit(
        &self,
        index: usize,
        charges: &TransistorCharges,
        history: &MosfetTransientHistory,
        context: &NgspiceChargeTruncationContext,
    ) -> Option<Value> {
        let [gs, gd, gb, ..] = charges.branches;
        context.mosfet_gate_limit_from_cached_charges_and_overlap(
            index,
            &[gs, gd, gb].map(|branch| (branch.charge, branch.current)),
            charges.halves,
            self.constants.overlap_capacitances(),
            history,
        )
    }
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
            let (gates, junctions) = charges.branches.split_at(3);
            let halves = [charges.halves.0, charges.halves.1, charges.halves.2];
            for (([voltage, charge, current, kept], branch), half) in
                (self.gates.iter_mut().zip(gates)).zip(halves)
            {
                voltage[index] = branch.voltage;
                charge[index] = branch.charge;
                current[index] = branch.current;
                kept[index] = half;
            }
            let stores = place.constants.body_junction_charge_mask();
            for (junction, ([voltage, voltage_before, charge, charge_before, current], branch)) in
                (self.junctions.iter_mut().zip(junctions)).enumerate()
            {
                if stores & (1 << junction) != 0 {
                    voltage_before[index] = voltage[index];
                    voltage[index] = branch.voltage;
                    charge_before[index] = charge[index];
                    charge[index] = branch.charge;
                    current[index] = branch.current;
                }
            }
            self.displacement[index] = charges.currents;
        }
    }
}
