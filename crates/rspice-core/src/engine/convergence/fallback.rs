//! Initial-guess preparation, fallback candidates, and warm restart helpers.

use super::solve::DcSolve;
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine::convergence) enum CorrectorSeedMode {
    Limited,
    StaticJfet,
    StaticJfetEveryIteration,
    StaticProbeEveryIteration,
}

/// A failed intermediate stage only shortens the continuation step. The
/// closing solve must retain the reason the original system could not solve.
pub(in crate::engine::convergence) enum CorrectorStatus {
    Converged,
    NotConverged,
    SolverFailed(SolverError),
}

impl CorrectorStatus {
    pub(super) fn converged(&self) -> bool {
        matches!(self, Self::Converged)
    }
}

impl Engine {
    pub(in crate::engine::convergence) fn normalize_initial_guess(
        initial_guess: &[Value],
        size: usize,
    ) -> Vec<Value> {
        if initial_guess.len() == size {
            initial_guess.to_vec()
        } else {
            let mut guess = vec![0.0; size];
            let copy_len = initial_guess.len().min(size);
            guess[..copy_len].copy_from_slice(&initial_guess[..copy_len]);
            guess
        }
    }

    #[inline]
    pub(in crate::engine::convergence) fn sanitize_initial_guess(
        initial_guess: &[Value],
        size: usize,
    ) -> Vec<Value> {
        let mut guess = Self::normalize_initial_guess(initial_guess, size);
        if Self::has_nonfinite_values(&guess) {
            guess.fill(0.0);
        }
        guess
    }

    pub(in crate::engine::convergence) fn apply_b3soi_pd_initial_guess_correction(
        guess: &mut [Value],
        circuit: &CircuitData,
    ) {
        #[inline]
        fn voltage(guess: &[Value], node: usize) -> Value {
            if node > 0 {
                guess.get(node - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            }
        }

        #[inline]
        fn set_voltage(guess: &mut [Value], node: usize, value: Value) {
            if node > 0
                && let Some(slot) = guess.get_mut(node - 1)
            {
                *slot = value;
            }
        }

        for dev in &circuit.b3soi_pd.devices {
            if dev.body_mode != crate::device::mosfet::b3soi::pd::BodyMode::Floating {
                continue;
            }

            let source = voltage(guess, dev.node_source);
            let vbs_seed = dev.sized.vth0.abs().max(0.5);
            set_voltage(guess, dev.node_body, source + vbs_seed / dev.mtype);
        }
    }

    pub(in crate::engine::convergence) fn apply_bsim4_internal_gate_initial_guess_correction(
        guess: &mut [Value],
        circuit: &CircuitData,
    ) {
        #[inline]
        fn voltage(guess: &[Value], node: usize) -> Value {
            if node > 0 {
                guess.get(node - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            }
        }

        #[inline]
        fn set_voltage(guess: &mut [Value], node: usize, value: Value) {
            if node > 0
                && let Some(slot) = guess.get_mut(node - 1)
            {
                *slot = value;
            }
        }

        for dev in &circuit.bsim4v8.devices {
            if !matches!(dev.core.model.rgate_mod, 2 | 3) {
                continue;
            }

            let driven_gate = voltage(guess, dev.node_gate_mid);
            set_voltage(guess, dev.node_gate, driven_gate);
        }
    }

    /// Seed each VDMOS's private nodes from the terminals they hang from.
    ///
    /// The device stamps its own series drain, source, gate and body-diode
    /// resistors, so the linear presolve sees those nodes connected to
    /// nothing and leaves them at 0 V while their terminals stand at the
    /// supply. No current flows through a resistor before Newton has
    /// evaluated the device once, so each such node starts at its terminal's
    /// voltage. Left at 0 V, the drain-side node of a switch held off by a
    /// gate `.IC` walked to a 50 V supply under the held Newton's bounded
    /// steps and ran out of iterations on the way.
    pub(in crate::engine::convergence) fn apply_vdmos_internal_initial_guess_correction(
        guess: &mut [Value],
        circuit: &CircuitData,
    ) {
        let voltage = |guess: &[Value], node: usize| {
            if node > 0 {
                guess.get(node - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            }
        };
        let set_voltage = |guess: &mut [Value], node: usize, terminal: usize| {
            let value = voltage(guess, terminal);
            if node > 0
                && node != terminal
                && value.is_finite()
                && let Some(slot) = guess.get_mut(node - 1)
            {
                *slot = value;
            }
        };

        for vdmos in &circuit.vdmoses.devices {
            for node in [vdmos.drain_int, vdmos.drain_drift].into_iter().flatten() {
                set_voltage(guess, node, vdmos.drain);
            }
            for node in [vdmos.source_int, vdmos.d1_prime].into_iter().flatten() {
                set_voltage(guess, node, vdmos.source);
            }
            if let Some(node) = vdmos.gate_int {
                set_voltage(guess, node, vdmos.gate);
            }
        }
    }

    pub(in crate::engine::convergence) fn prefer_lower_merit_scaled_seed(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        incumbent: &[Value],
        proposal: &[Value],
        source_scale: Value,
    ) -> Vec<Value> {
        let size = circuit.matrix_size();
        let incumbent = Self::sanitize_initial_guess(incumbent, size);
        let proposal = Self::sanitize_initial_guess(proposal, size);

        if incumbent == proposal {
            return incumbent;
        }

        let incumbent_merit =
            self.nonlinear_merit_scaled(circuit, matrix, &incumbent, source_scale);
        let proposal_merit = self.nonlinear_merit_scaled(circuit, matrix, &proposal, source_scale);

        match (incumbent_merit, proposal_merit) {
            (Some(current), Some(candidate))
                if current.is_finite() && candidate.is_finite() && candidate < current =>
            {
                proposal
            }
            (None, Some(candidate)) if candidate.is_finite() => proposal,
            (Some(current), None) if current.is_finite() => incumbent,
            (Some(current), Some(candidate)) if !current.is_finite() && candidate.is_finite() => {
                proposal
            }
            _ => incumbent,
        }
    }

    pub(in crate::engine::convergence) fn solve_scaled_nonlinear_corrector(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        source_scale: Value,
        run: CorrectorRun<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, bool, usize), SimulationError> {
        let CorrectorRun {
            initial_solution,
            damping_state,
            max_iterations,
        } = run;
        self.solve_scaled_nonlinear_corrector_with_seed_mode(
            circuit,
            matrix,
            source_scale,
            CorrectorRun {
                initial_solution,
                damping_state,
                max_iterations,
            },
            abort,
            CorrectorSeedMode::Limited,
        )
    }

    pub(in crate::engine::convergence) fn solve_scaled_nonlinear_corrector_with_seed_mode(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        source_scale: Value,
        run: CorrectorRun<'_>,
        abort: &dyn AbortSignal,
        seed_mode: CorrectorSeedMode,
    ) -> Result<(Vec<Value>, bool, usize), SimulationError> {
        let floor = self.dc_nodal_gmin_floor(circuit);
        let (solution, status, iterations) = self.solve_scaled_nonlinear_corrector_at_nodal_gmin(
            circuit,
            matrix,
            source_scale,
            floor,
            run,
            abort,
            seed_mode,
        )?;
        Ok((solution, status.converged(), iterations))
    }

    /// The source-scaled corrector with a nodal GMIN stage `nodal_gmin`, at
    /// or above the floor, on every node: the diagonal GMIN `gillespie_src`
    /// (cktop.c) steps while every supply is at zero. At the floor it is the
    /// scaled circuit's own system.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine::convergence) fn solve_scaled_nonlinear_corrector_at_nodal_gmin(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        source_scale: Value,
        nodal_gmin: Value,
        run: CorrectorRun<'_>,
        abort: &dyn AbortSignal,
        seed_mode: CorrectorSeedMode,
    ) -> Result<(Vec<Value>, CorrectorStatus, usize), SimulationError> {
        let CorrectorRun {
            initial_solution,
            damping_state,
            max_iterations,
        } = run;
        let mut solution = initial_solution.to_vec();
        self.prime_operating_point_seed(circuit, &solution, 0.0, crate::xspice::AnalysisType::DcOp);
        if matches!(
            seed_mode,
            CorrectorSeedMode::StaticJfet | CorrectorSeedMode::StaticJfetEveryIteration
        ) {
            circuit.update_jfet_static_linearizations(&solution);
        } else if seed_mode == CorrectorSeedMode::StaticProbeEveryIteration {
            circuit.update_bjt_static_linearizations(&solution);
            circuit.update_b3soi_static_linearizations(&solution);
            circuit.update_jfet_static_linearizations(&solution);
        }
        let mut used_iterations = 0usize;
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        let mut residual_stall_iterations = 0usize;
        let residual_stall_limit = if seed_mode == CorrectorSeedMode::StaticProbeEveryIteration {
            max_iterations
        } else {
            Self::DC_RESIDUAL_STALL_LIMIT
        };
        let mut rhs = vec![0.0; solution.len()];
        let mut raw_solution = Vec::with_capacity(solution.len());
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        let solve_denominator_floors = Self::dc_solve_denominator_floors(circuit, solution.len());
        let mut refines_solve = false;

        for iter in 0..max_iterations {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            used_iterations = iter + 1;
            rhs.fill(0.0);
            matrix.clear_values();

            Self::stamp_nodal_gmin_stage(circuit, matrix, nodal_gmin, gmin_floor);
            let node_count = circuit.num_nodes().min(solution.len());

            let currents = circuit.stamp_dc_bias(matrix, &mut rhs, source_scale);
            let static_probe = matches!(
                seed_mode,
                CorrectorSeedMode::StaticJfetEveryIteration
                    | CorrectorSeedMode::StaticProbeEveryIteration
            );
            // Source stepping exists to walk in from a reachable point, so a
            // device that cannot evaluate finitely at this scale fails the
            // continuation step and shortens the stride; it does not end the
            // run. A structural stamping failure still does.
            let junction_gmin =
                self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
            if let Err(error) = self.try_stamp_operating_point_newton_system(
                circuit,
                matrix,
                (&mut rhs, currents),
                OperatingPointProbe {
                    solution: &solution,
                    time: 0.0,
                    analysis: crate::xspice::AnalysisType::DcOp,
                    junction_gmin,
                },
                static_probe,
                &mut correction_rhs,
            ) {
                if error.nonfinite_trial_detail().is_none() {
                    return Err(error);
                }
                return Ok((solution, CorrectorStatus::NotConverged, used_iterations));
            }
            if nodal_gmin <= gmin_floor {
                Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, gmin_floor)?;
            }
            let solve_result = if uses_direct_correction {
                Self::solve_direct_dc_correction(
                    matrix,
                    &rhs,
                    solve_denominator_floors.as_deref(),
                    &solution,
                    &mut raw_solution,
                    DcSolve::NewtonIteration,
                )
            } else {
                Self::solve_dc_newton_iteration(matrix, &rhs, &mut raw_solution)
                    .map_err(SimulationError::Solver)
            };
            match solve_result {
                Ok(()) => {}
                Err(SimulationError::Solver(error)) => {
                    return Ok((
                        solution,
                        CorrectorStatus::SolverFailed(error),
                        used_iterations,
                    ));
                }
                Err(_) => return Ok((solution, CorrectorStatus::NotConverged, used_iterations)),
            }
            if refines_solve && !uses_direct_correction {
                self.refine_newton_solution(circuit, matrix, &rhs, &mut raw_solution);
            }

            let junction_owns_steps = Self::junction_limiting_owns_newton_steps(circuit)
                || self.b3soi_limiter_owns_global_damping(circuit);
            let mut new_solution = self.apply_damping_strategy_for_circuit(
                circuit.has_b3soi_devices(),
                &circuit.non_electrical_state_mask(),
                DampingStep {
                    old: &solution,
                    proposal: &raw_solution,
                    damping_state,
                },
                junction_owns_steps,
                |trial| {
                    self.nonlinear_merit_scaled_at_nodal_gmin(
                        circuit,
                        matrix,
                        trial,
                        source_scale,
                        nodal_gmin,
                    )
                },
            );
            if new_solution == raw_solution {
                // The step was taken whole and satisfies its source rows.
            } else if (source_scale - 1.0).abs() <= 1.0e-12 {
                circuit.enforce_dc_ideal_voltage_constraints(&mut new_solution)?;
            } else {
                circuit
                    .enforce_scaled_dc_ideal_voltage_constraints(&mut new_solution, source_scale)?;
            }
            Self::reset_nonfinite_values(&mut new_solution);

            let voltage_converged =
                self.node_voltage_convergence_met(&solution, &new_solution, node_count)
                    && self.nature_update_converged(circuit, &solution, &new_solution);
            self.update_device_states_for_scaled_dc(
                circuit,
                matrix.team(),
                &new_solution,
                junction_gmin,
                source_scale,
            );
            match seed_mode {
                CorrectorSeedMode::StaticJfetEveryIteration => {
                    circuit.update_jfet_static_linearizations(&new_solution);
                }
                CorrectorSeedMode::StaticProbeEveryIteration => {
                    circuit.update_bjt_static_linearizations(&new_solution);
                    circuit.update_b3soi_static_linearizations(&new_solution);
                    circuit.update_jfet_static_linearizations(&new_solution);
                }
                _ => {}
            }
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            let nonlinear_residual_converged = voltage_converged
                && device_converged
                && self.try_nonlinear_residual_converged_scaled_at_nodal_gmin(
                    circuit,
                    matrix,
                    &new_solution,
                    source_scale,
                    nodal_gmin,
                )?;
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;
            solution = new_solution;

            if voltage_converged && device_converged && nonlinear_residual_converged {
                return Ok((solution, CorrectorStatus::Converged, used_iterations));
            }

            if voltage_converged && device_converged && !nonlinear_residual_converged {
                residual_stall_iterations += 1;
                if residual_stall_iterations >= residual_stall_limit {
                    break;
                }
            } else {
                residual_stall_iterations = 0;
            }
        }

        Ok((solution, CorrectorStatus::NotConverged, used_iterations))
    }

    pub(in crate::engine::convergence) fn evaluate_fallback_candidate(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        candidate: Vec<Value>,
        method_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let nonfinite = Self::has_nonfinite_values(&candidate);
        let validated = !nonfinite && self.validate_nonlinear_solution(circuit, matrix, &candidate);
        if validated {
            return Ok(Some(candidate));
        }

        if !nonfinite
            && let Some(refined) =
                self.refine_fallback_candidate(circuit, matrix, &candidate, abort)?
        {
            log::info!(
                "{} candidate required Newton polishing and is now accepted.",
                method_name
            );
            return Ok(Some(refined));
        }

        if nonfinite {
            log::warn!(
                "{} produced non-finite values; candidate rejected.",
                method_name
            );
        } else {
            log::warn!(
                "{} candidate failed convergence re-validation; candidate rejected.",
                method_name
            );
        }

        Ok(None)
    }

    pub(in crate::engine::convergence) fn refine_fallback_candidate(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        candidate: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let mut damping_state = NewtonDampingState::default();
        let refinement_iterations = self.continuation_iteration_budget(4, 12);
        let (refined, converged, _) = self.solve_scaled_nonlinear_corrector_with_seed_mode(
            circuit,
            matrix,
            1.0,
            CorrectorRun {
                initial_solution: candidate,
                damping_state: &mut damping_state,
                max_iterations: refinement_iterations,
            },
            abort,
            CorrectorSeedMode::StaticJfetEveryIteration,
        )?;
        if converged || self.validate_nonlinear_solution(circuit, matrix, &refined) {
            Ok(Some(refined))
        } else {
            Ok(None)
        }
    }

    pub(in crate::engine::convergence) fn warm_restart_after_fallback(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        restart_seed: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let (solution, status) =
            self.warm_restart_with_status(circuit, matrix, restart_seed, abort)?;
        Ok(status.converged().then_some(solution))
    }

    pub(in crate::engine::convergence) fn warm_restart_with_status(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        restart_seed: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, CorrectorStatus), SimulationError> {
        let mut damping_state = NewtonDampingState::default();
        let restart_iterations = self.nonlinear_iteration_budget(10);
        let floor = self.dc_nodal_gmin_floor(circuit);
        let (restarted, status, _) = self.solve_scaled_nonlinear_corrector_at_nodal_gmin(
            circuit,
            matrix,
            1.0,
            floor,
            CorrectorRun {
                initial_solution: restart_seed,
                damping_state: &mut damping_state,
                max_iterations: restart_iterations,
            },
            abort,
            CorrectorSeedMode::StaticJfet,
        )?;
        let validated = self.validate_nonlinear_solution(circuit, matrix, &restarted);
        Ok((
            restarted,
            if validated {
                CorrectorStatus::Converged
            } else {
                status
            },
        ))
    }

    pub(in crate::engine::convergence) fn static_probe_restart_after_fallback(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        restart_seed: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let mut damping_state = NewtonDampingState::default();
        let restart_iterations = self.continuation_iteration_budget(4, 64);
        let (restarted, converged, _) = self.solve_scaled_nonlinear_corrector_with_seed_mode(
            circuit,
            matrix,
            1.0,
            CorrectorRun {
                initial_solution: restart_seed,
                damping_state: &mut damping_state,
                max_iterations: restart_iterations,
            },
            abort,
            CorrectorSeedMode::StaticProbeEveryIteration,
        )?;
        let validated = self.validate_nonlinear_solution(circuit, matrix, &restarted);
        if converged || validated {
            Ok(Some(restarted))
        } else {
            Ok(None)
        }
    }

    pub(in crate::engine::convergence) fn legacy_hfet_inverse_branch_seed(
        &self,
        circuit: &CircuitData,
        base_seed: &[Value],
    ) -> Option<Vec<Value>> {
        let first_legacy_hfet = circuit
            .jfets
            .iter()
            .find(|jfet| jfet.uses_hfet_legacy_inverse_mode())?;
        let node_count = circuit.num_nodes();
        if node_count == 0 || base_seed.len() < node_count {
            return None;
        }

        let polarity = first_legacy_hfet.jfet_type.polarity();
        let threshold = (polarity * first_legacy_hfet.params.vto)
            .abs()
            .clamp(0.05, 1.0);
        let branch_bias = -polarity * threshold;
        if !branch_bias.is_finite() || branch_bias.abs() < 1.0e-12 {
            return None;
        }

        let mut seed = Self::normalize_initial_guess(base_seed, circuit.matrix_size());
        let mut fixed = vec![false; node_count + 1];
        fixed[0] = true;

        for src_idx in 0..circuit.voltage_sources.names.len() {
            let pos = circuit.voltage_sources.node_pos[src_idx];
            let neg = circuit.voltage_sources.node_neg[src_idx];
            let dc = circuit.voltage_sources.dc_values[src_idx];
            if !dc.is_finite() {
                continue;
            }
            match (pos, neg) {
                (node, 0) if node > 0 && node <= node_count => {
                    fixed[node] = true;
                    seed[node - 1] = dc;
                }
                (0, node) if node > 0 && node <= node_count => {
                    fixed[node] = true;
                    seed[node - 1] = -dc;
                }
                (pos_node, neg_node)
                    if pos_node > 0
                        && pos_node <= node_count
                        && neg_node > 0
                        && neg_node <= node_count =>
                {
                    fixed[pos_node] = true;
                    fixed[neg_node] = true;
                }
                _ => {}
            }
        }

        let mut hfet_terminal = vec![false; node_count + 1];
        for jfet in &circuit.jfets {
            if !jfet.uses_hfet_legacy_inverse_mode() {
                continue;
            }
            for node in [jfet.drain, jfet.gate, jfet.source] {
                if node <= node_count {
                    hfet_terminal[node] = true;
                }
            }
        }

        let mut resistor_graph = vec![Vec::new(); node_count + 1];
        for stamp in &circuit.resistors.stamps {
            let a = stamp.pp.row;
            let b = stamp.nn.row;
            if a <= node_count && b <= node_count && a != b {
                resistor_graph[a].push(b);
                resistor_graph[b].push(a);
            }
        }

        let mut visited = vec![false; node_count + 1];
        let mut any_seeded = false;
        let mut queue = std::collections::VecDeque::new();
        for start in 0..=node_count {
            if visited[start] {
                continue;
            }

            visited[start] = true;
            queue.push_back(start);
            let mut component = Vec::new();
            let mut anchor_voltage = None;
            let mut has_conflicting_anchors = false;
            let mut has_legacy_hfet_terminal = false;

            while let Some(node) = queue.pop_front() {
                component.push(node);
                has_legacy_hfet_terminal |= hfet_terminal[node];
                if fixed[node] {
                    let voltage = if node == 0 { 0.0 } else { seed[node - 1] };
                    match anchor_voltage {
                        None => anchor_voltage = Some(voltage),
                        Some(anchor) if (anchor - voltage).abs() <= 1.0e-12 => {}
                        Some(_) => has_conflicting_anchors = true,
                    }
                }

                for &other in &resistor_graph[node] {
                    if other <= node_count && !visited[other] {
                        visited[other] = true;
                        queue.push_back(other);
                    }
                }
            }

            if !has_legacy_hfet_terminal || has_conflicting_anchors {
                continue;
            }

            let component_seed = anchor_voltage.unwrap_or(branch_bias);
            for node in component {
                if node > 0 {
                    seed[node - 1] = component_seed;
                    any_seeded = true;
                }
            }
        }

        any_seeded.then_some(seed)
    }

    /// Apply BJT-specific initial guess corrections
    ///
    /// The linear presolve doesn't include BJT connections, so the base
    /// and emitter may have unrealistic voltage differences. This function
    /// corrects the initial guess to place the BJT in forward-active region:
    /// - VBE ≈ 0.7V (typical forward bias)
    /// - VCE > VCE(sat) ≈ 0.2V (avoid saturation)
    pub(in crate::engine::convergence) fn apply_bjt_initial_guess_correction(
        guess: &mut [Value],
        circuit: &CircuitData,
        seed_neutral_junctions: bool,
    ) {
        const VBE_FORWARD: Value = 0.7; // Typical forward B-E voltage
        const VCE_SAT: Value = 0.2; // Saturation voltage

        for bjt in &circuit.bjts.devices {
            if bjt.is_initially_off() || bjt.mna_promoted() {
                continue;
            }

            let collector_node = bjt.node_collector;
            let base_node = bjt.node_base;
            let emitter_node = bjt.node_emitter;

            if base_node == 0 {
                continue;
            }

            let node_voltage = |node: usize| {
                if node > 0 { guess[node - 1] } else { 0.0 }
            };
            let vc = node_voltage(collector_node);
            let vb = guess[base_node - 1];
            let ve = node_voltage(emitter_node);

            let is_npn = matches!(bjt.bjt_type, crate::device::BjtType::Npn);

            if is_npn {
                // Preserve a plausible base-emitter voltage from the linear
                // presolve. Rewriting it solely because the collector is on
                // the other side of the base can select a different DC root
                // in compact models with non-monotone literal parameters.
                let vbe = vb - ve;
                let correct_base = vbe.abs() > 1.0 || (seed_neutral_junctions && vbe.abs() < 0.1);
                let vb_new = if correct_base { ve + VBE_FORWARD } else { vb };
                let correct_collector = vc < vb_new;
                let vc_new = if correct_collector {
                    vb_new + VCE_SAT
                } else {
                    vc
                };

                if correct_base || correct_collector {
                    log::debug!(
                        "BJT {} (NPN): Correcting to forward active: Vc={:.2}->{:.2}, Vb={:.2}->{:.2}, Ve={:.2}->{:.2}",
                        bjt.name,
                        vc,
                        vc_new,
                        vb,
                        vb_new,
                        ve,
                        ve
                    );
                    if correct_base {
                        guess[base_node - 1] = vb_new;
                    }
                    if correct_collector && collector_node > 0 {
                        guess[collector_node - 1] = vc_new;
                    }
                }
            } else {
                // PNP mirror of the NPN policy above.
                let veb = ve - vb;
                let correct_base = veb.abs() > 1.0 || (seed_neutral_junctions && veb.abs() < 0.1);
                let vb_new = if correct_base { ve - VBE_FORWARD } else { vb };
                let correct_collector = vc > vb_new;
                let vc_new = if correct_collector {
                    vb_new - VCE_SAT
                } else {
                    vc
                };

                if correct_base || correct_collector {
                    log::debug!(
                        "BJT {} (PNP): Correcting to forward active: Vc={:.2}->{:.2}, Vb={:.2}->{:.2}, Ve={:.2}->{:.2}",
                        bjt.name,
                        vc,
                        vc_new,
                        vb,
                        vb_new,
                        ve,
                        ve
                    );
                    if correct_base {
                        guess[base_node - 1] = vb_new;
                    }
                    if correct_collector && collector_node > 0 {
                        guess[collector_node - 1] = vc_new;
                    }
                }
            }
        }
    }

    /// Build a constrained half-bias seed for legacy BJTs after flat Newton
    /// reaches a rail-limited cycle.
    ///
    /// The linear presolve sees the externalized base/collector resistors but
    /// not the transistor currents, so a floating transistor can inherit the
    /// open-circuit supply rail at both intrinsic terminals. Holding the base
    /// near its corrected forward-bias seed while moving the collector halfway
    /// toward the emitter is a small source-homotopy step. A constrained solve
    /// then lets the surrounding linear network establish consistent terminal
    /// currents before the real device equations are released again.
    pub(in crate::engine::convergence) fn legacy_bjt_half_bias_startup_hints(
        circuit: &CircuitData,
        startup_seed: &[Value],
    ) -> Vec<(usize, Value)> {
        const VBE_FORWARD: Value = 0.7;
        const VCE_ACTIVE_MARGIN: Value = 0.2;

        let node_count = circuit.num_nodes();
        if node_count == 0 || startup_seed.len() < node_count {
            return Vec::new();
        }

        let series_resistors: rustc_hash::FxHashMap<&str, (usize, usize)> = circuit
            .resistors
            .names
            .iter()
            .zip(&circuit.resistors.stamps)
            .map(|(name, stamp)| (name.as_str(), (stamp.pp.row, stamp.nn.row)))
            .collect();
        let externalized_terminal = |device_name: &str, suffix: &str, intrinsic_node: usize| {
            let resistor_name = format!("{device_name}.__{suffix}");
            series_resistors
                .get(resistor_name.as_str())
                .and_then(|&(first, second)| {
                    if first == intrinsic_node {
                        Some(second)
                    } else if second == intrinsic_node {
                        Some(first)
                    } else {
                        None
                    }
                })
                .unwrap_or(intrinsic_node)
        };
        let protected = circuit.force_accept_protected_nodes();
        let mut targets = vec![(0.0, 0usize); node_count];
        let node_voltage = |node: usize| {
            if node == 0 {
                0.0
            } else {
                startup_seed.get(node - 1).copied().unwrap_or(0.0)
            }
        };
        let mut add_target = |node: usize, value: Value| {
            if node == 0
                || node > node_count
                || !value.is_finite()
                || protected.get(node - 1).copied().unwrap_or(true)
            {
                return;
            }
            targets[node - 1].0 += value;
            targets[node - 1].1 += 1;
        };

        for bjt in &circuit.bjts.devices {
            if bjt.is_initially_off() || bjt.mna_promoted() || !bjt.uses_legacy_junction_limiting()
            {
                continue;
            }

            let polarity = match bjt.bjt_type {
                crate::device::BjtType::Npn => 1.0,
                crate::device::BjtType::Pnp => -1.0,
            };
            let collector_node = externalized_terminal(&bjt.name, "rc", bjt.node_collector);
            let base_node = externalized_terminal(&bjt.name, "rb", bjt.node_base);
            let emitter_node = externalized_terminal(&bjt.name, "re", bjt.node_emitter);
            let emitter = node_voltage(emitter_node);
            let seeded_base = node_voltage(base_node);
            let base_bias = polarity * (seeded_base - emitter);
            let base = if (0.1..=1.0).contains(&base_bias) {
                seeded_base
            } else {
                emitter + polarity * VBE_FORWARD
            };
            add_target(base_node, base);

            if collector_node == base_node {
                continue;
            }
            let seeded_collector = node_voltage(collector_node);
            let half_bias_collector = emitter + 0.5 * (seeded_collector - emitter);
            let active_boundary = base + polarity * VCE_ACTIVE_MARGIN;
            let collector = if polarity > 0.0 {
                half_bias_collector.max(active_boundary)
            } else {
                half_bias_collector.min(active_boundary)
            };
            add_target(collector_node, collector);
        }

        targets
            .into_iter()
            .enumerate()
            .filter_map(|(index, (sum, count))| {
                (count > 0).then_some((index + 1, sum / count as Value))
            })
            .collect()
    }

    /// Seed promoted VBIC internal MNA nodes from their owning terminal
    /// voltages. The linear presolve intentionally excludes nonlinear compact
    /// devices, so active VBIC internal rows can otherwise start at 0 V even
    /// when their external collector/base/emitter terminals are already fixed
    /// by ideal sources. That creates an artificial multi-volt internal step
    /// before Newton has evaluated the device once.
    pub(in crate::engine::convergence) fn apply_vbic_internal_initial_guess_correction(
        guess: &mut [Value],
        circuit: &CircuitData,
    ) {
        let node_voltage = |values: &[Value], node: usize| {
            if node == 0 {
                0.0
            } else {
                values.get(node - 1).copied().unwrap_or(0.0)
            }
        };

        fn set_node(values: &mut [Value], node: usize, value: Value) {
            if node > 0
                && let Some(slot) = values.get_mut(node - 1)
                && value.is_finite()
            {
                *slot = value;
            }
        }

        for bjt in &circuit.bjts.devices {
            if !bjt.mna_promoted() {
                continue;
            }

            let vc = node_voltage(guess, bjt.node_collector);
            let vb = node_voltage(guess, bjt.node_base);
            let ve = node_voltage(guess, bjt.node_emitter);
            let vs = node_voltage(guess, bjt.node_substrate);

            // A promoted VBIC instance carries its junction voltages as global
            // unknowns, so the OFF keyword's zero-junction initialization is a
            // property of this seed rather than of a device-local first
            // evaluation. Collapse every internal junction node onto the
            // emitter so vbei, vbex, vbci, vbcx and vbep all start at zero,
            // exactly the state vbicload.c installs for an OFF instance. The
            // external terminals stay untouched: OFF constrains the instance's
            // own starting bias, never the nodes it shares with the rest of
            // the circuit, and Newton is free to leave this point.
            if bjt.is_initially_off() {
                set_node(guess, bjt.node_cx, ve);
                set_node(guess, bjt.node_ci, ve);
                set_node(guess, bjt.node_bx, ve);
                set_node(guess, bjt.node_bi, ve);
                set_node(guess, bjt.node_ei, ve);
                set_node(guess, bjt.node_bp, ve);
                set_node(guess, bjt.node_si, vs);
                set_node(guess, bjt.node_rth, 0.0);
                set_node(guess, bjt.node_xf1, 0.0);
                set_node(guess, bjt.node_xf2, 0.0);
                continue;
            }

            let base_split_seed =
                if bjt.wbe > 1.0 && bjt.node_bx != bjt.node_base && bjt.node_bi != bjt.node_bx {
                    let polarity = match bjt.bjt_type {
                        crate::device::semiconductor::BjtType::Npn => 1.0,
                        crate::device::semiconductor::BjtType::Pnp => -1.0,
                    };
                    Some((vb - polarity * 0.01, vb - polarity * 0.03))
                } else {
                    None
                };
            let (vbx, vbi) = base_split_seed.unwrap_or((vb, vb));

            set_node(guess, bjt.node_cx, vc);
            set_node(guess, bjt.node_ci, vc);
            set_node(guess, bjt.node_bx, vbx);
            set_node(guess, bjt.node_bi, vbi);
            set_node(guess, bjt.node_ei, ve);
            set_node(guess, bjt.node_bp, vc);
            set_node(guess, bjt.node_si, vs);
            set_node(guess, bjt.node_rth, 0.0);
            set_node(guess, bjt.node_xf1, 0.0);
            set_node(guess, bjt.node_xf2, 0.0);
        }
    }

    /// Perform linear pre-solve to get initial voltage guess
    ///
    /// This solves the circuit with only linear devices (nonlinear devices
    /// replaced by very high resistances) to establish DC source voltages
    /// through the resistor network. This provides a much better starting
    /// point for Newton iteration than all zeros. A memoryless code model
    /// enters as its linearization at the zero solution, so feedback built
    /// from code models holds in the guess. So does a behavioral current: a
    /// node only such a current loads would otherwise start at its drive
    /// divided by the conditioning below, billions of volts from any answer.
    pub(in crate::engine::convergence) fn linear_presolve_for_guess_with_linear_stamp<F>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        mut linear_stamp: F,
    ) -> Option<Vec<Value>>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        let size = circuit.matrix_size();
        let num_nodes = circuit.num_nodes();

        matrix.clear_values();
        let mut rhs = vec![0.0; size];
        let currents = linear_stamp(circuit, matrix, &mut rhs);
        circuit.stamp_memoryless_xspice_at_rest(matrix, &mut rhs);
        circuit.stamp_behavioral_currents_at_rest(matrix, &mut rhs);
        if let Some(currents) = currents {
            currents.stamp(&circuit.current_sources, &mut rhs);
        }

        for i in 0..num_nodes {
            if let Some(idx) = matrix.get_index(i, i) {
                matrix.stamp_direct(idx, 1e-9);
            }
        }

        // A device the linear stamp leaves out -- a behavioral voltage
        // source, whose branch equation is its expression -- leaves its
        // branch row and column empty, and a system with an empty row has no
        // solution to seed Newton with: it starts from zero without asking
        // the solver to factor it.
        if (0..size)
            .any(|index| matrix.row_is_deficient(index) || matrix.column_is_deficient(index))
        {
            log::debug!("Linear presolve skipped: a device it leaves out owns an empty row");
            return None;
        }

        match matrix.solve(&rhs) {
            Ok(solution) => {
                log::debug!("Linear presolve succeeded, using as initial guess");
                for (i, &v) in solution.iter().enumerate().take(num_nodes) {
                    log::debug!("  Presolve V({}) = {:.4} V", i + 1, v);
                }
                Some(solution)
            }
            Err(_) => {
                log::debug!("Linear presolve failed, starting from zero");
                None
            }
        }
    }

    pub(in crate::engine::convergence) fn linear_presolve_for_guess(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
    ) -> Option<Vec<Value>> {
        self.linear_presolve_for_guess_with_linear_stamp(circuit, matrix, |circuit, matrix, rhs| {
            circuit.stamp_dc_bias(matrix, rhs, 1.)
        })
    }
}
