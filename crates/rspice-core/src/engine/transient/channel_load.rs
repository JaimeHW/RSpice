//! What [`NetworkLoad`] knows of a transistor that is a channel and a few
//! branches beside it, which conduct and store charge: where it is connected,
//! what one evaluation at an iterate gives, and what the truncation error
//! takes from that.
//!
//! A [`ChannelDevice`] says how one kind of them is evaluated and which
//! accepted charges it goes on from. The [`Channels`] of a circuit are all of
//! them, one kind after the other.

use rspice_core_devices::device::mosfet::{
    BranchPlace, CHANNEL_BRANCHES, ChannelLoad, ChannelNodes,
};

use super::load_rows::add_branch_terms;
use super::transistor_load::{EvaluationStep, Settled};
use super::truncation::ChargeSamples;
use super::*;
use crate::device::{Jfet, NonlinearConvergenceCriteria, Vdmos};
use crate::solver::StaticMatrix;
use crate::{CircuitData, NodeId};

/// The currents of each transistor: of its channel, from the drain to the
/// source, and of each branch, from its first node to its second.
pub(super) const CURRENTS: usize = 1 + CHANNEL_BRANCHES;
/// How the channel's current rises with the voltage of the gate and of the
/// drain over the source, and how that of each branch rises with its voltage:
/// what it conducts, and then what its charge makes flow.
pub(super) const SLOPES: usize = 2 + 2 * CHANNEL_BRANCHES;

/// Transistors evaluated as one piece of work.
const DEVICES_PER_BATCH: usize = 32;

/// The nodes a conductance joins that no bias changes, and that conductance.
pub(super) type Lead = ([NodeId; 2], Value);

/// The accepted charge of a branch, with the voltage it was stored at.
pub(super) struct BranchBefore {
    pub(super) voltage: Value,
    pub(super) charge: BranchChargeHistory,
    /// The charge of the point before those two.
    pub(super) earliest: Value,
}

impl BranchBefore {
    /// Of a branch that stores nothing.
    pub(super) const NONE: Self = Self {
        voltage: 0.0,
        charge: BranchChargeHistory {
            q_prev: 0.0,
            q_prev_prev: 0.0,
            cq_prev: 0.0,
        },
        earliest: 0.0,
    };
}

/// A kind of transistor the load serves.
pub(super) trait ChannelDevice: Send + Sized {
    /// What its card settles for a whole run.
    type Card: Send + Sync;
    type History: Sync;

    /// None where the load must not serve the transistor.
    fn card(&self) -> Option<Self::Card>;
    fn nodes(card: &Self::Card) -> ChannelNodes;
    fn leads(card: &Self::Card) -> &[Lead];
    /// Move the transistor to `solution` and take what it carries and stores
    /// there.
    fn load(
        &mut self,
        card: &Self::Card,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> ChannelLoad;
    /// The accepted charges of transistor `index`.
    fn before(history: &Self::History, index: usize) -> [BranchBefore; CHANNEL_BRANCHES];
    /// Have `history` take the `charges` of transistor `index`, evaluated at
    /// `solution`, which the step accepted.
    fn accept(
        &self,
        charges: &ChannelCharges,
        solution: &[Value],
        history: &mut Self::History,
        index: usize,
    );
}

/// The charges of a transistor's branches at an iterate, what each carries and
/// the voltage it is stored at.
#[derive(Clone, Copy, Default)]
pub(super) struct ChannelCharges {
    pub(super) voltages: [Value; CHANNEL_BRANCHES],
    pub(super) charges: [Value; CHANNEL_BRANCHES],
    pub(super) flows: [Value; CHANNEL_BRANCHES],
}

/// The transistors of one kind.
pub(super) struct Family<D: ChannelDevice> {
    cards: Vec<D::Card>,
    stores: Vec<[bool; CHANNEL_BRANCHES]>,
    charges: Vec<ChannelCharges>,
}

/// The transistors of one piece of work, the first of which is number `first`
/// of its kind, and the part of the load's arrays it fills.
pub(super) struct FamilyPiece<'a, D: ChannelDevice> {
    first: usize,
    cards: &'a [D::Card],
    stores: &'a [[bool; CHANNEL_BRANCHES]],
    devices: &'a mut [D],
    charges: &'a mut [ChannelCharges],
    slopes: &'a mut [[Value; SLOPES]],
    currents: &'a mut [[Value; CURRENTS]],
    settled: &'a mut Settled,
}

/// Every such transistor of a circuit: each VDMOS and then each JFET.
pub(super) struct Channels {
    nodes: Vec<ChannelNodes>,
    pub(super) vdmoses: Family<Vdmos>,
    pub(super) jfets: Family<Jfet>,
}

impl Channels {
    /// The transistors of `circuit`, or None where one of them is of a card
    /// the load does not serve.
    pub(super) fn of(circuit: &CircuitData) -> Option<Self> {
        let mut nodes = Vec::new();
        Some(Self {
            vdmoses: Family::of(&circuit.vdmoses.devices, &mut nodes)?,
            jfets: Family::of(&circuit.jfets, &mut nodes)?,
            nodes,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// The conductances of the transistors that no bias changes.
    pub(super) fn leads(&self) -> impl Iterator<Item = Lead> {
        self.vdmoses.leads().chain(self.jfets.leads())
    }

    /// How many pieces of work the transistors are.
    pub(super) fn batches(&self) -> usize {
        self.vdmoses.batches() + self.jfets.batches()
    }

    /// The pieces of an evaluation of the transistors, `vdmoses` and `jfets`,
    /// which fill `slopes`, `currents` and `settled`.
    pub(super) fn pieces<'a>(
        &'a mut self,
        (vdmoses, jfets): (&'a mut [Vdmos], &'a mut [Jfet]),
        slopes: &'a mut [Value],
        currents: &'a mut [Value],
        settled: &'a mut [Settled],
    ) -> (
        impl Iterator<Item = FamilyPiece<'a, Vdmos>>,
        impl Iterator<Item = FamilyPiece<'a, Jfet>>,
    ) {
        let count = vdmoses.len();
        let (slopes, slopes_of_jfets) = slopes.as_chunks_mut().0.split_at_mut(count);
        let (currents, currents_of_jfets) = currents.as_chunks_mut().0.split_at_mut(count);
        let (settled, jfets_settled) = settled.split_at_mut(self.vdmoses.batches());
        (
            self.vdmoses.pieces(vdmoses, slopes, currents, settled),
            (self.jfets).pieces(jfets, slopes_of_jfets, currents_of_jfets, jfets_settled),
        )
    }

    /// Have the rows of the nodes sum the transistors' currents, the first of
    /// which is number `first`.
    pub(super) fn add_terms(&self, row_terms: &mut [Vec<u32>], first: usize) {
        for (first, nodes) in (first..).step_by(CURRENTS).zip(&self.nodes) {
            add_branch_terms(row_terms, first, [nodes.channel.into()]);
            for (branch, place) in (first + 1..).zip(&nodes.branches) {
                if place.conducts || place.stores {
                    add_branch_terms(row_terms, branch, [place.nodes.into()]);
                }
            }
        }
    }

    /// Have the values of `matrix` take the transistors' slopes, the first of
    /// which is number `first`: those with their sign turned where `negated`
    /// says. None where the matrix has no place for one.
    pub(super) fn add_entries(
        &self,
        matrix: &StaticMatrix,
        entries: &mut Vec<(u32, u32)>,
        first: usize,
        negated: u32,
    ) -> Option<()> {
        // A current out of one node into another, by the voltage of one node
        // over another.
        let mut add = |leaves: [NodeId; 2], across: [NodeId; 2], slope: usize| {
            if leaves[0] == leaves[1] || across[0] == across[1] {
                return Some(());
            }
            for (row, turned) in leaves.into_iter().zip([0, negated]) {
                for (column, sign) in across.into_iter().zip([turned, turned ^ negated]) {
                    if row > 0 && column > 0 {
                        let offset = matrix.get_index(row - 1, column - 1)?.0 as u32;
                        entries.push((offset, slope as u32 | sign));
                    }
                }
            }
            Some(())
        };
        for (first, nodes) in (first..).step_by(SLOPES).zip(&self.nodes) {
            let channel = nodes.channel;
            add(channel, [nodes.gate, channel[1]], first)?;
            add(channel, channel, first + 1)?;
            for (slope, place) in (first + 2..).step_by(2).zip(&nodes.branches) {
                let BranchPlace {
                    nodes,
                    conducts,
                    stores,
                } = *place;
                if conducts {
                    add(nodes, nodes, slope)?;
                }
                if stores {
                    add(nodes, nodes, slope + 1)?;
                }
            }
        }
        Some(())
    }

    /// The products of the slopes of current number `current` and `solution`,
    /// summed, and the sum of their magnitudes. `slopes` are those of all the
    /// transistors.
    pub(super) fn products(
        &self,
        current: usize,
        slopes: &[Value],
        solution: &[Value],
    ) -> (Value, Value) {
        let (index, current) = (current / CURRENTS, current % CURRENTS);
        let nodes = &self.nodes[index];
        let slopes = &slopes[SLOPES * index..][..SLOPES];
        let at = |node| Engine::node_voltage(solution, node);
        if let Some(branch) = current.checked_sub(1) {
            let slope = slopes[2 + 2 * branch] + slopes[3 + 2 * branch];
            let [from, to] = nodes.branches[branch].nodes.map(|node| slope * at(node));
            return (from - to, from.abs() + to.abs());
        }
        let [drain, source] = nodes.channel.map(at);
        let (gm, gds) = (slopes[0], slopes[1]);
        let (by_gate, by_drain) = (gm * at(nodes.gate), gds * drain);
        let by_source = (gm + gds) * source;
        (
            by_gate + by_drain - by_source,
            by_gate.abs() + by_drain.abs() + by_source.abs(),
        )
    }
}

impl<D: ChannelDevice> Family<D> {
    /// The transistors `devices`, whose nodes join `nodes`.
    fn of(devices: &[D], nodes: &mut Vec<ChannelNodes>) -> Option<Self> {
        let cards: Vec<_> = devices.iter().map(D::card).collect::<Option<_>>()?;
        let own = nodes.len();
        nodes.extend(cards.iter().map(D::nodes));
        Some(Self {
            stores: (nodes[own..].iter())
                .map(|nodes| nodes.branches.map(|branch| branch.stores))
                .collect(),
            charges: vec![ChannelCharges::default(); cards.len()],
            cards,
        })
    }

    fn leads(&self) -> impl Iterator<Item = Lead> {
        self.cards.iter().flat_map(D::leads).copied()
    }

    fn batches(&self) -> usize {
        self.cards.len().div_ceil(DEVICES_PER_BATCH)
    }

    fn pieces<'a>(
        &'a mut self,
        devices: &'a mut [D],
        slopes: &'a mut [[Value; SLOPES]],
        currents: &'a mut [[Value; CURRENTS]],
        settled: &'a mut [Settled],
    ) -> impl Iterator<Item = FamilyPiece<'a, D>> {
        let laws = (self.cards.chunks(DEVICES_PER_BATCH))
            .zip(self.stores.chunks(DEVICES_PER_BATCH))
            .zip(self.charges.chunks_mut(DEVICES_PER_BATCH));
        (devices.chunks_mut(DEVICES_PER_BATCH))
            .zip(laws)
            .zip(slopes.chunks_mut(DEVICES_PER_BATCH))
            .zip(currents.chunks_mut(DEVICES_PER_BATCH))
            .zip(settled)
            .zip((0..).step_by(DEVICES_PER_BATCH))
            .map(
                |(
                    ((((devices, ((cards, stores), charges)), slopes), currents), settled),
                    first,
                )| FamilyPiece {
                    first,
                    cards,
                    stores,
                    devices,
                    charges,
                    slopes,
                    currents,
                    settled,
                },
            )
    }

    /// The step the charges of the last evaluation allow by the test
    /// `truncation`, as the walk of the circuit's own transistors has it.
    pub(super) fn truncation_limit(
        &self,
        history: &D::History,
        truncation: &NgspiceChargeTruncationContext,
    ) -> Option<Value> {
        let mut least = truncation.least();
        // Each transistor has branches that never hold a charge.
        least.note(ChargeSamples {
            q_curr: 0.0,
            q_prev: 0.0,
            q_prev_prev: 0.0,
            q_prev_prev_prev: 0.0,
            cq_curr: 0.0,
            cq_prev: 0.0,
        });
        for (index, (stores, kept)) in self.stores.iter().zip(&self.charges).enumerate() {
            for (branch, before) in D::before(history, index).into_iter().enumerate() {
                if stores[branch] {
                    least.note(ChargeSamples {
                        q_curr: kept.charges[branch],
                        q_prev: before.charge.q_prev,
                        q_prev_prev: before.charge.q_prev_prev,
                        q_prev_prev_prev: before.earliest,
                        cq_curr: kept.flows[branch],
                        cq_prev: before.charge.cq_prev,
                    });
                }
            }
        }
        least.step().map(|limit| limit.min(2.0 * truncation.dt()))
    }

    /// Have `history` take the charges of the transistors `devices`, evaluated
    /// at `solution`, which the step accepted.
    pub(super) fn accept(&self, devices: &[D], solution: &[Value], history: &mut D::History) {
        for (index, (device, charges)) in devices.iter().zip(&self.charges).enumerate() {
            device.accept(charges, solution, history, index);
        }
    }
}

impl<D: ChannelDevice> FamilyPiece<'_, D> {
    /// Move the transistors of the piece to the step's solution and take what
    /// they carry and store there.
    pub(super) fn run(self, step: EvaluationStep<'_>, history: &D::History) {
        *self.settled = Settled::ALL;
        for ((((index, device), card), stores), (kept, (slopes, currents))) in (self.first..)
            .zip(self.devices)
            .zip(self.cards)
            .zip(self.stores)
            .zip(
                self.charges
                    .iter_mut()
                    .zip(self.slopes.iter_mut().zip(self.currents)),
            )
        {
            let load = device.load(card, step.solution, step.criteria);
            self.settled.foretold &= load.foretold;
            self.settled.converged &= load.converged;
            self.settled.unlimited &= load.unlimited;
            (slopes[0], slopes[1], currents[0]) = (load.gm, load.gds, load.current);
            let before = D::before(history, index);
            for (branch, (load, before)) in load.branches.iter().zip(before).enumerate() {
                let (mut of_charge, mut flow) = (0.0, 0.0);
                if stores[branch] {
                    (of_charge, _, kept.charges[branch], flow) =
                        Engine::charge_or_capacitance_companion_terms(
                            step.coeff,
                            step.dt,
                            load.capacitance,
                            (load.voltage, before.voltage),
                            load.charge,
                            before.charge,
                        );
                }
                kept.voltages[branch] = load.voltage;
                kept.flows[branch] = flow;
                slopes[2 + 2 * branch..][..2].copy_from_slice(&[load.conductance, of_charge]);
                currents[1 + branch] =
                    load.current + flow + (load.conductance + of_charge) * load.beyond;
            }
        }
    }
}
