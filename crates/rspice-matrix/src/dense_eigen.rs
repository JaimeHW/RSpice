//! Complete dense eigenspectra with a per-eigenpair residual qualification.
//!
//! faer's eigensolvers are generic, so they are compiled, and optimized or
//! not, in whichever crate names the scalar type. This module names it behind
//! one concrete entry point, so the Hessenberg reduction, the Schur iteration,
//! the eigenvector back substitution and the O(n³) residual qualification are
//! all compiled here. The workspace builds this package at `opt-level = 2` in
//! the development and test profiles, which an unoptimized simulator crate
//! calling faer directly would not get.
//!
//! The eigensolve uses one thread. Divided among the workers of a pool it is
//! several times slower up to an order of several hundred, and from an order
//! of about 300 its rounding would depend on how many workers there are.
//!
//! Cancellation is cooperative: `is_aborted` is polled throughout validation,
//! extraction and qualification. The eigensolve itself is one faer call that
//! cannot be interrupted and takes seconds at an order of a thousand, so a
//! long one runs on a thread of its own while the caller waits and polls. A
//! caller that stops returns at once and leaves the thread to finish the
//! solve and discard it.

use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use faer::diag::Diag;
use faer::dyn_stack::{MemBuffer, MemStack};
use faer::linalg::evd::{ComputeEigenvectors, EvdError, evd_cplx, evd_real, evd_scratch};
use faer::linalg::matmul::matmul;
use faer::{Accum, Mat, MatRef, Par};
use num_complex::Complex64;

const ABORT_POLL_STRIDE: usize = 64;

/// How many eigenpairs are qualified together, between two polls: enough for
/// a blocked product to run at its full speed, and at an order of five
/// thousand a tenth of a second.
const PAIRS_AT_ONCE: usize = 32;

/// How long a caller waits for an eigensolve before it polls again.
const STOP_POLL: Duration = Duration::from_millis(20);

/// Order from which an eigensolve has a thread of its own. A smaller one is
/// over within one [`STOP_POLL`], so there would be nothing to wait for.
const OWN_THREAD_ORDER: usize = 128;

/// Schur form used to extract a complete dense eigenspectrum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenseSchurForm {
    /// Real quasi-triangular Schur form. Real eigenvalues come back real and
    /// complex ones as exact conjugate pairs.
    Real,
    /// Complex triangular Schur form of the matrix taken as complex.
    Complex,
}

/// A complete dense eigenspectrum whose every eigenpair met the residual bound.
#[derive(Debug, Clone, PartialEq)]
pub struct QualifiedDenseEigenspectrum {
    /// Eigenvalues of the input matrix, in the eigensolver's order.
    pub eigenvalues: Vec<Complex64>,
    /// Right eigenvectors, one vector per eigenvalue, unnormalized.
    pub right_eigenvectors: Vec<Vec<Complex64>>,
    /// Largest normwise backward error among the returned eigenpairs.
    pub max_backward_error: f64,
}

/// Why a complete, residual-qualified dense eigenspectrum was not produced.
#[derive(Debug, Clone, thiserror::Error, PartialEq)]
pub enum DenseEigenspectrumError {
    /// Cooperative cancellation was requested.
    #[error("eigenspectrum computation was aborted")]
    Aborted,
    /// The matrix has no rows.
    #[error("eigenproblem matrix must be non-empty")]
    EmptyMatrix,
    /// A row's length differs from the number of rows.
    #[error(
        "eigenproblem matrix must be square: row {row} has {actual} columns, expected {expected}"
    )]
    NonSquare {
        /// Offending row.
        row: usize,
        /// Number of rows.
        expected: usize,
        /// Length of the offending row.
        actual: usize,
    },
    /// An input entry is NaN or infinite.
    #[error("eigenproblem matrix entry ({row}, {col}) is non-finite")]
    NonFiniteInput {
        /// Row of the entry.
        row: usize,
        /// Column of the entry.
        col: usize,
    },
    /// faer reported that the Schur iteration did not converge.
    #[error("faer ordinary eigenspectrum extraction failed")]
    SolverFailure,
    /// An eigenvalue is NaN or infinite.
    #[error("ordinary eigenvalue {index} is non-finite")]
    NonFiniteEigenvalue {
        /// Eigenpair index.
        index: usize,
    },
    /// An eigenvector is NaN, infinite or zero.
    #[error("ordinary right eigenvector {index} is non-finite or zero")]
    InvalidEigenvector {
        /// Eigenpair index.
        index: usize,
    },
    /// An eigenpair's normwise backward error exceeds the bound.
    #[error(
        "ordinary eigenpair {index} failed residual qualification (backward error {backward_error:.3e}, maximum {maximum:.3e})"
    )]
    NumericalQualification {
        /// First eigenpair, in eigensolver order, over the bound.
        index: usize,
        /// Its normwise backward error.
        backward_error: f64,
        /// The bound it exceeded.
        maximum: f64,
    },
}

#[inline]
fn ensure_not_aborted(is_aborted: &dyn Fn() -> bool) -> Result<(), DenseEigenspectrumError> {
    if is_aborted() {
        Err(DenseEigenspectrumError::Aborted)
    } else {
        Ok(())
    }
}

#[inline]
fn poll_periodically(
    is_aborted: &dyn Fn() -> bool,
    operation_index: usize,
) -> Result<(), DenseEigenspectrumError> {
    if operation_index.is_multiple_of(ABORT_POLL_STRIDE) {
        ensure_not_aborted(is_aborted)?;
    }
    Ok(())
}

/// The eigenvalues of a matrix, and its right eigenvectors by columns.
struct Eigen {
    values: Vec<Complex64>,
    vectors: Mat<Complex64>,
}

fn eigensolve(matrix: &Mat<f64>, form: DenseSchurForm) -> Result<Eigen, EvdError> {
    match form {
        DenseSchurForm::Real => real_eigensolve(matrix),
        DenseSchurForm::Complex => complex_eigensolve(matrix),
    }
}

fn complex_eigensolve(matrix: &Mat<f64>) -> Result<Eigen, EvdError> {
    let n = matrix.nrows();
    let matrix = Mat::from_fn(n, n, |row, col| Complex64::new(matrix[(row, col)], 0.0));
    let mut values = Diag::<Complex64>::zeros(n);
    let mut vectors = Mat::<Complex64>::zeros(n, n);
    let mut scratch = MemBuffer::new(evd_scratch::<Complex64>(
        n,
        ComputeEigenvectors::No,
        ComputeEigenvectors::Yes,
        Par::Seq,
        Default::default(),
    ));
    evd_cplx(
        matrix.as_ref(),
        values.as_mut(),
        None,
        Some(vectors.as_mut()),
        Par::Seq,
        MemStack::new(&mut scratch),
        Default::default(),
    )?;
    Ok(Eigen {
        values: (0..n).map(|k| values[k]).collect(),
        vectors,
    })
}

fn real_eigensolve(matrix: &Mat<f64>) -> Result<Eigen, EvdError> {
    let n = matrix.nrows();
    let mut re = Diag::<f64>::zeros(n);
    let mut im = Diag::<f64>::zeros(n);
    let mut packed = Mat::<f64>::zeros(n, n);
    let mut scratch = MemBuffer::new(evd_scratch::<f64>(
        n,
        ComputeEigenvectors::No,
        ComputeEigenvectors::Yes,
        Par::Seq,
        Default::default(),
    ));
    evd_real(
        matrix.as_ref(),
        re.as_mut(),
        im.as_mut(),
        None,
        Some(packed.as_mut()),
        Par::Seq,
        MemStack::new(&mut scratch),
        Default::default(),
    )?;
    // A real eigenvalue has its vector in its own column. The two of a
    // conjugate pair share their columns, the real part in the first and the
    // imaginary part in the second.
    let mut values = Vec::with_capacity(n);
    let mut vectors = Mat::<Complex64>::zeros(n, n);
    let mut col = 0;
    while col < n {
        if im[col] == 0.0 {
            values.push(Complex64::new(re[col], 0.0));
            for row in 0..n {
                vectors[(row, col)] = Complex64::new(packed[(row, col)], 0.0);
            }
            col += 1;
        } else {
            let value = Complex64::new(re[col], im[col]);
            values.extend([value, value.conj()]);
            for row in 0..n {
                let entry = Complex64::new(packed[(row, col)], packed[(row, col + 1)]);
                vectors[(row, col)] = entry;
                vectors[(row, col + 1)] = entry.conj();
            }
            col += 2;
        }
    }
    Ok(Eigen { values, vectors })
}

/// [`eigensolve`], polling `is_aborted` while it runs if it is long enough
/// for that. It runs in place where there are no threads to start, as in a
/// browser.
fn stoppable_eigensolve(
    matrix: Mat<f64>,
    form: DenseSchurForm,
    is_aborted: &dyn Fn() -> bool,
) -> Result<Eigen, DenseEigenspectrumError> {
    let matrix = Arc::new(matrix);
    let on_own_thread = if matrix.nrows() < OWN_THREAD_ORDER {
        None
    } else {
        let matrix = Arc::clone(&matrix);
        while_polling(move || eigensolve(&matrix, form), is_aborted)
    };
    on_own_thread
        .unwrap_or_else(|| Ok(eigensolve(&matrix, form)))?
        .map_err(|EvdError::NoConvergence| DenseEigenspectrumError::SolverFailure)
}

/// Run `work` on a thread of its own and poll `is_aborted` until it is done.
/// `None` if no thread can be started.
fn while_polling<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    is_aborted: &dyn Fn() -> bool,
) -> Option<Result<T, DenseEigenspectrumError>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("eigensolve".to_owned())
        .spawn(move || {
            // A caller that has stopped takes no result.
            let _ = sender.send(work());
        })
        .ok()?;
    loop {
        match receiver.recv_timeout(STOP_POLL) {
            Ok(result) => return Some(Ok(result)),
            Err(RecvTimeoutError::Timeout) => {
                if let Err(stopped) = ensure_not_aborted(is_aborted) {
                    return Some(Err(stopped));
                }
            }
            Err(RecvTimeoutError::Disconnected) => match thread.join() {
                Err(panic) => std::panic::resume_unwind(panic),
                Ok(()) => unreachable!("the thread sends its result before it ends"),
            },
        }
    }
}

/// `‖A v − λ v‖₂ / (‖A‖_F ‖v‖₂)` for each of some eigenpairs of the scaled
/// matrix, whose vectors are the columns of `vectors`.
fn backward_errors(
    matrix: &Mat<f64>,
    matrix_norm: f64,
    values: &[Complex64],
    vectors: MatRef<'_, Complex64>,
    vector_norms: &[f64],
) -> Vec<f64> {
    let n = matrix.nrows();
    let product = |part: fn(&Complex64) -> f64| {
        let factor = Mat::from_fn(n, values.len(), |row, col| part(&vectors[(row, col)]));
        let mut product = Mat::<f64>::zeros(n, values.len());
        matmul(
            product.as_mut(),
            Accum::Replace,
            matrix.as_ref(),
            factor.as_ref(),
            1.0,
            Par::Seq,
        );
        product
    };
    let (re, im) = (product(|value| value.re), product(|value| value.im));
    values
        .iter()
        .zip(vector_norms)
        .enumerate()
        .map(|(col, (&lambda, &vector_norm))| {
            let residual_norm = (0..n).fold(0.0_f64, |norm, row| {
                let product = Complex64::new(re[(row, col)], im[(row, col)]);
                norm.hypot((product - lambda * vectors[(row, col)]).norm())
            });
            let denominator = matrix_norm * vector_norm;
            if denominator > 0.0 {
                residual_norm / denominator
            } else if residual_norm == 0.0 {
                0.0
            } else {
                f64::INFINITY
            }
        })
        .collect()
}

/// Extract the complete eigenspectrum of a square real matrix and qualify
/// every eigenpair against `tolerance`.
///
/// The matrix is scaled by its largest entry magnitude before the eigensolve.
/// Each eigenpair's normwise backward error `‖A v − λ v‖₂ / (‖A‖_F ‖v‖₂)` is
/// measured on that scaled matrix in its original coordinates, and the first
/// eigenpair, in eigensolver order, over `tolerance` fails the whole spectrum.
/// The returned eigenvalues are scaled back to the input matrix.
///
/// `is_aborted` is polled throughout; a `true` returns
/// [`DenseEigenspectrumError::Aborted`].
pub fn qualified_dense_eigenspectrum(
    matrix: &[Vec<f64>],
    form: DenseSchurForm,
    tolerance: f64,
    is_aborted: &dyn Fn() -> bool,
) -> Result<QualifiedDenseEigenspectrum, DenseEigenspectrumError> {
    ensure_not_aborted(is_aborted)?;
    let n = matrix.len();
    if n == 0 {
        return Err(DenseEigenspectrumError::EmptyMatrix);
    }

    let mut max_abs = 0.0_f64;
    let mut operation_index = 0usize;
    for (row_index, row) in matrix.iter().enumerate() {
        poll_periodically(is_aborted, operation_index)?;
        if row.len() != n {
            return Err(DenseEigenspectrumError::NonSquare {
                row: row_index,
                expected: n,
                actual: row.len(),
            });
        }
        for (col_index, &value) in row.iter().enumerate() {
            poll_periodically(is_aborted, operation_index)?;
            operation_index = operation_index.wrapping_add(1);
            if !value.is_finite() {
                return Err(DenseEigenspectrumError::NonFiniteInput {
                    row: row_index,
                    col: col_index,
                });
            }
            max_abs = max_abs.max(value.abs());
        }
    }

    let scale = if max_abs > 0.0 { max_abs } else { 1.0 };
    let mut scaled = Mat::zeros(n, n);
    let mut matrix_norm = 0.0_f64;
    for row in 0..n {
        for col in 0..n {
            poll_periodically(is_aborted, operation_index)?;
            operation_index = operation_index.wrapping_add(1);
            let value = matrix[row][col] / scale;
            scaled[(row, col)] = value;
            matrix_norm = matrix_norm.hypot(value);
        }
    }

    ensure_not_aborted(is_aborted)?;
    let Eigen {
        values: spectrum,
        vectors: eigenvectors,
    } = stoppable_eigensolve(scaled.clone(), form, is_aborted)?;
    ensure_not_aborted(is_aborted)?;

    let mut vector_norms = Vec::with_capacity(n);
    for (index, value) in spectrum.iter().enumerate() {
        ensure_not_aborted(is_aborted)?;
        if !value.re.is_finite() || !value.im.is_finite() {
            return Err(DenseEigenspectrumError::NonFiniteEigenvalue { index });
        }
        let norm = eigenvectors
            .col(index)
            .iter()
            .fold(0.0_f64, |norm, component| norm.hypot(component.norm()));
        if !norm.is_finite() || norm == 0.0 {
            return Err(DenseEigenspectrumError::InvalidEigenvector { index });
        }
        vector_norms.push(norm);
    }

    let mut eigenvalues = Vec::with_capacity(n);
    let mut right_eigenvectors = Vec::with_capacity(n);
    let mut max_backward_error = 0.0_f64;
    for first in (0..n).step_by(PAIRS_AT_ONCE) {
        ensure_not_aborted(is_aborted)?;
        let pairs = first..n.min(first + PAIRS_AT_ONCE);
        let errors = backward_errors(
            &scaled,
            matrix_norm,
            &spectrum[pairs.clone()],
            eigenvectors.as_ref().subcols(first, pairs.len()),
            &vector_norms[pairs.clone()],
        );
        for (index, backward_error) in pairs.zip(errors) {
            if !backward_error.is_finite() || backward_error > tolerance {
                return Err(DenseEigenspectrumError::NumericalQualification {
                    index,
                    backward_error,
                    maximum: tolerance,
                });
            }
            let root = spectrum[index] * scale;
            if !root.re.is_finite() || !root.im.is_finite() {
                return Err(DenseEigenspectrumError::NonFiniteEigenvalue { index });
            }
            max_backward_error = max_backward_error.max(backward_error);
            eigenvalues.push(root);
            right_eigenvectors.push(eigenvectors.col(index).iter().copied().collect());
        }
    }

    ensure_not_aborted(is_aborted)?;
    Ok(QualifiedDenseEigenspectrum {
        eigenvalues,
        right_eigenvectors,
        max_backward_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEVER: &dyn Fn() -> bool = &|| false;

    fn tolerance(order: usize) -> f64 {
        128.0 * order.max(1) as f64 * f64::EPSILON
    }

    #[test]
    fn both_schur_forms_return_the_complete_real_and_complex_roots() {
        let matrix = vec![
            vec![0.0, -2.0, 0.0],
            vec![2.0, 0.0, 0.0],
            vec![0.0, 0.0, 1.0],
        ];
        for form in [DenseSchurForm::Real, DenseSchurForm::Complex] {
            let spectrum =
                qualified_dense_eigenspectrum(&matrix, form, tolerance(3), NEVER).unwrap();
            assert_eq!(spectrum.eigenvalues.len(), 3);
            assert_eq!(spectrum.right_eigenvectors.len(), 3);
            assert!(spectrum.max_backward_error <= tolerance(3));
            for (re, im) in [(1.0, 0.0), (0.0, 2.0), (0.0, -2.0)] {
                assert!(
                    spectrum
                        .eigenvalues
                        .iter()
                        .any(|value| (value.re - re).abs() < 1e-12 && (value.im - im).abs() < 1e-12),
                    "{form:?} misses {re}{im:+}i in {:?}",
                    spectrum.eigenvalues
                );
            }
        }
    }

    #[test]
    fn invalid_inputs_are_rejected_before_the_eigensolve() {
        assert_eq!(
            qualified_dense_eigenspectrum(&[], DenseSchurForm::Real, 1.0, NEVER).unwrap_err(),
            DenseEigenspectrumError::EmptyMatrix
        );
        assert_eq!(
            qualified_dense_eigenspectrum(
                &[vec![1.0, 0.0], vec![0.0]],
                DenseSchurForm::Real,
                1.0,
                NEVER
            )
            .unwrap_err(),
            DenseEigenspectrumError::NonSquare {
                row: 1,
                expected: 2,
                actual: 1
            }
        );
        assert_eq!(
            qualified_dense_eigenspectrum(&[vec![f64::NAN]], DenseSchurForm::Real, 1.0, NEVER)
                .unwrap_err(),
            DenseEigenspectrumError::NonFiniteInput { row: 0, col: 0 }
        );
    }

    #[test]
    fn cancellation_is_polled_before_any_work() {
        assert_eq!(
            qualified_dense_eigenspectrum(&[vec![1.0]], DenseSchurForm::Complex, 1.0, &|| true)
                .unwrap_err(),
            DenseEigenspectrumError::Aborted
        );
    }

    #[test]
    fn a_stop_does_not_wait_for_the_solve_to_finish() {
        let (finish, finished) = mpsc::channel::<()>();
        let stopped = while_polling(move || finished.recv(), &|| true);
        assert_eq!(stopped, Some(Err(DenseEigenspectrumError::Aborted)));
        // The work was still running.
        finish.send(()).unwrap();
    }

    #[test]
    fn a_panic_on_the_thread_reaches_the_caller() {
        let caught = std::panic::catch_unwind(|| {
            while_polling(
                || std::panic::resume_unwind(Box::new("from the work")),
                NEVER,
            )
            .map(|_: Result<(), _>| ())
        });
        assert_eq!(
            caught.unwrap_err().downcast_ref::<&str>(),
            Some(&"from the work")
        );
    }

    #[test]
    fn a_solve_on_its_own_thread_is_the_solve_in_place() {
        let n = OWN_THREAD_ORDER;
        let matrix = Mat::from_fn(n, n, |row, col| ((row * n + col) as f64 * 0.7).sin());
        for form in [DenseSchurForm::Real, DenseSchurForm::Complex] {
            let here = eigensolve(&matrix, form).unwrap();
            let there = stoppable_eigensolve(matrix.clone(), form, NEVER).unwrap();
            assert_eq!(here.values, there.values);
            assert_eq!(here.vectors, there.vectors);
        }
    }

    #[test]
    fn pairs_qualified_together_have_the_errors_they_have_one_by_one() {
        let n = 2 * PAIRS_AT_ONCE + 5;
        let matrix: Vec<Vec<f64>> = (0..n)
            .map(|row| {
                (0..n)
                    .map(|col| ((row * n + col) as f64 * 0.7).sin() + 1.0 / (1 + row + col) as f64)
                    .collect()
            })
            .collect();
        let norm = |values: &mut dyn Iterator<Item = f64>| values.fold(0.0_f64, f64::hypot);
        let matrix_norm = norm(&mut matrix.iter().flatten().copied());
        let spectrum =
            qualified_dense_eigenspectrum(&matrix, DenseSchurForm::Real, tolerance(n), NEVER)
                .unwrap();
        assert_eq!(spectrum.eigenvalues.len(), n);
        let worst = spectrum
            .eigenvalues
            .iter()
            .zip(&spectrum.right_eigenvectors)
            .map(|(value, vector)| {
                let residual = norm(&mut matrix.iter().zip(vector).map(|(row, component)| {
                    let product: Complex64 = row.iter().zip(vector).map(|(a, v)| a * v).sum();
                    (product - value * component).norm()
                }));
                residual / (matrix_norm * norm(&mut vector.iter().map(|v| v.norm())))
            })
            .fold(0.0, f64::max);
        // Either sum of n products is wrong by no more than n roundings of
        // the norms that it is measured in.
        let rounding = 2.0 * n as f64 * f64::EPSILON;
        assert!(
            (worst - spectrum.max_backward_error).abs() <= rounding,
            "{worst:e} one by one, {:e} together",
            spectrum.max_backward_error
        );
    }

    #[test]
    fn residual_qualification_rejects_a_bad_non_normal_eigenpair() {
        // A wrong vector for this strongly non-normal Jordan block can have a
        // plausible eigenvalue while its normwise residual remains O(1).
        let mut matrix = Mat::zeros(2, 2);
        matrix[(0, 0)] = 1.0;
        matrix[(0, 1)] = 1.0e12;
        matrix[(1, 1)] = 1.0;
        let one = Complex64::new(1.0, 0.0);
        // The right vector, and the wrong one.
        let vectors = Mat::from_fn(2, 2, |row, col| if row == col { one } else { one * 0.0 });
        let errors = backward_errors(
            &matrix,
            matrix.norm_l2(),
            &[one, one],
            vectors.as_ref(),
            &[1.0, 1.0],
        );
        assert_eq!(errors[0], 0.0);
        assert!(errors[1] > tolerance(2));
    }
}
