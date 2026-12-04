//! Bounded Newton updates, backtracking and componentwise equation certificates.
use super::*;
use crate::analysis::quasi_periodic::check_abort;
use crate::solver::{SolverError, StaticMatrix};
use std::collections::BTreeMap;

impl Workspace<'_> {
    /// Every column of the coupled real-coordinate Jacobian, its diagonal
    /// always stored.
    pub(super) fn jacobian_triplets(
        &mut self,
        evaluation: &evaluation::Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<JacobianEntry>, Error> {
        let size = self.unknowns * self.grid.len();
        let mut triplets = Vec::new();
        for column in 0..size {
            let values = self.jacobian_column(evaluation, column, abort)?;
            for (row, value) in values.into_iter().enumerate() {
                if row == column || value != 0.0 {
                    triplets.push((row, column, value));
                }
            }
        }
        check_abort(abort)?;
        Ok(triplets)
    }

    /// The assembled Jacobian's structural nonzeros, bounded from its
    /// derivative pattern before any column is formed. A derivative that
    /// varies over the orbit couples every tone of its column coordinate to
    /// every tone of its row; a constant one, or a linear-network entry,
    /// couples each tone only to itself and its conjugate, at most two real
    /// entries per real row. The diagonal is always stored.
    pub(super) fn structural_nonzeros(
        &self,
        evaluation: &evaluation::Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<usize, Error> {
        let entries = self.grid.len();
        let (constant_g, constant_c) = super::operator::constant_slots(evaluation, abort)?;
        let mut pairs: BTreeMap<(usize, usize), bool> = BTreeMap::new();
        for (time, sample) in evaluation.jacobian.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            for (terms, fixed) in [
                (&sample.conductance, &constant_g),
                (&sample.capacitance, &constant_c),
            ] {
                for (index, &(row, col, _)) in terms.iter().enumerate() {
                    *pairs.entry((row, col)).or_default() |= fixed.get(index) != Some(&true);
                }
            }
        }
        for matrix in &self.linear {
            check_abort(abort)?;
            for &(row, col, _) in matrix {
                pairs.entry((row, col)).or_default();
            }
        }
        let varying = pairs.values().filter(|varies| **varies).count();
        Ok(varying
            .saturating_mul(entries)
            .saturating_mul(entries)
            .saturating_add((pairs.len() - varying).saturating_mul(2 * entries))
            .saturating_add(self.unknowns.saturating_mul(entries)))
    }

    /// Budget a sparse direct factor of this Jacobian beside the workspace
    /// and probe that this machine can reserve it.
    fn reserve_direct(
        &self,
        evaluation: &evaluation::Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        let values = direct_values(self.structural_nonzeros(evaluation, abort)?, 1);
        self.budget(values)?;
        crate::analysis::confirm_working_values("quasi-periodic sparse factor", values)?;
        Ok(())
    }

    /// Whether a sparse direct factor of this Jacobian fits the result-value
    /// budget beside the workspace, and this machine can reserve it.
    pub(super) fn direct_fits(
        &self,
        evaluation: &evaluation::Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<bool, Error> {
        match self.reserve_direct(evaluation, abort) {
            Ok(()) => Ok(true),
            Err(Error::ResourceLimit(_) | Error::Allocation { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn correction(
        &mut self,
        evaluation: &evaluation::Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = self.unknowns * self.grid.len();
        if self.config.linear.uses_krylov(size) {
            return self.iterative_correction(evaluation, abort);
        }
        self.reserve_direct(evaluation, abort)?;
        let triplets = self.jacobian_triplets(evaluation, abort)?;
        let mut matrix = StaticMatrix::from_triplets(size, size, &triplets)?;
        drop(triplets);
        let rhs = coordinates::encode(&evaluation.residual);
        let correction = match matrix.solve(&rhs) {
            // The transformed Jacobian stores the transform's roundoff as
            // entries, and the sparse factorization of a 125-unknown
            // capacitor-clock lattice failed its certificate on a one-ulp
            // change of one deck value while the dense retry certified.
            Err(SolverError::InaccurateSolution(_)) if size <= MAX_EXTENDED_UNKNOWNS => {
                self.budget(extended_values(size))?;
                matrix.solve_dense_extended(&rhs)?
            }
            result => result?,
        };
        check_abort(abort)?;
        Ok(correction)
    }

    pub(super) fn newton(
        &mut self,
        circuit: &mut impl Circuit,
        sources: &[Vec<Complex64>],
        seed: Option<&[Vec<Complex64>]>,
        steps: NewtonStepPolicy,
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicSolution, Error> {
        let mut spectra = seed
            .map(<[_]>::to_vec)
            .unwrap_or_else(|| vec![vec![Complex64::ZERO; self.grid.len()]; self.unknowns]);
        for iterations in 0..=self.config.max_iterations {
            check_abort(abort)?;
            let evaluation = self.evaluate(circuit, &spectra, sources, true, abort)?;
            // Certify a nonsingular Jacobian even for a zero-residual seed:
            // an unexcited floating circuit is not a qualified solution.
            let correction = self.correction(&evaluation, abort)?;
            if evaluation.merit <= 1.0 {
                check_abort(abort)?;
                return Ok(QuasiPeriodicSolution {
                    grid: self.grid.clone(),
                    spectra,
                    iterations,
                    normalized_residual: evaluation.merit,
                });
            }
            if iterations == self.config.max_iterations {
                return Err(Error::ConvergenceFailed {
                    iterations,
                    merit: evaluation.merit,
                });
            }
            let state = coordinates::encode(&spectra);
            let mut accepted = None;
            let (mut damping, minimum, backtracks) = match steps {
                NewtonStepPolicy::QuasiPeriodic => (1.0, 0.0, self.config.max_backtracks),
                NewtonStepPolicy::HarmonicBalance {
                    damping,
                    minimum_damping,
                } => (damping, minimum_damping, 1075),
            };
            for _ in 0..=backtracks {
                check_abort(abort)?;
                if damping < minimum || damping == 0.0 {
                    break;
                }
                let trial: Vec<_> = state
                    .iter()
                    .zip(&correction)
                    .map(|(x, dx)| x + damping * dx)
                    .collect();
                if trial.iter().all(|value| value.is_finite()) {
                    let candidate = coordinates::decode(&trial, self.grid.len());
                    match self.evaluate(circuit, &candidate, sources, false, abort) {
                        Ok(value) if value.merit <= 1.0 || value.merit < evaluation.merit => {
                            accepted = Some(candidate);
                            break;
                        }
                        Ok(_) | Err(Error::Numerical(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                damping *= 0.5;
            }
            spectra = accepted.ok_or(Error::ConvergenceFailed {
                iterations,
                merit: evaluation.merit,
            })?;
        }
        unreachable!("every bounded Newton loop exits with a certificate or a failure")
    }
}
