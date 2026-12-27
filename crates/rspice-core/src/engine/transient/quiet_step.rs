//! Steps at which nothing happens but the passage of time.
//!
//! The step loop asks at every step which of its many special cases the step
//! meets: a breakpoint, a restart, a model's event, a prescribed grid, a
//! recovery. A small circuit spends more time on those questions than on its
//! equations, and for most of its steps every answer is no. [`QuietSteps`]
//! takes such steps one after another with the functions the loop itself
//! uses, and takes a step again whose truncation error was too large. A step
//! that turns out not to be quiet, because a breakpoint shapes it or it does
//! not converge, is left to the loop, which finds everything as that step's
//! start left it.

use super::load_rows::Balance;
use super::truncation::KeptTruncation;
use super::*;
use crate::circuit::{CircuitData, SourceTimeSide};
use crate::device::mosfet::{JfetStand, VdmosStand};
use crate::device::semiconductor::{DiodeNonlinearState, JunctionStand};
use crate::device::{NonlinearConvergenceCriteria, SwitchNonlinearState};
use rspice_matrix::{SolverMark, StaticMatrixSolverCheckpoint};

/// What a run settled before its first step.
#[derive(Clone, Copy)]
pub(super) struct QuietRun {
    /// The integration method of every step, at its second order.
    pub(super) method: IntegrationMethod,
    pub(super) trapezoidal: CompanionCoefficients,
    pub(super) tolerances: NgspiceTruncationTolerances,
    /// The interpolation tolerances of a stored trapezoidal waveform.
    pub(super) interpolation: Option<(Value, Value)>,
    pub(super) hinted_max_step: Value,
    pub(super) policy_min_dt: Value,
    pub(super) practical_min_dt: Value,
    /// How far a source may move in one step while its cap is on.
    pub(super) source_ramp_tracking_delta: Value,
    pub(super) nonlinear_source_ramp_cap_enabled: bool,
    /// At and below this width the loop watches for a step pinned there.
    pub(super) watched_dt: Value,
    pub(super) linear: bool,
    /// Whether the first solve of a step is taken for its solution.
    pub(super) solved_at_once: bool,
    /// The interpolation tolerance of a winding's current in amperes.
    pub(super) current_abstol: Value,
    pub(super) enforce_device_convergence: bool,
}

/// The loop's own state, which quiet steps advance.
pub(super) struct QuietState<'a, 'h> {
    pub(super) device_steps: &'a mut DeviceStepLimits,
    pub(super) phase_groups: Option<&'a phase_step::Groups>,
    pub(super) circuit: &'a mut CircuitData,
    pub(super) matrix: &'a mut crate::solver::StaticMatrix,
    pub(super) load: &'a mut NetworkLoad,
    pub(super) histories: TransientDeviceHistories<'h>,
    pub(super) breakpoints: &'a mut BreakpointManager,
    pub(super) timestep: &'a mut TimestepController,
    pub(super) lte_estimator: &'a mut LteEstimator,
    pub(super) time: &'a mut Value,
    pub(super) solution: &'a mut Vec<Value>,
    pub(super) candidate: &'a mut Vec<Value>,
    pub(super) solved: &'a mut Vec<Value>,
    pub(super) correction_rhs: &'a mut Vec<Value>,
    pub(super) capacitor_states: &'a mut Vec<CapacitorAcceptedState>,
    pub(super) conduction_changes: Option<&'a mut conduction_change::ConductionChanges>,
    pub(super) step_attempts: &'a mut usize,
    /// How often the step from the last accepted point was rejected.
    pub(super) retries: &'a mut usize,
    pub(super) overshot: &'a mut Overshot,
    pub(super) accepted_intervals: &'a mut usize,
}

/// The solution of the last step whose truncation error had it tried again
/// narrower: the narrower step ends between the last accepted point and it.
#[derive(Default)]
pub(super) struct Overshot {
    from: Value,
    dt: Value,
    solution: Vec<Value>,
}

impl Overshot {
    /// Keep `solution`, found a step of `dt` after the accepted point at
    /// `from`.
    pub(super) fn keep(&mut self, from: Value, dt: Value, solution: &[Value]) {
        (self.from, self.dt) = (from, dt);
        self.solution.clear();
        self.solution.extend_from_slice(solution);
    }

    /// Have `guess` be where a step of `dt` from the accepted point at `from`
    /// is to be looked for, if this is of a wider step from there.
    pub(super) fn guess(
        &self,
        (from, dt): (Value, Value),
        accepted: &LteEstimator,
        guess: &mut Vec<Value>,
    ) -> bool {
        self.from == from
            && self.dt > dt
            && accepted.interpolate_solution_into(dt, (&self.solution, self.dt), guess)
    }
}

/// An accepted point, for its row of the result.
pub(super) struct QuietPoint<'a, 'h> {
    pub(super) circuit: &'a mut CircuitData,
    pub(super) histories: &'a TransientDeviceHistories<'h>,
    pub(super) solution: &'a [Value],
    pub(super) time: Value,
    pub(super) dt: Value,
}

/// A step found quiet and not yet accepted. It is written where it is read:
/// a copy of what was just written field by field waits for each write.
struct Candidate {
    dt: Value,
    time: Value,
    coeff: CompanionCoefficients,
    /// The widest step the truncation error and the diodes' movement allow.
    limit: Value,
    /// The step before it, where the turn of the stored charges and fluxes
    /// from one to the other limits the next: see [`phase_step`].
    turns_from: Option<Value>,
}

/// How the attempt at a step ended.
enum Attempt {
    /// Solved.
    Quiet,
    /// Solved, with a truncation error that allows only a step so wide.
    TooWide(Value),
    /// Not solved in the iterations a first try has. The loop has it cut.
    Unsolved,
    /// It is the loop's to take.
    NotQuiet,
}

/// What came of the steps tried.
pub(super) struct QuietOutcome {
    /// How many were taken.
    pub(super) taken: usize,
    /// Whether the next has had its first try, and no solution came of it.
    pub(super) next_is_unsolved: bool,
}

/// The iterations of the steps solved, which join the run's when the steps
/// end, however they do.
struct Iterations<'a> {
    engine: &'a Engine,
    count: usize,
}

impl Drop for Iterations<'_> {
    fn drop(&mut self) {
        self.engine.record_convergence(|quality| {
            quality.total_iterations = quality.total_iterations.saturating_add(self.count);
        });
    }
}

/// The families of devices a circuit has. A step passes over the others.
struct Families {
    diodes: bool,
    bipolars: bool,
    vdmoses: bool,
    jfets: bool,
    switches: bool,
}

pub(super) struct QuietSteps {
    run: QuietRun,
    activity: std::rc::Rc<ActivityTerminals>,
    criteria: NonlinearConvergenceCriteria,
    /// The widest step no source shortens, whatever the time.
    unbiased_dt: Value,
    /// The iterations the first try at a step has, where it may be cut, and
    /// those of any other.
    budgets: (Option<usize>, usize),
    families: Families,
    /// Whether the truncation errors of the circuit's charges and fluxes
    /// answer for those of its voltages, where each family's could be formed.
    charges_answer: bool,
    /// Every diode, transistor and switch as the last accepted point left it.
    settled: Vec<DiodeNonlinearState>,
    bipolars: Vec<JunctionStand>,
    vdmoses: Vec<VdmosStand>,
    jfets: Vec<JfetStand>,
    switches: Vec<SwitchNonlinearState>,
    /// Where the solver stood before the first solve of the step being tried,
    /// once there is one.
    solver: Option<SolverMark>,
    /// The solver with the pivots it now has, and where it stood then.
    pivots: Option<(SolverMark, StaticMatrixSolverCheckpoint)>,
    truncation: KeptTruncation,
}

impl QuietSteps {
    pub(super) fn new(
        engine: &Engine,
        run: QuietRun,
        activity: std::rc::Rc<ActivityTerminals>,
        circuit: &CircuitData,
    ) -> Self {
        let formed = Some(Value::INFINITY);
        Self {
            run,
            activity,
            criteria: engine.transient_device_convergence_criteria(),
            unbiased_dt: Engine::step_sources_leave_alone(circuit, run.source_ramp_tracking_delta),
            budgets: (
                engine.first_try_budget(),
                engine.transient_newton_iteration_budget(false),
            ),
            families: Families {
                diodes: !circuit.diodes.is_empty(),
                bipolars: !circuit.bjts.is_empty(),
                vdmoses: !circuit.vdmoses.is_empty(),
                jfets: !circuit.jfets.is_empty(),
                switches: !(circuit.vswitches.is_empty() && circuit.iswitches.is_empty()),
            },
            charges_answer: Engine::ngspice_device_truncation_covers_transient_lte(
                circuit, formed, formed, formed, formed, formed, None, formed, None,
            ),
            settled: Vec::new(),
            bipolars: Vec::new(),
            vdmoses: Vec::new(),
            jfets: Vec::new(),
            switches: Vec::new(),
            solver: None,
            pivots: None,
            truncation: KeptTruncation::default(),
        }
    }

    /// Take steps from an accepted point until one is not quiet, `watch` ends
    /// the run, or `record`, which writes each accepted point's row, says it is
    /// over. A step to a time at which a `checkpoint_due` is
    /// the loop's too.
    pub(super) fn take(
        &mut self,
        engine: &Engine,
        mut state: QuietState<'_, '_>,
        stop_time: Value,
        checkpoint_due: impl Fn(Value) -> bool,
        mut watch: impl FnMut(usize, Value, Value) -> Result<(), SimulationError>,
        mut record: impl FnMut(QuietPoint<'_, '_>) -> Result<bool, SimulationError>,
    ) -> Result<QuietOutcome, SimulationError> {
        let mut outcome = QuietOutcome {
            taken: 0,
            next_is_unsolved: false,
        };
        #[cfg(test)]
        if tests::WITHHELD.get() {
            return Ok(outcome);
        }
        let mut iterations = Iterations { engine, count: 0 };
        let mut step = Candidate {
            dt: 0.0,
            time: *state.time,
            coeff: self.run.trapezoidal,
            limit: 0.0,
            turns_from: None,
        };
        // Further retries have their Newton updates held back.
        while *state.retries < CONSERVATIVE_LIMITING_RETRY_THRESHOLD {
            watch(*state.step_attempts, *state.time, state.timestep.dt())?;
            let mut solves = 0;
            match self.attempt(
                engine,
                &mut state,
                stop_time,
                &checkpoint_due,
                &mut step,
                &mut solves,
            )? {
                Attempt::Quiet => iterations.count += solves,
                Attempt::TooWide(limit) => {
                    iterations.count += solves;
                    self.reject(engine, &mut state, limit);
                    continue;
                }
                Attempt::Unsolved => {
                    iterations.count += solves;
                    outcome.next_is_unsolved = true;
                    self.give_up(&mut state)?;
                    break;
                }
                Attempt::NotQuiet => {
                    self.give_up(&mut state)?;
                    break;
                }
            }
            self.accept(engine, &mut state, &step)?;
            outcome.taken += 1;
            let goes_on = record(QuietPoint {
                circuit: state.circuit,
                histories: &state.histories,
                solution: state.solution,
                time: step.time,
                dt: step.dt,
            })?;
            self.propose_next(&mut state, &step);
            if !goes_on {
                break;
            }
        }
        #[cfg(test)]
        tests::TAKEN.set(tests::TAKEN.get() + outcome.taken);
        Ok(outcome)
    }

    /// Leave the devices and the solver as they were before the step that is
    /// the loop's to take. Everything else a step's solves write, the loop's
    /// own start of the step writes anew.
    fn give_up(&mut self, state: &mut QuietState<'_, '_>) -> Result<(), SimulationError> {
        let Some(mark) = self.solver.take() else {
            return Ok(());
        };
        self.return_devices(state.circuit);
        state.matrix.close_newton_solve();
        if let Some((_, pivots)) = &self.pivots
            && state.matrix.solver_mark() != mark
        {
            state.matrix.return_solver_to(mark, pivots)?;
        }
        Ok(())
    }

    /// Leave the devices as they were before the step being tried.
    fn return_devices(&mut self, circuit: &mut CircuitData) {
        let settled = std::mem::take(&mut self.settled);
        circuit.diodes.restore_nonlinear_state(settled);
        for (bjt, stand) in circuit.bjts.devices.iter_mut().zip(&self.bipolars) {
            bjt.return_to(stand);
        }
        for (vdmos, stand) in circuit.vdmoses.devices.iter_mut().zip(&self.vdmoses) {
            vdmos.return_to(stand);
        }
        for (jfet, stand) in circuit.jfets.iter_mut().zip(&self.jfets) {
            jfet.return_to(stand);
        }
        circuit.restore_switch_states(&self.switches);
        circuit.behavioral_sources.forget_exact_constraints();
    }

    /// Have the step just solved tried again no wider than `limit`. The solver
    /// goes on with the factors it has.
    fn reject(&mut self, engine: &Engine, state: &mut QuietState<'_, '_>, limit: Value) {
        log::debug!(
            "Candidate truncation reject at t={:.6e}, dt={:.3e}, limit={limit:.3e}",
            state.time,
            state.timestep.dt(),
        );
        *state.step_attempts = state.step_attempts.saturating_add(1);
        *state.retries += 1;
        engine.record_convergence(|quality| quality.record_lte_rejection());
        self.return_devices(state.circuit);
        if !self.run.linear {
            (state.overshot).keep(*state.time, state.timestep.dt(), state.candidate);
        }
        state.timestep.force_step(limit);
    }

    /// Solve the next step into `step`, in so many `iterations`.
    fn attempt(
        &mut self,
        engine: &Engine,
        state: &mut QuietState<'_, '_>,
        stop_time: Value,
        checkpoint_due: &impl Fn(Value) -> bool,
        step: &mut Candidate,
        iterations: &mut usize,
    ) -> Result<Attempt, SimulationError> {
        let QuietRun {
            method,
            tolerances,
            linear,
            solved_at_once,
            ..
        } = self.run;
        self.solver = None;
        let circuit = &mut *state.circuit;
        let (from, dt) = (*state.time, state.timestep.dt());
        let time = canonical_transient_step_time(from, dt, stop_time);
        if time >= stop_time
            || dt >= stop_time - from
            || dt <= self.run.watched_dt
            || checkpoint_due(time)
            || !state.breakpoints.leaves_step_alone(from, dt)
        {
            return Ok(Attempt::NotQuiet);
        }
        let biased = || {
            Engine::source_biased_step(
                circuit,
                (from, time),
                dt,
                stop_time - from,
                false,
                self.run.source_ramp_tracking_delta,
                StepBiasFloors {
                    practical_min_dt: self.run.practical_min_dt,
                    preferred_min_dt: state.timestep.preferred_min_dt(),
                    recovery_cap_enabled: false,
                    nonlinear_source_ramp_cap_enabled: self.run.nonlinear_source_ramp_cap_enabled,
                },
            )
        };
        if dt > self.unbiased_dt && biased() != dt {
            return Ok(Attempt::NotQuiet);
        }
        let (previous_dt, before_dt) = (
            state.histories.mosfet.accepted_dt_prev,
            state.histories.mosfet.accepted_dt_prev_prev,
        );
        let coeff = if method == IntegrationMethod::Trapezoidal {
            self.run.trapezoidal
        } else {
            CompanionCoefficients::for_method_with_previous_step(method, dt, previous_dt)
        };

        let load = &mut *state.load;
        load.begin_attempt(circuit, time, dt, &coeff, SourceTimeSide::Published);
        let candidate = &mut *state.candidate;
        if !(state.overshot).guess((from, dt), state.lte_estimator, candidate)
            && !state.lte_estimator.start_into(dt, candidate)
            && !(state.lte_estimator).predict_solution_into(dt, method, 2, candidate)
        {
            return Ok(Attempt::NotQuiet);
        }
        circuit.enforce_ideal_voltage_constraint_values(candidate, load.source_voltages(), time)?;
        if candidate.iter().any(|value| !value.is_finite()) {
            return Ok(Attempt::NotQuiet);
        }

        let mark = state.matrix.solver_mark();
        if !(self.pivots.as_ref()).is_some_and(|(at, _)| at.same_pivots(mark)) {
            let Ok(pivots) = state.matrix.capture_solver_checkpoint() else {
                return Ok(Attempt::NotQuiet);
            };
            self.pivots = Some((mark, pivots));
        }
        self.solver = Some(mark);
        let families = &self.families;
        if families.diodes {
            circuit
                .diodes
                .nonlinear_state_snapshot_into(&mut self.settled);
        }
        if families.bipolars {
            self.bipolars.clear();
            (self.bipolars).extend(circuit.bjts.devices.iter().map(crate::device::Bjt::stand));
        }
        if families.vdmoses {
            self.vdmoses.clear();
            let vdmoses = circuit.vdmoses.devices.iter();
            (self.vdmoses).extend(vdmoses.map(crate::device::Vdmos::stand));
        }
        if families.jfets {
            self.jfets.clear();
            (self.jfets).extend(circuit.jfets.iter().map(crate::device::Jfet::stand));
        }
        if families.switches {
            circuit.switch_states_into(&mut self.switches);
        }

        let criteria = self.criteria;
        let history = DeviceHistories {
            bjt: &*state.histories.bjt,
            diode: &*state.histories.diode,
            mosfet: &*state.histories.mosfet,
            vdmos: &*state.histories.vdmos,
            jfet: &*state.histories.jfet,
        };
        let (first_try, full) = self.budgets;
        let first_try = first_try.filter(|_| Engine::is_first_try(*state.retries, state.timestep));
        let budget = first_try.unwrap_or(full);
        loop {
            if *iterations == budget {
                return Ok(if first_try.is_some() {
                    Attempt::Unsolved
                } else {
                    Attempt::NotQuiet
                });
            }
            *iterations += 1;
            let assembled = load.assemble(
                circuit,
                history,
                candidate,
                state.matrix,
                state.correction_rhs,
            );
            if assembled.is_err() {
                return Ok(Attempt::NotQuiet);
            }
            let solved = &mut *state.solved;
            if load
                .solve(engine, circuit, state.matrix, state.correction_rhs, solved)
                .is_err()
            {
                return Ok(Attempt::NotQuiet);
            }
            let restamp_linear = if solved_at_once {
                engine.add_linear_iterate(solved, candidate, circuit.num_nodes())
            } else {
                Engine::add_iterate(solved, candidate);
                false
            };
            if !load.solution_is_finite(circuit, solved) {
                return Ok(Attempt::NotQuiet);
            }
            // Neither a linear step's one solve nor the balance below shows
            // what a solve lost to the rounding of its pivots. The loop knows
            // how to go on from there.
            let kept_factors = load.solved_over_kept_factors();
            if !kept_factors && !engine.newton_solve_settled(circuit, state.matrix, solved) {
                return Ok(Attempt::NotQuiet);
            }
            if restamp_linear {
                std::mem::swap(candidate, solved);
                continue;
            }
            let balances = linear
                && !solved_at_once
                && !kept_factors
                && load.surely_balances(engine, circuit, state.solution, solved);
            if solved_at_once || balances {
                std::mem::swap(candidate, solved);
                if cfg!(debug_assertions) && balances {
                    load.evaluate(circuit, history, Some(criteria), candidate)?;
                    debug_assert!(load.balance(engine, circuit) == Balance::Within);
                }
                break;
            }
            // The system a linear circuit solved is the one its answer is held
            // to. An iterate solved over factors of another is judged by its
            // distance alone.
            let nodes = circuit.num_nodes();
            let settled = !kept_factors
                && (linear
                    || Engine::check_voltage_convergence_with_tolerances(
                        &candidate[..nodes],
                        &solved[..nodes],
                        engine.voltage_abstol(),
                        engine.voltage_reltol(),
                    ));
            std::mem::swap(candidate, solved);
            let judged = self.run.enforce_device_convergence;
            let evaluated = load.evaluate(circuit, history, judged.then_some(criteria), candidate);
            if evaluated.is_err() {
                return Ok(Attempt::NotQuiet);
            }
            let settled = settled && (!judged || load.devices_converged());
            if !load.behavioral_converged()
                || !(settled || (judged && load.is_solved(engine, circuit, state.matrix)))
            {
                continue;
            }
            match load.balance(engine, circuit) {
                Balance::Within => break,
                Balance::Open => return Ok(Attempt::NotQuiet),
                Balance::Outside => {}
            }
        }

        // Where a device changes conduction, the loop has the step end there.
        let holds = state.conduction_changes.as_mut().is_none_or(|changes| {
            changes.junctions_hold(circuit, (from, state.solution), candidate)
        });
        if !holds
            || (families.switches
                && !switch_crossing::switches_hold(circuit, state.solution, candidate))
        {
            return Ok(Attempt::NotQuiet);
        }

        let truncation = TruncationStep {
            method,
            trap_order: 2,
            dt,
            coeff,
        };
        let crosses_edge = state.breakpoints.crosses_edge_from(from);
        let interpolation = self.run.interpolation.filter(|_| !crosses_edge);
        if !self.charges_answer {
            return Ok(Attempt::NotQuiet);
        }
        let mut limit: Option<Value> = None;
        // Without the limit of a family the circuit has, the loop weighs the
        // step by its estimate of the voltages.
        let mut hold_to = |found: Option<Value>| {
            let found = found.filter(|limit| limit.is_finite() && *limit > 0.0);
            limit = Engine::min_truncation_limit(limit, found);
            found.is_some()
        };
        let widths = (previous_dt, before_dt);
        let has_capacitors = !circuit.capacitors.is_empty();
        if has_capacitors {
            let Some(context) = self.truncation.of(truncation, widths, tolerances) else {
                return Ok(Attempt::NotQuiet);
            };
            let limit = Engine::capacitor_charge_truncation_limit(
                circuit,
                candidate,
                interpolation,
                &coeff,
                Some(context),
                Some(state.capacitor_states),
            );
            if !hold_to(context.resolved_capacitor_limit(
                limit,
                circuit,
                candidate,
                interpolation,
                state.capacitor_states,
                Some(load),
            )) {
                return Ok(Attempt::NotQuiet);
            }
        }
        // The step is accepted from these states: without one for every
        // capacitor it is the general loop's.
        if state.capacitor_states.len() != circuit.capacitors.len() {
            return Ok(Attempt::NotQuiet);
        }
        let has_inductors = !circuit.inductors.is_empty();
        if has_inductors
            && !hold_to(Engine::inductor_flux_truncation_limit(
                circuit,
                candidate,
                interpolation.map(|(relative, _)| (relative, self.run.current_abstol)),
                &coeff,
                (self.truncation).of(truncation, widths, tolerances),
            ))
        {
            return Ok(Attempt::NotQuiet);
        }
        if families.diodes {
            let history = history.diode;
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = (self.truncation).of(truncation, widths, tolerances);
            if !hold_to(
                load.diode_truncation_limit(candidate, dt, history, truncation)
                    .flatten(),
            ) {
                return Ok(Attempt::NotQuiet);
            }
        }
        if families.bipolars {
            let history = history.bjt;
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = (self.truncation).of(truncation, widths, tolerances);
            if !hold_to(
                load.bipolar_truncation_limit(candidate, dt, history, truncation)
                    .flatten(),
            ) {
                return Ok(Attempt::NotQuiet);
            }
        }
        if families.vdmoses {
            let history = history.vdmos;
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = (self.truncation).of(truncation, widths, tolerances);
            if !hold_to(
                load.vdmos_truncation_limit(candidate, dt, history, truncation)
                    .flatten(),
            ) {
                return Ok(Attempt::NotQuiet);
            }
        }
        if families.jfets {
            let history = history.jfet;
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = (self.truncation).of(truncation, widths, tolerances);
            if !hold_to(
                load.jfet_truncation_limit(candidate, dt, history, truncation)
                    .flatten(),
            ) {
                return Ok(Attempt::NotQuiet);
            }
        }
        let activity_limit = if crosses_edge {
            None
        } else {
            self.activity.step_limit(
                state.solution,
                candidate,
                dt,
                engine.config.transient_node_activity_bound,
            )
        };
        let mut limit = Engine::min_truncation_limit(limit, activity_limit);
        if families.switches {
            limit = Engine::min_truncation_limit(
                limit,
                Engine::switch_threshold_truncation_limit(circuit, state.solution, candidate, dt),
            );
        }
        let Some(limit) = limit else {
            return Ok(Attempt::NotQuiet);
        };
        if Engine::should_retry_ngspice_charge_truncation(limit, dt) {
            return Ok(if limit > state.timestep.hard_min_dt() {
                Attempt::TooWide(limit)
            } else {
                Attempt::NotQuiet
            });
        }
        (step.dt, step.time, step.coeff, step.limit) = (dt, time, coeff, limit);
        let turns = state.phase_groups.is_some()
            && method == IntegrationMethod::Trapezoidal
            && !crosses_edge
            && has_capacitors
            && has_inductors;
        step.turns_from = turns.then_some(previous_dt);
        Ok(Attempt::Quiet)
    }

    /// Make the solved step the run's last accepted point.
    fn accept(
        &mut self,
        engine: &Engine,
        state: &mut QuietState<'_, '_>,
        step: &Candidate,
    ) -> Result<(), SimulationError> {
        state.matrix.close_newton_solve();
        let circuit = &mut *state.circuit;
        *state.step_attempts = state.step_attempts.saturating_add(1);
        *state.retries = 0;
        let projected = circuit.enforce_prescribed_voltage_constraint_values(
            state.candidate,
            state.load.source_voltages(),
            step.time,
        )?;
        if projected && circuit.has_nonlinear_devices() {
            engine.update_transient_nonlinear_devices(
                circuit,
                state.matrix.team(),
                state.candidate,
            )?;
        }
        // The load may have them at the iterate before its sources' voltages
        // were set.
        let bipolars = if !self.families.bipolars
            || (state.load).holds_bipolars_at(state.candidate, step.dt)
        {
            None
        } else {
            Some(Engine::prepare_bjt_history(
                circuit,
                state.histories.bjt,
                state.candidate,
                &step.coeff,
                step.dt,
                step.time,
                None,
            )?)
        };
        *state.time = step.time;
        raise_floor_to_accepted_clock(
            self.run.policy_min_dt,
            step.time,
            state.timestep,
            circuit,
            state.breakpoints,
        );
        Engine::commit_network_history(
            circuit,
            (state.candidate, step.dt, &step.coeff),
            &mut state.histories,
            state.capacitor_states,
            state.load,
            bipolars,
        );
        state.lte_estimator.record(state.candidate, step.dt);
        state.solution.clone_from(state.candidate);
        *state.accepted_intervals = state.accepted_intervals.checked_add(1).ok_or_else(|| {
            SimulationError::Circuit("transient accepted-interval count overflowed".to_string())
        })?;
        Ok(())
    }

    /// Propose the width of the step after an accepted one.
    fn propose_next(&self, state: &mut QuietState<'_, '_>, step: &Candidate) {
        let QuietRun { method, linear, .. } = self.run;
        let timestep = &mut *state.timestep;
        let max_step = state
            .device_steps
            .limit(state.circuit, step.time, self.run.hinted_max_step);
        timestep.set_max_dt(max_step);
        Engine::recover_timestep_after_accepted_step(
            timestep,
            state.lte_estimator,
            state.solution,
            TruncationStep {
                method,
                trap_order: 2,
                dt: step.dt,
                coeff: step.coeff,
            },
            max_step,
            SourceActivityRecovery {
                is_strictly_linear_transient: linear,
                expected_source_delta: 0.0,
                source_activity_growth_cap_enabled: false,
                // The truncation limits answer for the step's error.
                accepted_scale: Some(state.lte_estimator.recommend_scale(0.0)),
            },
        );
        Engine::hold_next_step_to(timestep, step.limit);
        if let Some(previous_dt) = step.turns_from
            && let Some(groups) = state.phase_groups
            && let Some(width) = groups.limit(state.circuit, previous_dt, step.dt)
        {
            Engine::hold_next_step_to(timestep, width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NumericalPolicy;
    use crate::{Netlist, SimulationConfig};

    use super::super::network_load::FACTORS_WITHHELD;

    thread_local! {
        pub(super) static WITHHELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(super) static TAKEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    const FOLLOWER: &str = "\
Driven RC
V1 in 0 SIN(0 1 1meg)
R1 in out 1k
C1 out 0 0.1n
.end
";
    const LADDER: &str = "\
Pulsed ladder
V1 in 0 PULSE(0 1 0.1u 20n 20n 0.4u 1u)
R1 in a 1k
C1 a 0 30p
R2 a b 2k
C2 b 0 20p
.end
";
    /// Where one transistor turns the other off, a step solves nothing until
    /// it is cut.
    const ASTABLE: &str = "\
Astable oscillator
VCC vcc 0 PULSE(0 5 0 20n 20n 1 2)
RC1 vcc c1 1k
RC2 vcc c2 1.1k
RB1 vcc b1 10k
RB2 vcc b2 10k
C1 c1 b2 40p
C2 c2 b1 40p
Q1 c1 b1 0 small
Q2 c2 b2 0 small
.model small NPN IS=1e-14 BF=200 VAF=100 CJE=2p CJC=1p TF=100p
.end
";
    const BRIDGE: &str = "\
Diode bridge
V1 p n SIN(0 20 1meg)
D1 p out rect
D2 low p rect
D3 n out rect
D4 low n rect
C1 out low 5n
R1 out low 1k
R2 n 0 1meg
R3 low 0 1meg
.model rect D IS=76.9p RS=42m BV=1k IBV=5u CJO=26.5p M=0.333 N=1.45
.end
";
    const MULTIPLIER: &str = "\
Voltage multiplier
V1 a 0 SIN(0 20 1meg)
R1 a in 0.1
C1 in c 10n
D1 0 c rect
C2 0 d 10n
D2 c d rect
C3 c e 10n
D3 d e rect
.model rect D IS=76.9p RS=42m BV=1k IBV=5u CJO=26.5p M=0.333 N=1.45 TT=1n
.end
";
    /// The capacitor's 1e8 S hide the resistors, so the pivots of every solve
    /// lose digits and its answer is refined.
    const FLOATING: &str = "\
Floating capacitor between megohms
V1 in 0 SIN(0 0.5 1meg)
R1 in a 1meg
C1 a b 0.1
R2 b 0 3meg
D1 in 0 small
.model small D IS=1e-15 CJO=1p
.end
";
    const FILTER: &str = "\
Pulsed filter
V1 in 0 PULSE(0 1 0.1u 20n 20n 0.4u 1u)
R1 in a 50
L1 a b 1u
C1 b 0 100p
L2 b c 2u
C2 c 0 100p
R2 c 0 50
.end
";
    /// Its turn from step to step is what limits them.
    const TANK: &str = "\
Ringing tank
I1 0 a SIN(0 1m 5meg)
R1 a 0 100k
L1 a 0 1u
C1 a 0 1n
.end
";
    const BOOSTER: &str = "\
Winding and rectifier
V1 in 0 SIN(0 20 2meg)
R1 in a 5
L1 a b 1u
D1 b out rect
C1 out 0 1n
R2 out 0 1k
.model rect D IS=76.9p RS=42m BV=1k IBV=5u CJO=26.5p M=0.333 N=1.45 TT=1n
.end
";

    const RECTIFIER: &str = "\
Chargeless bridge
V1 p n SIN(0 20 1meg)
D1 p out rect
D2 low p rect
D3 n out rect
D4 low n rect
C1 out low 5n
R1 out low 1k
R2 n 0 1meg
R3 low 0 1meg
.model rect D IS=1e-14 RS=10m
.end
";
    const BUCK: &str = "\
Buck converter
VIN in 0 12
VG g 0 PULSE(0 5 0 10n 10n 0.2u 0.5u)
S1 in sw g 0 SW1
D1 0 sw rect
L1 sw out 2.2u
VS out load 0
C1 load 0 1u
R1 load 0 10
W1 load dump VS SW2
R2 dump 0 100
.model SW1 SW(RON=0.05 ROFF=1meg VT=2.5 VH=0.5)
.model SW2 CSW(RON=1 ROFF=1meg IT=0.4 IH=0.05)
.model rect D IS=1e-9 RS=0.02
.end
";
    const MIXER: &str = "\
Mixer and rectifier
V1 a 0 SIN(0 1 1meg)
V2 b 0 SIN(0 1 3meg)
B1 c 0 V=V(a)*V(b)+0.1*V(a)**2
R1 c d 1k
C1 d 0 0.1n
B2 0 e I=1m*tanh(V(d))
R2 e 0 1k
C2 e 0 10p
B3 f 0 V=3*V(e)*(1+time*1e5)
D1 f g rect
C3 g 0 1n
R3 g 0 1k
.model rect D IS=76.9p RS=42m BV=1k IBV=5u CJO=26.5p M=0.333 N=1.45 TT=1n
.end
";
    const TIMED: &str = "\
Voltage and current of the time alone
B1 in 0 V=1e6*time
B2 0 out I=1e3*time
R1 in out 1k
C1 out 0 0.1n
.end
";

    const AMPLIFIER: &str = "\
Bipolar amplifier
VCC cc 0 12
VIN in 0 SIN(0 10m 1meg)
CIN in b1 10n
RB1 cc b1 47k
RB2 b1 0 10k
Q1 c1 b1 e1 0 npn
RC1 cc c1 4.7k
RE1 e1 0 1k
CE1 e1 0 100n
Q2 0 c1 e2 pnp 2
RE2 cc e2 2.2k
COUT e2 out 10n
RL out 0 10k
D1 out 0 rect
.model npn NPN IS=1e-15 BF=150 VAF=80 IKF=50m ISE=1e-13 NE=1.6 CJE=5p CJC=3p XCJC=.7 CJS=2p TF=300p XTF=2 VTF=5 ITF=50m TR=20n RB=50 RC=5 RE=.5
.model pnp PNP IS=2e-15 BF=80 VAF=50 CJE=8p CJC=6p TF=600p TR=40n
.model rect D IS=76.9p RS=42m BV=1k IBV=5u CJO=26.5p M=0.333 N=1.45
.end
";

    const CHOPPER: &str = "\
Synchronous converter
VIN in 0 12
VH gh sw PULSE(0 9 20n 10n 10n 180n 500n)
VL gl 0 PULSE(9 0 0 10n 10n 220n 500n)
RH gh h 5
RL gl l 5
M1 in h sw power
M2 sw l 0 power
L1 sw out 2.2u
C1 out 0 100n
R1 out 0 5
.model power VDMOS(VTO=3 KP=20 LAMBDA=.01 RD=10m RS=4m RG=2 RB=8m CGS=.4n CGDMAX=.5n CGDMIN=20p A=.8 IS=1p N=1.1 CJO=.5n M=.4 VJ=.7 TT=8n BV=30)
.end
";
    const FOLLOWERS: &str = "\
Complementary followers
VP p 0 15
VN n 0 -15
VIN in 0 SIN(0 5 1meg)
RG1 in g1 100
VB g1 g2 7
M1 p g1 out up
M2 n g2 out down
R1 out 0 8
C1 out 0 1n
.model up VDMOS(VTO=3 KP=5 RD=.1 RS=.05 RG=10 CGS=.3n CGDMAX=.3n CGDMIN=20p IS=1p CJO=.3n TT=50n)
.model down VDMOS(PCHAN VTO=-3 KP=3 RD=.2 RS=.1 RG=10 CGS=.4n CGDMAX=.4n CGDMIN=30p IS=1p CJO=.4n TT=50n)
.end
";

    const JUNCTIONS: &str = "\
Junction transistor amplifier and chopper
VDD p 0 15
VNN n 0 -10
VIN in 0 SIN(0 .5 2meg)
VG c 0 PULSE(-8 0 20n 10n 10n 180n 500n)
RG in g 10k
J1 d g s low
RD p d 2k
RS s 0 500
CS s 0 1n
CC d o 100p
RL o 0 10k
J2 o c q low
RQ q 0 1k
J3 0 o f high 2
RF p f 3k
.model low NJF(VTO=-2 BETA=2m LAMBDA=.02 RD=20 RS=15 CGS=5p CGD=3p PB=.8 IS=10f B=.9)
.model high PJF(VTO=-2 BETA=1m LAMBDA=.03 CGS=6p CGD=4p IS=20f)
.end
";

    /// A run is the same to the last bit whichever of the two loops takes its
    /// quiet steps: every accepted point, the step proposal, histories and
    /// controllers its checkpoints hold, and the count of its iterations and
    /// rejected steps.
    ///
    /// Factors kept from one step to the next would tell the two apart where
    /// one hands a step over to the other, which goes on without them.
    #[test]
    fn quiet_steps_are_the_loops_own_steps() {
        let bits =
            |values: &[Value]| -> Vec<u64> { values.iter().map(|value| value.to_bits()).collect() };
        // Its source moves further in most steps than one step may follow, so
        // the loop shortens those and the two take turns.
        let overdriven = MULTIPLIER.replace("SIN(0 20", "SIN(0 50");
        let floating_alone = FLOATING.replace("D1 in 0 small\n", "");
        let checkpoints = [0.31e-6, 0.77e-6, 1.234e-6, 1.9e-6];
        for (deck, mostly_quiet) in [
            (FOLLOWER, true),
            (LADDER, true),
            (ASTABLE, true),
            (BRIDGE, true),
            (MULTIPLIER, true),
            (FILTER, true),
            (TANK, true),
            (BOOSTER, true),
            (RECTIFIER, true),
            (BUCK, true),
            (MIXER, true),
            (TIMED, true),
            (AMPLIFIER, true),
            (CHOPPER, true),
            (FOLLOWERS, true),
            (JUNCTIONS, true),
            (&overdriven, false),
            (FLOATING, true),
            (&floating_alone, true),
        ] {
            let title = deck.lines().next().unwrap_or_default();
            // No checkpoint holds the history of a VDMOS.
            let kept = if deck.contains("VDMOS") {
                &[][..]
            } else {
                &checkpoints
            };
            for method in ["trap", "gear"] {
                for policy in [NumericalPolicy::NATIVE, NumericalPolicy::NGSPICE] {
                    let deck = deck.replace(".end\n", &format!(".options method={method}\n.end\n"));
                    let netlist = Netlist::parse(&deck).expect("deck parses");
                    let run = |withheld| {
                        let engine =
                            Engine::new(SimulationConfig::default().with_numerical_policy(policy));
                        WITHHELD.set(withheld);
                        FACTORS_WITHHELD.set(true);
                        TAKEN.set(0);
                        let run = engine
                            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                                &netlist,
                                2.0e-6,
                                2.0e-9,
                                TransientStartupMode::OperatingPoint,
                                kept,
                                &NoAbort,
                            )
                            .expect("deck runs");
                        WITHHELD.set(false);
                        FACTORS_WITHHELD.set(false);
                        (run, TAKEN.get(), engine.convergence_quality())
                    };
                    let ((quiet, saved), taken, quality) = run(false);
                    let ((plain, plain_saved), none, plain_quality) = run(true);
                    let case = format!("{title}, {method}, {policy:?}, {mostly_quiet}");
                    assert_eq!(none, 0);
                    let points = quiet.time.len();
                    assert_eq!(
                        2 * taken > points,
                        mostly_quiet,
                        "{case}: {taken} of {points}"
                    );
                    assert!(taken > 0, "{case}");
                    if deck.contains("Astable") {
                        assert!(quality.timestep_reductions > 0, "{case}: no solve failed");
                    }
                    let [quality, plain_quality] =
                        [quality, plain_quality].map(|q| format!("{q:?}"));
                    assert_eq!(quality, plain_quality, "{case}");
                    assert_eq!(bits(&quiet.time), bits(&plain.time), "{case}");
                    assert_eq!(bits(&quiet.step_sizes), bits(&plain.step_sizes), "{case}");
                    for (quiet, plain) in (quiet.voltages.iter())
                        .chain(&quiet.branch_currents)
                        .zip(plain.voltages.iter().chain(&plain.branch_currents))
                    {
                        assert_eq!(bits(quiet), bits(plain), "{case}");
                    }
                    assert_eq!(saved.len(), kept.len());
                    // The shortest text that reads back as the same number.
                    assert_eq!(format!("{saved:?}"), format!("{plain_saved:?}"), "{case}");
                }
            }
        }
    }
}
