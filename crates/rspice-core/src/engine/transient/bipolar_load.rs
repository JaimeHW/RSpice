//! What [`NetworkLoad`] knows of a Gummel-Poon transistor: where it is
//! connected, what one evaluation at an iterate gives, and what the truncation
//! error and the accepted history take from that.
//!
//! [`Bjt::load_junctions`] gives the currents and charges across a
//! transistor's junctions. This file has the charges flow and brings it all to
//! the terminals.

use rspice_core_devices::device::semiconductor::{
    GUMMEL_POON_CHARGES, GummelPoonCard, JunctionLoad,
};

use super::load_rows::{LEAVES, add_branch_terms};
use super::transistor_load::{EvaluationStep, Settled};
use super::truncation::ChargeSamples;
use super::*;
use crate::device::Bjt;
use crate::solver::StaticMatrix;
use crate::{CircuitData, NodeId};

/// The terminals of a transistor: collector, base, emitter and substrate, in
/// that order wherever this file lists them.
const TERMINALS: usize = 4;
const COLLECTOR: usize = 0;
const BASE: usize = 1;
const SUBSTRATE: usize = 3;

/// The currents of each transistor: into its terminals, and from the lead of
/// its base to the collector, past the base's resistance.
pub(super) const CURRENTS: usize = TERMINALS + 1;
const OUTSIDE: usize = TERMINALS;
/// How each terminal's current rises with the voltage of each, row by row, and
/// how the last current rises with the voltage it flows across.
pub(super) const SLOPES: usize = TERMINALS * TERMINALS + 1;
const OUTSIDE_SLOPE: usize = TERMINALS * TERMINALS;

/// The branch of the accepted history each of the charges is.
const BRANCHES: [usize; GUMMEL_POON_CHARGES] = [
    BJT_QBE_BRANCH_INDEX,
    BJT_QBC_BRANCH_INDEX,
    BJT_QBCX_BRANCH_INDEX,
    BJT_QBCP_BRANCH_INDEX,
];
/// Those whose truncation error is tested, as
/// [`Engine::legacy_bjt_ngspice_truncation_limit`] has it.
const TESTED: [usize; 3] = [0, 1, 3];

/// What does not change of a transistor during a run.
pub(super) struct BipolarPlace {
    card: GummelPoonCard,
    nodes: [NodeId; TERMINALS],
    /// The lead of the base, where a charge joins it to the collector.
    lead: Option<NodeId>,
    /// The terminal the substrate's junction joins to the substrate.
    joined: usize,
    has_substrate: bool,
    stores: [bool; GUMMEL_POON_CHARGES],
}

/// The charges of a transistor at an iterate, and what each carries.
#[derive(Clone, Copy, Default)]
pub(super) struct BipolarCharges {
    charges: [Value; GUMMEL_POON_CHARGES],
    flows: [Value; GUMMEL_POON_CHARGES],
}

/// The transistors of one piece of work, the first of which is number `first`,
/// and the part of the load's arrays it fills.
pub(super) struct BipolarPiece<'a> {
    pub(super) first: usize,
    pub(super) devices: &'a mut [Bjt],
    pub(super) charges: &'a mut [BipolarCharges],
    pub(super) slopes: &'a mut [[Value; SLOPES]],
    pub(super) currents: &'a mut [[Value; CURRENTS]],
    pub(super) settled: &'a mut Settled,
}

impl BipolarPlace {
    /// Where the transistors of `circuit` are, or None where one of them is of
    /// a card the load does not serve.
    pub(super) fn all(circuit: &CircuitData) -> Option<Vec<Self>> {
        circuit.bjts.devices.iter().map(Self::of).collect()
    }

    fn of(device: &Bjt) -> Option<Self> {
        let card = device.gummel_poon_card()?;
        Some(Self {
            nodes: [
                device.node_collector,
                device.node_base,
                device.node_emitter,
                device.node_substrate,
            ],
            lead: card.lead(),
            joined: if card.is_lateral() { BASE } else { COLLECTOR },
            has_substrate: card.has_substrate(device),
            stores: card.stores(),
            card,
        })
    }

    /// Whether a current of row `row` can rise with the voltage of terminal
    /// `column`.
    fn conducts(&self, row: usize, column: usize) -> bool {
        match (row == SUBSTRATE, column == SUBSTRATE) {
            (false, false) => true,
            (true, true) => self.has_substrate,
            (true, false) => self.has_substrate && column == self.joined,
            (false, true) => self.has_substrate && row == self.joined,
        }
    }

    /// The node that two or all three of the collector, the base and the emitter
    /// share, if they do.
    fn shared_node(&self) -> Option<NodeId> {
        let [collector, base, emitter, _] = self.nodes;
        if collector == base || collector == emitter {
            Some(collector)
        } else {
            (base == emitter).then_some(base)
        }
    }

    /// Have the rows of the nodes sum this transistor's currents, the first of
    /// which is number `first`.
    pub(super) fn add_terms(&self, row_terms: &mut [Vec<u32>], first: usize) {
        for (terminal, &node) in self.nodes.iter().enumerate() {
            if node > 0 && (terminal != SUBSTRATE || self.has_substrate) {
                row_terms[node - 1].push((first + terminal) as u32 | LEAVES);
            }
        }
        if let Some(lead) = self.lead {
            add_branch_terms(row_terms, first + OUTSIDE, [(lead, self.nodes[COLLECTOR])]);
        }
    }

    /// Have the values of `matrix` take this transistor's slopes, the first of
    /// which is number `first`: those with their sign turned where `negated`
    /// says. None where the matrix has no place for one.
    ///
    /// The slopes between terminals that share a node cancel there, but each is
    /// a rounded sum, and what is left of a junction's 1e21 S would swamp the
    /// circuit's own conductance. The other slopes give that node's row and
    /// column instead: the currents add up to nothing, and depend on nothing but
    /// differences of voltages.
    pub(super) fn add_entries(
        &self,
        matrix: &StaticMatrix,
        entries: &mut Vec<(u32, u32)>,
        first: usize,
        negated: u32,
    ) -> Option<()> {
        let mut add = |row: NodeId, column: NodeId, source: u32| {
            if row > 0 && column > 0 {
                entries.push((matrix.get_index(row - 1, column - 1)?.0 as u32, source));
            }
            Some(())
        };
        let shared = self.shared_node();
        for (row, &row_node) in self.nodes.iter().enumerate() {
            for (column, &column_node) in self.nodes.iter().enumerate() {
                if !self.conducts(row, column) {
                    continue;
                }
                let slope = (first + TERMINALS * row + column) as u32;
                let Some(shared) = shared else {
                    add(row_node, column_node, slope)?;
                    continue;
                };
                if row_node != shared && column_node != shared {
                    add(row_node, column_node, slope)?;
                    add(shared, shared, slope)?;
                    add(row_node, shared, slope | negated)?;
                    add(shared, column_node, slope | negated)?;
                }
            }
        }
        let collector = self.nodes[COLLECTOR];
        if let Some(lead) = self.lead.filter(|&lead| lead != collector) {
            let slope = (first + OUTSIDE_SLOPE) as u32;
            add(lead, lead, slope)?;
            add(collector, collector, slope)?;
            add(lead, collector, slope | negated)?;
            add(collector, lead, slope | negated)?;
        }
        Some(())
    }

    /// The products of the slopes of current number `current` and `solution`,
    /// summed, and the sum of their magnitudes.
    pub(super) fn products(
        &self,
        slopes: &[Value],
        current: usize,
        solution: &[Value],
    ) -> (Value, Value) {
        let at = |node| Engine::node_voltage(solution, node);
        if current == OUTSIDE {
            let lead = self.lead.expect("a charge at the base's lead");
            let slope = slopes[OUTSIDE_SLOPE];
            let (from, to) = (slope * at(lead), slope * at(self.nodes[COLLECTOR]));
            return (from - to, from.abs() + to.abs());
        }
        let row = &slopes[TERMINALS * current..][..TERMINALS];
        (row.iter().zip(self.nodes)).fold((0.0, 0.0), |(sum, gross), (slope, node)| {
            let product = slope * at(node);
            (sum + product, gross + product.abs())
        })
    }

    /// Bring `load`, whose charges make `flows` and conduct by `conductances`,
    /// to the terminals.
    #[inline]
    fn place(
        &self,
        load: &JunctionLoad,
        flows: &[Value; GUMMEL_POON_CHARGES],
        gain: Value,
        slopes: &mut [Value; SLOPES],
        currents: &mut [Value; CURRENTS],
    ) {
        let [to_emitter, mut to_collector, outside, to_substrate] = *flows;
        let [
            emitter_gain,
            mut collector_gain,
            outside_gain,
            substrate_gain,
        ] = load.capacitances.map(|capacitance| gain * capacitance);
        let transfer = gain * load.transcapacitance;
        if self.lead.is_some() {
            currents[OUTSIDE] = outside;
            slopes[OUTSIDE_SLOPE] = outside_gain;
        } else {
            to_collector += outside;
            collector_gain += outside_gain;
        }

        // How each current rises with the base-emitter and the base-collector
        // voltage, and from there with the terminals'.
        let mut into = [
            load.collector - to_collector,
            load.base + (to_emitter + to_collector),
            load.emitter - to_emitter,
            load.substrate - to_substrate,
        ];
        let across = [
            [
                load.collector_slopes[0],
                load.collector_slopes[1] - collector_gain,
            ],
            [
                load.base_slopes[0] + emitter_gain,
                load.base_slopes[1] + (transfer + collector_gain),
            ],
            [
                load.emitter_slopes[0] - emitter_gain,
                load.emitter_slopes[1] - transfer,
            ],
        ];
        for (row, [by_emitter, by_collector]) in across.into_iter().enumerate() {
            slopes[TERMINALS * row..][..TERMINALS].copy_from_slice(&[
                -by_collector,
                by_emitter + by_collector,
                -by_emitter,
                0.0,
            ]);
        }
        slopes[TERMINALS * SUBSTRATE..][..TERMINALS].fill(0.0);
        if self.has_substrate {
            let through = load.substrate_conductance + substrate_gain;
            into[self.joined] -= load.substrate - to_substrate;
            slopes[TERMINALS * self.joined + self.joined] += through;
            slopes[TERMINALS * self.joined + SUBSTRATE] = -through;
            slopes[TERMINALS * SUBSTRATE + self.joined] = -through;
            slopes[TERMINALS * SUBSTRATE + SUBSTRATE] = through;
        }
        if !load.unlimited {
            // The limiter holds the transistor away from the iterate, which
            // its tangents then lead to.
            let [of_emitter, of_collector, of_substrate] = load.offsets;
            for (into, [by_emitter, by_collector]) in into.iter_mut().zip(across) {
                *into += by_emitter * of_emitter + by_collector * of_collector;
            }
            if self.has_substrate {
                let more = slopes[TERMINALS * SUBSTRATE + SUBSTRATE] * of_substrate;
                into[self.joined] += more;
                into[SUBSTRATE] -= more;
            }
        }
        currents[..TERMINALS].copy_from_slice(&into);
    }
}

impl BipolarPiece<'_> {
    /// Move the transistors of the piece to the step's solution and take what
    /// they carry and store there.
    pub(super) fn run(
        self,
        places: &[BipolarPlace],
        step: EvaluationStep<'_>,
        history: &BjtTransientHistory,
    ) {
        *self.settled = Settled::ALL;
        let gain = Engine::jfet_companion_geq(step.coeff, 1.0, step.dt);
        for (((index, device), kept), (slopes, currents)) in (self.first..)
            .zip(self.devices)
            .zip(self.charges)
            .zip(self.slopes.iter_mut().zip(self.currents))
        {
            let place = &places[index];
            let load = device.load_junctions(&place.card, step.solution, step.criteria);
            self.settled.converged &= load.converged;
            self.settled.foretold &= load.foretold;
            self.settled.unlimited &= load.unlimited;
            kept.charges = load.charges;
            for charge in 0..GUMMEL_POON_CHARGES {
                if place.stores[charge] {
                    kept.flows[charge] = Engine::jfet_companion_ccap(
                        step.coeff,
                        step.dt,
                        load.charges[charge],
                        before(history, index, charge),
                    );
                }
            }
            place.place(&load, &kept.flows, gain, slopes, currents);
        }
    }
}

/// The accepted history of a charge.
#[inline]
fn before(history: &BjtTransientHistory, index: usize, charge: usize) -> BranchChargeHistory {
    let branch = BRANCHES[charge];
    BranchChargeHistory {
        q_prev: history.charge_q_prev[index][branch],
        q_prev_prev: history.charge_q_prev_prev[index][branch],
        cq_prev: history.charge_cq_prev[index][branch],
    }
}

/// [`Engine::legacy_bjt_ngspice_truncation_limit`] of the transistors at
/// `places`, whose charges are `charges` after `step`.
pub(super) fn truncation_limit(
    places: &[BipolarPlace],
    charges: &[BipolarCharges],
    history: &BjtTransientHistory,
    truncation: &NgspiceChargeTruncationContext,
) -> Option<Value> {
    let mut least = truncation.least();
    for (index, (place, kept)) in places.iter().zip(charges).enumerate() {
        for charge in TESTED {
            // A charge that is always zero allows any step.
            if !place.stores[charge] {
                continue;
            }
            let BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev,
            } = before(history, index, charge);
            least.note(ChargeSamples {
                q_curr: kept.charges[charge],
                q_prev,
                q_prev_prev,
                q_prev_prev_prev: history.charge_q_prev_prev_prev[index][BRANCHES[charge]],
                cq_curr: kept.flows[charge],
                cq_prev,
            });
        }
    }
    let widest = 2.0 * truncation.dt();
    Some(least.step().map_or(widest, |limit| limit.min(widest)))
}

/// Have `history` take the charges and currents of the transistors `devices`,
/// at `places`, evaluated at `solution`, which the step accepted.
pub(super) fn accept(
    devices: &[Bjt],
    places: &[BipolarPlace],
    charges: &[BipolarCharges],
    currents: &[Value],
    solution: &[Value],
    history: &mut BjtTransientHistory,
) {
    let currents = currents.as_chunks::<CURRENTS>().0;
    for (index, (((device, place), kept), currents)) in (devices.iter())
        .zip(places)
        .zip(charges)
        .zip(currents)
        .enumerate()
    {
        let [collector, base, emitter, substrate, _] = *currents;
        history.accepted_terminal_currents[index] = Some([collector, base, emitter, substrate]);
        history.accepted_external_bc_current[index] = kept.flows[2];
        // The others are zero all through.
        for (charge, branch) in BRANCHES.into_iter().enumerate() {
            if place.stores[charge] {
                history.charge_q_prev_prev_prev[index][branch] =
                    history.charge_q_prev_prev[index][branch];
                history.charge_q_prev_prev[index][branch] = history.charge_q_prev[index][branch];
                history.charge_q_prev[index][branch] = kept.charges[charge];
                history.charge_cq_prev[index][branch] = kept.flows[charge];
            }
        }
        history.dynamic_internal_prev_prev[index] = history.dynamic_internal_prev[index];
        history.dynamic_internal_prev[index] = device.mna_internal_state_at_solution(solution);
        let [vbe, vbc, vcs] = device.mna_junction_voltages(solution);
        for (last, before, voltage) in [
            (&mut history.vbe_prev, &mut history.vbe_prev_prev, vbe),
            (&mut history.vbc_prev, &mut history.vbc_prev_prev, vbc),
            (&mut history.vcs_prev, &mut history.vcs_prev_prev, vcs),
        ] {
            before[index] = std::mem::replace(&mut last[index], voltage);
        }
        history.ibe_prev[index] = 0.0;
        history.ibc_prev[index] = 0.0;
        history.ics_prev[index] = 0.0;
    }
}
