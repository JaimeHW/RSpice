//! The nonsingularity certificate of an offset's Krylov operator: a 1-norm
//! condition estimate of the two-sided equilibrated operator from a handful
//! of products and Krylov solves, and its sparse factor when an estimate
//! solve misses its tolerance.
use super::linear::{Blocks, matrix};
use super::*;
use crate::solver::SolverError;
use std::collections::BTreeMap;

/// `(x, adjoint)` to A x, or to A^H x.
type Product<'a> = dyn FnMut(&[Complex64], bool) -> Result<Vec<Complex64>, Error> + 'a;

/// Higham's 1-norm estimator in complex arithmetic, as LAPACK's ZLACN2 runs
/// it (Higham, ACM TOMS 14, 1988): a lower bound on ||A||_1 from a handful
/// of products with A and its conjugate transpose, with no column formed.
pub(super) fn estimate_one_norm(size: usize, apply: &mut Product<'_>) -> Result<Value, Error> {
    const ITERATIONS: usize = 5;
    let norm = |values: &[Complex64]| values.iter().map(|value| value.norm()).sum::<Value>();
    // The complex sign: every entry scaled to unit modulus.
    let signs = |values: &[Complex64]| -> Vec<Complex64> {
        values
            .iter()
            .map(|value| {
                let modulus = value.norm();
                if modulus > Value::MIN_POSITIVE {
                    *value / modulus
                } else {
                    Complex64::ONE
                }
            })
            .collect()
    };
    let largest = |values: &[Complex64]| {
        values
            .iter()
            .enumerate()
            .fold((0, -1.0), |best, (index, value)| {
                if value.norm() > best.1 {
                    (index, value.norm())
                } else {
                    best
                }
            })
            .0
    };
    let product = apply(&vec![Complex64::new(1.0 / size as Value, 0.0); size], false)?;
    if size == 1 {
        return Ok(product[0].norm());
    }
    let mut estimate = norm(&product);
    let mut column = largest(&apply(&signs(&product), true)?);
    let mut unit = vec![Complex64::ZERO; size];
    for _ in 1..ITERATIONS {
        unit[column] = Complex64::ONE;
        let product = apply(&unit, false)?;
        unit[column] = Complex64::ZERO;
        let previous = estimate;
        estimate = estimate.max(norm(&product));
        if estimate <= previous {
            break;
        }
        let gradient = apply(&signs(&product), true)?;
        let last = column;
        column = largest(&gradient);
        if gradient[last].norm() >= gradient[column].norm() {
            break;
        }
    }
    // The alternating vector catches matrices whose growth the sign
    // iteration cannot see.
    let alternating: Vec<_> = (0..size)
        .map(|index| {
            let magnitude = 1.0 + index as Value / (size - 1) as Value;
            let signed = if index % 2 == 0 {
                magnitude
            } else {
                -magnitude
            };
            Complex64::new(signed, 0.0)
        })
        .collect();
    let product = apply(&alternating, false)?;
    Ok(estimate.max(2.0 * norm(&product) / (3 * size) as Value))
}

/// Equation and coordinate multipliers R and C, one per complex coordinate:
/// the certificate judges R A C for the forward operator A.
pub(super) struct Scales {
    pub rows: Vec<Value>,
    pub columns: Vec<Value>,
}

/// LAPACK's test for a matrix singular to working precision: a reciprocal
/// 1-norm condition number below the machine epsilon. `uncertified` names
/// the operator refused.
pub(super) fn refuse_singular(
    norm: Value,
    inverse_norm: Value,
    uncertified: &dyn Fn(&str) -> Error,
) -> Result<(), Error> {
    let condition = norm * inverse_norm;
    if norm <= 0.0 || !condition.is_finite() || condition * Value::EPSILON >= 1.0 {
        return Err(uncertified(&format!(
            "its estimated condition number is {condition:.3e}, past what double precision resolves; look for a floating node or a source loop"
        )));
    }
    Ok(())
}

/// Factor an operator's equilibrated `entries` once. A zero pivot refuses
/// it; its exact 1-norm and a factored estimate of its inverse's decide the
/// rest. `false` when the factor loses accuracy and cannot decide.
pub(super) fn certify_factored(
    size: usize,
    mut entries: Vec<LinearEntry>,
    scales: &Scales,
    uncertified: &dyn Fn(&str) -> Error,
    abort: &dyn AbortSignal,
) -> Result<bool, Error> {
    let mut columns = vec![0.0_f64; size];
    for (row, column, value) in &mut entries {
        *value *= scales.rows[*row] * scales.columns[*column];
        columns[*column] += value.norm();
    }
    let norm = columns.into_iter().fold(0.0, Value::max);
    let mut matrix = matrix(size, &entries)?;
    drop(entries);
    let mut transposed = Vec::new();
    let inverse_norm = estimate_one_norm(size, &mut |x, adjoint| {
        check_abort(abort)?;
        if !adjoint {
            return Ok(matrix.solve(x)?);
        }
        // A^H y = x is A^T conj(y) = conj(x).
        let conjugate: Vec<_> = x.iter().map(|value| value.conj()).collect();
        matrix.solve_transpose_into(&conjugate, &mut transposed)?;
        Ok(transposed.iter().map(|value| value.conj()).collect())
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

impl Linearization {
    fn uncertified(&self, reason: &str) -> Error {
        let analysis = if self.orientation == Orientation::Adjoint {
            "QPXF"
        } else {
            "QPAC"
        };
        Error::Numerical(format!(
            "{analysis} could not certify a nonsingular translated operator: {reason}"
        ))
    }

    /// Run `body` with this linearization in `orientation`, and restore its
    /// own orientation whatever `body` returns.
    pub(super) fn oriented<T>(
        &mut self,
        orientation: Orientation,
        body: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let own = std::mem::replace(&mut self.orientation, orientation);
        let result = body(self);
        self.orientation = own;
        result
    }

    /// A compatible right-hand side, including zero, does not prove an
    /// offset's operator invertible. The operator and its conjugate
    /// transpose are this linearization's two orientations, and either is
    /// refused when the forward operator is singular or singular to working
    /// precision.
    ///
    /// A 1-norm condition estimate from a handful of Krylov solves decides.
    /// When one of its solves misses the authored linear tolerance the
    /// estimate cannot decide, and the sparse factor does if it fits the
    /// budget: a missed tolerance alone never refuses an operator the
    /// factor accepts.
    pub(super) fn certify_translated(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        divisors: &[Value],
        blocks: &mut Blocks,
        config: &QuasiPeriodicAcConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        let Some(scales) = self.two_sided_scales(frequencies, linear, abort)? else {
            return Err(self.uncertified(
                "an equation or a coordinate holds no entry; look for a floating node or a source loop",
            ));
        };
        let Some(residual) = self.certify_with_estimate(
            frequencies,
            linear,
            divisors,
            blocks,
            &scales,
            config,
            abort,
        )?
        else {
            return Ok(());
        };
        let factor = if !self.direct_fits(linear, abort)? {
            "its sparse factor does not fit the result-value budget"
        } else if self.certify_with_factor(frequencies, linear, &scales, abort)? {
            return Ok(());
        } else {
            "its sparse factor lost accuracy"
        };
        Err(self.uncertified(&format!(
            "a Krylov solve for its condition estimate stopped at relative residual {residual:e} and {factor}; increase restart vectors or cycles, or use the direct solver"
        )))
    }

    /// Row and column multipliers, one per complex coordinate, that
    /// equilibrate the forward operator on both sides before its condition
    /// is judged, as LAPACK equilibrates before its estimate: a condition
    /// number is not invariant under scaling, and an integral's equations
    /// grow with the tone frequency.
    ///
    /// No column is formed. Every entry of a pair is bounded by its largest
    /// summed conductance plus the output tone's omega times its largest
    /// summed capacitance over the orbit; a varying pair couples every tone
    /// pair of its coordinates, a stationary pair or linear entry only equal
    /// tones. Columns first: a nested integral's row maximum would otherwise
    /// hide the node voltage it sets. `None` when an equation or coordinate
    /// holds no entry at all.
    pub(super) fn two_sided_scales(
        &self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Scales>, Error> {
        let entries = self.grid.len();
        let omega: Vec<Value> = frequencies
            .iter()
            .map(|f| std::f64::consts::TAU * f.abs())
            .collect();
        let reach = omega.iter().copied().fold(0.0, Value::max);
        let mut index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for sample in &self.derivatives {
            for &(row, col, _) in sample.conductance.iter().chain(&sample.capacitance) {
                let next = index.len();
                index.entry((row, col)).or_insert(next);
            }
        }
        // Per pair: largest summed conductance and capacitance over the
        // orbit; the stationary slots of a pair add to its bounds.
        let varying = index.len();
        let mut bounds = vec![(0.0_f64, 0.0_f64); varying];
        let mut sums = vec![(0.0_f64, 0.0_f64); varying];
        for (time, sample) in self.derivatives.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            sums.fill((0.0, 0.0));
            for &(row, col, value) in &sample.conductance {
                sums[index[&(row, col)]].0 += value.abs();
            }
            for &(row, col, value) in &sample.capacitance {
                sums[index[&(row, col)]].1 += value.abs();
            }
            for (bound, sum) in bounds.iter_mut().zip(&sums) {
                bound.0 = bound.0.max(sum.0);
                bound.1 = bound.1.max(sum.1);
            }
        }
        for (charge, terms) in [
            (false, &self.stationary.conductance),
            (true, &self.stationary.capacitance),
        ] {
            for &(row, col, value) in terms {
                let next = index.len();
                let slot = *index.entry((row, col)).or_insert(next);
                if slot == bounds.len() {
                    bounds.push((0.0, 0.0));
                }
                if charge {
                    bounds[slot].1 += value.abs();
                } else {
                    bounds[slot].0 += value.abs();
                }
            }
        }
        let pairs: Vec<_> = index
            .into_iter()
            .map(|(pair, slot)| (pair, bounds[slot], slot < varying))
            .collect();
        let tones = self.unknowns * entries;
        let mut columns = vec![0.0_f64; tones];
        for &((_, col), (g, c), varies) in &pairs {
            for (l, &w) in omega.iter().enumerate() {
                let bound = &mut columns[col * entries + l];
                *bound = bound.max(g + if varies { reach } else { w } * c);
            }
        }
        for (l, matrix) in linear.iter().enumerate() {
            check_abort(abort)?;
            for &(_, col, value) in matrix {
                let bound = &mut columns[col * entries + l];
                *bound = bound.max(value.norm());
            }
        }
        if columns.contains(&0.0) {
            return Ok(None);
        }
        let mut rows = vec![0.0_f64; tones];
        for &((row, col), (g, c), varies) in &pairs {
            // A varying pair reaches every tone of its column coordinate.
            let smallest = columns[col * entries..(col + 1) * entries]
                .iter()
                .fold(Value::INFINITY, |least, bound| least.min(*bound));
            for (k, &w) in omega.iter().enumerate() {
                let column = if varies {
                    smallest
                } else {
                    columns[col * entries + k]
                };
                let bound = &mut rows[row * entries + k];
                *bound = bound.max((g + w * c) / column);
            }
        }
        for (k, matrix) in linear.iter().enumerate() {
            check_abort(abort)?;
            for &(row, col, value) in matrix {
                let bound = &mut rows[row * entries + k];
                *bound = bound.max(value.norm() / columns[col * entries + k]);
            }
        }
        if rows.contains(&0.0) {
            return Ok(None);
        }
        if columns.iter().chain(&rows).any(|bound| !bound.is_finite()) {
            return Err(Error::Numerical(
                "QP small-signal operator scale overflowed".into(),
            ));
        }
        let invert = |bounds: Vec<Value>| -> Vec<Value> {
            bounds.into_iter().map(|bound| 1.0 / bound).collect()
        };
        Ok(Some(Scales {
            rows: invert(rows),
            columns: invert(columns),
        }))
    }

    /// Estimate both 1-norms of the equilibrated operator R A C without
    /// forming a column: products with A and its conjugate transpose, then
    /// Krylov solves with each, every one held to the authored linear
    /// tolerance. A singular operator leaves some right-hand side outside
    /// its range and that solve stalls, but so can a nonsingular one GMRES
    /// converges on too slowly: `Some` with the relative residual a solve
    /// stopped at when the estimate cannot decide.
    #[expect(
        clippy::too_many_arguments,
        reason = "numerical API keeps independent circuit, spectral, scaling and resource inputs explicit"
    )]
    fn certify_with_estimate(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        divisors: &[Value],
        blocks: &mut Blocks,
        scales: &Scales,
        config: &QuasiPeriodicAcConfig,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, Error> {
        let size = self.unknowns * self.grid.len();
        let entries = self.grid.len();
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
                (&scales.rows, &scales.columns)
            } else {
                (&scales.columns, &scales.rows)
            };
            let product = self.oriented(orientation(adjoint), |work| {
                work.apply(frequencies, linear, &times(x, input), abort)
            })?;
            Ok(times(&product, output))
        })?;
        // The Krylov operator of either orientation is D^-1 A with its own
        // equation divisors D and block preconditioner; this one's are given.
        let own = self.orientation;
        let other = if own == Orientation::Forward {
            Orientation::Adjoint
        } else {
            Orientation::Forward
        };
        let (mut other_blocks, other_divisors) = self.oriented(other, |work| {
            Ok::<_, Error>((
                Blocks::build(work, frequencies, linear, abort)?,
                work.equation_divisors(frequencies, linear, abort)?,
            ))
        })?;
        let mut missed = None;
        let inverse_norm = estimate_one_norm(size, &mut |x, adjoint| {
            // (R A C)^-1 x = C^-1 A^-1 (R^-1 x); its conjugate transpose is
            // R^-1 A^-H C^-1.
            let (input, output) = if adjoint {
                (&scales.columns, &scales.rows)
            } else {
                (&scales.rows, &scales.columns)
            };
            let (blocks, divisors) = if orientation(adjoint) == own {
                (&mut *blocks, divisors)
            } else {
                (&mut other_blocks, &other_divisors[..])
            };
            let rhs: Vec<_> = x
                .iter()
                .enumerate()
                .map(|(i, value)| *value / (input[i] * divisors[i / entries]))
                .collect();
            let outcome = self.oriented(orientation(adjoint), |work| {
                work.gmres(frequencies, linear, divisors, &rhs, blocks, config, abort)
            })?;
            if !outcome.converged {
                // Stop the estimate; the caller decides another way.
                missed = Some(outcome.relative_residual);
                return Err(self.uncertified("a condition-estimate solve missed its tolerance"));
            }
            Ok(outcome
                .solution
                .iter()
                .zip(output)
                .map(|(value, scale)| *value / scale)
                .collect())
        });
        match inverse_norm {
            Ok(inverse_norm) => {
                refuse_singular(norm, inverse_norm, &|reason| self.uncertified(reason))
                    .map(|()| None)
            }
            Err(_) if missed.is_some() => Ok(missed),
            Err(error) => Err(error),
        }
    }

    /// Whether the forward operator's sparse factor fits the result-value
    /// budget beside the workspace, and this machine can reserve it.
    fn direct_fits(
        &self,
        linear: &[Vec<LinearEntry>],
        abort: &dyn AbortSignal,
    ) -> Result<bool, Error> {
        match self
            .structural_nonzeros(linear, abort)
            .and_then(|nonzeros| self.reserve_direct(nonzeros))
        {
            Ok(()) => Ok(true),
            Err(Error::ResourceLimit(_) | Error::Allocation { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Assemble and factor the equilibrated forward operator once, and let
    /// its factor decide.
    fn certify_with_factor(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        scales: &Scales,
        abort: &dyn AbortSignal,
    ) -> Result<bool, Error> {
        let entries = self.oriented(Orientation::Forward, |work| {
            work.assemble(frequencies, linear, abort)
        })?;
        certify_factored(
            self.unknowns * self.grid.len(),
            entries,
            scales,
            &|reason| self.uncertified(reason),
            abort,
        )
    }
}
