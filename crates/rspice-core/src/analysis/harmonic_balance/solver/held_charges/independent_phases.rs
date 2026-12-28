//! The charges that an orbit of independent tones leaves open.
//!
//! The tones have no common period, but a transient starts with all their
//! phases at zero, so that is where a charge that nothing settles has the
//! value it keeps.

use super::*;
use crate::ResourceLimits;
use crate::analysis::harmonic_balance::solver::quasi_periodic::device_error;
use crate::analysis::quasi_periodic::{
    QuasiPeriodicError as Error, QuasiPeriodicSolution, QuasiPeriodicSolveConfig, solve,
};
use std::sync::Arc;

/// The points of the grid at which the balances are read, all of them phase
/// zero first: few to see that every charge is settled, more to tell those
/// that are not. What holds at each of these need not at every other point. A
/// solution shows that: the balance of a charge that is settled there is not
/// zero, and then all points are read.
const FIRST_LOOK: usize = 4;
const SECOND_LOOK: usize = 16;

/// A solve over the phases of independent tones.
pub(in crate::analysis::harmonic_balance::solver) struct PhaseSolve<'a> {
    pub(in crate::analysis::harmonic_balance::solver) grid: &'a Arc<QuasiPeriodicGrid>,
    pub(in crate::analysis::harmonic_balance::solver) config: &'a QuasiPeriodicSolveConfig,
    pub(in crate::analysis::harmonic_balance::solver) sources: &'a [Vec<Complex64>],
    pub(in crate::analysis::harmonic_balance::solver) limits: &'a ResourceLimits,
    pub(in crate::analysis::harmonic_balance::solver) abort: &'a dyn AbortSignal,
}

fn positive_lines(spectra: &[Vec<Complex64>]) -> Lines<'_> {
    spectra.iter().map(|row| &row[row.len() / 2..]).collect()
}

/// `count` points of the grid that share no pattern with its tones, phase zero
/// first, or every point.
fn scattered_points(grid: &QuasiPeriodicGrid, count: usize) -> Vec<usize> {
    let points = grid.sample_count();
    if count >= points {
        return (0..points).collect();
    }
    let common_divisor = |mut a: usize, mut b: usize| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let golden = (points as Value * 0.618_033_988_749_895) as usize;
    let step = (golden.max(1)..)
        .find(|&step| common_divisor(step, points) == 1)
        .unwrap_or(1);
    (0..count).map(|index| index * step % points).collect()
}

/// The unknowns at some phases of the tones.
fn state_at_phases(grid: &QuasiPeriodicGrid, lines: &Lines<'_>, phases: &[Value]) -> Vec<Value> {
    let waves: Vec<Complex64> = grid.indices()[grid.dc_index() + 1..]
        .iter()
        .map(|tuple| {
            let angle = tuple
                .iter()
                .zip(phases)
                .map(|(&order, phase)| Value::from(order) * phase)
                .sum();
            Complex64::from_polar(2.0, angle)
        })
        .collect();
    lines
        .iter()
        .map(|line| {
            line[0].re
                + line[1..]
                    .iter()
                    .zip(&waves)
                    .map(|(value, wave)| (value * wave).re)
                    .sum::<Value>()
        })
        .collect()
}

impl HbSolver {
    /// Every charge that the balances leave open around `spectra`, as `count`
    /// points of the grid show them.
    fn open_over_phases(
        &mut self,
        grid: &QuasiPeriodicGrid,
        spectra: &[Vec<Complex64>],
        count: usize,
        abort: &dyn AbortSignal,
    ) -> Result<OpenCharges, HbError> {
        let lines = positive_lines(spectra);
        let states: Vec<_> = scattered_points(grid, count)
            .into_iter()
            .filter_map(|point| grid.phases(point))
            .map(|phases| {
                let state = state_at_phases(grid, &lines, &phases);
                (phases, state)
            })
            .collect();
        let dimensions = self.behavioral_phase_dimensions;
        // An integral that the circuit drives is an unknown, however it is
        // solved for.
        let left = self
            .quasi_prescribed_integrals
            .as_mut()
            .map(|primitives| primitives.leave_driven());
        let read = self.sampled_balances(
            Basis::Phases(grid),
            states
                .iter()
                .map(|(phases, state)| (0.0, &phases[..dimensions], state.as_slice())),
            abort,
        );
        let known = self
            .integral_columns()
            .enumerate()
            .filter(|&(index, _)| self.is_prescribed(index))
            .map(|(_, column)| column)
            .collect();
        if let (Some(primitives), Some(left)) = (&mut self.quasi_prescribed_integrals, left) {
            primitives.leave(left);
        }
        let (mut balances, mut storage) = read?;
        forget_known(&known, &mut balances, &mut storage);
        self.charges_left_open(balances, &storage, abort)
    }

    /// Every charge that `spectra` leaves open, at little cost where it leaves
    /// none.
    fn open_around(
        &mut self,
        grid: &QuasiPeriodicGrid,
        spectra: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<OpenCharges, HbError> {
        let open = self.open_over_phases(grid, spectra, FIRST_LOOK, abort)?;
        if open.held.is_empty() && open.beyond.is_none() {
            return Ok(open);
        }
        self.open_over_phases(grid, spectra, SECOND_LOOK, abort)
    }

    /// The name of a charge that `spectra` leaves open and no known rate gives.
    pub(in crate::analysis::harmonic_balance::solver) fn charge_open_around(
        &mut self,
        grid: &QuasiPeriodicGrid,
        spectra: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<Option<String>, HbError> {
        let open = self.open_around(grid, spectra, abort)?;
        let first = self.integral_columns().start;
        let row = open.beyond.or_else(|| {
            open.held
                .iter()
                .find(|held| {
                    held.sampled
                        || held.linear.iter().any(|(column, _)| {
                            *column < first || !self.is_prescribed(*column - first)
                        })
                })
                .map(|held| held.stores)
        });
        Ok(row.map(|row| self.charge_name(row)))
    }

    /// How far each held charge of `spectra` is from its start: the row it
    /// stands in, what it adds there, and the size of that.
    pub(in crate::analysis::harmonic_balance::solver) fn held_phase_terms(
        &mut self,
        spectra: &[Vec<Complex64>],
    ) -> Result<Vec<(usize, Value, Value)>, HbError> {
        if self.held_charges.is_empty() {
            return Ok(Vec::new());
        }
        self.held_charge_terms(&positive_lines(spectra), 1.0)
    }

    /// The derivatives of [`Self::held_phase_terms`]: the row, the unknown, its
    /// line from DC on, and the coefficient of that phasor's real part.
    pub(in crate::analysis::harmonic_balance::solver) fn held_phase_entries(
        &mut self,
        spectra: &[Vec<Complex64>],
    ) -> Result<Vec<(usize, usize, usize, Complex64)>, HbError> {
        if self.held_charges.is_empty() {
            return Ok(Vec::new());
        }
        let held = std::mem::take(&mut self.held_charges);
        let entries = self.entries_of(&held, &positive_lines(spectra));
        self.held_charges = held;
        entries
    }

    /// Solve from `seed`, each charge that nothing settles kept at the value a
    /// transient starts it from. No more than `iterations` lead to the answer,
    /// which says how many did.
    pub(in crate::analysis::harmonic_balance::solver) fn solve_with_held_charges(
        &mut self,
        problem: &PhaseSolve<'_>,
        seed: Option<&[Vec<Complex64>]>,
        iterations: usize,
    ) -> Result<QuasiPeriodicSolution, Error> {
        self.held_charges.clear();
        let solution = self.solve_and_hold(problem, seed, iterations);
        self.held_charges.clear();
        solution
    }

    fn solve_and_hold(
        &mut self,
        problem: &PhaseSolve<'_>,
        seed: Option<&[Vec<Complex64>]>,
        iterations: usize,
    ) -> Result<QuasiPeriodicSolution, Error> {
        let PhaseSolve {
            grid,
            config,
            sources,
            limits,
            abort,
        } = *problem;
        let solve = |solver: &mut Self, seed: Option<&[Vec<Complex64>]>, iterations: usize| {
            solve::solve_with_iteration_budget(
                solver,
                grid.clone(),
                config,
                sources,
                seed,
                limits,
                iterations,
                abort,
            )
        };
        let zero;
        let around = match seed {
            Some(seed) => seed,
            None => {
                zero = vec![vec![Complex64::ZERO; grid.len()]; self.circuit_unknowns()];
                &zero
            }
        };
        let open = self
            .open_around(grid, around, abort)
            .map_err(device_error)?;
        let mut unsettled = open.beyond.is_some();
        self.hold(open.held).map_err(device_error)?;
        let mut solved = solve(self, seed, iterations);
        let mut kept = None;
        if let (Some(held), Err(error)) = (self.held_charges.first(), &solved)
            && no_answer(error)
        {
            // The start can leave a charge open that the orbit settles.
            kept = Some((held.stores, error.to_string()));
            self.held_charges.clear();
            if let Some(primitives) = &mut self.quasi_prescribed_integrals {
                primitives.leave(Vec::new());
            }
            unsettled = true;
            solved = solve(self, seed, iterations);
        }
        let mut solution = match solved {
            Err(error) if is_singular(&error) => {
                return Err(match (open.beyond, kept) {
                    (Some(row), _) => device_error(self.unsettled_refusal(row)),
                    (None, Some((row, ended))) => Error::InvalidCircuit(format!(
                        "nothing in the circuit settles {}, and the solve that keeps it at the \
                         value a transient starts from ended without an answer: {ended}. A limit \
                         or a switch can settle it over a part of the orbit only: run a transient \
                         until it repeats instead.",
                        self.charge_name(row)
                    )),
                    // Balances that move with the state can leave a charge open
                    // without cancelling at every point.
                    (None, None) => match self.open_over_phases(grid, around, 1, abort) {
                        Ok(open) if !open.held.is_empty() => {
                            device_error(self.unsettled_refusal(open.held[0].stores))
                        }
                        _ => error,
                    },
                });
            }
            solved => solved?,
        };
        let mut used = solution.iterations();
        for pass in 1.. {
            if !unsettled && self.held_charges.is_empty() {
                break;
            }
            let held = self.held_charges.first().map(|held| held.stores);
            if self.held_charges_fit_phases(problem, solution.spectra(), pass)? {
                break;
            }
            let left = iterations.saturating_sub(used);
            let next = match (solve(self, Some(solution.spectra()), left), held) {
                // Devices that conduct over a part of the orbit feed the charge
                // while the circuit settles, and no sum of balances counts that.
                (Err(error), Some(row)) if is_singular(&error) => {
                    return Err(Error::InvalidCircuit(format!(
                        "nothing in the circuit settles {}, and what it ends at depends on how \
                         the rest of the circuit settles from its start, which this analysis does \
                         not follow. Run a transient until it repeats instead.",
                        self.charge_name(row)
                    )));
                }
                (next, _) => next?,
            };
            used += next.iterations();
            solution = next;
        }
        Ok(solution.with_iterations(used))
    }

    /// Whether the charges held for `spectra` are those it leaves open, and
    /// nothing makes them grow. The others are held in their place and the
    /// answer is no.
    fn held_charges_fit_phases(
        &mut self,
        problem: &PhaseSolve<'_>,
        spectra: &[Vec<Complex64>],
        pass: usize,
    ) -> Result<bool, Error> {
        let (grid, abort) = (problem.grid, problem.abort);
        let mut points = SECOND_LOOK;
        loop {
            let open = self
                .open_over_phases(grid, spectra, points, abort)
                .map_err(device_error)?;
            if let Some(row) = open.beyond {
                return Err(device_error(self.unsettled_refusal(row)));
            }
            if !self.hold_again(open.held, pass).map_err(device_error)? {
                return Ok(false);
            }
            let Some(row) = self.growing_over_phases(problem, spectra)? else {
                return Ok(true);
            };
            if points >= grid.sample_count() {
                return Err(growth_refusal(&self.charge_name(row)));
            }
            points = grid.sample_count();
        }
    }

    /// The balance that names the held charge that grows around `spectra`.
    fn growing_over_phases(
        &mut self,
        problem: &PhaseSolve<'_>,
        spectra: &[Vec<Complex64>],
    ) -> Result<Option<usize>, Error> {
        if self.held_charges.is_empty() {
            return Ok(None);
        }
        let held = std::mem::take(&mut self.held_charges);
        let balances = solve::mean_residuals(
            self,
            problem.grid.clone(),
            problem.config,
            problem.sources,
            spectra,
            problem.limits,
            problem.abort,
        );
        self.held_charges = held;
        let balances = balances?;
        let points = problem.grid.sample_count();
        Ok(self.held_charges.iter().find_map(|held| {
            held.growth(
                |row| balances[row],
                problem.config.relative_tolerance,
                points,
            )
            .map(|(row, _)| row)
        }))
    }
}

/// The refusal of a charge that grows without end.
pub(in crate::analysis::harmonic_balance::solver) fn growth_refusal(name: &str) -> Error {
    Error::InvalidCircuit(format!(
        "{name} does not repeat: what feeds it has a mean, which changes it by the same amount in \
         every second, and nothing in the circuit brings it back. Take the mean out of what feeds \
         it, or give it a DC path."
    ))
}

/// Whether a solve ended on equations that do not settle every unknown.
fn is_singular(error: &Error) -> bool {
    matches!(
        error,
        Error::LinearSolve(crate::solver::SolverError::SingularMatrix) | Error::Numerical(_)
    )
}

/// Whether a solve ended without an answer, which another start may have.
fn no_answer(error: &Error) -> bool {
    matches!(
        error,
        Error::ConvergenceFailed { .. } | Error::LinearSolve(_) | Error::Numerical(_)
    )
}
