//! Householder QR of a dense real matrix, a block of columns at a time.
//!
//! The reflectors of a block are gathered into one product `I − V·T·Vᵀ`, which
//! reaches the columns after the block through matrix products instead of one
//! column at a time (Schreiber and Van Loan 1989). The factorization is kept as
//! its reflectors, so columns that join the matrix later can be brought to
//! where they would stand had they been part of it from the start.

use faer::linalg::matmul::matmul;
use faer::{Accum, MatMut, MatRef, Par};

/// The columns taken at a time. Their own reflections run column by column, so
/// more of them leave less to the matrix products, and fewer make each product
/// too thin to be fast.
const BLOCK: usize = 8;

/// The columns up to which reflectors reach others one by one: setting up the
/// products costs more than they save on fewer.
const FEW: usize = 3;

/// The columns up to which what is left of a matrix is one block.
const LAST: usize = 16;

/// A Householder QR factorization `A = Q·R` of a real matrix stored by columns.
#[derive(Debug, Clone)]
pub struct HouseholderQr {
    rows: usize,
    cols: usize,
    /// By columns: `R` on and above the diagonal, and under it what follows
    /// the leading 1 of each reflector.
    factors: Vec<f64>,
    /// Each reflector's `2/|v|²`, zero for a column without one.
    shares: Vec<f64>,
    blocks: Vec<Block>,
}

/// The reflectors of columns `first..first + width`, taken together.
#[derive(Debug, Clone, Copy)]
struct Block {
    first: usize,
    width: usize,
    /// The row under the last that the reflectors reach. Rows from here down
    /// were zero in all of the block's columns.
    end: usize,
}

/// A block's product `I − V·T·Vᵀ`, `V` with ones on its diagonal and zeros
/// above and `T` an upper triangle, both by columns, and room for what they
/// are multiplied by. Kept from one block to the next.
#[derive(Default)]
struct Product {
    v: Vec<f64>,
    between: Vec<f64>,
    t: Vec<f64>,
    across: Vec<f64>,
    turned: Vec<f64>,
}

impl HouseholderQr {
    /// Factor the `rows`×`cols` matrix `a`, stored by columns, which may have
    /// fewer rows than columns. A column with nothing left on and under the
    /// diagonal gets no reflector and a zero on the diagonal of `R`. `None`
    /// when `stop` says so, which is asked before every block.
    ///
    /// # Panics
    ///
    /// When `a` is not `rows·cols` long.
    #[must_use]
    pub fn factor(
        mut a: Vec<f64>,
        rows: usize,
        cols: usize,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        assert_eq!(a.len(), rows * cols, "the matrix's shape and its values");
        let steps = rows.min(cols);
        let mut shares = vec![0.0; steps];
        let mut blocks = Vec::with_capacity(steps.div_ceil(BLOCK));
        let mut product = Product::default();
        let mut first = 0;
        while first < steps {
            if stop() {
                return None;
            }
            let width = if cols - first <= LAST { LAST } else { BLOCK }.min(steps - first);
            let (panel, rest) = a.split_at_mut((first + width) * rows);
            let panel = &mut panel[first * rows..];
            let end = panel
                .chunks_exact(rows)
                .filter_map(|column| column.iter().rposition(|&x| x != 0.0))
                .fold(first + width, |end, last| end.max(last + 1));
            for k in 0..width {
                let (head, tail) = panel.split_at_mut((k + 1) * rows);
                let v = &mut head[k * rows + first + k..k * rows + end];
                let (diagonal, share) = reflector(v);
                shares[first + k] = share;
                for column in tail.chunks_exact_mut(rows) {
                    reflect(&v[1..], share, &mut column[first + k..end]);
                }
                v[0] = diagonal;
            }
            let block = Block { first, width, end };
            block.apply(panel, &shares[first..], rest, rows, &mut product);
            blocks.push(block);
            first += width;
        }
        Some(Self {
            rows,
            cols,
            factors: a,
            shares,
            blocks,
        })
    }

    /// The rows of the matrix.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The columns of the matrix.
    #[must_use]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// The entry of `R` at `row` and `col`, zero under the diagonal.
    #[inline]
    #[must_use]
    pub fn r(&self, row: usize, col: usize) -> f64 {
        if row > col {
            0.0
        } else {
            self.factors[col * self.rows + row]
        }
    }

    /// Bring `columns`, stored one after another with as many rows as the
    /// matrix, to `Qᵀ` times themselves. False, with the columns part of the
    /// way there, when `stop` says so, which is asked before every block.
    ///
    /// # Panics
    ///
    /// When `columns` is not a whole number of columns.
    #[must_use]
    pub fn apply_transpose(&self, columns: &mut [f64], stop: &dyn Fn() -> bool) -> bool {
        if columns.is_empty() {
            return true;
        }
        assert_eq!(columns.len() % self.rows, 0, "whole columns");
        let mut product = Product::default();
        for block in &self.blocks {
            if stop() {
                return false;
            }
            let panel = &self.factors[block.first * self.rows..];
            let shares = &self.shares[block.first..];
            block.apply(panel, shares, columns, self.rows, &mut product);
        }
        true
    }
}

impl Block {
    /// Bring `columns`, of `rows` rows each, to `Qᵀ` times themselves, `Q` the
    /// product of the block's reflectors, which `panel` holds by columns of as
    /// many rows and `shares` the share of.
    fn apply(
        &self,
        panel: &[f64],
        shares: &[f64],
        columns: &mut [f64],
        rows: usize,
        product: &mut Product,
    ) {
        let count = columns.len() / rows;
        if count > FEW {
            product.gather(self, panel, shares, rows);
            product.apply(self, columns, rows);
            return;
        }
        for (k, &share) in shares[..self.width].iter().enumerate() {
            let at = self.first + k;
            let v = &panel[k * rows + at + 1..k * rows + self.end];
            for column in columns.chunks_exact_mut(rows) {
                reflect(v, share, &mut column[at..self.end]);
            }
        }
    }
}

impl Product {
    /// Make this `block`'s product, from its reflectors in `panel` and their
    /// `shares`.
    fn gather(&mut self, block: &Block, panel: &[f64], shares: &[f64], rows: usize) {
        let (width, height) = (block.width, block.end - block.first);
        self.v.clear();
        self.v.resize(height * width, 0.0);
        for (k, column) in self.v.chunks_exact_mut(height).enumerate() {
            column[k] = 1.0;
            column[k + 1..]
                .copy_from_slice(&panel[k * rows + block.first + k + 1..k * rows + block.end]);
        }
        for square in [&mut self.between, &mut self.t] {
            square.clear();
            square.resize(width * width, 0.0);
        }
        let v = MatRef::from_column_major_slice(&self.v, height, width);
        matmul(
            MatMut::from_column_major_slice_mut(&mut self.between, width, width),
            Accum::Replace,
            v.transpose(),
            v,
            1.0,
            Par::Seq,
        );
        // Column by column: a reflector after the product so far is the
        // product with one more column in `V` and `T`.
        for (k, &share) in shares[..width].iter().enumerate() {
            for i in 0..k {
                let sum: f64 = (i..k)
                    .map(|l| self.t[l * width + i] * self.between[k * width + l])
                    .sum();
                self.t[k * width + i] = -share * sum;
            }
            self.t[k * width + k] = share;
        }
    }

    /// Bring `columns`, of `rows` rows each, to `(I − V·T·Vᵀ)ᵀ` times
    /// themselves, for the `block` this product is of.
    fn apply(&mut self, block: &Block, columns: &mut [f64], rows: usize) {
        let count = columns.len() / rows;
        let (width, height) = (block.width, block.end - block.first);
        for buffer in [&mut self.across, &mut self.turned] {
            buffer.clear();
            buffer.resize(width * count, 0.0);
        }
        let v = MatRef::from_column_major_slice(&self.v, height, width);
        let t = MatRef::from_column_major_slice(&self.t, width, width);
        let mut target = MatMut::from_column_major_slice_mut(columns, rows, count)
            .subrows_mut(block.first, height);
        let mut across = MatMut::from_column_major_slice_mut(&mut self.across, width, count);
        let mut turned = MatMut::from_column_major_slice_mut(&mut self.turned, width, count);
        matmul(
            across.as_mut(),
            Accum::Replace,
            v.transpose(),
            target.as_ref(),
            1.0,
            Par::Seq,
        );
        matmul(
            turned.as_mut(),
            Accum::Replace,
            t.transpose(),
            across.as_ref(),
            1.0,
            Par::Seq,
        );
        matmul(
            target.as_mut(),
            Accum::Add,
            v,
            turned.as_ref(),
            -1.0,
            Par::Seq,
        );
    }
}

/// Turn `x` into the vector `v`, `v[0] = 1`, whose reflection
/// `I − share·v·vᵀ` takes `x` to a multiple of the first unit vector: that
/// multiple and the share, or zeros for an `x` of zeros.
fn reflector(x: &mut [f64]) -> (f64, f64) {
    let norm = norm(x);
    if norm == 0.0 {
        return (0.0, 0.0);
    }
    // Of the sign that adds up with the first element, so nothing cancels.
    let onto = if x[0] > 0.0 { -norm } else { norm };
    let lead = x[0] - onto;
    x[0] = 1.0;
    for value in &mut x[1..] {
        *value /= lead;
    }
    (onto, 2.0 / dot(x, x))
}

/// Reflect `column` by the vector that is 1 and then `v`.
#[inline]
fn reflect(v: &[f64], share: f64, column: &mut [f64]) {
    let Some((head, tail)) = column.split_first_mut() else {
        return;
    };
    let turn = share * (*head + dot(v, tail));
    *head -= turn;
    for (value, v) in tail.iter_mut().zip(v) {
        *value -= turn * v;
    }
}

/// The inner product of `a` and `b`, as eight sums side by side so the
/// compiler can use the processor's vectors.
#[inline]
fn dot(a: &[f64], b: &[f64]) -> f64 {
    let mut sums = [0.0; 8];
    let (whole_a, whole_b) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f64 = whole_a
        .remainder()
        .iter()
        .zip(whole_b.remainder())
        .map(|(x, y)| x * y)
        .sum();
    for (x, y) in whole_a.zip(whole_b) {
        for (sum, (x, y)) in sums.iter_mut().zip(x.iter().zip(y)) {
            *sum += x * y;
        }
    }
    rest + sums.iter().sum::<f64>()
}

/// The length of `x`. Where its squares would leave the range of a number the
/// largest element is taken out first.
fn norm(x: &[f64]) -> f64 {
    let squares = dot(x, x);
    if squares > f64::MIN_POSITIVE / f64::EPSILON && squares < f64::INFINITY {
        return squares.sqrt();
    }
    let largest = x.iter().fold(0.0_f64, |most, x| most.max(x.abs()));
    if largest == 0.0 || !largest.is_finite() {
        return if squares.is_nan() { squares } else { largest };
    }
    let squares: f64 = x.iter().map(|x| (x / largest).powi(2)).sum();
    largest * squares.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers from −1 to 1.
    fn noise(count: usize) -> Vec<f64> {
        let mut state = 1_u64;
        (0..count)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 11) as f64 / (1_u64 << 52) as f64 - 1.0
            })
            .collect()
    }

    /// The most a column of `Q·R` may be off, as a share of its length. One
    /// reflection of a column of `m` numbers rounds an inner product of `m`
    /// terms, `m·ε` of the length at most, and doubles it by `|share·v·vᵀ| =
    /// 2`, with a few more roundings for the product by the share and the
    /// difference. The errors of a column's `n` reflections add up, and
    /// `Q` itself, made of as many, is off by as much again.
    fn bound(rows: usize, cols: usize) -> f64 {
        2.0 * cols as f64 * 2.0 * (rows + 5) as f64 * f64::EPSILON
    }

    /// The factorization of `a`, once `Q` is shown to be orthogonal and `Q·R`
    /// to be `a`, column by column.
    fn factored(a: &[f64], rows: usize, cols: usize) -> HouseholderQr {
        let qr = HouseholderQr::factor(a.to_vec(), rows, cols, &|| false).unwrap();
        // Qᵀ, whose rows are the columns of Q.
        let mut q = vec![0.0; rows * rows];
        for i in 0..rows {
            q[i * rows + i] = 1.0;
        }
        assert!(qr.apply_transpose(&mut q, &|| false));
        let row = |k: usize| (0..rows).map(|i| q[i * rows + k]).collect::<Vec<_>>();
        let columns: Vec<Vec<f64>> = (0..rows).map(row).collect();
        let bound = bound(rows, cols);
        for (i, a) in columns.iter().enumerate() {
            for (j, b) in columns.iter().enumerate() {
                let right = if i == j { 1.0 } else { 0.0 };
                assert!((dot(a, b) - right).abs() <= 2.0 * bound, "{i} {j}");
            }
        }
        for (j, column) in a.chunks_exact(rows).enumerate() {
            let length = norm(column);
            let mut left = column.to_vec();
            for (k, q) in columns.iter().enumerate().take(j + 1) {
                for (value, q) in left.iter_mut().zip(q) {
                    *value -= q * qr.r(k, j);
                }
            }
            assert!(norm(&left) <= bound * length, "column {j}");
        }
        qr
    }

    #[test]
    fn columns_that_repeat_or_are_zero_leave_nothing_on_the_diagonal() {
        let (rows, cols) = (90, 40);
        let mut a = noise(rows * cols);
        // A repeat in the first block and one from another block, and a column
        // of zeros.
        for (copy, of) in [(5, 2), (33, 3)] {
            a.copy_within(of * rows..(of + 1) * rows, copy * rows);
        }
        a[20 * rows..21 * rows].fill(0.0);
        let qr = factored(&a, rows, cols);
        for copy in [5, 33] {
            // Both are within the bound of what they repeat.
            let length = norm(&a[copy * rows..(copy + 1) * rows]);
            assert!(qr.r(copy, copy).abs() <= 2.0 * bound(rows, cols) * length);
        }
        assert_eq!(qr.r(20, 20), 0.0);
    }

    #[test]
    fn columns_and_rows_of_any_size_are_each_followed() {
        let (rows, cols) = (90, 40);
        let mut a = noise(rows * cols);
        for (j, column) in a.chunks_exact_mut(rows).enumerate() {
            // Columns whose squares leave the range of a number either way,
            // and rows that weigh a million times as much as others, with the
            // last ones zero in the first columns.
            let size = 10_f64.powi([0, -200, 200, 5][j % 4]);
            for (i, value) in column.iter_mut().enumerate() {
                *value *= size * 10_f64.powi([0, 3, -3][i % 3]);
                if i > j + 50 {
                    *value = 0.0;
                }
            }
        }
        factored(&a, rows, cols);
    }
}
