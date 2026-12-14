//! The small dense kernels the fit needs: least squares by Householder QR,
//! a real linear solve, and the largest singular value of a small complex
//! matrix with its singular vectors.

use num_complex::Complex64;

/// A real matrix stored by columns, so a Householder reflector walks one
/// contiguous column.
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
    fn column_mut(&mut self, col: usize) -> &mut [f64] {
        &mut self.data[col * self.rows..(col + 1) * self.rows]
    }
}

/// Householder QR of `a` in place: on return its upper triangle holds R, and
/// each reflector has been applied to every column of `rhs` (which has as
/// many rows as `a`), so `rhs` holds Qᵀ·rhs.
pub(super) fn householder(a: &mut Matrix, mut rhs: Option<&mut Matrix>) {
    let m = a.rows;
    let steps = m.min(a.cols);
    let mut v = vec![0.0; m];
    for k in 0..steps {
        let column = &a.column(k)[k..];
        let norm = column.iter().map(|x| x * x).sum::<f64>().sqrt();
        if norm == 0.0 {
            continue;
        }
        let alpha = if column[0] > 0.0 { -norm } else { norm };
        let v = &mut v[k..m];
        v.copy_from_slice(column);
        v[0] -= alpha;
        let v_norm2 = v.iter().map(|x| x * x).sum::<f64>();
        if v_norm2 == 0.0 {
            continue;
        }
        let reflect = |target: &mut [f64]| {
            let dot = v.iter().zip(target.iter()).map(|(a, b)| a * b).sum::<f64>();
            let tau = 2.0 * dot / v_norm2;
            for (t, vi) in target.iter_mut().zip(v.iter()) {
                *t -= tau * vi;
            }
        };
        for j in k + 1..a.cols {
            reflect(&mut a.column_mut(j)[k..m]);
        }
        if let Some(rhs) = rhs.as_deref_mut() {
            for j in 0..rhs.cols {
                reflect(&mut rhs.column_mut(j)[k..m]);
            }
        }
        let column = &mut a.column_mut(k)[k..m];
        column[0] = alpha;
        column[1..].fill(0.0);
    }
}

/// The least-squares solution of `a·x = b` for every column of `b`, with the
/// columns of `a` scaled to unit length first. A direction `a` does not
/// determine to working precision gets a zero coefficient.
pub(super) fn least_squares(mut a: Matrix, mut b: Matrix) -> Matrix {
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
    householder(&mut a, Some(&mut b));
    let steps = a.rows.min(n);
    let largest = (0..steps).map(|i| a.at(i, i).abs()).fold(0.0, f64::max);
    let floor = largest * f64::EPSILON * (a.rows.max(n) as f64);
    let mut x = Matrix::zeros(n, b.cols);
    for rhs in 0..b.cols {
        for i in (0..steps).rev() {
            let pivot = a.at(i, i);
            if pivot.abs() <= floor {
                continue;
            }
            let mut sum = b.at(i, rhs);
            for j in i + 1..steps {
                sum -= a.at(i, j) * x.at(j, rhs);
            }
            x.set(i, rhs, sum / pivot);
        }
        for (i, scale) in scales.iter().enumerate() {
            x.set(i, rhs, x.at(i, rhs) / scale);
        }
    }
    x
}

/// The solution of the square system `a·x = b` by Gaussian elimination with
/// partial pivoting, or `None` when `a` is singular to working precision.
/// `a` is stored by rows.
pub(super) fn solve_square(mut a: Vec<Vec<f64>>, mut b: Vec<Vec<f64>>) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    let scale = a
        .iter()
        .flat_map(|row| row.iter())
        .fold(0.0_f64, |m, x| m.max(x.abs()));
    if scale == 0.0 {
        return None;
    }
    for k in 0..n {
        let pivot = (k..n).max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))?;
        if a[pivot][k].abs() <= scale * f64::EPSILON * n as f64 {
            return None;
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
        for j in 0..b[k].len() {
            let mut sum = b[k][j];
            for i in k + 1..n {
                sum -= a[k][i] * b[i][j];
            }
            b[k][j] = sum / a[k][k];
        }
    }
    Some(b)
}

/// The largest singular value of a square complex matrix and its singular
/// vectors: `matrix·right = value·left`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TopSingular {
    pub value: f64,
    pub left: Vec<Complex64>,
    pub right: Vec<Complex64>,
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
    loop {
        let off = (0..n)
            .flat_map(|p| (0..n).filter(move |&q| q != p).map(move |q| (p, q)))
            .map(|(p, q)| a[p][q] * a[p][q])
            .sum::<f64>();
        if off <= total * f64::EPSILON * f64::EPSILON || total == 0.0 {
            break;
        }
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

    #[test]
    fn least_squares_recovers_an_exact_solution() {
        let mut a = Matrix::zeros(4, 2);
        let mut b = Matrix::zeros(4, 1);
        for (row, x) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
            a.set(row, 0, 1.0);
            a.set(row, 1, x);
            b.set(row, 0, 3.0 - 2.0 * x);
        }
        let x = least_squares(a, b);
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
        let x = solve_square(a.clone(), vec![vec![5.0], vec![3.0], vec![6.0]]).unwrap();
        for (row, rhs) in a.iter().zip([5.0, 3.0, 6.0]) {
            let lhs: f64 = row.iter().zip(&x).map(|(a, x)| a * x[0]).sum();
            assert!((lhs - rhs).abs() < 1e-12);
        }
    }
}
