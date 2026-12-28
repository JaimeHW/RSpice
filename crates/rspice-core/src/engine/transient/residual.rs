//! Shared transient system assembly and residual reconstruction.
//!
//! The Newton loop, the restamp residual check, and the gmin-continuation
//! rescue all need the same equations: one assembly routine stamps the full
//! transient system (linear, companion, nonlinear, behavioral, XSPICE) at a
//! given iterate so the three consumers can never drift apart.

use super::*;
use crate::circuit::{SourceTimeSide, XyceCoreCompanionMode};
use std::cell::Cell;

thread_local! {
    static BEHAVIORAL_ROUNDING_FLOOR: Cell<bool> = const { Cell::new(true) };
}

/// Whether the native residual tests of transients run on this thread allow
/// each row a behavioral source stamps the rounding of the source's value
/// once the plain test has refused a candidate. On by default; a test turns
/// it off to compare a deck's work with and without it. A compiled kernel's
/// bound and the interpreter's are the same bit for bit, so a compiled and an
/// interpreted run of one deck are judged alike.
#[doc(hidden)]
pub fn set_behavioral_rounding_floor(enabled: bool) {
    BEHAVIORAL_ROUNDING_FLOOR.set(enabled);
}

#[cfg(feature = "parallel")]
const PARALLEL_CLASSIC_MOS_THRESHOLD: usize = 2_048;
#[cfg(feature = "parallel")]
const CLASSIC_MOS_INSTANCES_PER_WORKER: usize = 512;

/// Magnetic intermediate-state ownership is independent of whether ordinary
/// nonlinear devices already hold the candidate voltages. A corrected Newton
/// endpoint advances Core carry once; its reused Jacobian and static probes do
/// not perform another carried-state evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoreEvaluation {
    NewCandidate,
    ReuseCandidate,
}

/// Per-step invariants of the transient system assembly. Holds borrows of
/// the integration coefficients and the per-device-family histories, so a
/// context is constructed locally at each use site (the histories are
/// mutated when a step is accepted) and dropped before the commit walks.
pub(super) struct TransientSystemContext<'a> {
    #[cfg(feature = "veriloga")]
    pub(super) abort: &'a dyn AbortSignal,
    /// Independent-source equation convention for this trial, also used by
    /// physical residual proofs and source-constraint projection.
    pub(super) source_time_side: SourceTimeSide,
    pub(super) coeff: &'a CompanionCoefficients,
    /// Xyce's OneStep method uses a backward-Euler reactive companion for
    /// both order-one and order-two steps. Order two additionally splits the
    /// static DAE contribution, represented by `xyce_one_step_order2` below.
    pub(super) xyce_one_step: bool,
    /// Xyce's OneStep order-2 residual uses a backward-Euler Q difference
    /// together with a trapezoid-weighted static F term.  The accepted
    /// previous static residual is carried separately because it is not part
    /// of the reactive companion histories.
    pub(super) xyce_one_step_order2: bool,
    /// Use the bounded Picard form for shared Xyce LEVEL=2 cores. The
    /// residual and physical constitutive endpoint remain unchanged; only
    /// the local Jacobian is stabilized for this coupled topology.
    pub(super) xyce_static_history: Option<&'a [Value]>,
    pub(super) bsim4_trnqs_coeff: &'a CompanionCoefficients,
    pub(super) bjt_history: &'a BjtTransientHistory,
    pub(super) jfet_history: &'a JfetTransientHistory,
    pub(super) diode_history: &'a DiodeTransientHistory,
    pub(super) mosfet_history: &'a MosfetTransientHistory,
    pub(super) mosfet_companion_slots: &'a [[TwoTerminalStampSlots; 5]],
    pub(super) vdmos_history: &'a VdmosTransientHistory,
    pub(super) vdmos_companion_slots: &'a [[TwoTerminalStampSlots; 7]],
    pub(super) b3soi_history: &'a B3SoiTransientHistory,
    pub(super) b3soi_zero_first_transient_charge_derivative: bool,
    pub(super) bsim3_history: &'a Bsim3TransientHistory,
    pub(super) bsim4_history: &'a Bsim4TransientHistory,
    pub(super) suppress_gate_charge: bool,
    pub(super) baseline_diag_gmin: Value,
    pub(super) tline_dc_refs: &'a [(Value, Value)],
    pub(super) coupled_tline_refs: &'a [CoupledTlineReferenceState],
    #[cfg_attr(
        not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
        allow(dead_code)
    )]
    pub(super) analysis_initial_step: bool,
    #[cfg_attr(
        not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
        allow(dead_code)
    )]
    pub(super) analysis_final_step: bool,
}

impl Engine {
    /// Choose a bounded width for the short, memory-bound classic-MOS kernel.
    /// One coarse task per contiguous instance batch avoids host-wide fanout
    /// while allowing larger model populations to scale upward.
    #[cfg(feature = "parallel")]
    #[inline]
    pub(super) fn classic_mos_parallel_worker_count(&self, instance_count: usize) -> Option<usize> {
        // Below the threshold the answer is None whatever the machine offers,
        // and asking the operating system how many threads it has is a system
        // call this runs at every accepted point.
        if instance_count < PARALLEL_CLASSIC_MOS_THRESHOLD {
            return None;
        }
        let useful_workers = instance_count.div_ceil(CLASSIC_MOS_INSTANCES_PER_WORKER);
        let worker_count = self
            .parallel_worker_count(instance_count)
            .min(useful_workers.max(1));
        (worker_count > 1).then_some(worker_count)
    }

    /// Refresh nonlinear trial state. `team` shares a large BSIM4 family; the
    /// model-batched classic MOS family is shared only when its population
    /// amortizes bounded-pool dispatch.
    pub(in crate::engine) fn update_transient_nonlinear_devices(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        team: &rspice_matrix::SharedTeam,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "parallel")]
        {
            // Level-1/2/3 MOS evaluation is a short, memory-bound kernel.
            // Use the population-based bounded policy above for every eligible
            // topology; the decision is independent of deck identity or node
            // names and scales larger model populations upward.
            let instance_count = circuit.mosfets.len();
            if let Some(worker_count) = self.classic_mos_parallel_worker_count(instance_count) {
                return self.install_classic_mos_parallel(|| {
                    circuit.update_nonlinear_parallel_classic_mos(solution, worker_count, team);
                });
            }
        }
        circuit.update_nonlinear_sharing_bsim4(solution, team);
        Ok(())
    }

    /// Whether the transient Newton solves for corrections against directly
    /// assembled physical currents. The operating-point families keep their
    /// physical loads, and centered linear capacitors join them.
    pub(super) fn requires_transient_correction_form(
        &self,
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        self.requires_operating_point_correction_form(circuit)
            || circuit
                .capacitors
                .stamps
                .iter()
                .enumerate()
                .any(|(index, stamp)| {
                    circuit.capacitors.ic_branch_indices[index].is_none()
                        && circuit.capacitors.value_expression(index).is_none()
                        && stamp.pp.row != stamp.nn.row
                })
    }

    /// Add the deferred static rows to a transient Newton correction from
    /// their physical residuals, once the rest of the correction has
    /// been formed. OneStep order 2 halves the static DAE these stamps carry,
    /// as the companion assembly halves its whole nonlinear pass.
    fn stamp_static_correction(
        matrix: &mut crate::solver::StaticMatrix,
        correction: &mut [Value],
        xyce_one_step_order2: bool,
        stamp: impl FnOnce(
            &mut crate::solver::StaticMatrix,
            &mut [Value],
        ) -> Result<(), SimulationError>,
    ) -> Result<(), SimulationError> {
        if !xyce_one_step_order2 {
            return stamp(matrix, correction);
        }
        let before_values = matrix.values_mut().to_vec();
        let mut deferred = vec![0.0; correction.len()];
        stamp(matrix, &mut deferred)?;
        for (value, before) in matrix.values_mut().iter_mut().zip(before_values) {
            *value = before + 0.5 * (*value - before);
        }
        for (value, term) in correction.iter_mut().zip(deferred) {
            *value += 0.5 * term;
        }
        Ok(())
    }

    /// Test the nonlinear residual with the active transient solver's native
    /// norm. Xyce 7.10 transient Newton uses an unscaled infinity norm of the
    /// assembled RHS with an independent `RHSTOL` (default `1e-2`).
    /// Native/ngspice modes retain RSpice's row-scaled residual policy.
    pub(super) fn transient_residual_convergence_met(
        &self,
        circuit: &crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        xyce_one_step_order2: bool,
        xyce_static_history: Option<&[Value]>,
    ) -> bool {
        if self.config.resolved_transient_numerical_policy().nonlinear != NonlinearPolicy::Xyce {
            return self.residual_convergence_met(circuit, matrix, solution, rhs);
        }

        if circuit.xyce_core_trial_invalid() {
            return false;
        }
        if !circuit.has_xyce_core_inductors() {
            return matrix
                .raw_residual_inf_norm(solution, rhs)
                .is_ok_and(|norm| norm.is_finite() && norm < self.transient_nonlinear_rhstol());
        }
        if solution.iter().any(|value| !value.is_finite()) {
            return false;
        }
        let Ok(mut residual) = matrix.residual_vector(solution, rhs) else {
            return false;
        };
        // Reconstructing the affine companion row can erase the actual
        // constitutive error, or invent one when its large terms cancel.
        // Use the same complete b-Ax residual as the Newton correction,
        // including the separate accepted static history for OneStep order 2.
        for value in &mut residual {
            *value = -*value;
        }
        circuit.overwrite_xyce_core_transient_correction_rhs(
            &mut residual,
            xyce_one_step_order2,
            xyce_static_history,
        );
        self.transient_direct_residual_converged(circuit, matrix, solution, rhs, &residual)
    }

    /// Convergence of the directly assembled correction. Core constitutive
    /// rows retain their branch floor and independent affine backward-error
    /// check, while the global norm uses physical capacitor and BJT currents.
    /// Native and ngspice modes scale each row as the affine residual test
    /// does, relative to the row's own currents.
    pub(super) fn transient_direct_residual_converged(
        &self,
        circuit: &crate::circuit::CircuitData,
        matrix: &crate::solver::StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        correction: &[Value],
    ) -> bool {
        if self.config.resolved_transient_numerical_policy().nonlinear != NonlinearPolicy::Xyce {
            return self
                .direct_transient_residual_norm(circuit, matrix, solution, rhs, correction)
                .is_some_and(|norm| norm <= 1.0);
        }
        if circuit.xyce_core_trial_invalid()
            || solution.iter().any(|value| !value.is_finite())
            || correction.iter().any(|value| !value.is_finite())
            || crate::numerics::infinity_norm(correction) >= self.transient_nonlinear_rhstol()
        {
            return false;
        }
        if !circuit.has_xyce_core_inductors() {
            return true;
        }
        let rows: Vec<_> = circuit
            .xyce_core_transient_residuals
            .iter()
            .map(|&(row, _)| row)
            .collect();
        let tolerance = circuit.xyce_core_branch_residual_tolerance();
        let core_branch_converged = rows.iter().all(|&row| {
            let rounding = circuit
                .xyce_core_transient_roundoff
                .iter()
                .find_map(|&(index, bound)| (index == row).then_some(bound))
                .unwrap_or(Some(0.0));
            correction.get(row).is_some_and(|value| {
                value.is_finite()
                    && rounding.is_some_and(|rounding| {
                        rounding.is_finite()
                            && rounding >= 0.0
                            && value.abs() <= tolerance + rounding
                    })
            })
        });
        core_branch_converged
            && matrix
                .componentwise_backward_error_by_rows(solution, rhs, &rows)
                .is_ok_and(|ratio| ratio <= 1.0)
    }

    /// Assemble the complete transient system `A(x)·x = b(x)` at `solution`
    /// for the timepoint `time` reached with step `dt`.
    ///
    /// `extra_diag_gmin` adds a continuation shunt on top of the baseline
    /// GMIN; both land only on node-voltage equations — branch-current
    /// equations (voltage source/inductor branches) must not receive the
    /// shunt or transient references are biased. `refresh_nonlinear` lets
    /// the Newton loop skip the device re-evaluation when its state already
    /// matches `solution`. `core_evaluation` independently identifies a new
    /// magnetic Newton evaluation versus reuse of its cached endpoint.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stamp_transient_system(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        dt: Value,
        ctx: &TransientSystemContext<'_>,
        vbic_snapshot_cache: &mut [Option<BjtChargeSnapshot>],
        refresh_nonlinear: bool,
        core_evaluation: CoreEvaluation,
        extra_diag_gmin: Value,
        correction_rhs: Option<&mut Vec<Value>>,
    ) -> Result<(), SimulationError> {
        self.stamp_transient_system_with_generated_mode(
            circuit,
            matrix,
            rhs,
            solution,
            time,
            dt,
            ctx,
            vbic_snapshot_cache,
            refresh_nonlinear,
            core_evaluation,
            extra_diag_gmin,
            crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited,
            correction_rhs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stamp_transient_system_with_generated_mode(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        dt: Value,
        ctx: &TransientSystemContext<'_>,
        vbic_snapshot_cache: &mut [Option<BjtChargeSnapshot>],
        refresh_nonlinear: bool,
        core_evaluation: CoreEvaluation,
        extra_diag_gmin: Value,
        evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode,
        mut correction_rhs: Option<&mut Vec<Value>>,
    ) -> Result<(), SimulationError> {
        let defer_promoted = correction_rhs.is_some();
        let generated_physical = defer_promoted && self.generated_rows_are_physical(circuit);
        let behavioral_physical =
            defer_promoted && circuit.behavioral_sources.has_solution_dependent_sources();
        let num_nodes = circuit.num_nodes();
        matrix.clear_values();
        rhs.fill(0.0);

        let diag_gmin = ctx.baseline_diag_gmin.max(0.0) + extra_diag_gmin;
        Self::stamp_nodal_gmin_stage(circuit, matrix, diag_gmin, ctx.baseline_diag_gmin);

        // Stamp linear devices (R, V, I) for transient; tline transient
        // behavior is stamped separately via companions.
        circuit.stamp_transient_linear_direct(matrix, rhs);
        circuit.voltage_sources.update_transient_rhs_on_side(
            rhs,
            time,
            |br_ordinal| num_nodes + br_ordinal,
            ctx.source_time_side,
        );
        let mut currents = circuit.stamp_transient_currents(rhs, time, ctx.source_time_side);
        let mut tails = crate::circuit::BiasCurrents::take_roundoff(&mut currents);
        circuit.stamp_transient_injections(rhs, time);

        // Xyce's OneStep order-2 residual scales the complete static DAE
        // contribution by one half.  The reactive Q contribution is stamped
        // below with an order-1 (backward-Euler) companion instead.
        if ctx.xyce_one_step_order2 {
            for value in matrix.values_mut() {
                *value *= 0.5;
            }
            for value in rhs.iter_mut() {
                *value *= 0.5;
            }
        }

        let companion_coeff = if ctx.xyce_one_step {
            CompanionCoefficients::backward_euler()
        } else {
            *ctx.coeff
        };
        let bsim4_companion_coeff = if ctx.xyce_one_step {
            companion_coeff
        } else {
            *ctx.bsim4_trnqs_coeff
        };

        circuit.refresh_jiles_atherton_inductances(solution);
        circuit.set_b3soi_operating_point_mode(false);
        circuit.set_xyce_memristor_operating_point_mode(false);
        let evaluation = circuit.device_evaluation_started();
        if refresh_nonlinear && circuit.has_nonlinear_devices() {
            self.update_transient_nonlinear_devices(circuit, matrix.team(), solution)?;
            if evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe
            {
                // Native semiconductor Newton stamps apply local voltage
                // limiting and retain the corresponding linearization cache.
                // A convergence proof must instead evaluate every physical
                // equation at the candidate itself, just as generated
                // Verilog-A devices do in StaticProbe mode.
                circuit.update_bjt_static_linearizations(solution);
                circuit.update_b3soi_static_linearizations(solution);
                circuit.update_jfet_static_linearizations(solution);
            }
        }
        Self::refresh_jfet2_transient_linearizations(circuit, solution, dt, ctx.jfet_history);
        circuit.add_device_evaluation(evaluation);

        circuit.capacitors.stamp_transient_branch_companions(
            matrix,
            rhs,
            dt,
            &companion_coeff,
            num_nodes,
        );
        circuit
            .capacitors
            .stamp_solution_dependent_transient_companion(
                matrix,
                rhs,
                solution,
                SolutionDependentCompanionStep {
                    time,
                    dt,
                    coeff: &companion_coeff,
                    num_nodes,
                },
            )
            .map_err(SimulationError::Circuit)?;
        circuit.prepare_prescribed_winding_currents(time, ctx.source_time_side);
        circuit.prepare_prescribed_capacitor_voltages(time, ctx.source_time_side);
        circuit.stamp_transient_inductor_companions(matrix, rhs, dt, &companion_coeff, num_nodes);
        if ctx.xyce_one_step_order2 {
            circuit
                .inductors
                .scale_transient_kcl_rows(matrix, num_nodes, 0.5);
        }
        circuit.stamp_xyce_core_transient_companion(
            matrix,
            rhs,
            solution,
            dt,
            &companion_coeff,
            XyceCoreCompanionMode {
                one_step: ctx.xyce_one_step,
                one_step_order2: ctx.xyce_one_step_order2,
                // Ordinary device refresh does not evaluate the Core's
                // magnetic companion. Each new Newton candidate advances its
                // own carry even when that generic refresh already ran.
                // DampedNewton's reused Jacobian consumes the cached endpoint;
                // static probes likewise cannot advance carried history.
                advance_magvar_update: evaluation_mode
                    == crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited
                    && core_evaluation == CoreEvaluation::NewCandidate,
            },
        );
        circuit.stamp_coupled_inductor_pairs_transient(matrix, rhs, dt, &companion_coeff);
        circuit.stamp_prescribed_winding_flux(rhs, dt, &companion_coeff);
        circuit.stamp_multi_winding_transformers_transient(matrix, rhs, dt, &companion_coeff);

        Self::stamp_bjt_transient_companions(
            TransientCompanionStamp {
                circuit,
                matrix,
                rhs,
                voltages: solution,
                coeff: &companion_coeff,
                dt,
            },
            time,
            ctx.bjt_history,
            vbic_snapshot_cache,
            ctx.xyce_one_step_order2,
            defer_promoted,
        )?;
        Self::stamp_jfet_transient_companions(
            TransientCompanionStamp {
                circuit,
                matrix,
                rhs,
                voltages: solution,
                coeff: &companion_coeff,
                dt,
            },
            ctx.jfet_history,
            ctx.suppress_gate_charge,
            evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        );
        circuit.diodes.stamp_charge_companions(
            matrix,
            rhs,
            solution,
            &companion_coeff,
            dt,
            ctx.diode_history,
            evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        );
        let relinked_mosfet_companion_slots;
        let mosfet_companion_slots = if ctx.mosfet_companion_slots.len()
            == circuit.mosfets.devices.len()
        {
            ctx.mosfet_companion_slots
        } else {
            relinked_mosfet_companion_slots = Self::link_mosfet_companion_slots(circuit, matrix);
            &relinked_mosfet_companion_slots
        };
        Self::stamp_mosfet_transient_companions(
            TransientCompanionStamp {
                circuit,
                matrix,
                rhs,
                voltages: solution,
                coeff: &companion_coeff,
                dt,
            },
            ctx.mosfet_history,
            ctx.suppress_gate_charge,
            mosfet_companion_slots,
        );
        Self::stamp_vdmos_transient_companions(
            TransientCompanionStamp {
                circuit,
                matrix,
                rhs,
                voltages: solution,
                coeff: &companion_coeff,
                dt,
            },
            ctx.vdmos_history,
            ctx.vdmos_companion_slots,
            evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        );
        if !ctx.b3soi_zero_first_transient_charge_derivative {
            Self::stamp_b3soi_transient_companions(
                circuit,
                matrix,
                rhs,
                solution,
                &companion_coeff,
                dt,
                ctx.b3soi_history,
            );
        }
        Self::stamp_bsim3_transient_companions(
            TransientCompanionStamp {
                circuit,
                matrix,
                rhs,
                voltages: solution,
                coeff: &companion_coeff,
                dt,
            },
            ctx.bsim3_history,
            evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        );
        Self::stamp_bsim4_transient_companions(
            circuit,
            matrix,
            rhs,
            solution,
            Bsim4CompanionStep {
                coeff: &companion_coeff,
                trnqs_coeff: &bsim4_companion_coeff,
                dt,
            },
            ctx.bsim4_history,
            evaluation_mode
                == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        );
        Self::stamp_tline_companions_on_side(
            circuit,
            matrix,
            rhs,
            time,
            ctx.tline_dc_refs,
            if ctx.source_time_side == crate::circuit::SourceTimeSide::LeftLimit {
                crate::device::TransmissionLineTimeSide::Incoming
            } else {
                crate::device::TransmissionLineTimeSide::Outgoing
            },
        );
        Self::stamp_coupled_tline_companions(
            circuit,
            matrix,
            rhs,
            time,
            dt,
            ctx.coupled_tline_refs,
        );
        if ctx.xyce_one_step_order2 && circuit.generic_switches.is_empty() {
            // No switch stamps here, so the value each entry held before the
            // switch stamps is its value now: the half-weight blend runs in
            // place, the same operations, without a copy to start from.
            for value in matrix.values_mut().iter_mut().chain(rhs.iter_mut()) {
                let before = *value;
                *value = before + 0.5 * (*value - before);
            }
        } else {
            let generic_switch_snapshot = ctx
                .xyce_one_step_order2
                .then(|| (matrix.values_mut().to_vec(), rhs.to_vec()));
            circuit.stamp_generic_switches_with_solution(matrix, rhs, solution, time);
            if let Some((before_values, before_rhs)) = generic_switch_snapshot {
                for (value, before) in matrix.values_mut().iter_mut().zip(before_values) {
                    *value = before + 0.5 * (*value - before);
                }
                for (value, before) in rhs.iter_mut().zip(before_rhs) {
                    *value = before + 0.5 * (*value - before);
                }
            }
        }

        if circuit.has_nonlinear_devices() {
            #[cfg(feature = "veriloga")]
            if circuit.has_veriloga_devices() {
                circuit
                    .prepare_veriloga_timepoint_with_policy(
                        time,
                        dt,
                        XspiceCompanionPolicy {
                            coefficients: &companion_coeff,
                            xyce_one_step_order2: ctx.xyce_one_step_order2,
                        },
                        ctx.analysis_initial_step,
                        ctx.analysis_final_step,
                    )
                    .map_err(SimulationError::Circuit)?;
            }
            #[cfg(feature = "veriloga-builtins-base")]
            if circuit.has_generated_veriloga_devices() {
                circuit
                    .prepare_generated_veriloga_timepoint(
                        time,
                        dt,
                        &companion_coeff,
                        if ctx.xyce_one_step_order2 { 2.0 } else { 1.0 },
                        ctx.analysis_initial_step,
                        ctx.analysis_final_step,
                    )
                    .map_err(SimulationError::Circuit)?;
            }
            let static_nonlinear_snapshot = ctx
                .xyce_one_step_order2
                .then(|| (matrix.values_mut().to_vec(), rhs.to_vec()));
            circuit.try_stamp_nonlinear_with_tails(
                matrix,
                rhs,
                solution,
                evaluation_mode
                    == crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
                defer_promoted,
                &mut tails,
            )?;
            if !behavioral_physical {
                circuit.stamp_bias_with_tails(
                    matrix,
                    rhs,
                    solution,
                    time,
                    currents.take(),
                    &mut tails,
                )?;
            }
            if !generated_physical {
                circuit.stamp_generated_veriloga_companions(
                    matrix,
                    rhs,
                    solution,
                    crate::xspice::AnalysisType::Transient,
                    evaluation_mode,
                )?;
            }
            if let Some((before_values, before_rhs)) = static_nonlinear_snapshot {
                for (value, before) in matrix.values_mut().iter_mut().zip(before_values) {
                    *value = before + 0.5 * (*value - before);
                }
                if circuit.has_any_veriloga_devices() {
                    // Half of each endpoint. Forming the difference first
                    // can discard the small drive shared with the next stamp.
                    tails.halve();
                    for (row, (value, before)) in rhs.iter_mut().zip(before_rhs).enumerate() {
                        if *value == before {
                            continue;
                        }
                        if value.abs().min(before.abs()) < 2.0 * Value::MIN_POSITIVE {
                            *value = value.midpoint(before);
                        } else {
                            *value *= 0.5;
                            tails.add(row, value, 0.5 * before);
                        }
                    }
                } else {
                    for (value, before) in rhs.iter_mut().zip(before_rhs) {
                        *value = before + 0.5 * (*value - before);
                    }
                }
            }
        } else {
            let static_behavioral_snapshot = ctx
                .xyce_one_step_order2
                .then(|| (matrix.values_mut().to_vec(), rhs.to_vec()));
            circuit
                .stamp_bias_sources::<false>(matrix, rhs, solution, time, currents.take())
                .map_err(SimulationError::from)?;
            if let Some((before_values, before_rhs)) = static_behavioral_snapshot {
                for (value, before) in matrix.values_mut().iter_mut().zip(before_values) {
                    *value = before + 0.5 * (*value - before);
                }
                for (value, before) in rhs.iter_mut().zip(before_rhs) {
                    *value = before + 0.5 * (*value - before);
                }
            }
        }

        if circuit.has_xspice_devices() {
            circuit
                .stamp_xspice_transient_trial_with_coefficients(
                    matrix,
                    rhs,
                    time,
                    dt,
                    solution,
                    XspiceCompanionPolicy {
                        coefficients: &companion_coeff,
                        xyce_one_step_order2: ctx.xyce_one_step_order2,
                    },
                )
                .map_err(SimulationError::from)?;
        }
        // The mixed Verilog-AMS boundary, on the same terms and in the same
        // place: the module's continuous equations and its D/A levels reach the
        // matrix, and the trial that produced them is rolled back before this
        // returns.
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            circuit.stamp_mixed_transient_trial(
                ctx.abort,
                matrix,
                rhs,
                time,
                dt,
                solution,
                XspiceCompanionPolicy {
                    coefficients: &companion_coeff,
                    xyce_one_step_order2: ctx.xyce_one_step_order2,
                },
                ctx.analysis_initial_step,
                ctx.analysis_final_step,
            )?;
        }
        tails.finish(rhs);
        if ctx.xyce_one_step_order2
            && let Some(history) = ctx.xyce_static_history
        {
            debug_assert_eq!(history.len(), rhs.len());
            for (rhs_value, previous_residual) in rhs.iter_mut().zip(history) {
                // The assembled system is A*x = b, while OneStep adds
                // +0.5*(F_prev-B_prev) to its residual A*x-b.
                *rhs_value -= 0.5 * previous_residual;
            }
        }
        if let Some(correction) = correction_rhs.as_deref_mut() {
            // Convert the other families before adding capacitor and BJT
            // affine terms, which can erase small physical currents at small dt.
            matrix.correction_rhs_into(rhs, solution, correction)?;
            circuit.capacitors.stamp_transient_norton_residual(
                correction,
                solution,
                dt,
                &companion_coeff,
            );
            circuit
                .stabilize_inductor_transient_correction_rhs(correction, solution, dt, ctx.coeff);
            if circuit.has_xyce_core_inductors() {
                circuit.overwrite_xyce_core_transient_correction_rhs(
                    correction,
                    ctx.xyce_one_step_order2,
                    ctx.xyce_static_history,
                );
            }
            Self::stamp_promoted_bjt_loads_with_correction(
                matrix,
                rhs,
                correction,
                circuit,
                solution,
                &companion_coeff,
                dt,
                ctx.bjt_history,
                |index| ctx.bjt_history.trial(index, time),
                ctx.xyce_one_step_order2,
            )?;
            if generated_physical || behavioral_physical {
                Self::stamp_static_correction(
                    matrix,
                    correction,
                    ctx.xyce_one_step_order2,
                    |matrix, rows| {
                        if behavioral_physical {
                            circuit.stamp_bias_sources::<true>(
                                matrix, rows, solution, time, currents,
                            )?;
                        }
                        if generated_physical {
                            circuit.stamp_generated_veriloga_physical(
                                matrix,
                                rows,
                                solution,
                                crate::xspice::AnalysisType::Transient,
                                evaluation_mode,
                            )?;
                        }
                        Ok(())
                    },
                )?;
            }
        }
        circuit
            .capacitors
            .stamp_transient_norton_companions(matrix, rhs, dt, &companion_coeff);
        if ctx.baseline_diag_gmin == 0.0 && extra_diag_gmin == 0.0 {
            if let Some(correction) = correction_rhs {
                Self::visit_unconstrained_xspice_event_rows(
                    circuit,
                    |row| matrix.row_is_deficient(row),
                    |row| {
                        if rhs.get(row).is_some_and(|value| *value == 0.0) {
                            correction[row] = -solution[row];
                        }
                    },
                );
            }
            Self::pin_unconstrained_xspice_event_rows(circuit, matrix, rhs);
        }
        Ok(())
    }

    /// Capture the accepted physical static residual F(x)-B(t) used by
    /// Xyce's OneStep order-2 history term.  The transient companion matrix
    /// is deliberately omitted: it is represented by the per-device Q
    /// histories and is reassembled with the attempted step size.
    pub(super) fn capture_xyce_static_residual(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        time: Value,
        baseline_diag_gmin: Value,
    ) -> Result<Vec<Value>, SimulationError> {
        self.capture_xyce_static_residual_on_side(
            circuit,
            matrix,
            solution,
            time,
            baseline_diag_gmin,
            (SourceTimeSide::Published, None),
        )
    }

    pub(super) fn capture_xyce_static_residual_on_side(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        time: Value,
        baseline_diag_gmin: Value,
        (side, mixed): (SourceTimeSide, Option<crate::circuit::MixedStatic>),
    ) -> Result<Vec<Value>, SimulationError> {
        circuit.update_bjt_static_linearizations(solution);
        circuit.update_b3soi_static_linearizations(solution);
        circuit.update_jfet_static_linearizations(solution);

        let num_nodes = circuit.num_nodes();
        // A promoted VBIC's milliohm branch joins nearly equal voltages while
        // carrying picoamperes: its absolute companion J*x-I rounds that
        // current to J*|x|*eps, which OneStep's history would then inject into
        // every later step. Take its rows physically, as the Newton correction
        // does, and the rest of the residual in double-double. Generated
        // Verilog-A rows are taken the same way wherever the Newton correction
        // takes them physically.
        let vbic_correction = Self::requires_vbic_correction_form(circuit);
        let generated_physical = self.generated_rows_are_physical(circuit);
        let behavioral_physical = circuit.behavioral_sources.has_solution_dependent_sources();
        matrix.with_probe_values(|probe, probe_rhs| {
            Self::stamp_nodal_gmin(circuit, probe, baseline_diag_gmin.max(0.0));
            circuit.stamp_transient_linear_direct(probe, probe_rhs);
            circuit.voltage_sources.update_transient_rhs_on_side(
                probe_rhs,
                time,
                |br_ordinal| num_nodes + br_ordinal,
                side,
            );
            // The trial temporarily owns the mixed hosts. Their static
            // rows still need the independent sources' low parts even
            // though the circuit itself sees no hosts during acceptance.
            let mut currents = if mixed.is_some() && !circuit.has_current_mix() {
                circuit.current_sources.stamp_with_roundoff(probe_rhs, |i| {
                    circuit.current_sources.value_at_time_on_side(i, time, side)
                })
            } else {
                circuit.stamp_transient_currents(probe_rhs, time, side)
            };
            let mut tails = crate::circuit::BiasCurrents::take_roundoff(&mut currents);
            // Subtract the mixed residual on the RHS before forming A*x-b.
            // Adding it afterwards loses both small currents and the action
            // of the load when two large sources cancel across families.
            if let Some((rows, errors)) = mixed {
                if rows.len() != probe_rhs.len() {
                    return Err(SimulationError::Circuit(
                        "mixed static history has the wrong circuit dimension".into(),
                    ));
                }
                for (row, value) in rows.into_iter().enumerate() {
                    if value != 0.0 {
                        tails.add(row, &mut probe_rhs[row], -value);
                    }
                }
                errors.subtract_from(&mut tails, probe_rhs);
            }
            circuit.stamp_transient_injections(probe_rhs, time);
            circuit.stamp_generic_switches_with_solution(probe, probe_rhs, solution, time);
            circuit.stamp_xyce_core_static_residual(probe, solution);
            if circuit.has_nonlinear_devices() {
                circuit
                    .try_stamp_static_dae_nonlinear(probe, probe_rhs, solution, vbic_correction, &mut tails)
                    .map_err(SimulationError::from)?;
                if behavioral_physical {
                    if !generated_physical {
                        circuit.stamp_generated_veriloga_companions(
                            probe,
                            probe_rhs,
                            solution,
                            crate::xspice::AnalysisType::Transient,
                            crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticDaeProbe,
                        )?;
                    }
                } else if generated_physical {
                    circuit.stamp_bias_with_tails(
                        probe, probe_rhs, solution, time, currents.take(), &mut tails,
                    )?;
                } else {
                    circuit
                        .stamp_behavioral_static_dae_probe(
                            probe,
                            probe_rhs,
                            solution,
                            time,
                            crate::xspice::AnalysisType::Transient,
                            (currents.take(), &mut tails),
                        )
                        .map_err(SimulationError::from)?;
                }
            } else {
                circuit
                    .stamp_bias_sources::<false>(probe, probe_rhs, solution, time, currents.take())
                    .map_err(SimulationError::from)?;
            }
            if circuit.has_xspice_devices() {
                // OneStep's order-2 history term applies to the complete
                // static residual, including finite-impedance XSPICE output
                // conductances.  The accepted evaluation has already queued
                // a static-only stamp set, so consume it without reevaluating
                // event-driven models at the breakpoint.
                circuit.stamp_xspice_static_residual(solution, probe_rhs);
            }
            tails.finish(probe_rhs);
            let mut residual = if vbic_correction || generated_physical || behavioral_physical {
                let mut correction = Vec::with_capacity(probe_rhs.len());
                probe
                    .correction_rhs_into(probe_rhs, solution, &mut correction)
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?;
                // Use the same physical sources as the Newton load. The
                // matrix has already been read, so their slopes are discarded.
                if behavioral_physical {
                    circuit.stamp_bias_sources::<true>(
                        probe, &mut correction, solution, time, currents,
                    )?;
                }
                if vbic_correction {
                    circuit.stamp_promoted_vbic_correction_rhs(&mut correction, solution);
                }
                if generated_physical {
                    // The Jacobians this stamp adds to the read probe are
                    // discarded with it.
                    circuit
                        .stamp_generated_veriloga_physical(
                            probe,
                            &mut correction,
                            solution,
                            crate::xspice::AnalysisType::Transient,
                            crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticDaeProbe,
                        )
                        .map_err(SimulationError::from)?;
                }
                // The correction is -(A*x-b); the history is A*x-b.
                for value in &mut correction {
                    *value = -*value;
                }
                correction
            } else {
                probe
                    .residual_vector(solution, probe_rhs)
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?
            };
            circuit.overwrite_xyce_core_static_residual(&mut residual, solution);
            if residual.iter().any(|value| !value.is_finite()) {
                return Err(SimulationError::Circuit("combined static history is not finite".into()));
            }
            Ok(residual)
        })
    }

    /// Whether a candidate the plain residual test refused passes once each
    /// row a behavioral source stamps also allows the rounding of the
    /// source's values in the stamp the candidate was solved from and in its
    /// restamp at `solution`
    /// ([`BehavioralSources::add_rounding_floors`](crate::device::behavioral::BehavioralSources::add_rounding_floors)).
    /// A value computed from large terms that cancel carries their rounding,
    /// which the matrix's own floor does not count, into its rows. Only the
    /// native and ngspice tests take it: Xyce's is its own unscaled norm.
    /// `correction` is the directly assembled residual when the test uses
    /// that form.
    pub(super) fn converged_within_behavioral_rounding(
        &self,
        circuit: &crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        correction: Option<&[Value]>,
    ) -> bool {
        if !BEHAVIORAL_ROUNDING_FLOOR.get()
            || self.config.resolved_transient_numerical_policy().nonlinear == NonlinearPolicy::Xyce
            || circuit.behavioral_sources.is_empty()
        {
            return false;
        }
        let mut floors = vec![0.0; rhs.len()];
        circuit
            .behavioral_sources
            .add_rounding_floors(circuit.num_nodes(), &mut floors);
        if floors.iter().all(|&floor| floor == 0.0) {
            return false;
        }
        match correction {
            Some(correction) => self.direct_transient_residual_norm_with_floors(
                circuit, matrix, solution, rhs, correction, &floors,
            ),
            None => self.residual_inf_norm_with_floors(circuit, matrix, solution, rhs, &floors),
        }
        .is_some_and(|norm| norm <= 1.0)
    }

    /// Restamp the full system at `solution` and test the true nonlinear
    /// residual against the engine's convergence scaling.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn transient_nonlinear_residual_converged(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        dt: Value,
        ctx: &TransientSystemContext<'_>,
        vbic_snapshot_cache: &mut [Option<BjtChargeSnapshot>],
        correction: &mut Vec<Value>,
    ) -> Result<bool, SimulationError> {
        if solution.iter().any(|value| !value.is_finite()) {
            return Ok(false);
        }

        let direct = self.requires_transient_correction_form(circuit);
        let refresh_nonlinear = !circuit.has_classic_mos_only_transient_nonlinearity();
        #[cfg(feature = "veriloga")]
        circuit.mark_mixed_trial_solved(true);
        let stamped = self.stamp_transient_system_with_generated_mode(
            circuit,
            matrix,
            rhs,
            solution,
            time,
            dt,
            ctx,
            vbic_snapshot_cache,
            refresh_nonlinear,
            CoreEvaluation::ReuseCandidate,
            0.0,
            crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
            direct.then_some(&mut *correction),
        );
        #[cfg(feature = "veriloga")]
        circuit.mark_mixed_trial_solved(false);
        stamped?;
        // A rate-limited output that this evaluation put on its line was not
        // stamped with the model's own value, so the balance proves nothing.
        if circuit.stands_on_a_rate_limit_line() {
            return Ok(false);
        }
        let converged = if direct {
            self.transient_direct_residual_converged(circuit, matrix, solution, rhs, correction)
        } else {
            self.transient_residual_convergence_met(
                circuit,
                matrix,
                solution,
                rhs,
                ctx.xyce_one_step_order2,
                ctx.xyce_static_history,
            )
        };
        Ok(converged
            || self.converged_within_behavioral_rounding(
                circuit,
                matrix,
                solution,
                rhs,
                direct.then_some(correction.as_slice()),
            ))
    }

    #[inline]
    pub(super) fn should_prefer_dense_transient_solver(
        is_strictly_linear_transient: bool,
        size: usize,
        has_xspice_devices: bool,
    ) -> bool {
        // Linear transformer companion matrices can be severely ill-scaled as
        // the integration timestep changes. The equilibrated sparse path both
        // solves them faster and satisfies the componentwise backward-error
        // gate where unscaled dense Gaussian elimination can reject an
        // otherwise finite linear point.
        if is_strictly_linear_transient {
            return false;
        }

        // Small nonlinear systems used to route to dense LU because the
        // general sparse machinery dominates at this scale. The KLU-class
        // values-only refactorization has no such overhead — measured on
        // ring51 (~60 unknowns), the dense path costs ~100 us per Newton
        // solve against single-digit microseconds for the refactor — so
        // Dense remains only for explicit `RSPICE_SOLVER=faer` runs.
        !has_xspice_devices && size <= 64 && !crate::solver::klu_backend_enabled()
    }
}

// The Newton loop runs on the thread calling run_tran. Keep its test
// controls and observations local so parallel tests cannot force each
// other to restamp or count one another's reused loads.
#[cfg(test)]
thread_local! {
    pub(super) static NEWTON_STAMPS_REUSED: Cell<usize> = const { Cell::new(0) };
    pub(super) static RESTAMP_AFTER_FAILED_PROOF: Cell<bool> = const { Cell::new(false) };
    pub(super) static RESTAMP_AFTER_STATUS_LOAD: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
mod core_state_tests;

#[cfg(test)]
mod source_side_tests;

#[cfg(test)]
mod tests {
    //! Whole-system Newton consistency: the stamped transient matrix must be
    //! the Jacobian of the true assembled residual `F(x) = A(x)·x − b(x)`.
    //!
    //! The device-level FD tests pin each model's static Jacobian and charge
    //! derivatives in isolation; what they cannot catch is an inconsistency
    //! *between* the pieces as assembled — a companion source folded at a
    //! different bias than its conductance, a sign flipped on one row of a
    //! charge branch, or a derivative stamped onto the wrong matrix column.
    //! Any such defect makes Newton iterate against a matrix that is not the
    //! derivative of the residual it is reducing, which shows up as the
    //! non-contracting mV-scale limit cycles seen on saturation knife edges.
    //!
    //! Consistency holds exactly (up to FD truncation) whenever the junction
    //! limiters are pass-through, i.e. when the device update state is
    //! settled at the probe base and the probes are small.

    use super::*;
    use crate::Netlist;

    #[test]
    fn xyce_transient_residual_honors_nonlin_tran_rhstol() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
        engine.config.transient_nonlinear_rhstol = Some(0.25);
        let circuit = crate::circuit::CircuitData::default();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)])
            .expect("identity matrix");

        assert!(engine.transient_residual_convergence_met(
            &circuit,
            &mut matrix,
            &[0.0],
            &[0.249_999],
            false,
            None,
        ));
        assert!(!engine.transient_residual_convergence_met(
            &circuit,
            &mut matrix,
            &[0.0],
            &[0.25],
            false,
            None
        ));
    }

    #[test]
    fn a_failed_residual_proof_lends_its_stamp_to_the_next_newton_iteration() {
        let mut deck = String::from(
            "MESFET ring with behavioral loads\n\
             .subckt mesinv 10 20 3\n\
             rdl 10 1 20\n\
             bl1 1 2 i=0.00025*tanh(v(1,2)/0.00025/2240)*(1+v(1,2)*0.027)\n\
             rsl 2 3 20\n\
             zd 3 20 0 driver l=0.7u w=20u\n\
             ci 3 0 20f\n\
             .ends mesinv\n\
             .options reltol=1e-7 chgtol=1e-20 trtol=1\n\
             .model driver nmf level=2 n=1.44 rd=20 rs=20 vs=1.9e5\n\
             + mu=0.25 d=1e-7 vto=0.15 m=2 lambda=0.15 sigma0=0.02 vsigmat=0.5\n\
             vdd 1 0 dc 1.6\n",
        );
        for stage in 0..10 {
            deck.push_str(&format!(
                "xinv{stage} 1 {} {} mesinv\n",
                stage + 2,
                stage + 3
            ));
        }
        deck.push_str("xinv10 1 12 2000 mesinv\n");
        deck.push_str("vkick 2000 2 dc 0 pwl(0 0 0.2n 0 0.3n 0.1 0.4n 0)\n.end\n");
        let netlist = Netlist::parse(&deck).expect("ring deck parses");
        let run = |restamp: bool| {
            RESTAMP_AFTER_FAILED_PROOF.set(restamp);
            NEWTON_STAMPS_REUSED.set(0);
            // The adaptive Newton predictor can clear the entire rising
            // ramp on the first proof. Exercise the reversal and recovery too.
            let result = Engine::default()
                .run_tran(&netlist, 600e-12, 20e-12)
                .expect("ring runs");
            (result, NEWTON_STAMPS_REUSED.get())
        };
        let (rebuilt, forced_reuse) = run(true);
        assert_eq!(forced_reuse, 0);
        let (lent, reused) = run(false);
        assert!(reused > 0, "no failed proof lent its stamp");
        assert_eq!(lent.time, rebuilt.time);
        assert_eq!(lent.step_sizes, rebuilt.step_sizes);
        assert_eq!(lent.voltages, rebuilt.voltages);
        assert_eq!(lent.branch_currents, rebuilt.branch_currents);
    }

    /// Xyce's DampedNewton loads each candidate once and solves its next
    /// direction from that load. A generated diode's Newton load repeats at a
    /// candidate, so the status load of a corrected candidate serves as the
    /// next iteration's Newton load, and every waveform keeps its bits.
    #[test]
    #[cfg(feature = "veriloga-model-diode-cmc")]
    fn a_damped_status_load_of_generated_devices_serves_the_next_newton_iteration() {
        let netlist = Netlist::parse_with_options(
            "Diode clipper with generated DIODE_CMC diodes\n\
             VCC 1 0 10V\n\
             VIN 3 0 SIN(0V 10V 1kHz)\n\
             D1 2 1 D1mod\n\
             D2 0 2 D1mod\n\
             R1 2 3 1K\n\
             R2 1 2 3.3K\n\
             R3 2 0 3.3K\n\
             R4 4 0 5.6K\n\
             C1 2 4 0.47u\n\
             .MODEL D1mod D(level=2002)\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("clipper deck parses");
        let run = |restamp: bool| {
            RESTAMP_AFTER_STATUS_LOAD.set(restamp);
            NEWTON_STAMPS_REUSED.set(0);
            let mut engine = Engine::default();
            engine.config.spice_dialect = SpiceDialect::Xyce;
            engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
            let circuit = engine.build_circuit(&netlist).expect("clipper builds");
            assert!(Engine::uses_xyce_damped_transient_solver(
                &engine.config,
                &circuit
            ));
            assert!(circuit.has_repeatable_generated_veriloga_transient_load());
            let result = engine
                .run_tran(&netlist, 0.3e-3, 2e-6)
                .expect("clipper runs");
            (result, NEWTON_STAMPS_REUSED.get())
        };
        let (restamped, forced_reuse) = run(true);
        assert_eq!(forced_reuse, 0);
        let (served, reused) = run(false);
        assert!(reused > 0, "no status load served a Newton iteration");
        assert_eq!(served.time, restamped.time);
        assert_eq!(served.step_sizes, restamped.step_sizes);
        assert_eq!(served.voltages, restamped.voltages);
        assert_eq!(served.branch_currents, restamped.branch_currents);
    }

    fn xyce_core_residual_fixture() -> (Engine, crate::circuit::CircuitData, usize) {
        let netlist = Netlist::parse(
            "Core residual cancellation\n\
             V1 in 0 0\n\
             R1 in p 1k\n\
             R2 s 0 1k\n\
             L1 p 0 10\n\
             L2 s 0 100\n\
             K1 L1 L2 1 nlcore\n\
             .model nlcore core level=2 c=.001\n\
             .tran 1u 1m\n\
             .end\n",
        )
        .expect("shared core deck parses");
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
        engine.config.transient_nonlinear_rhstol = Some(1e-7);
        let circuit = engine.build_circuit(&netlist).expect("shared core builds");
        assert!(circuit.has_xyce_core_shared_level2());
        let row = circuit.get_branch_matrix_index(circuit.inductors.branch_indices[0]) - 1;
        (engine, circuit, row)
    }

    #[test]
    fn xyce_core_residual_refuses_error_lost_in_companion_rhs_rounding() {
        let (engine, mut circuit, row) = xyce_core_residual_fixture();
        let size = circuit.matrix_size();
        let large = 2.0_f64.powi(54);
        let physical_error = 0.001;
        let entries: Vec<_> = (0..size)
            .map(|i| (i, i, if i == row { large } else { 1.0 }))
            .collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries)
            .expect("synthetic companion matrix");
        let solution = vec![1.0; size];
        let mut rhs = vec![1.0; size];
        rhs[row] = large - physical_error;
        assert_eq!(rhs[row], large, "the affine RHS loses the physical error");
        assert_eq!(matrix.raw_residual_inf_norm(&solution, &rhs).unwrap(), 0.0);
        circuit.xyce_core_transient_residuals = vec![(row, physical_error)];

        assert!(
            !engine.transient_residual_convergence_met(
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                false,
                None
            ),
            "a rounded affine zero cannot erase a nonzero constitutive residual"
        );
    }

    #[test]
    fn xyce_core_residual_accepts_closure_despite_companion_sum_cancellation() {
        let (engine, mut circuit, row) = xyce_core_residual_fixture();
        let size = circuit.matrix_size();
        let large = 2.0_f64.powi(54);
        let entries: Vec<_> = (0..size)
            .filter(|&i| i != row)
            .map(|i| (i, i, 1.0))
            .chain([(row, 0, large), (row, 1, 0.25), (row, 2, -large)])
            .collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries)
            .expect("synthetic companion matrix");
        let solution = vec![1.0; size];
        let mut rhs = vec![1.0; size];
        rhs[row] = 0.25;
        // In exact arithmetic, 2^54 + 1/4 - 2^54 is 1/4. Ordinary
        // accumulation loses the middle term and invents a branch error.
        assert_eq!(matrix.raw_residual_inf_norm(&solution, &rhs).unwrap(), 0.25);
        assert_eq!(
            matrix
                .componentwise_backward_error_by_rows(&solution, &rhs, &[row])
                .unwrap(),
            0.0
        );
        circuit.xyce_core_transient_residuals = vec![(row, 0.0)];

        assert!(
            engine.transient_residual_convergence_met(
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                false,
                None
            ),
            "the complete constitutive equation closes exactly"
        );
    }

    #[test]
    fn xyce_core_residual_includes_one_step_static_history_exactly_once() {
        let (engine, mut circuit, row) = xyce_core_residual_fixture();
        let size = circuit.matrix_size();
        let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries)
            .expect("identity matrix");
        let solution = vec![1.0; size];
        let rhs = solution.clone();
        let mut history = vec![0.0; size];
        circuit.xyce_core_transient_residuals = vec![(row, 2.0)];
        history[row] = -4.0;

        assert!(engine.transient_residual_convergence_met(
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            true,
            Some(&history),
        ));
        assert!(!engine.transient_residual_convergence_met(
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            Some(&history),
        ));
        for invalid in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
            history[row] = invalid;
            assert!(!engine.transient_residual_convergence_met(
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                true,
                Some(&history),
            ));
        }
    }

    fn core_affine_and_direct_converged(
        engine: &Engine,
        circuit: &crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        one_step_order2: bool,
        static_history: Option<&[Value]>,
    ) -> bool {
        let affine = engine.transient_residual_convergence_met(
            circuit,
            matrix,
            solution,
            rhs,
            one_step_order2,
            static_history,
        );
        let mut correction = Vec::new();
        if matrix
            .correction_rhs_into(rhs, solution, &mut correction)
            .is_err()
        {
            // Nonfinite affine inputs are rejected by assembly before a
            // direct nonlinear proof can run.
            assert!(!affine);
            return false;
        }
        circuit.overwrite_xyce_core_transient_correction_rhs(
            &mut correction,
            one_step_order2,
            static_history,
        );
        assert_eq!(
            affine,
            engine.transient_direct_residual_converged(circuit, matrix, solution, rhs, &correction),
            "direct BJT assembly must preserve every magnetic-core convergence guard",
        );
        affine
    }

    #[test]
    fn xyce_core_residual_preserves_branch_floor_and_other_equation_guards() {
        let (engine, mut circuit, row) = xyce_core_residual_fixture();
        let size = circuit.matrix_size();
        let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries)
            .expect("identity matrix");
        let solution = vec![1.0; size];
        let mut rhs = solution.clone();
        let floor = circuit.xyce_core_branch_residual_tolerance();
        circuit.xyce_core_transient_residuals = vec![(row, floor)];
        assert!(core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None,
        ));
        for invalid in [floor.next_up(), Value::NAN, Value::INFINITY] {
            circuit.xyce_core_transient_residuals[0].1 = invalid;
            assert!(!core_affine_and_direct_converged(
                &engine,
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                false,
                None,
            ));
        }

        circuit.xyce_core_transient_residuals[0].1 = 0.0;
        // A physical core row cannot waive an unrelated nodal residual.
        assert_ne!(row, 0);
        for invalid in [1.001, Value::NAN, Value::INFINITY] {
            rhs[0] = invalid;
            assert!(!core_affine_and_direct_converged(
                &engine,
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                false,
                None,
            ));
        }
        rhs[0] = 1.0;
        // Nor can it waive an inconsistent affine linearization: the
        // independently computed componentwise backward-error guard remains.
        rhs[row] = 1.001;
        assert!(!core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None,
        ));
    }

    #[test]
    fn xyce_core_roundoff_cannot_waive_physical_or_global_guards() {
        let (engine, mut circuit, row) = xyce_core_residual_fixture();
        let size = circuit.matrix_size();
        let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
        let mut matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
        let solution = vec![0.0; size];
        let rhs = solution.clone();
        let floor = circuit.xyce_core_branch_residual_tolerance();
        circuit.xyce_core_transient_residuals = vec![(row, 2.0 * floor)];
        for bound in [
            None,
            Some(0.0),
            Some(-floor),
            Some(Value::NAN),
            Some(Value::INFINITY),
        ] {
            circuit.xyce_core_transient_roundoff = vec![(row, bound)];
            assert!(!core_affine_and_direct_converged(
                &engine,
                &circuit,
                &mut matrix,
                &solution,
                &rhs,
                false,
                None
            ));
        }
        circuit.xyce_core_transient_roundoff = vec![(row, Some(floor))];
        assert!(core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None
        ));
        circuit.xyce_core_transient_residuals[0].1 = (2.0 * floor).next_up();
        assert!(!core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None
        ));
        // Even a large, finite coordinate bound cannot waive authored RHSTOL.
        circuit.xyce_core_transient_roundoff[0].1 = Some(1.0);
        circuit.xyce_core_transient_residuals[0].1 = 1e-7;
        assert!(!core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None
        ));
        // A failed winding-voltage check rejects even a zero dynamic residual.
        circuit.xyce_core_transient_residuals[0].1 = 0.0;
        circuit.xyce_core_transient_roundoff[0].1 = None;
        assert!(!core_affine_and_direct_converged(
            &engine,
            &circuit,
            &mut matrix,
            &solution,
            &rhs,
            false,
            None
        ));
    }

    #[test]
    fn xyce_damped_status_assembly_is_the_next_newton_assembly() {
        // DampedNewton refreshes the devices at each solved candidate and
        // assembles there for its status test. The next direction solve
        // takes that assembly instead of stamping the unchanged state again,
        // which holds while restamping a classic-MOS, diode or promoted
        // Gummel-Poon network is exactly idempotent.
        const MOS_DECK: &str = "\
Xyce damped status assembly, classic MOS
VDD vdd 0 5
VIN g 0 DC 0 PULSE(0 2 1n 100p 100p 4n 10n)
R1 vdd d 2k
C1 d 0 2p
M1 d g 0 0 NM W=10u L=1u
.MODEL NM NMOS LEVEL=2 VTO=0.7 KP=100u NSUB=1e16 TOX=50n VMAX=1e5 CGSO=2e-10 CGDO=1e-10
.END
";
        const DIODE_DECK: &str = "\
Xyce damped status assembly, diode
VIN a 0 DC 0 PULSE(0 2 1n 100p 100p 4n 10n)
R1 a d 1k
C1 d 0 2p
D1 d 0 DM
.MODEL DM D IS=1e-14 CJO=1p
.END
";
        // RB above RBM gives the device a private base node. A promoted
        // device puts the transient in correction form, where the floating
        // capacitor adds its Norton residual to the direct correction.
        const GUMMEL_POON_DECK: &str = "\
Xyce damped status assembly, Gummel-Poon
VCC vcc 0 5
VIN in 0 DC 0 PULSE(0 1 1n 100p 100p 4n 10n)
RS in b 1k
RC vcc c 2k
CF c b 1p
Q1 c b 0 QN
.MODEL QN NPN IS=1e-16 BF=100 RB=500 RBM=50 RE=2 RC=20 CJE=1p CJC=1p CJS=1p TF=1e-10 TR=1e-9
.END
";
        for (deck, perturbed) in [
            (MOS_DECK, &[("g", 1.4), ("d", 2.7)][..]),
            (DIODE_DECK, &[("a", 1.3), ("d", 0.62)][..]),
            (
                GUMMEL_POON_DECK,
                &[("b", 1.1), ("c", 0.2), ("q1.__bi.internal", 1.05)][..],
            ),
        ] {
            for xyce_one_step_order2 in [false, true] {
                check_status_assembly_reuse(deck, perturbed, xyce_one_step_order2);
            }
        }
    }

    fn check_status_assembly_reuse(
        deck: &str,
        perturbed: &[(&str, Value)],
        xyce_one_step_order2: bool,
    ) {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let mut engine = Engine::default().resolved_for_netlist(&netlist);
        engine.config.spice_dialect = SpiceDialect::Xyce;
        engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        assert!(
            circuit.has_repeatable_classic_mos_transient_load()
                || circuit.has_repeatable_diode_transient_load()
                || circuit.has_repeatable_gummel_poon_transient_load()
        );
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);

        let dt = 2.0e-10;
        let time = 1.3e-9;
        circuit.voltage_sources.set_transient_context(dt, 20.0e-9);
        circuit.current_sources.set_transient_context(dt, 20.0e-9);
        let mut solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let tline_dc_refs = Engine::initialize_tline_history(&mut circuit, &solution, 0.0);
        let coupled_tline_refs =
            Engine::initialize_coupled_tline_history(&mut circuit, &solution, 0.0);
        let bjt_history =
            Engine::initialize_bjt_history(&circuit, &solution, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        let jfet_history =
            Engine::initialize_jfet_history(&circuit, &solution, ReactiveHistorySeed::SolvedBias);
        let diode_history =
            Engine::initialize_diode_history(&circuit, &solution, ReactiveHistorySeed::SolvedBias);
        let mosfet_history =
            Engine::initialize_mosfet_history(&circuit, &solution, ReactiveHistorySeed::SolvedBias);
        let vdmos_history = Engine::initialize_vdmos_history(&circuit, &solution);
        let b3soi_history = Engine::initialize_b3soi_history(&circuit, &solution);
        let bsim3_history = Engine::initialize_bsim3_history(&circuit, &solution);
        let bsim4_history = Engine::initialize_bsim4_history(&circuit, &solution);
        let mosfet_companion_slots = Engine::link_mosfet_companion_slots(&circuit, &matrix);
        let vdmos_companion_slots = Engine::link_vdmos_companion_slots(&circuit, &matrix);
        let coeff = CompanionCoefficients::backward_euler();
        let ctx = TransientSystemContext {
            #[cfg(feature = "veriloga")]
            abort: &crate::abort_signal::NoAbort,
            source_time_side: SourceTimeSide::Published,
            coeff: &coeff,
            xyce_one_step: true,
            xyce_one_step_order2,
            xyce_static_history: None,
            bsim4_trnqs_coeff: &coeff,
            bjt_history: &bjt_history,
            jfet_history: &jfet_history,
            diode_history: &diode_history,
            mosfet_history: &mosfet_history,
            mosfet_companion_slots: &mosfet_companion_slots,
            vdmos_history: &vdmos_history,
            vdmos_companion_slots: &vdmos_companion_slots,
            b3soi_history: &b3soi_history,
            b3soi_zero_first_transient_charge_derivative: false,
            bsim3_history: &bsim3_history,
            bsim4_history: &bsim4_history,
            suppress_gate_charge: false,
            baseline_diag_gmin: engine.config.convergence_config.gmin_target.max(0.0),
            tline_dc_refs: &tline_dc_refs,
            coupled_tline_refs: &coupled_tline_refs,
            analysis_initial_step: false,
            analysis_final_step: false,
        };
        // A candidate far enough from the operating point that the junction
        // limiters engage, so the refreshed state is a limited linearization.
        for &(node, value) in perturbed {
            solution[circuit.get_node_by_name(node).expect("perturbed node") - 1] = value;
        }
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let mut vbic_snapshot_cache = Vec::new();
        // The transient forms the direct correction alongside the assembly
        // where the circuit needs it; the next solve reads that too.
        let correction_form = engine.requires_transient_correction_form(&circuit);
        let bits = |values: &[Value]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        let mut stamp = |circuit: &mut crate::circuit::CircuitData,
                         matrix: &mut crate::solver::StaticMatrix,
                         rhs: &mut Vec<Value>,
                         refresh_nonlinear: bool,
                         core_evaluation: CoreEvaluation| {
            let mut correction = Vec::new();
            engine
                .stamp_transient_system(
                    circuit,
                    matrix,
                    rhs,
                    &solution,
                    time,
                    dt,
                    &ctx,
                    &mut vbic_snapshot_cache,
                    refresh_nonlinear,
                    core_evaluation,
                    0.0,
                    correction_form.then_some(&mut correction),
                )
                .expect("assembly succeeds");
            (bits(matrix.values_mut()), bits(rhs), bits(&correction))
        };

        let status = stamp(
            &mut circuit,
            &mut matrix,
            &mut rhs,
            true,
            CoreEvaluation::NewCandidate,
        );
        let newton = stamp(
            &mut circuit,
            &mut matrix,
            &mut rhs,
            false,
            CoreEvaluation::ReuseCandidate,
        );
        assert_eq!(status, newton, "order2={xyce_one_step_order2}");
    }

    /// The vbic_excess_phase_oracle testbench: the full diffamp N1 card
    /// (Kull epi resistance, avalanche, parasitic transistor, TD=2e-11)
    /// in a stable common-emitter stage. Exercises the promoted VBIC
    /// internal nodes, the xf delay states, and their charge companions.
    const VBIC_XF_DECK: &str = "\
VBIC whole-system Jacobian consistency testbench

V1 VCC 0 3.3
VIN B 0 DC 0.8 SIN(0.8 0.05 1G 0 0)
RC VCC C 1k
RE E 0 100
Q1 C B E 0 N1

.MODEL N1 NPN LEVEL=4
+ IS=1e-16 IBEI=1e-18 IBEN=5e-15 IBCI=2e-17 IBCN=5e-15 ISP=1e-15 RCX=10
+ RCI=60 RBX=10 RBI=40 RE=2 RS=20 RBP=40 VEF=10 VER=4 IKF=2e-3 ITF=8e-2
+ XTF=20 IKR=2e-4 IKP=2e-4 CJE=1e-13 CJC=2e-14 CJEP=1e-13 CJCP=4e-13 VO=2
+ GAMM=2e-11 HRCF=2 QCO=1e-12 AVC1=2 AVC2=15 TF=10e-12 TR=100e-12 TD=2e-11 RTH=300

.END
";

    /// Legacy Gummel-Poon BJT through the snapshot companion path.
    const GP_BJT_DECK: &str = "\
Legacy GP whole-system Jacobian consistency testbench

V1 VCC 0 5
VIN B 0 DC 0.7
RC VCC C 2k
RE E 0 100
Q1 C B E 0 QN

.MODEL QN NPN IS=1e-15 BF=100 BR=2 CJE=2e-12 CJC=1e-12 TF=3e-10 TR=5e-9

.END
";

    fn matrix_row_label(circuit: &crate::circuit::CircuitData, index: usize) -> String {
        let num_nodes = circuit.num_nodes();
        if index < num_nodes {
            let names = circuit.node_names_sorted();
            names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("node#{}", index + 1))
        } else {
            format!("branch#{}", index - num_nodes + 1)
        }
    }

    /// Assemble the transient system at every coordinate-perturbed point and
    /// compare central FD columns of the true residual against the stamped
    /// matrix. Returns human-readable descriptions of every inconsistent
    /// entry; empty means the assembly is Newton-consistent at `base`.
    fn assembled_jacobian_fd_failures(
        deck: &str,
        method: IntegrationMethod,
        trap_order: u8,
        dt: Value,
        kick: Option<(&str, Value)>,
    ) -> Vec<String> {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        circuit.voltage_sources.set_transient_context(dt, 1e-9);
        circuit.current_sources.set_transient_context(dt, 1e-9);

        let mut base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        if let Some((node, delta)) = kick {
            let id = circuit
                .get_node_by_name(node)
                .expect("kick node exists in the deck");
            base[id - 1] += delta;
        }
        // Settle the device update state (junction-limiter references) at
        // the probe base so the limiters are pass-through for small probes.
        if circuit.has_nonlinear_devices() {
            circuit.update_nonlinear(&base);
            circuit.update_nonlinear(&base);
        }

        let tline_dc_refs = Engine::initialize_tline_history(&mut circuit, &base, 0.0);
        let coupled_tline_refs = Engine::initialize_coupled_tline_history(&mut circuit, &base, 0.0);
        let mut bjt_history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        bjt_history.accepted_dt_prev = dt;
        bjt_history.accepted_dt_prev_prev = dt;
        let mut jfet_history =
            Engine::initialize_jfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        jfet_history.accepted_dt_prev = dt;
        jfet_history.accepted_dt_prev_prev = dt;
        let mut diode_history =
            Engine::initialize_diode_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        diode_history.accepted_dt_prev = dt;
        diode_history.accepted_dt_prev_prev = dt;
        let mut mosfet_history =
            Engine::initialize_mosfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        mosfet_history.accepted_dt_prev = dt;
        mosfet_history.accepted_dt_prev_prev = dt;
        let mut vdmos_history = Engine::initialize_vdmos_history(&circuit, &base);
        vdmos_history.accepted_dt_prev = dt;
        vdmos_history.accepted_dt_prev_prev = dt;
        let mut b3soi_history = Engine::initialize_b3soi_history(&circuit, &base);
        b3soi_history.accepted_dt_prev = dt;
        b3soi_history.accepted_dt_prev_prev = dt;
        let mut bsim3_history = Engine::initialize_bsim3_history(&circuit, &base);
        bsim3_history.accepted_dt_prev = dt;
        bsim3_history.accepted_dt_prev_prev = dt;
        let mut bsim4_history = Engine::initialize_bsim4_history(&circuit, &base);
        bsim4_history.accepted_dt_prev = dt;
        bsim4_history.accepted_dt_prev_prev = dt;
        let mut vbic_snapshot_cache = vec![None; circuit.bjts.devices.len()];
        circuit.set_semiconductor_junction_gmin(
            engine.effective_device_junction_gmin(engine.config.convergence_config.gmin_target),
        );

        let coeff = CompanionCoefficients::for_method(Engine::effective_companion_method(
            method, trap_order,
        ));
        let mosfet_companion_slots = Engine::link_mosfet_companion_slots(&circuit, &matrix);
        let vdmos_companion_slots = Engine::link_vdmos_companion_slots(&circuit, &matrix);
        let ctx = TransientSystemContext {
            #[cfg(feature = "veriloga")]
            abort: &crate::abort_signal::NoAbort,
            source_time_side: crate::circuit::SourceTimeSide::Published,
            coeff: &coeff,
            xyce_one_step: false,
            xyce_one_step_order2: false,
            xyce_static_history: None,
            bsim4_trnqs_coeff: &coeff,
            bjt_history: &bjt_history,
            jfet_history: &jfet_history,
            diode_history: &diode_history,
            mosfet_history: &mosfet_history,
            mosfet_companion_slots: &mosfet_companion_slots,
            vdmos_history: &vdmos_history,
            vdmos_companion_slots: &vdmos_companion_slots,
            b3soi_history: &b3soi_history,
            b3soi_zero_first_transient_charge_derivative: false,
            bsim3_history: &bsim3_history,
            bsim4_history: &bsim4_history,
            suppress_gate_charge: false,
            baseline_diag_gmin: engine.config.convergence_config.gmin_target.max(0.0),
            tline_dc_refs: &tline_dc_refs,
            coupled_tline_refs: &coupled_tline_refs,
            analysis_initial_step: false,
            analysis_final_step: false,
        };

        let size = circuit.matrix_size();
        let time = dt;
        let mut rhs = vec![0.0; size];

        // Stamp at the base point and capture the asserted Jacobian columns
        // A(base)·e_j before any probe overwrites the matrix values.
        engine
            .stamp_transient_system(
                &mut circuit,
                &mut matrix,
                &mut rhs,
                &base,
                time,
                dt,
                &ctx,
                &mut vbic_snapshot_cache,
                true,
                CoreEvaluation::NewCandidate,
                0.0,
                None,
            )
            .expect("base transient system stamps");
        let zeros = vec![0.0; size];
        let mut stamped_columns = Vec::with_capacity(size);
        for j in 0..size {
            let mut unit = vec![0.0; size];
            unit[j] = 1.0;
            stamped_columns.push(
                matrix
                    .residual_vector(&unit, &zeros)
                    .expect("matrix column extraction"),
            );
        }

        let mut failures = Vec::new();
        for j in 0..size {
            let h = 1e-7 * base[j].abs().max(1.0);
            let mut probe = base.clone();
            probe[j] += h;
            engine
                .stamp_transient_system(
                    &mut circuit,
                    &mut matrix,
                    &mut rhs,
                    &probe,
                    time,
                    dt,
                    &ctx,
                    &mut vbic_snapshot_cache,
                    true,
                    CoreEvaluation::NewCandidate,
                    0.0,
                    None,
                )
                .expect("positive transient probe stamps");
            let f_plus = matrix
                .residual_vector(&probe, &rhs)
                .expect("residual at +h probe");

            probe[j] = base[j] - h;
            engine
                .stamp_transient_system(
                    &mut circuit,
                    &mut matrix,
                    &mut rhs,
                    &probe,
                    time,
                    dt,
                    &ctx,
                    &mut vbic_snapshot_cache,
                    true,
                    CoreEvaluation::NewCandidate,
                    0.0,
                    None,
                )
                .expect("negative transient probe stamps");
            let f_minus = matrix
                .residual_vector(&probe, &rhs)
                .expect("residual at -h probe");

            let column_scale = stamped_columns[j]
                .iter()
                .fold(0.0_f64, |acc, value| acc.max(value.abs()));
            for i in 0..size {
                let fd = (f_plus[i] - f_minus[i]) / (2.0 * h);
                let stamped = stamped_columns[j][i];
                let error = (fd - stamped).abs();
                let gate = 1e-6 * column_scale.max(1e-12) + 1e-4 * fd.abs().max(stamped.abs());
                if error > gate {
                    failures.push(format!(
                        "d F[{}] / d x[{}]: stamped {:.9e} vs FD {:.9e} (err {:.3e})",
                        matrix_row_label(&circuit, i),
                        matrix_row_label(&circuit, j),
                        stamped,
                        fd,
                        error,
                    ));
                }
            }
        }
        failures
    }

    fn assert_consistent(
        deck: &str,
        method: IntegrationMethod,
        trap_order: u8,
        dt: Value,
        kick: Option<(&str, Value)>,
    ) {
        let failures = assembled_jacobian_fd_failures(deck, method, trap_order, dt, kick);
        assert!(
            failures.is_empty(),
            "assembled transient matrix is not the Jacobian of the assembled residual \
             (method {:?}, trap order {}, dt {:.1e}, kick {:?}):\n{}",
            method,
            trap_order,
            dt,
            kick,
            failures.join("\n"),
        );
    }

    #[test]
    fn promoted_vbic_assembly_is_newton_consistent_at_small_dt() {
        assert_consistent(VBIC_XF_DECK, IntegrationMethod::Trapezoidal, 2, 2e-12, None);
    }

    #[test]
    fn promoted_vbic_assembly_is_newton_consistent_at_diffamp_scale_dt() {
        // dt/td = 5, the regime where the diffamp deck amplifies per
        // accepted step; trapezoidal and Gear2 both fail there, so both
        // discretizations must prove consistent.
        assert_consistent(VBIC_XF_DECK, IntegrationMethod::Trapezoidal, 2, 1e-10, None);
        assert_consistent(VBIC_XF_DECK, IntegrationMethod::Gear2, 2, 1e-10, None);
    }

    #[test]
    fn promoted_vbic_assembly_is_newton_consistent_at_backward_euler_startup() {
        // Trap order 1 resolves to the backward-Euler companion used on the
        // first accepted points and after every breakpoint restart.
        assert_consistent(VBIC_XF_DECK, IntegrationMethod::Trapezoidal, 1, 2e-12, None);
    }

    #[test]
    fn promoted_vbic_assembly_is_newton_consistent_off_equilibrium() {
        // A base-drive kick moves the BE junction off the solved manifold —
        // the consistency contract must hold at unconverged iterates too,
        // since that is where Newton actually navigates.
        assert_consistent(
            VBIC_XF_DECK,
            IntegrationMethod::Trapezoidal,
            2,
            1e-10,
            Some(("B", 0.03)),
        );
    }

    #[test]
    fn legacy_gp_snapshot_assembly_is_newton_consistent() {
        let private_base = GP_BJT_DECK.replace("BF=100", "BF=100 RB=100 RBM=0");
        for deck in [GP_BJT_DECK, &private_base] {
            assert_consistent(deck, IntegrationMethod::Trapezoidal, 2, 1e-10, None);
            assert_consistent(deck, IntegrationMethod::Gear2, 2, 1e-10, None);
        }
    }
}
