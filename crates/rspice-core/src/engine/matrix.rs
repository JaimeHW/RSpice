//! Matrix topology builder
//!
//! Constructs the sparse matrix structure from circuit topology.
//! This is done once during setup and the structure is reused
//! throughout simulation.

use super::{Engine, SimulationError};
use crate::config::MatrixPolicy;
use crate::device::mosfet::b3soi::common::B3SoiInstanceIc;
use crate::solver::{
    CircuitLuOrientation, CircuitLuRobustness, CircuitLuRowScaling, DivisionPolicy,
    NumericFactorizationPolicy, RealSolverBackend, SolverOptions, StaticMatrix,
};
use crate::{CircuitData, Value};

fn apply_matrix_policy(
    policy: MatrixPolicy,
    system_size: usize,
    backend_selection_is_explicit: bool,
    options: &mut SolverOptions,
) {
    if policy != MatrixPolicy::AmesosKlu {
        return;
    }

    // Xyce 7.10's serial factories bypass Amesos for a 1x1 system and use
    // SimpleSolver's `(1 / pivot) * rhs` arithmetic. Larger systems take the
    // Amesos/KLU path: Epetra's row-CRS storage is presented to KLU as CSC,
    // KLU factors A^T, and Amesos dispatches the corresponding transpose solve
    // for an ordinary A*x=b request. Xyce also disables KLU scaling, requests
    // fresh numeric pivoting from each Newton solve, and returns backend
    // failures without RSpice's refinement/fallback layer. Resolve only an
    // implicit Auto to KLU; preserve explicit product/user backend selection.
    if !backend_selection_is_explicit && options.real_backend == RealSolverBackend::Auto {
        options.real_backend = RealSolverBackend::Klu;
    }
    options.numeric_factorization = NumericFactorizationPolicy::FreshPivotSelection;
    options.circuit_lu_row_scaling = CircuitLuRowScaling::Disabled;
    options.circuit_lu_robustness = CircuitLuRobustness::BackendFaithful;
    if system_size == 1 {
        options.circuit_lu_orientation = CircuitLuOrientation::Native;
        options.factorization_division = DivisionPolicy::ReciprocalMultiplication;
        options.diagonal_solve = DivisionPolicy::ReciprocalMultiplication;
    } else {
        options.circuit_lu_orientation = CircuitLuOrientation::AmesosRowCrs;
        options.factorization_division = DivisionPolicy::DirectDivision;
        options.diagonal_solve = DivisionPolicy::DirectDivision;
    }
}

impl Engine {
    /// Build static matrix structure from circuit topology
    pub(crate) fn build_matrix(
        &self,
        circuit: &CircuitData,
    ) -> Result<StaticMatrix, SimulationError> {
        self.build_matrix_with_extra_pattern(circuit, &[])
    }

    /// Reserve extra entries for an analysis's algebraic constraints without
    /// changing device topology or allowing stamps outside the frozen pattern.
    pub(crate) fn build_matrix_with_extra_pattern(
        &self,
        circuit: &CircuitData,
        extra_pattern: &[(usize, usize)],
    ) -> Result<StaticMatrix, SimulationError> {
        let size = circuit.matrix_size();
        if size == 0 {
            return Err(SimulationError::Circuit("Empty circuit".to_string()));
        }

        // First pass: collect all stamp positions to determine structure
        let mut triplets: Vec<(usize, usize, Value)> = Vec::with_capacity(size * 6);

        // Resistor stamps
        for stamp in &circuit.resistors.stamps {
            if stamp.pp.row > 0 && stamp.pp.col > 0 {
                triplets.push((stamp.pp.row - 1, stamp.pp.col - 1, 0.0));
            }
            if stamp.pn.row > 0 && stamp.pn.col > 0 {
                triplets.push((stamp.pn.row - 1, stamp.pn.col - 1, 0.0));
            }
            if stamp.np.row > 0 && stamp.np.col > 0 {
                triplets.push((stamp.np.row - 1, stamp.np.col - 1, 0.0));
            }
            if stamp.nn.row > 0 && stamp.nn.col > 0 {
                triplets.push((stamp.nn.row - 1, stamp.nn.col - 1, 0.0));
            }
        }

        // A conditioned AC link uses only the branch pattern below.
        // Leaving the unused mutual positions in the graph can put
        // elimination of the current ahead of both weak terminal loads.
        for (index, stamp) in circuit.capacitors.stamps.iter().enumerate() {
            if circuit.capacitors.ac_current_row(index).is_some() {
                continue;
            }
            if stamp.pp.row > 0 && stamp.pp.col > 0 {
                triplets.push((stamp.pp.row - 1, stamp.pp.col - 1, 0.0));
            }
            if stamp.pn.row > 0 && stamp.pn.col > 0 {
                triplets.push((stamp.pn.row - 1, stamp.pn.col - 1, 0.0));
            }
            if stamp.np.row > 0 && stamp.np.col > 0 {
                triplets.push((stamp.np.row - 1, stamp.np.col - 1, 0.0));
            }
            if stamp.nn.row > 0 && stamp.nn.col > 0 {
                triplets.push((stamp.nn.row - 1, stamp.nn.col - 1, 0.0));
            }
        }

        // Solution-dependent capacitor expressions contribute charge
        // derivatives from each terminal row to every referenced solution
        // variable.  Reserve those columns before freezing the CSC pattern;
        // the transient companion then stamps them with O(1) matrix updates.
        for (index, expression) in circuit.capacitors.value_expressions.iter().enumerate() {
            let Some(expression) = expression.as_ref() else {
                continue;
            };
            let stamp = &circuit.capacitors.stamps[index];
            let referenced_cols: Vec<usize> = expression.bound_solution_indices().collect();
            let ic_branch_row = circuit.capacitors.ic_branch_indices[index]
                .map(|ordinal| circuit.get_branch_matrix_index(ordinal));
            for row in [stamp.pp.row, stamp.nn.row]
                .into_iter()
                .chain(ic_branch_row)
            {
                if row == 0 {
                    continue;
                }
                for &col in &referenced_cols {
                    triplets.push((row - 1, col, 0.0));
                }
            }
        }

        // Xyce capacitor IC branches enforce the initial voltage during the
        // operating point and carry the physical terminal-KCL current during
        // transient/small-signal analyses. A conditioned AC link uses the
        // same positions with its private current row.
        for (index, branch_ordinal) in circuit
            .capacitors
            .ic_branch_indices
            .iter()
            .copied()
            .enumerate()
        {
            let Some(branch) = branch_ordinal
                .map(|ordinal| circuit.get_branch_matrix_index(ordinal))
                .or_else(|| {
                    circuit
                        .capacitors
                        .ac_current_row(index)
                        .map(|(row, _)| row + 1)
                })
            else {
                continue;
            };
            let stamp = &circuit.capacitors.stamps[index];
            let pos = stamp.pp.row;
            let neg = stamp.nn.row;
            if pos > 0 {
                triplets.push((branch - 1, pos - 1, 0.0));
                triplets.push((pos - 1, branch - 1, 0.0));
            }
            if neg > 0 {
                triplets.push((branch - 1, neg - 1, 0.0));
                triplets.push((neg - 1, branch - 1, 0.0));
            }
            triplets.push((branch - 1, branch - 1, 0.0));
        }

        // Voltage source stamps
        for i in 0..circuit.voltage_sources.len() {
            let np = circuit.voltage_sources.node_pos[i];
            let nn = circuit.voltage_sources.node_neg[i];
            let br_ordinal = circuit.voltage_sources.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);

            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }
        }

        // Branch-form resistor stamps. These use the same MNA incidence as a
        // voltage source plus a branch diagonal for `-R`.
        for i in 0..circuit.resistor_branches.len() {
            let np = circuit.resistor_branches.node_pos[i];
            let nn = circuit.resistor_branches.node_neg[i];
            let br_ordinal = circuit.resistor_branches.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);

            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }
            triplets.push((br - 1, br - 1, 0.0));
        }

        // Behavioral voltage sources use the same MNA branch topology as independent V-sources.
        for source in &circuit.behavioral_sources.voltage_sources {
            let np = source.node_pos;
            let nn = source.node_neg;
            let br = circuit.get_branch_matrix_index(source.branch_ordinal);

            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }

            // Linearized behavioral dependency terms on branch equation row.
            for col in source.bound_solution_indices() {
                triplets.push((br - 1, col, 0.0));
            }
        }

        // Behavioral current sources: row coupling from KCL rows to referenced variables.
        for source in &circuit.behavioral_sources.current_sources {
            let np = source.node_pos;
            let nn = source.node_neg;
            let referenced_cols: Vec<usize> = source.bound_solution_indices().collect();
            if np > 0 {
                for &col in &referenced_cols {
                    triplets.push((np - 1, col, 0.0));
                }
            }
            if nn > 0 {
                for &col in &referenced_cols {
                    triplets.push((nn - 1, col, 0.0));
                }
            }
        }

        // A measured frequency response couples its source's output equations
        // to the response's input node.
        for source in &circuit.frequency_responses {
            if source.input == 0 {
                continue;
            }
            let rows = match source.output {
                crate::circuit::BehavioralOutput::Voltage(index) => {
                    let branch = circuit.behavioral_sources.voltage_sources[index].branch_ordinal;
                    [circuit.get_branch_matrix_index(branch), 0]
                }
                crate::circuit::BehavioralOutput::Current(index) => {
                    let current = &circuit.behavioral_sources.current_sources[index];
                    [current.node_pos, current.node_neg]
                }
            };
            for row in rows.into_iter().filter(|&row| row > 0) {
                triplets.push((row - 1, source.input - 1, 0.0));
            }
        }

        // Diode stamps.
        for diode in &circuit.diodes.devices {
            let a = diode.node_anode;
            let c = diode.node_cathode;
            if a > 0 {
                triplets.push((a - 1, a - 1, 0.0));
            }
            if a > 0 && c > 0 {
                triplets.push((a - 1, c - 1, 0.0));
                triplets.push((c - 1, a - 1, 0.0));
            }
            if c > 0 {
                triplets.push((c - 1, c - 1, 0.0));
            }
        }

        // Promoted BJT instances couple terminal and internal nodes. The
        // externalized GP base-collector charge also touches the authored
        // base, outside that intrinsic block, in either representation.
        for bjt in &circuit.bjts.devices {
            if let Some(nodes) = bjt.legacy_external_bc_charge_nodes() {
                for row in nodes {
                    for col in nodes {
                        if row > 0 && col > 0 {
                            triplets.push((row - 1, col - 1, 0.0));
                        }
                    }
                }
            }
            if bjt.mna_promoted() {
                let nodes = bjt.mna_coupling_nodes();
                for &row in &nodes {
                    for &col in &nodes {
                        if row > 0 && col > 0 {
                            triplets.push((row - 1, col - 1, 0.0));
                        }
                    }
                }
                if let Some(branch) = bjt.mna_rbi_branch_matrix_node(circuit.num_nodes()) {
                    for node in [
                        bjt.node_bx,
                        bjt.node_bi,
                        bjt.node_ci,
                        bjt.node_ei,
                        bjt.node_rth,
                    ] {
                        if node != 0 {
                            triplets.push((branch - 1, node - 1, 0.0));
                        }
                    }
                    for node in [bjt.node_bx, bjt.node_bi, bjt.node_rth] {
                        if node != 0 {
                            triplets.push((node - 1, branch - 1, 0.0));
                        }
                    }
                    triplets.push((branch - 1, branch - 1, 0.0));
                }
                continue;
            }
            let c = bjt.node_collector;
            let b = bjt.node_base;
            let e = bjt.node_emitter;
            let s = bjt.node_substrate;
            for &row in &[c, b, e, s] {
                for &col in &[c, b, e, s] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // MOSFET stamps.
        // Include full 4x4 terminal coupling so transient overlap-capacitance
        // companions (Cgs/Cgd/Cgb) can stamp gate-row entries safely.
        for mosfet in &circuit.mosfets.devices {
            let d = mosfet.node_drain;
            let g = mosfet.node_gate;
            let s = mosfet.node_source;
            let b = mosfet.node_bulk;
            for &row in &[d, g, s, b] {
                for &col in &[d, g, s, b] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // Native VDMOS stamps external drain/source, optional internal
        // drain/source/gate nodes, and transconductance columns from the
        // gate.
        for vdmos in &circuit.vdmoses.devices {
            let d = vdmos.drain;
            let g = vdmos.gate;
            let s = vdmos.source;
            let b = vdmos.bulk;
            let di = vdmos.drain_int.unwrap_or(d);
            let dd = vdmos.drain_drift.unwrap_or(di);
            let si = vdmos.source_int.unwrap_or(s);
            let d1p = vdmos.d1_prime.unwrap_or(s);
            let gi = vdmos.gate_prime();
            for &row in &[d, g, s, b, dd, di, si, d1p, gi] {
                for &col in &[d, g, s, b, dd, di, si, d1p, gi] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // Native Xyce memristors couple both terminals and the implicit
        // state unknown. Resistance is a derived store output, not an MNA row.
        for dev in &circuit.xyce_memristors {
            for &row in &[dev.node_pos, dev.node_neg, dev.node_x] {
                for &col in &[dev.node_pos, dev.node_neg, dev.node_x] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // B3SOIDD (BSIMSOI level 56) stamps.
        // 5-terminal SOI device (drain, gate, source, back-gate E, body) plus
        // optional gate-prime/body-contact/self-heating nodes. The DC load
        // couples body/junction/gate-resistance/body-contact/thermal rows and
        // the CAPMOD=3 charge companion couples every terminal, so reserve the
        // full active block.
        for dev in &circuit.b3soi.devices {
            let d = dev.node_drain;
            let ge = dev.node_gate_external;
            let g = dev.node_gate;
            let s = dev.node_source;
            let e = dev.node_e;
            let b = dev.node_body;
            let p = dev.node_p;
            let t = dev.node_temp;
            for &row in &[d, ge, g, s, e, b, p, t] {
                for &col in &[d, ge, g, s, e, b, p, t] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
            reserve_b3soi_ic_constraint_triplets(circuit, &mut triplets, dev.instance_ic());
        }

        // B3SOIFD (BSIMSOI level 55) stamps. FD has no body circuit node (the body
        // is pinned algebraically), so only the 4 active terminals couple. The
        // body slot is included defensively in case a body-contact node is present.
        for dev in &circuit.b3soi_fd.devices {
            let d = dev.node_drain;
            let g = dev.node_gate;
            let s = dev.node_source;
            let e = dev.node_e;
            let b = dev.node_body;
            let t = dev.node_temp;
            for &row in &[d, g, s, e, b, t] {
                for &col in &[d, g, s, e, b, t] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
            reserve_b3soi_ic_constraint_triplets(circuit, &mut triplets, dev.instance_ic());
        }

        // B3SOIPD (BSIMSOI level 57) stamps. Like DD, PD couples the full
        // 5-terminal block (drain, gate, source, back-gate E, body) plus the
        // body-contact `p` node for the nonideal body tie (bodyMod 1).
        for dev in &circuit.b3soi_pd.devices {
            let d = dev.node_drain;
            let g = dev.node_gate;
            let s = dev.node_source;
            let e = dev.node_e;
            let b = dev.node_body;
            let p = dev.node_p;
            let t = dev.node_temp;
            for &row in &[d, g, s, e, b, p, t] {
                for &col in &[d, g, s, e, b, p, t] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
            reserve_b3soi_ic_constraint_triplets(circuit, &mut triplets, dev.instance_ic());
        }

        // BSIM3v3.3 (MOS level 8/49) stamps. The DC load couples the
        // substrate-current rows and the CAPMOD charge companion couples
        // every terminal; NQSMOD=1 adds the hidden charge-deficit row/column.
        // The series RSH resistors are separate linear elements with their
        // own pattern.
        for dev in &circuit.bsim3v3.devices {
            let d = dev.node_drain;
            let g = dev.node_gate;
            let s = dev.node_source;
            let b = dev.node_bulk;
            let q = dev.node_charge_deficit;
            for &row in &[d, g, s, b, q] {
                for &col in &[d, g, s, b, q] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // BSIM4 v4.8 (MOS level 14/54) stamps: reserve the external/prime
        // drain-source terminals, gate, external/body-prime nodes, and the
        // optional RBODY drain/source body nodes. This covers the DC body
        // network, the CAPMOD=0/1/2 charge companion, and the TRNQSMOD=1
        // hidden charge-deficit row/column.
        for dev in &circuit.bsim4v8.devices {
            let de = dev.node_drain_external;
            let d = dev.node_drain;
            let ge = dev.node_gate_external;
            let gm = dev.node_gate_mid;
            let g = dev.node_gate;
            let se = dev.node_source_external;
            let s = dev.node_source;
            let be = dev.node_bulk_external;
            let b = dev.node_bulk;
            let db = dev.node_drain_body;
            let sb = dev.node_source_body;
            let q = dev.node_charge_deficit;
            for &row in &[de, d, ge, gm, g, se, s, be, b, db, sb, q] {
                for &col in &[de, d, ge, gm, g, se, s, be, b, db, sb, q] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // JFET stamps (3-terminal: include full 3x3 topology to support AC capacitances).
        for jfet in &circuit.jfets {
            let d = jfet.drain;
            let g = jfet.gate;
            let s = jfet.source;
            // RI and RF already allocate the two diagonal stamps. Reserve
            // the gate coupling to each separate capacitance node too.
            for (node, terminal) in jfet.gate_charge_nodes().into_iter().zip([s, d]) {
                if node != terminal && node > 0 && g > 0 {
                    triplets.push((node - 1, g - 1, 0.0));
                    triplets.push((g - 1, node - 1, 0.0));
                }
            }
            for &row in &[d, g, s] {
                for &col in &[d, g, s] {
                    if row > 0 && col > 0 {
                        triplets.push((row - 1, col - 1, 0.0));
                    }
                }
            }
        }

        // Switch stamps.
        // Voltage-controlled and current-controlled switches are linearized as:
        //   I = g(control) * V(p,n)
        // so topology must include not only the 2x2 main branch stamp but also
        // control-variable coupling Jacobian columns.
        for sw in &circuit.vswitches {
            let p = sw.node_pos;
            let n = sw.node_neg;
            let cp = sw.ctrl_pos;
            let cn = sw.ctrl_neg;
            if let Some(row) = sw.current_row {
                triplets.push((row - 1, row - 1, 0.));
                for node in [p, n] {
                    if node != 0 {
                        triplets.push((node - 1, row - 1, 0.));
                        triplets.push((row - 1, node - 1, 0.));
                    }
                }
                for control in [sw.ctrl_pos, sw.ctrl_neg] {
                    if control != 0 {
                        triplets.push((row - 1, control - 1, 0.));
                    }
                }
                continue;
            }
            if p > 0 {
                triplets.push((p - 1, p - 1, 0.0));
            }
            if p > 0 && n > 0 {
                triplets.push((p - 1, n - 1, 0.0));
            }
            if n > 0 && p > 0 {
                triplets.push((n - 1, p - 1, 0.0));
            }
            if n > 0 {
                triplets.push((n - 1, n - 1, 0.0));
            }

            // Control coupling (rows p/n, columns cp/cn).
            if p > 0 && cp > 0 {
                triplets.push((p - 1, cp - 1, 0.0));
            }
            if p > 0 && cn > 0 {
                triplets.push((p - 1, cn - 1, 0.0));
            }
            if n > 0 && cp > 0 {
                triplets.push((n - 1, cp - 1, 0.0));
            }
            if n > 0 && cn > 0 {
                triplets.push((n - 1, cn - 1, 0.0));
            }
        }
        for sw in &circuit.iswitches {
            let p = sw.node_pos;
            let n = sw.node_neg;
            if let Some(row) = sw.current_row {
                triplets.push((row - 1, row - 1, 0.));
                for node in [p, n] {
                    if node != 0 {
                        triplets.push((node - 1, row - 1, 0.));
                        triplets.push((row - 1, node - 1, 0.));
                    }
                }
                for control in [sw.ctrl_branch.unwrap_or(0)] {
                    if control != 0 {
                        triplets.push((row - 1, control - 1, 0.));
                    }
                }
                continue;
            }
            if p > 0 {
                triplets.push((p - 1, p - 1, 0.0));
            }
            if p > 0 && n > 0 {
                triplets.push((p - 1, n - 1, 0.0));
            }
            if n > 0 && p > 0 {
                triplets.push((n - 1, p - 1, 0.0));
            }
            if n > 0 {
                triplets.push((n - 1, n - 1, 0.0));
            }

            // Control-branch coupling (rows p/n, column I(control_source)).
            if let Some(cb) = sw.ctrl_branch {
                if p > 0 && cb > 0 {
                    triplets.push((p - 1, cb - 1, 0.0));
                }
                if n > 0 && cb > 0 {
                    triplets.push((n - 1, cb - 1, 0.0));
                }
            }
        }
        for sw in &circuit.generic_switches {
            let p = sw.node_pos;
            let n = sw.node_neg;
            if p > 0 {
                triplets.push((p - 1, p - 1, 0.0));
            }
            if p > 0 && n > 0 {
                triplets.push((p - 1, n - 1, 0.0));
            }
            if n > 0 && p > 0 {
                triplets.push((n - 1, p - 1, 0.0));
            }
            if n > 0 {
                triplets.push((n - 1, n - 1, 0.0));
            }

            // Solution-dependent CONTROL expressions contribute Jacobian
            // columns on the switch's two terminal rows. Reserve every bound
            // node/branch column before the sparse matrix is materialized.
            for column in sw.bound_solution_indices() {
                if p > 0 {
                    triplets.push((p - 1, column, 0.0));
                }
                if n > 0 {
                    triplets.push((n - 1, column, 0.0));
                }
            }
        }

        // Inductor stamps (branch variable like voltage source)
        for i in 0..circuit.inductors.len() {
            let np = circuit.inductors.node_pos[i];
            let nn = circuit.inductors.node_neg[i];
            let br_ordinal = circuit.inductors.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);

            // Same pattern as voltage source: branch row connects to node columns
            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }
            // Branch diagonal for companion model resistance
            triplets.push((br - 1, br - 1, 0.0));
        }

        // Shared Xyce nonlinear Core groups replace each component winding's
        // diagonal companion with a dense constant mutual-charge block.
        // Reserve every branch-row/branch-column pair before freezing the
        // sparse pattern so Newton stamps can install the coupled Jacobian.
        for group in &circuit.xyce_core_groups {
            let first_winding = group.windings.first().map(|winding| winding.inductor_index);
            for winding in &group.windings {
                let index = winding.inductor_index;
                let br = circuit.get_branch_matrix_index(circuit.inductors.branch_indices[index]);
                let np = circuit.inductors.node_pos[index];
                let nn = circuit.inductors.node_neg[index];
                if np > 0 {
                    triplets.push((br - 1, np - 1, 0.0));
                    triplets.push((np - 1, br - 1, 0.0));
                }
                if nn > 0 {
                    triplets.push((br - 1, nn - 1, 0.0));
                    triplets.push((nn - 1, br - 1, 0.0));
                }
            }
            for row_winding in &group.windings {
                let row_index = row_winding.inductor_index;
                let row =
                    circuit.get_branch_matrix_index(circuit.inductors.branch_indices[row_index]);
                // LEVEL=1's adaptive voltage-direction factor is driven by
                // the first winding voltage.  Every branch row therefore
                // needs structural entries to both first-winding node
                // columns, including rows for the remaining windings.
                if let Some(first_index) = first_winding {
                    let first_pos = circuit.inductors.node_pos[first_index];
                    let first_neg = circuit.inductors.node_neg[first_index];
                    if first_pos > 0 {
                        triplets.push((row - 1, first_pos - 1, 0.0));
                    }
                    if first_neg > 0 {
                        triplets.push((row - 1, first_neg - 1, 0.0));
                    }
                }
                for col_winding in &group.windings {
                    let col_index = col_winding.inductor_index;
                    let col = circuit
                        .get_branch_matrix_index(circuit.inductors.branch_indices[col_index]);
                    triplets.push((row - 1, col - 1, 0.0));
                }
            }
        }

        // LEVEL=1 Xyce Core devices carry one private magnetization unknown.
        // Keep these scalar states outside the public branch-ordinal space,
        // but reserve every Jacobian entry used by the coupled DAE rows.
        for binding in &circuit.jiles_atherton_inductors {
            let Some(slot) = binding.hidden_m_slot else {
                continue;
            };
            let hidden = circuit.get_hidden_state_matrix_index(slot);
            let hidden_idx = hidden - 1;
            let hidden_r = circuit.get_hidden_state_matrix_index(
                binding
                    .hidden_r_slot
                    .expect("LEVEL=1 Core must reserve R state"),
            );
            let hidden_r_idx = hidden_r - 1;
            let index = binding.inductor_index;
            let branch = circuit.get_branch_matrix_index(circuit.inductors.branch_indices[index]);
            let branch_idx = branch - 1;
            triplets.push((hidden_idx, hidden_idx, 0.0));
            triplets.push((hidden_idx, hidden_r_idx, 0.0));
            triplets.push((hidden_r_idx, hidden_r_idx, 0.0));
            triplets.push((hidden_idx, branch_idx, 0.0));
            triplets.push((branch_idx, hidden_idx, 0.0));
            triplets.push((hidden_r_idx, branch_idx, 0.0));
            for &node in &[
                circuit.inductors.node_pos[index],
                circuit.inductors.node_neg[index],
            ] {
                if node > 0 {
                    triplets.push((hidden_idx, node - 1, 0.0));
                }
            }
        }
        for group in &circuit.xyce_core_groups {
            let Some(slot) = group.hidden_m_slot else {
                continue;
            };
            let hidden = circuit.get_hidden_state_matrix_index(slot);
            let hidden_idx = hidden - 1;
            let hidden_r = circuit.get_hidden_state_matrix_index(
                group
                    .hidden_r_slot
                    .expect("LEVEL=1 Core group must reserve R state"),
            );
            let hidden_r_idx = hidden_r - 1;
            triplets.push((hidden_idx, hidden_idx, 0.0));
            triplets.push((hidden_idx, hidden_r_idx, 0.0));
            triplets.push((hidden_r_idx, hidden_r_idx, 0.0));
            for winding in &group.windings {
                let index = winding.inductor_index;
                let branch =
                    circuit.get_branch_matrix_index(circuit.inductors.branch_indices[index]);
                let branch_idx = branch - 1;
                triplets.push((hidden_idx, branch_idx, 0.0));
                triplets.push((branch_idx, hidden_idx, 0.0));
                triplets.push((hidden_r_idx, branch_idx, 0.0));
            }
            if let Some(first) = group.windings.first() {
                let index = first.inductor_index;
                for &node in &[
                    circuit.inductors.node_pos[index],
                    circuit.inductors.node_neg[index],
                ] {
                    if node > 0 {
                        triplets.push((hidden_idx, node - 1, 0.0));
                    }
                }
            }
        }

        // A LEVEL=1 Core with C <= CLIM retains Xyce's hidden R equation but
        // has no M unknown.  Reserve the rate diagonal and branch-current
        // columns separately so the sparse matrix can accept that canonical
        // rate-only stamp without fabricating an M equation.
        for binding in &circuit.jiles_atherton_inductors {
            if binding.hidden_m_slot.is_some() {
                continue;
            }
            let Some(rate_slot) = binding.hidden_r_slot else {
                continue;
            };
            let hidden_r = circuit.get_hidden_state_matrix_index(rate_slot);
            let hidden_r_idx = hidden_r - 1;
            let index = binding.inductor_index;
            let branch = circuit.get_branch_matrix_index(circuit.inductors.branch_indices[index]);
            triplets.push((hidden_r_idx, hidden_r_idx, 0.0));
            triplets.push((hidden_r_idx, branch - 1, 0.0));
        }
        for group in &circuit.xyce_core_groups {
            if group.hidden_m_slot.is_some() {
                continue;
            }
            let Some(rate_slot) = group.hidden_r_slot else {
                continue;
            };
            let hidden_r = circuit.get_hidden_state_matrix_index(rate_slot);
            let hidden_r_idx = hidden_r - 1;
            triplets.push((hidden_r_idx, hidden_r_idx, 0.0));
            for winding in &group.windings {
                let index = winding.inductor_index;
                let branch =
                    circuit.get_branch_matrix_index(circuit.inductors.branch_indices[index]);
                triplets.push((hidden_r_idx, branch - 1, 0.0));
            }
        }

        // Coupled inductor pair stamps.
        for binding in &circuit.coupled_inductor_pairs {
            let device = &binding.device;
            let br1 = circuit.get_branch_matrix_index(binding.branch1_ordinal);
            let br2 = circuit.get_branch_matrix_index(binding.branch2_ordinal);

            if device.node1_pos > 0 {
                triplets.push((br1 - 1, device.node1_pos - 1, 0.0));
                triplets.push((device.node1_pos - 1, br1 - 1, 0.0));
            }
            if device.node1_neg > 0 {
                triplets.push((br1 - 1, device.node1_neg - 1, 0.0));
                triplets.push((device.node1_neg - 1, br1 - 1, 0.0));
            }
            if device.node2_pos > 0 {
                triplets.push((br2 - 1, device.node2_pos - 1, 0.0));
                triplets.push((device.node2_pos - 1, br2 - 1, 0.0));
            }
            if device.node2_neg > 0 {
                triplets.push((br2 - 1, device.node2_neg - 1, 0.0));
                triplets.push((device.node2_neg - 1, br2 - 1, 0.0));
            }

            triplets.push((br1 - 1, br1 - 1, 0.0));
            triplets.push((br1 - 1, br2 - 1, 0.0));
            triplets.push((br2 - 1, br1 - 1, 0.0));
            triplets.push((br2 - 1, br2 - 1, 0.0));
        }

        // Multi-winding transformer stamps.
        for binding in &circuit.multi_winding_transformers {
            for (winding_idx, &(pos, neg)) in binding.device.nodes().iter().enumerate() {
                let br = circuit.get_branch_matrix_index(binding.branch_ordinals[winding_idx]);
                if pos > 0 {
                    triplets.push((br - 1, pos - 1, 0.0));
                    triplets.push((pos - 1, br - 1, 0.0));
                }
                if neg > 0 {
                    triplets.push((br - 1, neg - 1, 0.0));
                    triplets.push((neg - 1, br - 1, 0.0));
                }
            }
            for row_idx in 0..binding.branch_ordinals.len() {
                let br_row = circuit.get_branch_matrix_index(binding.branch_ordinals[row_idx]);
                for col_idx in 0..binding.branch_ordinals.len() {
                    let br_col = circuit.get_branch_matrix_index(binding.branch_ordinals[col_idx]);
                    triplets.push((br_row - 1, br_col - 1, 0.0));
                }
            }
        }

        // VCVS stamps (branch variable for output voltage)
        for i in 0..circuit.vcvs.len() {
            let np = circuit.vcvs.node_pos[i];
            let nn = circuit.vcvs.node_neg[i];
            let cp = circuit.vcvs.ctrl_pos[i];
            let cn = circuit.vcvs.ctrl_neg[i];
            let br_ordinal = circuit.vcvs.branch_indices[i];
            let br = circuit.get_branch_matrix_index(br_ordinal);

            // Branch row: connects to output and control nodes
            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }
            if cp > 0 {
                triplets.push((br - 1, cp - 1, 0.0));
            }
            if cn > 0 {
                triplets.push((br - 1, cn - 1, 0.0));
            }
        }

        // VCCS stamps (no branch variable, stamps conductance)
        for i in 0..circuit.vccs.len() {
            let np = circuit.vccs.node_pos[i];
            let nn = circuit.vccs.node_neg[i];
            let cp = circuit.vccs.ctrl_pos[i];
            let cn = circuit.vccs.ctrl_neg[i];

            // VCCS stamps gm from control to output nodes
            if np > 0 && cp > 0 {
                triplets.push((np - 1, cp - 1, 0.0));
            }
            if np > 0 && cn > 0 {
                triplets.push((np - 1, cn - 1, 0.0));
            }
            if nn > 0 && cp > 0 {
                triplets.push((nn - 1, cp - 1, 0.0));
            }
            if nn > 0 && cn > 0 {
                triplets.push((nn - 1, cn - 1, 0.0));
            }
        }

        // CCCS stamps (output node equations depend on controlling branch current)
        for i in 0..circuit.cccs.len() {
            let np = circuit.cccs.node_pos[i];
            let nn = circuit.cccs.node_neg[i];
            let cb_ordinal = circuit.cccs.ctrl_branch[i];
            if cb_ordinal == 0 {
                continue;
            }
            let cb = circuit.get_branch_matrix_index(cb_ordinal);

            if np > 0 {
                triplets.push((np - 1, cb - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((nn - 1, cb - 1, 0.0));
            }
        }

        // CCVS stamps (voltage-source branch equation plus controlling branch coupling)
        for i in 0..circuit.ccvs.len() {
            let np = circuit.ccvs.node_pos[i];
            let nn = circuit.ccvs.node_neg[i];
            let br_ordinal = circuit.ccvs.branch_indices[i];
            let cb_ordinal = circuit.ccvs.ctrl_branch[i];
            if br_ordinal == 0 || cb_ordinal == 0 {
                continue;
            }
            let br = circuit.get_branch_matrix_index(br_ordinal);
            let cb = circuit.get_branch_matrix_index(cb_ordinal);

            if np > 0 {
                triplets.push((br - 1, np - 1, 0.0));
                triplets.push((np - 1, br - 1, 0.0));
            }
            if nn > 0 {
                triplets.push((br - 1, nn - 1, 0.0));
                triplets.push((nn - 1, br - 1, 0.0));
            }
            triplets.push((br - 1, cb - 1, 0.0));
        }

        // Transmission line ports (companion model uses two shunt conductances per line).
        // Dynamic delayed-wave terms are injected on RHS during transient stamping.
        for tl in &circuit.tlines {
            if let Some((br1_ordinal, br2_ordinal)) = tl
                .txl_branch_ordinals()
                .or_else(|| tl.ltra_branch_ordinals())
                .or_else(|| tl.zero_length_branch_ordinals())
                .or_else(|| tl.rg_branch_ordinals())
            {
                let br1 = circuit.get_branch_matrix_index(br1_ordinal);
                let br2 = circuit.get_branch_matrix_index(br2_ordinal);
                Self::stamp_tline_branch_topology(&mut triplets, tl, br1, br2);
                continue;
            }

            if let Some((br1, br2)) = tl.branch_matrix_indices() {
                // Private wave equations for AC. The bias still uses the
                // scalar line's ordinary differential DC series path below.
                Self::stamp_tline_branch_topology(&mut triplets, tl, br1, br2);
            }

            for &(np, nn) in &[(tl.node1_pos, tl.node1_neg), (tl.node2_pos, tl.node2_neg)] {
                if np > 0 {
                    triplets.push((np - 1, np - 1, 0.0));
                }
                if np > 0 && nn > 0 {
                    triplets.push((np - 1, nn - 1, 0.0));
                }
                if nn > 0 && np > 0 {
                    triplets.push((nn - 1, np - 1, 0.0));
                }
                if nn > 0 {
                    triplets.push((nn - 1, nn - 1, 0.0));
                }
            }

            // Cross-port terms of the DC differential series path.
            let p1 = tl.node1_pos;
            let n1 = tl.node1_neg;
            let p2 = tl.node2_pos;
            let n2 = tl.node2_neg;

            for &(r, c) in &[
                (p1, p2),
                (p1, n2),
                (n1, p2),
                (n1, n2),
                (p2, p1),
                (p2, n1),
                (n2, p1),
                (n2, n1),
            ] {
                if r > 0 && c > 0 {
                    triplets.push((r - 1, c - 1, 0.0));
                }
            }
        }

        // N-port KCL columns and branch rows, which every analysis fills.
        for port in &circuit.nports {
            let n = port.ports();
            let zero = vec![num_complex::Complex64::new(0.0, 0.0); n * n];
            circuit.nport_entries(port, &zero, &zero, |row, col, _| {
                triplets.push((row, col, 0.0));
            });
            if let Some(time_domain) = &port.time_domain {
                circuit.nport_realisation_entries(port, time_domain, |row, col, _| {
                    triplets.push((row, col, 0.0));
                });
            }
        }

        for tl in &circuit.coupled_tlines {
            if tl.native_branch_ordinals().is_some() {
                Self::stamp_grounded_cpl_branch_topology(&mut triplets, circuit, tl);
                continue;
            }

            // DC fallback topology: each conductor can short near-to-far in operating point.
            for conductor in 0..tl.conductors() {
                let near = tl.near_nodes[conductor];
                let far = tl.far_nodes[conductor];
                if near > 0 {
                    triplets.push((near - 1, near - 1, 0.0));
                }
                if far > 0 {
                    triplets.push((far - 1, far - 1, 0.0));
                }
                if near > 0 && far > 0 {
                    triplets.push((near - 1, far - 1, 0.0));
                    triplets.push((far - 1, near - 1, 0.0));
                }
            }

            for (nodes, reference) in [(&tl.near_nodes, tl.near_ref), (&tl.far_nodes, tl.far_ref)] {
                for &row in nodes {
                    if row == 0 {
                        continue;
                    }
                    for &col in nodes {
                        if col > 0 {
                            triplets.push((row - 1, col - 1, 0.0));
                        }
                    }
                    if reference > 0 {
                        triplets.push((row - 1, reference - 1, 0.0));
                        triplets.push((reference - 1, row - 1, 0.0));
                    }
                }
                if reference > 0 {
                    triplets.push((reference - 1, reference - 1, 0.0));
                }
            }
        }

        // XSPICE analog output ports:
        // - Voltage outputs reserve branch-equation topology (MNA branch variable)
        // - Current outputs reserve nodal conductance/current topology.
        // Passive inout analog terminals reserve full nodal coupling so
        // code-model deferred stamps can inject conductance terms safely.
        #[inline]
        fn push_current_output_terminal_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            pos: usize,
            neg: usize,
        ) {
            if pos > 0 {
                triplets.push((pos - 1, pos - 1, 0.0));
                if neg > 0 {
                    triplets.push((pos - 1, neg - 1, 0.0));
                }
            }
            if neg > 0 {
                if pos > 0 {
                    triplets.push((neg - 1, pos - 1, 0.0));
                }
                triplets.push((neg - 1, neg - 1, 0.0));
            }
        }

        #[inline]
        fn push_current_control_column(
            triplets: &mut Vec<(usize, usize, Value)>,
            pos: usize,
            neg: usize,
            col: usize,
        ) {
            if pos > 0 {
                triplets.push((pos - 1, col, 0.0));
            }
            if neg > 0 {
                triplets.push((neg - 1, col, 0.0));
            }
        }

        #[inline]
        fn push_current_control_row(
            triplets: &mut Vec<(usize, usize, Value)>,
            row_pos: usize,
            row_neg: usize,
            pos: usize,
            neg: usize,
        ) {
            if row_pos > 0 {
                if pos > 0 {
                    triplets.push((row_pos - 1, pos - 1, 0.0));
                }
                if neg > 0 {
                    triplets.push((row_pos - 1, neg - 1, 0.0));
                }
            }
            if row_neg > 0 {
                if pos > 0 {
                    triplets.push((row_neg - 1, pos - 1, 0.0));
                }
                if neg > 0 {
                    triplets.push((row_neg - 1, neg - 1, 0.0));
                }
            }
        }

        fn push_current_output_control_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            instance: &crate::xspice::XspiceInstance,
            control_port_name: &str,
            control_connection: &crate::xspice::PortConnection,
            pos: usize,
            neg: usize,
        ) {
            match control_connection {
                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                    push_current_control_column(triplets, pos, neg, *node - 1);
                    push_current_control_row(triplets, *node, 0, pos, neg);
                }
                crate::xspice::PortConnection::Differential(ctrl_pos, ctrl_neg)
                | crate::xspice::PortConnection::VoltageOutput {
                    pos: ctrl_pos,
                    neg: ctrl_neg,
                } => {
                    if *ctrl_pos > 0 {
                        push_current_control_column(triplets, pos, neg, *ctrl_pos - 1);
                    }
                    if *ctrl_neg > 0 {
                        push_current_control_column(triplets, pos, neg, *ctrl_neg - 1);
                    }
                    push_current_control_row(triplets, *ctrl_pos, *ctrl_neg, pos, neg);
                }
                crate::xspice::PortConnection::CurrentProbe { branch_ordinal, .. }
                | crate::xspice::PortConnection::BranchCurrent { branch_ordinal }
                | crate::xspice::PortConnection::Hybrid { branch_ordinal, .. } => {
                    let branch = circuit.get_branch_matrix_index(*branch_ordinal);
                    push_current_control_column(triplets, pos, neg, branch - 1);
                    push_current_control_row(triplets, branch, 0, pos, neg);
                }
                crate::xspice::PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    let branch = circuit.get_branch_matrix_index(*branch_ordinal);
                    push_current_control_column(triplets, pos, neg, branch - 1);
                    push_current_control_row(triplets, branch, 0, pos, neg);
                }
                crate::xspice::PortConnection::AnalogVector(nodes) => {
                    for &node in nodes {
                        if node > 0 {
                            push_current_control_column(triplets, pos, neg, node - 1);
                            push_current_control_row(triplets, node, 0, pos, neg);
                        }
                    }
                }
                crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                    for (element_index, element) in elements.iter().enumerate() {
                        if let Some(branch_ordinal) =
                            instance.branch_vector_control_ordinal(control_port_name, element_index)
                        {
                            let branch = circuit.get_branch_matrix_index(branch_ordinal);
                            push_current_control_column(triplets, pos, neg, branch - 1);
                            push_current_control_row(triplets, branch, 0, pos, neg);
                            continue;
                        }
                        if let Some((ctrl_pos, ctrl_neg)) = element.voltage_control_nodes() {
                            if ctrl_pos > 0 {
                                push_current_control_column(triplets, pos, neg, ctrl_pos - 1);
                            }
                            if ctrl_neg > 0 {
                                push_current_control_column(triplets, pos, neg, ctrl_neg - 1);
                            }
                            push_current_control_row(triplets, ctrl_pos, ctrl_neg, pos, neg);
                        }
                    }
                }
                _ => {}
            }
        }

        fn push_current_output_controls(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            instance: &crate::xspice::XspiceInstance,
            ports: &[crate::xspice::PortSpec],
            pos: usize,
            neg: usize,
        ) {
            for (control_idx, control_port) in ports.iter().enumerate() {
                if !matches!(
                    control_port.direction,
                    crate::xspice::PortDirection::In | crate::xspice::PortDirection::InOut
                ) || !control_port.default_type.is_analog()
                {
                    continue;
                }
                let Some(control_connection) = instance.connections().get(control_idx) else {
                    continue;
                };
                push_current_output_control_topology(
                    triplets,
                    circuit,
                    instance,
                    &control_port.name,
                    control_connection,
                    pos,
                    neg,
                );
            }
        }

        fn push_current_output_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            instance: &crate::xspice::XspiceInstance,
            ports: &[crate::xspice::PortSpec],
            pos: usize,
            neg: usize,
        ) {
            push_current_output_terminal_topology(triplets, pos, neg);
            push_current_output_controls(triplets, circuit, instance, ports, pos, neg);
        }

        fn push_current_probe_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            pos: usize,
            neg: usize,
            branch_ordinal: usize,
        ) {
            let branch = circuit.get_branch_matrix_index(branch_ordinal);
            let branch_idx = branch - 1;
            if pos > 0 {
                triplets.push((branch_idx, pos - 1, 0.0));
                triplets.push((pos - 1, branch_idx, 0.0));
            }
            if neg > 0 {
                triplets.push((branch_idx, neg - 1, 0.0));
                triplets.push((neg - 1, branch_idx, 0.0));
            }
        }

        fn push_voltage_output_control_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            instance: &crate::xspice::XspiceInstance,
            control_port_name: &str,
            control_connection: &crate::xspice::PortConnection,
            br_idx: usize,
        ) {
            match control_connection {
                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                    triplets.push((br_idx, *node - 1, 0.0));
                }
                crate::xspice::PortConnection::Differential(pos, neg)
                | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                    if *pos > 0 {
                        triplets.push((br_idx, *pos - 1, 0.0));
                    }
                    if *neg > 0 {
                        triplets.push((br_idx, *neg - 1, 0.0));
                    }
                }
                crate::xspice::PortConnection::CurrentProbe { branch_ordinal, .. }
                | crate::xspice::PortConnection::BranchCurrent { branch_ordinal }
                | crate::xspice::PortConnection::Hybrid { branch_ordinal, .. } => {
                    let branch = circuit.get_branch_matrix_index(*branch_ordinal);
                    triplets.push((br_idx, branch - 1, 0.0));
                }
                crate::xspice::PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    let branch = circuit.get_branch_matrix_index(*branch_ordinal);
                    triplets.push((br_idx, branch - 1, 0.0));
                }
                crate::xspice::PortConnection::AnalogVector(nodes) => {
                    for &node in nodes {
                        if node > 0 {
                            triplets.push((br_idx, node - 1, 0.0));
                        }
                    }
                }
                crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                    for (element_index, element) in elements.iter().enumerate() {
                        if let Some(branch_ordinal) =
                            instance.branch_vector_control_ordinal(control_port_name, element_index)
                        {
                            let branch = circuit.get_branch_matrix_index(branch_ordinal);
                            triplets.push((br_idx, branch - 1, 0.0));
                            continue;
                        }
                        if let Some((pos, neg)) = element.voltage_control_nodes() {
                            if pos > 0 {
                                triplets.push((br_idx, pos - 1, 0.0));
                            }
                            if neg > 0 {
                                triplets.push((br_idx, neg - 1, 0.0));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        fn push_voltage_output_branch_topology(
            triplets: &mut Vec<(usize, usize, Value)>,
            circuit: &CircuitData,
            instance: &crate::xspice::XspiceInstance,
            ports: &[crate::xspice::PortSpec],
            branch_ordinal: usize,
            pos: usize,
            neg: usize,
        ) {
            let br = circuit.get_branch_matrix_index(branch_ordinal);
            let br_idx = br - 1;
            if pos > 0 {
                triplets.push((br_idx, pos - 1, 0.0));
                triplets.push((pos - 1, br_idx, 0.0));
            }
            if neg > 0 {
                triplets.push((br_idx, neg - 1, 0.0));
                triplets.push((neg - 1, br_idx, 0.0));
            }

            for (control_idx, control_port) in ports.iter().enumerate() {
                if !matches!(
                    control_port.direction,
                    crate::xspice::PortDirection::In | crate::xspice::PortDirection::InOut
                ) || !control_port.default_type.is_analog()
                {
                    continue;
                }
                let Some(control_connection) = instance.connections().get(control_idx) else {
                    continue;
                };
                push_voltage_output_control_topology(
                    triplets,
                    circuit,
                    instance,
                    &control_port.name,
                    control_connection,
                    br_idx,
                );
            }
        }

        for instance in &circuit.xspice_instances {
            let ports = instance.ports();
            let mut inout_analog_nodes: Vec<usize> = Vec::new();
            for (pos, neg, branch_ordinal) in instance.current_probe_branches() {
                push_current_probe_topology(&mut triplets, circuit, pos, neg, branch_ordinal);
            }
            for (port_idx, connection) in instance.connections().iter().enumerate() {
                let Some(port) = ports.get(port_idx) else {
                    continue;
                };

                if port.direction == crate::xspice::PortDirection::InOut {
                    let reserve_control_columns = matches!(
                        port.default_type,
                        crate::xspice::PortType::Conductance
                            | crate::xspice::PortType::DifferentialConductance
                    );
                    match connection {
                        crate::xspice::PortConnection::Analog(node) => {
                            if *node > 0 {
                                inout_analog_nodes.push(*node);
                            }
                            if reserve_control_columns {
                                push_current_output_controls(
                                    &mut triplets,
                                    circuit,
                                    instance,
                                    ports,
                                    *node,
                                    0,
                                );
                            }
                        }
                        crate::xspice::PortConnection::Differential(pos, neg)
                        | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                            if *pos > 0 {
                                inout_analog_nodes.push(*pos);
                            }
                            if *neg > 0 {
                                inout_analog_nodes.push(*neg);
                            }
                            if reserve_control_columns {
                                push_current_output_controls(
                                    &mut triplets,
                                    circuit,
                                    instance,
                                    ports,
                                    *pos,
                                    *neg,
                                );
                            }
                        }
                        crate::xspice::PortConnection::Hybrid { pos, neg, .. } => {
                            if *pos > 0 {
                                inout_analog_nodes.push(*pos);
                            }
                            if *neg > 0 {
                                inout_analog_nodes.push(*neg);
                            }
                            if let Some(branch_ordinal) = instance.branch_ordinal_at(port_idx) {
                                push_voltage_output_branch_topology(
                                    &mut triplets,
                                    circuit,
                                    instance,
                                    ports,
                                    branch_ordinal,
                                    *pos,
                                    *neg,
                                );
                            }
                        }
                        crate::xspice::PortConnection::AnalogVector(nodes) => {
                            for &node in nodes {
                                if node > 0 {
                                    inout_analog_nodes.push(node);
                                }
                                if reserve_control_columns {
                                    push_current_output_controls(
                                        &mut triplets,
                                        circuit,
                                        instance,
                                        ports,
                                        node,
                                        0,
                                    );
                                }
                            }
                        }
                        crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                            for element in elements {
                                match element {
                                    crate::xspice::AnalogInputConnection::Node(node) => {
                                        if *node > 0 {
                                            inout_analog_nodes.push(*node);
                                        }
                                        if reserve_control_columns {
                                            push_current_output_controls(
                                                &mut triplets,
                                                circuit,
                                                instance,
                                                ports,
                                                *node,
                                                0,
                                            );
                                        }
                                    }
                                    crate::xspice::AnalogInputConnection::Differential(
                                        pos,
                                        neg,
                                    )
                                    | crate::xspice::AnalogInputConnection::VoltageOutput {
                                        pos,
                                        neg,
                                    }
                                    | crate::xspice::AnalogInputConnection::CurrentOutput {
                                        pos,
                                        neg,
                                    }
                                    | crate::xspice::AnalogInputConnection::Hybrid {
                                        pos,
                                        neg,
                                        ..
                                    } => {
                                        if *pos > 0 {
                                            inout_analog_nodes.push(*pos);
                                        }
                                        if *neg > 0 {
                                            inout_analog_nodes.push(*neg);
                                        }
                                        if reserve_control_columns {
                                            push_current_output_controls(
                                                &mut triplets,
                                                circuit,
                                                instance,
                                                ports,
                                                *pos,
                                                *neg,
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if port.direction != crate::xspice::PortDirection::Out {
                    continue;
                }

                let mut push_output = |kind, nodes: Option<(usize, usize)>, branch| {
                    let Some((pos, neg)) = nodes else {
                        return;
                    };
                    match kind {
                        crate::xspice::PortType::Voltage
                        | crate::xspice::PortType::DifferentialVoltage
                        | crate::xspice::PortType::Hybrid
                        | crate::xspice::PortType::DifferentialHybrid => {
                            if let Some(branch) = branch {
                                push_voltage_output_branch_topology(
                                    &mut triplets,
                                    circuit,
                                    instance,
                                    ports,
                                    branch,
                                    pos,
                                    neg,
                                );
                            }
                        }
                        crate::xspice::PortType::Current
                        | crate::xspice::PortType::DifferentialCurrent
                        | crate::xspice::PortType::Conductance
                        | crate::xspice::PortType::DifferentialConductance => {
                            push_current_output_topology(
                                &mut triplets,
                                circuit,
                                instance,
                                ports,
                                pos,
                                neg,
                            );
                        }
                        _ => {}
                    }
                };
                match connection {
                    crate::xspice::PortConnection::AnalogVector(nodes) => {
                        for (index, node) in nodes.iter().enumerate() {
                            push_output(
                                port.default_type,
                                Some((*node, 0)),
                                instance.branch_vector_output_ordinal(port_idx, index),
                            );
                        }
                    }
                    crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                        for (index, element) in elements.iter().enumerate() {
                            push_output(
                                element.output_type(port.default_type),
                                element.output_nodes(),
                                instance.branch_vector_output_ordinal(port_idx, index),
                            );
                        }
                    }
                    _ => push_output(
                        connection.output_type(port.default_type),
                        connection.output_nodes(),
                        instance.branch_ordinal_at(port_idx),
                    ),
                }
            }

            // A model with a finite-impedance port stamps its own
            // conductances, and may load its inputs against one another as
            // well: a Xyce DIG device puts each input's RLOAD and CLOAD
            // between the input and its reference rail, which is a node of
            // its own when DGND or a Y-device's VREF node is not ground.
            // Reserve full coupling among its node terminals, as a Verilog-A
            // device reserves among its nodes.
            let stamps_own_conductances = ports.iter().any(|port| {
                port.direction == crate::xspice::PortDirection::InOut
                    && matches!(
                        port.default_type,
                        crate::xspice::PortType::Conductance
                            | crate::xspice::PortType::DifferentialConductance
                    )
            });
            if stamps_own_conductances {
                for (port, connection) in ports.iter().zip(instance.connections()) {
                    if port.direction != crate::xspice::PortDirection::In
                        || !port.default_type.is_analog()
                    {
                        continue;
                    }
                    let mut push = |node: usize| {
                        if node > 0 {
                            inout_analog_nodes.push(node);
                        }
                    };
                    match connection {
                        crate::xspice::PortConnection::Analog(node) => push(*node),
                        crate::xspice::PortConnection::Differential(pos, neg)
                        | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                            push(*pos);
                            push(*neg);
                        }
                        crate::xspice::PortConnection::AnalogVector(nodes) => {
                            nodes.iter().copied().for_each(push);
                        }
                        crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                            for (pos, neg) in elements
                                .iter()
                                .filter_map(|element| element.voltage_control_nodes())
                            {
                                push(pos);
                                push(neg);
                            }
                        }
                        _ => {}
                    }
                }
            }
            inout_analog_nodes.sort_unstable();
            inout_analog_nodes.dedup();
            for &row in &inout_analog_nodes {
                for &col in &inout_analog_nodes {
                    triplets.push((row - 1, col - 1, 0.0));
                }
            }
        }

        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices().iter() {
            // Build a conservative matrix topology for this Verilog-A device:
            // full coupling among all external and internal nodes used by the
            // instance. This guarantees all Jacobian stamp locations exist.
            let mut device_nodes: Vec<usize> = Vec::new();
            for term in 0..device.num_terminals() {
                let node = device.node_for_terminal(term);
                if node > 0 {
                    device_nodes.push(node);
                }
            }
            for idx in 0..device.num_internal_nodes() {
                if let Some(node) = device.internal_node_index(idx)
                    && node > 0
                {
                    device_nodes.push(node);
                }
            }
            // Branch-current unknowns of potential contributions couple to
            // the same block (structural +-1 stamps plus dE/dx entries)
            for idx in 0..device.num_branch_unknowns() {
                if let Some(node) = device.branch_current_index(idx)
                    && node > 0
                {
                    device_nodes.push(node);
                }
            }
            device_nodes.sort_unstable();
            device_nodes.dedup();

            for &row in &device_nodes {
                for &col in &device_nodes {
                    triplets.push((row - 1, col - 1, 0.0));
                }
            }
        }

        // A mixed Verilog-AMS module contributes the same conservative dense
        // block, spanning its analog terminals together with the nodes its D/A
        // bridges drive. The bridges are part of the block rather than a set of
        // isolated diagonals because a bridge referred to a node other than
        // ground couples its two nodes, and because the module's own terminals
        // and its bridges can be the same nodes.
        #[cfg(feature = "veriloga")]
        for device_nodes in circuit.mixed_signal_coupled_nodes() {
            for &row in &device_nodes {
                for &col in &device_nodes {
                    triplets.push((row - 1, col - 1, 0.0));
                }
            }
        }

        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            let mut device_nodes: Vec<usize> = device
                .nodes
                .iter()
                .copied()
                .filter(|node| *node > 0)
                .collect();
            device_nodes.extend(
                device
                    .branches
                    .iter()
                    .copied()
                    .filter(|branch| *branch > 0)
                    .map(|branch| circuit.get_branch_matrix_index(branch)),
            );
            device_nodes.sort_unstable();
            device_nodes.dedup();

            for &row in &device_nodes {
                for &col in &device_nodes {
                    triplets.push((row - 1, col - 1, 0.0));
                }
            }
        }

        // Add diagonal entries to ensure structure
        for i in 0..size {
            triplets.push((i, i, 1e-12)); // GMIN for numerical stability
        }

        let environment_backend_is_explicit =
            std::env::var("RSPICE_SOLVER").ok().is_some_and(|value| {
                value.eq_ignore_ascii_case("auto")
                    || value.eq_ignore_ascii_case("klu")
                    || value.eq_ignore_ascii_case("faer")
            });
        let configured_backend_is_explicit = self.config.matrix_solver.is_some();
        Self::reserve_floating_startup_groups(circuit, size, &mut triplets);
        triplets.extend(extra_pattern.iter().map(|&(row, col)| (row, col, 0.0)));
        let mut solver_options = SolverOptions::from_env();
        if let Some(backend) = self.config.matrix_solver {
            solver_options.real_backend = backend;
        }
        solver_options.pivot_tolerance = self.config.matrix_pivot_tolerance;
        solver_options.absolute_pivot_tolerance = self.config.matrix_absolute_pivot_tolerance;
        apply_matrix_policy(
            self.config.resolved_numerical_policy().matrix,
            size,
            configured_backend_is_explicit || environment_backend_is_explicit,
            &mut solver_options,
        );
        let mut matrix =
            StaticMatrix::from_triplets_with_options(size, size, &triplets, solver_options)
                .map_err(SimulationError::Solver)?;
        matrix.set_team(self.solve_team());
        Ok(matrix)
    }

    /// An operating point that holds a floating `.IC` or `.NODESET` group
    /// folds each held node's row into the one row that keeps the group's
    /// current balance, and ties the held node to it
    /// (`Engine::apply_node_voltage_constraints_at`). Which row keeps the sum
    /// depends on where branch currents land, so every row of a group holds
    /// every column any of them does.
    fn reserve_floating_startup_groups(
        circuit: &CircuitData,
        size: usize,
        triplets: &mut Vec<(usize, usize, Value)>,
    ) {
        let explicit = &circuit.floating_startup_groups;
        let mut holds = Self::floating_capacitor_holds(circuit);
        let mut merged = Vec::new();
        if !holds.is_empty() {
            // A held capacitor can join two existing .IC groups.
            for group in explicit {
                holds.extend(group[1..].iter().map(|&node| {
                    super::core::StartupVoltageConstraint {
                        positive: node,
                        negative: group[0],
                        voltage: 0.,
                    }
                }));
            }
            Self::visit_startup_components(&holds, |component| {
                merged.push(component.iter().map(|&(node, _)| node).collect());
            });
        }
        let groups = if merged.is_empty() { explicit } else { &merged };
        if groups.is_empty() {
            return;
        }
        let mut group_of_row = std::collections::HashMap::new();
        let mut columns = Vec::with_capacity(groups.len());
        for (group, nodes) in groups.iter().enumerate() {
            let rows: Vec<usize> = nodes
                .iter()
                .filter(|&&node| node > 0 && node <= size)
                .map(|&node| node - 1)
                .collect();
            for &row in &rows {
                group_of_row.insert(row, group);
            }
            columns.push(rows);
        }
        for &(row, col, _) in triplets.iter() {
            if let Some(&group) = group_of_row.get(&row) {
                columns[group].push(col);
            }
        }
        for (nodes, columns) in groups.iter().zip(&mut columns) {
            columns.sort_unstable();
            columns.dedup();
            for row in nodes.iter().filter(|&&node| node > 0 && node <= size) {
                // Implicit-only groups are always applied in full. Reserving
                // the sum in the first row makes it the keeper even if a
                // branch current lands on another row. A long series stack
                // then needs one tie per other node, not a dense block.
                if explicit.is_empty() && *row != nodes[0] {
                    triplets.push((row - 1, nodes[0] - 1, 0.0));
                    continue;
                }
                triplets.extend(columns.iter().map(|&col| (row - 1, col, 0.0)));
            }
        }
    }

    #[inline]
    fn stamp_grounded_cpl_branch_topology(
        triplets: &mut Vec<(usize, usize, Value)>,
        circuit: &CircuitData,
        tl: &crate::device::CoupledTransmissionLine,
    ) {
        let Some(branches) = tl.native_branch_ordinals() else {
            return;
        };

        for conductor in 0..tl.conductors() {
            let Some((b1_ordinal, b2_ordinal)) = branches.conductor(conductor) else {
                continue;
            };
            let b1 = circuit.get_branch_matrix_index(b1_ordinal);
            let b2 = circuit.get_branch_matrix_index(b2_ordinal);
            let near = tl.near_nodes[conductor];
            let far = tl.far_nodes[conductor];

            // KCL rows: ngspice CPL setup allocates one branch current per
            // conductor at each end, connected only to that conductor's node.
            if near > 0 {
                triplets.push((near - 1, b1 - 1, 0.0));
            }
            if far > 0 {
                triplets.push((far - 1, b2 - 1, 0.0));
            }

            // Branch-current equations: reserve the full h1/h2/h3 convolution
            // row shape from ngspice cplload.c for every conductor pair.
            for peer in 0..tl.conductors() {
                let Some((peer_b1_ordinal, peer_b2_ordinal)) = branches.conductor(peer) else {
                    continue;
                };
                let peer_b1 = circuit.get_branch_matrix_index(peer_b1_ordinal);
                let peer_b2 = circuit.get_branch_matrix_index(peer_b2_ordinal);
                let peer_near = tl.near_nodes[peer];
                let peer_far = tl.far_nodes[peer];

                if peer_near > 0 {
                    triplets.push((b1 - 1, peer_near - 1, 0.0));
                    triplets.push((b2 - 1, peer_near - 1, 0.0));
                }
                if peer_far > 0 {
                    triplets.push((b1 - 1, peer_far - 1, 0.0));
                    triplets.push((b2 - 1, peer_far - 1, 0.0));
                }
                triplets.push((b1 - 1, peer_b2 - 1, 0.0));
                triplets.push((b2 - 1, peer_b1 - 1, 0.0));
            }
            triplets.push((b1 - 1, b1 - 1, 0.0));
            triplets.push((b2 - 1, b2 - 1, 0.0));
        }
    }
}

fn reserve_b3soi_ic_constraint_triplets(
    circuit: &CircuitData,
    triplets: &mut Vec<(usize, usize, Value)>,
    instance_ic: &B3SoiInstanceIc,
) {
    for constraint in instance_ic.constraints().iter().flatten().copied() {
        let branch = circuit.get_branch_matrix_index(constraint.branch_ordinal());

        if constraint.node_pos > 0 {
            triplets.push((branch - 1, constraint.node_pos - 1, 0.0));
            triplets.push((constraint.node_pos - 1, branch - 1, 0.0));
        }
        if constraint.node_neg > 0 {
            triplets.push((branch - 1, constraint.node_neg - 1, 0.0));
            triplets.push((constraint.node_neg - 1, branch - 1, 0.0));
        }

        // Non-operating-point stamps isolate the internal branch with an
        // identity equation, so the diagonal must exist in the static pattern.
        triplets.push((branch - 1, branch - 1, 0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dc_triplet_couplings_do_not_duplicate_winding_equations() {
        let netlist = crate::netlist::Netlist::parse(
            "DC mutual flux stamp\nV1 a 0 2\nL1 a n1 2\nR1 n1 0 4\nL2 n2 a 8\nR2 n2 0 16\nL3 a n3 0.5\nR3 n3 0 32\nK12 L1 L2 0.25\nK23 L2 L3 0.125\nK13 L1 L3 0.125\n.end\n"
        ).unwrap();
        let circuit = Engine::default().build_circuit(&netlist).unwrap();
        let mut triplets = circuit.create_matrix();
        let mut rhs = circuit.create_rhs();
        circuit.stamp_dc(&mut triplets, &mut rhs);
        let entry = |row, col| {
            triplets
                .entries()
                .filter(|&(r, c, _)| r == row && c == col)
                .map(|(_, _, value)| value)
                .sum::<Value>()
        };
        for index in 0..3 {
            let row = circuit.num_nodes() + circuit.inductors.branch_indices[index] - 1;
            for (node, sign) in [
                (circuit.inductors.node_pos[index], 1.0),
                (circuit.inductors.node_neg[index], -1.0),
            ] {
                if node != 0 {
                    assert_eq!(entry(row, node - 1), sign, "winding {index} KVL");
                    assert_eq!(entry(node - 1, row), sign, "winding {index} KCL");
                }
            }
        }
        let entries: Vec<_> = triplets.entries().collect();
        let mut matrix =
            StaticMatrix::from_triplets(triplets.nrows(), triplets.ncols(), &entries).unwrap();
        let mut solution = Vec::new();
        matrix.solve_into(&rhs, &mut solution).unwrap();
        for &voltage in &solution[..circuit.num_nodes()] {
            assert!((voltage - 2.0).abs() < 2e-14);
        }
        for (index, expected) in [0.5, -0.125, 0.0625].into_iter().enumerate() {
            let row = circuit.num_nodes() + circuit.inductors.branch_indices[index] - 1;
            assert!((solution[row] - expected).abs() < 2e-14);
        }
        assert!((solution[circuit.num_nodes()] + 0.6875).abs() < 2e-14);
    }

    #[test]
    fn dc_triplet_voltage_sources_preserve_branch_offsets_and_orientation() {
        for reversed_first in [false, true] {
            for reversed_second in [false, true] {
                let first = if reversed_first {
                    "V1 0 a -2"
                } else {
                    "V1 a 0 2"
                };
                let second = if reversed_second {
                    "V2 c b -3"
                } else {
                    "V2 b c 3"
                };
                let netlist = crate::netlist::Netlist::parse(&format!(
                    "DC triplet voltage branches\n{first}\n{second}\nR1 a b 4\nR2 c 0 8\nR3 b 0 16\n.end\n"
                )).unwrap();
                let engine = Engine::default();
                let mut circuit = engine.build_circuit(&netlist).unwrap();
                let mut triplets = circuit.create_matrix();
                let mut rhs = circuit.create_rhs();
                circuit.stamp_dc(&mut triplets, &mut rhs);
                let mut direct = engine.build_matrix(&circuit).unwrap();
                circuit.link_indices(&direct);
                // Topology construction seeds diagonals; real assemblies
                // clear those values before stamping the physical equations.
                direct.clear_values();
                let mut direct_rhs = circuit.create_rhs();
                circuit.stamp_dc_direct(&mut direct, &mut direct_rhs);
                assert_eq!(rhs, direct_rhs);
                assert_eq!(&rhs[..circuit.num_nodes()], &[0.0; 3]);
                assert_eq!(rhs[3], if reversed_first { -2.0 } else { 2.0 });
                assert_eq!(rhs[4], if reversed_second { -3.0 } else { 3.0 });
                let positions: Vec<_> = direct.stored_positions().collect();
                for ((row, col), &expected) in positions.into_iter().zip(direct.values_mut().iter())
                {
                    let actual: Value = triplets
                        .entries()
                        .filter(|&(r, c, _)| r == row && c == col)
                        .map(|(_, _, value)| value)
                        .sum();
                    assert_eq!(actual, expected, "entry ({row}, {col})");
                }
                let entries: Vec<_> = triplets.entries().collect();
                let mut matrix =
                    StaticMatrix::from_triplets(triplets.nrows(), triplets.ncols(), &entries)
                        .unwrap();
                let mut solution = Vec::new();
                matrix.solve_into(&rhs, &mut solution).unwrap();
                for (name, expected) in [("a", 2.0), ("b", 2.0), ("c", -1.0)] {
                    let actual = solution[circuit.get_node_by_name(name).unwrap() - 1];
                    assert!(
                        (actual - expected).abs() < 2e-14,
                        "{name}: {actual} vs {expected}"
                    );
                }
                assert!(solution[3].abs() < 2e-14);
                assert!((solution[4] - if reversed_second { 0.125 } else { -0.125 }).abs() < 2e-14);
            }
        }
    }

    #[test]
    fn xyce_profile_configures_the_serial_amesos_klu_compatibility_policy() {
        let mut options = SolverOptions::default();

        apply_matrix_policy(MatrixPolicy::AmesosKlu, 2, false, &mut options);

        assert_eq!(options.real_backend, RealSolverBackend::Klu);
        assert_eq!(
            options.numeric_factorization,
            NumericFactorizationPolicy::FreshPivotSelection
        );
        assert_eq!(
            options.factorization_division,
            DivisionPolicy::DirectDivision
        );
        assert_eq!(options.diagonal_solve, DivisionPolicy::DirectDivision);
        assert_eq!(
            options.circuit_lu_orientation,
            CircuitLuOrientation::AmesosRowCrs
        );
        assert_eq!(
            options.circuit_lu_row_scaling,
            CircuitLuRowScaling::Disabled
        );
        assert_eq!(
            options.circuit_lu_robustness,
            CircuitLuRobustness::BackendFaithful
        );
    }

    #[test]
    fn native_profile_preserves_the_optimized_matrix_policy() {
        let mut options = SolverOptions::default();
        let expected = options;

        apply_matrix_policy(MatrixPolicy::Native, 2, false, &mut options);

        assert_eq!(options, expected);
    }

    #[test]
    fn xyce_profile_preserves_an_explicit_backend_override() {
        for backend in [RealSolverBackend::Faer, RealSolverBackend::Auto] {
            let mut options = SolverOptions {
                real_backend: backend,
                ..SolverOptions::default()
            };

            apply_matrix_policy(MatrixPolicy::AmesosKlu, 2, true, &mut options);

            assert_eq!(options.real_backend, backend);
            assert_eq!(
                options.numeric_factorization,
                NumericFactorizationPolicy::FreshPivotSelection
            );
            assert_eq!(
                options.factorization_division,
                DivisionPolicy::DirectDivision
            );
            assert_eq!(options.diagonal_solve, DivisionPolicy::DirectDivision);
            assert_eq!(
                options.circuit_lu_orientation,
                CircuitLuOrientation::AmesosRowCrs
            );
            assert_eq!(
                options.circuit_lu_row_scaling,
                CircuitLuRowScaling::Disabled
            );
            assert_eq!(
                options.circuit_lu_robustness,
                CircuitLuRobustness::BackendFaithful
            );
        }
    }

    #[test]
    fn xyce_profile_matches_simple_solver_arithmetic_for_one_unknown() {
        let mut options = SolverOptions::default();

        apply_matrix_policy(MatrixPolicy::AmesosKlu, 1, false, &mut options);

        assert_eq!(options.real_backend, RealSolverBackend::Klu);
        assert_eq!(
            options.numeric_factorization,
            NumericFactorizationPolicy::FreshPivotSelection
        );
        assert_eq!(
            options.factorization_division,
            DivisionPolicy::ReciprocalMultiplication
        );
        assert_eq!(
            options.diagonal_solve,
            DivisionPolicy::ReciprocalMultiplication
        );
        assert_eq!(options.circuit_lu_orientation, CircuitLuOrientation::Native);
        assert_eq!(
            options.circuit_lu_row_scaling,
            CircuitLuRowScaling::Disabled
        );
        assert_eq!(
            options.circuit_lu_robustness,
            CircuitLuRobustness::BackendFaithful
        );

        let mut matrix = StaticMatrix::from_triplets_with_options(1, 1, &[(0, 0, 3.0)], options)
            .expect("build one-unknown Xyce matrix");
        let mut solution = Vec::new();
        matrix
            .solve_into(&[5.0], &mut solution)
            .expect("solve one-unknown Xyce matrix");
        let simple_solver_value = (1.0_f64 / 3.0) * 5.0;
        assert_ne!(simple_solver_value.to_bits(), (5.0_f64 / 3.0).to_bits());
        assert_eq!(solution[0].to_bits(), simple_solver_value.to_bits());
    }
}
