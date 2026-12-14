//! Parameter conversions: version 1 normalisation, and any kind to S.
//!
//! Every kind is written as a port relation `A·V + B·I = 0`. With power waves
//! at real references R (`a = (V + R·I)/(2√R)`, `b = (V − R·I)/(2√R)`),
//! `V = √R·(a + b)` and `I = (a − b)/√R`, so
//! `S = −(A·√R − B/√R)⁻¹ · (A·√R + B/√R)`: one solve whatever the kind, and
//! it exists for a thru, a short or an open, where Z or Y does not.

use crate::{Complex64, ParameterKind};

/// Scale a version 1 file's normalised matrix back to ohms and siemens.
///
/// Version 1 files normalise G, H, Y and Z data to the option line's
/// reference (Touchstone 2.1, "Option Line"). Normalised quantities are
/// `v = V/√R` and `i = I·√R`, so `z = R^-½·Z·R^-½` and `y = R^½·Y·R^½`; with
/// one reference that is the specification's `Z = z·R` and `Y = y/R`, and a
/// version 1.1 per-port list scales each entry by its two ports.
pub(crate) fn denormalize(kind: ParameterKind, matrix: &mut [Complex64], references: &[f64]) {
    let ports = references.len();
    let root: Vec<f64> = references.iter().map(|r| r.sqrt()).collect();
    match kind {
        ParameterKind::S => {}
        ParameterKind::Z => {
            for row in 0..ports {
                for column in 0..ports {
                    matrix[row * ports + column] *= root[row] * root[column];
                }
            }
        }
        ParameterKind::Y => {
            for row in 0..ports {
                for column in 0..ports {
                    matrix[row * ports + column] /= root[row] * root[column];
                }
            }
        }
        // [V1, I2] = H·[I1, V2]: h11 = H11/R1, h12 = H12·√(R2/R1),
        // h21 = H21·√(R2/R1), h22 = H22·R2.
        ParameterKind::H => {
            let ratio = root[0] / root[1];
            matrix[0] *= references[0];
            matrix[1] *= ratio;
            matrix[2] *= ratio;
            matrix[3] /= references[1];
        }
        // [I1, V2] = G·[V1, I2]: g11 = G11·R1, g12 = G12·√(R1/R2),
        // g21 = G21·√(R1/R2), g22 = G22/R2.
        ParameterKind::G => {
            let ratio = root[1] / root[0];
            matrix[0] /= references[0];
            matrix[1] *= ratio;
            matrix[2] *= ratio;
            matrix[3] *= references[1];
        }
    }
}

/// `A` and `B` of the port relation `A·V + B·I = 0`, row-major.
fn relation(
    kind: ParameterKind,
    m: &[Complex64],
    ports: usize,
) -> (Vec<Complex64>, Vec<Complex64>) {
    let zero = Complex64::new(0.0, 0.0);
    let one = Complex64::new(1.0, 0.0);
    let identity = |n: usize| {
        let mut out = vec![zero; n * n];
        for k in 0..n {
            out[k * n + k] = one;
        }
        out
    };
    let negated = |values: &[Complex64]| values.iter().map(|v| -v).collect::<Vec<_>>();
    match kind {
        // b = S·a is handled by the caller; never reached.
        ParameterKind::S => (identity(ports), negated(m)),
        // V − Z·I = 0
        ParameterKind::Z => (identity(ports), negated(m)),
        // Y·V − I = 0
        ParameterKind::Y => (m.to_vec(), negated(&identity(ports))),
        // V1 − h11·I1 − h12·V2 = 0; I2 − h21·I1 − h22·V2 = 0
        ParameterKind::H => (vec![one, -m[1], zero, -m[3]], vec![-m[0], zero, -m[2], one]),
        // I1 − g11·V1 − g12·I2 = 0; V2 − g21·V1 − g22·I2 = 0
        ParameterKind::G => (vec![-m[0], zero, -m[2], one], vec![one, -m[1], zero, -m[3]]),
    }
}

/// S at `references` from a matrix of `kind` in absolute units. `None` when
/// the relation is singular, which no physical network gives.
pub(crate) fn to_s(
    kind: ParameterKind,
    m: &[Complex64],
    references: &[f64],
) -> Option<Vec<Complex64>> {
    let ports = references.len();
    if kind == ParameterKind::S {
        return Some(m.to_vec());
    }
    let (a, b) = relation(kind, m, ports);
    let root: Vec<f64> = references.iter().map(|r| r.sqrt()).collect();
    // P = A·√R − B/√R, Q = A·√R + B/√R (column scaling).
    let mut p = vec![Complex64::new(0.0, 0.0); ports * ports];
    let mut q = p.clone();
    for row in 0..ports {
        for column in 0..ports {
            let index = row * ports + column;
            let scaled_a = a[index] * root[column];
            let scaled_b = b[index] / root[column];
            p[index] = scaled_a - scaled_b;
            q[index] = -(scaled_a + scaled_b);
        }
    }
    solve(&mut p, &mut q, ports)?;
    Some(q)
}

/// Solve `P·X = Q` in place (X into `q`), Gaussian elimination with partial
/// pivoting. `None` when P is singular to working precision.
pub(crate) fn solve(p: &mut [Complex64], q: &mut [Complex64], n: usize) -> Option<()> {
    let scale = p.iter().map(|v| v.norm()).fold(0.0_f64, f64::max);
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    for column in 0..n {
        let pivot = (column..n).max_by(|&x, &y| {
            p[x * n + column]
                .norm()
                .total_cmp(&p[y * n + column].norm())
        })?;
        if p[pivot * n + column].norm() <= scale * 1e-14 {
            return None;
        }
        if pivot != column {
            for k in 0..n {
                p.swap(pivot * n + k, column * n + k);
                q.swap(pivot * n + k, column * n + k);
            }
        }
        let inverse = p[column * n + column].inv();
        for row in column + 1..n {
            let factor = p[row * n + column] * inverse;
            if factor == Complex64::new(0.0, 0.0) {
                continue;
            }
            for k in column..n {
                let value = p[column * n + k];
                p[row * n + k] -= factor * value;
            }
            for k in 0..n {
                let value = q[column * n + k];
                q[row * n + k] -= factor * value;
            }
        }
    }
    for column in (0..n).rev() {
        let inverse = p[column * n + column].inv();
        for k in 0..n {
            let mut sum = q[column * n + k];
            for j in column + 1..n {
                sum -= p[column * n + j] * q[j * n + k];
            }
            q[column * n + k] = sum * inverse;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(re: f64, im: f64) -> Complex64 {
        Complex64::new(re, im)
    }

    fn close(a: &[Complex64], b: &[Complex64]) {
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).norm() < 1e-12, "{a:?} != {b:?}");
        }
    }

    /// A series resistor R between two ports at 50 Ω: S11 = S22 = R/(R+100),
    /// S21 = S12 = 100/(R+100).
    #[test]
    fn a_series_resistor_converts_from_z_y_h_and_g() {
        let r = 30.0;
        let s11 = r / (r + 100.0);
        let s21 = 100.0 / (r + 100.0);
        let expected = [c(s11, 0.0), c(s21, 0.0), c(s21, 0.0), c(s11, 0.0)];
        let refs = [50.0, 50.0];
        let g = 1.0 / r;
        let y = [c(g, 0.0), c(-g, 0.0), c(-g, 0.0), c(g, 0.0)];
        close(&to_s(ParameterKind::Y, &y, &refs).unwrap(), &expected);
        // Z does not exist; H does: h11 = R, h12 = 1, h21 = −1, h22 = 0.
        let h = [c(r, 0.0), c(1.0, 0.0), c(-1.0, 0.0), c(0.0, 0.0)];
        close(&to_s(ParameterKind::H, &h, &refs).unwrap(), &expected);
        // g11 = 0, g12 = −1, g21 = 1, g22 = R.
        let gm = [c(0.0, 0.0), c(-1.0, 0.0), c(1.0, 0.0), c(r, 0.0)];
        close(&to_s(ParameterKind::G, &gm, &refs).unwrap(), &expected);
    }

    /// A shunt resistor R to ground: Z = R everywhere, and with unequal port
    /// references the power-wave S follows the closed form.
    #[test]
    fn a_shunt_resistor_with_unequal_references() {
        let r = 40.0;
        let (r1, r2) = (50.0_f64, 75.0_f64);
        let z = [c(r, 0.0); 4];
        let s = to_s(ParameterKind::Z, &z, &[r1, r2]).unwrap();
        // Port 1 sees R ∥ r2: Γ1 = (R∥r2 − r1)/(R∥r2 + r1).
        let parallel = r * r2 / (r + r2);
        let s11 = (parallel - r1) / (parallel + r1);
        assert!((s[0] - c(s11, 0.0)).norm() < 1e-12, "{s:?}");
        // Reciprocal under power waves at real references.
        assert!((s[1] - s[2]).norm() < 1e-12, "{s:?}");
        // Lossless check: |S21|² = available power gain = 1 − |S11|² − loss in R.
        let v1 = 2.0 * r1.sqrt(); // a1 = 1 drives V_th = 2√r1 behind r1
        let v_node = v1 * parallel / (parallel + r1);
        let p_r2 = v_node * v_node / r2;
        assert!((s[2].norm_sqr() - p_r2).abs() < 1e-12, "{s:?}");
    }

    #[test]
    fn version_one_normalisation_is_undone() {
        let mut z = [c(2.0, 0.0), c(0.5, 0.0), c(0.5, 0.0), c(1.0, 0.0)];
        denormalize(ParameterKind::Z, &mut z, &[50.0, 50.0]);
        close(
            &z,
            &[c(100.0, 0.0), c(25.0, 0.0), c(25.0, 0.0), c(50.0, 0.0)],
        );
        let mut h = [c(2.0, 0.0), c(0.5, 0.0), c(3.0, 0.0), c(0.1, 0.0)];
        denormalize(ParameterKind::H, &mut h, &[50.0, 50.0]);
        close(
            &h,
            &[c(100.0, 0.0), c(0.5, 0.0), c(3.0, 0.0), c(0.002, 0.0)],
        );
    }
}
