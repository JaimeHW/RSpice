//! The partial-fraction basis in real form.
//!
//! A real pole `a` contributes one real coefficient `c` and the term
//! `c/(s-a)`. A complex pair `a`, `ā` contributes two, `c'` and `c''`, through
//! the basis functions `1/(s-a) + 1/(s-ā)` and `j/(s-a) - j/(s-ā)`, which make
//! the term `r/(s-a) + r̄/(s-ā)` with residue `r = c' + j·c''`. Every
//! coefficient is then real, so a response that is real in time is fitted by
//! a real least-squares problem.
//!
//! The same basis is the realisation: a real pole is the 1×1 block `[a]` with
//! input `1`, and a pair `α ± jβ` the 2×2 block `[[α, β], [-β, α]]` with
//! input `[2, 0]`; the coefficients are the output row.

use num_complex::Complex64;

/// One real pole, or one complex pair given by its member above the axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pole {
    Real(f64),
    Pair(Complex64),
}

impl Pole {
    /// The number of real basis functions, and of states, the pole carries.
    #[inline]
    pub fn width(self) -> usize {
        match self {
            Self::Real(_) => 1,
            Self::Pair(_) => 2,
        }
    }

    /// The pole (the member above the axis for a pair).
    #[inline]
    pub fn value(self) -> Complex64 {
        match self {
            Self::Real(a) => Complex64::new(a, 0.0),
            Self::Pair(a) => a,
        }
    }

    /// The same pole moved into the left half plane: a pole on the right is
    /// mirrored, and one on the axis is moved off it.
    pub fn stabilized(self) -> Self {
        let left = |a: f64, scale: f64| {
            if a > 0.0 {
                -a
            } else if a == 0.0 {
                -1e-6 * scale.max(1e-300)
            } else {
                a
            }
        };
        match self {
            Self::Real(a) => Self::Real(left(a, a.abs())),
            Self::Pair(a) => Self::Pair(Complex64::new(left(a.re, a.im.abs()), a.im.abs())),
        }
    }
}

/// The number of real coefficients `poles` carry.
pub fn order(poles: &[Pole]) -> usize {
    poles.iter().map(|pole| pole.width()).sum()
}

/// Every real basis function of `poles` at `s`, appended to `out`.
pub fn evaluate(poles: &[Pole], s: Complex64, out: &mut Vec<Complex64>) {
    out.clear();
    let j = Complex64::new(0.0, 1.0);
    for &pole in poles {
        match pole {
            Pole::Real(a) => out.push(1.0 / (s - a)),
            Pole::Pair(a) => {
                let first = 1.0 / (s - a);
                let second = 1.0 / (s - a.conj());
                out.push(first + second);
                out.push(j * first - j * second);
            }
        }
    }
}

/// How far every real basis function of `poles` at `s` is from its value at
/// DC, appended to `out`: `1/(s-a) + 1/a = s/(a·(s-a))`, which stays exact
/// where `s` is near zero and the two values nearly cancel.
pub fn evaluate_from_dc(poles: &[Pole], s: Complex64, out: &mut Vec<Complex64>) {
    out.clear();
    let j = Complex64::new(0.0, 1.0);
    let from_dc = |a: Complex64| s / (a * (s - a));
    for &pole in poles {
        match pole {
            Pole::Real(a) => out.push(from_dc(Complex64::new(a, 0.0))),
            Pole::Pair(a) => {
                let first = from_dc(a);
                let second = from_dc(a.conj());
                out.push(first + second);
                out.push(j * first - j * second);
            }
        }
    }
}

/// The slope of every real basis function of `poles` with respect to `s` at
/// DC, appended to `out`; each is real there.
pub fn slope_at_dc(poles: &[Pole], out: &mut Vec<f64>) {
    out.clear();
    for &pole in poles {
        match pole {
            Pole::Real(a) => out.push(-1.0 / (a * a)),
            Pole::Pair(a) => {
                let slope = -1.0 / (a * a);
                out.push(2.0 * slope.re);
                out.push(-2.0 * slope.im);
            }
        }
    }
}

/// The real-form state matrix and input vector of `poles`: block diagonal,
/// one block per pole.
pub fn realisation(poles: &[Pole]) -> (Vec<Vec<f64>>, Vec<f64>) {
    let n = order(poles);
    let mut a = vec![vec![0.0; n]; n];
    let mut b = vec![0.0; n];
    let mut at = 0;
    for &pole in poles {
        match pole {
            Pole::Real(value) => {
                a[at][at] = value;
                b[at] = 1.0;
            }
            Pole::Pair(value) => {
                a[at][at] = value.re;
                a[at][at + 1] = value.im;
                a[at + 1][at] = -value.im;
                a[at + 1][at + 1] = value.re;
                b[at] = 2.0;
            }
        }
        at += pole.width();
    }
    (a, b)
}

/// The poles a real eigenvalue list stands for: each real eigenvalue once,
/// and each complex pair once by its member above the axis. An eigenvalue
/// whose imaginary part is rounding is taken as real.
pub fn poles_from_eigenvalues(eigenvalues: &[Complex64]) -> Vec<Pole> {
    let mut poles = Vec::new();
    for &value in eigenvalues {
        if value.im.abs() <= 1e-12 * value.norm().max(f64::MIN_POSITIVE) {
            poles.push(Pole::Real(value.re));
        } else if value.im > 0.0 {
            poles.push(Pole::Pair(value));
        }
    }
    poles.sort_by(|a, b| a.value().im.total_cmp(&b.value().im));
    poles
}

/// The residues of a coefficient row, one per pole (for a pair, of its member
/// above the axis).
#[cfg(test)]
pub fn residues(poles: &[Pole], coefficients: &[f64]) -> Vec<Complex64> {
    let mut out = Vec::with_capacity(poles.len());
    let mut at = 0;
    for &pole in poles {
        match pole {
            Pole::Real(_) => out.push(Complex64::new(coefficients[at], 0.0)),
            Pole::Pair(_) => out.push(Complex64::new(coefficients[at], coefficients[at + 1])),
        }
        at += pole.width();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::needless_range_loop)] // Elimination reads two rows at once.
    fn the_basis_and_the_realisation_are_one_response() {
        let poles = [Pole::Real(-2.0), Pole::Pair(Complex64::new(-0.3, 1.7))];
        let coefficients = [0.5, 0.2, -0.7];
        let (a, b) = realisation(&poles);
        let s = Complex64::new(0.1, 0.9);
        let mut basis = Vec::new();
        evaluate(&poles, s, &mut basis);
        let from_basis: Complex64 = basis.iter().zip(coefficients).map(|(f, c)| f * c).sum();
        // c·(sI - A)⁻¹·b, solved directly.
        let n = a.len();
        let mut m: Vec<Vec<Complex64>> = (0..n)
            .map(|i| {
                (0..n)
                    .map(|j| {
                        let identity = if i == j { s } else { Complex64::new(0.0, 0.0) };
                        identity - a[i][j]
                    })
                    .collect()
            })
            .collect();
        let mut x: Vec<Complex64> = b.iter().map(|&v| Complex64::new(v, 0.0)).collect();
        for k in 0..n {
            let pivot = m[k][k];
            for i in k + 1..n {
                let factor = m[i][k] / pivot;
                for j in k..n {
                    let value = m[k][j];
                    m[i][j] -= factor * value;
                }
                let value = x[k];
                x[i] -= factor * value;
            }
        }
        for k in (0..n).rev() {
            let mut sum = x[k];
            for j in k + 1..n {
                sum -= m[k][j] * x[j];
            }
            x[k] = sum / m[k][k];
        }
        let from_states: Complex64 = x.iter().zip(coefficients).map(|(x, c)| x * c).sum();
        assert!((from_basis - from_states).norm() < 1e-12);
        // And the residue form.
        let r = residues(&poles, &coefficients);
        let a2 = poles[1].value();
        let from_residues = r[0] / (s + 2.0) + r[1] / (s - a2) + r[1].conj() / (s - a2.conj());
        assert!((from_basis - from_residues).norm() < 1e-12);
    }
}
