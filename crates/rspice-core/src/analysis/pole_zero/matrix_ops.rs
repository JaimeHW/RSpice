//! Ordinary eigenproblems left after descriptor reduction.
use super::*;
use crate::numerics::exact_constraints::{
    ExactElimination, ExactRow, coefficient_ratio, integer_coefficient,
};
use faer::linalg::solvers::Eigen;
use num_bigint::{BigInt, Sign};

/// QR controls error relative to the matrix norm. Inspect modes below
/// this fraction of the balanced scale in better resolved coordinates.
/// Every block must still return exactly one root per row.
const BAND: Value = 1e-5;

fn failed(problem: &'static str) -> PoleZeroAnalysisError {
    PoleZeroAnalysisError::EigenvalueFailure { problem }
}

struct Original<'a> {
    matrix: &'a Matrix,
    scale: Value,
    norm: Value,
}

struct Balanced {
    matrix: Matrix,
    powers: Vec<i32>,
    scale: Value,
    norm: Value,
    eigen: Eigen<Value>,
}

impl Balanced {
    fn solve(
        analyzer: &PoleZeroAnalyzer,
        matrix: &Matrix,
        prior: &[i32],
        abort: &dyn AbortSignal,
    ) -> Result<Self, PoleZeroAnalysisError> {
        let (matrix, scale, mut powers) =
            analyzer.balance_state_matrix(matrix, abort, !prior.is_empty())?;
        for (power, k) in powers.iter_mut().zip(prior) {
            *power += k;
        }
        let norm = PoleZeroAnalyzer::matrix_frobenius_norm(&matrix, 1.);
        ensure_pole_zero_not_aborted(abort)?;
        let dense = Mat::from_fn(matrix.rows, matrix.cols, |i, j| matrix.get(i, j));
        let eigen = Eigen::new_from_real(dense.as_ref()).map_err(|_| failed("state-space"))?;
        ensure_pole_zero_not_aborted(abort)?;
        Ok(Self {
            matrix,
            powers,
            scale,
            norm,
            eigen,
        })
    }

    fn value(&self, index: usize) -> Complex64 {
        *self.eigen.S().column_vector().get(index)
    }

    /// Qualify both coordinate systems. Undoing a large change of units
    /// can magnify roundoff in tiny components of a vector. Multiplying
    /// by the working matrix preserves an eigenspace and can restore
    /// those components. Accept only a vector satisfying both residuals.
    fn qualify(
        &self,
        original: &Original<'_>,
        index: usize,
        root: Complex64,
        abort: &dyn AbortSignal,
    ) -> Result<Value, PoleZeroAnalysisError> {
        let n = self.matrix.rows;
        let mut u: Vec<_> = (0..n).map(|i| self.eigen.U()[(i, index)]).collect();
        let mut x = vec![Complex64::ZERO; n];
        let mut error = Value::INFINITY;
        for attempt in 0..=n.min(8) {
            ensure_pole_zero_not_aborted(abort)?;
            if attempt > 0 {
                for (entry, row) in x.iter_mut().zip(&self.matrix.data) {
                    *entry = row.iter().zip(&u).map(|(&a, &v)| a * v).sum();
                }
                let length = x.iter().map(|v| v.norm()).fold(0., Value::max);
                if !length.is_finite() || length == 0. {
                    break;
                }
                for (v, &t) in u.iter_mut().zip(&x) {
                    *v = t / length;
                }
            }
            let first = eigenpair_error(&self.matrix, 1., self.norm, self.value(index), &u);
            x.copy_from_slice(&u);
            unbalance(&mut x, &self.powers);
            let second = eigenpair_error(
                original.matrix,
                original.scale,
                original.norm,
                root / original.scale,
                &x,
            );
            error = error.min(first.max(second));
            if error <= PoleZeroAnalyzer::qualification_tolerance(n) {
                break;
            }
        }
        if error > PoleZeroAnalyzer::APPROXIMATE_BACKWARD_ERROR_LIMIT {
            return Err(PoleZeroAnalysisError::NumericalQualification {
                problem: "state-space",
                index,
                backward_error: error,
                maximum: PoleZeroAnalyzer::APPROXIMATE_BACKWARD_ERROR_LIMIT,
            });
        }
        Ok(error)
    }
}

fn unbalance(vector: &mut [Complex64], powers: &[i32]) {
    // Renormalize the vector by a common exponent. D need not fit in f64.
    let offset = vector
        .iter()
        .zip(powers)
        .filter_map(|(u, &k)| {
            let m = u.re.abs().max(u.im.abs());
            (m > 0.).then(|| libm::ilogb(m) + k)
        })
        .max()
        .unwrap_or(0);
    for (u, &power) in vector.iter_mut().zip(powers) {
        u.re = libm::scalbn(u.re, power - offset);
        u.im = libm::scalbn(u.im, power - offset);
    }
}

/// Check a normalized right eigenvector in either coordinate system.
/// Scaling A and lambda together keeps the residual finite.
fn eigenpair_error(
    matrix: &Matrix,
    scale: Value,
    norm: Value,
    lambda: Complex64,
    vector: &[Complex64],
) -> Value {
    let mut residual: Value = 0.;
    let mut length: Value = 0.;
    for (row, &component) in matrix.data.iter().zip(vector) {
        let mut product = Complex64::default();
        for (&a, &u) in row.iter().zip(vector) {
            product += u * (a / scale);
        }
        length = length.hypot(component.norm());
        residual = residual.hypot((product - lambda * component).norm());
    }
    if length == 0. || !residual.is_finite() {
        return Value::INFINITY;
    }
    residual / (norm * length)
}

impl PoleZeroAnalyzer {
    /// Form b (s I - A)⁻¹ in the balanced coordinates. A tiny shift can disappear completely
    /// if subtracted from a large diagonal in binary64. Eliminate the
    /// original coefficients and shift exactly before rounding entries
    /// of this auxiliary matrix. A missing pivot means s is a pole.
    fn resolvent(
        &self,
        a: &Matrix,
        shift: Value,
        b: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Matrix>, PoleZeroAnalysisError> {
        let n = a.rows;
        let mut equations = ExactElimination::new(n, self.limits)?;
        equations
            .reserve_retained_words(n.saturating_mul(n.saturating_mul(8).saturating_add(64)))?;
        let coefficient = |v| integer_coefficient(v).ok_or_else(|| failed("resolvent coefficient"));
        let diagonal = coefficient(shift)?;
        let rhs = coefficient(b)?;
        for (i, values) in a.data.iter().enumerate() {
            ensure_pole_zero_not_aborted(abort)?;
            let mut row = ExactRow::default();
            equations.check_cost(160)?;
            row.values.insert(i, rhs.clone());
            for (j, &v) in values.iter().enumerate() {
                if v == 0. && i != j {
                    continue;
                }
                equations.check_cost(row.words().saturating_add(160))?;
                let mut entry = coefficient(v)?;
                if i == j {
                    entry -= &diagonal;
                }
                if entry.sign() != Sign::NoSign {
                    row.nodes.insert(j, entry);
                }
            }
            if equations.admit(row, 0, abort)?.is_some() {
                return Ok(None);
            }
        }
        let mut inverse = Matrix::zeros(n, n);
        for i in 0..n {
            ensure_pole_zero_not_aborted(abort)?;
            let mut row = ExactRow {
                query: BigInt::from(1),
                ..Default::default()
            };
            row.nodes.insert(i, BigInt::from(-1));
            equations.reduce(&mut row, abort)?;
            equations.check_cost(row.words().saturating_mul(8).saturating_add(160))?;
            for (j, value) in row.values {
                // An off-diagonal of a shifted inverse can be smaller
                // than the least subnormal. Permit rounding it to zero
                // only here. The original matrix still qualifies each root.
                let x = coefficient_ratio(&value, &row.query)
                    .or_else(|| (value.bits() < row.query.bits()).then_some(0.))
                    .ok_or_else(|| failed("resolvent scaling"))?;
                inverse.set(i, j, -x);
            }
        }
        Ok(Some(inverse))
    }

    /// A zero root makes the unshifted resolvent singular. Infinite
    /// chains of the reversed pencil count its algebraic multiplicity.
    /// Its finite part also gives a lower bound for the first nonzero
    /// magnitude, via the maximum absolute row sum.
    fn origin_modes(
        &self,
        a: &Matrix,
        scale: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(usize, Value), PoleZeroAnalysisError> {
        let mut g = Matrix::zeros(a.rows, a.rows);
        for i in 0..a.rows {
            g.set(i, i, -scale);
        }
        let reversed = crate::numerics::exact_constraints::finite::finite_dynamics(
            &g.data,
            &a.data,
            self.limits,
            abort,
            false,
        )?;
        let zeros = a.rows - reversed.order();
        let bound = reversed
            .into_matrix()
            .iter()
            .map(|row| row.iter().map(|v| v.abs()).sum::<Value>())
            .fold(0., Value::max);
        Ok((zeros, scale / bound))
    }

    /// Large eigenvalues of the reciprocal system recover slow modes.
    /// Where the two ends of the spectrum leave unresolved modes in
    /// between, move the shift across the gap. Sorting by mapped radius
    /// selects each ordinal once, preserving multiplicities.
    fn slow_modes(
        &self,
        original: &Original<'_>,
        powers: &[i32],
        scale: Value,
        roots: &mut [Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Value, PoleZeroAnalysisError> {
        // Restore D⁻¹ A D without normalizing by a rounded division.
        // The balancing steps were individually reversible. Use these
        // coordinates for the singular pencil as well as each inverse.
        let mut a = original.matrix.clone();
        for (i, row) in a.data.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = libm::scalbn(*v, powers[j] - powers[i]);
            }
        }
        // Leave exponent headroom for the reciprocal of a subnormal
        // mode, without changing the conditioning of the eigenproblem.
        let reciprocal_scale = libm::scalbn(scale, -128).max(Value::from_bits(1));
        let mut error = 0_f64;
        let mut first = 0;
        let mut shift = 0.;
        let upper = scale * BAND;
        while first < roots.len() {
            ensure_pole_zero_not_aborted(abort)?;
            let mut b = if shift == 0. { reciprocal_scale } else { shift };
            let mut inverse = self.resolvent(&a, shift, b, abort)?;
            // Positive real modes are allowed. If one equals a shift,
            // choose a distinct nearby shift and keep the band overlap.
            if shift != 0. && inverse.is_none() {
                shift *= 0.5;
                if shift == 0. {
                    return Err(failed("singular pole shift"));
                }
                b = shift;
                inverse = self.resolvent(&a, shift, b, abort)?;
            }
            let Some(inverse) = inverse else {
                if shift != 0. {
                    return Err(failed("singular pole shift"));
                }
                let (zeros, bound) = self.origin_modes(&a, reciprocal_scale, abort)?;
                if zeros == 0 || zeros > roots.len() {
                    return Err(failed("origin multiplicity"));
                }
                roots[..zeros].fill(Complex64::ZERO);
                first = zeros;
                if first == roots.len() {
                    break;
                }
                // Stay clear of a positive pole attaining the bound.
                shift = (bound * 0.125).min(upper);
                if !shift.is_finite() || shift <= 0. {
                    return Err(failed("origin scaling"));
                }
                continue;
            };
            let solved = Balanced::solve(self, &inverse, powers, abort)?;
            drop(inverse);
            // Keep the common exponent separate until after dividing by
            // the eigenvalue. b / scale alone can be subnormal or zero.
            let (bm, be) = libm::frexp(b);
            let (sm, se) = libm::frexp(solved.scale);
            let distance = |r: Value| libm::scalbn((bm / sm) / r, be - se);
            let mut mapped = Vec::with_capacity(a.rows);
            for i in 0..a.rows {
                let v = solved.value(i);
                if !v.is_finite() {
                    return Err(failed("resolvent spectrum"));
                }
                let r = v.norm();
                let root = if r == 0. {
                    Complex64::new(Value::INFINITY, 0.)
                } else {
                    shift - (v.conj() / r) * distance(r)
                };
                mapped.push((root, i));
            }
            mapped.sort_by(|x, y| x.0.norm().total_cmp(&y.0.norm()));
            let end = if shift == 0. {
                distance(BAND)
            } else {
                shift / BAND
            };
            for &(root, index) in &mapped[first..roots.len()] {
                let radius = root.norm();
                if radius > end {
                    break;
                }
                if !radius.is_finite()
                    || radius == 0.
                    || radius > upper * 2.
                    || (shift != 0. && radius < shift * BAND * 0.5)
                {
                    return Err(failed("resolvent band"));
                }
                error = error.max(solved.qualify(original, index, root, abort)?);
                roots[first] = root;
                first += 1;
            }
            if first == roots.len() {
                if first < a.rows
                    && mapped[first - 1].0.im != 0.
                    && mapped[first - 1].0.conj() == mapped[first].0
                {
                    return Err(failed("resolvent conjugate boundary"));
                }
                break;
            }
            // Every new shift is at least 1/BAND times the previous
            // one. Progress is bounded by the binary64 exponent range.
            let next = (end / BAND).min(end.sqrt() * upper.sqrt());
            if end >= upper || !next.is_finite() || next <= shift {
                return Err(failed("resolvent coverage"));
            }
            shift = next;
        }
        Ok(error)
    }

    pub(in crate::analysis::pole_zero) fn eigenvalues_from_matrix(
        &self,
        matrix: &Matrix,
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        if matrix.rows == 0 || matrix.rows != matrix.cols {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "state matrix must be non-empty and square".to_string(),
            ));
        }
        let blocks = Self::diagonal_blocks(matrix, abort)?;
        let mut roots = Vec::with_capacity(matrix.rows);
        let mut certificate = SpectrumCertificate::exact(matrix.rows, 0).unwrap();
        for indices in blocks {
            ensure_pole_zero_not_aborted(abort)?;
            if indices.len() == 1 {
                roots.push(Complex64::new(matrix.get(indices[0], indices[0]), 0.));
                continue;
            }
            if indices.len() == matrix.rows {
                return self.block_spectrum(matrix, abort);
            }
            let mut block = Matrix::zeros(indices.len(), indices.len());
            for (i, &r) in indices.iter().enumerate() {
                for (j, &c) in indices.iter().enumerate() {
                    block.set(i, j, matrix.get(r, c));
                }
            }
            let spectrum = self.block_spectrum(&block, abort)?;
            certificate.max_backward_error = certificate
                .max_backward_error
                .max(spectrum.evidence.certificate().unwrap().max_backward_error);
            roots.extend(spectrum.finite);
        }
        ComputedSpectrum::from_certificate(roots, certificate)
    }

    fn block_spectrum(
        &self,
        matrix: &Matrix,
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        if matrix.rows == 2 {
            let roots = factors::second_order_poles(matrix).ok_or(
                PoleZeroAnalysisError::EigenvalueFailure {
                    problem: "second-order state-space",
                },
            )?;
            return ComputedSpectrum::exact(roots, 2, 0);
        }
        let solved = Balanced::solve(self, matrix, &[], abort)?;
        let source_scale = self.matrix_eigen_scale(matrix);
        let original = Original {
            matrix,
            scale: source_scale,
            norm: Self::matrix_frobenius_norm(matrix, source_scale),
        };
        let mut roots = Vec::with_capacity(matrix.rows);
        let mut max_error = 0_f64;
        for index in 0..matrix.rows {
            let value = solved.value(index);
            if !value.is_finite() {
                return Err(PoleZeroAnalysisError::NonFiniteEigenvalue {
                    problem: "state-space",
                    index,
                });
            }
            if value.norm() < BAND {
                continue;
            }
            let root = value * solved.scale;
            if !root.is_finite() || root == Complex64::ZERO {
                return Err(failed("state-space root scaling"));
            }
            max_error = max_error.max(solved.qualify(&original, index, root, abort)?);
            roots.push(root);
        }
        if roots.len() < matrix.rows {
            let (scale, powers) = (solved.scale, solved.powers);
            drop(solved.eigen);
            drop(solved.matrix);
            let first = roots.len();
            roots.resize(matrix.rows, Complex64::ZERO);
            max_error = max_error.max(self.slow_modes(
                &original,
                &powers,
                scale,
                &mut roots[first..],
                abort,
            )?);
        }
        let certificate = SpectrumCertificate::new(
            matrix.rows,
            0,
            max_error,
            Self::qualification_tolerance(matrix.rows),
        )
        .ok_or_else(|| failed("state-space qualification"))?;
        ComputedSpectrum::from_certificate(roots, certificate)
    }
}
