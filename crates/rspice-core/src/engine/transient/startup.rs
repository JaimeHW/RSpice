use super::super::convergence::AcceptedTransientOperatingPointContract;
use super::super::core::{DcOpStartup, StartupVoltageConstraint};
use super::super::logic_levels::LogicLevels;
use super::{
    AbortSignal, AnalysisCommand, Engine, Netlist, SOURCE_ACTIVE_DELTA, STARTUP_RECOVERY_DELTA_V,
    SimulationError, SpiceDialect, Value,
};

pub(super) mod accuracy;
mod held_capacitors;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InitialSolutionMode {
    TransientOperatingPoint,
    DcOperatingPoint,
    RobustDcFallback,
    LinearizedSeed,
}

const STARTUP_WARMUP_MIN_GMIN: Value = 1.0e-18;
const STARTUP_WARMUP_MAX_GMIN: Value = 1.0e-15;
// Keep startup warmup bounded, but allow normal 5 V/12 V rails to settle
// through the same per-iteration voltage clamp used to avoid runaway states.
const STARTUP_WARMUP_MIN_ITERS: usize = 16;
const STARTUP_WARMUP_MAX_ITERS: usize = 96;
const STARTUP_WARMUP_MAX_DELTA_V: Value = 2e-1;

impl Engine {
    #[inline]
    fn startup_warmup_iteration_budget(&self) -> usize {
        self.config
            .max_iterations
            .clamp(STARTUP_WARMUP_MIN_ITERS, STARTUP_WARMUP_MAX_ITERS)
    }

    #[inline]
    fn startup_warmup_conditioning_gmin(&self, circuit: &crate::circuit::CircuitData) -> Value {
        self.dc_nodal_gmin_floor(circuit)
            .clamp(STARTUP_WARMUP_MIN_GMIN, STARTUP_WARMUP_MAX_GMIN)
    }

    fn apply_inductor_element_initial_conditions(
        circuit: &crate::circuit::CircuitData,
        solution: &mut [Value],
    ) -> bool {
        let num_nodes = circuit.num_nodes();
        let mut applied = false;
        for (ind_idx, ic) in circuit.inductors.ic.iter().enumerate() {
            let Some(ic) = ic else {
                continue;
            };
            let branch = circuit.inductors.branch_indices[ind_idx];
            if branch == 0 {
                continue;
            }
            if let Some(slot) = solution.get_mut(num_nodes + branch - 1) {
                *slot = *ic;
                applied = true;
            }
        }
        applied
    }

    fn grounded_capacitor_startup_voltage_hints(
        circuit: &crate::circuit::CircuitData,
        dc_solution: &[Value],
    ) -> Vec<(usize, Value)> {
        let mut hints = Vec::new();
        for (cap_idx, cap) in circuit.capacitors.stamps.iter().enumerate() {
            // A Xyce `IC=` capacitor already owns an ideal-voltage branch
            // equation during the transient operating point. Replacing one
            // of its terminal KCL rows with the same value as a NODESET-style
            // hint would duplicate the constraint and leave the capacitor
            // branch current underdetermined during fallback startup.
            if circuit.capacitors.ic_branch_indices[cap_idx].is_some() {
                continue;
            }
            let np = cap.pp.row;
            let nn = cap.nn.row;
            match (np, nn) {
                (node, 0) if node > 0 => {
                    let voltage = circuit.capacitors.ic[cap_idx]
                        .unwrap_or_else(|| dc_solution.get(node - 1).copied().unwrap_or(0.0));
                    if voltage.is_finite() {
                        hints.push((node, voltage));
                    }
                }
                (0, node) if node > 0 => {
                    let voltage = circuit.capacitors.ic[cap_idx]
                        .map(|ic| -ic)
                        .unwrap_or_else(|| dc_solution.get(node - 1).copied().unwrap_or(0.0));
                    if voltage.is_finite() {
                        hints.push((node, voltage));
                    }
                }
                _ => {}
            }
        }
        hints
    }

    pub(super) fn nonlinear_startup_warmup_seed(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        seed: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        let mut solution = seed.to_vec();
        let mut rhs = vec![0.0; size];
        let mut proposal = Vec::with_capacity(size);
        let gmin_floor = self.startup_warmup_conditioning_gmin(circuit);

        for iteration in 0..self.startup_warmup_iteration_budget() {
            if (iteration & 0x0f) == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            matrix.clear_values();
            rhs.fill(0.0);

            // Keep the warmup matrix well-conditioned for highly floating
            // transistor stacks without overwhelming very high-resistance
            // native device topologies such as BSIM4 RGATEMOD=3.
            Self::stamp_matrix_conditioning_diagonal(circuit, matrix, size, gmin_floor);
            circuit.stamp_dc_direct(matrix, &mut rhs);
            circuit.stamp_generic_switches_with_solution(matrix, &mut rhs, &solution, 0.0);
            if circuit.has_nonlinear_devices() {
                circuit.set_b3soi_operating_point_mode(true);
                circuit.set_xyce_memristor_operating_point_mode(true);
                circuit.update_nonlinear(&solution);
                circuit
                    .stamp_nonlinear(matrix, &mut rhs, &solution)
                    .map_err(SimulationError::from)?;
                circuit
                    .stamp_behavioral(
                        matrix,
                        &mut rhs,
                        &solution,
                        0.0,
                        crate::xspice::AnalysisType::DcOp,
                    )
                    .map_err(SimulationError::from)?;
            }

            let Ok(()) = matrix.solve_into(&rhs, &mut proposal) else {
                break;
            };

            for i in 0..size {
                let old = solution[i];
                let mut new_v = proposal[i];
                if !new_v.is_finite() {
                    new_v = old;
                }
                if i < circuit.num_nodes() && circuit.is_non_electrical_state_matrix_index(i) {
                    proposal[i] = new_v;
                    continue;
                }
                let delta =
                    (new_v - old).clamp(-STARTUP_WARMUP_MAX_DELTA_V, STARTUP_WARMUP_MAX_DELTA_V);
                proposal[i] = old + delta;
            }

            if circuit.has_nonlinear_devices() {
                circuit.set_b3soi_operating_point_mode(true);
                circuit.set_xyce_memristor_operating_point_mode(true);
                circuit.update_nonlinear(&proposal);
            }
            if self.node_voltage_convergence_met(&solution, &proposal, circuit.num_nodes())
                && self.nature_update_converged(circuit, &solution, &proposal)
            {
                std::mem::swap(&mut solution, &mut proposal);
                break;
            }
            std::mem::swap(&mut solution, &mut proposal);
        }

        // A warmup iterate is only a seed. Never expose it as an operating
        // point until the normal solver has validated voltage, device, and
        // equation-residual convergence at the physical candidate.
        self.solve_nonlinear_with_guess_and_abort(circuit, matrix, Some(&solution), abort)
    }

    pub(super) fn nonlinear_transient_startup_warmup_seed(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        seed: &[Value],
        time: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        let mut solution = seed.to_vec();
        let mut rhs = vec![0.0; size];
        let mut proposal = Vec::with_capacity(size);
        let gmin_floor = self.startup_warmup_conditioning_gmin(circuit);

        for iteration in 0..self.startup_warmup_iteration_budget() {
            if (iteration & 0x0f) == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            matrix.clear_values();
            rhs.fill(0.0);

            Self::stamp_matrix_conditioning_diagonal(circuit, matrix, size, gmin_floor);
            circuit.stamp_transient_operating_point_direct(matrix, &mut rhs);
            let num_nodes = circuit.num_nodes();
            circuit
                .voltage_sources
                .update_transient_rhs(&mut rhs, time, |br_ordinal| num_nodes + br_ordinal);
            let current_tails = circuit.current_sources.transient_rhs_with_tails(
                &mut rhs,
                time,
                super::SourceTimeSide::Published,
                !circuit.behavioral_sources.current_sources.is_empty()
                    || circuit.has_any_veriloga_devices(),
            );
            circuit.stamp_generic_switches_with_solution(matrix, &mut rhs, &solution, time);

            let mut tails = crate::circuit::StampRemainders::default();
            if circuit.has_nonlinear_devices() {
                circuit.set_b3soi_operating_point_mode(true);
                circuit.set_xyce_memristor_operating_point_mode(true);
                circuit.update_nonlinear(&solution);
                circuit
                    .try_stamp_nonlinear_with_tails(
                        matrix, &mut rhs, &solution, false, false, &mut tails,
                    )
                    .map_err(SimulationError::from)?;
                circuit
                    .stamp_behavioral(
                        matrix,
                        &mut rhs,
                        &solution,
                        time,
                        crate::xspice::AnalysisType::Transient,
                    )
                    .map_err(SimulationError::from)?;
            }
            if circuit.has_xspice_devices() {
                circuit
                    .stamp_xspice_transient_trial(matrix, &mut rhs, time, 0.0, &solution)
                    .map_err(SimulationError::from)?;
            }
            #[cfg(feature = "veriloga")]
            if circuit.has_mixed_signal_hosts() {
                circuit.stamp_mixed_operating_point(matrix, &mut rhs, &solution, time)?;
            }
            for (row, tail) in current_tails {
                tails.add(row, &mut rhs[row], tail);
            }
            tails.finish(&mut rhs);

            let Ok(()) = matrix.solve_into(&rhs, &mut proposal) else {
                break;
            };

            for i in 0..size {
                let old = solution[i];
                let mut new_v = proposal[i];
                if !new_v.is_finite() {
                    new_v = old;
                }
                if i < circuit.num_nodes() && circuit.is_non_electrical_state_matrix_index(i) {
                    proposal[i] = new_v;
                    continue;
                }
                let delta =
                    (new_v - old).clamp(-STARTUP_WARMUP_MAX_DELTA_V, STARTUP_WARMUP_MAX_DELTA_V);
                proposal[i] = old + delta;
            }

            if circuit.has_nonlinear_devices() {
                circuit.set_b3soi_operating_point_mode(true);
                circuit.set_xyce_memristor_operating_point_mode(true);
                circuit.update_nonlinear(&proposal);
            }
            if self.node_voltage_convergence_met(&solution, &proposal, circuit.num_nodes())
                && self.nature_update_converged(circuit, &solution, &proposal)
            {
                std::mem::swap(&mut solution, &mut proposal);
                break;
            }
            std::mem::swap(&mut solution, &mut proposal);
        }

        self.solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
            circuit,
            matrix,
            time,
            &solution,
            &[],
            abort,
        )
    }

    /// A t=0 transient-mode state derived from a converged DC solution, when
    /// the sources differ between DC and t=0.
    ///
    /// The mode selects bounded Newton recovery for linearized seeds. A seed
    /// that Newton converged on the transient-mode equations is
    /// `DcOperatingPoint`, the same standing as the DC solution it started
    /// from; only the warmup from a linear presolve is `LinearizedSeed`.
    /// Integration error control and order promotion use accepted-history
    /// readiness independently of this convergence policy.
    fn t0_transient_seed_after_dc_fallback(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        dc_solution: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<(Vec<Value>, InitialSolutionMode)>, SimulationError> {
        let source_delta = circuit
            .voltage_sources
            .max_dc_to_transient_delta(0.0)
            .max(circuit.current_sources.max_dc_to_transient_delta(0.0));
        let xspice_ramptime_active = circuit.has_xspice_devices()
            && self.config.ramptime.is_finite()
            && self.config.ramptime > 0.0;
        let xyce_inductor_ic_active = self.config.spice_dialect == SpiceDialect::Xyce
            && circuit.inductors.has_explicit_initial_conditions();
        if source_delta < SOURCE_ACTIVE_DELTA && !xspice_ramptime_active && !xyce_inductor_ic_active
        {
            log::debug!(
                "Skipping t=0 transient seed: source_delta={source_delta:e}, xspice_ramptime_active={xspice_ramptime_active}, xyce_inductor_ic_active={xyce_inductor_ic_active}"
            );
            return Ok(None);
        }

        // The DC fallback converged on this same network under different
        // source values, so its device states are a far better starting point
        // for the t=0 transient equations than a presolve that discards the
        // nonlinear operating point. Walk the transient-mode system from there
        // first: the unaided Newton that already failed started from a
        // linearized guess, not from a converged bias.
        //
        // Without this the recovery below can fail on a circuit whose DC
        // operating point only converged under the configured aids, and the
        // caller then reports the DC solution — solved at the *DC* source
        // values — as the t=0 transient row.
        if circuit.has_nonlinear_devices() {
            match self.solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
                circuit,
                matrix,
                0.0,
                dc_solution,
                &[],
                abort,
            ) {
                Ok(seed) if seed.iter().all(|value| value.is_finite()) => {
                    return Ok(Some((seed, InitialSolutionMode::DcOperatingPoint)));
                }
                Ok(_) => {
                    log::debug!("t=0 transient solve from the DC bias returned non-finite values")
                }
                Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                Err(err) => {
                    log::debug!("t=0 transient solve from the DC bias did not converge: {err}");
                }
            }
        }

        let mut nonlinear_seed_solved = false;
        let mut transient_seed = match self
            .solve_linear_transient_operating_point_with_abort(circuit, matrix, 0.0, abort)
        {
            Ok(seed) => seed.values,
            Err(err) => {
                if !xyce_inductor_ic_active || !circuit.has_nonlinear_devices() {
                    log::debug!("t=0 transient seed solve failed: {err}");
                    return Ok(None);
                }
                let mut ic_seed = dc_solution.to_vec();
                if !Self::apply_inductor_element_initial_conditions(circuit, &mut ic_seed) {
                    log::debug!("t=0 transient seed solve failed: {err}");
                    return Ok(None);
                }
                let capacitor_hints =
                    Self::grounded_capacitor_startup_voltage_hints(circuit, dc_solution)
                        .into_iter()
                        .map(|(positive, voltage)| StartupVoltageConstraint {
                            positive,
                            negative: 0,
                            voltage,
                        })
                        .collect::<Vec<_>>();
                match self.solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
                    circuit,
                    matrix,
                    0.0,
                    &ic_seed,
                    &capacitor_hints,
                    abort,
                ) {
                    Ok(seed) => {
                        nonlinear_seed_solved = true;
                        seed
                    }
                    Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                    Err(nonlinear_err) => {
                        log::debug!(
                            "t=0 transient seed solve failed: {err}; nonlinear inductor-IC startup seed also failed: {nonlinear_err}"
                        );
                        return Ok(None);
                    }
                }
            }
        };

        if transient_seed
            .iter()
            .zip(dc_solution.iter())
            .map(|(tran, dc)| (tran - dc).abs())
            .fold(0.0, Value::max)
            < SOURCE_ACTIVE_DELTA
        {
            log::debug!(
                "t=0 transient seed solve matched DC fallback despite source_delta={source_delta:e}, xspice_ramptime_active={xspice_ramptime_active}"
            );
            return Ok(None);
        }

        for value in &mut transient_seed {
            if !value.is_finite() {
                *value = 0.0;
            }
        }

        let seed_delta = transient_seed
            .iter()
            .zip(dc_solution.iter())
            .map(|(tran, dc)| (tran - dc).abs())
            .fold(0.0, Value::max);

        if seed_delta < SOURCE_ACTIVE_DELTA {
            log::debug!(
                "Skipping t=0 transient seed after sanitization: seed_delta={seed_delta:e}"
            );
            return Ok(None);
        }

        if nonlinear_seed_solved {
            Ok(Some((
                transient_seed,
                InitialSolutionMode::DcOperatingPoint,
            )))
        } else {
            match self.nonlinear_transient_startup_warmup_seed(
                circuit,
                matrix,
                &transient_seed,
                0.0,
                abort,
            ) {
                Ok(seed) => Ok(Some((seed, InitialSolutionMode::LinearizedSeed))),
                Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
                Err(err) => {
                    log::debug!("t=0 transient warmup seed did not converge: {err}");
                    Ok(None)
                }
            }
        }
    }

    fn t0_linearized_transient_startup_seed(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let Ok(transient_seed) =
            self.solve_linear_transient_operating_point_with_abort(circuit, matrix, 0.0, abort)
        else {
            return Ok(None);
        };
        let mut transient_seed = transient_seed.values;

        for value in &mut transient_seed {
            if !value.is_finite() {
                *value = 0.0;
            }
        }

        match self.nonlinear_transient_startup_warmup_seed(
            circuit,
            matrix,
            &transient_seed,
            0.0,
            abort,
        ) {
            Ok(seed) => Ok(Some(seed)),
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(err) => {
                log::debug!("linearized t=0 warmup seed did not converge: {err}");
                Ok(None)
            }
        }
    }

    fn solve_direct_dc_startup_with_abort(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        #[cfg(test)]
        tests::STANDALONE_DIRECT_DC_SOLVES.with(|solves| solves.set(solves.get() + 1));
        let mut direct_cfg = self.config.clone();
        direct_cfg.convergence_config.gmin_stepping = false;
        direct_cfg.convergence_config.source_stepping = false;
        direct_cfg.convergence_config.pseudo_transient = false;
        direct_cfg.convergence_config.arc_length = false;
        let direct_engine = Engine::new(direct_cfg);
        direct_engine.solve_dc_operating_point_with_abort(netlist, circuit, matrix, abort)
    }

    #[inline]
    fn should_try_configured_dc_startup_aids(circuit: &crate::circuit::CircuitData) -> bool {
        const MAX_CONFIGURED_DC_STARTUP_MATRIX_SIZE: usize = 160;
        // Junction-limited (legacy GP) circuits take ngspice's full-step
        // Newton; the configured aid chain is their proven startup path and
        // the linearized t=0 seed cannot substitute for a real operating
        // point, so the size heuristic must not skip the aids for them.
        if Self::junction_limiting_owns_newton_steps(circuit) || circuit.has_b3soi_devices() {
            return true;
        }
        circuit.matrix_size() <= MAX_CONFIGURED_DC_STARTUP_MATRIX_SIZE
    }

    fn transient_startup_from_dc_solution(
        &self,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        solution: Vec<Value>,
        abort: &dyn AbortSignal,
        mode: InitialSolutionMode,
    ) -> Result<(Vec<Value>, InitialSolutionMode), SimulationError> {
        if let Some((seed, seed_mode)) =
            self.t0_transient_seed_after_dc_fallback(circuit, matrix, &solution, abort)?
        {
            log::warn!("Transient startup using source-consistent t=0 seed after DC startup.");
            Ok((seed, seed_mode))
        } else {
            Ok((solution, mode))
        }
    }

    /// Re-solve the t=0 operating point with authored node and winding ICs held,
    /// seeded from whichever unconstrained DC startup path converges.
    ///
    /// Only the Newton seed comes from the unconstrained system; the accepted
    /// state still satisfies the clamped equations. `None` means no seed was
    /// reachable or the constrained re-solve did not converge from it.
    fn constrained_transient_op_from_recovered_seed(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        ic_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        if !circuit.has_nonlinear_devices() {
            // A linear constrained system either solves or is singular; there
            // is no seed that changes that.
            return Ok(None);
        }
        if circuit.has_b3soi_devices() {
            circuit.reset_b3soi_operating_point_history();
        }
        let seed = match self.solve_direct_dc_startup_with_abort(netlist, circuit, matrix, abort) {
            Ok(seed) => seed,
            Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
            Err(direct_err) => {
                log::debug!(
                    "direct DC startup did not reach an IC-constrained seed: {direct_err}; trying the configured aids"
                );
                if circuit.has_b3soi_devices() {
                    circuit.reset_b3soi_operating_point_history();
                }
                match self.solve_dc_operating_point_with_abort(netlist, circuit, matrix, abort) {
                    Ok(seed) => seed,
                    Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                    Err(aided_err) => {
                        log::debug!(
                            "configured DC startup aids did not reach an IC-constrained seed: {aided_err}"
                        );
                        return Ok(None);
                    }
                }
            }
        };

        match self.solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
            circuit,
            matrix,
            0.0,
            &seed,
            ic_constraints,
            abort,
        ) {
            Ok(solution) => Ok(Some(solution)),
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(err) => {
                log::debug!("IC-constrained re-solve from the DC startup seed failed: {err}");
                Ok(None)
            }
        }
    }

    pub(super) fn solve_transient_initial_solution(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<
        (
            Vec<Value>,
            InitialSolutionMode,
            Option<AcceptedTransientOperatingPointContract>,
        ),
        SimulationError,
    > {
        let constraints = self.collect_initial_condition_hints(netlist, circuit);
        if self.config.resolved_transient_numerical_policy().nonlinear
            == crate::config::NonlinearPolicy::Native
        {
            circuit.winding_bias_ties = Self::winding_bias_ties(circuit, &constraints);
        }
        let result =
            self.solve_transient_bias_at_rest(netlist, circuit, matrix, constraints, abort);
        circuit.winding_bias_ties.clear();
        result
    }

    /// [`Self::solve_transient_bias`], solved again until each `$simprobe`
    /// returns what it reads at the bias itself.
    fn solve_transient_bias_at_rest(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        constraints: Vec<StartupVoltageConstraint>,
        abort: &dyn AbortSignal,
    ) -> Result<
        (
            Vec<Value>,
            InitialSolutionMode,
            Option<AcceptedTransientOperatingPointContract>,
        ),
        SimulationError,
    > {
        if !circuit.has_simprobes() {
            return self.solve_transient_bias(netlist, circuit, matrix, constraints, abort);
        }
        let (mut solution, mut mode, mut contract) =
            self.solve_transient_bias(netlist, circuit, matrix, constraints.clone(), abort)?;
        self.settle_simprobes(
            circuit,
            matrix,
            &mut solution,
            Self::try_observe_transient_operating_point,
            |circuit, matrix, from| {
                match self.solve_transient_op_from_solution(
                    circuit,
                    matrix,
                    from,
                    &constraints,
                    abort,
                ) {
                    Ok(solved) => {
                        if solved.accepted_contract.is_some() {
                            mode = InitialSolutionMode::TransientOperatingPoint;
                        }
                        contract = solved.accepted_contract;
                        Ok(solved.values)
                    }
                    Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
                    // The way that found the first bias finds this one too.
                    Err(_) => {
                        let solved = self.solve_transient_bias(
                            netlist,
                            circuit,
                            matrix,
                            constraints.clone(),
                            abort,
                        )?;
                        let values;
                        (values, mode, contract) = solved;
                        Ok(values)
                    }
                }
            },
        )?;
        Ok((solution, mode, contract))
    }

    /// The nodes and branches a transient of `circuit` starts from.
    pub(in crate::engine) fn transient_start(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let (mut solution, _, contract) =
            self.solve_transient_initial_solution(netlist, circuit, matrix, abort)?;
        let held =
            Self::initial_condition_rows(&self.collect_initial_condition_hints(netlist, circuit));
        self.settle_transient_charge(circuit, matrix, &mut solution, &held, contract, abort)?;
        if let Some(contract) = contract {
            self.ensure_solved_transient_operating_point_paths_to_ground(
                circuit, matrix, &solution, 0.0, contract,
            )?;
        }
        Ok(solution)
    }

    fn solve_transient_bias(
        &self,
        netlist: &Netlist,
        circuit: &mut crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        transient_ic_constraints: Vec<StartupVoltageConstraint>,
        abort: &dyn AbortSignal,
    ) -> Result<
        (
            Vec<Value>,
            InitialSolutionMode,
            Option<AcceptedTransientOperatingPointContract>,
        ),
        SimulationError,
    > {
        let transient_node_hints = self.collect_node_voltage_hints(netlist, circuit);
        // Authored `.IC` node voltages constrain the t=0 transient operating
        // point and are removed once integration starts. BestAvailable
        // uses a finite tie when a winding short prevents the requested
        // voltage. Keep `.NODESET` in the broader startup-hint
        // set instead: it may guide Newton, but it must not alter the final
        // equation contract.
        let solve = |circuit: &mut crate::circuit::CircuitData,
                     matrix: &mut crate::solver::StaticMatrix| {
            if circuit.has_nonlinear_devices() {
                self.solve_nonlinear_transient_op_with_node_hints_and_abort(
                    circuit,
                    matrix,
                    0.0,
                    &transient_node_hints,
                    &transient_ic_constraints,
                    abort,
                )
            } else {
                self.solve_linear_transient_operating_point_with_constraints_and_abort(
                    circuit,
                    matrix,
                    0.0,
                    &transient_ic_constraints,
                    abort,
                )
            }
        };
        let transient_op = solve(circuit, matrix);
        // Where the circuit's logic is what kept every solve from settling:
        // see `logic_levels`.
        let from_logic_levels =
            |circuit: &mut crate::circuit::CircuitData,
             matrix: &mut crate::solver::StaticMatrix| {
                let mut contract = None;
                let levels = self.walk_logic_levels(
                    circuit,
                    matrix,
                    crate::xspice::AnalysisType::Transient,
                    abort,
                    |circuit, matrix| match solve(circuit, matrix) {
                        Ok(solution) => {
                            contract = solution.accepted_contract;
                            Ok(solution.values)
                        }
                        // The rest of the circuit may need an operating
                        // point's aids with its logic held, too.
                        Err(error) if Self::is_recoverable_startup_error(&error) => {
                            contract = None;
                            let startup = if transient_ic_constraints.is_empty() {
                                DcOpStartup::Automatic { use_hints: true }
                            } else {
                                DcOpStartup::HoldInitialConditions {
                                    tie_conductance: None,
                                }
                            };
                            self.solve_dc_startup(netlist, circuit, matrix, startup, abort)
                        }
                        Err(error) => Err(error),
                    },
                )?;
                let solution = match levels {
                    None => return Ok(None),
                    Some(LogicLevels::Settled(solution)) => solution,
                    Some(LogicLevels::Oscillating { solution, instance }) => {
                        log::info!(
                            "The circuit oscillates and has no operating point. The transient starts \
                         with the output of {instance} at one of its levels."
                        );
                        solution
                    }
                };
                Ok::<_, SimulationError>(Some((
                    solution,
                    InitialSolutionMode::TransientOperatingPoint,
                    contract,
                )))
            };

        let mut nonfinite_startup_failure = None;
        match transient_op {
            Ok(solution) => {
                // A hard `.IC` solve is a fully converged constrained
                // operating point even though it intentionally has no
                // unconstrained-KCL audit contract. Do not misclassify it as
                // a linearized recovery seed and relax the first timesteps.
                let mode = if solution.accepted_contract.is_some()
                    || !transient_ic_constraints.is_empty()
                {
                    InitialSolutionMode::TransientOperatingPoint
                } else {
                    InitialSolutionMode::LinearizedSeed
                };
                return Ok((solution.values, mode, solution.accepted_contract));
            }
            // Only numerical failure admits a different startup seed, and a
            // device that is not finite at a trial iterate counts. The
            // iterate grew from a startup seed, Xyce's zero start or the
            // linear presolve, and a seed outside a model's domain says
            // nothing about the operating point, so the DC aids below get
            // their turn. If every aid fails too, this error is the one
            // reported, so the model's own diagnostic survives, including
            // one from a nodeset interval. Every other model-evaluation or
            // phase-setup error ends the run here.
            Err(error)
                if !Self::is_recoverable_startup_error(&error)
                    && error.nonfinite_trial().is_none() =>
            {
                return Err(error);
            }
            Err(transient_err) => {
                if !transient_ic_constraints.is_empty()
                    || circuit.inductors.has_operating_point_initial_conditions()
                {
                    // Node clamps and active element-current constraints must
                    // survive every operating-point recovery aid. A seed the
                    // constrained Newton cannot reach from is not licence to
                    // accept a different, unconstrained system: the recovery
                    // paths below solve one, and overlaying only the named IC
                    // nodes onto it would leave an internally inconsistent t=0
                    // state. Borrow those paths for a physical seed only, then
                    // re-impose the constraints from it.
                    if let Some(solution) = self.constrained_transient_op_from_recovered_seed(
                        netlist,
                        circuit,
                        matrix,
                        &transient_ic_constraints,
                        abort,
                    )? {
                        log::warn!(
                            "Transient IC-constrained startup recovered from an unconstrained DC seed."
                        );
                        return Ok((solution, InitialSolutionMode::TransientOperatingPoint, None));
                    }
                    // A node that only windings held at their initial currents
                    // and capacitors with no IC reach has nothing that sets its
                    // voltage: its capacitor starts where UIC starts it.
                    if circuit.inductors.has_operating_point_initial_conditions()
                        && let Some(solution) = self.transient_op_holding_unset_capacitors(
                            circuit,
                            matrix,
                            &transient_node_hints,
                            &transient_ic_constraints,
                            &transient_err,
                            abort,
                        )?
                    {
                        return Ok((solution, InitialSolutionMode::TransientOperatingPoint, None));
                    }
                    if transient_err.nonfinite_trial().is_none()
                        && let Some(start) = from_logic_levels(circuit, matrix)?
                    {
                        return Ok(start);
                    }
                    // Fail closed if the constrained equations still cannot be
                    // satisfied at t=0.
                    return Err(transient_err);
                }
                log::warn!(
                    "Transient initial operating point failed: {}. Trying direct DC operating point startup.",
                    transient_err
                );
                if transient_err.nonfinite_trial().is_some() {
                    nonfinite_startup_failure = Some(transient_err);
                }
            }
        }

        // The configured aids open with this same direct Newton from the same
        // seed, and answer as it does when it converges; run alone first, it
        // would only be repeated. After a non-finite trial they run whatever
        // the circuit's size: the linearized seeds that stand in for them on a
        // large circuit are closed to that failure (see below).
        let configured_aids_follow = nonfinite_startup_failure.is_some()
            || Self::should_try_configured_dc_startup_aids(circuit);
        if !(configured_aids_follow
            && self.configured_dc_solve_opens_with_the_direct_newton(circuit))
        {
            if circuit.has_b3soi_devices() {
                circuit.reset_b3soi_operating_point_history();
            }
            match self.solve_direct_dc_startup_with_abort(netlist, circuit, matrix, abort) {
                Ok(solution) => {
                    let (solution, mode) = self.transient_startup_from_dc_solution(
                        circuit,
                        matrix,
                        solution,
                        abort,
                        InitialSolutionMode::DcOperatingPoint,
                    )?;
                    return Ok((solution, mode, None));
                }
                Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                Err(direct_dc_err) => {
                    log::warn!(
                        "Direct transient-start DC operating point failed: {}. Trying bounded startup recovery aids.",
                        direct_dc_err
                    );
                }
            }
        }

        if configured_aids_follow {
            if circuit.has_b3soi_devices() {
                circuit.reset_b3soi_operating_point_history();
            }
            match self.solve_dc_operating_point_with_abort(netlist, circuit, matrix, abort) {
                Ok(solution) => {
                    log::warn!("Transient startup recovered using configured DC startup aids.");
                    let (solution, mode) = self.transient_startup_from_dc_solution(
                        circuit,
                        matrix,
                        solution,
                        abort,
                        InitialSolutionMode::DcOperatingPoint,
                    )?;
                    return Ok((solution, mode, None));
                }
                Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                Err(configured_dc_err) => {
                    log::warn!(
                        "Configured transient-start DC aids failed: {}. Trying source-consistent linearized startup seed.",
                        configured_dc_err
                    );
                }
            }
        }

        // A device that was not finite at the transient operating point, and
        // that no DC aid could evaluate its way past, has no t=0 state. The
        // paths below would integrate from a linearized state the model never
        // accepted and hide its refusal, so the refusal ends the run.
        if let Some(error) = nonfinite_startup_failure {
            return Err(error);
        }

        if let Some(start) = from_logic_levels(circuit, matrix)? {
            return Ok(start);
        }

        if let Some(seed) = self.t0_linearized_transient_startup_seed(circuit, matrix, abort)? {
            log::warn!("Transient startup using source-consistent linearized t=0 seed.");
            return Ok((seed, InitialSolutionMode::LinearizedSeed, None));
        }

        log::warn!(
            "Source-consistent linearized transient seed failed. Falling back to configured DC operating point startup."
        );

        match self.solve_dc_operating_point_with_abort(netlist, circuit, matrix, abort) {
            Ok(solution) => {
                if let Some((seed, seed_mode)) =
                    self.t0_transient_seed_after_dc_fallback(circuit, matrix, &solution, abort)?
                {
                    log::warn!(
                        "Transient startup using source-consistent t=0 seed after DC OP fallback."
                    );
                    Ok((seed, seed_mode, None))
                } else {
                    Ok((solution, InitialSolutionMode::DcOperatingPoint, None))
                }
            }
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(primary_err) => {
                let primary_diagnostic = self.convergence_quality().failure_diagnostic;
                log::warn!(
                    "Transient initial DC operating point failed: {}. Retrying with robust DC aids.",
                    primary_err
                );

                let mut robust_cfg = self.config.clone();
                robust_cfg.max_iterations = robust_cfg.max_iterations.max(120);
                robust_cfg.convergence_config = super::super::ConvergenceConfig::robust()
                    .with_voltage_tolerances(self.voltage_reltol(), self.voltage_abstol())
                    .with_current_tolerance(self.current_abstol())
                    .with_residual_reltol(self.residual_reltol());
                let robust_engine = super::super::Engine::new(robust_cfg);

                match robust_engine
                    .solve_dc_operating_point_with_abort(netlist, circuit, matrix, abort)
                {
                    Ok(solution) => {
                        log::warn!(
                            "Transient startup recovered using robust DC convergence fallback."
                        );
                        return Ok((solution, InitialSolutionMode::RobustDcFallback, None));
                    }
                    Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                    Err(robust_err) => {
                        log::warn!(
                            "Robust transient-start DC retry also failed: {}. Trying linearized startup seed.",
                            robust_err
                        );

                        // Level-6 legacy decks often expose weakly-conditioned DC
                        // operating points where strict re-validation fails even
                        // though continuation produces a materially better startup
                        // state than a pure linearized seed.
                        let has_level6_mos = circuit.mosfets.devices.iter().any(|m| m.level == 6);
                        if has_level6_mos {
                            let seed_guess = vec![0.0; circuit.matrix_size()];
                            match robust_engine.source_stepping_nonlinear_with_guess_and_abort(
                                circuit,
                                matrix,
                                &seed_guess,
                                abort,
                            ) {
                                Ok(mut continuation_seed) => {
                                    for v in &mut continuation_seed {
                                        if !v.is_finite() {
                                            *v = 0.0;
                                        }
                                    }
                                    continuation_seed = self.nonlinear_startup_warmup_seed(
                                        circuit,
                                        matrix,
                                        &continuation_seed,
                                        abort,
                                    )?;
                                    log::warn!(
                                        "Transient startup using Level-6 continuation seed after DC OP failure."
                                    );
                                    return Ok((
                                        continuation_seed,
                                        InitialSolutionMode::LinearizedSeed,
                                        None,
                                    ));
                                }
                                Err(seed_err) => {
                                    log::warn!(
                                        "Level-6 continuation seed failed: {}. Falling back to linearized seed.",
                                        seed_err
                                    );
                                }
                            }
                        }
                    }
                }

                // Last-resort seed: linearized solve with nonlinear devices effectively open.
                // This keeps transient progression possible for strongly nonlinear decks that
                // fail strict t=0 operating-point convergence.
                match self.solve_linear_with_abort(circuit, matrix, abort) {
                    Ok(mut solution) => {
                        for v in &mut solution {
                            if !v.is_finite() {
                                *v = 0.0;
                            }
                        }
                        solution =
                            self.nonlinear_startup_warmup_seed(circuit, matrix, &solution, abort)?;
                        log::warn!(
                            "Transient startup using linearized initial seed after DC OP failure."
                        );
                        Ok((solution, InitialSolutionMode::LinearizedSeed, None))
                    }
                    Err(linear_err)
                        if linear_err.is_stopped()
                            || matches!(linear_err, SimulationError::ResourceLimit(_)) =>
                    {
                        Err(linear_err)
                    }
                    // The seed leaves every nonlinear device and expression
                    // out, so the rows it finds empty are its own doing and
                    // say nothing about how the circuit is wired. The report
                    // is the operating point's.
                    Err(linear_err) => {
                        log::debug!("The linearized startup seed failed as well: {linear_err}");
                        if let Some(diagnostic) = primary_diagnostic {
                            self.record_convergence(|quality| {
                                quality.record_failure_diagnostic(diagnostic)
                            });
                        }
                        Err(SimulationError::Circuit(format!(
                            "The transient analysis has no starting point, because its DC operating point failed. {primary_err}"
                        )))
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn transient_source_step_hint(netlist: &Netlist, max_step: Value) -> Value {
        if let Some(step) = netlist.analyses.iter().find_map(|analysis| match analysis {
            AnalysisCommand::Tran { step, .. } if step.is_finite() && *step > 0.0 => Some(*step),
            _ => None,
        }) {
            step
        } else if max_step.is_finite() && max_step > 0.0 {
            (max_step / 10.0).max(1e-12)
        } else {
            1e-12
        }
    }

    /// The authored LTspice .TRAN step can be zero. The general source
    /// hint replaces it, so read the original card before deriving the
    /// initial EXP time constant. A direct API run has only a maximum.
    pub(super) fn transient_source_basis(
        netlist: &Netlist,
        circuit: &crate::circuit::CircuitData,
        step_hint: Value,
        stop: Value,
        max_step: Value,
    ) -> crate::circuit::SourceTimeBasis {
        use crate::circuit::SourceTimeBasis;
        let mut basis = SourceTimeBasis::new(step_hint, stop);
        if circuit.needs_ltspice_exp_step() {
            let (step, maximum) = netlist
                .analyses
                .iter()
                .find_map(|analysis| match analysis {
                    AnalysisCommand::Tran { step, max_step, .. } => Some((*step, *max_step)),
                    _ => None,
                })
                .unwrap_or((0.0, Some(max_step)));
            basis.ltspice_exp_step = Some(SourceTimeBasis::ltspice_step(step, stop, maximum));
        }
        basis
    }

    #[inline]
    pub(super) fn startup_step_delta_limit(
        mode: InitialSolutionMode,
        time: Value,
        max_step: Value,
        base_limit: Value,
    ) -> Value {
        if Self::in_startup_recovery_window(mode, time, max_step) {
            return base_limit.max(STARTUP_RECOVERY_DELTA_V);
        }
        base_limit
    }

    #[inline]
    pub(super) fn startup_force_accept_delta_limit(
        mode: InitialSolutionMode,
        time: Value,
        max_step: Value,
        base_limit: Value,
    ) -> Value {
        if Self::in_startup_recovery_window(mode, time, max_step) {
            return base_limit.max(STARTUP_RECOVERY_DELTA_V);
        }
        base_limit
    }

    #[inline]
    pub(super) fn in_startup_recovery_window(
        mode: InitialSolutionMode,
        time: Value,
        max_step: Value,
    ) -> bool {
        if mode != InitialSolutionMode::LinearizedSeed {
            return false;
        }
        // Keep the relaxed window bounded so this only assists the initial
        // operating-point recovery region.
        let relaxed_until = (max_step * 32.0).clamp(5e-9, 1e-7);
        time <= relaxed_until
    }

    #[inline]
    pub(super) fn startup_timestep_divisors(has_bjts: bool) -> (Value, Value) {
        if has_bjts {
            // Keep BJT startup conservative, but avoid picosecond lock-in that can
            // stall long-sweep regression decks with gentle source excitation.
            (50.0, 200.0)
        } else {
            (10.0, 1000.0)
        }
    }

    #[inline]
    pub(super) fn ngspice_initial_timestep(
        stop_time: Value,
        tran_step_hint: Option<Value>,
        hinted_max_step: Value,
    ) -> Value {
        let stop_window = if stop_time.is_finite() && stop_time > 0.0 {
            stop_time / 100.0
        } else {
            Value::INFINITY
        };
        let step_seed = tran_step_hint
            .filter(|step| step.is_finite() && *step > 0.0)
            .or_else(|| {
                hinted_max_step
                    .is_finite()
                    .then_some(hinted_max_step)
                    .filter(|step| *step > 0.0)
            })
            .unwrap_or(stop_window);

        // dctran.c first seeds delta as MIN(TSTOP/100, TSTEP)/10, then
        // cuts the first timepoint after the t=0 breakpoint by another 10.
        // It scales with the run at any time scale.
        (stop_window.min(step_seed) / 100.0).max(Value::MIN_POSITIVE)
    }

    #[inline]
    pub(super) fn xyce_initial_timestep(
        start_time: Value,
        stop_time: Value,
        requested_initial_step: Option<Value>,
        max_step: Value,
        next_breakpoint: Option<Value>,
    ) -> Value {
        // Xyce's OneStep/Gear12 initialize() treats .TRAN TSTEP as an upper
        // bound, not a prescribed first step. At the beginning of adaptive
        // integration it also bounds h0 to RESTARTSTEPSCALE (0.005 by
        // default) times the distance to StepErrorControl's next stop time.
        const XYCE_INITIAL_STEP_SCALE: Value = 0.005;
        const XYCE_DEFAULT_INITIAL_STEP: Value = 1.0e-10;

        let analysis_gap = (stop_time - start_time).max(0.0);
        let stop_gap = next_breakpoint
            .filter(|breakpoint| {
                breakpoint.is_finite() && *breakpoint > start_time && *breakpoint <= stop_time
            })
            .map(|breakpoint| breakpoint - start_time)
            .unwrap_or(analysis_gap);
        let restart_bound = XYCE_INITIAL_STEP_SCALE * stop_gap;
        let requested = requested_initial_step
            .filter(|step| step.is_finite() && *step > 0.0)
            .unwrap_or(XYCE_DEFAULT_INITIAL_STEP);
        let maximum = if max_step.is_finite() && max_step > 0.0 {
            max_step
        } else {
            Value::INFINITY
        };

        requested
            .min(restart_bound)
            .min(maximum)
            .max(Value::MIN_POSITIVE)
    }

    /// `breakpoint_gap` is the distance from the start to the first
    /// breakpoint after it, which at t = 0 is that breakpoint's time.
    #[inline]
    pub(super) fn ngspice_t0_breakpoint_limited_initial_timestep(
        initial_step: Value,
        breakpoint_gap: Option<Value>,
    ) -> Value {
        let Some(breakpoint_gap) = breakpoint_gap else {
            return initial_step;
        };
        if !(breakpoint_gap.is_finite() && breakpoint_gap > 0.0) {
            return initial_step;
        }

        // At t=0, dctran.c is sitting on the initial breakpoint. Once source
        // accept hooks have inserted the first source corner, ngspice limits
        // the first solved timestep to one-tenth of that gap and then applies
        // the first-timepoint divide-by-ten, for an effective gap / 100 cap.
        initial_step.min(breakpoint_gap / 100.0)
    }

    /// The first step of a run that starts at `start_time` sitting on a
    /// breakpoint, as a run starts at t = 0: ngspice's initial step, capped
    /// by the gap from `start_time` to `next_breakpoint`, not by that
    /// breakpoint's absolute time. A resumed run and a stall restart both
    /// start this way.
    #[inline]
    pub(super) fn ngspice_initial_timestep_from(
        start_time: Value,
        next_breakpoint: Option<Value>,
        stop_time: Value,
        tran_step_hint: Option<Value>,
        hinted_max_step: Value,
    ) -> Value {
        Self::ngspice_t0_breakpoint_limited_initial_timestep(
            Self::ngspice_initial_timestep(stop_time, tran_step_hint, hinted_max_step),
            next_breakpoint.map(|breakpoint| breakpoint - start_time),
        )
    }

    #[inline]
    pub(super) fn startup_practical_min_timestep(
        has_bjts: bool,
        hinted_max_step: Value,
        min_div: Value,
        tran_step_hint: Option<Value>,
    ) -> Value {
        let mut practical_min = (hinted_max_step / min_div).max(1e-15);
        if has_bjts
            && let Some(step) = tran_step_hint.filter(|step| step.is_finite() && *step > 0.0)
        {
            // Keep stiff BJT decks from collapsing to femtosecond timesteps,
            // while still allowing enough headroom below the requested .tran
            // cadence to resolve startup nonlinearities before force-accept.
            practical_min = practical_min.max((step * 0.05).min(hinted_max_step));
        }
        practical_min
    }

    #[inline]
    pub(super) fn legacy_bjt_startup_retry_floor(
        has_bjts: bool,
        step_time: Value,
        hinted_max_step: Value,
        source_activity_delta: Value,
        initial_timestep: Value,
        preferred_min_timestep: Value,
    ) -> Option<Value> {
        if !has_bjts {
            return None;
        }
        if !source_activity_delta.is_finite() {
            return None;
        }
        let quiet_window_end = if hinted_max_step.is_finite() && hinted_max_step > 0.0 {
            (hinted_max_step * 32.0).clamp(5e-9, 1e-7)
        } else {
            5e-9
        };
        if !step_time.is_finite() || step_time > quiet_window_end {
            return None;
        }

        // Quiet startup points must be allowed to shrink/retry normally. A
        // synthetic floor there is indistinguishable from a true minimum step
        // to the retry controller, which can force-accept LTE-rejected BJT
        // charge states and degrade the transient history before any source
        // transition occurs. Keep the floor only for active source edges, where
        // it prevents pathological recovery-sized steps while still resolving
        // the waveform.
        if source_activity_delta < SOURCE_ACTIVE_DELTA {
            return None;
        }
        let retry_floor = initial_timestep.min(preferred_min_timestep);
        if retry_floor.is_finite() && retry_floor > 0.0 {
            Some((retry_floor * 0.5).max(1e-15).min(retry_floor))
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn ngspice_hard_min_timestep(
        hinted_max_step: Value,
        preferred_min_timestep: Value,
    ) -> Value {
        let preferred_min_timestep =
            if preferred_min_timestep.is_finite() && preferred_min_timestep > 0.0 {
                preferred_min_timestep
            } else {
                Value::INFINITY
            };
        // ngspice's CKTdelmin, 1e-11 of the step at any time scale: a floor
        // would exceed the steps of a run over attoseconds.
        let ngspice_delmin = if hinted_max_step.is_finite() && hinted_max_step > 0.0 {
            hinted_max_step * 1e-11
        } else {
            1e-30
        };

        preferred_min_timestep.min(ngspice_delmin)
    }

    #[inline]
    pub(in crate::engine) fn ngspice_breakpoint_tolerance(hinted_max_step: Value) -> Value {
        // Local ngspice is built with XSPICE, so dctran.c initializes
        // CKTminBreak to 10 * CKTdelmin, and traninit.c sets CKTdelmin to
        // 1e-11 * CKTmaxStep. It scales with the step at any time scale: a
        // floor would merge every breakpoint of a run whose steps are
        // shorter than it. Without a usable step it is 1e-30.
        if hinted_max_step.is_finite() && hinted_max_step > 0.0 {
            hinted_max_step * 1e-10
        } else {
            1e-30
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SimulationConfig;

    thread_local! {
        pub(super) static STANDALONE_DIRECT_DC_SOLVES: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    /// `stacks` copies of a 1 mA source into twenty diode-connected level-1
    /// NMOS in series, whose direct Newton fails from cut-off devices in the
    /// ngspice solver policy and whose GMIN walk finds the operating point
    /// (`dc_operating_point_aids`).
    fn nmos_stacks(stacks: usize) -> Netlist {
        let mut deck = String::from(
            "NMOS stacks\n.model nch nmos level=1 vto=0.7 kp=110u lambda=0.04 gamma=0.4 phi=0.7\n",
        );
        for stack in 0..stacks {
            deck.push_str(&format!("I{stack} 0 s{stack}n0 1m\n"));
            for device in 0..20 {
                let below = if device == 19 {
                    "0".to_owned()
                } else {
                    format!("s{stack}n{}", device + 1)
                };
                deck.push_str(&format!(
                    "M{stack}x{device} s{stack}n{device} s{stack}n{device} {below} 0 nch w=10u l=1u\n"
                ));
            }
        }
        deck.push_str(".tran 1n 1n\n.end\n");
        Netlist::parse(&deck).expect("deck parses")
    }

    /// The configured DC aids open with the direct Newton the startup used to
    /// run alone first. Above the limit-cycle tracker's size the two are the
    /// same iteration, so a failing startup runs it once; below it the aided
    /// Newton can stop early on a cycle, and the plain one still runs first.
    #[test]
    fn a_failing_transient_startup_runs_the_direct_dc_newton_once() {
        for (stacks, standalone) in [(60, 0), (1, 1)] {
            STANDALONE_DIRECT_DC_SOLVES.with(|solves| solves.set(0));
            // The native MOS1 channel shunt makes the cold stack solvable
            // directly. The Spice3 model exercises the intended recovery path.
            let ngspice = SimulationConfig {
                spice_dialect: SpiceDialect::Ngspice,
                classic_mos_model: crate::config::ClassicMosModel::Spice3,
                numerical_policy: Some(crate::config::NumericalPolicy::NGSPICE),
                ..Default::default()
            };
            let result = Engine::new(ngspice)
                .run_tran(&nmos_stacks(stacks), 1e-9, 1e-9)
                .expect("the startup aids find the operating point");
            let top = result.voltage_at(result.node_index_named("s0n0").expect("s0n0"), 0);
            assert!(
                (top - 73.328).abs() < 0.1,
                "{stacks} stacks: V(s0n0) = {top}"
            );
            assert_eq!(
                STANDALONE_DIRECT_DC_SOLVES.with(std::cell::Cell::get),
                standalone,
                "{stacks} stacks"
            );
        }
    }

    /// With B1 open, the linear presolve puts node a at the 2 V rail, where
    /// ln(1.5 - V(a)) is not a number. The transient operating point starts
    /// there and fails at its first trial iterate. That says nothing about the
    /// operating point: the DC aids reach V(a) = 1.000347 V under GMIN
    /// stepping, as `.op` does. A source that is never finite has no operating
    /// point, and its own diagnostic ends the run rather than a linearized
    /// t=0 state it never evaluated at.
    #[test]
    fn a_non_finite_trial_at_the_startup_seed_falls_through_to_the_dc_aids() {
        let deck = |current: &str| {
            Netlist::parse(&format!(
                "non-finite startup seed\n\
                 V1 in 0 2\n\
                 R1 in a 1k\n\
                 B1 a 0 I={current}\n\
                 .tran 1u 10u\n\
                 .end\n"
            ))
            .expect("deck parses")
        };
        let result = Engine::default()
            .run_tran(&deck("V(a)/1k+1u*ln(1.5-V(a))"), 1e-6, 10e-6)
            .expect("the DC aids find the operating point");
        let a = result.voltage_at(result.node_index_named("a").expect("a"), 0);
        assert!((a - 1.000_346_921).abs() < 1e-6, "V(a) = {a}");

        let error = Engine::default()
            .run_tran(&deck("V(a)/1k+1u*ln(-1-abs(V(a)))"), 1e-6, 10e-6)
            .expect_err("a source that is never finite has no operating point");
        assert!(
            matches!(error, SimulationError::Circuit(_)) && error.to_string().contains("'B1'"),
            "{error}"
        );
    }

    fn assert_close(lhs: Value, rhs: Value) {
        let scale = lhs.abs().max(rhs.abs()).max(1.0);
        assert!(
            (lhs - rhs).abs() <= 1e-15 * scale,
            "left={lhs:.16e}, right={rhs:.16e}"
        );
    }

    #[test]
    fn grounded_startup_hints_do_not_duplicate_xyce_capacitor_ic_branches() {
        let netlist = Netlist::parse(
            "capacitor startup hint ownership\n\
             C1 node 0 1 IC=2\n\
             .TRAN 1u 1u\n\
             .END\n",
        )
        .expect("deck parses");
        let xyce = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let circuit = xyce.build_circuit(&netlist).expect("Xyce circuit builds");
        let node = circuit.get_node_by_name("node").expect("node exists");
        let mut dc_solution = vec![0.0; circuit.matrix_size()];
        dc_solution[node - 1] = 2.0;

        assert!(
            Engine::grounded_capacitor_startup_voltage_hints(&circuit, &dc_solution).is_empty(),
            "the capacitor branch equation already owns the Xyce IC constraint"
        );

        let ngspice =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
        let negative = Netlist::parse(
            "negative grounded capacitor hint\n\
             C1 0 node 1 IC=2\n\
             .TRAN 1u 1u\n\
             .END\n",
        )
        .expect("negative-terminal deck parses");
        let circuit = ngspice
            .build_circuit(&negative)
            .expect("ordinary capacitor circuit builds");
        let node = circuit.get_node_by_name("node").expect("node exists");
        let hints = Engine::grounded_capacitor_startup_voltage_hints(
            &circuit,
            &vec![0.0; circuit.matrix_size()],
        );
        assert_eq!(hints, [(node, -2.0)]);
    }

    #[test]
    fn t0_breakpoint_caps_initial_timestep_to_ngspice_first_gap_rule() {
        let initial = Engine::ngspice_initial_timestep(10e-6, Some(0.1e-6), 0.1e-6);

        assert_close(initial, 1e-9);
        assert_close(
            Engine::ngspice_t0_breakpoint_limited_initial_timestep(initial, Some(1e-9)),
            1e-11,
        );
    }

    #[test]
    fn late_start_caps_first_step_by_the_gap_to_the_next_breakpoint() {
        // A run restarted at 5 ms with a breakpoint 1 ns later: the gap caps
        // the first step at 10 fs, where that breakpoint's absolute time
        // (a 50 us cap) would leave ngspice's 10 ns seed untouched.
        let (start, next) = (5e-3, 5e-3 + 1e-9);
        let initial = Engine::ngspice_initial_timestep(10e-3, Some(1e-6), 1e-6);
        assert_close(initial, 1e-8);
        assert_close(
            Engine::ngspice_t0_breakpoint_limited_initial_timestep(initial, Some(next)),
            1e-8,
        );

        let step =
            Engine::ngspice_initial_timestep_from(start, Some(next), 10e-3, Some(1e-6), 1e-6);
        assert!((step / 1e-11 - 1.0).abs() < 1e-6, "first step {step:e}");
        assert_eq!(
            Engine::ngspice_initial_timestep_from(start, None, 10e-3, Some(1e-6), 1e-6).to_bits(),
            initial.to_bits()
        );
    }

    #[test]
    fn xyce_initial_timestep_treats_tran_step_as_a_ceiling() {
        assert_eq!(
            Engine::xyce_initial_timestep(0.0, 20.0e-3, Some(0.1e-3), 2.0e-3, Some(1.0e-3))
                .to_bits(),
            5.0e-6f64.to_bits()
        );
    }

    #[test]
    fn xyce_initial_timestep_honors_smaller_authored_and_solver_bounds() {
        assert_eq!(
            Engine::xyce_initial_timestep(0.0, 1.0, Some(2.0e-6), 1.0e-3, Some(1.0e-2)).to_bits(),
            2.0e-6f64.to_bits()
        );
        assert_eq!(
            Engine::xyce_initial_timestep(0.0, 1.0, Some(2.0e-3), 1.0e-6, Some(1.0e-2)).to_bits(),
            1.0e-6f64.to_bits()
        );
    }

    #[test]
    fn t0_breakpoint_leaves_smaller_seed_unchanged() {
        let initial = Engine::ngspice_initial_timestep(150e-9, Some(0.5e-9), 0.5e-9);

        assert_close(initial, 5e-12);
        assert_close(
            Engine::ngspice_t0_breakpoint_limited_initial_timestep(initial, Some(2e-9)),
            5e-12,
        );
    }

    #[test]
    fn breakpoint_tolerance_matches_xspice_minbreak_rule() {
        assert_close(Engine::ngspice_breakpoint_tolerance(1e-11), 1e-21);
        assert_close(Engine::ngspice_breakpoint_tolerance(0.5e-9), 5e-20);
    }
}
