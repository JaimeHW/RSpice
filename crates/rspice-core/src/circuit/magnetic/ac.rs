//! Shared small-signal winding stamps for Xyce magnetic cores.

use crate::circuit::{CircuitData, XyceCoreWindingBinding};
use crate::device::passive::JilesAthertonInductor;
use crate::solver::{ComplexMatrix, SolverError};
use crate::{NodeId, Value};

impl CircuitData {
    pub(crate) fn xyce_core_owns_inductor(&self, index: usize) -> bool {
        self.jiles_atherton_inductors
            .iter()
            .any(|binding| binding.inductor_index == index && binding.device.is_xyce_core())
            || self.xyce_core_groups.iter().any(|group| {
                group.device.is_xyce_core()
                    && group
                        .windings
                        .iter()
                        .any(|winding| winding.inductor_index == index)
            })
    }

    pub(crate) fn xyce_core_owns_mutual_pair(&self, first: NodeId, second: NodeId) -> bool {
        self.xyce_core_groups.iter().any(|group| {
            group.device.is_xyce_core()
                && [first, second].iter().all(|branch| {
                    group.windings.iter().any(|winding| {
                        self.inductors.branch_indices[winding.inductor_index] == *branch
                    })
                })
        })
    }

    pub(crate) fn stamp_xyce_core_small_signal(
        &self,
        matrix: &mut ComplexMatrix,
        operating_point: &[Value],
        omega: Value,
    ) -> Result<(), SolverError> {
        for binding in &self.jiles_atherton_inductors {
            if binding.device.is_xyce_core() {
                let winding = XyceCoreWindingBinding {
                    inductor_index: binding.inductor_index,
                    turns: binding.device.n_turns_for_xyce_core(),
                };
                self.stamp_xyce_core_windings(
                    matrix,
                    operating_point,
                    omega,
                    &binding.device,
                    &[winding],
                    [binding.hidden_m_slot, binding.hidden_r_slot],
                )?;
            }
        }
        for group in &self.xyce_core_groups {
            if group.device.is_xyce_core() {
                self.stamp_xyce_core_windings(
                    matrix,
                    operating_point,
                    omega,
                    &group.device,
                    &group.windings,
                    [group.hidden_m_slot, group.hidden_r_slot],
                )?;
            }
        }
        Ok(())
    }

    fn stamp_xyce_core_windings(
        &self,
        matrix: &mut ComplexMatrix,
        operating_point: &[Value],
        omega: Value,
        device: &JilesAthertonInductor,
        windings: &[XyceCoreWindingBinding],
        hidden_slots: [Option<usize>; 2],
    ) -> Result<(), SolverError> {
        let invalid = || {
            SolverError::InvalidCircuit(format!(
                "Xyce LEVEL={} core '{}' has an undefined or unconverged DC material tangent or nonfinite small-signal coefficient",
                if device.is_xyce_core_level2() { 2 } else { 1 },
                device.name(),
            ))
        };
        let mut ampere_turns = 0.0;
        for winding in windings {
            let ordinal = self.inductors.branch_indices[winding.inductor_index];
            let branch = self.get_branch_matrix_index(ordinal) - 1;
            ampere_turns += winding.turns * operating_point.get(branch).ok_or_else(invalid)?;
        }
        let happ = device.xyce_core_happ_from_ampere_turns(ampere_turns);
        let mid = device.xyce_core_dc_mid(happ).ok_or_else(invalid)?;
        // The reduced AC winding law eliminates LEVEL=1's transient M/R
        // equations. Keep their reserved slots nonsingular without adding
        // poles or a shunt to the electrical network.
        for slot in hidden_slots.into_iter().flatten() {
            let index = self.get_hidden_state_matrix_index(slot) - 1;
            matrix.add_real(index, index, 1.0);
        }
        for row in windings {
            let row_branch =
                self.get_branch_matrix_index(self.inductors.branch_indices[row.inductor_index]) - 1;
            for column in windings {
                let column_branch = self
                    .get_branch_matrix_index(self.inductors.branch_indices[column.inductor_index])
                    - 1;
                // Xyce's nonlinear K-card path supplies unity COUP_VAL;
                // the authored K scalar is retained as topology metadata.
                let inductance =
                    device.xyce_core_vacuum_mutual_inductance(row.turns, column.turns, 1.0) * mid;
                let coefficient = -omega * inductance;
                if !inductance.is_finite() || !coefficient.is_finite() {
                    return Err(invalid());
                }
                matrix.add_imag(row_branch, column_branch, coefficient);
            }
        }
        Ok(())
    }
}
