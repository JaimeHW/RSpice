//! How [`NetworkLoad`] serves a level-1 JFET: its channel, and the junctions
//! from the gate to the source and to the drain, which conduct and store
//! charge. The resistances of its leads are resistors of the circuit.

use rspice_core_devices::device::mosfet::{CHANNEL_BRANCHES, ChannelLoad, ChannelNodes, JfetCard};

use super::channel_load::{BranchBefore, ChannelCharges, ChannelDevice, Lead};
use super::*;
use crate::device::{Jfet, NonlinearConvergenceCriteria};

impl ChannelDevice for Jfet {
    type Card = JfetCard;
    type History = JfetTransientHistory;

    fn card(&self) -> Option<JfetCard> {
        self.load_card()
    }

    fn nodes(card: &JfetCard) -> ChannelNodes {
        card.nodes()
    }

    fn leads(_: &JfetCard) -> &[Lead] {
        &[]
    }

    #[inline]
    fn load(
        &mut self,
        card: &JfetCard,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> ChannelLoad {
        self.load_channel(card, solution, criteria)
    }

    #[inline]
    fn before(of: &JfetTransientHistory, index: usize) -> [BranchBefore; CHANNEL_BRANCHES] {
        [
            BranchBefore {
                voltage: of.vgs_prev[index],
                charge: BranchChargeHistory {
                    q_prev: of.qgs_prev[index],
                    q_prev_prev: of.qgs_prev_prev[index],
                    cq_prev: of.cqgs_prev[index],
                },
                earliest: of.qgs_prev_prev_prev[index],
            },
            BranchBefore {
                voltage: of.vgd_prev[index],
                charge: BranchChargeHistory {
                    q_prev: of.qgd_prev[index],
                    q_prev_prev: of.qgd_prev_prev[index],
                    cq_prev: of.cqgd_prev[index],
                },
                earliest: of.qgd_prev_prev_prev[index],
            },
            BranchBefore::NONE,
        ]
    }

    fn accept(
        &self,
        of: &ChannelCharges,
        _: &[Value],
        history: &mut JfetTransientHistory,
        index: usize,
    ) {
        let [vgs, vgd, _] = of.voltages;
        let pass = |kept: &mut Vec<Value>, value: Value| std::mem::replace(&mut kept[index], value);
        history.vgs_prev_prev[index] = pass(&mut history.vgs_prev, vgs);
        history.vgd_prev_prev[index] = pass(&mut history.vgd_prev, vgd);
        history.vds_prev_prev[index] = pass(&mut history.vds_prev, vgs - vgd);
        history.qgs_prev_prev_prev[index] = history.qgs_prev_prev[index];
        history.qgs_prev_prev[index] = pass(&mut history.qgs_prev, of.charges[0]);
        history.qgd_prev_prev_prev[index] = history.qgd_prev_prev[index];
        history.qgd_prev_prev[index] = pass(&mut history.qgd_prev, of.charges[1]);
        history.cqgs_prev[index] = of.flows[0];
        history.cqgd_prev[index] = of.flows[1];
        history.accepted_cqgs[index] = of.flows[0];
        history.accepted_cqgd[index] = of.flows[1];
        history.accepted_cqds[index] = 0.0;
        // This transistor has no traps; what the level-2 model would keep of
        // them follows its gate.
        history.jfet2_vgstrap_prev[index] = vgs;
        history.jfet2_vgdtrap_prev[index] = vgd;
        history.jfet2_power_prev[index] = 0.0;
    }
}
