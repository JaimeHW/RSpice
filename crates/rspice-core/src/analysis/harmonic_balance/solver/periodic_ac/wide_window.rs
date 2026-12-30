//! The solve of a wide sideband window.
//!
//! GMRES takes the matrix's product through the period's time points and is
//! steered by the time-averaged sideband blocks or, for a circuit those do
//! not describe, by the period's own steps. Its answer is then refined against
//! the residual summed over every pair of sidebands until each equation at
//! each sideband holds.

use super::neutral_phase::NeutralPhaseOperator;
use super::period_steps::{PeriodSteps, SteppedPeriod};
use super::product::ConversionProduct;
use super::*;
use crate::numerics::krylov::{GMRES_REL_TOL, GmresError, KrylovPreconditioner};
use rspice_matrix::{ComplexTransposeBackwardErrorReport, SolverError};
use std::cell::OnceCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// GMRES cycles of one solve.
const CYCLES: usize = 6;
/// The part of the right-hand side that the sideband blocks may leave after
/// one cycle and still be worth refining. They converge within a cycle or
/// they stall.
const USEFUL_REMAINDER: Value = 1.0e-6;
/// Corrections of one candidate. Each must bring the worst equation ten times
/// closer to its bound, so the count is reached only from far away.
const CORRECTIONS: usize = 12;

/// What earlier solves around one steady state found out.
#[derive(Default)]
pub(super) struct PeriodMemory {
    /// The sideband blocks did not converge where the steps did.
    prefers_steps: AtomicBool,
    /// The last steps factored for the matrix and for its transpose.
    periods: Mutex<Vec<Arc<PeriodSteps>>>,
}

impl std::fmt::Debug for PeriodMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeriodMemory")
            .field("prefers_steps", &self.prefers_steps)
            .finish_non_exhaustive()
    }
}

pub(super) struct WideWindow<'a, 's> {
    operator: &'a PeriodicConversionOperator<'s>,
    border: Option<&'a NeutralPhaseOperator<'a, 's>>,
    transpose: bool,
    product: ConversionProduct,
    reach: SidebandReach,
    memory: &'a PeriodMemory,
    blocks: OnceCell<PeriodicPreconditioner>,
    stepped: OnceCell<Option<SteppedPeriod>>,
    restart: usize,
}

/// The preconditioner of a bordered system: the border's own equation is
/// left as it is.
struct Bordered<'a> {
    base: &'a dyn KrylovPreconditioner,
    size: usize,
}

impl KrylovPreconditioner for Bordered<'_> {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        let mut result = self.base.apply(&residual[..self.size]);
        result.extend_from_slice(&residual[self.size..]);
        result
    }
}

impl<'a, 's> WideWindow<'a, 's> {
    /// `None` for a window narrow enough to be solved pair by pair.
    pub(super) fn new(
        operator: &'a PeriodicConversionOperator<'s>,
        border: Option<&'a NeutralPhaseOperator<'a, 's>>,
        transpose: bool,
        memory: &'a PeriodMemory,
        restart: usize,
    ) -> Option<Self> {
        let product = ConversionProduct::new(operator)?;
        let size = operator.dimension() + usize::from(border.is_some());
        let reach = SidebandReach::new(size, operator.num_sidebands, transpose, |visitor| {
            operator.visit_couplings(visitor);
            if let Some(border) = border {
                border.visit_border_entries(visitor);
            }
        });
        Some(Self {
            operator,
            border,
            transpose,
            product,
            reach,
            memory,
            blocks: OnceCell::new(),
            stepped: OnceCell::new(),
            restart,
        })
    }

    /// The certified solution, or `None` when neither preconditioner led to
    /// one and the system has to be factored.
    pub(super) fn solve(
        &self,
        rhs: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Complex64>>, HbError> {
        let prefers_steps = self.memory.prefers_steps.load(Ordering::Relaxed);
        if !prefers_steps {
            let cycles = if self.may_step() { 1 } else { CYCLES };
            if let Some(solution) = self.converge(self.blocks()?, rhs, cycles, abort)? {
                return Ok(Some(solution));
            }
        }
        if let Some(stepped) = self.stepped(abort)? {
            if let Some(solution) = self.converge(stepped, rhs, CYCLES, abort)? {
                self.memory.prefers_steps.store(true, Ordering::Relaxed);
                return Ok(Some(solution));
            }
            return self.converge(self.blocks()?, rhs, CYCLES, abort);
        }
        if self.may_step() || prefers_steps {
            return self.converge(self.blocks()?, rhs, CYCLES, abort);
        }
        Ok(None)
    }

    fn may_step(&self) -> bool {
        self.operator.l_matrix.is_empty()
            && !(self.operator.g_spectra.is_empty() && self.operator.c_spectra.is_empty())
    }

    fn blocks(&self) -> Result<&PeriodicPreconditioner, HbError> {
        if let Some(blocks) = self.blocks.get() {
            return Ok(blocks);
        }
        let blocks = PeriodicPreconditioner::build(self.operator, self.transpose)?;
        Ok(self.blocks.get_or_init(|| blocks))
    }

    /// The period's steps at this window's frequency; `None` for a circuit
    /// that has none, which the blocks and the direct solve still serve.
    fn stepped(&self, abort: &dyn AbortSignal) -> Result<Option<&SteppedPeriod>, HbError> {
        if let Some(stepped) = self.stepped.get() {
            return Ok(stepped.as_ref());
        }
        let stepped = self
            .period(abort)?
            .map(|period| SteppedPeriod::new(period, self.operator));
        Ok(self.stepped.get_or_init(|| stepped).as_ref())
    }

    fn period(&self, abort: &dyn AbortSignal) -> Result<Option<Arc<PeriodSteps>>, HbError> {
        let Some(unknowns) = self.operator.num_unknowns().filter(|_| self.may_step()) else {
            return Ok(None);
        };
        let mut periods = self
            .memory
            .periods
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let known = periods
            .iter()
            .find(|period| period.serves(unknowns, self.operator.num_sidebands, self.transpose));
        if let Some(period) = known {
            return Ok(Some(Arc::clone(period)));
        }
        match PeriodSteps::build(&self.product, self.operator, self.transpose, abort) {
            Ok(Some(period)) => {
                let period = Arc::new(period);
                periods.retain(|kept| !kept.is_transpose(self.transpose));
                periods.push(Arc::clone(&period));
                Ok(Some(period))
            }
            Ok(None) => Ok(None),
            Err(HbError::Aborted) => Err(HbError::Aborted),
            Err(error) => {
                log::debug!("the period was not solved in steps: {error}");
                Ok(None)
            }
        }
    }

    fn apply(&self, input: &[Complex64]) -> Vec<Complex64> {
        let size = self.operator.dimension();
        let mut output = self.product.apply(&input[..size], self.transpose);
        if let Some(border) = self.border {
            output.push(Complex64::ZERO);
            border.visit_border_entries(&mut |row, column, value| {
                let (equation, unknown) = self.oriented(row, column);
                output[equation] += value * input[unknown];
            });
        }
        output
    }

    /// The backward error of `solution` in every equation.
    fn judge(
        &self,
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Result<ComplexTransposeBackwardErrorReport, SolverError> {
        rspice_matrix::analyze_complex_transpose_solution_by_entry_visitor(
            rhs.len(),
            rhs.len(),
            solution,
            rhs,
            |visitor| {
                let mut visit = |row: usize, column: usize, value: Complex64| {
                    let (equation, unknown) = self.oriented(row, column);
                    visitor(unknown, equation, value);
                };
                self.operator.visit_entries(&mut visit);
                if let Some(border) = self.border {
                    border.visit_border_entries(&mut visit);
                }
            },
        )
    }

    /// An entry's equation and unknown in the system being solved.
    fn oriented(&self, row: usize, column: usize) -> (usize, usize) {
        if self.transpose {
            (column, row)
        } else {
            (row, column)
        }
    }

    fn converge(
        &self,
        preconditioner: &dyn KrylovPreconditioner,
        rhs: &[Complex64],
        cycles: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Complex64>>, HbError> {
        let bordered = Bordered {
            base: preconditioner,
            size: self.operator.dimension(),
        };
        let run = |rhs: &[Complex64], cycles: usize, tolerance: Value| {
            crate::numerics::krylov::try_gmres_with_abort(
                &mut |input| Ok::<_, std::convert::Infallible>(self.apply(input)),
                &mut |input| Ok::<_, std::convert::Infallible>(bordered.apply(input)),
                rhs,
                self.restart,
                cycles,
                tolerance,
                &|| abort.is_aborted(),
            )
        };
        let mut candidate = match run(rhs, cycles, GMRES_REL_TOL) {
            Ok(outcome) if cycles == 1 && outcome.relative_residual > USEFUL_REMAINDER => {
                return Ok(None);
            }
            Ok(outcome) => outcome.solution,
            Err(GmresError::Aborted) => return Err(HbError::Aborted),
            Err(GmresError::Operator(never)) => match never {},
            Err(GmresError::InvalidData(_)) => return Ok(None),
        };
        self.reach.zero_unreached(rhs, &mut candidate);
        let mut last_ratio = Value::INFINITY;
        for _ in 0..=CORRECTIONS {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            let Ok(report) = self.judge(&candidate, rhs) else {
                return Ok(None);
            };
            if report.is_accepted() {
                return Ok(Some(candidate));
            }
            if report.acceptance_ratio() > 0.1 * last_ratio {
                return Ok(None);
            }
            last_ratio = report.acceptance_ratio();
            // As much of the residual's norm as its most demanding equation
            // may keep, with a margin of four.
            let norm = crate::numerics::krylov::complex_l2_norm(report.residual());
            let tolerance = (0..rhs.len())
                .filter(|&equation| report.residual()[equation] != Complex64::ZERO)
                .map(|equation| 0.25 * report.allowed_residual(equation) / norm)
                .fold(0.1, Value::min)
                .max(GMRES_REL_TOL);
            let correction = match run(report.residual(), cycles, tolerance) {
                Ok(outcome) => outcome.solution,
                Err(GmresError::Aborted) => return Err(HbError::Aborted),
                Err(GmresError::Operator(never)) => match never {},
                Err(GmresError::InvalidData(_)) => return Ok(None),
            };
            for (value, correction) in candidate.iter_mut().zip(correction) {
                *value += correction;
            }
            self.reach.zero_unreached(rhs, &mut candidate);
        }
        Ok(None)
    }
}
