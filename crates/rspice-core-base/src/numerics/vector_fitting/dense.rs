//! The small dense kernels the fit needs: least squares by Householder QR,
//! a real linear solve, and the largest singular value of a small complex
//! matrix with its singular vectors.

use super::{FitError, poll};
use crate::abort_signal::AbortSignal;
use num_complex::Complex64;
use rspice_matrix::HouseholderQr;

/// A real matrix stored by columns, as its QR factorization takes it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Matrix {
    pub rows: usize,
    pub cols: usize,
    data: Vec<f64>,
}

impl Matrix {
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            data: vec![0.0; rows * cols],
        }
    }

    #[inline]
    pub fn at(&self, row: usize, col: usize) -> f64 {
        self.data[col * self.rows + row]
    }

    #[inline]
    pub fn set(&mut self, row: usize, col: usize, value: f64) {
        self.data[col * self.rows + row] = value;
    }

    #[inline]
    pub fn column(&self, col: usize) -> &[f64] {
        &self.data[col * self.rows..(col + 1) * self.rows]
    }

    #[inline]
    pub fn column_mut(&mut self, col: usize) -> &mut [f64] {
        &mut self.data[col * self.rows..(col + 1) * self.rows]
    }

    /// The rows from `row` down.
    pub fn rows_from(&self, row: usize) -> Self {
        let row = row.min(self.rows);
        let mut data = Vec::with_capacity((self.rows - row) * self.cols);
        for col in 0..self.cols {
            data.extend_from_slice(&self.column(col)[row..]);
        }
        Self {
            rows: self.rows - row,
            cols: self.cols,
            data,
        }
    }

    /// Put the rows in the order of the column each starts in, and those of
    /// `beside` with them. A reflector then ends where the rows with nothing
    /// in its column begin, which is early in a matrix of a few triangles.
    pub fn stagger(&mut self, beside: &mut Self) {
        let starts: Vec<usize> = (0..self.rows)
            .map(|row| {
                (0..self.cols)
                    .find(|&col| self.at(row, col) != 0.0)
                    .unwrap_or(self.cols)
            })
            .collect();
        if starts.is_sorted() {
            return;
        }
        let mut order: Vec<usize> = (0..self.rows).collect();
        order.sort_by_key(|&row| starts[row]);
        for matrix in [self, beside] {
            for col in 0..matrix.cols {
                let column = matrix.column(col);
                let moved: Vec<f64> = order.iter().map(|&row| column[row]).collect();
                matrix.column_mut(col).copy_from_slice(&moved);
            }
        }
    }
}

/// The QR factorization of `a`. Polls `abort` at each block of columns.
pub(super) fn factor(a: Matrix, abort: &dyn AbortSignal) -> Result<HouseholderQr, FitError> {
    HouseholderQr::factor(a.data, a.rows, a.cols, &|| abort.is_aborted()).ok_or(FitError::Aborted)
}

/// Bring `b`, with as many rows as the matrix `qr` is of, to `Qᵀ·b`. Polls
/// `abort` at each block of columns.
pub(super) fn turn(
    qr: &HouseholderQr,
    b: &mut Matrix,
    abort: &dyn AbortSignal,
) -> Result<(), FitError> {
    if qr.apply_transpose(&mut b.data, &|| abort.is_aborted()) {
        Ok(())
    } else {
        Err(FitError::Aborted)
    }
}

/// The least-squares solution of `a·x = b` for every column of `b`, with the
/// columns of `a` scaled to unit length first. A direction `a` does not
/// determine to working precision gets a zero coefficient.
pub(super) fn least_squares(
    mut a: Matrix,
    mut b: Matrix,
    abort: &dyn AbortSignal,
) -> Result<Matrix, FitError> {
    let n = a.cols;
    let scales: Vec<f64> = (0..n)
        .map(|col| {
            let norm = a.column(col).iter().map(|x| x * x).sum::<f64>().sqrt();
            if norm > 0.0 { norm } else { 1.0 }
        })
        .collect();
    for (col, scale) in scales.iter().enumerate() {
        for value in a.column_mut(col) {
            *value /= scale;
        }
    }
    let rows = a.rows;
    let qr = factor(a, abort)?;
    turn(&qr, &mut b, abort)?;
    let steps = rows.min(n);
    let largest = (0..steps).map(|i| qr.r(i, i).abs()).fold(0.0, f64::max);
    let floor = largest * f64::EPSILON * (rows.max(n) as f64);
    let mut x = Matrix::zeros(n, b.cols);
    for rhs in 0..b.cols {
        for i in (0..steps).rev() {
            let pivot = qr.r(i, i);
            if pivot.abs() <= floor {
                continue;
            }
            let mut sum = b.at(i, rhs);
            for j in i + 1..steps {
                sum -= qr.r(i, j) * x.at(j, rhs);
            }
            x.set(i, rhs, sum / pivot);
        }
        for (i, scale) in scales.iter().enumerate() {
            x.set(i, rhs, x.at(i, rhs) / scale);
        }
    }
    Ok(x)
}

/// The least-squares solution of `a·x = b` with the columns of `a` scaled to
/// unit length and every scaled coefficient also asked to be zero with weight
/// `damping`: directions `a` barely determines get small coefficients, not
/// large ones that cancel.
pub(super) fn damped_least_squares(
    a: Matrix,
    b: Matrix,
    damping: f64,
    abort: &dyn AbortSignal,
) -> Result<Matrix, FitError> {
    let n = a.cols;
    let scales: Vec<f64> = (0..n)
        .map(|col| {
            let norm = a.column(col).iter().map(|x| x * x).sum::<f64>().sqrt();
            if norm > 0.0 { norm } else { 1.0 }
        })
        .collect();
    let mut stacked = Matrix::zeros(a.rows + n, n);
    let mut rhs = Matrix::zeros(a.rows + n, b.cols);
    for (col, scale) in scales.iter().enumerate() {
        for row in 0..a.rows {
            stacked.set(row, col, a.at(row, col) / scale);
        }
        stacked.set(a.rows + col, col, damping);
    }
    for col in 0..b.cols {
        for row in 0..a.rows {
            rhs.set(row, col, b.at(row, col));
        }
    }
    stacked.stagger(&mut rhs);
    let mut x = least_squares(stacked, rhs, abort)?;
    for (i, scale) in scales.iter().enumerate() {
        for col in 0..b.cols {
            x.set(i, col, x.at(i, col) / scale);
        }
    }
    Ok(x)
}

/// The least-squares solution of `a·x = b` for the matrix `qr` is the
/// factorization of, damped as in [`damped_least_squares`]. An `equality`,
/// `g` and `value`, asks for `gᵀ·x = value` exactly, which the first unknown
/// meets whatever the others are; `g` is not zero there.
///
/// `Q` changes no length, so the triangle and the rows of `Qᵀ·b` beside it
/// stand for all of `a` and `b`: what is left to solve is as large as `x`,
/// however many rows `a` has.
pub(super) fn damped_solution(
    qr: &HouseholderQr,
    mut b: Matrix,
    equality: Option<(&[f64], f64)>,
    damping: f64,
    abort: &dyn AbortSignal,
) -> Result<Vec<f64>, FitError> {
    turn(qr, &mut b, abort)?;
    let (rows, n) = (qr.rows().min(qr.cols()), qr.cols());
    let first = usize::from(equality.is_some());
    let mut a = Matrix::zeros(rows, n - first);
    let mut left = Matrix::zeros(rows, 1);
    for row in 0..rows {
        left.set(row, 0, b.at(row, 0));
    }
    for col in first..n {
        for row in 0..rows.min(col + 1) {
            a.set(row, col - first, qr.r(row, col));
        }
    }
    // `x₀ = (value − Σ g_n·x_n)/g₀`. The first column has its one number in
    // the first row.
    if let Some((g, value)) = equality {
        let lead = qr.r(0, 0) / g[0];
        left.set(0, 0, left.at(0, 0) - lead * value);
        for (col, g) in g[1..].iter().enumerate() {
            a.set(0, col, a.at(0, col) - lead * g);
        }
    }
    let rest = damped_least_squares(a, left, damping, abort)?;
    let mut x = Vec::with_capacity(n);
    if let Some((g, value)) = equality {
        let others: f64 = g[1..].iter().zip(rest.column(0)).map(|(g, x)| g * x).sum();
        x.push((value - others) / g[0]);
    }
    x.extend_from_slice(rest.column(0));
    Ok(x)
}

/// The solution of the square system `a·x = b` by Gaussian elimination with
/// partial pivoting, or `None` when `a` is singular to working precision.
/// `a` is stored by rows. Polls `abort` at each pivot.
pub(super) fn solve_square(
    mut a: Vec<Vec<f64>>,
    mut b: Vec<Vec<f64>>,
    abort: &dyn AbortSignal,
) -> Result<Option<Vec<Vec<f64>>>, FitError> {
    let n = a.len();
    let scale = a
        .iter()
        .flat_map(|row| row.iter())
        .fold(0.0_f64, |m, x| m.max(x.abs()));
    if scale == 0.0 {
        return Ok(None);
    }
    for k in 0..n {
        poll(abort)?;
        let pivot = (k..n)
            .max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))
            .unwrap_or(k);
        if a[pivot][k].abs() <= scale * f64::EPSILON * n as f64 {
            return Ok(None);
        }
        a.swap(k, pivot);
        b.swap(k, pivot);
        let (upper, lower) = a.split_at_mut(k + 1);
        let (b_upper, b_lower) = b.split_at_mut(k + 1);
        let (pivot_row, pivot_rhs) = (&upper[k], &b_upper[k]);
        for (row, rhs) in lower.iter_mut().zip(b_lower.iter_mut()) {
            let factor = row[k] / pivot_row[k];
            if factor == 0.0 {
                continue;
            }
            for (value, pivot) in row[k..].iter_mut().zip(&pivot_row[k..]) {
                *value -= factor * pivot;
            }
            for (value, pivot) in rhs.iter_mut().zip(pivot_rhs) {
                *value -= factor * pivot;
            }
        }
    }
    for k in (0..n).rev() {
        poll(abort)?;
        for j in 0..b[k].len() {
            let mut sum = b[k][j];
            for i in k + 1..n {
                sum -= a[k][i] * b[i][j];
            }
            b[k][j] = sum / a[k][k];
        }
    }
    Ok(Some(b))
}

/// Whether every singular value of the `n`×`n` complex `matrix` (stored by
/// rows) is under `limit`: whether `limit²·I − matrixᴴ·matrix` has a
/// Cholesky factor. A test, far cheaper than finding the largest value.
pub(super) fn all_under(matrix: &[Complex64], n: usize, limit: f64) -> bool {
    let mut a = vec![Complex64::new(0.0, 0.0); n * n];
    for i in 0..n {
        for j in 0..=i {
            let gram: Complex64 = (0..n)
                .map(|k| matrix[k * n + i].conj() * matrix[k * n + j])
                .sum();
            a[i * n + j] = if i == j {
                Complex64::new(limit * limit, 0.0) - gram
            } else {
                -gram
            };
        }
    }
    // The lower factor in place, `a = L·Lᴴ`.
    for j in 0..n {
        let mut pivot = a[j * n + j].re;
        for k in 0..j {
            pivot -= a[j * n + k].norm_sqr();
        }
        if pivot.is_nan() || pivot <= 0.0 {
            return false;
        }
        let root = pivot.sqrt();
        a[j * n + j] = Complex64::new(root, 0.0);
        for i in j + 1..n {
            let mut value = a[i * n + j];
            for k in 0..j {
                value -= a[i * n + k] * a[j * n + k].conj();
            }
            a[i * n + j] = value / root;
        }
    }
    true
}

/// The largest singular value of a square complex matrix and its singular
/// vectors: `matrix·right = value·left`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TopSingular {
    pub value: f64,
    pub left: Vec<Complex64>,
    pub right: Vec<Complex64>,
}

/// Every singular value of the `n`×`n` complex `matrix` (stored by rows)
/// above `floor`, largest first, with its singular vectors, from the same
/// eigen-decomposition as [`top_singular`]. Each value appears twice in the
/// real form, as `v` and `i·v`; the second is dropped.
pub(super) fn singular_triplets(matrix: &[Complex64], n: usize, floor: f64) -> Vec<TopSingular> {
    let mut gram = vec![Complex64::new(0.0, 0.0); n * n];
    for i in 0..n {
        for j in 0..n {
            gram[i * n + j] = (0..n)
                .map(|k| matrix[k * n + i].conj() * matrix[k * n + j])
                .sum();
        }
    }
    let size = 2 * n;
    let mut a = vec![vec![0.0; size]; size];
    for i in 0..n {
        for j in 0..n {
            let h = gram[i * n + j];
            a[i][j] = h.re;
            a[i + n][j + n] = h.re;
            a[i][j + n] = -h.im;
            a[i + n][j] = h.im;
        }
    }
    let (values, vectors) = symmetric_eigen(a);
    let mut order: Vec<usize> = (0..size).collect();
    order.sort_by(|&i, &j| values[j].total_cmp(&values[i]));
    let mut found: Vec<TopSingular> = Vec::new();
    for index in order {
        if values[index] <= floor * floor.abs() {
            break;
        }
        let mut right: Vec<Complex64> = (0..n)
            .map(|i| Complex64::new(vectors[i][index], vectors[i + n][index]))
            .collect();
        // Take out the directions already found; a duplicate leaves nothing.
        for earlier in &found {
            let overlap: Complex64 = earlier
                .right
                .iter()
                .zip(&right)
                .map(|(e, r)| e.conj() * r)
                .sum();
            for (r, e) in right.iter_mut().zip(&earlier.right) {
                *r -= overlap * e;
            }
        }
        let norm = right.iter().map(|x| x.norm_sqr()).sum::<f64>().sqrt();
        if norm < 0.5 {
            continue;
        }
        for x in &mut right {
            *x /= norm;
        }
        let mut left: Vec<Complex64> = (0..n)
            .map(|i| (0..n).map(|k| matrix[i * n + k] * right[k]).sum())
            .collect();
        let value = left.iter().map(|x| x.norm_sqr()).sum::<f64>().sqrt();
        if value <= floor {
            continue;
        }
        for x in &mut left {
            *x /= value;
        }
        found.push(TopSingular { value, left, right });
    }
    found
}

/// The largest singular value of the `n`×`n` complex `matrix` (stored by
/// rows), from the eigenvalues of `matrix`ᴴ·`matrix`. That Hermitian matrix is
/// taken as the real symmetric matrix of twice its size, `[[Re, -Im], [Im,
/// Re]]`, whose eigenvalues are its own, each twice, and solved by cyclic
/// Jacobi rotations, which are exact to working precision at these sizes.
pub(super) fn top_singular(matrix: &[Complex64], n: usize) -> TopSingular {
    let mut gram = vec![Complex64::new(0.0, 0.0); n * n];
    for i in 0..n {
        for j in 0..n {
            gram[i * n + j] = (0..n)
                .map(|k| matrix[k * n + i].conj() * matrix[k * n + j])
                .sum();
        }
    }
    let size = 2 * n;
    let mut a = vec![vec![0.0; size]; size];
    for i in 0..n {
        for j in 0..n {
            let h = gram[i * n + j];
            a[i][j] = h.re;
            a[i + n][j + n] = h.re;
            a[i][j + n] = -h.im;
            a[i + n][j] = h.im;
        }
    }
    let (values, vectors) = symmetric_eigen(a);
    let top = (0..size)
        .max_by(|&i, &j| values[i].total_cmp(&values[j]))
        .unwrap_or(0);
    let mut right: Vec<Complex64> = (0..n)
        .map(|i| Complex64::new(vectors[i][top], vectors[i + n][top]))
        .collect();
    let norm = right.iter().map(|x| x.norm_sqr()).sum::<f64>().sqrt();
    if norm > 0.0 {
        for x in &mut right {
            *x /= norm;
        }
    }
    let mut left: Vec<Complex64> = (0..n)
        .map(|i| (0..n).map(|k| matrix[i * n + k] * right[k]).sum())
        .collect();
    let value = left.iter().map(|x| x.norm_sqr()).sum::<f64>().sqrt();
    if value > 0.0 {
        for x in &mut left {
            *x /= value;
        }
    }
    TopSingular { value, left, right }
}

/// The eigenvalues and eigenvectors (columns of the second result) of a real
/// symmetric matrix, by cyclic Jacobi rotations.
fn symmetric_eigen(mut a: Vec<Vec<f64>>) -> (Vec<f64>, Vec<Vec<f64>>) {
    let n = a.len();
    let mut v = vec![vec![0.0; n]; n];
    for (i, row) in v.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    let total = a
        .iter()
        .flat_map(|row| row.iter())
        .map(|x| x * x)
        .sum::<f64>();
    // Each sweep of rotations shrinks what is off the diagonal; one that
    // does not has reached rounding.
    let mut previous = f64::INFINITY;
    loop {
        let off = (0..n)
            .flat_map(|p| (0..n).filter(move |&q| q != p).map(move |q| (p, q)))
            .map(|(p, q)| a[p][q] * a[p][q])
            .sum::<f64>();
        if !(off > total * f64::EPSILON * f64::EPSILON && off < previous) {
            break;
        }
        previous = off;
        let mut rotated = false;
        for p in 0..n {
            for q in p + 1..n {
                let apq = a[p][q];
                if apq.abs() <= f64::MIN_POSITIVE
                    || apq.abs() <= f64::EPSILON * 1e-3 * (a[p][p].abs() + a[q][q].abs())
                {
                    continue;
                }
                rotated = true;
                let theta = (a[q][q] - a[p][p]) / (2.0 * apq);
                let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for row in a.iter_mut() {
                    let (kp, kq) = (row[p], row[q]);
                    row[p] = c * kp - s * kq;
                    row[q] = s * kp + c * kq;
                }
                let (head, tail) = a.split_at_mut(q);
                for (pk, qk) in head[p].iter_mut().zip(tail[0].iter_mut()) {
                    let (old_p, old_q) = (*pk, *qk);
                    *pk = c * old_p - s * old_q;
                    *qk = s * old_p + c * old_q;
                }
                for row in v.iter_mut() {
                    let (kp, kq) = (row[p], row[q]);
                    row[p] = c * kp - s * kq;
                    row[q] = s * kp + c * kq;
                }
            }
        }
        if !rotated {
            break;
        }
    }
    ((0..n).map(|i| a[i][i]).collect(), v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::NoAbort;

    #[test]
    fn least_squares_recovers_an_exact_solution() {
        let mut a = Matrix::zeros(4, 2);
        let mut b = Matrix::zeros(4, 1);
        for (row, x) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
            a.set(row, 0, 1.0);
            a.set(row, 1, x);
            b.set(row, 0, 3.0 - 2.0 * x);
        }
        let x = least_squares(a, b, &NoAbort).unwrap();
        assert!((x.at(0, 0) - 3.0).abs() < 1e-12);
        assert!((x.at(1, 0) + 2.0).abs() < 1e-12);
    }

    #[test]
    fn the_top_singular_value_and_its_vectors_agree() {
        let c = Complex64::new;
        let matrix = [c(0.3, 0.4), c(-0.2, 0.1), c(0.9, -0.1), c(0.05, 0.6)];
        let top = top_singular(&matrix, 2);
        // matrix·right = value·left, and no unit vector is stretched more.
        for i in 0..2 {
            let row: Complex64 = (0..2).map(|k| matrix[i * 2 + k] * top.right[k]).sum();
            assert!((row - top.left[i] * top.value).norm() < 1e-12);
        }
        let frobenius = matrix.iter().map(|x| x.norm_sqr()).sum::<f64>();
        let determinant = (matrix[0] * matrix[3] - matrix[1] * matrix[2]).norm();
        // σ1² + σ2² = ‖M‖F² and σ1·σ2 = |det M|.
        let smaller = determinant / top.value;
        assert!((top.value * top.value + smaller * smaller - frobenius).abs() < 1e-12);
    }

    #[test]
    fn a_square_solve_matches_its_system() {
        let a = vec![
            vec![0.0, 2.0, 1.0],
            vec![1.0, 1.0, 0.0],
            vec![3.0, 0.0, 1.0],
        ];
        let x = solve_square(a.clone(), vec![vec![5.0], vec![3.0], vec![6.0]], &NoAbort)
            .unwrap()
            .unwrap();
        for (row, rhs) in a.iter().zip([5.0, 3.0, 6.0]) {
            let lhs: f64 = row.iter().zip(&x).map(|(a, x)| a * x[0]).sum();
            assert!((lhs - rhs).abs() < 1e-12);
        }
    }
}
