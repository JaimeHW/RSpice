//! The `idtmod` phases of behavioural sources on a shooting orbit.
//!
//! A phase repeats after a period up to whole turns. Its coordinate is its
//! integral, which one traversal of the period carries on past the wraps, so
//! the period map is as smooth in the phase as the circuit is. The whole
//! turns the stabilization settled to are taken off where the period ends,
//! and an orbit closes when nothing is left over.
//!
//! Where nothing in the circuit answers a phase, what is left over cannot be
//! solved away. It is the error of the grid the period is integrated on, or
//! turns that are not whole: the first goes as the grid is refined, the
//! second stays, and is refused.

use super::*;
use crate::analysis::whole_turns::{self, phase_moves};

/// The points a period is stabilized on, and how many of them the turn of a
/// phase gets at least: two is the fewest that show a turn at all.
const STABILIZATION_POINTS: Value = 50.0;
const STABILIZATION_POINTS_A_TURN: Value = 4.0;

#[derive(Debug, Clone)]
struct PssPhase {
    source: String,
    /// Its place among the shooting coordinates.
    coordinate: usize,
    modulus: Value,
    /// The whole turns it makes in a period.
    turns: Value,
    /// What a period on the present grid leaves beyond those turns, where
    /// nothing answers the phase.
    gap: Value,
}

impl PssPhase {
    /// What a relative tolerance on the phase is relative to: the turns it
    /// makes in a period, or one turn. Where in its turn the period starts
    /// is no measure of it.
    fn scale(&self) -> Value {
        self.modulus * self.turns.abs().max(1.0)
    }

    /// What the phase advances in a period.
    fn advance(&self) -> Value {
        self.turns.mul_add(self.modulus, self.gap)
    }

    fn tolerance(&self, config: &PssConfig) -> Value {
        config.tolerance.mul_add(self.scale(), config.abstol)
    }
}

/// The phases among a circuit's shooting coordinates.
#[derive(Debug, Clone, Default)]
pub(super) struct PssPhases {
    phases: Vec<PssPhase>,
    /// While set, the phases accepted from this instant on are recorded.
    recorded_from: Option<Value>,
    record: Vec<(Value, Vec<Value>)>,
}

impl PssPhases {
    /// The phases of `circuit`, whose expression integrals start at shooting
    /// coordinate `first`.
    pub(super) fn new(circuit: &CircuitData, first: usize) -> Self {
        Self {
            phases: circuit
                .behavioral_sources
                .phases()
                .into_iter()
                .map(|phase| PssPhase {
                    coordinate: first + phase.coordinate,
                    source: phase.source,
                    modulus: phase.modulus,
                    turns: 0.0,
                    gap: 0.0,
                })
                .collect(),
            recorded_from: None,
            record: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.phases.is_empty()
    }

    /// Record every phase's integral at `time` while the stabilization's last
    /// periods run.
    pub(super) fn observe(&mut self, circuit: &CircuitData, first: usize, time: Value) {
        if self.recorded_from.is_none_or(|from| time < from) {
            return;
        }
        let integrals = circuit
            .behavioral_sources
            .accepted_unwrapped_integrals()
            .collect::<Vec<_>>();
        let phases = self
            .phases
            .iter()
            .map(|phase| integrals[phase.coordinate - first])
            .collect();
        self.record.push((time, phases));
    }

    /// Each phase's integral at `time`, on the line between the recorded
    /// points around it.
    fn recorded_at(&self, time: Value) -> Option<Vec<Value>> {
        let after = self
            .record
            .partition_point(|(recorded, _)| *recorded < time)
            .min(self.record.len().checked_sub(1)?)
            .max(1);
        let (left, right) = (self.record.get(after - 1)?, self.record.get(after)?);
        let weight = (time - left.0) / (right.0 - left.0);
        Some(
            left.1
                .iter()
                .zip(&right.1)
                .map(|(left, right)| (right - left).mul_add(weight, *left))
                .collect(),
        )
    }

    /// Fix each phase's turns by the last period of a stabilization that ran
    /// for `length`, if it held one. Where it held two, both must agree.
    fn count_recorded_turns(
        &mut self,
        length: Value,
        period: Value,
    ) -> Result<bool, SimulationError> {
        let marks = [length, length - period, length - 2.0 * period]
            .into_iter()
            .take_while(|&time| time >= -length * Value::EPSILON)
            .map_while(|time| self.recorded_at(time.max(0.0)))
            .collect::<Vec<_>>();
        self.recorded_from = None;
        self.record = Vec::new();
        let [end, last, ..] = marks.as_slice() else {
            return Ok(false);
        };
        for (index, phase) in self.phases.iter_mut().enumerate() {
            phase.turns = ((end[index] - last[index]) / phase.modulus).round();
            if let Some(second_last) = marks.get(2) {
                let earlier = ((last[index] - second_last[index]) / phase.modulus).round();
                if earlier != phase.turns {
                    return Err(SimulationError::Circuit(format!(
                        "PSS cannot find the periodic steady state: idtmod in '{}' turned \
                         {earlier} times in the second-last period of the {} fundamental and {} \
                         times in the last, so its turn count had not settled. Raise the \
                         stabilization time (tstab), or choose a fundamental whose period holds \
                         a whole number of its turns.",
                        phase.source,
                        whole_turns::hertz(period.recip()),
                        phase.turns,
                    )));
                }
            }
        }
        Ok(true)
    }

    /// Take what the phases advance in a period off the state it ended in.
    pub(super) fn close(&self, end: &mut [Value]) {
        for phase in &self.phases {
            end[phase.coordinate] -= phase.advance();
        }
    }

    /// Bring each phase a period starts at within one turn.
    pub(super) fn wrap(&self, start: &mut [Value]) {
        for phase in &self.phases {
            start[phase.coordinate] = crate::expr::wrap(start[phase.coordinate], phase.modulus);
        }
    }

    /// See [`PssPhase::scale`].
    pub(super) fn scales(&self) -> impl Iterator<Item = (usize, Value)> + '_ {
        self.phases
            .iter()
            .map(|phase| (phase.coordinate, phase.scale()))
    }

    pub(super) fn moduli(&self) -> impl Iterator<Item = (usize, Value)> + '_ {
        self.phases
            .iter()
            .map(|phase| (phase.coordinate, phase.modulus))
    }

    /// The steps a period needs to show every turn where `steps` do not, by
    /// the rule authored clocks have: more than two for each. Zero where
    /// `steps` do.
    pub(super) fn more_grid_steps(&self, steps: usize) -> Result<usize, SimulationError> {
        let turns = self
            .phases
            .iter()
            .fold(0.0, |turns: Value, phase| turns.max(phase.turns.abs()));
        if 2.0 * turns < steps as Value || turns == 0.0 {
            return Ok(0);
        }
        let mut needed = steps.max(1);
        while 2.0 * turns >= needed as Value {
            needed = needed.checked_mul(2).ok_or_else(|| {
                PssError::InvalidConfig(format!(
                    "PSS needs an unrepresentable integration grid for a phase that turns \
                     {turns:e} times in a period"
                ))
            })?;
        }
        Ok(needed)
    }

    /// Take what `state` leaves open of its phases as their gaps on this
    /// grid, and whether it left any open. For a state that its Newton
    /// correction would not move: nothing in it answers those phases.
    pub(super) fn take_gaps(&mut self, state: &ShootingState, config: &PssConfig) -> bool {
        let mut open = false;
        for phase in &mut self.phases {
            let left = state.residual[phase.coordinate];
            if left.abs() > phase.tolerance(config) {
                let advance = phase.advance() + left;
                phase.turns = (advance / phase.modulus).round();
                phase.gap = phase.turns.mul_add(-phase.modulus, advance);
                open = true;
            }
        }
        open
    }

    /// Forget the gaps of another grid.
    pub(super) fn clear_gaps(&mut self) {
        for phase in &mut self.phases {
            phase.gap = 0.0;
        }
    }

    /// The refusal of the phase with the largest gap on this grid that the
    /// grid does not explain. A gap that is only the grid's error shrinks at
    /// least twofold from the grid `coarse` was found on, of half as many
    /// steps, so it is no larger than what the refinement changed. One twice
    /// that is of the circuit's making: its turns are not whole.
    pub(super) fn refusal(
        &self,
        coarse: &Self,
        config: &PssConfig,
        period: Value,
    ) -> Option<SimulationError> {
        self.phases
            .iter()
            .zip(&coarse.phases)
            .map(|(phase, coarse)| {
                let explained = 2.0 * (phase.advance() - coarse.advance()).abs();
                let excess = phase.gap.abs() - explained - phase.tolerance(config);
                (phase, excess / phase.modulus)
            })
            .filter(|(_, excess)| *excess > 0.0)
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(phase, _)| {
                SimulationError::Circuit(whole_turns::refusal(
                    &format!("idtmod in '{}'", phase.source),
                    phase.advance() / phase.modulus,
                    period.recip(),
                ))
            })
    }
}

impl PssCircuit {
    /// The most turns a phase makes in `period` at the operating point
    /// `solution`.
    fn operating_turns(&self, solution: &[Value], period: Value) -> Result<Value, SimulationError> {
        let rates = self
            .behavioral_sources
            .prescribed_integral_rates()
            .map_err(SimulationError::Circuit)?;
        let integrals = self
            .behavioral_sources
            .accepted_integrals()
            .collect::<Vec<_>>();
        self.behavioral_sources
            .phases()
            .iter()
            .try_fold(0.0, |turns: Value, phase| {
                let rate = rates[phase.coordinate]
                    .sample_with_coordinates(
                        0.0,
                        &[],
                        |integral| integrals[integral],
                        |unknown| solution[unknown],
                    )
                    .map_err(SimulationError::Circuit)?;
                Ok(turns.max((rate * period / phase.modulus).abs()))
            })
    }

    /// The longest step of a stabilization that starts at `solution`.
    pub(super) fn stabilization_step(
        &self,
        solution: &[Value],
        period: Value,
    ) -> Result<Value, SimulationError> {
        if self.phases.is_empty() {
            return Ok(period / STABILIZATION_POINTS);
        }
        let turns = self.operating_turns(solution, period)?;
        Ok(period / STABILIZATION_POINTS.max(STABILIZATION_POINTS_A_TURN * turns))
    }

    /// Record the phases of the last two periods of a stabilization of
    /// `length` whose steps are no longer than `max_step`.
    pub(super) fn record_phases(&mut self, length: Value, period: Value, max_step: Value) {
        if !self.phases.is_empty() {
            self.phases.recorded_from = Some((length - 2.0 * period - max_step).max(0.0));
        }
    }
}

impl Engine {
    /// Fix the whole turns each phase makes in a period: those of the last
    /// period of the stabilization that left `state`, or, where it held no
    /// whole period, of the period that starts there. The phases of `state`
    /// come within one turn, and the grid gets the points their turns need.
    pub(super) fn pss_fix_phase_turns(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        state: &mut [Value],
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if circuit.phases.is_empty() {
            return Ok(());
        }
        let period = config.period();
        circuit.phases.wrap(state);
        self.pss_set_reactive_state(circuit, state)?;
        let length = config.effective_tstab();
        if !circuit.phases.count_recorded_turns(length, period)? {
            let (end, _) =
                self.pss_simulate_one_period::<false>(circuit, matrix, period, config, abort)?;
            for phase in &mut circuit.phases.phases {
                let advance = end[phase.coordinate] - state[phase.coordinate];
                phase.turns = (advance / phase.modulus).round();
            }
            self.pss_set_reactive_state(circuit, state)?;
        }
        Ok(())
    }

    /// The shooting step of a circuit with phases.
    ///
    /// Where the circuit answers a phase, its closure fixes the phase; where
    /// nothing does, every start closes alike and the Jacobian is singular.
    /// So the step is solved with every phase held, and the phases then move
    /// by what is left of their turns ([`phase_moves`]), taking the rest of
    /// the state along.
    pub(super) fn pss_solve_with_phases(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        jacobian: &[Vec<Value>],
        rhs: &[Value],
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let phases = &circuit.phases.phases;
        let is_phase = |index: usize| phases.iter().any(|phase| phase.coordinate == index);
        let others = (0..rhs.len())
            .filter(|&index| !is_phase(index))
            .collect::<Vec<_>>();
        let held = others
            .iter()
            .map(|&row| others.iter().map(|&column| jacobian[row][column]).collect())
            .collect::<Vec<Vec<Value>>>();
        let kept = self.pss_kept_charge_equations(circuit, state, &others, &held, config, abort)?;
        let solve = |rhs: &[Value], to_start: bool| match &kept {
            Some(equations) => self.pss_solve_kept_charges(equations, rhs, to_start),
            None => self.pss_solve_coordinates(circuit, state, &others, &held, rhs, config, abort),
        };
        let step = solve(
            &others.iter().map(|&row| rhs[row]).collect::<Vec<_>>(),
            true,
        )?;
        // How the rest of the state follows each phase that moves by one.
        let followed = phases
            .iter()
            .map(|phase| {
                solve(
                    &others
                        .iter()
                        .map(|&row| jacobian[row][phase.coordinate])
                        .collect::<Vec<_>>(),
                    false,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let advance = |row: usize, step: &[Value]| -> Value {
            others
                .iter()
                .zip(step)
                .map(|(&column, value)| jacobian[row][column] * value)
                .sum()
        };
        let gains = phases
            .iter()
            .map(|row| {
                phases
                    .iter()
                    .zip(&followed)
                    .map(|(column, follows)| {
                        jacobian[row.coordinate][column.coordinate]
                            + advance(row.coordinate, follows)
                    })
                    .collect()
            })
            .collect::<Vec<Vec<Value>>>();
        let wanted = phases
            .iter()
            .map(|phase| -rhs[phase.coordinate] - advance(phase.coordinate, &step))
            .collect::<Vec<_>>();
        let moduli = phases.iter().map(|phase| phase.modulus).collect::<Vec<_>>();
        let tolerances = phases
            .iter()
            .map(|phase| phase.tolerance(config))
            .collect::<Vec<_>>();
        let moves = phase_moves(&gains, &wanted, &moduli, &tolerances);
        let mut solution = vec![0.0; rhs.len()];
        for (place, &index) in others.iter().enumerate() {
            solution[index] = step[place]
                + moves
                    .iter()
                    .zip(&followed)
                    .map(|(distance, follows)| distance * follows[place])
                    .sum::<Value>();
        }
        for (phase, distance) in phases.iter().zip(moves) {
            solution[phase.coordinate] = distance;
        }
        Ok(solution)
    }
}
