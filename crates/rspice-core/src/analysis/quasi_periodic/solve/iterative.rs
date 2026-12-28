//! Matrix-free Newton corrections with a nonsingularity certificate.
use super::evaluation::Evaluation;
use super::preconditioner::FrequencyBlocks;
use super::*;
use crate::analysis::quasi_periodic::check_abort;
use crate::numerics::krylov::{GmresError, GmresOutcome, try_gmres_with_abort};
use crate::solver::{SolverError, StaticMatrix};
use std::collections::BTreeMap;

/// Equation and coordinate multipliers R and C, one per real coordinate:
/// the certificate judges R J C.
pub(super) struct Scales {
    pub rows: Vec<Value>,
    pub columns: Vec<Value>,
}

/// `(x, transpose)` to A x, or to A^T x.
pub(super) type Product<'a> = dyn FnMut(&[Value], bool) -> Result<Vec<Value>, Error> + 'a;

/// Higham's 1-norm estimator, as LAPACK's xLACN2 runs it (Higham, ACM TOMS
/// 14, 1988): a lower bound on ||A||_1 from a handful of products, with no
/// column of A formed.
pub(super) fn estimate_one_norm(size: usize, apply: &mut Product<'_>) -> Result<Value, Error> {
    const ITERATIONS: usize = 5;
    let norm = |values: &[Value]| values.iter().map(|value| value.abs()).sum::<Value>();
    let signs = |values: &[Value]| -> Vec<Value> {
        values
            .iter()
            .map(|value| if *value >= 0.0 { 1.0 } else { -1.0 })
            .collect()
    };
    let largest = |values: &[Value]| {
        values
            .iter()
            .enumerate()
            .fold((0, -1.0), |best, (index, value)| {
                if value.abs() > best.1 {
                    (index, value.abs())
                } else {
                    best
                }
            })
            .0
    };
    let product = apply(&vec![1.0 / size as Value; size], false)?;
    if size == 1 {
        return Ok(product[0].abs());
    }
    let mut estimate = norm(&product);
    let mut sign = signs(&product);
    let mut column = largest(&apply(&sign, true)?);
    let mut unit = vec![0.0; size];
    for _ in 1..ITERATIONS {
        unit[column] = 1.0;
        let product = apply(&unit, false)?;
        unit[column] = 0.0;
        let previous = estimate;
        estimate = estimate.max(norm(&product));
        let next = signs(&product);
        // A repeated sign vector has converged; no growth is cycling.
        if next == sign || estimate <= previous {
            break;
        }
        sign = next;
        let gradient = apply(&sign, true)?;
        let last = column;
        column = largest(&gradient);
        if gradient[last].abs() >= gradient[column].abs() {
            break;
        }
    }
    // The alternating vector catches matrices whose growth the sign
    // iteration cannot see.
    let alternating: Vec<_> = (0..size)
        .map(|index| {
            let magnitude = 1.0 + index as Value / (size - 1) as Value;
            if index % 2 == 0 {
                magnitude
            } else {
                -magnitude
            }
        })
        .collect();
    let product = apply(&alternating, false)?;
    Ok(estimate.max(2.0 * norm(&product) / (3 * size) as Value))
}

fn uncertified(reason: &str) -> Error {
    Error::Numerical(format!(
        "QPSS could not certify a nonsingular coupled Jacobian: {reason}"
    ))
}

/// LAPACK's test for a matrix singular to working precision: a reciprocal
/// 1-norm condition number below the machine epsilon. `uncertified` names
/// the operator refused.
pub(super) fn refuse_singular(
    norm: Value,
    inverse_norm: Value,
    uncertified: fn(&str) -> Error,
) -> Result<(), Error> {
    let condition = norm * inverse_norm;
    if norm <= 0.0 || !condition.is_finite() || condition * Value::EPSILON >= 1.0 {
        return Err(uncertified(&format!(
            "its estimated condition number is {condition:.3e}, past what double precision resolves; look for a floating node or a source loop"
        )));
    }
    Ok(())
}

/// Factor an operator's equilibrated `triplets` once. A zero pivot refuses
/// it; an exact 1-norm and a factored estimate of its inverse's decide the
/// rest. `false` when the factor loses accuracy and cannot decide.
pub(super) fn certify_factored(
    size: usize,
    mut triplets: Vec<JacobianEntry>,
    scales: &Scales,
    uncertified: fn(&str) -> Error,
    abort: &dyn AbortSignal,
) -> Result<bool, Error> {
    let mut columns = vec![0.0_f64; size];
    for (row, column, value) in &mut triplets {
        *value *= scales.rows[*row] * scales.columns[*column];
        columns[*column] += value.abs();
    }
    let norm = columns.into_iter().fold(0.0, Value::max);
    let mut matrix = StaticMatrix::from_triplets(size, size, &triplets)?;
    drop(triplets);
    let inverse_norm = estimate_one_norm(size, &mut |x, transpose| {
        check_abort(abort)?;
        Ok(if transpose {
            matrix.solve_transpose(x)?
        } else {
            matrix.solve(x)?
        })
    });
    match inverse_norm {
        Ok(inverse_norm) => refuse_singular(norm, inverse_norm, uncertified).map(|()| true),
        Err(Error::LinearSolve(SolverError::SingularMatrix)) => Err(uncertified(
            "its sparse factorization meets a zero pivot; look for a floating node or a source loop",
        )),
        Err(Error::LinearSolve(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn real(values: &[Complex64]) -> Result<Vec<Value>, Error> {
    if values
        .iter()
        .any(|value| !value.re.is_finite() || value.im != 0.0)
    {
        return Err(Error::Numerical(
            "QPSS real-coordinate Krylov vector became complex or non-finite".into(),
        ));
    }
    Ok(values.iter().map(|value| value.re).collect())
}

/// Whether a Newton correction's GMRES solve is good enough to step along.
/// Inexact Newton: a solve that stopped short of the linear tolerance still
/// gives a step when it reached the square root of that tolerance, half the
/// digits asked for. The step search takes the step only if the merit falls,
/// and Newton's own residual test, never this solve's, decides convergence,
/// so the converged orbit is as accurate either way. A solve that stalls on
/// its double-precision floor just above the tolerance (a capacitor-clock
/// lattice stopped at 1.07e-10 against 1e-10 on one platform) no longer ends
/// the analysis; one that missed by more digits than that still does.
pub(super) fn correction_is_usable(outcome: &GmresOutcome, relative_tolerance: f64) -> bool {
    outcome.converged || outcome.relative_residual <= relative_tolerance.sqrt()
}

pub(super) fn complex(values: Vec<Value>) -> Vec<Complex64> {
    values
        .into_iter()
        .map(|value| Complex64::new(value, 0.0))
        .collect()
}

impl Workspace<'_> {
    /// Fixed equation scaling keeps inverse-column qualification independent
    /// of the units of a behavioral integral. Physical Newton acceptance is
    /// still measured by evaluate(), with the user's original tolerances.
    pub(super) fn equation_divisors(
        &self,
        evaluation: &Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let mut divisors = vec![1.0_f64; self.unknowns];
        let omega = self
            .grid
            .frequencies_hz()
            .iter()
            .map(|f| f.abs())
            .fold(0.0, Value::max)
            * std::f64::consts::TAU;
        for sample in &evaluation.jacobian {
            check_abort(abort)?;
            for (terms, weight) in [(&sample.conductance, 1.0), (&sample.capacitance, omega)] {
                for &(row, _, value) in terms {
                    let magnitude = value.abs() * weight;
                    if !magnitude.is_finite() {
                        return Err(Error::Numerical("QPSS equation scale overflowed".into()));
                    }
                    divisors[row] = divisors[row].max(magnitude);
                }
            }
        }
        for entries in &self.linear {
            check_abort(abort)?;
            for &(row, _, value) in entries {
                let magnitude = value.norm();
                if !magnitude.is_finite() {
                    return Err(Error::Numerical("QPSS equation scale overflowed".into()));
                }
                divisors[row] = divisors[row].max(magnitude);
            }
        }
        for (row, _, _, value) in &evaluation.origin {
            divisors[*row] = divisors[*row].max(value.norm());
        }
        Ok(divisors)
    }

    fn equilibrated_action(
        &mut self,
        evaluation: &Evaluation,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let mut result = self.jacobian_action(evaluation, direction, abort)?;
        for (row, values) in result.chunks_exact_mut(self.grid.len()).enumerate() {
            for value in values {
                *value /= divisors[row];
            }
        }
        Ok(result)
    }

    /// The transpose of [`Self::equilibrated_action`]: the equation scaling
    /// divides the direction before the transposed Jacobian.
    fn equilibrated_transpose_action(
        &mut self,
        evaluation: &Evaluation,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let mut scaled = direction.to_vec();
        for (row, values) in scaled.chunks_exact_mut(self.grid.len()).enumerate() {
            for value in values {
                *value /= divisors[row];
            }
        }
        self.jacobian_transpose_action(evaluation, &scaled, abort)
    }

    /// GMRES on the equilibrated Jacobian, or on its transpose with the
    /// transposed block preconditioner.
    fn iterative_candidate(
        &mut self,
        evaluation: &Evaluation,
        blocks: &mut FrequencyBlocks,
        divisors: &[Value],
        rhs: &[Value],
        transpose: bool,
        abort: &dyn AbortSignal,
    ) -> Result<GmresOutcome, Error> {
        let settings = self.config.linear.clone();
        let rhs = complex(rhs.to_vec());
        try_gmres_with_abort(
            &mut |value| {
                let value = real(value)?;
                if transpose {
                    self.equilibrated_transpose_action(evaluation, &value, divisors, abort)
                } else {
                    self.equilibrated_action(evaluation, &value, divisors, abort)
                }
                .map(complex)
            },
            &mut |value| {
                let value = real(value)?;
                if transpose {
                    blocks.apply_transpose(&value, divisors, abort)
                } else {
                    blocks.apply(&value, divisors, abort)
                }
                .map(complex)
            },
            &rhs,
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

    /// The converged orbit must be an isolated solution: a zero residual on
    /// a floating or unexcited circuit leaves a null direction undetermined
    /// and is not a qualified solution. The direct backend proves this with
    /// the factorization it solves through; here the coupled Jacobian is
    /// refused when it is singular or singular to working precision.
    ///
    /// Constant derivatives make the factored frequency blocks the whole
    /// Jacobian. Otherwise a 1-norm condition estimate from a handful of
    /// Krylov solves decides. When one of its solves misses the authored
    /// linear tolerance the estimate cannot decide, and the sparse factor
    /// does if it fits the budget: a missed tolerance alone never refuses an
    /// operator the factor accepts.
    fn certify_iterative_inverse(
        &mut self,
        evaluation: &Evaluation,
        blocks: &mut FrequencyBlocks,
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        if blocks.exact {
            return Ok(());
        }
        let Some(scales) = self.two_sided_scales(evaluation, abort)? else {
            return Err(uncertified(
                "an equation or a coordinate holds no entry; look for a floating node or a source loop",
            ));
        };
        let Some(residual) =
            self.certify_with_estimate(evaluation, blocks, divisors, &scales, abort)?
        else {
            return Ok(());
        };
        let factor = if !self.direct_fits(evaluation, abort)? {
            "its sparse factor does not fit the result-value budget"
        } else if certify_factored(
            self.unknowns * self.grid.len(),
            self.jacobian_triplets(evaluation, abort)?,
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

    /// Column and row multipliers, one per real coordinate, that equilibrate
    /// the Jacobian on both sides before its condition is judged, as LAPACK
    /// equilibrates before its estimate. A condition number is not invariant
    /// under scaling: a behavioral integral's equations grow with the tone
    /// frequency, and the DC row of a nested integral scaled with its
    /// highest harmonic reads as (omega)^2 times too ill-conditioned.
    ///
    /// No column is formed. Every projected entry of a pair is bounded by
    /// its largest conductance plus the row tone's omega times its largest
    /// capacitance over the orbit; a varying pair couples every tone pair of
    /// its coordinates, a constant pair or linear entry only equal tones.
    /// `None` when an equation or coordinate holds no entry at all.
    pub(super) fn two_sided_scales(
        &self,
        evaluation: &Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Scales>, Error> {
        let entries = self.grid.len();
        let dc = entries / 2;
        let omega: Vec<Value> = self
            .grid
            .frequencies_hz()
            .iter()
            .map(|f| std::f64::consts::TAU * f.abs())
            .collect();
        let (constant_g, constant_c) = super::operator::constant_slots(evaluation, abort)?;
        let mut index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for sample in &evaluation.jacobian {
            for &(row, col, _) in sample.conductance.iter().chain(&sample.capacitance) {
                let next = index.len();
                index.entry((row, col)).or_insert(next);
            }
        }
        // Per pair: largest summed conductance, largest summed capacitance,
        // and whether any slot varies over the orbit.
        let mut bounds = vec![(0.0_f64, 0.0_f64, false); index.len()];
        let mut sums = vec![(0.0_f64, 0.0_f64); index.len()];
        for (time, sample) in evaluation.jacobian.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            sums.fill((0.0, 0.0));
            for (charge, terms, fixed) in [
                (false, &sample.conductance, &constant_g),
                (true, &sample.capacitance, &constant_c),
            ] {
                for (slot, &(row, col, value)) in terms.iter().enumerate() {
                    let pair = index[&(row, col)];
                    if charge {
                        sums[pair].1 += value.abs();
                    } else {
                        sums[pair].0 += value.abs();
                    }
                    bounds[pair].2 |= fixed.get(slot) != Some(&true);
                }
            }
            for (bound, sum) in bounds.iter_mut().zip(&sums) {
                bound.0 = bound.0.max(sum.0);
                bound.1 = bound.1.max(sum.1);
            }
        }
        let pairs: Vec<_> = index
            .into_iter()
            .map(|(pair, slot)| (pair, bounds[slot]))
            .collect();
        let tones = self.unknowns * entries;
        let empty = |bounds: &[Value]| {
            (0..self.unknowns).any(|unknown| {
                bounds[unknown * entries + dc..(unknown + 1) * entries].contains(&0.0)
            })
        };
        // Columns first: a nested integral's row maximum, omega^2 on the
        // inner state, would otherwise hide the node voltage it sets.
        let reach = omega[dc..].iter().copied().fold(0.0, Value::max);
        let mut columns = vec![0.0_f64; tones];
        for &((_, col), (g, c, varies)) in &pairs {
            for l in dc..entries {
                let bound = &mut columns[col * entries + l];
                *bound = bound.max(g + if varies { reach } else { omega[l] } * c);
            }
        }
        for k in dc..entries {
            check_abort(abort)?;
            for &(_, col, value) in &self.linear[k] {
                let bound = &mut columns[col * entries + k];
                *bound = bound.max(value.norm());
            }
        }
        for &(_, col, line, value) in &evaluation.origin {
            let bound = &mut columns[col * entries + dc + line];
            *bound = bound.max(value.norm());
        }
        if empty(&columns) {
            return Ok(None);
        }
        let mut rows = vec![0.0_f64; tones];
        for &((row, col), (g, c, varies)) in &pairs {
            // A varying pair reaches every tone of its column coordinate.
            let smallest = columns[col * entries + dc..(col + 1) * entries]
                .iter()
                .fold(Value::INFINITY, |least, bound| least.min(*bound));
            for k in dc..entries {
                let column = if varies {
                    smallest
                } else {
                    columns[col * entries + k]
                };
                let bound = &mut rows[row * entries + k];
                *bound = bound.max((g + omega[k] * c) / column);
            }
        }
        for k in dc..entries {
            check_abort(abort)?;
            for &(row, col, value) in &self.linear[k] {
                let bound = &mut rows[row * entries + k];
                *bound = bound.max(value.norm() / columns[col * entries + k]);
            }
        }
        for &(row, col, line, value) in &evaluation.origin {
            let bound = &mut rows[row * entries + dc];
            *bound = bound.max(value.norm() / columns[col * entries + dc + line]);
        }
        if empty(&rows) {
            return Ok(None);
        }
        // Expand tone scales to real coordinates: DC, then the real and
        // imaginary parts of each positive tone.
        let expand = |bounds: &[Value]| -> Vec<Value> {
            (0..tones)
                .map(|coordinate| {
                    let (unknown, offset) = (coordinate / entries, coordinate % entries);
                    let k = if offset == 0 {
                        dc
                    } else {
                        dc + 1 + (offset - 1) / 2
                    };
                    1.0 / bounds[unknown * entries + k]
                })
                .collect()
        };
        Ok(Some(Scales {
            rows: expand(&rows),
            columns: expand(&columns),
        }))
    }

    /// Estimate both 1-norms of the equilibrated Jacobian R J C without
    /// forming a column: products with J and its transpose, then Krylov
    /// solves with each. Every solve must meet the authored linear
    /// tolerance, as every Newton correction of this backend did. A
    /// singular operator leaves some right-hand side outside its range and
    /// that solve stalls, but so can a nonsingular one GMRES converges on
    /// too slowly: `Some` with the relative residual a solve stopped at
    /// when the estimate cannot decide.
    fn certify_with_estimate(
        &mut self,
        evaluation: &Evaluation,
        blocks: &mut FrequencyBlocks,
        divisors: &[Value],
        scales: &Scales,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, Error> {
        let size = self.unknowns * self.grid.len();
        let entries = self.grid.len();
        let times = |a: &[Value], b: &[Value]| -> Vec<Value> {
            a.iter().zip(b).map(|(a, b)| a * b).collect()
        };
        let norm = estimate_one_norm(size, &mut |x, transpose| {
            Ok(if transpose {
                let product =
                    self.jacobian_transpose_action(evaluation, &times(x, &scales.rows), abort)?;
                times(&product, &scales.columns)
            } else {
                let product =
                    self.jacobian_action(evaluation, &times(x, &scales.columns), abort)?;
                times(&product, &scales.rows)
            })
        })?;
        // The Krylov operator is D^-1 J with the per-unknown equation
        // divisors D: J^-1 z solves it for z / D, and J^-T z is its
        // transpose's solution for z, divided by D.
        let divisor = |coordinate: usize| divisors[coordinate / entries];
        let mut missed = None;
        let inverse_norm = estimate_one_norm(size, &mut |x, transpose| {
            let rhs: Vec<_> = (0..size)
                .map(|i| {
                    if transpose {
                        x[i] / scales.columns[i]
                    } else {
                        x[i] / (scales.rows[i] * divisor(i))
                    }
                })
                .collect();
            let outcome =
                self.iterative_candidate(evaluation, blocks, divisors, &rhs, transpose, abort)?;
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
                        solution[i] / (divisor(i) * scales.rows[i])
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

    pub(super) fn iterative_correction(
        &mut self,
        evaluation: &Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let mut blocks = FrequencyBlocks::build(self, evaluation, abort)?;
        let divisors = self.equation_divisors(evaluation, abort)?;
        if evaluation.merit <= 1.0 {
            self.certify_iterative_inverse(evaluation, &mut blocks, &divisors, abort)?;
            return Ok(vec![0.0; self.unknowns * self.grid.len()]);
        }
        let mut rhs = coordinates::encode(&evaluation.residual);
        for (row, values) in rhs.chunks_exact_mut(self.grid.len()).enumerate() {
            for value in values {
                *value /= divisors[row];
            }
        }
        let outcome =
            self.iterative_candidate(evaluation, &mut blocks, &divisors, &rhs, false, abort)?;
        if !correction_is_usable(&outcome, self.config.linear.relative_tolerance) {
            return Err(Error::Numerical(format!(
                "QPSS Krylov correction did not converge after {} steps (relative residual {:e}); increase restart vectors or cycles, or use the direct solver for small systems",
                outcome.iterations, outcome.relative_residual
            )));
        }
        real(&outcome.solution)
    }
}
