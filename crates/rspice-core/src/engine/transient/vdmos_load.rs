//! How [`NetworkLoad`] serves a VDMOS: its channel between the internal drain
//! and source, the charges of its gate and its body diode, which conducts and
//! stores charge from the external drain to the source.

use rspice_core_devices::device::mosfet::{CHANNEL_BRANCHES, ChannelLoad, ChannelNodes, VdmosCard};

use super::channel_load::{BranchBefore, ChannelCharges, ChannelDevice, Lead};
use super::*;
use crate::device::{NonlinearConvergenceCriteria, Vdmos};

/// The accepted history of one branch of every transistor, by its columns: the
/// voltages of the last two points, the charges of the last three and the
/// current of the last.
macro_rules! columns {
    ($history:expr, $v:ident $v2:ident $q:ident $q2:ident $q3:ident $cq:ident) => {
        (
            [&mut $history.$v, &mut $history.$v2],
            [&mut $history.$q, &mut $history.$q2, &mut $history.$q3],
            &mut $history.$cq,
        )
    };
}

impl ChannelDevice for Vdmos {
    type Card = VdmosCard;
    type History = VdmosTransientHistory;

    fn card(&self) -> Option<VdmosCard> {
        self.load_card()
    }

    fn nodes(card: &VdmosCard) -> ChannelNodes {
        card.nodes()
    }

    fn leads(card: &VdmosCard) -> &[Lead] {
        card.leads()
    }

    #[inline]
    fn load(
        &mut self,
        card: &VdmosCard,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> ChannelLoad {
        self.load_channel(card, solution, criteria)
    }

    #[inline]
    fn before(history: &VdmosTransientHistory, index: usize) -> [BranchBefore; CHANNEL_BRANCHES] {
        let branch = |voltage: &[Value], charges: [&[Value]; 3], current: &[Value]| BranchBefore {
            voltage: voltage[index],
            charge: BranchChargeHistory {
                q_prev: charges[0][index],
                q_prev_prev: charges[1][index],
                cq_prev: current[index],
            },
            earliest: charges[2][index],
        };
        let of = history;
        [
            branch(
                &of.vgs_prev,
                [&of.qgs_prev, &of.qgs_prev_prev, &of.qgs_prev_prev_prev],
                &of.cqgs_prev,
            ),
            branch(
                &of.vgd_prev,
                [&of.qgd_prev, &of.qgd_prev_prev, &of.qgd_prev_prev_prev],
                &of.cqgd_prev,
            ),
            branch(
                &of.vd1_prev,
                [&of.qd1_prev, &of.qd1_prev_prev, &of.qd1_prev_prev_prev],
                &of.cqd1_prev,
            ),
        ]
    }

    fn accept(
        &self,
        charges: &ChannelCharges,
        solution: &[Value],
        history: &mut VdmosTransientHistory,
        index: usize,
    ) {
        let kept = [
            columns!(history, vgs_prev vgs_prev_prev qgs_prev qgs_prev_prev qgs_prev_prev_prev cqgs_prev),
            columns!(history, vgd_prev vgd_prev_prev qgd_prev qgd_prev_prev qgd_prev_prev_prev cqgd_prev),
            columns!(history, vd1_prev vd1_prev_prev qd1_prev qd1_prev_prev qd1_prev_prev_prev cqd1_prev),
        ];
        for (branch, ([last_voltage, voltage_before], [last, before, earliest], current)) in
            kept.into_iter().enumerate()
        {
            voltage_before[index] =
                std::mem::replace(&mut last_voltage[index], charges.voltages[branch]);
            earliest[index] = before[index];
            before[index] = std::mem::replace(&mut last[index], charges.charges[branch]);
            current[index] = charges.flows[branch];
        }
        // The other branches hold no charge, but their voltages are kept.
        let (_, _, vgb, vds) = self.transient_charge_branch_voltages_at(solution);
        let (vbs, vbd) = self.body_charge_branch_voltages_at(solution);
        for (last, before, voltage) in [
            (&mut history.vgb_prev, &mut history.vgb_prev_prev, vgb),
            (&mut history.vds_prev, &mut history.vds_prev_prev, vds),
            (&mut history.vbs_prev, &mut history.vbs_prev_prev, vbs),
            (&mut history.vbd_prev, &mut history.vbd_prev_prev, vbd),
        ] {
            before[index] = std::mem::replace(&mut last[index], voltage);
        }
    }
}
