//! Reactive companion stamping helpers for transient analysis.

use super::*;

/// What the point a step lands on holds, for the order that step is solved
/// at ([`Engine::breakpoint_landing_forces_order_one`]).
///
/// Every kind but [`Self::Smooth`] names a producer whose landing point can
/// already hold its change, so the landing interval would contain a jump. The
/// trapezoidal rule carries a jump inside its interval forward as an
/// undamped alternating error; backward Euler damps it in one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BreakpointLanding {
    /// Every drive holds, at the landing point, the value it had up to it.
    /// A default-dialect landing solves its independent sources at their
    /// left limit; a built-in D/A converter holds its level from before an
    /// edge on the edge's own point, and a mixed module's analog read of a
    /// discrete value outside an event body reads the value from before the
    /// activation there; ramps, PWL corners and converter transitions only
    /// turn there. Whatever changes at the breakpoint changes in the step
    /// that leaves it, so the landing interval is smooth.
    Smooth,
    /// A Verilog-A analog event owns the landing point: a `timer`, a
    /// `cross`/`above` root, a scheduled `transition`/`zi_*` corner, or the
    /// stop time of a deck where a `@(final_step)` body writes a value a
    /// contribution reads (`CircuitData::veriloga_final_step_feeds_equations`).
    /// The language places the event at its own timepoint, so its body runs
    /// in the landing solve and the point already holds the event's outcome.
    /// The device does not say whether a `timer` or `cross` body steps a
    /// contribution, so every such landing is solved at order one; a
    /// `@(final_step)` body that only runs tasks keeps the order.
    AnalogModelEvent,
    /// A behavioral expression's own clock owns the landing point: a B-source
    /// or capacitor expression of `time`, or a switch's control expression.
    /// The expression is evaluated at the solve's own clock, where `pwl()` at
    /// a last knot that repeats its time, a `pulse()` edge with no transition
    /// time and a control compared with `>=` already read their value after
    /// the breakpoint. The clock does not say which of its times step and
    /// which only turn a corner, so every one of them is solved at order one.
    ExpressionClock,
    /// A discrete activation lands while a mixed module's analog equations
    /// read a discrete value as it stands after that activation (a value an
    /// analog event body reads, or an edge an analog event waits on, that
    /// reaches a contribution), so they can already hold the new value at
    /// the landing point.
    DiscreteRead,
}

/// Where a step lands, for [`Engine::classify_breakpoint_landing`].
#[derive(Clone, Copy, Debug)]
pub(super) struct LandingClock {
    pub(super) step_time: Value,
    pub(super) stop_time: Value,
    /// `Some` when the step lands on the exact target of the Verilog-A and
    /// discrete event lanes, holding whether an analog event owns that target
    /// rather than a discrete activation.
    pub(super) model_event: Option<bool>,
}

/// Pre-resolved matrix slots for one two-terminal companion branch.
///
/// `stamp_two_terminal_companion` pays four position-map hash lookups per
/// branch per Newton iteration; on device-heavy decks those lookups dominate
/// the assembly. The slots are resolved once per transient run (the matrix
/// pattern is frozen) and stamped through direct CSC indices afterwards.
#[derive(Clone, Copy, Default)]
pub(super) struct TwoTerminalStampSlots {
    pub(super) pos: usize,
    pub(super) neg: usize,
    pub(super) pp: Option<crate::solver::CscIndex>,
    pub(super) pn: Option<crate::solver::CscIndex>,
    pub(super) np: Option<crate::solver::CscIndex>,
    pub(super) nn: Option<crate::solver::CscIndex>,
}

impl TwoTerminalStampSlots {
    pub(super) fn link(
        matrix: &crate::solver::StaticMatrix,
        node_pos: usize,
        node_neg: usize,
    ) -> Self {
        let mut slots = Self {
            pos: node_pos,
            neg: node_neg,
            ..Self::default()
        };
        if node_pos > 0 {
            slots.pp = matrix.get_index(node_pos - 1, node_pos - 1);
            if node_neg > 0 {
                slots.pn = matrix.get_index(node_pos - 1, node_neg - 1);
            }
        }
        if node_neg > 0 {
            if node_pos > 0 {
                slots.np = matrix.get_index(node_neg - 1, node_pos - 1);
            }
            slots.nn = matrix.get_index(node_neg - 1, node_neg - 1);
        }
        slots
    }
}

/// Pattern-local twin of [`TwoTerminalStampSlots`] for batched sparse writes.
///
/// One enclosing transient context owns and validates the frozen pattern
/// token. Keeping only numeric offsets here halves the per-branch topology
/// footprint while direct and small-device paths retain fully checked
/// [`CscIndex`] values.
#[derive(Clone, Copy)]
pub(super) struct CompactTwoTerminalStampSlots {
    pub(super) pos: usize,
    pub(super) neg: usize,
    pp: usize,
    pn: usize,
    np: usize,
    nn: usize,
}

impl CompactTwoTerminalStampSlots {
    const ABSENT: usize = usize::MAX;

    #[inline]
    fn linked_offset(index: Option<crate::solver::CscIndex>) -> usize {
        index.map_or(Self::ABSENT, crate::solver::CscIndex::offset)
    }

    #[inline]
    fn offset(slot: usize) -> Option<usize> {
        (slot != Self::ABSENT).then_some(slot)
    }

    pub(super) fn link(
        matrix: &crate::solver::StaticMatrix,
        node_pos: usize,
        node_neg: usize,
    ) -> Self {
        let mut slots = Self {
            pos: node_pos,
            neg: node_neg,
            pp: Self::ABSENT,
            pn: Self::ABSENT,
            np: Self::ABSENT,
            nn: Self::ABSENT,
        };
        if node_pos > 0 {
            slots.pp = Self::linked_offset(matrix.get_index(node_pos - 1, node_pos - 1));
            if node_neg > 0 {
                slots.pn = Self::linked_offset(matrix.get_index(node_pos - 1, node_neg - 1));
            }
        }
        if node_neg > 0 {
            if node_pos > 0 {
                slots.np = Self::linked_offset(matrix.get_index(node_neg - 1, node_pos - 1));
            }
            slots.nn = Self::linked_offset(matrix.get_index(node_neg - 1, node_neg - 1));
        }
        slots
    }
}

impl Engine {
    /// Batched-stamp twin of [`Engine::stamp_two_terminal_companion_direct`].
    ///
    /// `values` has already been matched to the frozen pattern that produced
    /// `slots`, so the enclosing batch pays that identity check only once.
    #[inline]
    pub(super) fn stamp_two_terminal_companion_values(
        values: &mut [Value],
        rhs: &mut [Value],
        slots: &TwoTerminalStampSlots,
        geq: Value,
        i_eq: Value,
    ) {
        if slots.pos == slots.neg {
            return;
        }
        if let Some(idx) = slots.pp {
            values[idx.offset()] += geq;
        }
        if let Some(idx) = slots.pn {
            values[idx.offset()] += -geq;
        }
        if let Some(idx) = slots.np {
            values[idx.offset()] += -geq;
        }
        if let Some(idx) = slots.nn {
            values[idx.offset()] += geq;
        }
        if slots.pos > 0 {
            rhs[slots.pos - 1] += i_eq;
        }
        if slots.neg > 0 {
            rhs[slots.neg - 1] -= i_eq;
        }
    }

    /// Pattern-local batched stamp using compact numeric offsets. The caller
    /// must first validate the enclosing cache's frozen pattern token against
    /// the matrix that owns `values`.
    #[inline]
    pub(super) fn stamp_compact_two_terminal_companion_values(
        values: &mut [Value],
        rhs: &mut [Value],
        slots: &CompactTwoTerminalStampSlots,
        geq: Value,
        i_eq: Value,
    ) {
        if slots.pos == slots.neg {
            return;
        }
        if let Some(offset) = CompactTwoTerminalStampSlots::offset(slots.pp) {
            values[offset] += geq;
        }
        if let Some(offset) = CompactTwoTerminalStampSlots::offset(slots.pn) {
            values[offset] += -geq;
        }
        if let Some(offset) = CompactTwoTerminalStampSlots::offset(slots.np) {
            values[offset] += -geq;
        }
        if let Some(offset) = CompactTwoTerminalStampSlots::offset(slots.nn) {
            values[offset] += geq;
        }
        if slots.pos > 0 {
            rhs[slots.pos - 1] += i_eq;
        }
        if slots.neg > 0 {
            rhs[slots.neg - 1] -= i_eq;
        }
    }

    /// Index-resolved twin of [`Engine::stamp_two_terminal_companion`].
    #[inline]
    pub(super) fn stamp_two_terminal_companion_direct(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        slots: &TwoTerminalStampSlots,
        geq: Value,
        i_eq: Value,
    ) {
        if slots.pos == slots.neg {
            return;
        }
        if let Some(idx) = slots.pp {
            matrix.stamp_direct(idx, geq);
        }
        if let Some(idx) = slots.pn {
            matrix.stamp_direct(idx, -geq);
        }
        if let Some(idx) = slots.np {
            matrix.stamp_direct(idx, -geq);
        }
        if let Some(idx) = slots.nn {
            matrix.stamp_direct(idx, geq);
        }
        if slots.pos > 0 {
            rhs[slots.pos - 1] += i_eq;
        }
        if slots.neg > 0 {
            rhs[slots.neg - 1] -= i_eq;
        }
    }
    #[inline]
    pub(super) fn stamp_tline_port(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        node_pos: usize,
        node_neg: usize,
        g: Value,
        i_eq: Value,
    ) {
        if node_pos == node_neg {
            return;
        }
        if node_pos > 0 {
            matrix.add(node_pos - 1, node_pos - 1, g);
            if node_neg > 0 {
                matrix.add(node_pos - 1, node_neg - 1, -g);
            }
            rhs[node_pos - 1] += i_eq;
        }
        if node_neg > 0 {
            if node_pos > 0 {
                matrix.add(node_neg - 1, node_pos - 1, -g);
            }
            matrix.add(node_neg - 1, node_neg - 1, g);
            rhs[node_neg - 1] -= i_eq;
        }
    }

    #[inline]
    pub(super) fn stamp_tline_cross_conductance(
        matrix: &mut crate::solver::StaticMatrix,
        node_row_pos: usize,
        node_row_neg: usize,
        node_col_pos: usize,
        node_col_neg: usize,
        g_cross: Value,
    ) {
        if g_cross == 0.0 || node_row_pos == node_row_neg || node_col_pos == node_col_neg {
            return;
        }

        if node_row_pos > 0 {
            if node_col_pos > 0 {
                matrix.add(node_row_pos - 1, node_col_pos - 1, g_cross);
            }
            if node_col_neg > 0 {
                matrix.add(node_row_pos - 1, node_col_neg - 1, -g_cross);
            }
        }
        if node_row_neg > 0 {
            if node_col_pos > 0 {
                matrix.add(node_row_neg - 1, node_col_pos - 1, -g_cross);
            }
            if node_col_neg > 0 {
                matrix.add(node_row_neg - 1, node_col_neg - 1, g_cross);
            }
        }
    }

    #[inline]
    pub(super) fn stamp_tline_two_port(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        tl: &crate::device::TransmissionLine,
        response: crate::device::TlineTransientResponse,
    ) {
        Self::stamp_tline_port(
            matrix,
            rhs,
            tl.node1_pos,
            tl.node1_neg,
            response.self_conductance(),
            response.i_eq_port1(),
        );
        Self::stamp_tline_port(
            matrix,
            rhs,
            tl.node2_pos,
            tl.node2_neg,
            response.self_conductance(),
            response.i_eq_port2(),
        );
        Self::stamp_tline_cross_conductance(
            matrix,
            tl.node1_pos,
            tl.node1_neg,
            tl.node2_pos,
            tl.node2_neg,
            response.mutual_conductance(),
        );
        Self::stamp_tline_cross_conductance(
            matrix,
            tl.node2_pos,
            tl.node2_neg,
            tl.node1_pos,
            tl.node1_neg,
            response.mutual_conductance(),
        );
    }

    #[inline]
    pub(super) fn stamp_txl_branch_runtime(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        tl: &crate::device::TransmissionLine,
        stamp: crate::device::TxlTransientStamp,
    ) {
        let Some((br1, br2)) = tl.txl_branch_matrix_indices() else {
            return;
        };

        Self::stamp_txl_branch_kcl(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_txl_branch_kcl(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);

        matrix.add(br1 - 1, br1 - 1, -1.0);
        matrix.add(br2 - 1, br2 - 1, -1.0);

        Self::stamp_txl_voltage_row(matrix, br1, tl.node1_pos, tl.node1_neg, stamp.local_coeff);
        Self::stamp_txl_voltage_row(matrix, br2, tl.node2_pos, tl.node2_neg, stamp.local_coeff);

        if stamp.delayed_voltage_coeff != 0.0 {
            Self::stamp_txl_voltage_row(
                matrix,
                br1,
                tl.node2_pos,
                tl.node2_neg,
                -stamp.delayed_voltage_coeff,
            );
            Self::stamp_txl_voltage_row(
                matrix,
                br2,
                tl.node1_pos,
                tl.node1_neg,
                -stamp.delayed_voltage_coeff,
            );
        }
        if stamp.delayed_current_coeff != 0.0 {
            matrix.add(br1 - 1, br2 - 1, -stamp.delayed_current_coeff);
            matrix.add(br2 - 1, br1 - 1, -stamp.delayed_current_coeff);
        }

        rhs[br1 - 1] = stamp.rhs1;
        rhs[br2 - 1] = stamp.rhs2;
    }

    #[inline]
    pub(super) fn stamp_ltra_branch_runtime(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        tl: &crate::device::TransmissionLine,
        response: crate::device::TlineTransientResponse,
    ) {
        let Some((br1, br2)) = tl.ltra_branch_matrix_indices() else {
            return;
        };

        Self::stamp_txl_branch_kcl(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_txl_branch_kcl(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);

        matrix.add(br1 - 1, br1 - 1, -1.0);
        matrix.add(br2 - 1, br2 - 1, -1.0);

        Self::stamp_txl_voltage_row(
            matrix,
            br1,
            tl.node1_pos,
            tl.node1_neg,
            response.self_conductance(),
        );
        Self::stamp_txl_voltage_row(
            matrix,
            br2,
            tl.node2_pos,
            tl.node2_neg,
            response.self_conductance(),
        );

        if response.mutual_conductance() != 0.0 {
            Self::stamp_txl_voltage_row(
                matrix,
                br1,
                tl.node2_pos,
                tl.node2_neg,
                response.mutual_conductance(),
            );
            Self::stamp_txl_voltage_row(
                matrix,
                br2,
                tl.node1_pos,
                tl.node1_neg,
                response.mutual_conductance(),
            );
        }
        if response.mutual_current_coefficient() != 0.0 {
            matrix.add(br1 - 1, br2 - 1, response.mutual_current_coefficient());
            matrix.add(br2 - 1, br1 - 1, response.mutual_current_coefficient());
        }

        rhs[br1 - 1] = response.i_eq_port1();
        rhs[br2 - 1] = response.i_eq_port2();
    }

    #[inline]
    pub(super) fn stamp_zero_length_branch_runtime(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        tl: &crate::device::TransmissionLine,
    ) {
        let Some((br1, br2)) = tl.zero_length_branch_matrix_indices() else {
            return;
        };

        // Preserve the exact ideal-through MNA equations for every transient
        // candidate: I1 + I2 = 0 and V1 - V2 = 0.  No delayed history or
        // companion conductance is introduced for LEN=0 RC/RG cards.
        Self::stamp_txl_branch_kcl(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_txl_branch_kcl(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        matrix.add(br1 - 1, br1 - 1, 1.0);
        matrix.add(br1 - 1, br2 - 1, 1.0);
        Self::stamp_txl_voltage_row(matrix, br2, tl.node1_pos, tl.node1_neg, 1.0);
        Self::stamp_txl_voltage_row(matrix, br2, tl.node2_pos, tl.node2_neg, -1.0);
        rhs[br1 - 1] = 0.0;
        rhs[br2 - 1] = 0.0;
    }

    /// Stamp the exact memoryless RG two-port for one transient candidate.
    ///
    /// The RG line carries no propagation history: ngspice loads the same
    /// constant matrix on every call, DC and transient alike, and never writes
    /// its RHS. Reproducing that here keeps the transient answer identical to
    /// the operating point for a static excitation.
    #[inline]
    pub(super) fn stamp_rg_branch_runtime(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        tl: &crate::device::TransmissionLine,
    ) {
        let (Some((br1, br2)), Some(two_port)) =
            (tl.rg_branch_matrix_indices(), tl.ltra_rg_two_port())
        else {
            return;
        };

        Self::stamp_txl_branch_kcl(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_txl_branch_kcl(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        Self::stamp_txl_voltage_row(matrix, br1, tl.node1_pos, tl.node1_neg, 1.0);
        Self::stamp_txl_voltage_row(
            matrix,
            br1,
            tl.node2_pos,
            tl.node2_neg,
            -two_port.cosh_theta(),
        );
        matrix.add(br1 - 1, br2 - 1, two_port.transfer_impedance());
        Self::stamp_txl_voltage_row(
            matrix,
            br2,
            tl.node2_pos,
            tl.node2_neg,
            -two_port.transfer_admittance(),
        );
        matrix.add(br2 - 1, br1 - 1, 1.0);
        matrix.add(br2 - 1, br2 - 1, two_port.cosh_theta());
        rhs[br1 - 1] = 0.0;
        rhs[br2 - 1] = 0.0;
    }

    #[inline]
    pub(crate) fn stamp_tline_branch_topology(
        triplets: &mut Vec<(usize, usize, Value)>,
        tl: &crate::device::TransmissionLine,
        br1: usize,
        br2: usize,
    ) {
        for &(node, br) in &[
            (tl.node1_pos, br1),
            (tl.node1_neg, br1),
            (tl.node2_pos, br2),
            (tl.node2_neg, br2),
        ] {
            if node > 0 {
                triplets.push((node - 1, br - 1, 0.0));
            }
        }
        for &(br, node) in &[
            (br1, tl.node1_pos),
            (br1, tl.node1_neg),
            (br1, tl.node2_pos),
            (br1, tl.node2_neg),
            (br2, tl.node1_pos),
            (br2, tl.node1_neg),
            (br2, tl.node2_pos),
            (br2, tl.node2_neg),
        ] {
            if node > 0 {
                triplets.push((br - 1, node - 1, 0.0));
            }
        }
        triplets.push((br1 - 1, br1 - 1, 0.0));
        triplets.push((br1 - 1, br2 - 1, 0.0));
        triplets.push((br2 - 1, br1 - 1, 0.0));
        triplets.push((br2 - 1, br2 - 1, 0.0));
    }

    #[inline]
    fn stamp_txl_branch_kcl(
        matrix: &mut crate::solver::StaticMatrix,
        node_pos: usize,
        node_neg: usize,
        branch: usize,
        coeff: Value,
    ) {
        if node_pos > 0 {
            matrix.add(node_pos - 1, branch - 1, coeff);
        }
        if node_neg > 0 {
            matrix.add(node_neg - 1, branch - 1, -coeff);
        }
    }

    #[inline]
    fn stamp_txl_voltage_row(
        matrix: &mut crate::solver::StaticMatrix,
        row: usize,
        node_pos: usize,
        node_neg: usize,
        coeff: Value,
    ) {
        if node_pos > 0 {
            matrix.add(row - 1, node_pos - 1, coeff);
        }
        if node_neg > 0 {
            matrix.add(row - 1, node_neg - 1, -coeff);
        }
    }

    #[inline]
    pub(super) fn stamp_shared_reference_port(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        nodes: &[usize],
        reference: usize,
        admittance: &[Vec<Value>],
        eq_currents: &[Value],
    ) {
        let row_sums: Vec<Value> = admittance
            .iter()
            .map(|row| row.iter().copied().sum())
            .collect();

        for (row_idx, &node_row) in nodes.iter().enumerate() {
            if node_row == 0 {
                continue;
            }
            for (col_idx, &node_col) in nodes.iter().enumerate() {
                if node_col > 0 {
                    matrix.add(node_row - 1, node_col - 1, admittance[row_idx][col_idx]);
                }
            }
            if reference > 0 {
                matrix.add(node_row - 1, reference - 1, -row_sums[row_idx]);
            }
            rhs[node_row - 1] += eq_currents.get(row_idx).copied().unwrap_or(0.0);
        }

        if reference > 0 {
            let mut ref_injection = 0.0;
            for (col_idx, &node_col) in nodes.iter().enumerate() {
                if node_col > 0 {
                    matrix.add(reference - 1, node_col - 1, -row_sums[col_idx]);
                }
                ref_injection -= eq_currents.get(col_idx).copied().unwrap_or(0.0);
            }
            let ref_sum: Value = row_sums.iter().copied().sum();
            matrix.add(reference - 1, reference - 1, ref_sum);
            rhs[reference - 1] += ref_injection;
        }
    }

    #[inline]
    pub(super) fn stamp_two_terminal_companion(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        node_pos: usize,
        node_neg: usize,
        geq: Value,
        i_eq: Value,
    ) {
        if node_pos == node_neg {
            return;
        }
        if node_pos > 0 {
            matrix.add(node_pos - 1, node_pos - 1, geq);
            if node_neg > 0 {
                matrix.add(node_pos - 1, node_neg - 1, -geq);
            }
            rhs[node_pos - 1] += i_eq;
        }
        if node_neg > 0 {
            if node_pos > 0 {
                matrix.add(node_neg - 1, node_pos - 1, -geq);
            }
            matrix.add(node_neg - 1, node_neg - 1, geq);
            rhs[node_neg - 1] -= i_eq;
        }
    }

    #[inline]
    pub(super) fn stamp_external_reduced_system(
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        nodes: &[usize; BJT_EXTERNAL_STATE_DIM],
        y: &[[Value; BJT_EXTERNAL_STATE_DIM]; BJT_EXTERNAL_STATE_DIM],
        i_eq: &[Value; BJT_EXTERNAL_STATE_DIM],
    ) {
        for row in 0..BJT_EXTERNAL_STATE_DIM {
            let node_row = nodes[row];
            if node_row == 0 {
                continue;
            }
            for col in 0..BJT_EXTERNAL_STATE_DIM {
                let node_col = nodes[col];
                if node_col > 0 {
                    matrix.add(node_row - 1, node_col - 1, y[row][col]);
                }
            }
            rhs[node_row - 1] += i_eq[row];
        }
    }

    #[inline]
    pub(super) fn jfet_branch_voltages(
        jfet: &crate::device::Jfet,
        voltages: &[Value],
    ) -> (Value, Value) {
        if matches!(
            jfet.params.channel_model,
            crate::device::JfetChannelModel::Hfet1 | crate::device::JfetChannelModel::XyceSydney
        ) && let Some((vgs, vgd, _vds)) = jfet.internal_branch_state_voltages()
        {
            return (vgs, vgd);
        }
        let vg = Self::node_voltage(voltages, jfet.gate);
        let vd = Self::node_voltage(voltages, jfet.drain);
        let vs = Self::node_voltage(voltages, jfet.source);
        (vg - vs, vg - vd)
    }

    #[inline]
    pub(super) fn jfet_charge_branch_voltages(
        jfet: &crate::device::Jfet,
        voltages: &[Value],
    ) -> (Value, Value) {
        // ngspice HFET1 keeps two voltage tracks: limited vgs/vgd for nonlinear
        // channel/capacitance evaluation, and raw vgspp/vgdpp for charge history.
        // The transient qgs/qgd update must follow the raw branch voltage so a
        // source edge injects the same charge current even when DEVfetlim limits
        // the nonlinear control voltage during Newton iterations.
        if matches!(
            jfet.params.channel_model,
            crate::device::JfetChannelModel::Hfet1
        ) && jfet.params.hfet_level >= 5
        {
            let vg = Self::node_voltage(voltages, jfet.gate);
            let vd = Self::node_voltage(voltages, jfet.drain);
            let vs = Self::node_voltage(voltages, jfet.source);
            return (vg - vs, vg - vd);
        }

        // MESA/HFET2-style devices keep using the limited internal branch state,
        // matching the existing level-2..4 path and its convergence behavior.
        if matches!(
            jfet.params.channel_model,
            crate::device::JfetChannelModel::Hfet1 | crate::device::JfetChannelModel::XyceSydney
        ) && let Some((vgs, vgd, _vds)) = jfet.internal_branch_state_voltages()
        {
            return (vgs, vgd);
        }

        let vg = Self::node_voltage(voltages, jfet.gate);
        let vd = Self::node_voltage(voltages, jfet.drain);
        let vs = Self::node_voltage(voltages, jfet.source);
        (vg - vs, vg - vd)
    }

    #[inline]
    pub(super) fn effective_trapezoidal_order(method: IntegrationMethod, trap_order: u8) -> u8 {
        match method {
            IntegrationMethod::BackwardEuler => 1,
            IntegrationMethod::Gear2 => trap_order.clamp(1, 2),
            IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear => trap_order.clamp(1, 2),
        }
    }

    /// Whether the step that lands on a breakpoint is solved at order one.
    ///
    /// The step that *leaves* a breakpoint restarts at order one in every
    /// dialect (`next_trapezoidal_order_after_accepted_step`): a drive that
    /// changes at the breakpoint changes inside that interval. The landing
    /// interval keeps the order in force unless the landing point itself
    /// can already hold a change: in the default dialect, every
    /// [`BreakpointLanding`] but `Smooth`. Ngspice and Xyce keep the order on
    /// every landing.
    #[inline]
    pub(super) fn breakpoint_landing_forces_order_one(
        dialect: SpiceDialect,
        landing: BreakpointLanding,
    ) -> bool {
        dialect == SpiceDialect::BestAvailable && landing != BreakpointLanding::Smooth
    }

    /// What the breakpoint a step lands on holds ([`BreakpointLanding`]).
    pub(super) fn classify_breakpoint_landing(
        circuit: &crate::circuit::CircuitData,
        breakpoints: &BreakpointManager,
        clock: LandingClock,
    ) -> BreakpointLanding {
        match clock.model_event {
            Some(true) => return BreakpointLanding::AnalogModelEvent,
            Some(false) if Self::mixed_analog_reads_discrete_after_activity(circuit) => {
                return BreakpointLanding::DiscreteRead;
            }
            _ => {}
        }
        if clock.step_time == clock.stop_time && circuit.veriloga_final_step_feeds_equations() {
            // `@(final_step)` runs in the solve that lands on the stop time.
            return BreakpointLanding::AnalogModelEvent;
        }
        if breakpoints.is_expression_clock(clock.step_time) {
            return BreakpointLanding::ExpressionClock;
        }
        BreakpointLanding::Smooth
    }

    fn mixed_analog_reads_discrete_after_activity(circuit: &crate::circuit::CircuitData) -> bool {
        #[cfg(feature = "veriloga")]
        {
            circuit.mixed_analog_reads_discrete_after_activity()
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = circuit;
            false
        }
    }

    #[inline]
    pub(super) fn step_trapezoidal_order(
        method: IntegrationMethod,
        trap_order: u8,
        force_order_one: bool,
    ) -> u8 {
        if force_order_one
            && matches!(
                method,
                IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
            )
        {
            1
        } else {
            Self::effective_trapezoidal_order(method, trap_order)
        }
    }

    #[inline]
    pub(super) fn effective_companion_method(
        method: IntegrationMethod,
        trap_order: u8,
    ) -> IntegrationMethod {
        match method {
            IntegrationMethod::Trapezoidal
            | IntegrationMethod::TrapGear
            | IntegrationMethod::Gear2
                if trap_order <= 1 =>
            {
                IntegrationMethod::BackwardEuler
            }
            _ => method,
        }
    }

    #[inline]
    pub(super) fn jfet_companion_geq(
        coeff: &CompanionCoefficients,
        capacitance: Value,
        dt: Value,
    ) -> Value {
        if !capacitance.is_finite() || capacitance <= 0.0 || !dt.is_finite() || dt <= 0.0 {
            return 0.0;
        }
        coeff.capacitor_geq(capacitance, dt)
    }

    #[inline]
    pub(super) fn jfet_companion_ccap(
        coeff: &CompanionCoefficients,
        dt: Value,
        q_curr: Value,
        history: BranchChargeHistory,
    ) -> Value {
        if !dt.is_finite() || dt <= 0.0 {
            return 0.0;
        }
        crate::numerics::integration::integrated_charge_current(coeff, dt, q_curr, history)
    }

    #[inline]
    pub(super) fn jfet_companion_terms(
        coeff: &CompanionCoefficients,
        dt: Value,
        capacitance: Value,
        v_curr: Value,
        v_prev: Value,
        history: BranchChargeHistory,
    ) -> (Value, Value, Value, Value) {
        let BranchChargeHistory {
            q_prev,
            q_prev_prev,
            cq_prev,
        } = history;
        let geq = Self::jfet_companion_geq(coeff, capacitance, dt);
        if geq == 0.0 {
            return (0.0, 0.0, q_prev, 0.0);
        }
        // Match ngspice nonlinear charge-branch transient update:
        // q(n+1) = q(n) + C(n+1) * (v(n+1) - v(n))
        let q_curr = q_prev + capacitance * (v_curr - v_prev);
        let cq_curr = Self::jfet_companion_ccap(
            coeff,
            dt,
            q_curr,
            BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev,
            },
        );
        // Linearize at the current trial voltage:
        //   i(v) ≈ cq_curr + geq * (v - v_curr) = geq * v - ieq.
        // Charge is not generally C * v for voltage-dependent capacitances.
        let ieq = geq * v_curr - cq_curr;
        (geq, ieq, q_curr, cq_curr)
    }

    /// A charge branch's companion from its exact `charge` at `v_curr` when
    /// the device has one, else from `capacitance` times the voltage step as
    /// [`Self::jfet_companion_terms`] forms it.
    #[inline]
    pub(super) fn charge_or_capacitance_companion_terms(
        coeff: &CompanionCoefficients,
        dt: Value,
        capacitance: Value,
        (v_curr, v_prev): (Value, Value),
        charge: Option<Value>,
        history: BranchChargeHistory,
    ) -> (Value, Value, Value, Value) {
        match charge {
            Some(charge) => {
                nonlinear_charge_companion_terms(coeff, dt, capacitance, v_curr, charge, history)
            }
            None => Self::jfet_companion_terms(coeff, dt, capacitance, v_curr, v_prev, history),
        }
    }

    #[inline]
    pub(super) fn predict_transient_history_value(
        previous: Value,
        previous_previous: Option<Value>,
        dt: Value,
        previous_dt: Value,
    ) -> Value {
        let Some(previous_previous) = previous_previous else {
            return previous;
        };
        if !(dt.is_finite() && dt > 0.0 && previous_dt.is_finite() && previous_dt > 0.0) {
            return previous;
        }

        let xfact = dt / previous_dt;
        let predicted = (1.0 + xfact) * previous - xfact * previous_previous;
        if predicted.is_finite() {
            predicted
        } else {
            previous
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semiconductor_charge_current_preserves_constant_charge_at_small_steps() {
        for coeff in [
            CompanionCoefficients::backward_euler(),
            CompanionCoefficients::trapezoidal(),
            CompanionCoefficients::trapezoidal_with_xmu(0.3).unwrap(),
            CompanionCoefficients::gear2(),
            CompanionCoefficients::gear2_variable_step(1.0, 3.0),
        ] {
            for charge in [1e-14, -5.670294681520944e-14, 1.234567e-9, 1.0, 1e150] {
                let history = BranchChargeHistory {
                    q_prev: charge,
                    q_prev_prev: charge,
                    cq_prev: 0.0,
                };
                for dt in [1.6800056010990515e-19, 1e-6, 3.0, 1e150] {
                    // A constant physical charge has exactly zero derivative,
                    // regardless of its additive origin or the chosen step.
                    assert_eq!(
                        Engine::jfet_companion_ccap(&coeff, dt, charge, history),
                        0.0,
                        "charge={charge:e}, dt={dt:e}, coefficients={coeff:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn tied_companion_ports_preserve_existing_matrix_and_rhs() {
        for node in [0, 1, 2] {
            for mode in 0..5 {
                let mut matrix = crate::solver::StaticMatrix::from_triplets(
                    2,
                    2,
                    &[(0, 0, 1.0), (0, 1, 0.25), (1, 0, -0.5), (1, 1, 2.0)],
                )
                .unwrap();
                let original = matrix.values_mut().to_vec();
                let mut rhs = [3.0, -4.0];
                let slots = TwoTerminalStampSlots::link(&matrix, node, node);
                let compact = CompactTwoTerminalStampSlots::link(&matrix, node, node);
                match mode {
                    0 => Engine::stamp_two_terminal_companion(
                        &mut matrix,
                        &mut rhs,
                        node,
                        node,
                        1e100,
                        1e100,
                    ),
                    1 => Engine::stamp_two_terminal_companion_direct(
                        &mut matrix,
                        &mut rhs,
                        &slots,
                        1e100,
                        1e100,
                    ),
                    2 => Engine::stamp_two_terminal_companion_values(
                        matrix.values_mut(),
                        &mut rhs,
                        &slots,
                        1e100,
                        1e100,
                    ),
                    3 => Engine::stamp_compact_two_terminal_companion_values(
                        matrix.values_mut(),
                        &mut rhs,
                        &compact,
                        1e100,
                        1e100,
                    ),
                    _ => Engine::stamp_tline_port(&mut matrix, &mut rhs, node, node, 1e100, 1e100),
                }
                assert_eq!(matrix.values_mut(), original, "node={node}, mode={mode}");
                assert_eq!(rhs, [3.0, -4.0], "node={node}, mode={mode}");
                Engine::stamp_tline_cross_conductance(&mut matrix, node, node, 1, 2, 1e100);
                Engine::stamp_tline_cross_conductance(&mut matrix, 1, 2, node, node, 1e100);
                assert_eq!(matrix.values_mut(), original);
            }
        }
    }

    #[test]
    fn xyce_jfet1_transient_charge_uses_limited_branch_state() {
        let mut jfet = crate::device::Jfet::njf("j1", 1, 2, 0).enable_xyce_jfet1_model();
        crate::device::NonlinearDevice::update(&mut jfet, &[0.0, 0.0]);
        let raw_solution = [0.0, 10.0];
        crate::device::NonlinearDevice::update(&mut jfet, &raw_solution);
        let (limited_vgs, limited_vgd, _) = jfet
            .internal_branch_state_voltages()
            .expect("second nonlinear update establishes limited JFET state");
        assert_ne!(limited_vgs.to_bits(), 10.0_f64.to_bits());
        assert_ne!(limited_vgd.to_bits(), 10.0_f64.to_bits());

        let evaluation = Engine::jfet_branch_voltages(&jfet, &raw_solution);
        let charge = Engine::jfet_charge_branch_voltages(&jfet, &raw_solution);
        assert_eq!(
            [evaluation.0.to_bits(), evaluation.1.to_bits()],
            [limited_vgs.to_bits(), limited_vgd.to_bits()]
        );
        assert_eq!(
            [charge.0.to_bits(), charge.1.to_bits()],
            [limited_vgs.to_bits(), limited_vgd.to_bits()]
        );
    }

    #[test]
    fn batched_companion_stamp_matches_validated_stamp_exactly() {
        let linked_matrix = crate::solver::StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .expect("full two-node matrix");
        let slots = TwoTerminalStampSlots::link(&linked_matrix, 1, 2);
        let compact_slots = CompactTwoTerminalStampSlots::link(&linked_matrix, 1, 2);

        let mut validated_matrix = linked_matrix.clone_structure();
        let mut validated_rhs = vec![0.0; 2];
        Engine::stamp_two_terminal_companion_direct(
            &mut validated_matrix,
            &mut validated_rhs,
            &slots,
            1.25,
            -0.75,
        );

        let mut batched_matrix = linked_matrix.clone_structure();
        let mut batched_rhs = vec![0.0; 2];
        let values = batched_matrix
            .values_mut_for_pattern(linked_matrix.pattern_token())
            .expect("clone retains the linked pattern");
        Engine::stamp_two_terminal_companion_values(values, &mut batched_rhs, &slots, 1.25, -0.75);

        assert_eq!(batched_rhs, validated_rhs);
        assert_eq!(batched_matrix.values_mut(), validated_matrix.values_mut());

        let mut compact_matrix = linked_matrix.clone_structure();
        let mut compact_rhs = vec![0.0; 2];
        let values = compact_matrix
            .values_mut_for_pattern(linked_matrix.pattern_token())
            .expect("clone retains the linked pattern");
        Engine::stamp_compact_two_terminal_companion_values(
            values,
            &mut compact_rhs,
            &compact_slots,
            1.25,
            -0.75,
        );
        assert_eq!(compact_rhs, validated_rhs);
        assert_eq!(compact_matrix.values_mut(), validated_matrix.values_mut());
    }
}
