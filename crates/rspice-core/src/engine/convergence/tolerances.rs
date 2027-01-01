//! Convergence tolerances, iteration budgets, and voltage-step checks.

use super::*;
use crate::config::NonlinearPolicy;
#[cfg(test)]
use crate::{SpiceDialect, config::NumericalPolicy};

/// ngspice's `NIiter` floors every Newton call's iteration limit to 100
/// (`niiter.c`: "some convergence issues that get resolved by increasing max
/// iter"), the default ITL1.
const NGSPICE_NIITER_FLOOR: usize = 100;

/// Relative rounding of an assembled row per unit of `sum |J_ij x_j|`, the
/// allowance the charge events give a rounded state: one ulp reading the
/// state, one forming a junction voltage, one in the exponential, with a
/// factor of two to spare.
const SOLVE_ROUNDING: Value = 8.0 * Value::EPSILON;

/// The relative tolerance and absolute-tolerance scale a periodic orbit's
/// refinement certificate holds it to; see
/// [`Engine::periodic_refinement_tolerances`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PeriodicRefinementTolerances {
    pub(crate) reltol: Value,
    /// The LTE absolute tolerance's share of the Newton one, at most one.
    abstol_scale: Value,
}

impl PeriodicRefinementTolerances {
    /// The absolute tolerance of an unknown whose Newton absolute tolerance
    /// is `physical`, in that unknown's units.
    pub(crate) fn abstol(&self, physical: Value) -> Value {
        (physical * self.abstol_scale).max(Value::MIN_POSITIVE)
    }
}

impl Engine {
    /// The direct DC operating-point Newton's budget: ITL1 as authored, with
    /// ngspice's floor of 100. Past it the operating point belongs to the
    /// homotopy aids, as in ngspice's `CKTop`.
    #[inline]
    pub(in crate::engine::convergence) fn dc_direct_newton_budget(&self) -> usize {
        self.config.max_iterations.max(NGSPICE_NIITER_FLOOR)
    }

    /// The Newton budget of one dynamic GMIN stage: ITL2, with the floor
    /// ngspice's `NIiter` applies to it (`dynamic_gmin` calls
    /// `NIiter(ckt, ckt->CKTdcTrcvMaxIter)`).
    #[inline]
    pub(in crate::engine::convergence) fn gmin_stage_newton_budget(&self) -> usize {
        self.config
            .dc_transfer_max_iterations
            .max(NGSPICE_NIITER_FLOOR)
    }

    #[inline]
    pub(in crate::engine::convergence) fn nonlinear_iteration_budget(
        &self,
        multiplier: usize,
    ) -> usize {
        self.config.max_iterations.saturating_mul(multiplier).max(1)
    }

    #[inline]
    pub(in crate::engine::convergence) fn continuation_iteration_budget(
        &self,
        multiplier: usize,
        minimum: usize,
    ) -> usize {
        self.nonlinear_iteration_budget(multiplier)
            .max(minimum)
            .min(Self::MAX_CONTINUATION_CORRECTOR_ITERS)
    }

    #[inline]
    pub(in crate::engine::convergence) fn sanitize_positive_tolerance(
        value: Value,
        fallback: Value,
    ) -> Value {
        if value.is_finite() && value > 0.0 {
            value
        } else {
            fallback
        }
    }

    #[inline]
    pub(crate) fn voltage_reltol(&self) -> Value {
        self.config.resolved_voltage_reltol()
    }

    #[inline]
    pub(crate) fn voltage_abstol(&self) -> Value {
        self.config.resolved_voltage_abstol()
    }

    #[inline]
    pub(crate) fn current_abstol(&self) -> Value {
        Self::sanitize_positive_tolerance(self.config.convergence_config.current_abstol, 1e-12)
    }

    #[inline]
    pub(crate) fn charge_abstol(&self) -> Value {
        Self::sanitize_positive_tolerance(
            self.config.convergence_config.charge_abstol,
            crate::constants::CHGTOL,
        )
    }

    #[inline]
    pub(crate) fn transient_trtol(&self) -> Value {
        // Xyce's StepErrorControl accepts normalized DAE-Q error at one, where
        // SPICE's CKTterr applies the independent TRTOL multiplier. RSpice's
        // device charge estimators feed the same accepted-history Q error into
        // each controller. The controller supplies the multiplier.
        Self::sanitize_positive_tolerance(
            self.config.resolved_transient_trtol(),
            self.config
                .resolved_transient_numerical_policy()
                .timestep
                .default_trtol(),
        )
    }

    #[inline]
    pub(crate) fn transient_lte_reltol(&self) -> Value {
        self.config.resolved_transient_lte_reltol()
    }

    #[inline]
    pub(crate) fn transient_lte_abstol(&self) -> Value {
        self.config.resolved_transient_lte_abstol()
    }

    /// The tolerances a periodic orbit's time discretization is held to when
    /// shooting compares it with its refinement: the one rule native and
    /// event shooting both read. Spectre derives a PSS's LTE tolerances from
    /// its Newton tolerances (`lteratio`) and its steady-state tolerances
    /// from the LTE tolerances (`steadyratio`), so the mesh answers to the
    /// LTE tolerances a deck states (TIMEINT RELTOL and ABSTOL), and never to
    /// a looser bound than the Newton tolerances its traversals solve to.
    pub(crate) fn periodic_refinement_tolerances(&self) -> PeriodicRefinementTolerances {
        PeriodicRefinementTolerances {
            reltol: self.voltage_reltol().min(self.transient_lte_reltol()),
            abstol_scale: (self.transient_lte_abstol() / self.voltage_abstol()).min(1.0),
        }
    }

    #[inline]
    pub(crate) fn transient_nonlinear_reltol(&self) -> Value {
        self.config.resolved_transient_nonlinear_reltol()
    }

    #[inline]
    pub(crate) fn transient_nonlinear_abstol(&self) -> Value {
        self.config.resolved_transient_nonlinear_abstol()
    }

    #[inline]
    pub(crate) fn transient_nonlinear_deltaxtol(&self) -> Value {
        self.config
            .transient_nonlinear_deltaxtol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(
                match self.config.resolved_transient_numerical_policy().nonlinear {
                    NonlinearPolicy::Xyce => 0.33,
                    NonlinearPolicy::Native | NonlinearPolicy::Ngspice => 1.0,
                },
            )
    }

    #[inline]
    pub(crate) fn transient_nonlinear_rhstol(&self) -> Value {
        self.config
            .transient_nonlinear_rhstol
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(
                || match self.config.resolved_transient_numerical_policy().nonlinear {
                    NonlinearPolicy::Xyce => 1.0e-2,
                    NonlinearPolicy::Native | NonlinearPolicy::Ngspice => self.current_abstol(),
                },
            )
    }

    /// Resolve the transient `ENFORCEDEVICECONV` status-test policy.
    ///
    /// Xyce's option metadata advertises zero for this field, but that is not
    /// the runtime default: `NLParams` initializes device convergence to true
    /// and its transient-default block leaves that value unchanged.  Preserve
    /// an explicit `.OPTIONS NONLIN-TRAN ENFORCEDEVICECONV=0`, while keeping
    /// the constructor default enabled for every solver.
    #[inline]
    pub(crate) fn transient_enforce_device_convergence(&self) -> bool {
        self.config
            .transient_enforce_device_convergence
            .unwrap_or(true)
    }

    /// Build Xyce's immutable transient nonlinear-update weights.
    ///
    /// Xyce 7.10 NOX computes these weights once, at nonlinear iteration zero,
    /// from the initial timepoint iterate and the previously accepted solution.
    /// It then reuses them for every subsequent update at that timepoint.
    pub(crate) fn transient_newton_update_weights(
        &self,
        initial: &[Value],
        accepted: &[Value],
    ) -> Option<Vec<Value>> {
        if self.config.resolved_transient_numerical_policy().nonlinear != NonlinearPolicy::Xyce
            || initial.len() != accepted.len()
        {
            return None;
        }

        let reltol = self.transient_nonlinear_reltol();
        let abstol = self.transient_nonlinear_abstol();
        Some(
            initial
                .iter()
                .zip(accepted)
                .map(|(&initial, &accepted)| reltol * initial.abs().max(accepted.abs()) + abstol)
                .collect(),
        )
    }

    /// Test a transient Newton correction using the active solver's update
    /// contract. Xyce applies its frozen weighted max norm to every MNA
    /// unknown, including branch currents and private device states, and does
    /// not allow the iteration-zero update test to declare convergence.
    #[inline]
    pub(crate) fn transient_newton_update_convergence_met(
        &self,
        old: &[Value],
        new: &[Value],
        node_count: usize,
        xyce_weights: Option<&[Value]>,
        iteration: usize,
    ) -> bool {
        if old.len() != new.len() || old.iter().chain(new.iter()).any(|v| !v.is_finite()) {
            return false;
        }

        if self.config.resolved_transient_numerical_policy().nonlinear == NonlinearPolicy::Xyce {
            if iteration == 0 {
                return false;
            }
            return self
                .transient_newton_weighted_update_norm(old, new, xyce_weights)
                .is_some_and(|norm| norm < self.transient_nonlinear_deltaxtol());
        }

        let limit = node_count.min(old.len()).min(new.len());
        Self::check_voltage_convergence_with_tolerances(
            &old[..limit],
            &new[..limit],
            self.voltage_abstol(),
            self.voltage_reltol(),
        )
    }

    /// The norm the transient Newton update test judges one correction by:
    /// Xyce's frozen weighted maximum norm, held to `DELTAXTOL`, or in the
    /// native and ngspice solvers the largest node change over its
    /// tolerance `abstol + reltol * max(|new|, |old|)`, held to 1. Infinite,
    /// never NaN, where the update is not finite or Xyce has no weights.
    pub(crate) fn transient_newton_update_norm(
        &self,
        old: &[Value],
        new: &[Value],
        node_count: usize,
        xyce_weights: Option<&[Value]>,
    ) -> Value {
        if self.config.resolved_transient_numerical_policy().nonlinear == NonlinearPolicy::Xyce {
            return self
                .transient_newton_weighted_update_norm(old, new, xyce_weights)
                .unwrap_or(Value::INFINITY);
        }
        let abstol = Self::sanitize_positive_tolerance(self.voltage_abstol(), 1e-12);
        let reltol = Self::sanitize_positive_tolerance(self.voltage_reltol(), 1e-3);
        old.iter()
            .zip(new)
            .take(node_count)
            .map(|(&old, &new)| {
                let change = (new - old).abs() / (abstol + reltol * new.abs().max(old.abs()));
                if change.is_nan() {
                    Value::INFINITY
                } else {
                    change
                }
            })
            .fold(0.0, Value::max)
    }

    /// Compute Xyce's frozen weighted maximum norm for one transient Newton
    /// correction. Returning the norm (rather than only a boolean) lets the
    /// ordered NOX status tests apply both DELTAXTOL and SMALLUPDATETOL to the
    /// same canonical quantity.
    pub(crate) fn transient_newton_weighted_update_norm(
        &self,
        old: &[Value],
        new: &[Value],
        xyce_weights: Option<&[Value]>,
    ) -> Option<Value> {
        if self.config.resolved_transient_numerical_policy().nonlinear != NonlinearPolicy::Xyce
            || old.len() != new.len()
            || old.iter().chain(new.iter()).any(|value| !value.is_finite())
        {
            return None;
        }
        let weights = xyce_weights.filter(|weights| weights.len() == old.len())?;
        old.iter()
            .zip(new)
            .zip(weights)
            .try_fold(0.0_f64, |norm, ((&old, &new), &weight)| {
                if !weight.is_finite() || weight <= 0.0 {
                    None
                } else {
                    Some(norm.max((new - old).abs() / weight))
                }
            })
    }

    /// Compute Xyce DampedNewton's frozen weighted maximum norm directly from
    /// the linear solver's Newton correction. DampedNewton norms its search
    /// direction before adding it to the iterate; reconstructing the
    /// correction as `candidate - iterate` can lose low bits through
    /// cancellation. Xyce's NOX path deliberately uses that reconstructed
    /// update instead and must continue through
    /// [`Self::transient_newton_weighted_update_norm`].
    pub(crate) fn transient_newton_weighted_correction_norm(
        &self,
        correction: &[Value],
        xyce_weights: Option<&[Value]>,
    ) -> Option<Value> {
        if self.config.resolved_transient_numerical_policy().nonlinear != NonlinearPolicy::Xyce
            || correction.iter().any(|value| !value.is_finite())
        {
            return None;
        }
        let weights = xyce_weights.filter(|weights| weights.len() == correction.len())?;
        correction
            .iter()
            .zip(weights)
            .try_fold(0.0_f64, |norm, (&correction, &weight)| {
                if !weight.is_finite() || weight <= 0.0 {
                    None
                } else {
                    Some(norm.max(correction.abs() / weight))
                }
            })
    }

    #[inline]
    pub(crate) fn residual_reltol(&self) -> Value {
        let configured = self.config.convergence_config.residual_reltol;
        if configured.is_finite() && configured > 0.0 {
            configured
        } else {
            self.voltage_reltol()
        }
    }

    /// Test in physical coordinates, against the two actual iterates. A
    /// predictor or a fixed set of Newton weights can be much larger.
    #[inline]
    pub(in crate::engine) fn nature_update_converged(
        &self,
        circuit: &CircuitData,
        old: &[Value],
        new: &[Value],
    ) -> bool {
        if circuit.nature_tolerances.is_empty() {
            return true;
        }
        let (absolute, relative) = (self.voltage_abstol(), self.voltage_reltol());
        circuit.nature_tolerances.iter().all(|(&node, row)| {
            let Some(limit) = row.limits.potential else {
                return true;
            };
            let (Some(&a), Some(&b)) = (old.get(node - 1), new.get(node - 1)) else {
                return false;
            };
            a.is_finite()
                && b.is_finite()
                && (b - a).abs() <= absolute.min(limit) + relative * a.abs().max(b.abs())
        })
    }

    /// Only for a fresh physical load at the candidate. An affine residual
    /// of the preceding Newton system measures the linear solve instead.
    #[inline]
    pub(in crate::engine) fn nature_kcl_converged(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        point: &[Value],
        rhs: &[Value],
        direct: bool,
    ) -> bool {
        if !circuit.has_nature_flow_limits {
            return true;
        }
        let (absolute, relative) = (self.current_abstol(), self.residual_reltol());
        circuit.nature_tolerances.iter().all(|(&node, data)| {
            let Some(limit) = data.limits.flow else {
                return true;
            };
            let row = node - 1;
            let Some(&source) = rhs.get(row) else {
                return false;
            };
            let imbalance = if direct {
                source
            } else {
                let Ok(product) = matrix.row_product_from_column(row, 0, point) else {
                    return false;
                };
                product - source
            };
            let peak = data
                .analog_peak
                .max(data.mixed_peak)
                .max(data.generated_peak);
            if !peak.is_finite() || !imbalance.is_finite() {
                return false;
            }
            let tolerance = absolute.min(limit) + relative * peak;
            if imbalance.abs() <= tolerance {
                return true;
            }
            // A large C/dt can turn the spacing of adjacent representable
            // potentials into more than the entire externally applied current.
            // Bound that error in amperes, only on a failed row. Never use
            // the magnitude of the affine companion as a physical current.
            //
            // The bound is what a certified linear solve can leave of the
            // row. Asked for less, a MOS gate restarted at 10 zs never
            // passed: Newton moved it between two adjacent potentials, and
            // the charge evaluated at either missed by 1.2 ulps of the terms.
            let Ok(entries) = matrix.row_entries(row) else {
                return false;
            };
            let certified = rspice_matrix::certified_backward_error(entries.len());
            let mut rounding = 0.0;
            for (column, conductance) in entries {
                if column >= circuit.num_nodes()
                    || circuit.non_electrical_state_nodes.contains(&(column + 1))
                {
                    continue;
                }
                let Some(&volts) = point.get(column) else {
                    return false;
                };
                rounding += (certified * volts.abs()) * conductance.abs();
            }
            rounding.is_finite() && imbalance.abs() <= rounding.max(tolerance)
        })
    }

    #[inline]
    pub(crate) fn device_convergence_criteria(&self) -> NonlinearConvergenceCriteria {
        NonlinearConvergenceCriteria::new(
            self.voltage_abstol(),
            self.current_abstol(),
            self.voltage_reltol(),
        )
    }

    /// Whether every device accepts the iterate `solution`, which solving
    /// `matrix` x = `rhs` produced; `voltage_converged` says it passed the
    /// node update test.
    ///
    /// A device's absolute voltage-step test can ask for less than the solve
    /// resolves. Under VNTOL=1e-15, a diode at 0.62 V behind a 0.5 ohm RS
    /// steps by up to 4e-14 V from one converged iterate to the next, and
    /// whether Newton ever lands a step under 1e-15 V depends on how the
    /// platform rounds. So once the update test passes, a device that refuses
    /// is asked again, tolerating the rounding the solve leaves in a voltage
    /// between two nodes ([`Self::solve_voltage_resolution`]).
    pub(in crate::engine) fn devices_converged_after_solve(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &[Value],
        voltage_converged: bool,
    ) -> bool {
        let criteria = self.device_convergence_criteria();
        if circuit.nonlinear_converged(criteria) {
            return true;
        }
        // The extra solve is worth it only when a voltage step is all that
        // keeps a device from accepting.
        if !voltage_converged
            || !circuit.nonlinear_converged(criteria.with_voltage_resolution(Value::MAX))
        {
            return false;
        }
        let resolution = Self::solve_voltage_resolution(circuit, matrix, rhs, solution);
        resolution > 0.0
            && circuit.nonlinear_converged(criteria.with_voltage_resolution(resolution))
    }

    /// The rounding a solve of `matrix` x = `rhs` leaves in a voltage between
    /// two nodes of its solution `solution`.
    ///
    /// A row balances only to the rounding of its terms, [`SOLVE_ROUNDING`]
    /// times `sum_j |J_ij x_j| + |rhs_i|`, and the factors carry those row
    /// errors to the unknowns. A node pair tied by a stiff conductance and
    /// held to ground by a weak one moves together by the row error over the
    /// weak conductance: 0.62 V on each side of a 2 S RS gives 4e-15 A,
    /// which the 7 mS junction turns into 1e-12 V. A voltage between two
    /// nodes takes up to twice the largest node error. Zero when the solve
    /// fails.
    fn solve_voltage_resolution(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &[Value],
    ) -> Value {
        if solution.len() != rhs.len() {
            return 0.0;
        }
        let magnitudes: Vec<Value> = matrix
            .stored_entries()
            .map(|(_, _, value)| value.abs())
            .collect();
        let state: Vec<Value> = solution.iter().map(|value| value.abs()).collect();
        let mut terms = Vec::new();
        if matrix
            .matrix_vector_product_with_values_into(&magnitudes, &state, &mut terms)
            .is_err()
        {
            return 0.0;
        }
        let row_rounding: Vec<Value> = terms
            .iter()
            .zip(rhs)
            .map(|(terms, rhs)| SOLVE_ROUNDING * (terms + rhs.abs()))
            .collect();
        let mut carried = Vec::new();
        if matrix
            .solve_into_with_factorization(
                &row_rounding,
                &mut carried,
                crate::solver::FactorizationRequest::Automatic,
            )
            .is_err()
        {
            return 0.0;
        }
        let nodes = circuit.num_nodes().min(carried.len());
        let largest = carried[..nodes]
            .iter()
            .fold(0.0, |largest: Value, error| largest.max(error.abs()));
        if largest.is_finite() {
            2.0 * largest
        } else {
            0.0
        }
    }

    /// Device convergence criteria for a transient Newton solve. Xyce's
    /// transient update test weighs every MNA unknown, private device states
    /// included ([`Self::transient_newton_update_convergence_met`]), so its
    /// devices add no internal-node test of their own.
    #[inline]
    pub(crate) fn transient_device_convergence_criteria(&self) -> NonlinearConvergenceCriteria {
        let criteria = self.device_convergence_criteria();
        if self.config.resolved_transient_numerical_policy().nonlinear == NonlinearPolicy::Xyce {
            criteria.with_internal_nodes_in_update_test()
        } else {
            criteria
        }
    }

    #[inline]
    pub(crate) fn node_voltage_convergence_met(
        &self,
        old: &[Value],
        new: &[Value],
        node_count: usize,
    ) -> bool {
        if old.len() != new.len() || old.iter().chain(new.iter()).any(|v| !v.is_finite()) {
            return false;
        }

        let limit = node_count.min(old.len()).min(new.len());
        Self::check_voltage_convergence_with_tolerances(
            &old[..limit],
            &new[..limit],
            self.voltage_abstol(),
            self.voltage_reltol(),
        )
    }

    /// Apply the nonlinear update status test for a DC Newton solve.
    ///
    /// Xyce recomputes DC weights at every nonlinear iteration from the new
    /// candidate and the fixed accepted/startup solution in DataStore. It
    /// measures every MNA unknown, including voltage-source branch currents,
    /// and deliberately prevents convergence on nonlinear iteration zero.
    pub(crate) fn dc_newton_update_convergence_met(
        &self,
        old: &[Value],
        new: &[Value],
        accepted: &[Value],
        node_count: usize,
        iteration: usize,
    ) -> bool {
        if self.config.resolved_numerical_policy().nonlinear != NonlinearPolicy::Xyce {
            return self.node_voltage_convergence_met(old, new, node_count);
        }
        if iteration == 0
            || old.len() != new.len()
            || new.len() != accepted.len()
            || old
                .iter()
                .chain(new)
                .chain(accepted)
                .any(|value| !value.is_finite())
        {
            return false;
        }

        const XYCE_DC_RELTOL: Value = 1.0e-3;
        const XYCE_DC_ABSTOL: Value = 1.0e-12;
        const XYCE_DC_DELTAXTOL: Value = 1.0;
        old.iter()
            .zip(new)
            .zip(accepted)
            .all(|((&old_value, &new_value), &accepted_value)| {
                let weight =
                    XYCE_DC_RELTOL * new_value.abs().max(accepted_value.abs()) + XYCE_DC_ABSTOL;
                (new_value - old_value).abs() / weight < XYCE_DC_DELTAXTOL
            })
    }

    /// Check voltage convergence using explicit absolute and relative tolerances.
    ///
    /// Criterion: `|ΔV| <= VABSTOL + RELTOL * max(|Vnew|, |Vold|)`
    pub(crate) fn check_voltage_convergence_with_tolerances(
        old: &[Value],
        new: &[Value],
        voltage_abstol: Value,
        voltage_reltol: Value,
    ) -> bool {
        if old.len() != new.len() {
            return false;
        }
        let abstol = Self::sanitize_positive_tolerance(voltage_abstol, 1e-12);
        let reltol = Self::sanitize_positive_tolerance(voltage_reltol, 1e-3);

        for (&v_old, &v_new) in old.iter().zip(new.iter()) {
            if !v_old.is_finite() || !v_new.is_finite() {
                return false;
            }

            let delta = (v_new - v_old).abs();
            let limit = abstol + reltol * v_new.abs().max(v_old.abs());
            if delta > limit {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_node_tests_limit_companion_rounding_to_representable_physical_voltages() {
        let mut circuit = CircuitData::new();
        let a = circuit.get_or_create_node("a");
        let b = circuit.get_or_create_node("b");
        circuit.has_nature_flow_limits = true;
        circuit.nature_tolerances.entry(a).or_default().limits.flow = Some(1e-20);
        let engine = Engine::default();
        // At one volt the smallest change across this 10 mF companion
        // at dt = 1 ps is already larger than a microamp.
        let g = 1.0e-2 / 1.0e-12;
        let matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, g), (0, 1, -g)]).unwrap();
        let accepts = |circuit: &CircuitData, point: &[f64], residual| {
            engine.nature_kcl_converged(circuit, &matrix, point, &[residual, 0.], true)
        };
        assert!(accepts(&circuit, &[1., 1.], 1e-6));
        // Each of the row's two terms is `g` at one volt.
        let certified = rspice_matrix::certified_backward_error(2) * 2.0 * g;
        assert!(accepts(&circuit, &[1., 1.], 0.99 * certified));
        assert!(!accepts(&circuit, &[1., 1.], 1.01 * certified));
        assert!(!accepts(&circuit, &[0., 0.], 1e-19));
        assert!(!accepts(&circuit, &[1., 1.], f64::NAN));
        circuit.non_electrical_state_nodes.insert(b);
        assert!(!accepts(&circuit, &[0., 1.], 1e-6));
    }

    #[test]
    fn physical_node_tests_are_independent_of_weights_and_raw_residuals() {
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("p");
        circuit.has_nature_flow_limits = true;
        circuit.nature_tolerances.entry(node).or_default().limits =
            rspice_veriloga_runtime::NatureTolerances {
                potential: Some(1e-18),
                flow: Some(1e-24),
            };
        let matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)]).unwrap();
        let root = 3.0_f64.ln() / 1e10;
        for policy in [NumericalPolicy::NATIVE, NumericalPolicy::XYCE] {
            let mut engine = Engine::default();
            engine.config.numerical_policy = Some(policy);
            engine.config.convergence_config.voltage_reltol = 1e-6;
            engine.config.convergence_config.residual_reltol = 1e-6;
            for (from, to, step_ok, flow_ok) in [
                (0.0, 0.5, true, false),
                (4.0, 0.0, false, true),
                (0.1, 0.0, true, true),
            ] {
                let a = root * (1.0 + from * 1e-6);
                let b = root * (1.0 + to * 1e-6);
                let leaves = ((b * 1e10).exp() - 4.0) * 1e-14;
                let enters = 1e-14_f64;
                let error = leaves + enters;
                let scale = leaves.abs().max(enters);
                let step_ratio = (b - a).abs() / (1e-18 + 1e-6 * a.abs().max(b.abs()));
                let kcl_ratio = error.abs() / (1e-24 + 1e-6 * scale);
                assert_eq!(step_ratio <= 1.0, step_ok);
                assert_eq!(kcl_ratio <= 1.0, flow_ok);
                circuit.nature_tolerances.get_mut(&node).unwrap().mixed_peak = scale;
                assert_eq!(
                    engine.nature_update_converged(&circuit, &[a], &[b]),
                    step_ok
                );
                for (direct, rhs) in [(true, -error), (false, b - error)] {
                    assert_eq!(
                        engine.nature_kcl_converged(&circuit, &matrix, &[b], &[rhs], direct),
                        flow_ok
                    );
                }
            }
            // Global bounds can tighten the local ones. A declared zero
            // permits exact equality and never needs a 0/0 sentinel.
            engine.config.convergence_config.voltage_abstol = 1e-21;
            engine.config.convergence_config.current_abstol = 1e-27;
            circuit.nature_tolerances.get_mut(&node).unwrap().mixed_peak = 0.0;
            assert!(!engine.nature_update_converged(&circuit, &[0.0], &[1e-20]));
            assert!(!engine.nature_kcl_converged(&circuit, &matrix, &[0.0], &[1e-26], true));
            let row = circuit.nature_tolerances.get_mut(&node).unwrap();
            row.limits.potential = Some(0.0);
            row.limits.flow = Some(0.0);
            for (value, pass) in [(0.0, true), (1e-30, false)] {
                assert_eq!(
                    engine.nature_update_converged(&circuit, &[0.0], &[value]),
                    pass
                );
                assert_eq!(
                    engine.nature_kcl_converged(&circuit, &matrix, &[0.0], &[value], true),
                    pass
                );
            }
            let row = circuit.nature_tolerances.get_mut(&node).unwrap();
            row.limits.potential = Some(1e-18);
            row.limits.flow = Some(1e-24);
        }
    }

    #[test]
    fn node_voltage_convergence_ignores_branch_current_unknowns() {
        let engine = Engine::default();
        let previous = [1.0, -2.0, 0.0, 0.0];
        let next = [1.0 + 1e-8, -2.0 - 1e-8, 1.0e3, -1.0e3];

        assert!(engine.node_voltage_convergence_met(&previous, &next, 2));
    }

    #[test]
    fn node_voltage_convergence_rejects_node_voltage_motion() {
        let engine = Engine::default();
        let previous = [1.0, -2.0, 0.0, 0.0];
        let next = [1.0 + 1e-1, -2.0, 0.0, 0.0];

        assert!(!engine.node_voltage_convergence_met(&previous, &next, 2));
    }

    #[test]
    fn node_voltage_convergence_rejects_non_finite_solution_entries() {
        let engine = Engine::default();
        let previous = [1.0, -2.0, 0.0];
        let next = [1.0, -2.0, Value::NAN];

        assert!(!engine.node_voltage_convergence_met(&previous, &next, 2));
    }

    #[test]
    fn xyce_dc_update_uses_fixed_accepted_reference_and_full_mna_vector() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);

        assert!(!engine.dc_newton_update_convergence_met(
            &[0.0, 0.0],
            &[0.0, 0.0],
            &[0.0, 0.0],
            1,
            0,
        ));
        assert!(engine.dc_newton_update_convergence_met(
            &[0.0, 0.0],
            &[5.0e-4, 0.0],
            &[1.0, 0.0],
            1,
            1,
        ));
        assert!(!engine.dc_newton_update_convergence_met(
            &[0.0, 0.0],
            &[5.0e-4, 1.0e-6],
            &[1.0, 0.0],
            1,
            1,
        ));
    }

    #[test]
    fn xyce_timeint_defaults_are_independent_from_newton_tolerances() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);
        engine.config.convergence_config.voltage_reltol = 0.25;
        engine.config.convergence_config.voltage_abstol = 0.5;

        assert_eq!(engine.transient_lte_reltol(), 1.0e-3);
        assert_eq!(engine.transient_lte_abstol(), 1.0e-6);

        engine.config.transient_lte_reltol = Some(2.0e-5);
        engine.config.transient_lte_abstol = Some(3.0e-8);
        assert_eq!(engine.transient_lte_reltol(), 2.0e-5);
        assert_eq!(engine.transient_lte_abstol(), 3.0e-8);
    }

    #[test]
    fn native_timeint_defaults_retain_legacy_newton_tolerance_fallbacks() {
        for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
            let mut engine = Engine::default();
            engine.config.spice_dialect = dialect;
            engine.config.convergence_config.voltage_reltol = 0.25;
            engine.config.convergence_config.voltage_abstol = 0.5;

            assert_eq!(engine.transient_lte_reltol(), 0.25);
            assert_eq!(engine.transient_lte_abstol(), 0.5);
        }
    }

    #[test]
    fn transient_nonlinear_tolerance_fallbacks_are_policy_specific() {
        let mut engine = Engine::default();
        engine.config.convergence_config.voltage_reltol = 0.25;
        engine.config.convergence_config.voltage_abstol = 0.5;
        engine.config.convergence_config.current_abstol = 0.75;

        for policy in [NumericalPolicy::NATIVE, NumericalPolicy::NGSPICE] {
            engine.config.numerical_policy = Some(policy);
            assert_eq!(engine.transient_nonlinear_reltol(), 0.25);
            assert_eq!(engine.transient_nonlinear_abstol(), 0.5);
            assert_eq!(engine.transient_nonlinear_deltaxtol(), 1.0);
            assert_eq!(engine.transient_nonlinear_rhstol(), 0.75);
            assert!(engine.transient_enforce_device_convergence());
        }

        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);
        assert_eq!(engine.transient_nonlinear_reltol(), 1.0e-2);
        assert_eq!(engine.transient_nonlinear_abstol(), 1.0e-6);
        assert_eq!(engine.transient_nonlinear_deltaxtol(), 0.33);
        assert_eq!(engine.transient_nonlinear_rhstol(), 1.0e-2);
        assert!(engine.transient_enforce_device_convergence());

        // Unstated, TRTOL is LTspice's 2 and ngspice's 7, and Xyce, which has
        // none, steps by the bound itself whatever is stated.
        for (policy, unstated, stated) in [
            (NumericalPolicy::NATIVE, 2.0, 3.0),
            (NumericalPolicy::NGSPICE, 7.0, 3.0),
            (NumericalPolicy::XYCE, 1.0, 1.0),
        ] {
            engine.config.numerical_policy = Some(policy);
            engine.config.transient_trtol = None;
            assert_eq!(engine.transient_trtol(), unstated, "{policy:?}");
            engine.config.transient_trtol = Some(3.0);
            assert_eq!(engine.transient_trtol(), stated, "{policy:?}");
        }

        engine.config.transient_enforce_device_convergence = Some(false);
        assert!(!engine.transient_enforce_device_convergence());
        engine.config.transient_enforce_device_convergence = Some(true);
        assert!(engine.transient_enforce_device_convergence());
    }

    #[test]
    fn xyce_transient_newton_update_honors_nonlin_tran_options() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);
        engine.config.transient_nonlinear_reltol = Some(0.5);
        engine.config.transient_nonlinear_abstol = Some(0.25);
        engine.config.transient_nonlinear_deltaxtol = Some(0.2);

        let initial = [2.0];
        let accepted = [1.0];
        let weights = engine
            .transient_newton_update_weights(&initial, &accepted)
            .expect("Xyce weights");
        assert_eq!(weights, vec![1.25]);
        assert!(engine.transient_newton_update_convergence_met(
            &initial,
            &[2.24],
            1,
            Some(&weights),
            1,
        ));
        assert!(!engine.transient_newton_update_convergence_met(
            &initial,
            &[2.25],
            1,
            Some(&weights),
            1,
        ));
    }

    #[test]
    fn xyce_transient_newton_update_uses_frozen_full_vector_weights() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);
        engine.config.convergence_config.voltage_reltol = 1.0e-4;
        engine.config.convergence_config.voltage_abstol = 1.0e-6;

        let initial = [0.5, 1.0e-3];
        let accepted = [0.4, 0.0];
        let weights = engine
            .transient_newton_update_weights(&initial, &accepted)
            .expect("Xyce weights");
        assert_eq!(
            weights,
            vec![1.0e-2 * 0.5 + 1.0e-6, 1.0e-2 * 1.0e-3 + 1.0e-6]
        );
        assert!(!engine.transient_newton_update_convergence_met(
            &initial,
            &[0.5, 1.0e-3],
            1,
            Some(&weights),
            0,
        ));
        assert!(engine.transient_newton_update_convergence_met(
            &initial,
            &[0.500_1, 1.003e-3],
            1,
            Some(&weights),
            1,
        ));
        assert!(!engine.transient_newton_update_convergence_met(
            &initial,
            &[0.500_1, 1.004e-3],
            1,
            Some(&weights),
            1,
        ));

        // The denominator remains tied to the initial timepoint scale even
        // after an intermediate Newton iterate grows by orders of magnitude.
        assert!(!engine.transient_newton_update_convergence_met(
            &[1.0e3, 1.0e-3],
            &[1.0e3 + 1.0, 1.0e-3],
            1,
            Some(&weights),
            2,
        ));
    }

    #[test]
    fn xyce_transient_norm_preserves_raw_dense_and_sparse_solver_corrections() {
        let mut engine = Engine::default();
        engine.config.numerical_policy = Some(NumericalPolicy::XYCE);
        let weights = [1.0];
        let mut matrix = crate::solver::StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)])
            .expect("build correction probe matrix");
        let dense_correction = matrix.solve_dense(&[1.0]).expect("dense correction solve");
        let mut sparse_correction = Vec::new();
        matrix
            .solve_into(&[1.0], &mut sparse_correction)
            .expect("sparse correction solve");

        let iterate = (1_u64 << 54) as Value;
        for correction in [dense_correction, sparse_correction] {
            assert_eq!(correction, [1.0]);
            assert_eq!(
                engine.transient_newton_weighted_correction_norm(&correction, Some(&weights)),
                Some(1.0)
            );
            let candidate = [iterate + correction[0]];
            assert_eq!(candidate, [iterate]);
            assert_eq!(
                engine.transient_newton_weighted_update_norm(
                    &[iterate],
                    &candidate,
                    Some(&weights),
                ),
                Some(0.0)
            );
        }
    }
}
