//! Newton refinement of a pencil's computed roots against the pencil itself.
//!
//! The generalized eigensolve is backward stable in norm: it returns the
//! exact roots of a pencil within a rounding of `‖G‖` and `‖C‖`. An MNA
//! pencil spans many decades (a 1e-15 F capacitance beside a 1 S
//! conductance), so a perturbation that small relative to the norm is large
//! relative to the entries a root depends on, and a root can come back
//! wrong in its fifth digit. On C5's LDO the right-half-plane zero pair moved
//! 1.8e-5 of its magnitude when the operating point moved 1e-13 V, while
//! the AC response it shapes moved 3e-9.
//!
//! Newton's method on `det(G + sC)` reads the pencil through an LU
//! factorization of `G + sC` itself, whose rounding is relative to the
//! entries it combines, so a refined root is as accurate as the pencil's
//! own entries allow. `d/ds ln det(G + sC) = tr((G + sC)⁻¹ C)`, so each step
//! is one factorization and one solve per row of `C` that holds a value.
//!
//! A refinement is kept only when its steps contracted and it stayed nearer
//! its starting root than any other root; otherwise the computed root
//! stands. Check zeros component by component and scale before division.
//! Squaring the magnitude of an LU multiplier can underflow even when
//! its contribution to a later pivot is significant.

use super::{Matrix, PoleZeroAnalyzer};
use crate::Complex64;
use crate::numerics::DenseScalar;

/// Newton steps a refinement may take. From a root the eigensolve placed to
/// within its backward error, Newton converges quadratically and reaches
/// the rounding floor in two or three.
const MAX_NEWTON_STEPS: usize = 8;

impl PoleZeroAnalyzer {
    /// Refine each root of `det(G + sC)` in `roots` in place. A conjugate
    /// pair is refined once and stays an exact conjugate pair; a real root
    /// stays real.
    pub(in crate::analysis::pole_zero) fn polish_pencil_roots(
        g: &Matrix,
        c: &Matrix,
        roots: &mut [Complex64],
    ) {
        let n = g.rows;
        if n == 0 || roots.is_empty() || g.dims() != c.dims() || c.rows != n {
            return;
        }
        // The rows of C that hold a value, with their entries: the trace of
        // M⁻¹C needs the columns of M⁻¹ at those rows only.
        let c_rows: Vec<(usize, Vec<(usize, f64)>)> = (0..n)
            .filter_map(|row| {
                let entries: Vec<(usize, f64)> = (0..n)
                    .filter_map(|col| {
                        let value = c.get(row, col);
                        (value != 0.0).then_some((col, value))
                    })
                    .collect();
                (!entries.is_empty()).then_some((row, entries))
            })
            .collect();
        if c_rows.is_empty() {
            return;
        }
        let starts = roots.to_vec();
        let mut pencil = PencilLu::new(n);
        for index in 0..starts.len() {
            let start = starts[index];
            // Newton cannot improve a root already at the origin by a
            // relative correction. Roundoff in a singular DC factorization
            // can otherwise move an exact zero far from the origin.
            if start == Complex64::ZERO || !start.re.is_finite() || !start.im.is_finite() {
                continue;
            }
            let partner = if start.im == 0.0 {
                None
            } else {
                starts
                    .iter()
                    .enumerate()
                    .position(|(other, root)| other != index && *root == start.conj())
            };
            // A pair is refined from its upper member.
            if start.im < 0.0 && partner.is_some() {
                continue;
            }
            let separation = starts
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, root)| (root - start).norm())
                .fold(f64::INFINITY, f64::min);
            let Some(refined) = pencil.newton(g, c, &c_rows, start, separation) else {
                continue;
            };
            roots[index] = refined;
            if let Some(partner) = partner {
                roots[partner] = refined.conj();
            }
        }
    }
}

#[cfg(feature = "veriloga")]
impl PoleZeroAnalyzer {
    /// Measure the full pencil rather than normalizing by DC or infinity.
    /// A strictly proper high-pass transfer can have zero gain at both.
    pub(crate) fn study_reference(
        &self,
        config: &super::PoleZeroConfig,
        result: &super::PoleZeroResult,
        method: super::PzMethod,
        sites: &[super::PzSite],
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Option<super::PzReference>, super::PoleZeroAnalysisError> {
        use super::{
            PoleZeroAnalysisError, PzMethod, PzOperator, PzReference, ensure_pole_zero_not_aborted,
        };
        use std::f64::consts::TAU;
        ensure_pole_zero_not_aborted(abort)?;
        let (max_hz, period) = match method {
            PzMethod::DelayPade {
                max_frequency_hz, ..
            } => (max_frequency_hz, None),
            PzMethod::Sampled { max_frequency_hz } => {
                let Some(PzOperator::Sampled { period_s, .. }) = sites.first().map(|s| s.operator)
                else {
                    return Err(PoleZeroAnalysisError::TransferExtraction(
                        "missing sampled reference clock",
                    ));
                };
                (max_frequency_hz, Some(period_s))
            }
        };
        let invalid = || PoleZeroAnalysisError::TransferExtraction("invalid study reference port");
        let (input, output) = self.build_port_vectors(config).ok_or_else(invalid)?;
        let voltage;
        let (model, drive, weights) = if config.input_is_current {
            (self, input, output)
        } else {
            let (system, drive, weights) = self
                .build_voltage_input_transfer_system(config, &output)
                .ok_or_else(invalid)?;
            voltage = system;
            (&voltage, drive, weights)
        };
        // Reuse one factorization workspace. Avoid poles and zeros, including
        // a notch at the first candidate. All roots are still in pencil
        // coordinates here. The caller shifts sampled roots to z afterwards.
        let mut pencil = PencilLu::new(model.num_nodes);
        for fraction in [0.5, 0.75, 0.25, 0.875, 0.375, 0.625, 0.125, 1.0] {
            ensure_pole_zero_not_aborted(abort)?;
            let frequency_hz = max_hz * fraction;
            let arg = if let Some(period) = period {
                let theta = TAU * (frequency_hz * period);
                Complex64::new(-2.0 * (theta * 0.5).sin().powi(2), theta.sin())
            } else {
                Complex64::new(0.0, TAU * frequency_hz)
            };
            if !arg.is_finite()
                || arg.im == 0.0
                || result.poles.iter().chain(&result.zeros).any(|root| {
                    (arg - root).norm() <= f64::EPSILON.sqrt() * arg.norm().max(root.norm())
                })
                || pencil
                    .factor(&model.g_matrix, &model.c_matrix, arg)
                    .is_err()
            {
                continue;
            }
            ensure_pole_zero_not_aborted(abort)?;
            for (rhs, &row) in pencil.column.iter_mut().zip(&pencil.pivots) {
                *rhs = Complex64::new(drive[row], 0.0);
            }
            pencil.solve_permuted();
            // Reject an ill-resolved solve even if the observed entry
            // happens to be finite. Check each original, unpermuted row.
            let tolerance = Self::qualification_tolerance(model.num_nodes);
            let resolved = drive.iter().enumerate().all(|(i, &rhs)| {
                let mut residual = Complex64::new(-rhs, 0.0);
                let mut scale = rhs.abs();
                for (j, &x) in pencil.column.iter().enumerate() {
                    let term = (model.g_matrix.get(i, j) + arg * model.c_matrix.get(i, j)) * x;
                    residual += term;
                    scale += term.norm();
                }
                scale.is_finite() && residual.norm() <= tolerance * scale
            });
            if !resolved {
                continue;
            }
            let gain = weights
                .iter()
                .zip(&pencil.column)
                .map(|(weight, x)| *weight * x)
                .sum::<Complex64>();
            if gain.is_finite() && gain != Complex64::default() {
                return Ok(Some(PzReference { frequency_hz, gain }));
            }
        }
        ensure_pole_zero_not_aborted(abort)?;
        if config.compute_zeros
            && config.compute_poles
            && ![result.dc_gain, result.hf_gain]
                .into_iter()
                .flatten()
                .any(|v| v != 0.0)
        {
            return Err(PoleZeroAnalysisError::TransferExtraction(
                "no finite nonzero transfer reference in study band",
            ));
        }
        Ok(None)
    }
}

/// `G + sC` and its LU factors with partial pivoting, row-major.
struct PencilLu {
    n: usize,
    lu: Vec<Complex64>,
    pivots: Vec<usize>,
    column: Vec<Complex64>,
}

#[derive(Debug)]
enum FactorError {
    ZeroPivot,
    Unrepresentable,
}

impl PencilLu {
    fn new(n: usize) -> Self {
        Self {
            n,
            lu: vec![Complex64::new(0.0, 0.0); n * n],
            pivots: vec![0; n],
            column: vec![Complex64::new(0.0, 0.0); n],
        }
    }

    /// Newton's method on `det(G + sC)` from `start`. `None` keeps the
    /// computed root: the steps did not contract, or they carried the
    /// iterate a quarter of the way to the nearest other root.
    fn newton(
        &mut self,
        g: &Matrix,
        c: &Matrix,
        c_rows: &[(usize, Vec<(usize, f64)>)],
        start: Complex64,
        separation: f64,
    ) -> Option<Complex64> {
        let real = start.im == 0.0;
        let mut root = start;
        let mut previous_step_size = f64::INFINITY;
        let mut contracted = false;
        for _ in 0..MAX_NEWTON_STEPS {
            match self.factor(g, c, root) {
                Ok(()) => {}
                Err(FactorError::ZeroPivot) => return Some(root),
                // An unrepresentable factor is no evidence for a root.
                // Keep the qualified eigenvalue from before refinement.
                Err(FactorError::Unrepresentable) => return None,
            }
            let trace = self.trace_inverse_times(c_rows);
            if trace == Complex64::ZERO || !trace.re.is_finite() || !trace.im.is_finite() {
                return None;
            }
            let mut step = -Complex64::ONE.quotient(trace);
            if real {
                step.im = 0.0;
            }
            let step_size = step.norm();
            if !step_size.is_finite() {
                return None;
            }
            if step_size >= 0.5 * previous_step_size {
                // The steps stopped contracting: the iterate sits at the
                // rounding floor of the determinant.
                return contracted.then_some(root);
            }
            contracted |= previous_step_size.is_finite();
            root += step;
            if 4.0 * (root - start).norm() > separation {
                return None;
            }
            if step_size <= 4.0 * f64::EPSILON * root.norm() {
                return Some(root);
            }
            previous_step_size = step_size;
        }
        None
    }

    /// Factor the shifted pencil with partial pivoting.
    fn factor(&mut self, g: &Matrix, c: &Matrix, s: Complex64) -> Result<(), FactorError> {
        let n = self.n;
        for row in 0..n {
            for col in 0..n {
                self.lu[row * n + col] = Complex64::new(g.get(row, col), 0.0) + s * c.get(row, col);
            }
        }
        for (index, pivot) in self.pivots.iter_mut().enumerate() {
            *pivot = index;
        }
        for k in 0..n {
            let mut best = k;
            let mut best_norm = self.lu[k * n + k].norm();
            for row in k + 1..n {
                let candidate = self.lu[row * n + k].norm();
                if candidate > best_norm {
                    best = row;
                    best_norm = candidate;
                }
            }
            if best_norm == 0.0 {
                return Err(FactorError::ZeroPivot);
            }
            if !best_norm.is_finite() {
                return Err(FactorError::Unrepresentable);
            }
            if best != k {
                for col in 0..n {
                    self.lu.swap(k * n + col, best * n + col);
                }
                self.pivots.swap(k, best);
            }
            let pivot = self.lu[k * n + k];
            for row in k + 1..n {
                let entry = self.lu[row * n + k];
                if entry == Complex64::ZERO {
                    continue;
                }
                let factor = entry.quotient(pivot);
                self.lu[row * n + k] = factor;
                if !factor.is_finite() || factor == Complex64::ZERO {
                    return Err(FactorError::Unrepresentable);
                }
                let (upper_rows, lower_rows) = self.lu.split_at_mut(row * n);
                let pivot_row = &upper_rows[k * n + k + 1..(k + 1) * n];
                for (target, upper) in lower_rows[k + 1..n].iter_mut().zip(pivot_row) {
                    if *upper != Complex64::ZERO {
                        *target -= factor * upper;
                    }
                }
            }
        }
        Ok(())
    }

    /// Solve with the factored pencil and a row-permuted right side.
    fn solve_permuted(&mut self) {
        let n = self.n;
        for i in 0..n {
            let mut sum = self.column[i];
            for (lower, solved) in self.lu[i * n..i * n + i].iter().zip(&self.column[..i]) {
                if *lower != Complex64::ZERO {
                    sum -= lower * solved;
                }
            }
            self.column[i] = sum;
        }
        for i in (0..n).rev() {
            let mut sum = self.column[i];
            let upper_row = &self.lu[i * n + i + 1..(i + 1) * n];
            for (upper, solved) in upper_row.iter().zip(&self.column[i + 1..]) {
                if *upper != Complex64::ZERO {
                    sum -= upper * solved;
                }
            }
            self.column[i] = sum.quotient(self.lu[i * n + i]);
        }
    }

    /// `tr((G + sC)⁻¹ C)` from the factors: `Σ_j Σ_i (M⁻¹)_ij C_ji`, one
    /// solve for each row `j` of C that holds a value.
    fn trace_inverse_times(&mut self, c_rows: &[(usize, Vec<(usize, f64)>)]) -> Complex64 {
        let mut trace = Complex64::new(0.0, 0.0);
        for (row, entries) in c_rows {
            // Column `row` of M⁻¹: solve M x = e_row through P, L and U.
            for (index, value) in self.column.iter_mut().enumerate() {
                *value = Complex64::new(if self.pivots[index] == *row { 1.0 } else { 0.0 }, 0.0);
            }
            self.solve_permuted();
            for (col, value) in entries {
                trace += self.column[*col] * *value;
            }
        }
        trace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A two-section RC ladder driven from a source resistor, scaled so its
    /// node conductances span ten decades, with known poles.
    fn ladder(scale: f64) -> (Matrix, Matrix, [Complex64; 2]) {
        // Node 1: g1 to ground, g2 to node 2, c1 to ground; node 2: g2 to
        // node 1, c2 to ground. Row 2 is scaled by `scale`, as a large stamp
        // on one row of an MNA system scales it.
        let (g1, g2, c1, c2) = (1.0, 1e-3, 1e-12, 1e-9);
        let g = Matrix::from_dense(vec![vec![g1 + g2, -g2], vec![-g2 * scale, g2 * scale]]);
        let c = Matrix::from_dense(vec![vec![c1, 0.0], vec![0.0, c2 * scale]]);
        // det(G + sC) = c1 c2 s² + (c1 g2 + c2 (g1 + g2)) s + g1 g2, whose
        // roots are q/a and k/q with q = -(b + √(b² - 4ak))/2, free of the
        // cancellation the textbook form suffers on a root this small.
        let (a, b, k) = (c1 * c2, c1 * g2 + c2 * (g1 + g2), g1 * g2);
        let q = -0.5 * (b + (b * b - 4.0 * a * k).sqrt());
        let poles = [Complex64::new(k / q, 0.0), Complex64::new(q / a, 0.0)];
        (g, c, poles)
    }

    #[test]
    fn a_small_multiplier_can_make_an_order_one_change_to_a_pivot() {
        // L21 = 2^-601 is nonzero even though its square rounds to zero.
        // The off-diagonal product is one and the determinant is three.
        let large = 2_f64.powi(600);
        let g = Matrix::from_dense(vec![vec![2.0, large], vec![large.recip(), 2.0]]);
        let mut lu = PencilLu::new(2);
        lu.factor(&g, &Matrix::identity(2), Complex64::ZERO)
            .unwrap();
        lu.column[1] = Complex64::ONE;
        lu.solve_permuted();
        assert_eq!(lu.column[1].re, 2.0 / 3.0);
        assert_eq!(lu.column[0].re, -large / 3.0);
    }

    #[test]
    fn a_perturbed_root_is_refined_to_the_pencils_own() {
        let (g, c, exact) = ladder(1e8);
        let mut roots = exact.map(|root| root * (1.0 + 3e-6));
        PoleZeroAnalyzer::polish_pencil_roots(&g, &c, &mut roots);
        for (refined, exact) in roots.iter().zip(exact) {
            assert!(
                (refined - exact).norm() <= 1e-12 * exact.norm(),
                "refined {refined} against {exact}"
            );
            assert_eq!(refined.im, 0.0, "a real root stays real");
        }
    }

    #[test]
    fn a_conjugate_pair_is_refined_once_and_stays_conjugate() {
        // s² + 2ζω s + ω²: G + sC with C = I and G the companion matrix.
        let (omega, zeta) = (5.9e5_f64, 0.11);
        let g = Matrix::from_dense(vec![
            vec![0.0, -1.0],
            vec![omega * omega, 2.0 * zeta * omega],
        ]);
        let c = Matrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
        let exact = Complex64::new(-zeta * omega, omega * (1.0 - zeta * zeta).sqrt());
        let mut roots = [exact * (1.0 + 2e-5), (exact * (1.0 + 2e-5)).conj()];
        PoleZeroAnalyzer::polish_pencil_roots(&g, &c, &mut roots);
        assert!(
            (roots[0] - exact).norm() <= 1e-12 * exact.norm(),
            "{} against {exact}",
            roots[0]
        );
        assert_eq!(roots[1], roots[0].conj());
    }

    #[test]
    fn a_root_that_would_reach_another_is_left_as_computed() {
        let (g, c, exact) = ladder(1.0);
        // Start the slow pole most of the way to the fast one: Newton would
        // leave its basin, so the computed value stands.
        let far = exact[0] + (exact[1] - exact[0]) * 0.6;
        let mut roots = [far, exact[1]];
        PoleZeroAnalyzer::polish_pencil_roots(&g, &c, &mut roots);
        assert_eq!(roots[0], far);
    }
}
