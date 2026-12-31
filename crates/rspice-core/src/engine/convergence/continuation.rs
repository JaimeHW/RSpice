//! GMIN stepping, source stepping, pseudo-transient, and arc-length continuation.
//!
//! Every aid here solves a deformed circuit on its way to the circuit itself:
//! nodes shunted to ground, sources at a fraction of their value, a
//! pseudo-capacitance anchoring each unknown. A deformed stage is never an
//! answer. An aid returns only the unmodified circuit's solution at the
//! direct solve's GMIN floor and full source strength, converged and
//! certified by the residual test a direct solve faces; otherwise it fails
//! with a [`ContinuationFailure`] naming the aid and the stage it stopped at.

use super::solve::DcSolve;
use super::*;
use crate::analysis::error::{ContinuationAid, ContinuationFailure, ContinuationStage};

/// Report that `aid` reached the circuit's own operating point, and pass its
/// outcome on.
///
/// Reported where the aid answers rather than where the ladder tries it, so a
/// rung that fails says nothing here: its failure is the run's to report. No
/// warning of its own states it, so it names no line of the run's log.
fn recorded_aid(
    aid: ContinuationAid,
    solved: Result<Vec<Value>, SimulationError>,
) -> Result<Vec<Value>, SimulationError> {
    if solved.is_ok() {
        crate::notice::record(
            crate::notice::EngineNotice::ConvergenceAid(aid),
            crate::log_scope::LogLine::NONE,
        );
    }
    solved
}

/// What a GMIN walk steps down (ngspice `cktop.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GminWalk {
    /// RSpice's nodal walk: a conductance from every node to ground and the
    /// device junction GMIN step down together to the device GMIN, and one
    /// solve then closes on the nodal floor.
    Nodal,
    /// `dynamic_gmin`, as used by the ngspice solver. The conductance from
    /// every node to ground (`CKTdiagGmin`) steps down to the device GMIN
    /// while the device GMIN (`CKTgmin`) holds where the deck sets it, and
    /// one solve then closes on the nodal floor.
    Dynamic,
    /// `new_gmin`, ngspice's "true gmin stepping": the device GMIN itself
    /// steps down while the nodal diagonal stays on its floor, so the walk's
    /// last stage is the circuit's own system.
    Device,
}

/// A walk's stride is in decades: ngspice's `factor` is `10^stride`, and it
/// starts at `gminfactor` = 10, one decade.
pub(super) const MAX_GMIN_STEP_DECADES: Value = 1.0;

/// The stages a GMIN walk tries, accepted or failed, before it stops.
pub(super) const MAX_GMIN_ATTEMPTS: usize = 2048;

/// A failure that finds the factor below 1.00005 gives up.
fn min_gmin_step_decades() -> Value {
    1.00005_f64.log10()
}

impl GminWalk {
    /// The stage after `accepted` on the way down to `walk_end`, and the
    /// stride that reaches it. `new_gmin` and `dynamic_gmin` land on their
    /// target with the factor that reaches it (`factor = CKTgmin / gtarget`),
    /// so a landing that fails retries part of the way down.
    pub(super) fn next_stage(
        self,
        accepted: Value,
        walk_end: Value,
        stride: Value,
    ) -> (Value, Value) {
        let target = Engine::next_descending_gmin(accepted, walk_end, stride);
        let lands_with_its_factor = matches!(self, Self::Device | Self::Dynamic);
        if lands_with_its_factor && walk_end > 0.0 && target == walk_end && target < accepted {
            (target, (accepted / walk_end).log10())
        } else {
            (target, stride)
        }
    }

    /// The stride after a stage that solved in `used` of ITL2's `itl2`
    /// iterations. A fast stage (at most a quarter of ITL2) raises the factor
    /// to its 1.5th power, up to `gminfactor`; a slow one (over three
    /// quarters) takes its square root, which `new_gmin` keeps at 3 or more
    /// and `dynamic_gmin` at 1.00005 or more.
    pub(super) fn stride_after_success(self, stride: Value, used: usize, itl2: usize) -> Value {
        let mut stride = stride;
        if used <= itl2 / 4 {
            stride = (stride * 1.5).min(MAX_GMIN_STEP_DECADES);
        }
        if used > 3 * itl2 / 4 {
            let least = match self {
                Self::Nodal | Self::Dynamic => min_gmin_step_decades(),
                Self::Device => 3.0_f64.log10(),
            };
            stride = (stride * 0.5).max(least);
        }
        stride
    }

    /// The stride a failed stage retries with: the fourth root of the factor,
    /// or none once the factor is below 1.00005 and the walk has stalled
    /// against a fold.
    pub(super) fn stride_after_failure(stride: Value) -> Option<Value> {
        (stride >= min_gmin_step_decades()).then_some(stride * 0.25)
    }
}

/// Controls the predictor step used by monotonic source continuation.
///
/// Keeping this policy separate from the corrector makes explicit LOCA runs
/// reproducible without changing the robust fallback policy used by ordinary
/// operating-point solves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SourceContinuationPolicy {
    initial_step: Value,
    maximum_step: Value,
    minimum_step: Value,
    aggressiveness: Value,
    maximum_steps: usize,
    corrector_iterations: usize,
}
impl SourceContinuationPolicy {
    /// Xyce/LOCA natural-parameter defaults used by simultaneous source
    /// stepping when the deck explicitly requests continuation.
    pub(crate) const XYCE_SIMULTANEOUS: Self = Self {
        initial_step: 0.2,
        maximum_step: 0.2,
        minimum_step: 1.0e-4,
        aggressiveness: 1.0,
        maximum_steps: 400,
        corrector_iterations: 20,
    };

    const ROBUST_FALLBACK: Self = Self {
        initial_step: 0.02,
        maximum_step: 0.2,
        minimum_step: 1.0e-4,
        // A negative value selects the established fixed 1.35 growth factor.
        aggressiveness: -1.0,
        maximum_steps: 512,
        corrector_iterations: 0,
    };

    fn corrector_budget(self, engine: &Engine) -> usize {
        if self.corrector_iterations == 0 {
            engine.continuation_iteration_budget(20, 16)
        } else {
            self.corrector_iterations
        }
    }

    fn step_after_success(self, step: Value, used_iterations: usize) -> Value {
        let growth = if self.aggressiveness < 0.0 {
            1.35
        } else {
            let iteration_fraction = self.corrector_iterations.saturating_sub(used_iterations)
                as Value
                / self.corrector_iterations.max(1) as Value;
            1.0 + self.aggressiveness * iteration_fraction * iteration_fraction
        };
        (step * growth).min(self.maximum_step)
    }

    fn step_after_failure(self, step: Value) -> Option<Value> {
        let reduced = step * 0.5;
        (reduced >= self.minimum_step).then_some(reduced)
    }
}

impl Engine {
    pub(in crate::engine::convergence) fn build_descending_schedule(
        mut start: Value,
        mut end: Value,
    ) -> Vec<Value> {
        if !start.is_finite() || start <= 0.0 {
            start = 1e-3;
        }
        if !end.is_finite() || end < 0.0 {
            end = 0.0;
        }
        if start < end {
            std::mem::swap(&mut start, &mut end);
        }

        let mut values = Vec::with_capacity(16);
        let mut current = start;
        values.push(current);

        while current > end && values.len() < 64 {
            let next = (current / 10.0).max(end);
            if (next - current).abs() < Value::EPSILON {
                break;
            }
            values.push(next);
            current = next;
        }

        if values.last().is_none_or(|&v| v > end) {
            values.push(end);
        }

        values
    }

    /// The deformed stages of linear GMIN stepping, largest first. Every one
    /// lies above `floor`, the nodal GMIN the direct solve uses, which is the
    /// stage that ends the walk.
    pub(in crate::engine::convergence) fn gmin_linear_schedule(&self, floor: Value) -> Vec<Value> {
        let start = self.config.convergence_config.gmin_initial.max(1e-2);
        let mut stages = Self::build_descending_schedule(start, floor);
        stages.retain(|&gmin| gmin > floor);
        stages
    }

    #[inline]
    pub(in crate::engine) fn gmin_nonlinear_schedule(&self) -> Vec<Value> {
        let conv = &self.config.convergence_config;
        let start = conv.gmin_initial.max(1e-3);
        let end = conv.gmin_target.max(0.0);
        Self::build_descending_schedule(start, end)
    }

    #[inline]
    pub(in crate::engine) fn gmin_nonlinear_schedule_for_circuit(
        &self,
        circuit: &CircuitData,
    ) -> Vec<Value> {
        let conv = &self.config.convergence_config;
        let start = conv.gmin_initial.max(1e-3);
        let end = self.dc_nodal_gmin_floor(circuit);
        Self::build_descending_schedule(start, end)
    }

    /// GMIN stepping for a linear circuit.
    ///
    /// Each stage solves the circuit with `gmin` from every node to ground,
    /// down a descending schedule that ends at the floor the direct solve
    /// used. Only that last stage, the circuit's own system, answers; a stage
    /// above it is a different circuit with every node shunted to ground.
    pub(crate) fn gmin_stepping(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
    ) -> Result<Vec<Value>, SimulationError> {
        let floor = self.dc_nodal_gmin_floor(circuit);
        let deformed = self.gmin_linear_schedule(floor);
        self.walk_linear_stages(
            circuit,
            matrix,
            ContinuationAid::GminStepping,
            (&deformed, floor),
            |circuit, matrix, rhs, gmin| self.stamp_dc_direct(circuit, matrix, rhs, gmin),
        )
    }

    /// Source stepping for a linear circuit: the sources at a rising fraction
    /// of their value, every stage at the direct solve's GMIN floor. Only the
    /// full-strength stage, the circuit's own system, answers.
    pub(crate) fn source_stepping(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
    ) -> Result<Vec<Value>, SimulationError> {
        const DEFORMED_SCALES: &[Value] = &[0.0, 0.1, 0.25, 0.5, 0.75];
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.walk_linear_stages(
            circuit,
            matrix,
            ContinuationAid::SourceStepping,
            (DEFORMED_SCALES, 1.0),
            |circuit, matrix, rhs, scale| {
                self.stamp_dc_scaled(circuit, matrix, rhs, gmin_floor, scale);
            },
        )
    }

    /// Walk a linear aid's `(deformed, own)` stages and answer with `own`,
    /// the stage that is the circuit's own system.
    ///
    /// A linear stage hands nothing on to the next one, so a deformed stage
    /// that fails does not end the walk and one that solves is not an
    /// answer: the circuit's own stage alone decides. The deformed stages
    /// still run because a solve's outcome can depend on the factorization
    /// history the solver carries between them.
    fn walk_linear_stages(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        aid: ContinuationAid,
        (deformed, own): (&[Value], Value),
        stamp: impl Fn(&CircuitData, &mut StaticMatrix, &mut [Value], Value),
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        let mut solution = Vec::with_capacity(size);
        let mut rhs = vec![0.0; size];
        let stamp_independent_behavioral = !circuit.behavioral_sources.is_empty()
            && !circuit.behavioral_sources.has_solution_dependent_sources();
        let zero_solution = stamp_independent_behavioral.then(|| vec![0.0; size]);
        let mut solve_stage = |stage: Value,
                               circuit: &mut CircuitData,
                               matrix: &mut StaticMatrix,
                               solution: &mut Vec<Value>|
         -> Result<Result<(), SolverError>, SimulationError> {
            matrix.clear_values();
            rhs.fill(0.0);
            stamp(&*circuit, matrix, &mut rhs, stage);
            if let Some(zero_solution) = zero_solution.as_deref() {
                circuit
                    .stamp_behavioral_sources(matrix, &mut rhs, zero_solution, 0.0)
                    .map_err(SimulationError::from)?;
            }
            Ok(matrix.solve_into(&rhs, solution))
        };

        let mut reached = None;
        for &stage in deformed {
            if solve_stage(stage, circuit, matrix, &mut solution)?.is_ok() {
                reached = Some(stage);
            }
        }
        match solve_stage(own, circuit, matrix, &mut solution)? {
            Ok(()) => recorded_aid(aid, Ok(solution)),
            Err(error) => Err(self.linear_continuation_failure(
                circuit,
                matrix,
                ContinuationFailure {
                    aid,
                    reached,
                    unsolved: ContinuationStage::Step(own),
                    iterations: deformed.len() + 1,
                    cause: None,
                },
                error,
            )),
        }
    }

    /// Source stepping for nonlinear circuits.
    ///
    /// Source stepping ramps sources from 0% to 100%, which helps find
    /// operating points in difficult circuits with strong nonlinearities. The
    /// adaptive implementation only advances after a converged corrector solve
    /// at the target scale; failed trial states are rolled back and retried
    /// with a smaller source increment.
    pub(crate) fn source_stepping_nonlinear_with_guess_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        self.source_stepping_nonlinear_with_policy_and_abort(
            circuit,
            matrix,
            initial_guess,
            SourceContinuationPolicy::ROBUST_FALLBACK,
            abort,
        )
    }

    /// Run source continuation with an explicit predictor/corrector policy.
    ///
    /// Explicit deck-requested LOCA continuation uses this entry point so it
    /// can run before direct Newton while ordinary solves retain their existing
    /// direct-Newton-first fallback sequence.
    pub(crate) fn source_stepping_nonlinear_with_policy_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        policy: SourceContinuationPolicy,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        recorded_aid(
            ContinuationAid::SourceStepping,
            self.walk_source_stepping_nonlinear(circuit, matrix, initial_guess, policy, abort),
        )
    }

    fn walk_source_stepping_nonlinear(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        policy: SourceContinuationPolicy,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        const SOURCE_SCALE_EPS: Value = 1.0e-12;
        let stopped = |reached: Option<Value>, unsolved: ContinuationStage, iterations: usize| {
            SimulationError::from(ContinuationFailure {
                aid: ContinuationAid::SourceStepping,
                reached,
                unsolved,
                iterations: iterations.max(1),
                cause: None,
            })
        };

        let size = circuit.matrix_size();
        let entry_state = circuit.nonlinear_state_snapshot();

        // `gillespie_src` and `spice3_src` (cktop.c) open on the MODEINITJCT
        // load.
        circuit.reopen_operating_point();
        let zero_guess = vec![0.0; size];
        let mut solution = if circuit.has_b3soi_devices() {
            Self::sanitize_initial_guess(initial_guess, size)
        } else {
            self.prefer_lower_merit_scaled_seed(circuit, matrix, initial_guess, &zero_guess, 0.0)
        };
        Self::apply_b3soi_pd_initial_guess_correction(&mut solution, circuit);
        let mut damping_state = NewtonDampingState::default();
        let source_iterations = policy.corrector_budget(self);
        let mut total_iterations = 0usize;
        let (bootstrap_solution, bootstrap_converged, bootstrap_iterations) = self
            .solve_scaled_nonlinear_corrector(
                circuit,
                matrix,
                0.0,
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut damping_state,
                    max_iterations: source_iterations,
                },
                abort,
            )?;
        total_iterations += bootstrap_iterations;
        if abort.is_aborted() {
            circuit.restore_nonlinear_state(entry_state);
            return Err(SimulationError::Aborted);
        }
        solution = if bootstrap_converged {
            bootstrap_solution
        } else {
            damping_state = NewtonDampingState::default();
            let ladder = self.zero_supply_gmin_ladder(
                circuit,
                matrix,
                CorrectorRun {
                    initial_solution: &zero_guess,
                    damping_state: &mut damping_state,
                    max_iterations: source_iterations,
                },
                &mut total_iterations,
                abort,
            )?;
            if abort.is_aborted() {
                circuit.restore_nonlinear_state(entry_state);
                return Err(SimulationError::Aborted);
            }
            let Some(solved) = ladder else {
                circuit.restore_nonlinear_state(entry_state);
                return Err(stopped(
                    None,
                    ContinuationStage::Step(0.0),
                    total_iterations.max(source_iterations),
                ));
            };
            solved
        };

        let mut accepted_scale = 0.0;
        let mut source_step = policy.initial_step;
        let mut attempts = 0usize;

        while accepted_scale < 1.0 - SOURCE_SCALE_EPS {
            let target_scale = (accepted_scale + source_step).min(1.0);
            if attempts >= policy.maximum_steps {
                circuit.restore_nonlinear_state(entry_state);
                return Err(stopped(
                    Some(accepted_scale),
                    ContinuationStage::Step(target_scale),
                    total_iterations,
                ));
            }
            if abort.is_aborted() {
                circuit.restore_nonlinear_state(entry_state);
                return Err(SimulationError::Aborted);
            }

            if target_scale <= accepted_scale + SOURCE_SCALE_EPS {
                circuit.restore_nonlinear_state(entry_state);
                return Err(stopped(
                    Some(accepted_scale),
                    ContinuationStage::Step(target_scale),
                    total_iterations,
                ));
            }

            let accepted_state = circuit.nonlinear_state_snapshot();
            let mut trial_damping_state = damping_state;
            let (candidate, converged, used_iterations) = self.solve_scaled_nonlinear_corrector(
                circuit,
                matrix,
                target_scale,
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut trial_damping_state,
                    max_iterations: source_iterations,
                },
                abort,
            )?;
            total_iterations = total_iterations.saturating_add(used_iterations);

            if abort.is_aborted() {
                circuit.restore_nonlinear_state(entry_state);
                return Err(SimulationError::Aborted);
            }

            if converged {
                solution = candidate;
                accepted_scale = target_scale;
                damping_state = trial_damping_state;
                source_step = policy.step_after_success(source_step, used_iterations);
            } else {
                circuit.restore_nonlinear_state(accepted_state);
                let Some(reduced_step) = policy.step_after_failure(source_step) else {
                    circuit.restore_nonlinear_state(entry_state);
                    return Err(stopped(
                        Some(accepted_scale),
                        ContinuationStage::Step(target_scale),
                        total_iterations,
                    ));
                };
                source_step = reduced_step;
            }

            attempts += 1;
        }

        let (polished_solution, converged, polish_iterations) = self
            .solve_scaled_nonlinear_corrector(
                circuit,
                matrix,
                1.0,
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut damping_state,
                    max_iterations: source_iterations,
                },
                abort,
            )?;
        total_iterations = total_iterations.saturating_add(polish_iterations);
        if abort.is_aborted() {
            circuit.restore_nonlinear_state(entry_state);
            return Err(SimulationError::Aborted);
        }
        if !converged {
            circuit.restore_nonlinear_state(entry_state);
            return Err(stopped(
                Some(accepted_scale),
                ContinuationStage::UnmodifiedCircuit,
                total_iterations,
            ));
        }

        Ok(polished_solution)
    }

    /// `gillespie_src` (cktop.c:503-547): when the straight solve with every
    /// supply at zero fails, a nodal GMIN steps down by decades from 1e10
    /// times GMIN to GMIN, still at zero supplies, the first stage from the
    /// MODEINITJCT load and each later one from the last. The junctions keep
    /// their own GMIN throughout. A stage that fails ends the walk.
    fn zero_supply_gmin_ladder(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        run: CorrectorRun<'_>,
        total_iterations: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let CorrectorRun {
            initial_solution,
            damping_state,
            max_iterations,
        } = run;
        let floor = self.dc_nodal_gmin_floor(circuit);
        let gmin = self.config.convergence_config.gmin_target;
        if gmin <= 0.0 {
            return Ok(None);
        }
        circuit.reopen_operating_point();
        let mut solution = initial_solution.to_vec();
        for decade in (0..=10).rev() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let nodal_gmin = (gmin * 10.0_f64.powi(decade)).max(floor);
            let (candidate, status, used_iterations) = self
                .solve_scaled_nonlinear_corrector_at_nodal_gmin(
                    circuit,
                    matrix,
                    0.0,
                    nodal_gmin,
                    CorrectorRun {
                        initial_solution: &solution,
                        damping_state: &mut *damping_state,
                        max_iterations,
                    },
                    abort,
                    super::fallback::CorrectorSeedMode::Limited,
                )?;
            *total_iterations = total_iterations.saturating_add(used_iterations);
            if !status.converged() {
                return Ok(None);
            }
            solution = candidate;
        }
        Ok(Some(solution))
    }

    /// Pseudo-transient continuation for difficult nonlinear circuits.
    ///
    /// Uses pseudo-capacitor anchoring (`Gpseudo * (x - x_prev)`) and grows the
    /// pseudo timestep as the solution stabilizes. This is a robust fallback for
    /// hard DC operating points where direct Newton/source/GMIN struggle.
    ///
    /// Every stage, the last included, solves the circuit with that anchor
    /// on each unknown, so no stage is an operating point of the circuit
    /// itself. The walk ends with one Newton solve of the unmodified circuit
    /// from its last stage, and fails if that does not converge.
    pub(crate) fn pseudo_transient_nonlinear_with_guess_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        recorded_aid(
            ContinuationAid::PseudoTransient,
            self.walk_pseudo_transient_nonlinear(circuit, matrix, initial_guess, abort),
        )
    }

    /// One pseudo-transient stage's backward-Euler pseudo-capacitor from
    /// every node to ground, anchored at the last accepted stage.
    ///
    /// Branch rows take none. They are the voltage equations of ideal sources
    /// and inductors, and a term there turns `V = E` into
    /// `V = E - g (I - I_anchor)`; the ideal-source projection of every
    /// iterate then breaks that equation, so no stage on a source-driven
    /// circuit can ever converge.
    pub(in crate::engine::convergence) fn stamp_pseudo_transient_anchor(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        anchor: &[Value],
        conductance: Value,
    ) {
        for node in 0..circuit.num_nodes().min(rhs.len()) {
            matrix.add(node, node, conductance);
            rhs[node] += conductance * anchor[node];
        }
    }

    fn walk_pseudo_transient_nonlinear(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        let mut solution = Self::sanitize_initial_guess(initial_guess, size);
        let mut anchor_solution = solution.clone();
        // ngspice's pseudo-transient is OPtran (optran.c), whose source ramp
        // (`opramptime`) zeroes `CKTstate0` and the node vector before its
        // first NIiter, as `gillespie_src` does; this walk opens on the
        // MODEINITJCT load as the other aids do.
        circuit.reopen_operating_point();

        let mut pseudo = PseudoTransient::new();
        let mut damping_state = NewtonDampingState::default();
        // Each stage is one backward-Euler pseudo step anchored by its
        // pseudo-capacitance. A stage the DC Newton limit cannot converge is
        // a step that is too long, and halving it is the remedy; a larger
        // budget only multiplied the cost of every rejected stage.
        let pseudo_iterations = self.continuation_iteration_budget(1, 16);
        let mut rhs = vec![0.0; size];
        let mut raw_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        let solve_denominator_floors = Self::dc_solve_denominator_floors(circuit, size);

        let mut accepted_dt = None;
        let mut total_iterations = 0usize;
        while !pseudo.is_complete() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let stage_dt = pseudo.dt();
            let pseudo_conductance = pseudo.conductance(0);
            let mut stage_converged = false;
            let mut refines_solve = false;

            for _ in 0..pseudo_iterations {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                total_iterations += 1;
                rhs.fill(0.0);
                matrix.clear_values();

                Self::stamp_pseudo_transient_anchor(
                    circuit,
                    matrix,
                    &mut rhs,
                    &anchor_solution,
                    pseudo_conductance,
                );
                Self::stamp_node_conditioning_diagonal(circuit, matrix, size, 1e-12);

                let currents = circuit.stamp_dc_bias(matrix, &mut rhs, 1.);
                // As for a failed linear solve: a non-finite device evaluation
                // ends this pseudo-transient stage, not the run.
                if let Err(error) = self.try_stamp_operating_point_newton_system(
                    circuit,
                    matrix,
                    (&mut rhs, currents),
                    OperatingPointProbe {
                        solution: &solution,
                        time: 0.0,
                        analysis: crate::xspice::AnalysisType::DcOp,
                        junction_gmin: self.effective_device_junction_gmin(
                            self.config.convergence_config.gmin_target,
                        ),
                    },
                    false,
                    &mut correction_rhs,
                ) {
                    if error.nonfinite_trial_detail().is_none() {
                        return Err(error);
                    }
                    // Nothing a reduced stage changes reaches this failure:
                    // the pseudo conductance deforms the matrix, while the
                    // stamp that refused to evaluate depends only on the
                    // iterate it was handed. Re-entering at that iterate would
                    // fail its first stamp again at every reduction, so the
                    // stage would die without taking a single Newton step.
                    // Restart it from the anchor, which is the last point the
                    // devices did evaluate at.
                    solution = anchor_solution.clone();
                    break;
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
                    Err(_) => break,
                }
                if refines_solve && !uses_direct_correction {
                    self.refine_newton_solution(circuit, matrix, &rhs, &mut raw_solution);
                }

                let mut new_solution = self.apply_damping_strategy_for_circuit(
                    circuit.has_b3soi_devices(),
                    &circuit.non_electrical_state_mask(),
                    DampingStep {
                        old: &solution,
                        proposal: &raw_solution,
                        damping_state: &mut damping_state,
                    },
                    Self::junction_limiting_owns_newton_steps(circuit)
                        || self.b3soi_limiter_owns_global_damping(circuit),
                    |trial| {
                        self.nonlinear_merit_with_pseudo_transient(
                            circuit,
                            matrix,
                            trial,
                            &anchor_solution,
                            pseudo_conductance,
                        )
                    },
                );
                if new_solution != raw_solution {
                    circuit.enforce_dc_ideal_voltage_constraints(&mut new_solution)?;
                }
                Self::reset_nonfinite_values(&mut new_solution);

                let converged =
                    self.node_voltage_convergence_met(
                        &solution,
                        &new_solution,
                        circuit.num_nodes(),
                    ) && self.nature_update_converged(circuit, &solution, &new_solution);
                self.update_device_states_for_dc(circuit, matrix.team(), &new_solution);
                solution = new_solution;
                let device_converged =
                    self.devices_converged_after_solve(circuit, matrix, &rhs, &solution, converged);
                let nonlinear_residual_converged = converged
                    && device_converged
                    && self.try_nonlinear_residual_converged_with_pseudo_transient(
                        circuit,
                        matrix,
                        &solution,
                        &anchor_solution,
                        pseudo_conductance,
                    )?;
                refines_solve = converged && device_converged && !nonlinear_residual_converged;

                if converged && device_converged && nonlinear_residual_converged {
                    stage_converged = true;
                    break;
                }
            }

            if stage_converged {
                anchor_solution = solution.clone();
                accepted_dt = Some(stage_dt);
                pseudo.advance_on_success();
            } else if !pseudo.reduce_on_failure() {
                return Err(ContinuationFailure {
                    aid: ContinuationAid::PseudoTransient,
                    reached: accepted_dt,
                    unsolved: ContinuationStage::Step(stage_dt),
                    iterations: total_iterations.max(1),
                    cause: None,
                }
                .into());
            }
        }

        let (closed, status) = self.warm_restart_with_status(circuit, matrix, &solution, abort)?;
        let failure = ContinuationFailure {
            aid: ContinuationAid::PseudoTransient,
            reached: accepted_dt,
            unsolved: ContinuationStage::UnmodifiedCircuit,
            iterations: total_iterations.max(1),
            cause: None,
        };
        // A pseudo-capacitor can constrain an otherwise free state. Report
        // the unmodified system's own solver failure, with its row names.
        match status {
            super::fallback::CorrectorStatus::Converged => Ok(closed),
            super::fallback::CorrectorStatus::NotConverged => Err(failure.into()),
            super::fallback::CorrectorStatus::SolverFailed(error) => {
                Err(self.linear_continuation_failure(circuit, matrix, failure, error))
            }
        }
    }

    /// Arc-length continuation fallback for strongly nonlinear or multi-solution circuits.
    ///
    /// Uses predictor-corrector continuation on source scale (lambda: 0 -> 1) with
    /// adaptive arc-length control. This improves robustness near turning points.
    pub(crate) fn arc_length_continuation_nonlinear_with_guess_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        let mut current_solution = Self::sanitize_initial_guess(initial_guess, size);
        // A source homotopy from lambda = 0, which opens on the MODEINITJCT
        // load as `gillespie_src` (cktop.c) does.
        circuit.reopen_operating_point();
        let arc_newton_iters = self.continuation_iteration_budget(8, 16);

        let mut arc_cfg = ArcLengthConfig {
            tolerance: self.config.tolerance,
            max_steps: Self::ARC_LENGTH_MAX_STEPS,
            max_newton_iters: arc_newton_iters,
            ..ArcLengthConfig::default()
        };
        // Keep arc steps conservative for DC fallback stability.
        arc_cfg.initial_step = arc_cfg.initial_step.min(0.15);
        arc_cfg.max_step = arc_cfg.max_step.min(0.25);

        let mut arc = ArcLengthContinuation::with_config(size, arc_cfg.clone());
        let mut damping_state = NewtonDampingState::default();
        // Bootstrap to a consistent lambda=0 operating point before continuation.
        let (bootstrap_solution, _, _) = self.solve_scaled_nonlinear_corrector(
            circuit,
            matrix,
            0.0,
            CorrectorRun {
                initial_solution: &current_solution,
                damping_state: &mut damping_state,
                max_iterations: arc_newton_iters,
            },
            abort,
        )?;
        current_solution = bootstrap_solution;
        arc.initialize(&current_solution);

        let mut accepted_lambda = 0.0;
        while !arc.is_complete() && !arc.is_failed() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (predicted_solution, target_lambda) = arc.predict(&current_solution);
            let (corrected_solution, converged, newton_iters) = self
                .solve_scaled_nonlinear_corrector(
                    circuit,
                    matrix,
                    target_lambda,
                    CorrectorRun {
                        initial_solution: &predicted_solution,
                        damping_state: &mut damping_state,
                        max_iterations: arc_cfg.max_newton_iters,
                    },
                    abort,
                )?;

            if converged {
                arc.accept_step(&corrected_solution, target_lambda, newton_iters);
                current_solution = corrected_solution;
                accepted_lambda = target_lambda;
            } else if !arc.reject_step() {
                break;
            }
        }

        if arc.is_complete() {
            // The walk counts a point within its tolerance of lambda = 1 as
            // complete, and that point still has the sources short of full
            // strength. Close it at full strength.
            if accepted_lambda == 1.0 {
                return Ok(current_solution);
            }
            let (closed, converged, _) = self.solve_scaled_nonlinear_corrector(
                circuit,
                matrix,
                1.0,
                CorrectorRun {
                    initial_solution: &current_solution,
                    damping_state: &mut damping_state,
                    max_iterations: arc_cfg.max_newton_iters,
                },
                abort,
            )?;
            if converged {
                return Ok(closed);
            }
        }
        log::warn!(
            "Arc-length continuation did not reach the full-strength circuit. Falling back to monotonic source continuation."
        );
        self.source_stepping_nonlinear_with_guess_and_abort(
            circuit,
            matrix,
            &current_solution,
            abort,
        )
    }

    /// Homotopy for stiff JFET-family gate generation-recombination branches.
    ///
    /// The final accepted point is always solved and validated with the full
    /// branch strength. Intermediate scales only provide a smoother path to the
    /// same operating-point equations.
    pub(crate) fn gate_generation_stepping_nonlinear_with_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        recorded_aid(
            ContinuationAid::GateGenerationStepping,
            self.walk_gate_generation_stepping_nonlinear(circuit, matrix, initial_guess, abort),
        )
    }

    fn walk_gate_generation_stepping_nonlinear(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        if !circuit.has_jfet_gate_generation_branches() {
            return Err(SimulationError::ConvergenceFailed(0));
        }
        // A homotopy in the gate generation from zero, which opens on the
        // MODEINITJCT load as `gillespie_src` (cktop.c) does from zero
        // sources.
        circuit.reopen_operating_point();

        const INITIAL_STEP: Value = 0.02;
        const MAX_STEP: Value = 0.2;
        const MIN_STEP: Value = 1.0e-4;
        const STEP_GROWTH: Value = 1.35;
        const STEP_SHRINK: Value = 0.5;
        const SCALE_EPS: Value = 1.0e-12;
        const MAX_ATTEMPTS: usize = 512;
        let stopped = |reached: Option<Value>, unsolved: ContinuationStage, iterations: usize| {
            SimulationError::from(ContinuationFailure {
                aid: ContinuationAid::GateGenerationStepping,
                reached,
                unsolved,
                iterations: iterations.max(1),
                cause: None,
            })
        };

        let size = circuit.matrix_size();
        let mut solution = Self::sanitize_initial_guess(initial_guess, size);
        let mut damping_state = NewtonDampingState::default();
        let corrector_iterations = self.continuation_iteration_budget(8, 16);
        let mut total_iterations = 0usize;

        circuit.set_jfet_gate_generation_scale(0.0);
        let (relaxed_solution, relaxed_converged, relaxed_iterations) = self
            .solve_scaled_nonlinear_corrector_with_seed_mode(
                circuit,
                matrix,
                1.0,
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut damping_state,
                    max_iterations: corrector_iterations,
                },
                abort,
                super::fallback::CorrectorSeedMode::Limited,
            )?;
        total_iterations = total_iterations.saturating_add(relaxed_iterations);
        if abort.is_aborted() {
            circuit.set_jfet_gate_generation_scale(1.0);
            return Err(SimulationError::Aborted);
        }
        if !relaxed_converged {
            circuit.set_jfet_gate_generation_scale(1.0);
            return Err(stopped(
                None,
                ContinuationStage::Step(0.0),
                total_iterations,
            ));
        }
        solution = relaxed_solution;

        let mut accepted_scale = 0.0;
        let mut scale_step = INITIAL_STEP;
        let mut attempts = 0usize;

        while accepted_scale < 1.0 - SCALE_EPS {
            let target_scale = (accepted_scale + scale_step).min(1.0);
            if attempts >= MAX_ATTEMPTS {
                circuit.set_jfet_gate_generation_scale(1.0);
                return Err(stopped(
                    Some(accepted_scale),
                    ContinuationStage::Step(target_scale),
                    total_iterations,
                ));
            }
            if abort.is_aborted() {
                circuit.set_jfet_gate_generation_scale(1.0);
                return Err(SimulationError::Aborted);
            }

            if target_scale <= accepted_scale + SCALE_EPS {
                circuit.set_jfet_gate_generation_scale(1.0);
                return Err(stopped(
                    Some(accepted_scale),
                    ContinuationStage::Step(target_scale),
                    total_iterations,
                ));
            }

            let accepted_state = circuit.nonlinear_state_snapshot();
            let mut trial_damping_state = damping_state;
            circuit.set_jfet_gate_generation_scale(target_scale);
            let (candidate, converged, used_iterations) = self
                .solve_scaled_nonlinear_corrector_with_seed_mode(
                    circuit,
                    matrix,
                    1.0,
                    CorrectorRun {
                        initial_solution: &solution,
                        damping_state: &mut trial_damping_state,
                        max_iterations: corrector_iterations,
                    },
                    abort,
                    super::fallback::CorrectorSeedMode::Limited,
                )?;
            total_iterations = total_iterations.saturating_add(used_iterations);

            if abort.is_aborted() {
                circuit.set_jfet_gate_generation_scale(1.0);
                return Err(SimulationError::Aborted);
            }

            if converged {
                solution = candidate;
                accepted_scale = target_scale;
                damping_state = trial_damping_state;
                scale_step = (scale_step * STEP_GROWTH).min(MAX_STEP);
            } else {
                circuit.restore_nonlinear_state(accepted_state);
                scale_step *= STEP_SHRINK;
                if scale_step < MIN_STEP {
                    circuit.set_jfet_gate_generation_scale(1.0);
                    return Err(stopped(
                        Some(accepted_scale),
                        ContinuationStage::Step(target_scale),
                        total_iterations,
                    ));
                }
            }

            attempts += 1;
        }

        circuit.set_jfet_gate_generation_scale(1.0);
        let (polished, converged, polish_iterations) = self
            .solve_scaled_nonlinear_corrector_with_seed_mode(
                circuit,
                matrix,
                1.0,
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut damping_state,
                    max_iterations: corrector_iterations,
                },
                abort,
                super::fallback::CorrectorSeedMode::Limited,
            )?;
        total_iterations = total_iterations.saturating_add(polish_iterations);
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if !converged {
            return Err(stopped(
                Some(accepted_scale),
                ContinuationStage::UnmodifiedCircuit,
                total_iterations,
            ));
        }

        Ok(polished)
    }

    /// GMIN stepping for very difficult nonlinear circuits
    ///
    /// GMIN stepping starts with a large GMIN (1e-3) added to each node,
    /// then progressively reduces it to the normal value (1e-12).
    /// This helps BJT and other semiconductor devices find their operating
    /// point by initially providing a strong DC path that's gradually removed.
    /// This is a technique used in commercial SPICE simulators like Spectre/HSPICE.
    ///
    /// The walk ends at exactly the floor the direct solve uses, so its last
    /// stage is the circuit's own system, converged by the direct solve's
    /// tests. A walk that cannot get there fails; it never answers with a
    /// stage above the floor.
    pub(crate) fn gmin_stepping_nonlinear_with_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        recorded_aid(
            ContinuationAid::GminStepping,
            self.walk_gmin_stepping_nonlinear(
                circuit,
                matrix,
                initial_guess,
                abort,
                self.nodal_gmin_walk(),
            ),
        )
    }

    /// The nodal walk the operating-point ladder runs first: ngspice's own
    /// `dynamic_gmin` under the ngspice policy, RSpice's nodal walk elsewhere.
    /// Holding the device GMIN through the walk cost the native solver two
    /// operating points QSPICE finds: CircuitSim90 chip2, whose walk crept
    /// between 3e-12 and 1.5e-12 S for 55 s, and Xyce's gstep2.
    fn nodal_gmin_walk(&self) -> GminWalk {
        if self.config.resolved_numerical_policy().nonlinear
            == crate::config::NonlinearPolicy::Ngspice
        {
            GminWalk::Dynamic
        } else {
            GminWalk::Nodal
        }
    }

    /// ngspice's true GMIN stepping (`new_gmin`, cktop.c), the GMIN stage its
    /// operating-point ladder runs when dynamic GMIN stepping fails: the
    /// device GMIN steps down from 1e-3 to its own value while the nodal
    /// diagonal stays on its floor.
    ///
    /// A node held only by device GMIN, between off devices, keeps its
    /// divider of junction and channel conductances on every stage. Dynamic
    /// GMIN stepping adds a pull to ground there, comparable to the device
    /// GMIN at its last stage, and its closing solve has to remove that pull
    /// from every such node at once.
    pub(crate) fn true_gmin_stepping_nonlinear_with_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        recorded_aid(
            ContinuationAid::GminStepping,
            self.walk_gmin_stepping_nonlinear(
                circuit,
                matrix,
                initial_guess,
                abort,
                GminWalk::Device,
            ),
        )
    }

    fn walk_gmin_stepping_nonlinear(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        abort: &dyn AbortSignal,
        walk: GminWalk,
    ) -> Result<Vec<Value>, SimulationError> {
        // ngspice's `dynamic_gmin` and `new_gmin` (`cktop.c`), in decades: a
        // step is log10 of its `factor`.
        let stopped = |reached: Option<Value>, unsolved: Value, iterations: usize| {
            SimulationError::from(ContinuationFailure {
                aid: ContinuationAid::GminStepping,
                reached,
                unsolved: ContinuationStage::Step(unsolved),
                iterations: iterations.max(1),
                cause: None,
            })
        };

        let gmin_scales = self.gmin_nonlinear_schedule_for_circuit(circuit);
        let start_gmin = gmin_scales.first().copied().unwrap_or(1.0e-3).max(0.0);
        let final_gmin = self.dc_nodal_gmin_floor(circuit);
        let device_gmin = self.config.convergence_config.junction_gmin_target.max(0.0);
        // `dynamic_gmin` steps CKTdiagGmin down to gtarget = MAX(CKTgmin,
        // CKTgshunt) and then solves once at CKTgshunt: the walk stops at the
        // device GMIN and closes on the floor in one solve. `new_gmin` steps
        // CKTgmin down to the device GMIN itself, over the floor.
        let walk_end = match walk {
            GminWalk::Nodal | GminWalk::Dynamic => device_gmin.max(final_gmin),
            GminWalk::Device => device_gmin,
        };
        let stage_at = |gmin: Value| self.gmin_walk_stage(walk, gmin, final_gmin);

        let size = circuit.matrix_size();

        // A finite seed can legitimately be large or uniform. Only discard
        // non-finite seeds, restoring device startup hints after the reset.
        let mut solution = Self::sanitize_initial_guess(initial_guess, size);
        if Self::has_nonfinite_values(initial_guess) {
            Self::apply_bjt_initial_guess_correction(&mut solution, circuit, true);
            Self::apply_b3soi_pd_initial_guess_correction(&mut solution, circuit);
            Self::apply_bsim4_internal_gate_initial_guess_correction(&mut solution, circuit);
            Self::apply_vbic_internal_initial_guess_correction(&mut solution, circuit);
        }
        // `dynamic_gmin`, `new_gmin` and `spice3_gmin` (cktop.c) open on the
        // MODEINITJCT load.
        circuit.reopen_operating_point();
        let mut damping_state = NewtonDampingState::default();
        // Each stage takes the iterations `NIiter(ckt, ckt->CKTdcTrcvMaxIter)`
        // allows there; the factor adapts to ITL2 itself.
        let gmin_iterations = self.gmin_stage_newton_budget();
        let itl2 = self.config.dc_transfer_max_iterations.max(1);
        let mut total_iterations = 0usize;

        // ngspice's walk starts one full factor above its first stage
        // (`OldGmin = 1e-2; CKTdiagGmin = OldGmin / factor`), so a first stage
        // that fails is retried nearer that start with a smaller factor, as
        // any failed stage is.
        let mut accepted_gmin = start_gmin * 10.0_f64.powf(MAX_GMIN_STEP_DECADES);
        let mut reached = None;
        let mut step_decades = MAX_GMIN_STEP_DECADES;
        let mut attempts = 0usize;

        while accepted_gmin > walk_end {
            let (target_gmin, stride) = walk.next_stage(accepted_gmin, walk_end, step_decades);
            step_decades = stride;
            if attempts >= MAX_GMIN_ATTEMPTS || target_gmin >= accepted_gmin {
                return Err(stopped(
                    reached,
                    target_gmin.min(accepted_gmin),
                    total_iterations,
                ));
            }
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            let accepted_state = circuit.nonlinear_state_snapshot();
            let mut trial_damping_state = damping_state;
            log::debug!(
                "GMIN stepping: attempting GMIN {:.2e} -> {:.2e}",
                accepted_gmin,
                target_gmin
            );

            let (candidate, converged, used_iterations) = self.solve_gmin_nonlinear_corrector(
                circuit,
                matrix,
                stage_at(target_gmin),
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut trial_damping_state,
                    max_iterations: gmin_iterations,
                },
                abort,
            )?;
            total_iterations = total_iterations.saturating_add(used_iterations);

            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            if converged {
                solution = candidate;
                accepted_gmin = target_gmin;
                reached = Some(target_gmin);
                damping_state = trial_damping_state;
                step_decades = walk.stride_after_success(step_decades, used_iterations, itl2);
            } else {
                circuit.restore_nonlinear_state(accepted_state);
                // A failure retries from the accepted stage.
                match GminWalk::stride_after_failure(step_decades) {
                    Some(stride) => step_decades = stride,
                    None => return Err(stopped(reached, target_gmin, total_iterations)),
                }
            }

            attempts += 1;
            log::debug!(
                "GMIN step accepted at {:.0e}; solution: {:?}",
                accepted_gmin,
                solution
                    .iter()
                    .take(8)
                    .map(|v| format!("{:.2}", v))
                    .collect::<Vec<_>>()
            );
        }

        if walk != GminWalk::Device && walk_end > final_gmin {
            // The closing solve takes the direct solve's ITL1 budget, as
            // `NIiter(ckt, iterlim)` does after the walk.
            let (candidate, converged, used_iterations) = self.solve_gmin_nonlinear_corrector(
                circuit,
                matrix,
                stage_at(final_gmin),
                CorrectorRun {
                    initial_solution: &solution,
                    damping_state: &mut damping_state,
                    max_iterations: self.dc_direct_newton_budget(),
                },
                abort,
            )?;
            total_iterations = total_iterations.saturating_add(used_iterations);
            if !converged {
                return Err(stopped(reached, final_gmin, total_iterations));
            }
            solution = candidate;
        }

        // Log the actual GMIN stepping result for debugging
        log::debug!(
            "DC operating point candidate after GMIN stepping ({} nodes): {:?}",
            solution.len(),
            solution
                .iter()
                .take(10)
                .map(|v| format!("{:.2}", v))
                .collect::<Vec<_>>()
        );

        log::info!("GMIN stepping converged successfully");

        Ok(solution)
    }

    /// The next GMIN stage below `accepted_gmin`, `step_decades` further
    /// down. A step that reaches the floor lands on it exactly, never on a
    /// rounding of it, so the walk ends at the circuit's own system.
    fn next_descending_gmin(accepted_gmin: Value, final_gmin: Value, step_decades: Value) -> Value {
        if final_gmin <= 0.0 {
            let floor = 1.0e-30;
            let next = 10.0_f64.powf(accepted_gmin.max(floor).log10() - step_decades);
            if next <= floor { 0.0 } else { next }
        } else {
            let next = 10.0_f64.powf(accepted_gmin.log10() - step_decades);
            if next <= final_gmin { final_gmin } else { next }
        }
    }

    /// The conductances of a stage of `walk` at `gmin`, over the nodal
    /// `floor`.
    fn gmin_walk_stage(&self, walk: GminWalk, gmin: Value, floor: Value) -> GminStage {
        match walk {
            GminWalk::Nodal => GminStage {
                nodal: gmin,
                junction: self.gmin_stage_junction_gmin(gmin),
            },
            // The junctions hold the GMIN the direct solve gives them.
            GminWalk::Dynamic => GminStage {
                nodal: gmin,
                junction: self.gmin_stage_junction_gmin(0.0),
            },
            GminWalk::Device => GminStage {
                nodal: floor,
                junction: self.effective_device_junction_gmin(gmin),
            },
        }
    }

    /// Device junction GMIN for a stage at nodal `gmin` that steps the
    /// junctions with the nodes: RSpice's nodal walk in DC and the transient
    /// step rescue. ngspice's `dynamic_gmin` holds `CKTgmin` instead.
    ///
    /// Above the floor the junctions carry the stage's gmin. They never go
    /// below the value the direct solve uses, so the last stage is the
    /// circuit's own system even where the nodal floor is zero.
    pub(in crate::engine) fn gmin_stage_junction_gmin(&self, gmin: Value) -> Value {
        self.effective_device_junction_gmin(gmin.max(self.config.convergence_config.gmin_target))
    }

    fn solve_gmin_nonlinear_corrector(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        stage: GminStage,
        run: CorrectorRun<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, bool, usize), SimulationError> {
        let CorrectorRun {
            initial_solution,
            damping_state,
            max_iterations,
        } = run;
        let mut solution = initial_solution.to_vec();
        let junction_gmin = stage.junction;
        let floor = self.dc_nodal_gmin_floor(circuit);
        self.update_device_states_for_dc_with_junction_gmin(
            circuit,
            matrix.team(),
            &solution,
            junction_gmin,
        );
        let mut used_iterations = 0usize;
        let mut rhs = vec![0.0; solution.len()];
        let mut raw_solution = Vec::with_capacity(solution.len());
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        let solve_denominator_floors = Self::dc_solve_denominator_floors(circuit, solution.len());
        let mut refines_solve = false;

        for iteration in 0..max_iterations {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            used_iterations = iteration + 1;
            rhs.fill(0.0);
            matrix.clear_values();

            Self::stamp_nodal_gmin_stage(circuit, matrix, stage.nodal, floor);
            let node_count = circuit.num_nodes().min(solution.len());

            let currents = circuit.stamp_dc_bias(matrix, &mut rhs, 1.);
            // A non-finite device evaluation at this corrector iterate fails
            // the continuation step, exactly as a failed linear solve does;
            // the caller then shortens its stride instead of ending the run.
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
                false,
                &mut correction_rhs,
            ) {
                if error.nonfinite_trial_detail().is_none() {
                    return Err(error);
                }
                return Ok((solution, false, used_iterations));
            }
            if stage.nodal <= floor {
                Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, floor)?;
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
                Err(_) => return Ok((solution, false, used_iterations)),
            }
            if refines_solve && !uses_direct_correction {
                self.refine_newton_solution(circuit, matrix, &rhs, &mut raw_solution);
            }

            let mut new_solution = self.apply_damping_strategy_for_circuit(
                circuit.has_b3soi_devices(),
                &circuit.non_electrical_state_mask(),
                DampingStep {
                    old: &solution,
                    proposal: &raw_solution,
                    damping_state,
                },
                Self::junction_limiting_owns_newton_steps(circuit)
                    || self.b3soi_limiter_owns_global_damping(circuit),
                |trial| self.nonlinear_merit_at_gmin_stage(circuit, matrix, trial, stage),
            );
            if new_solution != raw_solution {
                circuit.enforce_dc_ideal_voltage_constraints(&mut new_solution)?;
            }
            Self::reset_nonfinite_values(&mut new_solution);

            let voltage_converged =
                self.node_voltage_convergence_met(&solution, &new_solution, node_count)
                    && self.nature_update_converged(circuit, &solution, &new_solution);
            self.update_device_states_for_dc_with_junction_gmin(
                circuit,
                matrix.team(),
                &new_solution,
                junction_gmin,
            );
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            // The residual check evaluates the devices at the new iterate; a
            // non-finite evaluation there fails the stage, as one at this
            // corrector's own stamp above does.
            let nonlinear_residual_converged = voltage_converged
                && device_converged
                && match self.try_nonlinear_residual_converged_at_gmin_stage(
                    circuit,
                    matrix,
                    &new_solution,
                    stage,
                ) {
                    Ok(converged) => converged,
                    Err(error) if error.nonfinite_trial_detail().is_some() => {
                        return Ok((solution, false, used_iterations));
                    }
                    Err(error) => return Err(error),
                };
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;
            solution = new_solution;

            if voltage_converged && device_converged && nonlinear_residual_converged {
                return Ok((solution, true, used_iterations));
            }
        }

        Ok((solution, false, used_iterations))
    }
}

#[cfg(test)]
mod source_continuation_policy_tests {
    use super::SourceContinuationPolicy;

    #[test]
    fn xyce_simultaneous_policy_matches_loca_defaults() {
        let policy = SourceContinuationPolicy::XYCE_SIMULTANEOUS;
        assert_eq!(policy.initial_step, 0.2);
        assert_eq!(policy.maximum_step, 0.2);
        assert_eq!(policy.minimum_step, 1.0e-4);
        assert_eq!(policy.aggressiveness, 1.0);
        assert_eq!(policy.maximum_steps, 400);
        assert_eq!(policy.corrector_iterations, 20);
    }

    #[test]
    fn xyce_success_adapts_from_corrector_work_and_clips_to_maximum() {
        let policy = SourceContinuationPolicy::XYCE_SIMULTANEOUS;

        // 10/20 unused iterations gives a 1 + (1/2)^2 = 1.25 factor.
        assert!((policy.step_after_success(0.1, 10) - 0.125).abs() < 1.0e-15);
        // A zero-iteration corrector doubles the step, then the configured
        // maximum clips it.
        assert!((policy.step_after_success(0.15, 0) - 0.2).abs() < 1.0e-15);
        // A fully spent corrector budget neither grows nor shrinks a success.
        assert!((policy.step_after_success(0.1, 20) - 0.1).abs() < 1.0e-15);
    }

    #[test]
    fn xyce_failure_halves_until_the_minimum_step() {
        let policy = SourceContinuationPolicy::XYCE_SIMULTANEOUS;
        assert_eq!(policy.step_after_failure(0.2), Some(0.1));
        assert_eq!(policy.step_after_failure(2.0e-4), Some(1.0e-4));
        assert_eq!(policy.step_after_failure(1.0e-4), None);
    }
}

#[cfg(test)]
mod gmin_walk_schedule_tests {
    use super::{Engine, GminStage, GminWalk, MAX_GMIN_STEP_DECADES};
    use crate::config::NumericalPolicy;
    use crate::config::SimulationConfig;

    /// The ngspice policy runs ngspice's `dynamic_gmin`, which steps the
    /// conductance from every node to ground and holds the device GMIN where
    /// the deck sets it (cktop.c). The other policies step the junctions with
    /// the nodes. `new_gmin` holds the nodes on their floor and steps the
    /// device GMIN.
    #[test]
    fn the_ngspice_policy_holds_the_device_gmin_through_dynamic_gmin_stepping() {
        for policy in [
            NumericalPolicy::NATIVE,
            NumericalPolicy::NGSPICE,
            NumericalPolicy::XYCE,
        ] {
            let engine = Engine::new(SimulationConfig::default().with_numerical_policy(policy));
            let device = engine.config.convergence_config.junction_gmin_target;
            assert!(device > 0.0 && device < 1.0e-6);
            let (walk, junction) = if policy == NumericalPolicy::NGSPICE {
                (GminWalk::Dynamic, device)
            } else {
                (GminWalk::Nodal, 1.0e-6)
            };
            assert_eq!(engine.nodal_gmin_walk(), walk, "{policy:?}");
            assert_eq!(
                engine.gmin_walk_stage(walk, 1.0e-6, 1.0e-15),
                GminStage {
                    nodal: 1.0e-6,
                    junction,
                },
                "{policy:?}"
            );
            assert_eq!(
                engine.gmin_walk_stage(GminWalk::Device, 1.0e-6, 1.0e-15),
                GminStage {
                    nodal: 1.0e-15,
                    junction: 1.0e-6,
                },
                "{policy:?}"
            );
        }
    }

    /// ngspice's `new_gmin` adapts its factor as `dynamic_gmin` does, except
    /// that a slow stage keeps it at 3 or more and a landing on the target
    /// takes the factor that reaches it (cktop.c). Strides are in decades.
    #[test]
    fn true_gmin_stepping_follows_new_gmin_s_factor_schedule() {
        let itl2 = 100;
        let three = 3.0_f64.log10();
        // A stage in at most a quarter of ITL2 raises the factor to its 1.5th
        // power, up to `gminfactor` = 10.
        assert_eq!(GminWalk::Device.stride_after_success(0.5, 25, itl2), 0.75);
        assert_eq!(
            GminWalk::Device.stride_after_success(0.8, 25, itl2),
            MAX_GMIN_STEP_DECADES
        );
        // One between a quarter and three quarters keeps it.
        assert_eq!(GminWalk::Device.stride_after_success(0.5, 75, itl2), 0.5);
        // A slower one takes its square root, which `new_gmin` keeps at 3 or
        // more and `dynamic_gmin` at 1.00005 or more.
        assert_eq!(GminWalk::Device.stride_after_success(1.0, 76, itl2), 0.5);
        assert_eq!(GminWalk::Device.stride_after_success(0.5, 76, itl2), three);
        assert_eq!(GminWalk::Nodal.stride_after_success(0.5, 76, itl2), 0.25);
        assert_eq!(GminWalk::Dynamic.stride_after_success(0.5, 76, itl2), 0.25);
        // A failure retries with the fourth root until the factor is below
        // 1.00005.
        assert_eq!(GminWalk::stride_after_failure(1.0), Some(0.25));
        assert_eq!(GminWalk::stride_after_failure(1.0e-5), None);
        // `new_gmin` and `dynamic_gmin` land on their target with the factor
        // that reaches it, so a failed landing retries part of the way down.
        for walk in [GminWalk::Device, GminWalk::Dynamic] {
            let (target, stride) = walk.next_stage(3.0e-12, 1.0e-12, 1.0);
            assert_eq!(target, 1.0e-12);
            assert!((stride - three).abs() < 1.0e-12, "{walk:?} {stride}");
        }
        assert_eq!(
            GminWalk::Nodal.next_stage(3.0e-12, 1.0e-12, 1.0),
            (1.0e-12, 1.0)
        );
        let (target, stride) = GminWalk::Device.next_stage(1.0e-3, 1.0e-12, 1.0);
        assert!((target / 1.0e-4 - 1.0).abs() < 1.0e-12, "{target}");
        assert_eq!(stride, 1.0);
    }
}

/// An aid answers with the unmodified circuit's operating point or fails
/// with the stage it stopped at; a deformed stage is never the answer.
#[cfg(test)]
mod operating_point_rule_tests {
    use super::*;
    use crate::abort_signal::NoAbort;
    use crate::config::SimulationConfig;

    fn linked(engine: &Engine, mut circuit: CircuitData) -> (CircuitData, StaticMatrix) {
        let matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        (circuit, matrix)
    }

    /// One node with `current` injected into it and a conductance to ground
    /// of exactly `conductance`, which a negative value makes cancel a GMIN
    /// stage of the same size exactly.
    fn injected_node(engine: &Engine, conductance: Value) -> (CircuitData, StaticMatrix) {
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("n");
        circuit.resistors.add("r1".to_string(), node, 0, 1.0);
        circuit.resistors.conductances[0] = conductance;
        circuit.current_sources.add("i1".to_string(), 0, node, 1e-6);
        linked(engine, circuit)
    }

    fn continuation_failure(error: SimulationError) -> ContinuationFailure {
        match error {
            SimulationError::ContinuationFailed(failure) => *failure,
            other => panic!("expected a convergence-aid failure, got {other}"),
        }
    }

    /// The old walk stopped at the first stage that failed after one had
    /// solved and returned that earlier stage, a circuit with every node
    /// shunted to ground. A deformed stage that fails says nothing about the
    /// circuit's own system, so the walk goes on to the floor and answers
    /// with it.
    #[test]
    fn linear_gmin_stepping_answers_from_the_floor_after_a_stage_fails() {
        let engine = Engine::default();
        let floor = engine.config.convergence_config.gmin_target;
        let stage = engine.gmin_linear_schedule(floor)[3];
        let (mut circuit, mut matrix) = injected_node(&engine, -stage);

        let solution = engine
            .gmin_stepping(&mut circuit, &mut matrix)
            .expect("the floor stage solves");

        let expected = 1e-6 / (floor - stage);
        assert!(
            (solution[0] - expected).abs() <= 1e-12 * expected.abs(),
            "v(n) = {:e}, expected {expected:e}",
            solution[0]
        );
    }

    /// The floor stage is singular: the conductance cancels the GMIN floor
    /// exactly, while every stage above it solves. The old walk answered
    /// with the stage just above the floor, about 1.1e8 V; there is no
    /// operating point to give.
    #[test]
    fn linear_gmin_stepping_refuses_a_singular_floor_stage() {
        let engine = Engine::default();
        let floor = engine.config.convergence_config.gmin_target;
        let (mut circuit, mut matrix) = injected_node(&engine, -floor);

        let failure = continuation_failure(
            engine
                .gmin_stepping(&mut circuit, &mut matrix)
                .expect_err("a singular floor has no operating point"),
        );

        assert_eq!(failure.aid, ContinuationAid::GminStepping);
        assert_eq!(failure.unsolved, ContinuationStage::Step(floor));
        assert!(
            failure.reached.is_some_and(|gmin| gmin > floor),
            "a shunted stage solved: {failure}"
        );
        assert!(failure.cause.is_some(), "{failure}");
    }

    /// A step that reaches the floor lands on it exactly, so the last stage
    /// is the circuit's own system and not a rounding of its GMIN.
    #[test]
    fn nonlinear_gmin_stage_lands_exactly_on_the_floor() {
        let floor = 1e-15;
        assert_eq!(Engine::next_descending_gmin(1e-14, floor, 1.0), floor);
        assert_eq!(
            Engine::next_descending_gmin(floor * (1.0 + 4.0 * Value::EPSILON), floor, 1e-3),
            floor
        );
        assert_eq!(Engine::next_descending_gmin(1e-30, 0.0, 1.0), 0.0);
    }

    /// Where the nodal floor is zero (an RSHUNT deck), the walk's last stage
    /// solves the direct solve's circuit. Both junctions carry the deck's
    /// 1e-12 S, not the 1e-9 S nodal target, so the reverse diode fed 1 nA
    /// sits at -499.995 V across the junction GMIN and the 1e-12 S shunt.
    #[test]
    fn nonlinear_gmin_stepping_ends_on_the_direct_solves_circuit() {
        let mut config = SimulationConfig::default();
        config.convergence_config.gmin_initial = 1e-3;
        config.convergence_config.gmin_target = 1e-9;
        config.convergence_config.junction_gmin_target = 1e-12;
        let engine = Engine::new(config);
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("n");
        circuit.diodes.add(crate::device::Diode::spice_defaults(
            "d1".to_string(),
            node,
            0,
        ));
        circuit.current_sources.add("i1".to_string(), node, 0, 1e-9);
        circuit.set_global_shunts(1e-12, 0.0);
        let (mut circuit, mut matrix) = linked(&engine, circuit);
        assert_eq!(engine.dc_nodal_gmin_floor(&circuit), 0.0);
        let zero = vec![0.0; circuit.matrix_size()];

        let direct = engine
            .solve_nonlinear_with_guess_and_abort(&mut circuit, &mut matrix, Some(&zero), &NoAbort)
            .expect("the direct solve converges");
        let stepped = engine
            .gmin_stepping_nonlinear_with_abort(&mut circuit, &mut matrix, &zero, &NoAbort)
            .expect("GMIN stepping reaches the floor");

        assert!(
            (direct[0] + 499.995).abs() <= 1e-6,
            "direct v(n) = {:e}",
            direct[0]
        );
        assert!(
            (stepped[0] - direct[0]).abs() <= 1e-6 * direct[0].abs(),
            "GMIN stepping v(n) = {:e}, direct {:e}",
            stepped[0],
            direct[0]
        );
    }

    /// ngspice's dynamic GMIN stepping walks CKTdiagGmin down to
    /// gtarget = MAX(CKTgmin, CKTgshunt) and then solves once at CKTgshunt
    /// (`dynamic_gmin`, cktop.c). Where the nodal floor is zero, the old walk
    /// went on below the device GMIN, holding a node that only a current
    /// source feeds at ever larger voltages until a stage failed. The walk
    /// stops at the device GMIN, where the node sits at 1 V, and the floor is
    /// a single solve.
    #[test]
    fn nonlinear_gmin_stepping_stops_at_the_device_gmin_and_closes_on_the_floor() {
        let engine = Engine::default();
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("n");
        circuit
            .current_sources
            .add("i1".to_string(), 0, node, 1e-12);
        let (mut circuit, mut matrix) = linked(&engine, circuit);
        circuit.zero_dc_nodal_floor = true;
        assert_eq!(engine.dc_nodal_gmin_floor(&circuit), 0.0);
        let zero = vec![0.0; circuit.matrix_size()];

        let failure = continuation_failure(
            engine
                .gmin_stepping_nonlinear_with_abort(&mut circuit, &mut matrix, &zero, &NoAbort)
                .expect_err("a node only a current source feeds is singular without a floor"),
        );

        let device_gmin = engine.config.convergence_config.junction_gmin_target;
        assert_eq!(failure.reached, Some(device_gmin), "{failure}");
        assert_eq!(failure.unsolved, ContinuationStage::Step(0.0), "{failure}");
    }

    /// One deck for each family that reopens on its MODEINITJCT load.
    const REOPENED_FAMILIES: &[&str] = &[
        "\
* bipolar and SOI
icc 0 vcc 5m
rcc vcc 0 1k
rb1 vcc b1 100k
rc1 vcc c1 1k
q1 c1 b1 0 qgp
.model qgp npn (is=1e-15 bf=100 vaf=50)
rb2 vcc b2 200k
rc2 vcc c2 2k
q2 c2 b2 0 qvbic
.model qvbic npn level=4 is=1e-16 bf=100
rd3 vcc d3 25k
ig3 0 g3 1.2m
rg3 g3 0 1k
m3 d3 g3 0 0 nsoi w=4u l=1u
.model nsoi nmos level=57
.op
.end
",
        "\
* diode
icc 0 vcc 50m
rcc vcc 0 100
rd1 vcc a 10k
d1 a 0 dmod
.model dmod d is=1e-14
.op
.end
",
        "\
* BSIM3
icc 0 vcc 50m
rcc vcc 0 100
ig1 0 g 2m
rg1 g 0 1k
rd1 vcc d 10k
m1 d g 0 0 nb3 w=10u l=1u
.model nb3 nmos level=8
.op
.end
",
        "* BSIM4
icc 0 vcc 50m
rcc vcc 0 100
ig1 0 g 2m
rg1 g 0 1k
rd1 vcc d 10k
m1 d g 0 0 nb4 w=10u l=1u
.model nb4 nmos level=54
.op
.end
",
        "* classic MOS
icc 0 vcc 50m
rcc vcc 0 100
ig1 0 g 2m
rg1 g 0 1k
rd1 vcc d 10k
m1 d g 0 0 nm1 w=10u l=1u
.model nm1 nmos level=1 vto=0.7 kp=1e-4
.op
.end
",
        "\
* JFET
icc 0 vcc 50m
rcc vcc 0 100
rd1 vcc d 10k
j1 d 0 0 jmod
.model jmod njf vto=-2 beta=1e-4
.op
.end
",
        "\
* MESFET
icc 0 vcc 50m
rcc vcc 0 100
rd1 vcc d 1k
z1 d 0 0 mesmod area=1.4
.model mesmod nmf level=1 vt0=-1.3 lambda=0.03 alpha=3 beta=1.4e-3
.op
.end
",
        "\
* HFET
icc 0 vcc 50m
rcc vcc 0 100
ig1 0 g 0.3m
rg1 g 0 1k
rd1 vcc d 1k
z1 d g 0 hfet l=1u w=10u
.model hfet nhfet level=5 rdi=0 rsi=0 m=2.57 lambda=0.17
+ vs=1.5e5 mu=0.385 vt0=0.13 eta=1.32 sigma0=0.04
+ vsigma=0.1 vsigmat=0.3 js1s=0 js1d=0 nmax=6e15
.op
.end
",
        "\
* VDMOS
icc 0 vcc 50m
rcc vcc 0 100
ig1 0 g 2m
rg1 g 0 1k
rd1 vcc d 1k
m1 d g 0 vmod
.model vmod vdmos (vto=1 kp=0.1)
.op
.end
",
    ];

    /// ngspice opens every operating-point aid on the MODEINITJCT load
    /// (cktop.c), so an aid that follows a failed direct Newton walks as it
    /// would on a circuit no Newton has touched. Here three direct-Newton
    /// loads first leave every device far from its operating point, and each
    /// aid must then retrace, from the operating point, the walk it takes on a
    /// freshly built circuit, to the bit and to the iteration.
    #[test]
    fn every_aid_walks_as_on_a_fresh_circuit_whatever_the_direct_newton_left() {
        let mut walked_apart = Vec::new();
        for deck in REOPENED_FAMILIES {
            let netlist = crate::netlist::Netlist::parse(deck).unwrap();
            let title = deck.lines().next().unwrap_or_default();
            let circuit = |engine: &Engine| linked(engine, engine.build_circuit(&netlist).unwrap());
            let engine = || {
                Engine::new(SimulationConfig {
                    spice_dialect: crate::engine::SpiceDialect::Ngspice,
                    ..SimulationConfig::default()
                })
                .resolved_for_netlist(&netlist)
            };
            // The operating point, from whichever aid reaches it from zero.
            let seed = {
                let engine = engine();
                let (mut circuit, mut matrix) = circuit(&engine);
                let zero = vec![0.0; circuit.matrix_size()];
                engine
                    .gmin_stepping_nonlinear_with_abort(&mut circuit, &mut matrix, &zero, &NoAbort)
                    .or_else(|_| {
                        engine.source_stepping_nonlinear_with_guess_and_abort(
                            &mut circuit,
                            &mut matrix,
                            &zero,
                            &NoAbort,
                        )
                    })
                    .unwrap_or_else(|error| panic!("{title}: {error}"))
            };
            let mut solved = 0;
            for aid in ["gmin", "source", "pseudo", "arc"] {
                let walk = |left_far: bool| {
                    let engine = engine();
                    let (mut circuit, mut matrix) = circuit(&engine);
                    let size = circuit.matrix_size();
                    if left_far {
                        let mut rhs = vec![0.0; size];
                        let mut correction_rhs = Vec::new();
                        for swing in [7.0, -4.0, 11.0] {
                            let far: Vec<Value> = (0..size)
                                .map(|i| swing * (1.0 + (i % 3) as Value) - (i % 2) as Value)
                                .collect();
                            matrix.clear_values();
                            rhs.fill(0.0);
                            // A load that refuses to evaluate there still
                            // leaves its devices where it reached them.
                            let _ = engine.try_stamp_operating_point_newton_system(
                                &mut circuit,
                                &mut matrix,
                                (&mut rhs, None),
                                OperatingPointProbe {
                                    solution: &far,
                                    time: 0.0,
                                    analysis: crate::xspice::AnalysisType::DcOp,
                                    junction_gmin: 0.0,
                                },
                                false,
                                &mut correction_rhs,
                            );
                        }
                    }
                    let loads = engine.convergence_quality().total_iterations;
                    let op = match aid {
                        "gmin" => engine.gmin_stepping_nonlinear_with_abort(
                            &mut circuit,
                            &mut matrix,
                            &seed,
                            &NoAbort,
                        ),
                        "source" => engine.source_stepping_nonlinear_with_guess_and_abort(
                            &mut circuit,
                            &mut matrix,
                            &seed,
                            &NoAbort,
                        ),
                        "pseudo" => engine.pseudo_transient_nonlinear_with_guess_and_abort(
                            &mut circuit,
                            &mut matrix,
                            &seed,
                            &NoAbort,
                        ),
                        _ => engine.arc_length_continuation_nonlinear_with_guess_and_abort(
                            &mut circuit,
                            &mut matrix,
                            &seed,
                            &NoAbort,
                        ),
                    };
                    (
                        op.map(|op| op.iter().map(|v| v.to_bits()).collect::<Vec<_>>())
                            .map_err(|error| error.to_string()),
                        engine.convergence_quality().total_iterations - loads,
                    )
                };
                let fresh = walk(false);
                solved += usize::from(fresh.0.is_ok());
                if walk(true) != fresh {
                    walked_apart.push((title, aid));
                }
            }
            assert!(solved > 0, "{title}: no aid solves the fresh circuit");
        }
        assert!(walked_apart.is_empty(), "walked apart: {walked_apart:?}");
    }

    /// ngspice's aids zero every device state and reopen on the MODEINITJCT
    /// load. A failed direct Newton of vbic99_tran left its self-heating
    /// VBIC limited at a 39 kK rise after 1200 iterates, and every aid that
    /// limited against it failed on its first stage.
    #[test]
    fn gmin_and_source_stepping_reopen_a_vbic_a_failed_direct_newton_left_hot() {
        let netlist = crate::netlist::Netlist::parse(include_str!(
            "../../../../../tests/paranoia/vbic/vbic99_tran.sp"
        ))
        .unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: crate::engine::SpiceDialect::Ngspice,
            ..SimulationConfig::default()
        })
        .resolved_for_netlist(&netlist);
        let built = engine.build_circuit(&netlist).unwrap();
        let (mut circuit, mut matrix) = linked(&engine, built);
        let size = circuit.matrix_size();
        let collector = circuit.get_node_by_name("3").unwrap() - 1;
        let thermal = circuit.bjts.devices[0].node_rth - 1;
        let zero = vec![0.0; size];
        let mut hot = zero.clone();
        hot[thermal] = 4.0e4;

        for aid in [
            ContinuationAid::GminStepping,
            ContinuationAid::SourceStepping,
        ] {
            // The direct Newton's MODEINITJCT load, then the device where its
            // failed iterates left it.
            circuit.prime_nonlinear_operating_point(&zero);
            circuit.bjts.devices[0].update_static_linearization(&hot);
            let op = match aid {
                ContinuationAid::GminStepping => engine.gmin_stepping_nonlinear_with_abort(
                    &mut circuit,
                    &mut matrix,
                    &zero,
                    &NoAbort,
                ),
                _ => engine.source_stepping_nonlinear_with_guess_and_abort(
                    &mut circuit,
                    &mut matrix,
                    &zero,
                    &NoAbort,
                ),
            }
            .unwrap_or_else(|error| panic!("{aid:?}: {error}"));
            // ngspice-46: v(3) = 0.2220443, v(t) = 1.440860.
            assert!(
                (op[collector] - 0.22204).abs() < 1e-4,
                "{aid:?} v(3) = {}",
                op[collector]
            );
            assert!(
                (op[thermal] - 1.4409).abs() < 1e-3,
                "{aid:?} v(t) = {}",
                op[thermal]
            );
        }
    }

    /// A current source draws more from a diode node than the diode's
    /// saturation current can supply, and no GMIN conditions the node: the
    /// circuit has no operating point. Every pseudo-transient stage still
    /// solves, because its pseudo-capacitance anchors the node, and the old
    /// walk returned the last of them, near -2 kV, as the operating point.
    #[test]
    fn pseudo_transient_refuses_when_the_unmodified_circuit_does_not_converge() {
        let mut config = SimulationConfig::default();
        config.convergence_config.gmin_target = 0.0;
        config.convergence_config.junction_gmin_target = 0.0;
        let engine = Engine::new(config);
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("n");
        circuit.diodes.add(crate::device::Diode::spice_defaults(
            "d1".to_string(),
            node,
            0,
        ));
        circuit.current_sources.add("i1".to_string(), node, 0, 1e-6);
        let (mut circuit, mut matrix) = linked(&engine, circuit);
        let zero = vec![0.0; circuit.matrix_size()];

        let failure = continuation_failure(
            engine
                .pseudo_transient_nonlinear_with_guess_and_abort(
                    &mut circuit,
                    &mut matrix,
                    &zero,
                    &NoAbort,
                )
                .expect_err("the circuit has no operating point"),
        );

        assert_eq!(failure.aid, ContinuationAid::PseudoTransient);
        assert_eq!(failure.unsolved, ContinuationStage::UnmodifiedCircuit);
        assert!(failure.reached.is_some(), "{failure}");
    }

    /// ngspice's dynamic GMIN stepping solves each of these single gate-FET
    /// decks from zero in its first stage. The old stage damped the
    /// limited JFET, MESFET and HFET steps by their merit and froze, so the
    /// walk stopped before its first stage.
    #[test]
    fn gmin_stepping_solves_single_gate_fets_from_zero() {
        let mut solved = 0;
        for deck in REOPENED_FAMILIES {
            let title = deck.lines().next().unwrap_or_default();
            if !["* JFET", "* MESFET", "* HFET"].contains(&title) {
                continue;
            }
            let netlist = crate::netlist::Netlist::parse(deck).unwrap();
            let engine = Engine::new(SimulationConfig {
                spice_dialect: crate::engine::SpiceDialect::Ngspice,
                ..SimulationConfig::default()
            })
            .resolved_for_netlist(&netlist);
            let fresh = || linked(&engine, engine.build_circuit(&netlist).unwrap());
            let (mut circuit, mut matrix) = fresh();
            let zero = vec![0.0; circuit.matrix_size()];
            let direct = engine
                .solve_nonlinear_with_guess_and_abort(
                    &mut circuit,
                    &mut matrix,
                    Some(&zero),
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("{title}: direct solve: {error}"));
            let (mut circuit, mut matrix) = fresh();
            let stepped = engine
                .gmin_stepping_nonlinear_with_abort(&mut circuit, &mut matrix, &zero, &NoAbort)
                .unwrap_or_else(|error| panic!("{title}: {error}"));
            for (index, (&stepped, &direct)) in stepped.iter().zip(&direct).enumerate() {
                assert!(
                    (stepped - direct).abs() <= 1e-6 * direct.abs() + 1e-12,
                    "{title}: x[{index}] = {stepped:e}, direct {direct:e}"
                );
            }
            solved += 1;
        }
        assert_eq!(solved, 3);
    }

    /// ngspice's OPtran and Xyce's pseudo-transient both solve a resistive
    /// divider in their first step. The old stages also put a
    /// pseudo-capacitor on every branch row, so on any circuit an ideal
    /// voltage source drives no stage converged, from zero or from the
    /// operating point itself.
    #[test]
    fn pseudo_transient_solves_circuits_ideal_voltage_sources_drive() {
        assert_pseudo_transient_reaches_the_direct_operating_point(&[
            "* resistor divider\nv1 in 0 2\nr1 in out 1k\nr2 out 0 1k\n.op\n.end\n",
            "* diode divider\nv1 in 0 5\nr1 in out 1k\nd1 out 0 dmod\n\
             .model dmod d is=1e-14\n.op\n.end\n",
            "* bipolar stage\nvcc vcc 0 5\nvb b 0 0.7\nrc vcc c 1k\nq1 c b 0 qmod\n\
             .model qmod npn is=1e-16 bf=100\n.op\n.end\n",
        ]);
    }

    /// A 5 V supply feeds a 0.1 ohm load through 1 mohm, about 50 A, as the
    /// CircuitSim90 voter's supply feeds its 10 000 nodes through `rin`. The
    /// old stages put a 1e-12 conditioning term on the supply's branch row,
    /// asking for V(1) = 5 V - 50 pV, then projected V(1) back to 5 V; across
    /// the 1 mohm resistor that left a 50 nA KCL error, and no stage passed
    /// its residual test. ngspice's OPtran and Xyce's pseudo-transient solve
    /// the circuit. A node tied only through a capacitor keeps the node-row
    /// conditioning that holds it as the stages lengthen.
    #[test]
    fn pseudo_transient_stages_converge_with_amperes_through_the_supply() {
        assert_pseudo_transient_reaches_the_direct_operating_point(&[
            "* heavy supply\nv1 1 0 5\nrin 1 3 1m\nrload 3 0 0.1\nr2 3 4 1k\n\
             d1 4 0 dmod\n.model dmod d is=1e-14\n.op\n.end\n",
            "* capacitor-only node\nv1 in 0 5\nr1 in a 1k\nd1 a 0 dmod\nc1 a f 1p\n\
             .model dmod d is=1e-14\n.op\n.end\n",
        ]);
    }

    /// Pseudo-transient, from zero and from the direct solve's own answer,
    /// reaches the operating point the direct solve finds from zero.
    /// Four NMOS in series under a PMOS load at 125 C. With every supply at
    /// zero, the MODEINITJCT load reverse-biases each junction by a volt,
    /// and its 1e-9 A saturation current flows into stack nodes only GMIN
    /// holds, so the first iterate is hundreds of volts. ngspice-46's
    /// straight solve at zero supplies fails here too, and `gillespie_src`
    /// (cktop.c:503-547) then steps a diagonal GMIN from 1e10 times GMIN
    /// down to GMIN, still at zero supplies, before it raises them.
    #[test]
    fn source_stepping_opens_on_a_gmin_ladder_when_the_zero_supply_solve_fails() {
        let deck = "* nmos stack at 125 C
.model nenh nmos level=2 vto=0.6 pb=0.7 cgso=1.5e-10 cgdo=1.5e-10 rsh=28 cj=1.75e-4
+ mj=0.65 cjsw=4e-10 mjsw=0.3 tox=3.5e-8 nsub=7e15 xj=2e-7 ld=2.5e-7 uo=700
+ ucrit=7e4 uexp=0.13 vmax=5e4 neff=3 delta=1.5
.model penh pmos level=2 vto=-0.6 pb=0.7 cgso=1.3e-10 cgdo=1.3e-10 rsh=92 cj=2.25e-4
+ mj=0.5 cjsw=3e-10 mjsw=0.3 tox=3.5e-8 nsub=5e15 xj=1e-7 ld=2.5e-7 uo=270
+ ucrit=9e4 uexp=0.35 vmax=3e4 neff=1.5 delta=1
vdd vdd 0 5
vg g 0 5
va a 0 0
mp out a vdd vdd penh w=20u l=1.2u
m0 out g n0 0 nenh w=10u l=1.2u ad=50p as=50p pd=30u ps=30u
m1 n0 g n1 0 nenh w=10u l=1.2u ad=50p as=50p pd=30u ps=30u
m2 n1 g n2 0 nenh w=10u l=1.2u ad=50p as=50p pd=30u ps=30u
m3 n2 g 0 0 nenh w=10u l=1.2u ad=50p as=50p pd=30u ps=30u
.temp 125
.op
.end
";
        let netlist = crate::netlist::Netlist::parse(deck).unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: crate::engine::SpiceDialect::Ngspice,
            ..SimulationConfig::default()
        })
        .resolved_for_netlist(&netlist);
        let fresh = || linked(&engine, engine.build_circuit(&netlist).unwrap());
        let (mut circuit, mut matrix) = fresh();
        let zero = vec![0.0; circuit.matrix_size()];
        let direct = engine
            .solve_nonlinear_with_guess_and_abort(&mut circuit, &mut matrix, Some(&zero), &NoAbort)
            .unwrap_or_else(|error| panic!("direct solve: {error}"));
        let (mut circuit, mut matrix) = fresh();
        let stepped = engine
            .source_stepping_nonlinear_with_guess_and_abort(
                &mut circuit,
                &mut matrix,
                &zero,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("source stepping: {error}"));
        // Two Newton solves of one circuit, each converged to RELTOL 1e-3
        // and VNTOL 1e-6 from its own side.
        for (index, (&stepped, &direct)) in stepped.iter().zip(&direct).enumerate() {
            assert!(
                (stepped - direct).abs() <= 1e-3 * direct.abs() + 1e-6,
                "x[{index}] = {stepped:e}, direct {direct:e}"
            );
        }
    }

    fn assert_pseudo_transient_reaches_the_direct_operating_point(decks: &[&str]) {
        for deck in decks {
            let netlist = crate::netlist::Netlist::parse(deck).unwrap();
            let title = deck.lines().next().unwrap_or_default();
            let engine = Engine::new(SimulationConfig {
                spice_dialect: crate::engine::SpiceDialect::Ngspice,
                ..SimulationConfig::default()
            })
            .resolved_for_netlist(&netlist);
            let fresh = || linked(&engine, engine.build_circuit(&netlist).unwrap());
            let (mut circuit, mut matrix) = fresh();
            let zero = vec![0.0; circuit.matrix_size()];
            let direct = engine
                .solve_nonlinear_with_guess_and_abort(
                    &mut circuit,
                    &mut matrix,
                    Some(&zero),
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("{title}: direct solve: {error}"));
            for (start, seed) in [("zero", &zero), ("its operating point", &direct)] {
                let (mut circuit, mut matrix) = fresh();
                let stepped = engine
                    .pseudo_transient_nonlinear_with_guess_and_abort(
                        &mut circuit,
                        &mut matrix,
                        seed,
                        &NoAbort,
                    )
                    .unwrap_or_else(|error| panic!("{title} from {start}: {error}"));
                for (index, (&stepped, &direct)) in stepped.iter().zip(&direct).enumerate() {
                    assert!(
                        (stepped - direct).abs() <= 1e-6 * direct.abs() + 1e-12,
                        "{title} from {start}: x[{index}] = {stepped:e}, direct {direct:e}"
                    );
                }
            }
        }
    }
}
