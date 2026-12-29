//! Stamping the bias-independent part of the MNA system.
//!
//! Covers the contributions whose coefficients do not depend on the solution:
//! conductances, branch KCL and voltage rows, coupled inductors, and
//! transmission-line ports. Each stamp comes in a triplet form used while the
//! sparsity pattern is still being discovered and a `_direct` form used once
//! the pattern is frozen and every entry has a known position, which is what
//! makes repeated stamping in the Newton loop cheap.

use super::*;
use crate::Complex64;

/// Independent currents deferred for behavioral sources, or the low parts
/// of currents already stamped on rows a runtime module may also drive.
pub(crate) enum BiasCurrents {
    Dc(Value),
    Transient(Value, SourceTimeSide),
    Roundoff(StampRemainders),
}

impl BiasCurrents {
    pub(crate) fn take_roundoff(currents: &mut Option<Self>) -> StampRemainders {
        if let Some(Self::Roundoff(parts)) = currents {
            let parts = std::mem::take(parts);
            *currents = None;
            parts
        } else {
            StampRemainders::default()
        }
    }

    pub(crate) fn stamp(self, sources: &CurrentSources, rhs: &mut [Value]) {
        match self {
            Self::Dc(scale) => sources.stamp_all_scaled(rhs, scale),
            Self::Transient(time, side) => sources.stamp_transient_rhs_on_side(rhs, time, side),
            Self::Roundoff(parts) => parts.finish(rhs),
        }
    }
}

/// A controlled branch's KVL row: the two node pairs it reads and the
/// coefficient each pair contributes.
#[derive(Clone, Copy)]
struct ControlledBranchRow {
    p1: NodeId,
    n1: NodeId,
    p2: NodeId,
    n2: NodeId,
    c1: Value,
    c2: Value,
}

impl CircuitData {
    #[inline]
    fn stamp_global_shunt_direct(&self, matrix: &mut StaticMatrix) {
        if self.global_shunt_conductance == 0.0 {
            return;
        }
        for index in 0..self.num_nodes {
            let shunt = self.dc_shunt_at(index);
            if shunt != 0.0 {
                matrix.add(index, index, shunt);
            }
        }
    }

    /// Stamp the `.IC` ties of a held operating point
    /// ([`CircuitData::dc_initial_condition_ties`]) as Norton pairs.
    #[inline]
    fn stamp_dc_initial_condition_ties_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value]) {
        for &(row, conductance, voltage) in &self.dc_initial_condition_ties {
            matrix.add(row, row, conductance);
            rhs[row] += conductance * voltage;
        }
    }

    #[inline]
    fn stamp_global_shunt(&self, matrix: &mut TripletMatrix) {
        if self.global_shunt_conductance == 0.0 {
            return;
        }
        for index in 0..self.num_nodes {
            let shunt = self.dc_shunt_at(index);
            if shunt != 0.0 {
                matrix.push(index, index, shunt);
            }
        }
    }

    /// Provide a finite operating-point constraint for private LEVEL=1 Core
    /// states.  The transient companion replaces this identity with the
    /// physical hidden magnetization equation at every Newton assembly.
    #[inline]
    fn stamp_xyce_core_hidden_state_identity_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        for binding in &self.jiles_atherton_inductors {
            let m_var_scaling = binding.device.xyce_core_m_var_scaling();
            let r_var_scaling = binding.device.xyce_core_r_var_scaling();
            if let Some(slot) = binding.hidden_m_slot {
                let index = self.get_hidden_state_matrix_index(slot);
                matrix.add(index - 1, index - 1, 1.0);
                if index <= rhs.len() {
                    rhs[index - 1] += binding.device.magnetization() / m_var_scaling;
                }
            }
            if let Some(rate_slot) = binding.hidden_r_slot {
                let rate_index = self.get_hidden_state_matrix_index(rate_slot);
                matrix.add(rate_index - 1, rate_index - 1, 1.0);
                if rate_index <= rhs.len() {
                    rhs[rate_index - 1] +=
                        binding.device.xyce_core_level1_rate_debug() / r_var_scaling;
                }
            }
        }
        for group in &self.xyce_core_groups {
            let m_var_scaling = group.device.xyce_core_m_var_scaling();
            let r_var_scaling = group.device.xyce_core_r_var_scaling();
            if let Some(slot) = group.hidden_m_slot {
                let index = self.get_hidden_state_matrix_index(slot);
                matrix.add(index - 1, index - 1, 1.0);
                if index <= rhs.len() {
                    rhs[index - 1] += group.device.magnetization() / m_var_scaling;
                }
            }
            if let Some(rate_slot) = group.hidden_r_slot {
                let rate_index = self.get_hidden_state_matrix_index(rate_slot);
                matrix.add(rate_index - 1, rate_index - 1, 1.0);
                if rate_index <= rhs.len() {
                    rhs[rate_index - 1] +=
                        group.device.xyce_core_level1_rate_debug() / r_var_scaling;
                }
            }
        }
    }

    #[inline]
    fn stamp_xyce_core_hidden_state_identity(&self, matrix: &mut TripletMatrix, rhs: &mut [Value]) {
        for binding in &self.jiles_atherton_inductors {
            let m_var_scaling = binding.device.xyce_core_m_var_scaling();
            let r_var_scaling = binding.device.xyce_core_r_var_scaling();
            if let Some(slot) = binding.hidden_m_slot {
                let index = self.get_hidden_state_matrix_index(slot);
                matrix.push(index - 1, index - 1, 1.0);
                if index <= rhs.len() {
                    rhs[index - 1] += binding.device.magnetization() / m_var_scaling;
                }
            }
            if let Some(rate_slot) = binding.hidden_r_slot {
                let rate_index = self.get_hidden_state_matrix_index(rate_slot);
                matrix.push(rate_index - 1, rate_index - 1, 1.0);
                if rate_index <= rhs.len() {
                    rhs[rate_index - 1] +=
                        binding.device.xyce_core_level1_rate_debug() / r_var_scaling;
                }
            }
        }
        for group in &self.xyce_core_groups {
            let m_var_scaling = group.device.xyce_core_m_var_scaling();
            let r_var_scaling = group.device.xyce_core_r_var_scaling();
            if let Some(slot) = group.hidden_m_slot {
                let index = self.get_hidden_state_matrix_index(slot);
                matrix.push(index - 1, index - 1, 1.0);
                if index <= rhs.len() {
                    rhs[index - 1] += group.device.magnetization() / m_var_scaling;
                }
            }
            if let Some(rate_slot) = group.hidden_r_slot {
                let rate_index = self.get_hidden_state_matrix_index(rate_slot);
                matrix.push(rate_index - 1, rate_index - 1, 1.0);
                if rate_index <= rhs.len() {
                    rhs[rate_index - 1] +=
                        group.device.xyce_core_level1_rate_debug() / r_var_scaling;
                }
            }
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_tline_port_direct(
        matrix: &mut StaticMatrix,
        node_pos: NodeId,
        node_neg: NodeId,
        g: Value,
    ) {
        if node_pos > 0 {
            matrix.add(node_pos - 1, node_pos - 1, g);
            if node_neg > 0 {
                matrix.add(node_pos - 1, node_neg - 1, -g);
            }
        }
        if node_neg > 0 {
            if node_pos > 0 {
                matrix.add(node_neg - 1, node_pos - 1, -g);
            }
            matrix.add(node_neg - 1, node_neg - 1, g);
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_tline_port_triplet(
        matrix: &mut TripletMatrix,
        node_pos: NodeId,
        node_neg: NodeId,
        g: Value,
    ) {
        if node_pos > 0 {
            matrix.push(node_pos - 1, node_pos - 1, g);
            if node_neg > 0 {
                matrix.push(node_pos - 1, node_neg - 1, -g);
            }
        }
        if node_neg > 0 {
            if node_pos > 0 {
                matrix.push(node_neg - 1, node_pos - 1, -g);
            }
            matrix.push(node_neg - 1, node_neg - 1, g);
        }
    }

    /// Every matrix entry of N-port `port` with branch-row coefficients `dv`
    /// (on each port voltage) and `di` (on each branch unknown), handed to
    /// `add` by 0-based row and column: each port's current in the KCL rows
    /// of its terminals, and its branch row.
    pub(crate) fn nport_entries(
        &self,
        port: &crate::device::nport::NPort,
        dv: &[Complex64],
        di: &[Complex64],
        mut add: impl FnMut(usize, usize, Complex64),
    ) {
        let n = port.ports();
        let one = Complex64::new(1.0, 0.0);
        let branch = |k: usize| self.num_nodes + port.branches[k] - 1;
        for k in 0..n {
            let row = branch(k);
            let (pos, neg) = port.terminals[k];
            if pos > 0 {
                add(pos - 1, row, one);
            }
            if neg > 0 {
                add(neg - 1, row, -one);
            }
            for j in 0..n {
                let (pos, neg) = port.terminals[j];
                let on_voltage = dv[k * n + j];
                if pos > 0 {
                    add(row, pos - 1, on_voltage);
                }
                if neg > 0 {
                    add(row, neg - 1, -on_voltage);
                }
                add(row, branch(j), di[k * n + j]);
            }
        }
    }

    /// Every constant entry of N-port `port`'s realisation `time_domain`,
    /// handed to `add` by 0-based row and column: each port's current in the
    /// KCL rows of its terminals, the branch rows that read the states and
    /// the waves, the state rows, and each delayed arrival's launching
    /// current and line termination.
    pub(crate) fn nport_realisation_entries(
        &self,
        port: &crate::device::nport::NPort,
        time_domain: &crate::device::nport::TimeDomain,
        mut add: impl FnMut(usize, usize, Value),
    ) {
        use crate::device::nport::{TimeDomain, closed_form::Unknown};
        let time_domain = match time_domain {
            TimeDomain::Rational(realisation) => realisation,
            TimeDomain::Equations(equations) => {
                let index = |unknown| match unknown {
                    Unknown::Node(node) => node - 1,
                    Unknown::Branch(ordinal) => self.num_nodes + ordinal - 1,
                };
                for &(row, column, value) in &equations.entries {
                    add(index(row), index(column), value);
                }
                return;
            }
        };
        let n = port.ports();
        let order = time_domain.order();
        let reference = port.network.reference_ohms();
        let realisation = &time_domain.realisation;
        let branch = |ordinal: usize| self.num_nodes + ordinal - 1;
        // `weight` times port `j`'s incident wave, (V_j + R_j·I_j)/(2√R_j),
        // in `row`; the branch unknown is the current of all the copies.
        let wave =
            |add: &mut dyn FnMut(usize, usize, Value), row: usize, j: usize, weight: Value| {
                let scale = weight / (2.0 * reference[j].sqrt());
                let (pos, neg) = port.terminals[j];
                if pos > 0 {
                    add(row, pos - 1, scale);
                }
                if neg > 0 {
                    add(row, neg - 1, -scale);
                }
                add(
                    row,
                    branch(port.branches[j]),
                    scale * reference[j] / port.multiplicity,
                );
            };
        let state = |j: usize, index: usize| time_domain.states[j * order + index] - 1;
        for (k, &ohms) in reference.iter().enumerate() {
            let row = branch(port.branches[k]);
            let (pos, neg) = port.terminals[k];
            if pos > 0 {
                add(pos - 1, row, 1.0);
                add(row, pos - 1, 1.0);
            }
            if neg > 0 {
                add(neg - 1, row, -1.0);
                add(row, neg - 1, -1.0);
            }
            add(row, row, -ohms / port.multiplicity);
        }
        for (at, arrival) in realisation.arrivals.iter().enumerate() {
            let (k, j) = (arrival.entry / n, arrival.entry % n);
            let row = branch(port.branches[k]);
            let gain = 2.0 * reference[k].sqrt();
            if let Some(line) = time_domain.line_of(at) {
                add(row, line.far - 1, -gain);
                continue;
            }
            for (index, &c) in arrival.c.iter().enumerate() {
                add(row, state(j, index), -gain * c);
            }
            wave(&mut add, row, j, -gain * arrival.d);
        }
        for j in 0..n {
            for index in 0..order {
                let row = state(j, index);
                for (other, &a) in realisation.a[index].iter().enumerate() {
                    if a != 0.0 {
                        add(row, state(j, other), -a);
                    }
                }
                wave(&mut add, row, j, -realisation.b[index]);
            }
        }
        for delayed in &time_domain.delayed {
            let arrival = &realisation.arrivals[delayed.arrival];
            let j = arrival.entry % n;
            let row = delayed.launch_current - 1;
            let launch = delayed.launch - 1;
            add(launch, row, 1.0);
            add(row, launch, 1.0);
            for (index, &c) in arrival.c.iter().enumerate() {
                add(row, state(j, index), -c);
            }
            wave(&mut add, row, j, -arrival.d);
            add(
                delayed.far - 1,
                delayed.far - 1,
                1.0 / crate::device::nport::DELAY_LINE_OHMS,
            );
        }
    }

    /// The N-ports at DC and in time: a realised block's realisation, and
    /// otherwise its branch rows at the file's DC matrix.
    fn stamp_nports_dc_with(&self, mut add: impl FnMut(usize, usize, Value)) {
        for port in &self.nports {
            if let Some(time_domain) = &port.time_domain {
                self.nport_realisation_entries(port, time_domain, &mut add);
                continue;
            }
            let dc: Vec<Complex64> = port
                .network
                .dc()
                .iter()
                .map(|&d| Complex64::new(d, 0.0))
                .collect();
            let (dv, di) = port.branch_rows(&dc);
            self.nport_entries(port, &dv, &di, |row, col, value| add(row, col, value.re));
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_tlines_dc_direct(&self, matrix: &mut StaticMatrix) {
        for tl in &self.tlines {
            if tl.has_txl_runtime() {
                self.stamp_txl_dc_direct(matrix, tl);
                continue;
            }
            if tl.is_zero_length_pass_through() {
                self.stamp_zero_length_branch_dc_direct(matrix, tl);
                continue;
            }
            if tl.rg_branch_ordinals().is_some() {
                self.stamp_rg_branch_direct(matrix, tl);
                continue;
            }
            if tl.ltra_branch_ordinals().is_some() {
                self.stamp_ltra_branch_dc_direct(matrix, tl);
                continue;
            }
            Self::stamp_tline_dc_fallback(tl, |row, col, value| matrix.add(row, col, value));
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_coupled_tlines_dc_direct(&self, matrix: &mut StaticMatrix) {
        for tline in &self.coupled_tlines {
            if tline.native_branch_ordinals().is_some() {
                self.stamp_grounded_cpl_branch_dc_direct(matrix, tline);
                continue;
            }

            for conductor in 0..tline.conductors() {
                let g_series = 1.0 / tline.dc_series_resistance(conductor);
                Self::stamp_tline_port_direct(
                    matrix,
                    tline.near_nodes[conductor],
                    tline.far_nodes[conductor],
                    g_series,
                );
            }
        }
    }

    #[inline]
    fn stamp_grounded_cpl_branch_dc_direct(
        &self,
        matrix: &mut StaticMatrix,
        tline: &crate::device::CoupledTransmissionLine,
    ) {
        let Some(branches) = tline.native_branch_ordinals() else {
            return;
        };

        for conductor in 0..tline.conductors() {
            let Some((b1_ordinal, b2_ordinal)) = branches.conductor(conductor) else {
                continue;
            };
            let b1 = self.get_branch_matrix_index(b1_ordinal);
            let b2 = self.get_branch_matrix_index(b2_ordinal);
            let r_series = tline.dc_series_resistance(conductor);

            Self::stamp_branch_kcl_direct(matrix, tline.near_nodes[conductor], 0, b1, 1.0);
            Self::stamp_branch_kcl_direct(matrix, tline.far_nodes[conductor], 0, b2, 1.0);
            matrix.add(b1 - 1, b1 - 1, 1.0);
            matrix.add(b1 - 1, b2 - 1, 1.0);
            Self::stamp_branch_voltage_row_direct(
                matrix,
                b2,
                ControlledBranchRow {
                    p1: tline.near_nodes[conductor],
                    n1: 0,
                    p2: tline.far_nodes[conductor],
                    n2: 0,
                    c1: 1.0,
                    c2: -1.0,
                },
            );
            matrix.add(b2 - 1, b1 - 1, -r_series);
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_tlines_dc(&self, matrix: &mut TripletMatrix) {
        for tl in &self.tlines {
            if tl.has_txl_runtime() {
                self.stamp_txl_dc(matrix, tl);
                continue;
            }
            if tl.is_zero_length_pass_through() {
                self.stamp_zero_length_branch_dc(matrix, tl);
                continue;
            }
            if tl.rg_branch_ordinals().is_some() {
                self.stamp_rg_branch_triplet(matrix, tl);
                continue;
            }
            if tl.ltra_branch_ordinals().is_some() {
                self.stamp_ltra_branch_dc(matrix, tl);
                continue;
            }
            Self::stamp_tline_dc_fallback(tl, |row, col, value| matrix.push(row, col, value));
        }
    }

    /// The DC path is the line's DC two-port as a pi: the series arm carries
    /// I1 = G * (V1 - V2), I2 = -I1, where V1/V2 are differential port
    /// voltages, and each port carries its shunt arm, zero for a line without
    /// G. Separate conductor shorts would incorrectly couple the two ports'
    /// common-mode voltages.
    ///
    /// A line without series resistance has no series arm: its ports are a
    /// connection, `V1 = V2` with `I1 + I2` the shunt's current. It
    /// stamps those rows on its private port-current pair
    /// (`TransmissionLine::stamps_dc_branch_rows`), as ngspice's TRA and
    /// Xyce's TRA solve a line's DC on their branch currents.
    fn stamp_tline_dc_fallback(
        tl: &crate::device::TransmissionLine,
        mut add: impl FnMut(usize, usize, Value),
    ) {
        if tl.stamps_dc_branch_rows()
            && let Some((br1, br2)) = tl.branch_matrix_indices()
        {
            Self::stamp_tline_dc_branch_rows(tl, br1, br2, add);
            return;
        }
        if let Some((br1, br2)) = tl.branch_matrix_indices() {
            // The small-signal workspace reserves two port-current rows.
            // They stay dormant during the ordinary DC bias solve.
            add(br1 - 1, br1 - 1, 1.0);
            add(br2 - 1, br2 - 1, 1.0);
        }
        let mut terminals = [
            (tl.node1_pos, 1.0),
            (tl.node1_neg, -1.0),
            (tl.node2_pos, -1.0),
            (tl.node2_neg, 1.0),
        ];
        // Combine tied terminals before stamping, so cancellation is exact
        // even in a matrix already containing much smaller conductances.
        for index in 0..terminals.len() {
            for other in index + 1..terminals.len() {
                if terminals[index].0 == terminals[other].0 {
                    terminals[index].1 += terminals[other].1;
                    terminals[other].1 = 0.0;
                }
            }
        }
        let g = tl.dc_series_conductance();
        for &(row, row_sign) in &terminals {
            for &(col, col_sign) in &terminals {
                if row != 0 && col != 0 && row_sign != 0.0 && col_sign != 0.0 {
                    add(row - 1, col - 1, g * row_sign * col_sign);
                }
            }
        }
        let shunt = tl.dc_port_shunt_conductance();
        if shunt == 0.0 {
            return;
        }
        for (pos, neg) in [(tl.node1_pos, tl.node1_neg), (tl.node2_pos, tl.node2_neg)] {
            if pos == neg {
                continue;
            }
            for (row, row_sign) in [(pos, 1.0), (neg, -1.0)] {
                for (col, col_sign) in [(pos, 1.0), (neg, -1.0)] {
                    if row != 0 && col != 0 {
                        add(row - 1, col - 1, shunt * row_sign * col_sign);
                    }
                }
            }
        }
    }

    /// A line without series resistance at DC, on its port currents `br1`
    /// and `br2` (one-based), each entering the line at its port's positive
    /// terminal. Its DC two-port is `(1, r, G*len)`: row `br1` is
    /// `I1 + I2 - G*len*V2 = 0`, and row `br2` is `V1 - V2 - r*I1 = 0`, whose
    /// `r` (`TransmissionLine::dc_branch_resistance`) keeps a loop of lines
    /// solvable.
    fn stamp_tline_dc_branch_rows(
        tl: &crate::device::TransmissionLine,
        br1: usize,
        br2: usize,
        mut add: impl FnMut(usize, usize, Value),
    ) {
        let shunt = tl.dc_two_port().scaled_transfer_admittance();
        let mut entry = |row: usize, col: usize, value: Value| {
            if row > 0 && col > 0 {
                add(row - 1, col - 1, value);
            }
        };
        for (pos, neg, branch) in [
            (tl.node1_pos, tl.node1_neg, br1),
            (tl.node2_pos, tl.node2_neg, br2),
        ] {
            entry(pos, branch, 1.0);
            entry(neg, branch, -1.0);
        }
        entry(br1, br1, 1.0);
        entry(br1, br2, 1.0);
        if shunt != 0.0 {
            entry(br1, tl.node2_pos, -shunt);
            entry(br1, tl.node2_neg, shunt);
        }
        entry(br2, tl.node1_pos, 1.0);
        entry(br2, tl.node1_neg, -1.0);
        entry(br2, tl.node2_pos, -1.0);
        entry(br2, tl.node2_neg, 1.0);
        entry(br2, br1, -tl.dc_branch_resistance());
    }

    #[inline]
    fn stamp_txl_dc_direct(&self, matrix: &mut StaticMatrix, tl: &crate::device::TransmissionLine) {
        let Some((br1_ordinal, br2_ordinal)) = tl.txl_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);
        let dc = tl.dc_two_port();

        Self::stamp_branch_kcl_direct(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_direct(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        // Row ibr1: I1/A + I2 - (C/A)*V2 = 0.
        matrix.add(br1 - 1, br1 - 1, dc.sech_theta());
        matrix.add(br1 - 1, br2 - 1, 1.0);
        if dc.scaled_transfer_admittance() != 0.0 {
            Self::stamp_branch_voltage_row_direct(
                matrix,
                br1,
                ControlledBranchRow {
                    p1: tl.node2_pos,
                    n1: tl.node2_neg,
                    p2: 0,
                    n2: 0,
                    c1: -dc.scaled_transfer_admittance(),
                    c2: 0.0,
                },
            );
        }
        // Row ibr2: V1 - V2/A - (B/A)*I1 = 0.
        Self::stamp_branch_voltage_row_direct(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -dc.sech_theta(),
            },
        );
        matrix.add(br2 - 1, br1 - 1, -dc.scaled_transfer_impedance());
    }

    #[inline]
    fn stamp_ltra_branch_dc_direct(
        &self,
        matrix: &mut StaticMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let Some((br1_ordinal, br2_ordinal)) = tl.ltra_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);
        let r_series = tl.dc_series_resistance();

        Self::stamp_branch_kcl_direct(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_direct(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        matrix.add(br1 - 1, br1 - 1, 1.0);
        matrix.add(br1 - 1, br2 - 1, 1.0);
        Self::stamp_branch_voltage_row_direct(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -1.0,
            },
        );
        matrix.add(br2 - 1, br1 - 1, -r_series);
    }

    /// Stamp the exact memoryless RG two-port on its reserved branch rows.
    ///
    /// With `A = cosh(theta)`, `B = Z0*sinh(theta)` and `C = sinh(theta)/Z0`
    /// for `theta = len*sqrt(R*G)`, and with both branch currents defined as
    /// entering the device at their positive terminals (ngspice `ltraload.c`
    /// `LTRA_MOD_RG`, Xyce `N_DEV_LTRA`):
    ///
    /// ```text
    /// row ibr1:  V1 - A*V2 + B*I2 = 0
    /// row ibr2:  I1 + A*I2 - C*V2 = 0
    /// KCL:       node1 += I1, node2 += I2
    /// ```
    ///
    /// The coefficients are real and frequency independent, so this identical
    /// stamp is the DC, transient and small-signal load. RSpice omits
    /// ngspice's `(1 + GMIN)` scaling of `B` and `C`: that is a matrix
    /// conditioning hack on a nonsingular two-port, and applying it would make
    /// the physical answer depend on a solver option.
    #[inline]
    fn stamp_rg_branch_direct(
        &self,
        matrix: &mut StaticMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let (Some((br1_ordinal, br2_ordinal)), Some(two_port)) =
            (tl.rg_branch_ordinals(), tl.ltra_rg_two_port())
        else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);

        Self::stamp_branch_kcl_direct(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_direct(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        Self::stamp_branch_voltage_row_direct(
            matrix,
            br1,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -two_port.cosh_theta(),
            },
        );
        matrix.add(br1 - 1, br2 - 1, two_port.transfer_impedance());
        Self::stamp_branch_voltage_row_direct(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node2_pos,
                n1: tl.node2_neg,
                p2: 0,
                n2: 0,
                c1: -two_port.transfer_admittance(),
                c2: 0.0,
            },
        );
        matrix.add(br2 - 1, br1 - 1, 1.0);
        matrix.add(br2 - 1, br2 - 1, two_port.cosh_theta());
    }

    #[inline]
    fn stamp_rg_branch_triplet(
        &self,
        matrix: &mut TripletMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let (Some((br1_ordinal, br2_ordinal)), Some(two_port)) =
            (tl.rg_branch_ordinals(), tl.ltra_rg_two_port())
        else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);

        Self::stamp_branch_kcl_triplet(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_triplet(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        Self::stamp_branch_voltage_row_triplet(
            matrix,
            br1,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -two_port.cosh_theta(),
            },
        );
        matrix.push(br1 - 1, br2 - 1, two_port.transfer_impedance());
        Self::stamp_branch_voltage_row_triplet(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node2_pos,
                n1: tl.node2_neg,
                p2: 0,
                n2: 0,
                c1: -two_port.transfer_admittance(),
                c2: 0.0,
            },
        );
        matrix.push(br2 - 1, br1 - 1, 1.0);
        matrix.push(br2 - 1, br2 - 1, two_port.cosh_theta());
    }

    #[inline]
    fn stamp_zero_length_branch_dc_direct(
        &self,
        matrix: &mut StaticMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let Some((br1_ordinal, br2_ordinal)) = tl.zero_length_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);

        // An RC/RG LTRA line with LEN=0 is exactly an ideal through
        // connection: I1 + I2 = 0 and V1 - V2 = 0.  Keep these as explicit
        // MNA branch equations so the short remains exact at every scale.
        Self::stamp_branch_kcl_direct(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_direct(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        matrix.add(br1 - 1, br1 - 1, 1.0);
        matrix.add(br1 - 1, br2 - 1, 1.0);
        Self::stamp_branch_voltage_row_direct(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -1.0,
            },
        );
    }

    #[inline]
    fn stamp_txl_dc(&self, matrix: &mut TripletMatrix, tl: &crate::device::TransmissionLine) {
        let Some((br1_ordinal, br2_ordinal)) = tl.txl_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);
        let dc = tl.dc_two_port();

        Self::stamp_branch_kcl_triplet(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_triplet(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        // Row ibr1: I1/A + I2 - (C/A)*V2 = 0.
        matrix.push(br1 - 1, br1 - 1, dc.sech_theta());
        matrix.push(br1 - 1, br2 - 1, 1.0);
        if dc.scaled_transfer_admittance() != 0.0 {
            Self::stamp_branch_voltage_row_triplet(
                matrix,
                br1,
                ControlledBranchRow {
                    p1: tl.node2_pos,
                    n1: tl.node2_neg,
                    p2: 0,
                    n2: 0,
                    c1: -dc.scaled_transfer_admittance(),
                    c2: 0.0,
                },
            );
        }
        // Row ibr2: V1 - V2/A - (B/A)*I1 = 0.
        Self::stamp_branch_voltage_row_triplet(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -dc.sech_theta(),
            },
        );
        matrix.push(br2 - 1, br1 - 1, -dc.scaled_transfer_impedance());
    }

    #[inline]
    fn stamp_ltra_branch_dc(
        &self,
        matrix: &mut TripletMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let Some((br1_ordinal, br2_ordinal)) = tl.ltra_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);
        let r_series = tl.dc_series_resistance();

        Self::stamp_branch_kcl_triplet(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_triplet(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        matrix.push(br1 - 1, br1 - 1, 1.0);
        matrix.push(br1 - 1, br2 - 1, 1.0);
        Self::stamp_branch_voltage_row_triplet(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -1.0,
            },
        );
        matrix.push(br2 - 1, br1 - 1, -r_series);
    }

    #[inline]
    fn stamp_zero_length_branch_dc(
        &self,
        matrix: &mut TripletMatrix,
        tl: &crate::device::TransmissionLine,
    ) {
        let Some((br1_ordinal, br2_ordinal)) = tl.zero_length_branch_ordinals() else {
            return;
        };
        let br1 = self.get_branch_matrix_index(br1_ordinal);
        let br2 = self.get_branch_matrix_index(br2_ordinal);

        Self::stamp_branch_kcl_triplet(matrix, tl.node1_pos, tl.node1_neg, br1, 1.0);
        Self::stamp_branch_kcl_triplet(matrix, tl.node2_pos, tl.node2_neg, br2, 1.0);
        matrix.push(br1 - 1, br1 - 1, 1.0);
        matrix.push(br1 - 1, br2 - 1, 1.0);
        Self::stamp_branch_voltage_row_triplet(
            matrix,
            br2,
            ControlledBranchRow {
                p1: tl.node1_pos,
                n1: tl.node1_neg,
                p2: tl.node2_pos,
                n2: tl.node2_neg,
                c1: 1.0,
                c2: -1.0,
            },
        );
    }

    #[inline]
    fn stamp_branch_kcl_direct(
        matrix: &mut StaticMatrix,
        node_pos: NodeId,
        node_neg: NodeId,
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
    fn stamp_branch_kcl_triplet(
        matrix: &mut TripletMatrix,
        node_pos: NodeId,
        node_neg: NodeId,
        branch: usize,
        coeff: Value,
    ) {
        if node_pos > 0 {
            matrix.push(node_pos - 1, branch - 1, coeff);
        }
        if node_neg > 0 {
            matrix.push(node_neg - 1, branch - 1, -coeff);
        }
    }

    #[inline]
    fn stamp_branch_voltage_row_direct(
        matrix: &mut StaticMatrix,
        row: usize,
        terms: ControlledBranchRow,
    ) {
        let ControlledBranchRow {
            p1,
            n1,
            p2,
            n2,
            c1,
            c2,
        } = terms;
        if p1 > 0 {
            matrix.add(row - 1, p1 - 1, c1);
        }
        if n1 > 0 {
            matrix.add(row - 1, n1 - 1, -c1);
        }
        if p2 > 0 {
            matrix.add(row - 1, p2 - 1, c2);
        }
        if n2 > 0 {
            matrix.add(row - 1, n2 - 1, -c2);
        }
    }

    #[inline]
    fn stamp_branch_voltage_row_triplet(
        matrix: &mut TripletMatrix,
        row: usize,
        terms: ControlledBranchRow,
    ) {
        let ControlledBranchRow {
            p1,
            n1,
            p2,
            n2,
            c1,
            c2,
        } = terms;
        if p1 > 0 {
            matrix.push(row - 1, p1 - 1, c1);
        }
        if n1 > 0 {
            matrix.push(row - 1, n1 - 1, -c1);
        }
        if p2 > 0 {
            matrix.push(row - 1, p2 - 1, c2);
        }
        if n2 > 0 {
            matrix.push(row - 1, n2 - 1, -c2);
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_coupled_tlines_dc(&self, matrix: &mut TripletMatrix) {
        for tline in &self.coupled_tlines {
            if tline.native_branch_ordinals().is_some() {
                self.stamp_grounded_cpl_branch_dc(matrix, tline);
                continue;
            }

            for conductor in 0..tline.conductors() {
                let g_series = 1.0 / tline.dc_series_resistance(conductor);
                Self::stamp_tline_port_triplet(
                    matrix,
                    tline.near_nodes[conductor],
                    tline.far_nodes[conductor],
                    g_series,
                );
            }
        }
    }

    #[inline]
    fn stamp_grounded_cpl_branch_dc(
        &self,
        matrix: &mut TripletMatrix,
        tline: &crate::device::CoupledTransmissionLine,
    ) {
        let Some(branches) = tline.native_branch_ordinals() else {
            return;
        };

        for conductor in 0..tline.conductors() {
            let Some((b1_ordinal, b2_ordinal)) = branches.conductor(conductor) else {
                continue;
            };
            let b1 = self.get_branch_matrix_index(b1_ordinal);
            let b2 = self.get_branch_matrix_index(b2_ordinal);
            let r_series = tline.dc_series_resistance(conductor);

            Self::stamp_branch_kcl_triplet(matrix, tline.near_nodes[conductor], 0, b1, 1.0);
            Self::stamp_branch_kcl_triplet(matrix, tline.far_nodes[conductor], 0, b2, 1.0);
            matrix.push(b1 - 1, b1 - 1, 1.0);
            matrix.push(b1 - 1, b2 - 1, 1.0);
            Self::stamp_branch_voltage_row_triplet(
                matrix,
                b2,
                ControlledBranchRow {
                    p1: tline.near_nodes[conductor],
                    n1: 0,
                    p2: tline.far_nodes[conductor],
                    n2: 0,
                    c1: 1.0,
                    c2: -1.0,
                },
            );
            matrix.push(b2 - 1, b1 - 1, -r_series);
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_multi_winding_transformers_dc_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        let mut stamper = StaticMatrixStamper { matrix, rhs };
        for binding in &self.multi_winding_transformers {
            binding.device.stamp_dc_short(&mut stamper, &mut []);
        }
    }

    #[inline]
    pub(in crate::circuit) fn stamp_multi_winding_transformers_dc(
        &self,
        matrix: &mut TripletMatrix,
        rhs: &mut [Value],
    ) {
        for binding in &self.multi_winding_transformers {
            for (winding_idx, &(pos, neg)) in binding.device.nodes().iter().enumerate() {
                let br = self.get_branch_matrix_index(binding.branch_ordinals[winding_idx]);
                if pos > 0 {
                    matrix.push(br - 1, pos - 1, 1.0);
                    matrix.push(pos - 1, br - 1, 1.0);
                }
                if neg > 0 {
                    matrix.push(br - 1, neg - 1, -1.0);
                    matrix.push(neg - 1, br - 1, -1.0);
                }
                rhs[br - 1] = 0.0;
            }
        }
    }

    /// Stamp all linear devices for DC analysis using O(1) direct stamping
    pub fn stamp_dc_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value]) {
        let _ = self.stamp_dc_linear(matrix, rhs, 1., false);
    }

    /// Only shared independent-source rows can have low parts to carry.
    #[inline]
    fn keep_current_roundoff(&self) -> bool {
        if self.current_sources.len() < 2 {
            return false;
        }
        #[cfg(feature = "veriloga")]
        if self.has_veriloga_devices() || self.has_mixed_signal_hosts() {
            return true;
        }
        // A VCCS can cancel the high current only when the matrix
        // is applied to the independent voltage source's potential.
        !self.vccs.is_empty() && !self.voltage_sources.is_empty()
    }

    /// This token belongs to this assembly alone.
    pub(crate) fn stamp_dc_bias(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        scale: Value,
    ) -> Option<BiasCurrents> {
        self.stamp_dc_linear(matrix, rhs, scale, true)
    }

    pub(crate) fn stamp_transient_currents(
        &self,
        rhs: &mut [Value],
        time: Value,
        side: SourceTimeSide,
    ) -> Option<BiasCurrents> {
        if self.has_current_mix() {
            Some(BiasCurrents::Transient(time, side))
        } else if self.keep_current_roundoff() {
            self.current_sources.stamp_with_roundoff(rhs, |i| {
                self.current_sources.value_at_time_on_side(i, time, side)
            })
        } else {
            self.current_sources
                .stamp_transient_rhs_on_side(rhs, time, side);
            None
        }
    }

    fn stamp_dc_linear(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        scale: Value,
        bias: bool,
    ) -> Option<BiasCurrents> {
        self.stamp_global_shunt_direct(matrix);
        self.resistors.stamp_all_direct(matrix);
        let num_nodes = self.num_nodes;
        self.resistor_branches
            .stamp_all_direct(matrix, rhs, |br_ordinal| num_nodes + br_ordinal);
        self.capacitors
            .stamp_ic_operating_point_direct(matrix, rhs, num_nodes);
        self.inductors.stamp_dc_short_direct(matrix, rhs, num_nodes);
        self.stamp_multi_winding_transformers_dc_direct(matrix, rhs);
        self.voltage_sources
            .stamp_all_direct_scaled(matrix, rhs, scale, |br_ordinal| num_nodes + br_ordinal);
        let currents = if bias && self.has_current_mix() {
            Some(BiasCurrents::Dc(scale))
        } else if bias && self.keep_current_roundoff() {
            self.current_sources
                .stamp_with_roundoff(rhs, |i| self.current_sources.dc_values[i] * scale)
        } else {
            self.current_sources.stamp_all_scaled(rhs, scale);
            None
        };

        // Stamp controlled sources
        self.vcvs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.vccs.stamp_all_direct(matrix);
        self.cccs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.ccvs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);

        // Transmission-line DC fallback: couple near/far conductors via series path.
        self.stamp_tlines_dc_direct(matrix);
        self.stamp_coupled_tlines_dc_direct(matrix);
        self.stamp_nports_dc_with(|row, col, value| matrix.add(row, col, value));
        self.stamp_xyce_core_hidden_state_identity_direct(matrix, rhs);
        self.stamp_dc_initial_condition_ties_direct(matrix, rhs);
        currents
    }

    /// Stamp linear devices for transient Newton iterations.
    ///
    /// This intentionally excludes transmission-line DC fallback conductances:
    /// transient delay behavior is handled by dedicated tline companion stamps.
    /// It also excludes inductors, coupled pairs, and multi-winding
    /// transformers: their transient behavior is owned entirely by the
    /// companion stamps. Stamping their DC shorts here as well doubled the
    /// branch incidence (`2*v - r_eq*i = -v_eq`), which silently corrupted
    /// every transient solve containing an inductor.
    fn stamp_transient_linear_base_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value]) {
        self.stamp_global_shunt_direct(matrix);
        self.resistors.stamp_all_direct(matrix);
        self.stamp_transient_linear_branches_direct(matrix, rhs);
    }

    /// [`Self::stamp_transient_linear_direct`] without the resistors, for a
    /// load that takes their currents from the voltages across them.
    pub(crate) fn stamp_transient_linear_without_resistors_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        self.stamp_global_shunt_direct(matrix);
        self.stamp_transient_linear_branches_direct(matrix, rhs);
    }

    fn stamp_transient_linear_branches_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value]) {
        let num_nodes = self.num_nodes;
        self.resistor_branches
            .stamp_all_direct(matrix, rhs, |br_ordinal| num_nodes + br_ordinal);
        self.voltage_sources
            .stamp_all_direct(matrix, rhs, |br_ordinal| num_nodes + br_ordinal);
        // Current-source RHS values are stamped at the requested transient
        // time by the caller. Adding DC here and later subtracting it would
        // erase small waveforms when the independent DC bias is much larger.

        self.vcvs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.vccs.stamp_all_direct(matrix);
        self.cccs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.ccvs
            .stamp_all_direct(matrix, |br_ordinal| num_nodes + br_ordinal);
        // An N-port's realisation is constant stamps; its states integrate
        // as capacitors and its delays as lines, by their own companions.
        self.stamp_nports_dc_with(|row, col, value| matrix.add(row, col, value));
    }

    /// Stamp the time-independent transient base. The caller must then update
    /// voltage-source rows and stamp complete transient current-source values.
    pub fn stamp_transient_linear_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value]) {
        self.stamp_transient_linear_base_direct(matrix, rhs);
    }

    /// Stamp the linear part of the t=0 transient operating point.
    ///
    /// The caller evaluates independent sources at the requested transient
    /// time after this stamp, while transmission lines use their DC fallback
    /// conductance so their far ends start from the correct operating point
    /// before delayed-wave companions take over for t > 0. Inductors without
    /// `IC=` are DC shorts here, while `IC=` inductors are constrained to the
    /// requested branch current using Xyce's transient-start operating-point
    /// semantics. Grouped Xyce Core windings use deterministic branch-current
    /// seeds for this startup solve so a zero-valued source in parallel with a
    /// Core winding does not create duplicate ideal-voltage rows. For t > 0,
    /// magnetic companion stamps take over and these operating-point stamps
    /// must NOT be applied.
    pub fn stamp_transient_operating_point_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        self.stamp_transient_linear_base_direct(matrix, rhs);
        self.capacitors
            .stamp_ic_operating_point_direct(matrix, rhs, self.num_nodes);
        let grouped_indices = self
            .xyce_core_groups
            .iter()
            .flat_map(|group| group.windings.iter().map(|winding| winding.inductor_index))
            .collect::<std::collections::HashSet<_>>();
        self.inductors.stamp_transient_operating_point_direct_where(
            matrix,
            rhs,
            self.num_nodes,
            |index| grouped_indices.contains(&index),
        );
        self.stamp_multi_winding_transformers_dc_direct(matrix, rhs);
        self.stamp_tlines_dc_direct(matrix);
        self.stamp_coupled_tlines_dc_direct(matrix);
        self.stamp_xyce_core_hidden_state_identity_direct(matrix, rhs);
    }

    /// Stamp a deterministic transient-start seed when the ordinary t=0
    /// inductor-short operating point is singular.
    ///
    /// Inductors are fixed to `IC=` or zero branch current. Other linear
    /// devices, controlled sources, source values at t=0, and transmission-line
    /// DC fallbacks keep the same semantics as the ordinary transient operating
    /// point. This path is intentionally not used when the ordinary DC-short
    /// solve succeeds, because resistor-fed inductors must retain their solved
    /// operating-point current.
    pub fn stamp_transient_current_seed_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        self.stamp_transient_linear_base_direct(matrix, rhs);
        self.capacitors
            .stamp_ic_operating_point_direct(matrix, rhs, self.num_nodes);

        // Preserve one independent ideal-voltage constraint per connected
        // component.  Pinning every inductor current removes the node
        // connectivity that makes the startup system solvable; retaining a
        // spanning forest keeps the physical node voltages constrained while
        // replacing only cycle edges with deterministic current gauges.
        let mut parent = (0..=self.num_nodes).collect::<Vec<_>>();
        fn find(parent: &mut [usize], mut node: usize) -> usize {
            while parent[node] != node {
                parent[node] = parent[parent[node]];
                node = parent[node];
            }
            node
        }
        let mut union = |positive: NodeId, negative: NodeId| {
            let positive = find(&mut parent, positive);
            let negative = find(&mut parent, negative);
            if positive != negative {
                parent[positive] = negative;
            }
        };

        for (&positive, &negative) in self
            .voltage_sources
            .node_pos
            .iter()
            .zip(&self.voltage_sources.node_neg)
        {
            union(positive, negative);
        }
        for source in &self.behavioral_sources.voltage_sources {
            union(source.node_pos, source.node_neg);
        }
        for (&positive, &negative) in self.vcvs.node_pos.iter().zip(&self.vcvs.node_neg) {
            union(positive, negative);
        }
        for (&positive, &negative) in self.ccvs.node_pos.iter().zip(&self.ccvs.node_neg) {
            union(positive, negative);
        }

        let mut seed_current = vec![false; self.inductors.len()];
        let mut has_inductor_cycle = false;
        for (index, (&positive, &negative)) in self
            .inductors
            .node_pos
            .iter()
            .zip(&self.inductors.node_neg)
            .enumerate()
        {
            if self.inductors.operating_point_ic(index).is_some() {
                seed_current[index] = true;
                continue;
            }
            let positive_root = find(&mut parent, positive);
            let negative_root = find(&mut parent, negative);
            if positive_root == negative_root {
                seed_current[index] = true;
                has_inductor_cycle = true;
            } else {
                parent[positive_root] = negative_root;
            }
        }
        if !has_inductor_cycle {
            seed_current.fill(true);
        }
        self.inductors.stamp_transient_current_seed_direct_where(
            matrix,
            rhs,
            self.num_nodes,
            |index| seed_current[index],
        );
        self.stamp_multi_winding_transformers_dc_direct(matrix, rhs);
        self.stamp_tlines_dc_direct(matrix);
        self.stamp_coupled_tlines_dc_direct(matrix);
        self.stamp_xyce_core_hidden_state_identity_direct(matrix, rhs);
    }

    /// Stamp all devices with scaled source values (for source stepping)
    pub fn stamp_dc_direct_scaled(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        scale: Value,
    ) {
        let _ = self.stamp_dc_linear(matrix, rhs, scale, false);
    }

    /// Stamp all linear devices for DC analysis
    pub fn stamp_dc(&self, matrix: &mut TripletMatrix, rhs: &mut [Value]) {
        let num_nodes = self.num_nodes;
        self.stamp_global_shunt(matrix);
        self.resistors.stamp_all(matrix);
        self.resistor_branches.stamp_all(matrix, rhs, num_nodes);
        self.capacitors
            .stamp_ic_operating_point(matrix, rhs, num_nodes);
        // Standalone windings own DC incidence; mutual overlays add no DC term.
        self.inductors.stamp_dc_short(matrix, rhs, num_nodes);
        self.stamp_multi_winding_transformers_dc(matrix, rhs);
        self.voltage_sources.stamp_all(matrix, rhs, num_nodes);
        self.current_sources.stamp_all(rhs);
        self.vcvs.stamp_all(matrix, num_nodes);
        self.vccs.stamp_all(matrix);
        self.cccs.stamp_all(matrix, num_nodes);
        self.ccvs.stamp_all(matrix, num_nodes);
        self.stamp_tlines_dc(matrix);
        self.stamp_coupled_tlines_dc(matrix);
        self.stamp_nports_dc_with(|row, col, value| matrix.push(row, col, value));
        self.stamp_xyce_core_hidden_state_identity(matrix, rhs);
    }
}
