//! Resolve exact characteristic factors and refine isolated pairs of
//! nearby roots without merging distinct modes by a distance threshold.

use super::*;
use crate::numerics::exact_constraints::{coefficient_ratio, integer_coefficient};
use num_bigint::{BigInt, Sign};

/// Coefficients share a binary scale. Form the discriminant before rounding
/// so a small damping term or the sign of a close pair survives. The large
/// real root uses an addition of like signs, the other uses their product.
pub(super) fn quadratic_roots(a: BigInt, b: BigInt, c: BigInt) -> Option<Vec<Complex64>> {
    let real = |x| Complex64::new(x, 0.0);
    if a.sign() == Sign::NoSign {
        return if b.sign() == Sign::NoSign {
            (c.sign() != Sign::NoSign).then(Vec::new)
        } else {
            Some(vec![real(coefficient_ratio(&-c, &b)?)])
        };
    }
    let discriminant = &b * &b - ((&a * &c) << 2usize);
    let twice_a = &a << 1usize;
    if discriminant.sign() == Sign::NoSign {
        return Some(vec![real(coefficient_ratio(&-b, &twice_a)?); 2]);
    }
    // Carry guard bits even for a discriminant of a few integer units.
    let shift = 64usize.saturating_sub(discriminant.bits() as usize / 2);
    let radical = BigInt::from((discriminant.magnitude() << (2 * shift)).sqrt());
    if discriminant.sign() == Sign::Minus {
        let root = Complex64::new(
            coefficient_ratio(&-b, &twice_a)?,
            coefficient_ratio(&radical, &(twice_a << shift))?.abs(),
        );
        return Some(vec![root, root.conj()]);
    }
    let q = if b.sign() == Sign::Minus {
        radical - (b << shift)
    } else {
        -radical - (b << shift)
    };
    Some(vec![
        real(coefficient_ratio(&q, &(twice_a << shift))?),
        real(coefficient_ratio(&(c << (1 + shift)), &q)?),
    ])
}

pub(super) fn second_order_poles(matrix: &Matrix) -> Option<Vec<Complex64>> {
    let a = integer_coefficient(matrix.get(0, 0))?;
    let b = integer_coefficient(matrix.get(0, 1))?;
    let c = integer_coefficient(matrix.get(1, 0))?;
    let d = integer_coefficient(matrix.get(1, 1))?;
    let unit = integer_coefficient(1.0)?;
    quadratic_roots(&unit * &unit, -(&a + &d) * unit, a * d - b * c)
}

impl PoleZeroAnalyzer {
    pub(super) fn refine_pencil_pairs(
        &self,
        g: &Matrix,
        c: &Matrix,
        roots: &mut [Complex64],
        factored: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<(), PoleZeroAnalysisError> {
        refine_pairs(roots, factored, abort, |center| {
            pencil_terms(g, c, center, self.limits.max_result_values, abort)
        })
    }

    pub(super) fn factor_roots(
        &self,
        q: Vec<BigInt>,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Complex64>, Value), PoleZeroAnalysisError> {
        let failed = || PoleZeroAnalysisError::EigenvalueFailure {
            problem: "square-free characteristic factor",
        };
        if q.len() <= 3 {
            let mut it = q.into_iter().rev();
            let c = it.next().ok_or_else(failed)?;
            let b = it.next().ok_or_else(failed)?;
            let a = it.next().unwrap_or_default();
            return Ok((quadratic_roots(a, b, c).ok_or_else(failed)?, 0.));
        }
        // A companion matrix with a diagonal similarity chosen *before*
        // rounding. The product of the first k subdiagonal entries is
        // 2^power. Compensating in the first row preserves the polynomial.
        let n = q.len() - 1;
        let mut a = Matrix::zeros(n, n);
        let mut power = 0i64;
        for i in 1..=n {
            ensure_pole_zero_not_aborted(abort)?;
            let value = if power >= 0 {
                coefficient_ratio(&q[i], &(&q[0] << power as usize))
            } else {
                coefficient_ratio(&(&q[i] << (-power) as usize), &q[0])
            }
            .ok_or_else(failed)?;
            a.set(0, i - 1, -value);
            if i < n {
                // Slopes of the upper convex envelope of log2 |q| give
                // a scale even for absent or heavily cancelled terms.
                let shift = q[i..]
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.sign() != Sign::NoSign)
                    .map(|(k, x)| {
                        (x.bits() as i64 - q[0].bits() as i64 - power).div_euclid(k as i64 + 1)
                    })
                    .max()
                    .unwrap_or(0)
                    .clamp(-1074, 1023);
                a.set(i, i - 1, libm::scalbn(1., shift as i32));
                power += shift;
            }
        }
        let mut spectrum = self.eigenvalues_from_matrix(&a, abort)?;
        // Reserve the input and every live Horner coefficient, the
        // discriminant and temporary products before extra refinement.
        let bits = q.iter().map(BigInt::bits).max().unwrap_or(0);
        let words = usize::try_from(bits.div_ceil(64))
            .unwrap_or(usize::MAX)
            .saturating_add(n.saturating_mul(18))
            .saturating_add(32);
        if extra_words(n).saturating_add(words.saturating_mul(n.saturating_add(128)))
            <= self.limits.max_result_values
        {
            refine_pairs(&mut spectrum.finite, &[], abort, |center| {
                local_terms(&q, center, abort)
            })?;
        }
        Ok((
            spectrum.finite,
            spectrum.evidence.certificate().unwrap().max_backward_error,
        ))
    }
}

// Coefficients through degree four suffice for an isolated quadratic
// pair. This optional polishing pass never changes the number of roots.
type Taylor = [BigInt; 5];

fn extra_words(n: usize) -> usize {
    n.saturating_mul(n.saturating_mul(8).saturating_add(64))
        .saturating_add(16)
}

fn local_terms(
    q: &[BigInt],
    center: Value,
    abort: &dyn AbortSignal,
) -> Result<Option<Taylor>, PoleZeroAnalysisError> {
    let Some((x, unit)) = dyadic(center) else {
        return Ok(None);
    };
    let mut scale = BigInt::from(1);
    let mut t: Taylor = Default::default();
    // Horner in center+h, with a common denominator at each step.
    for a in q {
        ensure_pole_zero_not_aborted(abort)?;
        for k in (1..t.len()).rev() {
            t[k] = &t[k] * &x + &t[k - 1] * &unit;
        }
        t[0] = &t[0] * &x + a * &scale;
        scale *= &unit;
    }
    Ok(Some(t))
}
fn dyadic(center: Value) -> Option<(BigInt, BigInt)> {
    let x = integer_coefficient(center)?;
    let shift = x.trailing_zeros().unwrap_or(1074).min(1074) as usize;
    Some((x >> shift, BigInt::from(1) << (1074 - shift)))
}

/// A nearly coincident real pair can come back as complex conjugates,
/// and vice versa. Use a local expansion only when the pair is isolated
/// from the other modes. Never classify multiplicity by a distance.
fn refine_pairs(
    roots: &mut [Complex64],
    other: &[Complex64],
    abort: &dyn AbortSignal,
    mut expansion: impl FnMut(Value) -> Result<Option<Taylor>, PoleZeroAnalysisError>,
) -> Result<(), PoleZeroAnalysisError> {
    for i in 0..roots.len() {
        ensure_pole_zero_not_aborted(abort)?;
        let first = roots[i];
        let radius = first.re.abs() * 1e-4;
        if first.im.abs() > radius || radius == 0. {
            continue;
        }
        let Some(j) = (i + 1..roots.len()).find(|&j| (roots[j] - first).norm() <= radius) else {
            continue;
        };
        let second = roots[j];
        if first.im != -second.im {
            continue;
        }
        let center = first.re + 0.5 * (second.re - first.re);
        let spread = (first - center).norm();
        let separation = 1024. * (roots.len() + other.len()) as Value;
        let distance = roots
            .iter()
            .chain(other)
            .enumerate()
            .filter(|(k, _)| *k != i && *k != j)
            .map(|(_, x)| (*x - center).norm())
            .fold(Value::INFINITY, Value::min);
        if distance <= spread * separation || distance <= radius {
            continue;
        }
        let Some([p0, p1, p2, p3, p4]) = expansion(center)? else {
            continue;
        };
        if p2.sign() == Sign::NoSign {
            continue;
        }
        // At the midpoint the distant factor is proportional to
        // 1 + (p3/p2)x + (p4/p2)x² to leading order. Divide this
        // series out through x² and clear denominators exactly.
        let b = &p1 * &p2 - &p0 * &p3;
        let a = &p2 * &p2 * &p2 - &p3 * &b - &p4 * &p0 * &p2;
        let Some(offsets) = quadratic_roots(a, b * &p2, p0 * &p2 * &p2) else {
            continue;
        };
        if offsets.len() != 2
            || offsets
                .iter()
                .any(|x| x.norm() > radius.min(distance / separation))
        {
            continue;
        }
        roots[i] = offsets[0] + center;
        roots[j] = offsets[1] + center;
    }
    Ok(())
}

/// Fraction-free Bareiss elimination in powers of h, truncated after
/// h^4, for det(G + (center+h)C). A row exchange or a common binary
/// divisor changes every coefficient by the same harmless factor.
fn pencil_terms(
    g: &Matrix,
    c: &Matrix,
    center: Value,
    budget: usize,
    abort: &dyn AbortSignal,
) -> Result<Option<Taylor>, PoleZeroAnalysisError> {
    let Some((x, unit)) = dyadic(center) else {
        return Ok(None);
    };
    let n = g.rows;
    // Each coefficient of a minor is a sum of at most n! * 2^n
    // products. A binary64 integer coefficient takes at most 2098
    // bits and the dyadic shift adds at most 1075. Bound a complete
    // matrix of these minors plus temporary products. Leave the
    // existing qualified pair in place if refinement would not fit.
    let words = n.saturating_mul(51).saturating_add(16);
    let slots = n.saturating_mul(n).saturating_mul(5).saturating_add(128);
    if extra_words(n).saturating_add(words.saturating_mul(slots)) > budget {
        return Ok(None);
    }
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        ensure_pole_zero_not_aborted(abort)?;
        let mut r = Vec::with_capacity(n);
        for j in 0..n {
            let (Some(a), Some(b)) = (
                integer_coefficient(g.get(i, j)),
                integer_coefficient(c.get(i, j)),
            ) else {
                return Ok(None);
            };
            let mut term: Taylor = Default::default();
            term[0] = a * &unit + &b * &x;
            term[1] = b * &unit;
            r.push(term);
        }
        let shift = r
            .iter()
            .flatten()
            .filter_map(BigInt::trailing_zeros)
            .min()
            .unwrap_or(0) as usize;
        for v in r.iter_mut().flatten() {
            *v >>= shift;
        }
        rows.push(r);
    }
    let mut div: Taylor = Default::default();
    div[0] = BigInt::from(1);
    for k in 0..n - 1 {
        // Division of a truncated series needs a nonzero constant
        // term. A singular center leaves the original pair intact.
        let Some(p) = (k..n).find(|&i| rows[i][k][0].sign() != Sign::NoSign) else {
            return Ok(None);
        };
        rows.swap(k, p);
        let (prev, tail) = rows.split_at_mut(k + 1);
        let top = &prev[k];
        for row in tail {
            ensure_pole_zero_not_aborted(abort)?;
            for j in k + 1..n {
                let mut res: Taylor = Default::default();
                for h in 0..res.len() {
                    let mut x = BigInt::default();
                    for l in 0..=h {
                        x += &row[j][h - l] * &top[k][l] - &row[k][h - l] * &top[j][l];
                        if l > 0 {
                            x -= &res[h - l] * &div[l];
                        }
                    }
                    if (&x % &div[0]).sign() != Sign::NoSign {
                        return Ok(None);
                    }
                    res[h] = x / &div[0];
                }
                row[j] = res;
            }
        }
        div = top[k].clone();
    }
    Ok(rows.pop().and_then(|mut row| row.pop()))
}
