//! The nonsingularity certificate of an offset's phase-bordered Krylov
//! operator [A q; p 0]: the translated operator bordered by the phase-rate
//! column q and the phase row p. The QPAC operator certificate's rule.
use super::super::certificate::{Scales, certify_factored, estimate_one_norm, refuse_singular};
use super::super::linear::Blocks;
use super::*;

fn uncertified(reason: &str) -> Error {
    Error::Numerical(format!(
        "autonomous QP response could not certify a nonsingular phase border: {reason}"
    ))
}

impl Linearization {
    /// A compatible forcing, including zero, does not prove that the only
    /// free mode is phase. The bordered operator and its conjugate transpose
    /// are this linearization's two orientations, and either is refused
    /// when the forward bordered operator is singular or singular to working
    /// precision. It does not depend on the drive, so an offset is
    /// certified once.
    ///
    /// A 1-norm condition estimate from a handful of preconditioned Krylov
    /// solves decides. When one of its solves misses the authored linear
    /// tolerance the estimate cannot decide, and the bordered sparse factor
    /// does if it fits the budget: a missed tolerance alone never refuses an
    /// operator the factor accepts. `divisors`, `scales` and `blocks` are
    /// this orientation's Krylov operator S^-1 A and its preconditioner.
    #[expect(
        clippy::too_many_arguments,
        reason = "independent bordered operator, scaling and preconditioner inputs"
    )]
    pub(super) fn certify_phase_border(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        divisors: &[Value],
        scales: &[Value],
        blocks: &mut Blocks,
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        let Some(equilibration) = self.phase_scales(frequencies, linear, rate, abort)? else {
            return Err(uncertified(
                "an equation or a coordinate holds no entry; look for a floating node or a source loop",
            ));
        };
        let Some(residual) = self.certify_phase_with_estimate(
            frequencies,
            linear,
            rate,
            divisors,
            scales,
            blocks,
            &equilibration,
            abort,
        )?
        else {
            return Ok(());
        };
        let size = rate.len() + 1;
        let factor = if !self.phase_direct_fits(linear, size, abort)? {
            "its sparse factor does not fit the result-value budget"
        } else if certify_factored(
            size,
            self.oriented(Orientation::Forward, |work| {
                work.phase_entries(frequencies, linear, rate, abort)
            })?,
            &equilibration,
            &uncertified,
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

    /// The translated operator's two-sided scales, bordered. Columns first,
    /// as there: the rate column's bound is its largest entry, and each
    /// equation also bounds its rate entry over it; the phase row is scaled
    /// by its largest entry over the scaled coordinates. `None` when an
    /// equation or a coordinate holds no entry, the border's included.
    fn phase_scales(
        &self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Scales>, Error> {
        let Some(Scales {
            mut rows,
            mut columns,
        }) = self.two_sided_scales(frequencies, linear, abort)?
        else {
            return Ok(None);
        };
        let dual = &self.phase.as_ref().expect("prepared phase tangent").dual;
        let bound = rate
            .iter()
            .fold(0.0_f64, |largest, value| largest.max(value.norm()));
        if bound == 0.0 {
            return Ok(None);
        }
        let overflow = || Error::Numerical("autonomous phase border scale overflowed".into());
        if !bound.is_finite() {
            return Err(overflow());
        }
        for (row, value) in rows.iter_mut().zip(rate) {
            *row = row.min(bound / value.norm());
        }
        columns.push(1.0 / bound);
        let row = dual
            .iter()
            .zip(&columns)
            .fold(0.0_f64, |largest, (value, column)| {
                largest.max(value.norm() * column)
            });
        if row == 0.0 {
            return Ok(None);
        }
        if !row.is_finite() {
            return Err(overflow());
        }
        rows.push(1.0 / row);
        Ok(Some(Scales { rows, columns }))
    }

    /// Estimate both 1-norms of the equilibrated bordered operator R A C
    /// without forming a column: products with A and its conjugate
    /// transpose, then preconditioned Krylov solves with each, every one
    /// held to the authored linear tolerance. `Some` with the relative
    /// residual a solve stopped at when the estimate cannot decide.
    #[expect(
        clippy::too_many_arguments,
        reason = "independent bordered operator, scaling and preconditioner inputs"
    )]
    fn certify_phase_with_estimate(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        divisors: &[Value],
        scales: &[Value],
        blocks: &mut Blocks,
        equilibration: &Scales,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, Error> {
        let size = rate.len() + 1;
        let times = |values: &[Complex64], scales: &[Value]| -> Vec<Complex64> {
            values.iter().zip(scales).map(|(v, s)| v * s).collect()
        };
        let orientation = |adjoint: bool| {
            if adjoint {
                Orientation::Adjoint
            } else {
                Orientation::Forward
            }
        };
        // (R A C) x = R A (C x); its conjugate transpose is C A^H R.
        let norm = estimate_one_norm(size, &mut |x, adjoint| {
            let (input, output) = if adjoint {
                (&equilibration.rows, &equilibration.columns)
            } else {
                (&equilibration.columns, &equilibration.rows)
            };
            let product = self.oriented(orientation(adjoint), |work| {
                work.phase_action(frequencies, linear, rate, &times(x, input), abort)
            })?;
            Ok(times(&product, output))
        })?;
        // The Krylov operator of either orientation is S^-1 A with its own
        // scales S and block preconditioner; this one's are given.
        let own = self.orientation;
        let other = if own == Orientation::Forward {
            Orientation::Adjoint
        } else {
            Orientation::Forward
        };
        let (mut other_blocks, (other_divisors, other_scales)) = self.oriented(other, |work| {
            Ok::<_, Error>((
                Blocks::build(work, frequencies, linear, abort)?,
                work.phase_scaling(frequencies, linear, rate, abort)?,
            ))
        })?;
        let mut missed = None;
        let inverse_norm = estimate_one_norm(size, &mut |x, adjoint| {
            // (R A C)^-1 x = C^-1 A^-1 (R^-1 x); its conjugate transpose is
            // R^-1 A^-H C^-1.
            let (input, output) = if adjoint {
                (&equilibration.columns, &equilibration.rows)
            } else {
                (&equilibration.rows, &equilibration.columns)
            };
            let (blocks, divisors, scales) = if orientation(adjoint) == own {
                (&mut *blocks, divisors, scales)
            } else {
                (&mut other_blocks, &other_divisors[..], &other_scales[..])
            };
            let rhs: Vec<_> = x
                .iter()
                .enumerate()
                .map(|(i, value)| *value / (input[i] * scales[i]))
                .collect();
            let outcome = self.oriented(orientation(adjoint), |work| {
                work.phase_gmres(
                    frequencies,
                    linear,
                    rate,
                    scales,
                    divisors,
                    blocks,
                    &rhs,
                    abort,
                )
            })?;
            if !outcome.converged {
                // Stop the estimate; the caller decides another way.
                missed = Some(outcome.relative_residual);
                return Err(uncertified(
                    "a condition-estimate solve missed its tolerance",
                ));
            }
            Ok(outcome
                .solution
                .iter()
                .zip(output)
                .map(|(value, scale)| *value / scale)
                .collect())
        });
        match inverse_norm {
            Ok(inverse_norm) => refuse_singular(norm, inverse_norm, &uncertified).map(|()| None),
            Err(_) if missed.is_some() => Ok(missed),
            Err(error) => Err(error),
        }
    }

    /// Whether the bordered sparse factor fits the result-value budget
    /// beside the workspace, and this machine can reserve it.
    fn phase_direct_fits(
        &self,
        linear: &[Vec<LinearEntry>],
        size: usize,
        abort: &dyn AbortSignal,
    ) -> Result<bool, Error> {
        match self
            .structural_nonzeros(linear, abort)
            .and_then(|nonzeros| self.reserve_direct(nonzeros.saturating_add(2 * size)))
        {
            Ok(()) => Ok(true),
            Err(Error::ResourceLimit(_) | Error::Allocation { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}
