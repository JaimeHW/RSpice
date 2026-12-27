//! Preserve algebraic multiplicity for repeated sections. A rounded eigensolve
//! can split a multiple root by many orders of magnitude more than the
//! error in its coefficients.

use super::super::finite::{FactoredBlocks, Factors};
use super::*;

/// Split repeated factors before root extraction.
/// The characteristic polynomial of the denominator-cleared matrix is
/// monic over the integers, so all its primitive factors are monic too.
pub(in crate::numerics::exact_constraints) fn spectral_factors(
    rows: &[Row],
    limits: crate::resource::ResourceLimits,
    abort: &dyn AbortSignal,
    exact_only: bool,
) -> Result<FactoredBlocks, ConstraintError> {
    let mut result = FactoredBlocks::default();
    let mut retained = 0usize;
    visit_components(rows, limits, abort, |component, space| {
        // The single diagonal entry of a singleton is already rounded
        // directly from an exact ratio. For pairs, form the quadratic
        // before rounding the matrix so the discriminant keeps its sign.
        if !exact_only && component.len() == 1 {
            return Ok(true);
        }
        let work = Workspace {
            retained: space.retained.saturating_add(retained),
            ..*space
        };
        if !exact_only && component.len() > 2 && distinct(rows, component, &work)? {
            return Ok(true);
        }
        let factors = split_component(rows, component, &work, exact_only || component.len() == 2)?;
        if !factors.is_empty() {
            if result.removed.is_empty() {
                result.removed.resize(rows.len(), false);
            }
            for &index in component {
                result.removed[index] = true;
            }
            for (_, coefficients) in &factors {
                for value in coefficients {
                    retained = retained.saturating_add(16 + (value.bits().div_ceil(64) as usize));
                }
            }
            result.factors.extend(factors);
        }
        Ok(true)
    })?;
    Ok(result)
}

fn split_component(
    rows: &[Row],
    component: &[usize],
    work: &Workspace<'_>,
    exact_only: bool,
) -> Result<Factors, ConstraintError> {
    let n = component.len();
    let (a, d, slots) = integer_block(rows, component, work)?;
    let Some(f) = characteristic(&a, slots, work, false)? else {
        return Ok(vec![]);
    };
    drop(a);
    let deriv = f
        .iter()
        .take(n)
        .enumerate()
        .map(|(i, x)| x * (n - i))
        .collect();
    // Yun's square-free decomposition. At each pass extract just
    // the roots of the current multiplicity.
    let mut c = poly_gcd(f.clone(), deriv, slots, work)?;
    if !exact_only && c.len() == 1 {
        return Ok(vec![]);
    }
    let mut rem = divide(f, &c, work)?;
    let mut groups = Vec::new();
    for count in 1..=n {
        work.poll()?;
        if rem.len() == 1 {
            break;
        }
        let next = poly_gcd(rem.clone(), c.clone(), slots, work)?;
        let mut factor = divide(rem, &next, work)?;
        if factor.len() > 1 {
            // Restore the original time scale. An eigenvalue s is a
            // root of factor(d*s) for the positive common denominator d.
            let mut power = BigInt::from(1);
            let bits = factor.iter().map(BigInt::bits).max().unwrap_or(0);
            for x in factor.iter_mut().rev().skip(1) {
                work.integers(
                    slots,
                    bits.saturating_add(power.bits()).saturating_add(d.bits()),
                )?;
                power *= &d;
                *x *= &power;
            }
            groups.push((count, factor));
        }
        c = divide(c, &next, work)?;
        rem = next;
    }
    if rem.len() != 1 || c.len() != 1 {
        return Err(ConstraintError::Invalid(
            "incomplete characteristic factors".into(),
        ));
    }
    Ok(groups)
}

/// Exact long division by a monic factor, keeping the quotient in place.
fn divide(
    mut a: Vec<BigInt>,
    b: &[BigInt],
    work: &Workspace<'_>,
) -> Result<Vec<BigInt>, ConstraintError> {
    if b.is_empty() || b.len() > a.len() || b[0] != BigInt::from(1) {
        return Err(ConstraintError::Invalid(
            "invalid characteristic factor".into(),
        ));
    }
    let len = a.len() - b.len() + 1;
    for i in 0..len {
        work.poll()?;
        let bits = a.iter().chain(b).map(BigInt::bits).max().unwrap_or(0);
        work.integers(
            a.len().saturating_mul(8).saturating_add(16),
            bits.saturating_mul(2).saturating_add(1),
        )?;
        let q = a[i].clone();
        for j in 1..b.len() {
            a[i + j] -= &q * &b[j];
        }
    }
    if a[len..].iter().any(|x| x.sign() != Sign::NoSign) {
        return Err(ConstraintError::Invalid(
            "inexact characteristic factor".into(),
        ));
    }
    a.truncate(len);
    Ok(a)
}

/// Primitive pseudo-remainders avoid rational intermediate coefficients.
fn poly_gcd(
    mut a: Vec<BigInt>,
    mut b: Vec<BigInt>,
    slots: usize,
    work: &Workspace<'_>,
) -> Result<Vec<BigInt>, ConstraintError> {
    while !b.is_empty() {
        if b.len() == 1 {
            return Ok(vec![BigInt::from(1)]);
        }
        while a.len() >= b.len() {
            let bits = a.iter().chain(&b).map(BigInt::bits).max().unwrap_or(0);
            work.integers(slots, bits.saturating_mul(2).saturating_add(1))?;
            let q = a[0].clone();
            for (i, c) in a.iter_mut().enumerate() {
                *c *= &b[0];
                if i < b.len() {
                    *c -= &q * &b[i];
                }
            }
            let zeros = a.iter().take_while(|x| x.sign() == Sign::NoSign).count();
            a.drain(..zeros);
        }
        if !a.is_empty() {
            let mut content = BigUint::default();
            for x in &a {
                content = gcd(content, x.magnitude().clone(), work)?;
            }
            let divisor = BigInt::from_biguint(a[0].sign(), content);
            for x in &mut a {
                *x /= &divisor;
            }
        }
        std::mem::swap(&mut a, &mut b);
    }
    // A derivative need not be primitive when the very first
    // remainder vanishes. The monic gcd still divides the input over Z.
    let leading = a[0].clone();
    for x in &mut a {
        *x /= &leading;
    }
    Ok(a)
}

/// A single cyclic vector with square-free recurrence modulo a prime
/// proves the original characteristic polynomial has distinct roots:
/// any repeated monic factor over the rationals survives reduction at
/// a prime where all row denominators are units. Inconclusive cases
/// always go through exact arithmetic.
fn distinct(
    rows: &[Row],
    component: &[usize],
    work: &Workspace<'_>,
) -> Result<bool, ConstraintError> {
    // Below P, each dot product fits comfortably in a u64. A bad
    // prime, a missing pivot, or a common factor never certifies a root.
    const P: u64 = 65_521;
    let n = component.len();
    if n >= P as usize {
        return Ok(false);
    }
    let inv = |mut x: u64| {
        let mut y = 1;
        let mut k = P - 2;
        while k != 0 {
            if k & 1 == 1 {
                y = y * x % P;
            }
            x = x * x % P;
            k >>= 1;
        }
        y
    };
    // The remainder has magnitude less than P and therefore fits i64.
    let residue = |x: &BigInt| i64::try_from(x % (P as i64)).unwrap().rem_euclid(P as i64) as u64;
    // Two dense u64 arrays and two coefficient vectors.
    ExactElimination::<usize>::ensure_words(
        work.retained.saturating_add(n.saturating_mul(2 * n + 10)),
        work.limit,
    )?;
    let mut a = vec![vec![0; n]; n];
    let mut h = vec![vec![0; n + 1]; n];
    for (i, &index) in component.iter().enumerate() {
        let row = &rows[index];
        work.poll()?;
        let d = inv(residue(&row.query));
        if d == 0 {
            return Ok(false);
        }
        for (j, source) in component.iter().enumerate() {
            if let Some(x) = row.values.get(source) {
                a[i][j] = (P - residue(x)) * d % P;
            }
        }
        h[i][0] = (i as u64 + 1) % P;
    }
    // Seek a recurrence among v, Av, ..., A^n v. If the first n
    // vectors span the space, the recurrence is the characteristic
    // polynomial modulo P.
    for k in 1..=n {
        for i in 0..n {
            work.poll()?;
            h[i][k] = a[i]
                .iter()
                .zip(&h)
                .map(|(x, row)| x * row[k - 1])
                .sum::<u64>()
                % P;
        }
    }
    // Solve for the final vector in the basis of its predecessors.
    for k in 0..n {
        let Some(p) = (k..n).find(|&i| h[i][k] != 0) else {
            return Ok(false);
        };
        h.swap(k, p);
        let scale = inv(h[k][k]);
        for x in &mut h[k][k..] {
            *x = *x * scale % P;
        }
        for i in 0..n {
            work.poll()?;
            if i == k {
                continue;
            }
            let q = P - h[i][k];
            let (pivot, target) = if i < k {
                let (l, r) = h.split_at_mut(k);
                (&r[0], &mut l[i])
            } else {
                let (l, r) = h.split_at_mut(i);
                (&l[k], &mut r[0])
            };
            for (x, y) in target[k..].iter_mut().zip(&pivot[k..]) {
                *x = (*x + q * y) % P;
            }
        }
    }
    // Coefficients here are in ascending degree. The polynomial is
    // square-free exactly when it and its derivative are coprime.
    let mut f: Vec<_> = h.iter().map(|r| (P - r[n]) % P).collect();
    f.push(1);
    let mut g: Vec<_> = (1..=n).map(|i| i as u64 * f[i] % P).collect();
    while g.len() > 1 {
        work.poll()?;
        let scale = inv(g[g.len() - 1]);
        while f.len() >= g.len() {
            let q = P - f[f.len() - 1] * scale % P;
            let k = f.len() - g.len();
            for (x, y) in f[k..].iter_mut().zip(&g) {
                *x = (*x + q * y) % P;
            }
            while f.last() == Some(&0) {
                f.pop();
            }
        }
        std::mem::swap(&mut f, &mut g);
    }
    Ok(g.len() == 1)
}
