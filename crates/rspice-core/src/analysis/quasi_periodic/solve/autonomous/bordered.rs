//! The Krylov route of an autonomous Newton correction: the bordered
//! operator [J f; p 0], with the frequency column f and the phase row p,
//! right preconditioned by the Jacobian's frequency blocks under the same
//! border, and the nonsingularity certificate of the converged operator.
use super::super::evaluation::Evaluation;
use super::super::iterative::{
    Scales, certify_factored, complex, estimate_one_norm, real, refuse_singular,
};
use super::super::preconditioner::FrequencyBlocks;
use super::*;
use crate::numerics::krylov::{GmresError, GmresOutcome, try_gmres_with_abort};

/// The bordered operator's right preconditioner: the factored frequency
/// blocks B of the Jacobian under the exact border, [B f; p 0], inverted
/// through its Schur complement s = p B^-1 f, and its transpose through
/// f B^-T p^T. The mean-derivative blocks miss the harmonic coupling that
/// makes the oscillator's phase direction neutral, so they stay invertible
/// while the border carries the frequency and the phase. When the blocks
/// leave the complement unresolved, the border's identity is kept beside
/// them.
pub(super) struct BorderedBlocks {
    blocks: FrequencyBlocks,
    frequency: Vec<Value>,
    phase: (usize, Value),
    /// B^-1 f and its complement p B^-1 f.
    forward: Option<(Vec<Value>, Value)>,
    /// B^-T p^T and its complement f B^-T p^T.
    transpose: Option<(Vec<Value>, Value)>,
    unit: Vec<Value>,
}

/// A border solve and its complement, when the complement is resolved: a
/// finite value above the square root of the rounding of the solve's
/// largest entry, which it is read beside.
fn resolved(solved: Vec<Value>, complement: Value) -> Option<(Vec<Value>, Value)> {
    let largest = solved.iter().fold(0.0_f64, |most, v| most.max(v.abs()));
    (complement.is_finite() && complement.abs() > Value::EPSILON.sqrt() * largest)
        .then_some((solved, complement))
}

impl BorderedBlocks {
    pub(super) fn build(
        work: &Workspace<'_>,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        abort: &dyn AbortSignal,
    ) -> Result<Self, Error> {
        let mut blocks = FrequencyBlocks::build(work, evaluation, abort)?;
        let unit = vec![1.0; work.unknowns];
        let solved = blocks.apply(frequency, &unit, abort)?;
        let complement = phase.1 * solved[phase.0];
        let forward = resolved(solved, complement);
        let mut row = vec![0.0; frequency.len()];
        row[phase.0] = phase.1;
        let solved = blocks.apply_transpose(&row, &unit, abort)?;
        let complement = solved.iter().zip(frequency).map(|(x, f)| x * f).sum();
        let transpose = resolved(solved, complement);
        Ok(Self {
            blocks,
            frequency: frequency.to_vec(),
            phase,
            forward,
            transpose,
            unit,
        })
    }

    /// [B f; p 0]^-1 D v for the per-coordinate divisors D of the bordered
    /// equations: the right inverse of the equilibrated operator D^-1 A.
    pub(super) fn apply(
        &mut self,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = self.frequency.len();
        let scaled: Vec<_> = direction[..size]
            .iter()
            .zip(divisors)
            .map(|(v, d)| v * d)
            .collect();
        let mut solution = self.blocks.apply(&scaled, &self.unit, abort)?;
        let border = direction[size] * divisors[size];
        let (phase, sign) = self.phase;
        let beta = match &self.forward {
            Some((solved, complement)) => {
                let beta = (sign * solution[phase] - border) / complement;
                for (x, z) in solution.iter_mut().zip(solved) {
                    *x -= beta * z;
                }
                beta
            }
            None => border,
        };
        solution.push(beta);
        Ok(solution)
    }

    /// The transpose of [`Self::apply`]: D [B f; p 0]^-T v.
    pub(super) fn apply_transpose(
        &mut self,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = self.frequency.len();
        let mut solution = self
            .blocks
            .apply_transpose(&direction[..size], &self.unit, abort)?;
        let border = direction[size];
        let beta = match &self.transpose {
            Some((solved, complement)) => {
                let projected: Value = solution
                    .iter()
                    .zip(&self.frequency)
                    .map(|(x, f)| x * f)
                    .sum();
                let beta = (projected - border) / complement;
                for (x, z) in solution.iter_mut().zip(solved) {
                    *x -= beta * z;
                }
                beta
            }
            None => border,
        };
        solution.push(beta);
        for (x, d) in solution.iter_mut().zip(divisors) {
            *x *= d;
        }
        Ok(solution)
    }
}

fn uncertified(reason: &str) -> Error {
    Error::Numerical(format!(
        "autonomous QPSS could not certify a nonsingular phase/frequency system: {reason}"
    ))
}

impl Workspace<'_> {
    /// GMRES on the equilibrated bordered operator D^-1 A, or on its
    /// transpose A^T D^-1, right preconditioned by the bordered blocks or
    /// their transpose. The caller judges convergence.
    #[expect(
        clippy::too_many_arguments,
        reason = "the bordered solve keeps its numerical inputs explicit"
    )]
    pub(super) fn bordered_gmres(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        blocks: &mut BorderedBlocks,
        divisors: &[Value],
        rhs: &[Value],
        transpose: bool,
        abort: &dyn AbortSignal,
    ) -> Result<GmresOutcome, Error> {
        let settings = self.config.linear.clone();
        try_gmres_with_abort(
            &mut |values| {
                let direction = real(values)?;
                let product = if transpose {
                    let scaled: Vec<_> =
                        direction.iter().zip(divisors).map(|(v, d)| v / d).collect();
                    self.bordered_transpose_action(evaluation, frequency, phase, &scaled, abort)?
                } else {
                    let mut product =
                        self.bordered_action(evaluation, frequency, phase, &direction, abort)?;
                    for (v, d) in product.iter_mut().zip(divisors) {
                        *v /= d;
                    }
                    product
                };
                Ok(complex(product))
            },
            &mut |values| {
                let direction = real(values)?;
                if transpose {
                    blocks.apply_transpose(&direction, divisors, abort)
                } else {
                    blocks.apply(&direction, divisors, abort)
                }
                .map(complex)
            },
            &complex(rhs.to_vec()),
            settings.restart,
            settings.max_cycles,
            settings.relative_tolerance,
            &|| abort.is_aborted(),
        )
        .map_err(|error| match error {
            GmresError::Aborted => Error::Aborted,
            GmresError::Operator(error) => error,
            GmresError::InvalidData(reason) => Error::Numerical(reason.into()),
        })
    }

    /// A phase condition removes the one neutral direction of a converged
    /// oscillator, not a floating coordinate or an unresolved amplitude. A
    /// row and a column raise a matrix's rank by at most two, so the
    /// bordered operator [J f; p 0] is nonsingular only when the Jacobian
    /// leaves at most one direction free, the phase row pins it and the
    /// frequency column restores the rank: it is refused when it is singular
    /// or singular to working precision.
    ///
    /// The driven certificate's rule: a 1-norm condition estimate of the
    /// two-sided equilibrated operator from a handful of preconditioned
    /// Krylov solves decides. When one of its solves misses the authored
    /// linear tolerance the estimate cannot decide, and the bordered sparse
    /// factor does if it fits the budget: a missed tolerance alone never
    /// refuses an operator the factor accepts.
    pub(super) fn certify_bordered(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        blocks: &mut BorderedBlocks,
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        let Some(scales) = self.bordered_scales(evaluation, frequency, phase, abort)? else {
            return Err(uncertified(
                "an equation or a coordinate holds no entry; look for a floating node, a source loop, or a circuit whose equations do not depend on the oscillator frequency",
            ));
        };
        let Some(residual) = self.certify_bordered_with_estimate(
            evaluation, frequency, phase, blocks, divisors, &scales, abort,
        )?
        else {
            return Ok(());
        };
        let size = frequency.len() + 1;
        let factor = if !self.bordered_direct_fits(evaluation, size, abort)? {
            "its sparse factor does not fit the result-value budget"
        } else if certify_factored(
            size,
            self.bordered_triplets(evaluation, frequency, phase, abort)?,
            &scales,
            uncertified,
            abort,
        )? {
            return Ok(());
        } else {
            "its sparse factor lost accuracy"
        };
        Err(uncertified(&format!(
            "a Krylov solve for its condition estimate stopped at relative residual {residual:e} and {factor}; increase restart vectors or cycles, or use the direct solver"
        )))
    }

    /// The Jacobian's two-sided scales, bordered. Columns first, as there:
    /// the frequency column's bound is its largest entry, and each equation
    /// also bounds its frequency entry over it. The phase row's one entry is
    /// scaled to one by its coordinate's column. `None` when an equation or
    /// a coordinate holds no entry, the frequency column included: equations
    /// that do not depend on the free frequency cannot set it.
    fn bordered_scales(
        &self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        abort: &dyn AbortSignal,
    ) -> Result<Option<Scales>, Error> {
        let Some(Scales {
            mut rows,
            mut columns,
        }) = self.two_sided_scales(evaluation, abort)?
        else {
            return Ok(None);
        };
        let bound = frequency
            .iter()
            .fold(0.0_f64, |largest, value| largest.max(value.abs()));
        if bound == 0.0 {
            return Ok(None);
        }
        if !bound.is_finite() {
            return Err(Error::Numerical(
                "autonomous QPSS frequency column scale overflowed".into(),
            ));
        }
        for (row, value) in rows.iter_mut().zip(frequency) {
            *row = row.min(bound / value.abs());
        }
        columns.push(1.0 / bound);
        rows.push(1.0 / (phase.1.abs() * columns[phase.0]));
        Ok(Some(Scales { rows, columns }))
    }

    /// Estimate both 1-norms of the equilibrated bordered operator R A C
    /// without forming a column: products with A and its transpose, then
    /// preconditioned Krylov solves with each, every one held to the
    /// authored linear tolerance. `Some` with the relative residual a solve
    /// stopped at when the estimate cannot decide.
    #[expect(
        clippy::too_many_arguments,
        reason = "the bordered certificate keeps its numerical inputs explicit"
    )]
    fn certify_bordered_with_estimate(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        blocks: &mut BorderedBlocks,
        divisors: &[Value],
        scales: &Scales,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, Error> {
        let size = frequency.len() + 1;
        let times = |a: &[Value], b: &[Value]| -> Vec<Value> {
            a.iter().zip(b).map(|(a, b)| a * b).collect()
        };
        let norm = estimate_one_norm(size, &mut |x, transpose| {
            Ok(if transpose {
                let product = self.bordered_transpose_action(
                    evaluation,
                    frequency,
                    phase,
                    &times(x, &scales.rows),
                    abort,
                )?;
                times(&product, &scales.columns)
            } else {
                let product = self.bordered_action(
                    evaluation,
                    frequency,
                    phase,
                    &times(x, &scales.columns),
                    abort,
                )?;
                times(&product, &scales.rows)
            })
        })?;
        // The Krylov operator is D^-1 A with the per-coordinate divisors D:
        // A^-1 z solves it for z / D, and A^-T z is its transpose's
        // solution for z, divided by D.
        let mut missed = None;
        let inverse_norm = estimate_one_norm(size, &mut |x, transpose| {
            let rhs: Vec<_> = (0..size)
                .map(|i| {
                    if transpose {
                        x[i] / scales.columns[i]
                    } else {
                        x[i] / (scales.rows[i] * divisors[i])
                    }
                })
                .collect();
            let outcome = self.bordered_gmres(
                evaluation, frequency, phase, blocks, divisors, &rhs, transpose, abort,
            )?;
            if !outcome.converged {
                // Stop the estimate; the caller decides another way.
                missed = Some(outcome.relative_residual);
                return Err(uncertified(
                    "a condition-estimate solve missed its tolerance",
                ));
            }
            let solution = real(&outcome.solution)?;
            Ok((0..size)
                .map(|i| {
                    if transpose {
                        solution[i] / (divisors[i] * scales.rows[i])
                    } else {
                        solution[i] / scales.columns[i]
                    }
                })
                .collect())
        });
        match inverse_norm {
            Ok(inverse_norm) => refuse_singular(norm, inverse_norm, uncertified).map(|()| None),
            Err(_) if missed.is_some() => Ok(missed),
            Err(error) => Err(error),
        }
    }

    /// Whether the bordered sparse factor fits the result-value budget
    /// beside the workspace, and this machine can reserve it.
    fn bordered_direct_fits(
        &self,
        evaluation: &Evaluation,
        size: usize,
        abort: &dyn AbortSignal,
    ) -> Result<bool, Error> {
        match self.reserve_bordered_direct(evaluation, size, abort) {
            Ok(()) => Ok(true),
            Err(Error::ResourceLimit(_) | Error::Allocation { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}
